//! deck-bridge - a small, fast UI over Nextcloud Deck.
//!
//! One dataset, two kinds of user: a person clicking cards in a browser, and an agent speaking the
//! Deck API. This service owns no card state of its own - every read and write goes straight to
//! Deck, so there is no sync loop and no chance of the two diverging.
//!
//! Authentication is *per person*: you sign in with your own Nextcloud username and an app
//! password, and the bridge acts as you. That matters because Deck attributes comments, card
//! ownership and edits to the account making the call - a shared service account would erase the
//! difference between the human and the agent.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post, put};
use axum::{Extension, Form, Json, Router};
use rand::RngCore;
use serde::Deserialize;
use serde_json::json;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

mod deck;

use deck::{CardPatch, Deck};

const SESSION_TTL: std::time::Duration = std::time::Duration::from_secs(30 * 24 * 3600);

#[derive(Clone)]
struct Session {
    user: String,
    deck: Arc<Deck>,
    created: std::time::Instant,
}

#[derive(Clone)]
struct AppState {
    nc_url: Arc<String>,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    #[allow(dead_code)]
    port: u16,
    /// (failures, window start) for /login. Global rather than per-IP because every request
    /// reaches Nextcloud from this one process anyway.
    login_failures: Arc<Mutex<(u32, std::time::Instant)>>,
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
    user: String,
}

#[derive(Deserialize)]
struct LoginForm {
    username: String,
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

#[derive(Deserialize)]
struct MarkdownReq {
    text: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let nc_url =
        std::env::var("NC_URL").context("NC_URL is required (e.g. https://next.example.com)")?;
    let port: u16 = std::env::var("BRIDGE_PORT")
        .unwrap_or_else(|_| "8095".into())
        .parse()?;

    let state = Arc::new(AppState {
        nc_url: Arc::new(nc_url.trim_end_matches('/').to_string()),
        sessions: Arc::new(Mutex::new(HashMap::new())),
        port,
        login_failures: Arc::new(Mutex::new((0, std::time::Instant::now()))),
    });

    let app = Router::new()
        .route("/", get(root))
        .route("/login", get(login_page).post(login))
        .route("/logout", post(logout))
        .route("/board/{board_id}", get(board_page))
        .route("/api/board/{board_id}", get(api_board))
        .route(
            "/api/boards/{board_id}/stacks/{stack_id}/cards",
            post(api_create_card),
        )
        .route(
            "/api/boards/{board_id}/stacks/{stack_id}/cards/{card_id}",
            put(api_update_card),
        )
        .route(
            "/api/boards/{board_id}/stacks/{stack_id}/cards/{card_id}/archive",
            post(api_archive_card),
        )
        .route(
            "/api/boards/{board_id}/cards/{card_id}/move",
            post(api_move_card),
        )
        .route(
            "/api/cards/{card_id}/comments",
            get(api_comments).post(api_add_comment),
        )
        .route("/api/markdown", post(api_markdown))
        .route("/healthz", get(|| async { "ok" }))
        .nest_service("/static", ServeDir::new("static"))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .layer(middleware::from_fn(no_store))
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("deck-bridge listening on {addr}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn session_id(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    raw.split(';')
        .filter_map(|p| p.trim().split_once('='))
        .find(|(k, _)| *k == "bridge_sid")
        .map(|(_, v)| v.to_string())
}

async fn auth(
    State(st): State<Arc<AppState>>,
    mut req: axum::extract::Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    if path == "/login" || path == "/healthz" || path.starts_with("/static") {
        return next.run(req).await;
    }

    let session = session_id(req.headers()).and_then(|sid| {
        let mut guard = st.sessions.lock().ok()?;
        let expired = guard
            .get(&sid)
            .map(|s| s.created.elapsed() > SESSION_TTL)
            .unwrap_or(false);
        if expired {
            guard.remove(&sid);
            return None;
        }
        guard.get(&sid).cloned()
    });

    match session {
        Some(s) => {
            req.extensions_mut().insert(s.deck.clone());
            req.extensions_mut().insert(s.user.clone());
            next.run(req).await
        }
        None if path.starts_with("/api") => (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "unauthenticated"})),
        )
            .into_response(),
        None => Redirect::to("/login").into_response(),
    }
}

