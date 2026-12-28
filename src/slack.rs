//! CE Slack integration account routes.
use crate::common::*;
use axum::http::StatusCode;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::HeaderMap,
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
};
use dashmap::DashMap;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2_compat::Sha256;
use sqlx::PgPool;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const SLACK_OAUTH_STATE_TTL: Duration = Duration::from_secs(15 * 60);
static SLACK_OAUTH_STATES: OnceLock<DashMap<String, Instant>> = OnceLock::new();

fn slack_oauth_states() -> &'static DashMap<String, Instant> {
    SLACK_OAUTH_STATES.get_or_init(DashMap::new)
}

fn slack_state_key(account_id: i64, user_id: i64, state: &str) -> String {
    format!("slack:oauth:{account_id}:{user_id}:{state}")
}

fn issue_slack_state(account_id: i64, user_id: i64) -> String {
    let store = slack_oauth_states();
    let now = Instant::now();
    store.retain(|_, expires_at| *expires_at > now);
    let state = hex::encode(rand::random::<[u8; 32]>());
    store.insert(
        slack_state_key(account_id, user_id, &state),
        now + SLACK_OAUTH_STATE_TTL,
    );
    state
}

fn consume_slack_state(account_id: i64, user_id: i64, state: Option<&str>) -> bool {
    let Some(state) = state else {
        return false;
    };
    if state.len() != 64
        || !state
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return false;
    }
    let key = slack_state_key(account_id, user_id, state);
    matches!(
        slack_oauth_states().remove(&key),
        Some((_, expires_at)) if expires_at > Instant::now()
    )
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/integrations/slack",
            post(create).patch(update).put(update).delete(destroy),
        )
        .route("/integrations/slack/auth", post(auth))
        .route("/integrations/slack/list_all_channels", get(channels))
        .route(
            "/integrations/hooks/{id}/process_event",
            post(process_event),
        )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/integrations/webhooks", post(slack_webhook))
        .route("/slack_uploads", get(slack_uploads_show))
}

async fn config(db: &PgPool, name: &str, default: &str) -> Result<String, ApiError> {
    let row: Option<(Value,)> =
        sqlx::query_as("SELECT serialized_value FROM installation_configs WHERE name=$1")
            .bind(name)
            .fetch_optional(db)
            .await?;
    let stored = row
        .and_then(|(v,)| {
            v.get("value")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    v.as_str()
                        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("value: ")))
                        .map(|s| s.trim().trim_matches('\'').trim_matches('"').to_owned())
                })
        })
        .filter(|s| !s.is_empty() && s != "null" && s != "~");
    Ok(stored
        .or_else(|| std::env::var(name).ok().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| default.to_owned()))
}

async fn slack(
    method: &str,
    params: &[(&str, &str)],
    token: Option<&str>,
) -> Result<Value, ApiError> {
    let base = std::env::var("SLACK_API_URL").unwrap_or_else(|_| "https://slack.com/api".into());
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().copied())
        .finish();
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|_| ApiError::bad("Slack request failed"))?;
    let mut req = client
        .post(format!("{}/{}", base.trim_end_matches('/'), method))
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body);
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let response = req
        .send()
        .await
        .map_err(|_| ApiError::bad("Slack request failed"))?;
    if !response.status().is_success() {
        return Err(ApiError::bad("Slack request failed"));
    }
    let text = response
        .text()
        .await
        .map_err(|_| ApiError::bad("Invalid Slack response"))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|_| ApiError::bad("Invalid Slack response"))?;
    if value["ok"] != true {
        return Err(ApiError::bad("Slack request failed"));
    }
    Ok(value)
}

