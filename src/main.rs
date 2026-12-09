//! deck-bridge - a small, fast UI over Nextcloud Deck.
//!
//! One dataset, two kinds of user: a person clicking cards in a browser, and an agent speaking the
//! Deck API. This service owns no state of its own beyond sessions - every read and write goes
//! straight to Deck, so there is no sync loop and no chance of the two diverging.

use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Form, Json, Router};
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

mod deck;

use deck::{CardPatch, Deck};

#[derive(Clone)]
struct AppState {
    deck: Arc<Deck>,
    sessions: Arc<Mutex<HashSet<String>>>,
    password: Arc<String>,
    boards: Arc<Vec<deck::Board>>,
    port: u16,
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginTemplate {
    error: String,
    has_error: bool,
}

#[derive(Template)]
#[template(path = "board.html")]
struct BoardTemplate {
    board_id: i64,
    board_title: String,
    boards: Vec<deck::Board>,
    data_json: String,
    password_set: bool,
}

#[derive(Deserialize)]
struct LoginForm {
    password: String,
}

#[derive(Deserialize)]
struct NewCard {
    title: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct MoveReq {
    target_stack: i64,
    #[serde(default)]
    order: i64,
}

#[derive(Deserialize)]
struct CommentReq {
    message: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let base = std::env::var("NC_URL").context("NC_URL is required (e.g. https://next.example.com)")?;
    let user = std::env::var("NC_USER").context("NC_USER is required")?;
    let token = std::env::var("NC_TOKEN").context("NC_TOKEN is required (app password)")?;
    let password = std::env::var("BRIDGE_PASSWORD").context("BRIDGE_PASSWORD is required")?;
    let port: u16 = std::env::var("BRIDGE_PORT").unwrap_or_else(|_| "8095".into()).parse()?;

    let deck = Arc::new(Deck::new(base, user, token)?);
    let boards = deck.boards().await.context("listing boards at startup")?;
    tracing::info!("connected to Deck; {} board(s) visible", boards.len());

    let state = Arc::new(AppState {
        deck: deck.clone(),
        sessions: Arc::new(Mutex::new(HashSet::new())),
        password: Arc::new(password),
        boards: Arc::new(boards),
        port,
    });

    let app = Router::new()
        .route("/", get(root))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/board/{board_id}", get(board_page))
        .route("/api/board/{board_id}", get(api_board))
        .route("/api/boards/{board_id}/stacks/{stack_id}/cards", post(api_create_card))
        .route("/api/boards/{board_id}/stacks/{stack_id}/cards/{card_id}", put(api_update_card))
        .route("/api/boards/{board_id}/stacks/{stack_id}/cards/{card_id}/archive", post(api_archive_card))
        .route("/api/boards/{board_id}/cards/{card_id}/move", post(api_move_card))
        .route("/api/cards/{card_id}/comments", get(api_comments).post(api_add_comment))
        .route("/healthz", get(|| async { "ok" }))
        .nest_service("/static", ServeDir::new("static"))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("deck-bridge listening on {addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn session_from(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == "bridge_sid")
        .map(|(_, v)| v.to_string())
}

async fn auth(State(st): State<Arc<AppState>>, headers: HeaderMap, req: axum::extract::Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    if path == "/login" || path == "/healthz" || path.starts_with("/static") {
        return next.run(req).await;
    }
    let ok = session_from(&headers)
        .map(|sid| st.sessions.lock().map(|s| s.contains(&sid)).unwrap_or(false))
        .unwrap_or(false);
    if ok {
        return next.run(req).await;
    }
    if path.starts_with("/api") {
        (StatusCode::UNAUTHORIZED, Json(json!({"error": "unauthenticated"}))).into_response()
    } else {
        Redirect::to("/login").into_response()
    }
}

async fn root(State(st): State<Arc<AppState>>) -> Response {
    match st.boards.first() {
        Some(b) => Redirect::to(&format!("/board/{}", b.id)).into_response(),
        None => (StatusCode::SERVICE_UNAVAILABLE, "no Deck boards visible to this account").into_response(),
    }
}

async fn login_page() -> Html<String> {
    Html(LoginTemplate { error: String::new(), has_error: false }.render().unwrap())
}

async fn login(State(st): State<Arc<AppState>>, Form(form): Form<LoginForm>) -> Response {
    if form.password != *st.password {
        return Html(
            LoginTemplate { error: "Wrong password.".into(), has_error: true }.render().unwrap(),
        )
        .into_response();
    }
    let sid = random_token();
    if let Ok(mut sessions) = st.sessions.lock() {
        sessions.insert(sid.clone());
    }
    let cookie = format!("bridge_sid={sid}; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000");
    ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
}

async fn logout(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(sid) = session_from(&headers) {
        if let Ok(mut sessions) = st.sessions.lock() {
            sessions.remove(&sid);
        }
    }
    ([(header::SET_COOKIE, "bridge_sid=; HttpOnly; Path=/; Max-Age=0".to_string())],
     Redirect::to("/login"))
        .into_response()
}

async fn board_page(State(st): State<Arc<AppState>>, Path(board_id): Path<i64>) -> Response {
    let (board, stacks) = match st.deck.board(board_id).await {
        Ok(v) => v,
        Err(e) => {
            return (StatusCode::BAD_GATEWAY, format!("Deck error: {e:#}")).into_response();
        }
    };
    let data = json!({
        "board": {"id": board.id, "title": board.title},
        "stacks": stacks,
    });
    let mut data_json = data.to_string();
    // Never let a card title containing "</script>" break out of the JSON island.
    data_json = data_json.replace('<', "\\u003c");
    Html(
        BoardTemplate {
            board_id: board.id,
            board_title: board.title,
            boards: (*st.boards).clone(),
            data_json: data.to_string(),
            password_set: true,
        }
        .render()
        .unwrap(),
    )
    .into_response()
}

async fn api_board(State(st): State<Arc<AppState>>, Path(board_id): Path<i64>) -> Response {
    match st.deck.board(board_id).await {
        Ok((board, stacks)) => Json(json!({"board": board, "stacks": stacks})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn api_create_card(
    State(st): State<Arc<AppState>>,
    Path((board_id, stack_id)): Path<(i64, i64)>,
    Json(body): Json<NewCard>,
) -> Response {
    match st.deck.create_card(board_id, stack_id, body.title.trim(), &body.description).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn api_update_card(
    State(st): State<Arc<AppState>>,
    Path((board_id, stack_id, card_id)): Path<(i64, i64, i64)>,
    Json(patch): Json<CardPatch>,
) -> Response {
    match st.deck.update_card(board_id, stack_id, card_id, patch).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn api_archive_card(
    State(st): State<Arc<AppState>>,
    Path((board_id, stack_id, card_id)): Path<(i64, i64, i64)>,
) -> Response {
    match st.deck.archive_card(board_id, stack_id, card_id).await {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn api_move_card(
    State(st): State<Arc<AppState>>,
    Path((board_id, card_id)): Path<(i64, i64)>,
    Json(body): Json<MoveReq>,
) -> Response {
    match st.deck.move_card(board_id, body.target_stack, card_id, body.order).await {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn api_comments(State(st): State<Arc<AppState>>, Path(card_id): Path<i64>) -> Response {
    match st.deck.comments(card_id).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

async fn api_add_comment(
    State(st): State<Arc<AppState>>,
    Path(card_id): Path<i64>,
    Json(body): Json<CommentReq>,
) -> Response {
    match st.deck.add_comment(card_id, &body.message).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("{e:#}")}))).into_response(),
    }
}

fn random_token() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