/// Board HTML and API payloads carry card data; never let a logged-out browser show them from
/// cache via the back button.
async fn no_store(req: axum::extract::Request, next: middleware::Next) -> Response {
    let skip = {
        let path = req.uri().path();
        path.starts_with("/static") || path == "/healthz"
    };
    let mut res = next.run(req).await;
    if !skip {
        res.headers_mut().insert(
            header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
    }
    res
}

async fn root(Extension(deck): Extension<Arc<Deck>>) -> Response {
    match deck.boards().await {
        Ok(boards) => match boards.first() {
            Some(b) => Redirect::to(&format!("/board/{}", b.id)).into_response(),
            None => (
                StatusCode::SERVICE_UNAVAILABLE,
                "no Deck boards visible to this account",
            )
                .into_response(),
        },
        Err(e) if deck::is_unauthorized(&e) => Redirect::to("/login").into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, format!("Deck error: {e:#}")).into_response(),
    }
}

async fn login_page() -> Html<String> {
    Html(
        LoginTemplate {
            error: String::new(),
            has_error: false,
        }
        .render()
        .unwrap(),
    )
}

/// Reject a cross-site form POST. Login CSRF lets an attacker sign the victim into the attacker's
/// account, so comments and edits land in the wrong Deck. Browsers send Origin on POST; if it is
/// present and does not match Host, refuse.
fn same_origin(headers: &HeaderMap) -> bool {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(origin) => origin
            .split_once("://")
            .map(|(_, h)| h.eq_ignore_ascii_case(host))
            .unwrap_or(false),
        None => true,
    }
}

async fn login(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    if !same_origin(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin login refused").into_response();
    }
    {
        let mut failures = st.login_failures.lock().unwrap_or_else(|e| e.into_inner());
        if failures.1.elapsed() > std::time::Duration::from_secs(300) {
            *failures = (0, std::time::Instant::now());
        }
        if failures.0 >= 20 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                "Too many failed sign-ins. Try again in a few minutes.",
            )
                .into_response();
        }
    }
    let username = form.username.trim().to_string();
    if username.is_empty() || form.password.is_empty() {
        return Html(
            LoginTemplate {
                error: "Username and app password are required.".into(),
                has_error: true,
            }
            .render()
            .unwrap(),
        )
        .into_response();
    }

    // Prove the credentials against Deck before creating a session. Nothing is written to disk:
    // the credential lives in this session map, in memory, and disappears on restart.
    let deck = match Deck::new(
        (*st.nc_url).clone(),
        username.clone(),
        form.password.clone(),
    ) {
        Ok(d) => Arc::new(d),
        Err(_) => {
            return Html(
                LoginTemplate {
                    error: "Could not build an API client.".into(),
                    has_error: true,
                }
                .render()
                .unwrap(),
            )
            .into_response()
        }
    };

    match deck.boards().await {
        Ok(_) => {
            if let Ok(mut failures) = st.login_failures.lock() {
                *failures = (0, std::time::Instant::now());
            }
            let previous = session_id(&headers);
            let sid = random_token();
            match st.sessions.lock() {
                Ok(mut sessions) => {
                    sessions.retain(|_, s| s.created.elapsed() <= SESSION_TTL);
                    // Re-login revokes the previous cookie instead of leaving a second live token.
                    if let Some(old) = previous {
                        sessions.remove(&old);
                    }
                    sessions.insert(
                        sid.clone(),
                        Session {
                            user: username,
                            deck,
                            created: std::time::Instant::now(),
                        },
                    );
                }
                Err(_) => {
                    return Html(
                        LoginTemplate {
                            error: "Internal session error - try again.".into(),
                            has_error: true,
                        }
                        .render()
                        .unwrap(),
                    )
                    .into_response()
                }
            }
            // Only mark the cookie Secure when the request actually arrived over TLS (the proxy
            // terminates it); a plain-HTTP dev request would otherwise never get a cookie back.
            let https = headers
                .get("x-forwarded-proto")
                .and_then(|v| v.to_str().ok())
                .map(|v| v.eq_ignore_ascii_case("https"))
                .unwrap_or(false);
            let secure = if https { "; Secure" } else { "" };
            let cookie = format!(
                "bridge_sid={sid}; HttpOnly; Path=/; SameSite=Lax; Max-Age=2592000{secure}"
            );
            ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
        }
        Err(e) => {
            if let Ok(mut failures) = st.login_failures.lock() {
                failures.0 = failures.0.saturating_add(1);
                failures.1 = std::time::Instant::now();
            }
            let msg = if deck::is_unauthorized(&e) {
                "Nextcloud rejected those credentials. Use an app password, not your login password."
            } else {
                "Could not reach Nextcloud. Check the server and try again."
            };
            Html(
                LoginTemplate {
                    error: msg.into(),
                    has_error: true,
                }
                .render()
                .unwrap(),
            )
            .into_response()
        }
    }
}