#[derive(sqlx::FromRow)]
struct Hook {
    id: i64,
    inbox_id: Option<i32>,
    status: Option<i32>,
    reference_id: Option<String>,
    settings: Option<Value>,
    access_token: Option<String>,
}
async fn hook(db: &PgPool, account: i64) -> Result<Hook, ApiError> {
    Ok(sqlx::query_as("SELECT id,inbox_id,status,reference_id,settings,access_token FROM integrations_hooks WHERE account_id=$1 AND app_id='slack' ORDER BY id LIMIT 1").bind(account).fetch_one(db).await?)
}
fn hook_json(h: &Hook, account: i64, admin: bool) -> Value {
    let mut value = json!({"id":h.id,"app_id":"slack","status":h.status == Some(1),"inbox":null,"account_id":account,"hook_type":"account"});
    if admin {
        let settings = h.settings.as_ref().and_then(Value::as_object);
        let mut visible = serde_json::Map::new();
        for key in ["channel_name", "message_mode"] {
            if let Some(v) = settings.and_then(|s| s.get(key)) {
                visible.insert(key.into(), v.clone());
            }
        }
        value["settings"] = Value::Object(visible);
        value["reference_id"] = json!(h.reference_id);
    }
    value
}
pub(crate) async fn app(db: &PgPool, account: i64, admin: bool) -> Result<Value, ApiError> {
    let rows: Vec<Hook> = sqlx::query_as("SELECT id,inbox_id,status,reference_id,settings,access_token FROM integrations_hooks WHERE account_id=$1 AND app_id='slack' ORDER BY id").bind(account).fetch_all(db).await?;
    let mut hooks = Vec::new();
    for h in &rows {
        let mut v = hook_json(h, account, admin);
        if let Some(id) = h.inbox_id {
            let inbox: Option<(i32, String)> =
                sqlx::query_as("SELECT id,name FROM inboxes WHERE id=$1 AND account_id=$2")
                    .bind(id)
                    .bind(account)
                    .fetch_optional(db)
                    .await?;
            v["inbox"] = inbox
                .map(|(id, name)| json!({"id":id,"name":name}))
                .unwrap_or(Value::Null);
        }
        hooks.push(v);
    }
    let mut out = json!({"id":"slack","name":"Slack","description":"Integrate Pulsar with Slack to keep your team in sync. This integration allows you to receive notifications for new conversations and respond to them directly within Slack's interface.","short_description":"Receive notifications and respond to conversations directly in Slack.","enabled":!rows.is_empty(),"hooks":hooks});
    if admin {
        out["logo"] = json!("slack.png");
        out["i18n_key"] = json!("slack");
        out["hook_type"] = json!("account");
        out["allow_multiple_hooks"] = json!(false);
        out["visible_properties"] = json!(["channel_name", "message_mode"]);
        out["settings_json_schema"] = json!({"type":"object","properties":{"channel_name":{"type":"string"},"message_mode":{"type":"string","enum":["two_way","alert"]}}});
        out["action"] = Value::Null;
        out["button"] = Value::Null;
    }
    Ok(out)
}

async fn auth(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account)
        .await?
        .require_admin()?;
    let client_id = config(&st.db, "SLACK_CLIENT_ID", "").await?;
    let redirect = format!(
        "{}/app/accounts/{account}/settings/integrations/slack",
        std::env::var("FRONTEND_URL")
            .unwrap_or_default()
            .trim_end_matches('/')
    );
    let state = issue_slack_state(account, user.id);
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(
            "scope",
            "commands,chat:write,channels:read,channels:manage,channels:join,groups:read,groups:write,im:write,mpim:write,users:read,users:read.email,chat:write.customize,channels:history,groups:history,mpim:history,im:history,files:read,files:write",
        )
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("state", &state)
        .finish();
    Ok(Json(json!({
        "url": format!("https://slack.com/oauth/v2/authorize?{query}")
    })))
}

