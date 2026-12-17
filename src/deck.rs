//! Minimal Nextcloud Deck client.
//!
//! Everything here is a thin wrapper over the public Deck v1.0 REST API. The one non-obvious
//! behaviour, discovered the hard way and relied on by the UI: moving a card between stacks is
//! `PUT /stacks/{TARGET}/cards/{id}/reorder` with just `{"order": n}`. The target stack belongs in
//! the URL; `stackId` in the body is accepted and silently ignored.

use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct Deck {
    http: Client,
    base: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Board {
    pub id: i64,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Label {
    pub id: i64,
    pub title: String,
    pub color: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Card {
    pub id: i64,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub order: i64,
    #[serde(default)]
    pub stack_id: i64,
    #[serde(default)]
    pub duedate: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<Label>>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub comments_count: Option<i64>,
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub last_modified: Option<i64>,
    /// Deck returns this as a plain string on some endpoints and as
    /// {"primaryKey","uid","displayname"} on others. Accept both.
    #[serde(default)]
    pub owner: Option<serde_json::Value>,
    #[serde(default)]
    pub startdate: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stack {
    pub id: i64,
    pub title: String,
    #[serde(default)]
    pub order: i64,
    #[serde(default)]
    pub board_id: i64,
    #[serde(default)]
    pub cards: Vec<Card>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: i64,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub actor_id: Option<String>,
    #[serde(default)]
    pub creation_date_time: Option<String>,
}

impl Deck {
    pub fn new(base: String, user: String, token: String) -> Result<Self> {
        Ok(Self {
            http: http_with_auth(user, token)?,
            base: base.trim_end_matches('/').to_string(),
        })
    }

    /// Deck's JSON API ("api/v1.0") - boards, stacks, cards.
    fn url(&self, path: &str) -> String {
        format!("{}/index.php/apps/deck/api/v1.0{}", self.base, path)
    }

    /// Deck's OCS surface - comments live only here.
    fn ocs(&self, path: &str) -> String {
        format!("{}/ocs/v2.php/apps/deck/api/v1.0{}", self.base, path)
    }

    async fn check(&self, resp: reqwest::Response) -> Result<reqwest::Response> {
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let body = resp.text().await.unwrap_or_default();
        Err(DeckHttpError { status, body }.into())
    }

    pub async fn boards(&self) -> Result<Vec<Board>> {
        let r = self
            .check(self.http.get(self.url("/boards")).send().await?)
            .await?;
        Ok(r.json().await?)
    }

    /// A board plus every stack and its cards. One call: `/boards/{id}/stacks` already
    /// returns stacks with their cards.
    pub async fn board(&self, board_id: i64) -> Result<(Board, Vec<Stack>)> {
        let r = self
            .check(
                self.http
                    .get(self.url(&format!("/boards/{board_id}")))
                    .send()
                    .await?,
            )
            .await?;
        let board: Board = r.json().await?;
        let r = self
            .check(
                self.http
                    .get(self.url(&format!("/boards/{board_id}/stacks")))
                    .send()
                    .await?,
            )
            .await?;
        let mut stacks: Vec<Stack> = r.json().await?;
        // Deck's `order` is what the user sees; sorting by id silently reorders lists.
        stacks.sort_by_key(|s| (s.order, s.id));
        for stack in &mut stacks {
            stack.cards.retain(|c| !c.archived);
            stack.cards.sort_by_key(|c| c.order);
        }
        Ok((board, stacks))
    }

    #[allow(dead_code)]
    pub async fn card(&self, board_id: i64, stack_id: i64, card_id: i64) -> Result<Card> {
        let r = self
            .check(
                self.http
                    .get(self.url(&format!(
                        "/boards/{board_id}/stacks/{stack_id}/cards/{card_id}"
                    )))
                    .send()
                    .await?,
            )
            .await?;
        Ok(r.json().await?)
    }

    pub async fn create_card(
        &self,
        board_id: i64,
        stack_id: i64,
        title: &str,
        description: &str,
    ) -> Result<Card> {
        let body = serde_json::json!({
            "title": title,
            "description": description,
            "type": "plain",
            "order": 999,
        });
        let r = self
            .check(
                self.http
                    .post(self.url(&format!("/boards/{board_id}/stacks/{stack_id}/cards")))
                    .json(&body)
                    .send()
                    .await?,
            )
            .await?;
        Ok(r.json().await?)
    }

    /// Deck's update handler wants the whole card back, so read-merge-write.
    ///
    /// The stack in the URL is authoritative for Deck, so a client that loaded the board before
    /// the card moved would yank it back. Resolve the card's current stack first.
    pub async fn update_card(
        &self,
        board_id: i64,
        stack_id: i64,
        card_id: i64,
        patch: CardPatch,
    ) -> Result<Card> {
        // Deck answers a card GET from a stale stack path, so the URL can never be trusted to say
        // where the card actually lives. Look it up on the board instead.
        let _ = stack_id;
        let (_board, stacks) = self.board(board_id).await?;
        let (current_stack, mut card) = match stacks.iter().find_map(|s| {
            s.cards
                .iter()
                .find(|c| c.id == card_id)
                .map(|c| (s.id, c.clone()))
        }) {
            Some(found) => found,
            None => return Err(anyhow!("card {card_id} is not on board {board_id}")),
        };
        if let Some(t) = patch.title {
            card.title = t;
        }
        if let Some(d) = patch.description {
            card.description = Some(d);
        }
        if let Some(d) = patch.duedate {
            card.duedate = if d.is_empty() { None } else { Some(d) };
        }
        // CardApiController::update requires title, type AND owner; omitting owner is a 400.
        let body = serde_json::json!({
            "title": card.title,
            "description": card.description.unwrap_or_default(),
            "type": "plain",
            "order": card.order,
            "duedate": card.duedate,
            "startdate": card.startdate,
            "owner": owner_uid(card.owner.as_ref()),
        });
        let r = self
            .check(
                self.http
                    .put(self.url(&format!(
                        "/boards/{board_id}/stacks/{current_stack}/cards/{card_id}"
                    )))
                    .json(&body)
                    .send()
                    .await?,
            )
            .await?;
        Ok(r.json().await?)
    }

    /// Move a card to `target_stack` at `order`. The target stack goes in the URL and the board
    /// is part of the path: `/boards/{board}/stacks/{target}/cards/{card}/reorder`.
    pub async fn move_card(
        &self,
        board_id: i64,
        target_stack: i64,
        card_id: i64,
        order: i64,
    ) -> Result<()> {
        let body = serde_json::json!({ "order": order });
        self.check(
            self.http
                .put(self.url(&format!(
                    "/boards/{board_id}/stacks/{target_stack}/cards/{card_id}/reorder"
                )))
                .json(&body)
                .send()
                .await?,
        )
        .await?;
        Ok(())
    }

    pub async fn archive_card(&self, board_id: i64, stack_id: i64, card_id: i64) -> Result<()> {
        self.check(
            self.http
                .put(self.url(&format!(
                    "/boards/{board_id}/stacks/{stack_id}/cards/{card_id}/archive"
                )))
                .json(&serde_json::json!({}))
                .send()
                .await?,
        )
        .await?;
        Ok(())
    }

    pub async fn comments(&self, card_id: i64) -> Result<Vec<Comment>> {
        let r = self
            .check(
                self.http
                    .get(self.ocs(&format!("/cards/{card_id}/comments?limit=200")))
                    .header("Accept", "application/json")
                    .header("OCS-APIRequest", "true")
                    .send()
                    .await?,
            )
            .await?;
        let wrapped: Ocs<Vec<Comment>> = r.json().await?;
        Ok(wrapped.ocs.data)
    }

    pub async fn add_comment(&self, card_id: i64, message: &str) -> Result<Comment> {
        // Deck caps comments at 1000 chars; keep a margin so a rejected write is never a surprise.
        let msg: String = message.chars().take(950).collect();
        let r = self
            .check(
                self.http
                    .post(self.ocs(&format!("/cards/{card_id}/comments")))
                    .header("Accept", "application/json")
                    .header("OCS-APIRequest", "true")
                    .json(&serde_json::json!({ "message": msg }))
                    .send()
                    .await?,
            )
            .await?;
        let wrapped: Ocs<Comment> = r.json().await?;
        Ok(wrapped.ocs.data)
    }
}

#[derive(Debug, Deserialize)]
pub struct Ocs<T> {
    pub ocs: OcsBody<T>,
}

#[derive(Debug, Deserialize)]
pub struct OcsBody<T> {
    pub data: T,
}

/// Deck answered a request with a non-success HTTP status.
#[derive(Debug)]
pub struct DeckHttpError {
    pub status: reqwest::StatusCode,
    pub body: String,
}

impl std::fmt::Display for DeckHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "deck API {}: {}",
            self.status,
            self.body.chars().take(200).collect::<String>()
        )
    }
}

impl std::error::Error for DeckHttpError {}

/// True when Deck rejected the credentials (expired/revoked app password).
pub fn is_unauthorized(e: &anyhow::Error) -> bool {
    e.downcast_ref::<DeckHttpError>()
        .is_some_and(|err| err.status == reqwest::StatusCode::UNAUTHORIZED)
}

fn owner_uid(owner: Option<&serde_json::Value>) -> String {
    match owner {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Object(m)) => m
            .get("uid")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct CardPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub duedate: Option<String>,
}

fn http_with_auth(user: String, token: String) -> Result<Client> {
    use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, USER_AGENT};
    let mut headers = HeaderMap::new();
    let raw = format!("{user}:{token}");
    let encoded = base64_encode(raw.as_bytes());
    headers.insert(
        AUTHORIZATION,
        HeaderValue::from_str(&format!("Basic {encoded}")).context("invalid credentials")?,
    );
    headers.insert(USER_AGENT, HeaderValue::from_static("deck-bridge/0.1"));
    Client::builder()
        .default_headers(headers)
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .context("building authenticated client")
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http_error(status: reqwest::StatusCode, body: &str) -> anyhow::Error {
        DeckHttpError {
            status,
            body: body.to_string(),
        }
        .into()
    }

    #[test]
    fn is_unauthorized_detects_401() {
        let e = http_error(reqwest::StatusCode::UNAUTHORIZED, "bad app password");
        assert!(is_unauthorized(&e));
        assert_eq!(e.to_string(), "deck API 401 Unauthorized: bad app password");
    }

    #[test]
    fn is_unauthorized_false_for_500() {
        let e = http_error(reqwest::StatusCode::INTERNAL_SERVER_ERROR, "boom");
        assert!(!is_unauthorized(&e));
    }

    #[test]
    fn is_unauthorized_ignores_401_in_another_status_body() {
        // Archiving card #401 makes an open card's save fail with a 404 body that names card 401.
        let e = http_error(reqwest::StatusCode::NOT_FOUND, "card 401 is not on board 7");
        assert!(!is_unauthorized(&e));
        let e = http_error(reqwest::StatusCode::BAD_REQUEST, "401 Unauthorized");
        assert!(!is_unauthorized(&e));
        // Plain text errors do not carry a status and must not log the user out either.
        assert!(!is_unauthorized(&anyhow!(
            "deck API 404 NotFound: card 401 is not on board 7"
        )));
    }

    #[test]
    fn card_patch_with_one_field_leaves_others_none() {
        let p: CardPatch = serde_json::from_str(r#"{"title":"New title"}"#).unwrap();
        assert_eq!(p.title.as_deref(), Some("New title"));
        assert!(p.description.is_none());
        assert!(p.duedate.is_none());

        let p: CardPatch = serde_json::from_str(r#"{"description":""}"#).unwrap();
        assert!(p.title.is_none());
        assert_eq!(p.description.as_deref(), Some(""));
        assert!(p.duedate.is_none());

        let p: CardPatch =
            serde_json::from_str(r#"{"duedate":"2026-12-09T12:00:00.000Z"}"#).unwrap();
        assert!(p.title.is_none());
        assert!(p.description.is_none());
        assert_eq!(p.duedate.as_deref(), Some("2026-12-09T12:00:00.000Z"));

        let p: CardPatch = serde_json::from_str("{}").unwrap();
        assert!(p.title.is_none() && p.description.is_none() && p.duedate.is_none());
    }
}