async fn logout(State(st): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Some(sid) = session_id(&headers) {
        if let Ok(mut sessions) = st.sessions.lock() {
            sessions.remove(&sid);
        }
    }
    (
        [(
            header::SET_COOKIE,
            "bridge_sid=; HttpOnly; Path=/; Max-Age=0".to_string(),
        )],
        Redirect::to("/login"),
    )
        .into_response()
}

async fn board_page(
    Extension(deck): Extension<Arc<Deck>>,
    Extension(user): Extension<String>,
    Path(board_id): Path<i64>,
) -> Response {
    let (board, stacks) = match deck.board(board_id).await {
        Ok(v) => v,
        Err(e) if deck::is_unauthorized(&e) => {
            return Redirect::to("/login").into_response();
        }
        Err(e) => return (StatusCode::BAD_GATEWAY, format!("Deck error: {e:#}")).into_response(),
    };
    let boards = deck.boards().await.unwrap_or_default();
    let data = json!({
        "board": {"id": board.id, "title": board.title},
        "stacks": stacks,
    });
    // Never let a card title containing "</script>" break out of the JSON island.
    let data_json = data.to_string().replace('<', "\\u003c");

    Html(
        BoardTemplate {
            board_id: board.id,
            board_title: board.title,
            boards,
            data_json,
            user,
        }
        .render()
        .unwrap(),
    )
    .into_response()
}

async fn api_board(Extension(deck): Extension<Arc<Deck>>, Path(board_id): Path<i64>) -> Response {
    match deck.board(board_id).await {
        Ok((board, stacks)) => Json(json!({"board": board, "stacks": stacks})).into_response(),
        Err(e) => deck_error(e),
    }
}

async fn api_create_card(
    Extension(deck): Extension<Arc<Deck>>,
    Path((board_id, stack_id)): Path<(i64, i64)>,
    Json(body): Json<NewCard>,
) -> Response {
    match deck
        .create_card(board_id, stack_id, body.title.trim(), &body.description)
        .await
    {
        Ok(c) => Json(c).into_response(),
        Err(e) => deck_error(e),
    }
}

async fn api_update_card(
    Extension(deck): Extension<Arc<Deck>>,
    Path((board_id, stack_id, card_id)): Path<(i64, i64, i64)>,
    Json(patch): Json<CardPatch>,
) -> Response {
    match deck.update_card(board_id, stack_id, card_id, patch).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => deck_error(e),
    }
}

async fn api_archive_card(
    Extension(deck): Extension<Arc<Deck>>,
    Path((board_id, stack_id, card_id)): Path<(i64, i64, i64)>,
    Json(_): Json<serde_json::Value>,
) -> Response {
    match deck.archive_card(board_id, stack_id, card_id).await {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => deck_error(e),
    }
}

async fn api_move_card(
    Extension(deck): Extension<Arc<Deck>>,
    Path((board_id, card_id)): Path<(i64, i64)>,
    Json(body): Json<MoveReq>,
) -> Response {
    match deck
        .move_card(board_id, body.target_stack, card_id, body.order)
        .await
    {
        Ok(_) => Json(json!({"ok": true})).into_response(),
        Err(e) => deck_error(e),
    }
}

async fn api_comments(Extension(deck): Extension<Arc<Deck>>, Path(card_id): Path<i64>) -> Response {
    match deck.comments(card_id).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => deck_error(e),
    }
}

async fn api_add_comment(
    Extension(deck): Extension<Arc<Deck>>,
    Path(card_id): Path<i64>,
    Json(body): Json<CommentReq>,
) -> Response {
    match deck.add_comment(card_id, &body.message).await {
        Ok(c) => Json(c).into_response(),
        Err(e) => deck_error(e),
    }
}