async fn create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account)
        .await?
        .require_admin()?;
    if !consume_slack_state(account, user.id, body["state"].as_str()) {
        return Err(ApiError::bad(
            "The Slack connection attempt could not be verified. Click Connect to try again.",
        ));
    }
    let code = body["code"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Code is required"))?;
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM integrations_hooks WHERE account_id=$1 AND app_id='slack')",
    )
    .bind(account)
    .fetch_one(&st.db)
    .await?
    {
        return Err(ApiError::bad("App has already been taken"));
    }
    let inbox = body["inbox_id"].as_i64();
    if let Some(id) = inbox {
        if !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM inboxes WHERE id=$1 AND account_id=$2)",
        )
        .bind(id)
        .bind(account)
        .fetch_one(&st.db)
        .await?
        {
            return Err(ApiError::not_found());
        }
    }
    let id = config(&st.db, "SLACK_CLIENT_ID", "TEST_CLIENT_ID").await?;
    let secret = config(&st.db, "SLACK_CLIENT_SECRET", "TEST_CLIENT_SECRET").await?;
    let redirect = format!(
        "{}/app/accounts/{account}/settings/integrations/slack",
        std::env::var("FRONTEND_URL")
            .unwrap_or_default()
            .trim_end_matches('/')
    );
    let response = slack(
        "oauth.v2.access",
        &[
            ("client_id", &id),
            ("client_secret", &secret),
            ("code", code),
            ("redirect_uri", &redirect),
        ],
        None,
    )
    .await?;
    let token = response["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Invalid Slack response"))?;
    let team_id = response["team"]["id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Slack workspace ID is missing"))?;
    let encrypted = crate::ar_encryption::encrypt_deterministic(token)?;
    if encrypted.len() > 255 {
        return Err(ApiError::bad("Slack token is too long"));
    }
    sqlx::query("INSERT INTO integrations_hooks (account_id,app_id,inbox_id,hook_type,status,access_token,settings,created_at,updated_at) VALUES ($1,'slack',$2,0,0,$3,$4,NOW(),NOW())").bind(account).bind(inbox).bind(encrypted).bind(json!({"team_id": team_id})).execute(&st.db).await?;
    Ok(Json(app(&st.db, account, true).await?))
}
async fn channel_list(h: &Hook) -> Result<Vec<Value>, ApiError> {
    let token = crate::ar_encryption::decrypt_deterministic(
        h.access_token
            .as_deref()
            .ok_or_else(|| ApiError::bad("Missing Slack token"))?,
    )?;
    let mut all = Vec::new();
    for kind in ["private_channel", "public_channel"] {
        let mut cursor = String::new();
        loop {
            let result = slack(
                "conversations.list",
                &[
                    ("types", kind),
                    ("exclude_archived", "true"),
                    ("limit", "1000"),
                    ("cursor", &cursor),
                ],
                Some(&token),
            )
            .await?;
            all.extend(
                result["channels"]
                    .as_array()
                    .ok_or_else(|| ApiError::bad("Invalid Slack response"))?
                    .iter()
                    .cloned(),
            );
            let next = result["response_metadata"]["next_cursor"]
                .as_str()
                .unwrap_or("");
            if next.is_empty() {
                break;
            }
            if next == cursor {
                return Err(ApiError::bad("Invalid Slack pagination"));
            }
            cursor = next.to_owned();
        }
    }
    Ok(all)
}
async fn channels(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account)
        .await?
        .require_admin()?;
    let h = hook(&st.db, account).await?;
    Ok(Json(json!(
        channel_list(&h)
            .await?
            .iter()
            .map(|c| json!({"id":c["id"],"name":c["name"],"is_private":c["is_private"]}))
            .collect::<Vec<_>>()
    )))
}
async fn update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account)
        .await?
        .require_admin()?;
    let h = hook(&st.db, account).await?;
    if let Some(mode) = body["message_mode"].as_str().filter(|s| !s.is_empty()) {
        if !["alert", "two_way"].contains(&mode) {
            return Err(ApiError::bad("Invalid settings data"));
        }
        sqlx::query("UPDATE integrations_hooks SET settings=COALESCE(settings,'{}'::jsonb) || jsonb_build_object('message_mode',$1::text), updated_at=NOW() WHERE id=$2 AND account_id=$3").bind(mode).bind(h.id).bind(account).execute(&st.db).await?;
    } else {
        let reference = body["reference_id"].as_str().unwrap_or("");
        let channels = channel_list(&h).await?;
        let channel = channels
            .iter()
            .find(|c| c["id"].as_str() == Some(reference))
            .ok_or_else(|| ApiError::bad("Invalid slack channel. Please try again"))?;
        if channel["is_private"] == false {
            let token = crate::ar_encryption::decrypt_deterministic(
                h.access_token
                    .as_deref()
                    .ok_or_else(|| ApiError::bad("Missing Slack token"))?,
            )?;
            slack(
                "conversations.join",
                &[("channel", reference)],
                Some(&token),
            )
            .await?;
        }
        let name = channel["name"]
            .as_str()
            .ok_or_else(|| ApiError::bad("Invalid Slack response"))?;
        sqlx::query("UPDATE integrations_hooks SET reference_id=$1,settings=COALESCE(settings,'{}'::jsonb) || jsonb_build_object('channel_name',$2::text),status=1,updated_at=NOW() WHERE id=$3 AND account_id=$4").bind(reference).bind(name).bind(h.id).bind(account).execute(&st.db).await?;
    }
    Ok(Json(app(&st.db, account, true).await?))
}
async fn destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_account(&st.db, &user, account)
        .await?
        .require_admin()?;
    let h = hook(&st.db, account).await?;
    sqlx::query("DELETE FROM integrations_hooks WHERE id=$1 AND account_id=$2")
        .bind(h.id)
        .bind(account)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::OK)
}
async fn process_event(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account)
        .await?
        .require_admin()?;
    let app_id: (String,) =
        sqlx::query_as("SELECT app_id FROM integrations_hooks WHERE id=$1 AND account_id=$2")
            .bind(id)
            .bind(account)
            .fetch_one(&st.db)
            .await?;
    if app_id.0 == "stripe" {
        return Err(ApiError::not_found());
    }
    Err(ApiError::bad("No processor found"))
}