/// Render card markdown to HTML and sanitise it. Ammonia's default allowlist drops scripts,
/// event handlers, styles and javascript: URLs, so the result is safe to hand to innerHTML.
fn markdown_to_html(md: &str) -> String {
    use pulldown_cmark::{html, Options, Parser};
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    let mut out = String::with_capacity(md.len() + 128);
    html::push_html(&mut out, Parser::new_ext(md, opts));
    // pulldown-cmark emits <input type="checkbox" disabled> for task lists; ammonia's default
    // allowlist has no <input>, so "[x] done" would lose its checked state.
    let mut builder = ammonia::Builder::default();
    builder
        .add_tags(["input"])
        .add_tag_attributes("input", ["type", "checked", "disabled"]);
    builder.clean(&out).to_string()
}

async fn api_markdown(Json(body): Json<MarkdownReq>) -> Response {
    if body.text.len() > 64_000 {
        return (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": "description is too large to render" })),
        )
            .into_response();
    }
    match tokio::task::spawn_blocking(move || markdown_to_html(&body.text)).await {
        Ok(html) => Json(json!({ "html": html })).into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "markdown rendering failed" })),
        )
            .into_response(),
    }
}

/// Map a Deck failure to a response: 401 when the credentials are dead (so the browser can send
/// the user back to the login page), 502 for everything else.
fn deck_error(e: anyhow::Error) -> Response {
    if deck::is_unauthorized(&e) {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({"error": "deck_unauthorized"})),
        )
            .into_response()
    } else {
        (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": format!("{e:#}")})),
        )
            .into_response()
    }
}

fn random_token() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn markdown_renders_headings_bold_and_lists() {
        let html = markdown_to_html("# Title\n\nsome **bold** text\n\n- one\n- two\n");
        assert!(html.contains("<h1>Title</h1>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("<ul>"), "{html}");
        assert!(html.contains("<li>one</li>"), "{html}");
        assert!(html.contains("<li>two</li>"), "{html}");
    }

    #[test]
    fn markdown_strips_script_tags() {
        let html = markdown_to_html("hello\n\n<script>alert(1)</script>\n\nworld");
        assert!(!html.to_lowercase().contains("<script"), "{html}");
        assert!(!html.contains("alert(1)"), "{html}");
        assert!(html.contains("hello") && html.contains("world"), "{html}");
    }

    #[test]
    fn markdown_strips_javascript_href() {
        let html = markdown_to_html(
            "[click](javascript:alert(1)) and <a href=\"javascript:alert(2)\">raw</a>",
        );
        assert!(!html.to_lowercase().contains("javascript:"), "{html}");
        assert!(html.contains("click") && html.contains("raw"), "{html}");
    }

    #[test]
    fn markdown_task_list_keeps_checkbox_and_checked_state() {
        let html = markdown_to_html("- [x] done\n- [ ] todo\n");
        assert_eq!(html.matches("<input").count(), 2, "{html}");
        assert_eq!(html.matches("type=\"checkbox\"").count(), 2, "{html}");
        // Only the [x] item is checked, and it comes before the unchecked one.
        assert_eq!(html.matches("checked").count(), 1, "{html}");
        let checked = html.find("checked").unwrap();
        let done = html.find("done").unwrap();
        let todo = html.find("todo").unwrap();
        assert!(checked < done && done < todo, "{html}");
    }

    fn headers(host: &str, origin: Option<&str>) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::HOST, HeaderValue::from_str(host).unwrap());
        if let Some(o) = origin {
            h.insert(header::ORIGIN, HeaderValue::from_str(o).unwrap());
        }
        h
    }

    #[test]
    fn same_origin_accepts_matching_origin_and_host() {
        assert!(same_origin(&headers(
            "deck.example:8095",
            Some("http://deck.example:8095")
        )));
        assert!(same_origin(&headers(
            "deck.example",
            Some("https://DECK.example")
        )));
    }

    #[test]
    fn same_origin_rejects_mismatched_origin() {
        assert!(!same_origin(&headers(
            "deck.example",
            Some("https://evil.example")
        )));
        assert!(!same_origin(&headers(
            "deck.example:8095",
            Some("http://deck.example:9999")
        )));
        assert!(!same_origin(&headers("deck.example", Some("null"))));
    }

    #[test]
    fn same_origin_allows_missing_origin() {
        assert!(same_origin(&headers("deck.example", None)));
    }
}