fn verify_slack_sig(secret: &str, headers: &HeaderMap, body: &[u8]) -> bool {
    if secret.trim().is_empty() {
        return false;
    }
    let Some(ts) = headers
        .get("x-slack-request-timestamp")
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    if ts
        .parse::<i64>()
        .ok()
        .is_none_or(|ts| chrono::Utc::now().timestamp().abs_diff(ts) > 300)
    {
        return false;
    }
    let Some(sig) = headers
        .get("x-slack-signature")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("v0="))
        .and_then(|h| hex::decode(h).ok())
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(b"v0:");
    mac.update(ts.as_bytes());
    mac.update(b":");
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}

fn unique_slack_conversation(ids: &[i64]) -> Option<i64> {
    match ids {
        [id] => Some(*id),
        _ => None,
    }
}

/// POST /api/v1/integrations/webhooks (Slack Events API intake & url_verification)
async fn slack_webhook(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse, ApiError> {
    let signing_secret = config(&st.db, "SLACK_SIGNING_SECRET", "")
        .await
        .unwrap_or_default();
    if signing_secret.is_empty() {
        tracing::warn!("[SLACK] Rejected Slack webhook: SLACK_SIGNING_SECRET is not configured");
        return Err(ApiError::unauthorized());
    }
    if !verify_slack_sig(&signing_secret, &headers, &body) {
        return Err(ApiError::unauthorized());
    }
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if payload["type"].as_str() == Some("url_verification") {
        return Ok(Json(json!({ "challenge": payload["challenge"] })));
    }
    if payload["type"].as_str() == Some("event_callback") {
        let ev = &payload["event"];
        let is_bot = ev["bot_id"].is_string() || ev["subtype"].as_str() == Some("bot_message");
        if ev["type"].as_str() == Some("message") && !is_bot {
            let text = ev["text"].as_str().unwrap_or("").trim();
            let thread_ts = ev["thread_ts"]
                .as_str()
                .or_else(|| ev["ts"].as_str())
                .unwrap_or("");
            let team_id = payload["team_id"].as_str().unwrap_or("");
            let channel = ev["channel"].as_str().unwrap_or("");
            if !text.is_empty()
                && !thread_ts.is_empty()
                && !team_id.is_empty()
                && !channel.is_empty()
            {
                let conv_ids: Vec<i64> = sqlx::query_scalar(
                    "SELECT DISTINCT c.id::bigint FROM conversations c
                     JOIN integrations_hooks h ON h.account_id = c.account_id
                     WHERE h.app_id = 'slack' AND h.status = 1
                       AND h.settings->>'team_id' = $2 AND h.reference_id = $3
                       AND (h.inbox_id IS NULL OR h.inbox_id = c.inbox_id)
                       AND (c.identifier = $1 OR c.additional_attributes->>'slack_thread_ts' = $1)
                     LIMIT 2",
                )
                .bind(thread_ts)
                .bind(team_id)
                .bind(channel)
                .fetch_all(&st.db)
                .await?;
                if let Some(cid) = unique_slack_conversation(&conv_ids)
                    && let Ok(conv) = crate::conversations::reload(&st.db, cid).await
                {
                    let _ = crate::conversations::insert_message(
                        &st,
                        &conv,
                        None,
                        text,
                        1,
                        false,
                        0,
                        json!({}),
                        ev["client_msg_id"].as_str(),
                    )
                    .await;
                }
            }
        }
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(serde::Deserialize, Default)]
struct SlackUploadQuery {
    blob_key: Option<String>,
    sender_type: Option<String>,
}

async fn slack_uploads_show(
    State(st): State<AppState>,
    Query(q): Query<SlackUploadQuery>,
) -> Response {
    if let Some(key) = q
        .blob_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(Some((id, filename))) = sqlx::query_as::<_, (i64, String)>(
            "SELECT id::bigint, filename FROM active_storage_blobs WHERE key = $1 LIMIT 1",
        )
        .bind(key)
        .fetch_optional(&st.db)
        .await
    {
        return Redirect::temporary(&crate::storage::blob_url(id, &filename)).into_response();
    }
    let sender = q
        .sender_type
        .as_deref()
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or("agent");
    Redirect::temporary(&format!("/integrations/slack/{sender}.png")).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slack_oauth_state_is_single_use_and_scoped() {
        let state = issue_slack_state(10, 20);
        assert_eq!(state.len(), 64);
        assert!(!consume_slack_state(10, 21, Some(&state)));
        assert!(!consume_slack_state(11, 20, Some(&state)));
        assert!(!consume_slack_state(10, 20, Some("not-a-64-hex-state")));
        assert!(consume_slack_state(10, 20, Some(&state)));
        assert!(!consume_slack_state(10, 20, Some(&state)));
    }
}

#[cfg(test)]
mod webhook_security_tests {
    use super::*;
    #[test]
    fn slack_conversation_lookup_rejects_ambiguity() {
        assert_eq!(unique_slack_conversation(&[]), None);
        assert_eq!(unique_slack_conversation(&[7]), Some(7));
        assert_eq!(unique_slack_conversation(&[7, 8]), None);
    }
    #[test]
    fn slack_signature_rejects_stale_and_empty_secret() {
        let body = b"{}";
        let timestamp = chrono::Utc::now().timestamp().to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(b"secret").unwrap();
        mac.update(format!("v0:{timestamp}:").as_bytes());
        mac.update(body);
        let mut headers = HeaderMap::new();
        headers.insert("x-slack-request-timestamp", timestamp.parse().unwrap());
        headers.insert(
            "x-slack-signature",
            format!("v0={}", hex::encode(mac.finalize().into_bytes()))
                .parse()
                .unwrap(),
        );
        assert!(verify_slack_sig("secret", &headers, body));
        assert!(!verify_slack_sig("", &headers, body));
        headers.insert("x-slack-request-timestamp", "1".parse().unwrap());
        let mut stale = Hmac::<Sha256>::new_from_slice(b"secret").unwrap();
        stale.update(b"v0:1:");
        stale.update(body);
        headers.insert(
            "x-slack-signature",
            format!("v0={}", hex::encode(stale.finalize().into_bytes()))
                .parse()
                .unwrap(),
        );
        assert!(!verify_slack_sig("secret", &headers, body));
    }
}
