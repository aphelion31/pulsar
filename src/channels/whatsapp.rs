//! WhatsApp Cloud webhooks, provider operations and outbound delivery.
use crate::tenant::Db;
use crate::{
    common::{ApiError, ApiResult, AppState, CurrentUser, require_account},
    conversations::{ATTACHMENTS_KEY, insert_message, reload},
    events::Event,
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use dashmap::DashMap;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2_compat::Sha256;
use sqlx::Row;
use std::sync::{Arc, OnceLock};

static WHATSAPP_DEDUP: OnceLock<DashMap<(i64, String), ()>> = OnceLock::new();
static WHATSAPP_SENDER_LOCKS: OnceLock<DashMap<(i64, String), Arc<tokio::sync::Mutex<()>>>> =
    OnceLock::new();

fn whatsapp_dedup() -> &'static DashMap<(i64, String), ()> {
    WHATSAPP_DEDUP.get_or_init(DashMap::new)
}

fn whatsapp_sender_lock(inbox: i64, from: &str) -> Arc<tokio::sync::Mutex<()>> {
    whatsapp_sender_locks()
        .entry((inbox, from.to_owned()))
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

fn whatsapp_sender_locks() -> &'static DashMap<(i64, String), Arc<tokio::sync::Mutex<()>>> {
    WHATSAPP_SENDER_LOCKS.get_or_init(DashMap::new)
}

fn whatsapp_sender_lock_timeout() -> std::time::Duration {
    let ms = std::env::var("WHATSAPP_SENDER_LOCK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30_000);
    std::time::Duration::from_millis(ms)
}

struct DedupGuard {
    key: (i64, String),
    released: bool,
}

impl DedupGuard {
    fn acquire(inbox: i64, source_id: &str) -> Option<Self> {
        let key = (inbox, source_id.to_owned());
        match whatsapp_dedup().entry(key.clone()) {
            dashmap::mapref::entry::Entry::Occupied(_) => None,
            dashmap::mapref::entry::Entry::Vacant(v) => {
                v.insert(());
                Some(Self {
                    key,
                    released: false,
                })
            }
        }
    }

    fn release(&mut self) {
        if !self.released {
            whatsapp_dedup().remove(&self.key);
            self.released = true;
        }
    }
}

impl Drop for DedupGuard {
    fn drop(&mut self) {
        self.release();
    }
}

fn base() -> String {
    std::env::var("WHATSAPP_CLOUD_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://graph.facebook.com".into())
        .trim_end_matches('/')
        .to_owned()
}
fn field<'a>(v: &'a Value, k: &str) -> Result<&'a str, ApiError> {
    v[k].as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad(format!("{k} can't be blank")))
}
fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
fn verify(secret: &str, signature: &str, body: &[u8]) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(sig) = signature
        .strip_prefix("sha256=")
        .and_then(|s| hex::decode(s).ok())
    else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&sig).is_ok()
}
pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/webhooks/whatsapp/{phone_number}",
        get(verify_webhook).post(webhook),
    )
}
pub fn account_routes() -> Router<AppState> {
    Router::new()
        .route("/channels/whatsapp_channel", post(create))
        .route("/whatsapp/authorization", post(embedded_authorization))
        .route("/whatsapp/manual/preview", post(manual_preview))
        .route("/whatsapp/manual/connect", post(manual_connect))
        .route(
            "/whatsapp/manual/{inbox_id}/webhook_status",
            get(manual_webhook_status),
        )
        .route(
            "/whatsapp/manual/{inbox_id}/setup_webhook",
            post(manual_setup_webhook),
        )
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
    let ch = body
        .get("whatsapp_channel")
        .filter(|v| v.is_object())
        .unwrap_or(&body);
    let name = field(ch, "name").or_else(|_| field(&body, "name"))?;
    let phone = field(ch, "phone_number")?;
    let mut config = ch["provider_config"].clone();
    if ch["provider"].as_str().unwrap_or("whatsapp_cloud") != "whatsapp_cloud" {
        return Err(ApiError::bad("Unsupported WhatsApp provider"));
    }
    for key in [
        "api_key",
        "app_secret",
        "phone_number_id",
        "business_account_id",
    ] {
        field(&config, key)?;
    }
    for key in ["phone_number_id", "business_account_id"] {
        if !safe_id(field(&config, key)?) {
            return Err(ApiError::bad("Invalid provider ID"));
        }
    }
    if config["webhook_verify_token"]
        .as_str()
        .is_none_or(str::is_empty)
    {
        config["webhook_verify_token"] = json!(uuid::Uuid::new_v4().simple().to_string());
    }
    let mut tx = st.db.begin().await?;
    crate::inboxes::lock_and_check_inbox_limit(&mut tx, account).await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO channel_whatsapp (account_id, phone_number, provider, provider_config, created_at, updated_at) VALUES ($1, $2, 'whatsapp_cloud', $3, now(), now()) RETURNING id").bind(account as i32).bind(phone).bind(&config).fetch_one(&mut *tx).await?;
    let inbox: i64 = sqlx::query_scalar("INSERT INTO inboxes (channel_id, account_id, name, channel_type, created_at, updated_at) VALUES ($1, $2, $3, 'Channel::Whatsapp', now(), now()) RETURNING id::bigint").bind(id).bind(account).bind(name).fetch_one(&mut *tx).await?;
    sqlx::query("INSERT INTO inbox_members (user_id, inbox_id, created_at, updated_at) VALUES ($1, $2, now(), now())").bind(user.id).bind(inbox).execute(&mut *tx).await?;
    tx.commit().await?;
    st.hub.invalidate_cache(account, "inbox");
    let mut result = crate::inboxes::inbox_json(&st.db, account, inbox, true).await?;
    result["provider"] = json!("whatsapp_cloud");
    result["provider_config"] = crate::inboxes::hide_app_secret(Some(config)).into();
    result["message_templates"] = json!([]);
    result["reauthorization_required"] = json!(false);
    Ok(Json(result))
}
async fn config(db: &Db, id: i64) -> Result<Value, ApiError> {
    Ok(sqlx::query_scalar("SELECT provider_config FROM channel_whatsapp WHERE id = $1 AND provider = 'whatsapp_cloud'").bind(id).fetch_optional(db).await?.ok_or_else(ApiError::not_found)?)
}
const MESSAGING_ACCOUNT_FIELDS: [&str; 3] = ["messages", "calls", "smb_message_echoes"];
const NOT_A_MESSAGING_ACCOUNT_SUBCODE: i64 = 2_388_339;
const MESSAGING_SCOPE: &str = "whatsapp_business_messaging";

pub(crate) fn insert_messaging_account_id(payload: &mut Value, cfg: &Value) {
    if let Some(id) = cfg["messaging_account_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("messaging_account_id".into(), json!(id));
    }
}

async fn channel(db: &Db, phone: &str) -> Result<Option<sqlx::postgres::PgRow>, ApiError> {
    Ok(sqlx::query("SELECT w.id::bigint AS channel_id, w.provider_config, i.id::bigint AS inbox_id, i.account_id::bigint AS account_id, i.lock_to_single_conversation FROM channel_whatsapp w JOIN inboxes i ON i.channel_id = w.id AND i.account_id = w.account_id AND i.channel_type = 'Channel::Whatsapp' WHERE w.phone_number = $1 AND w.provider = 'whatsapp_cloud'").bind(phone).fetch_optional(db).await?)
}
async fn verify_webhook(
    State(st): State<AppState>,
    Path(phone): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let Some(row) = channel(&st.db, &phone).await? else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let cfg: Value = row.try_get("provider_config")?;
    let expected = cfg["webhook_verify_token"].as_str().unwrap_or("");
    if q.get("hub.mode").map(String::as_str) != Some("subscribe")
        || expected.is_empty()
        || !q
            .get("hub.verify_token")
            .is_some_and(|token| crate::mfa::ct_eq(token.as_bytes(), expected.as_bytes()))
    {
        return Ok(StatusCode::FORBIDDEN.into_response());
    }
    Ok(q.get("hub.challenge")
        .cloned()
        .unwrap_or_default()
        .into_response())
}
async fn webhook(
    State(st): State<AppState>,
    Path(phone): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let Some(row) = channel(&st.db, &phone).await? else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    let cfg: Value = row.try_get("provider_config")?;
    let secret = match cfg["app_secret"].as_str().filter(|s| !s.trim().is_empty()) {
        Some(s) => s.to_owned(),
        // Inboxes migrated from Chatwoot have no per-channel secret.
        None => whatsapp_config_str(&st.db, "WHATSAPP_APP_SECRET")
            .await
            .unwrap_or_default(),
    };
    if secret.is_empty() {
        tracing::warn!(
            phone,
            "WhatsApp webhook rejected: set WHATSAPP_APP_SECRET or provider_config.app_secret"
        );
    }
    if !verify(
        &secret,
        headers
            .get("x-hub-signature-256")
            .and_then(|v| v.to_str().ok())
            .unwrap_or(""),
        &body,
    ) {
        return Ok(StatusCode::UNAUTHORIZED.into_response());
    }
    let payload: Value =
        serde_json::from_slice(&body).map_err(|_| ApiError::bad("Invalid JSON"))?;
    let inbox: i64 = row.try_get("inbox_id")?;
    let account: i64 = row.try_get("account_id")?;
    let channel_id: i64 = row.try_get("channel_id")?;
    let locked: bool = row.try_get("lock_to_single_conversation")?;
    if payload["object"].as_str() == Some("whatsapp_business_account")
        && let Some(entry0) = payload["entry"].as_array().and_then(|a| a.first())
        && let Some(field_name) = entry0["changes"]
            .as_array()
            .and_then(|c| c.first())
            .and_then(|c| c["field"].as_str())
        && MESSAGING_ACCOUNT_FIELDS.contains(&field_name)
        && let Some(entry_id) = entry0["id"].as_str().filter(|id| safe_id(id))
    {
        track_messaging_account(&st.db, account, channel_id, &cfg, entry_id).await;
    }
    for entry in payload["entry"].as_array().into_iter().flatten() {
        for change in entry["changes"].as_array().into_iter().flatten() {
            let v = &change["value"];
            // The signed endpoint must not process events for another phone ID.
            if v["metadata"]["phone_number_id"]
                .as_str()
                .is_some_and(|id| Some(id) != cfg["phone_number_id"].as_str())
            {
                continue;
            }
            for status in v["statuses"].as_array().into_iter().flatten() {
                process_status(&st, account, inbox, status).await?;
            }
            // Coexistence: messages sent from the WhatsApp Business app.
            let echo = change["field"] == "smb_message_echoes";
            let key = if echo { "message_echoes" } else { "messages" };
            for msg in v[key].as_array().into_iter().flatten() {
                if msg["type"] == "system" {
                    rotate_identifiers(&st.db, account, inbox, &msg["system"]).await?;
                    continue;
                }
                let ids = peer_ids(msg, v, echo);
                let (Some(msg_id), Some(from)) = (msg["id"].as_str(), ids.first()) else {
                    continue;
                };
                let Some(mut dedup) = DedupGuard::acquire(inbox, msg_id) else {
                    continue;
                };
                let lock_arc = whatsapp_sender_lock(inbox, from);
                let mut _sender_guard = None;
                let existing_conversation_only = match tokio::time::timeout(
                    whatsapp_sender_lock_timeout(),
                    lock_arc.clone().lock_owned(),
                )
                .await
                {
                    Ok(guard) => {
                        _sender_guard = Some(guard);
                        false
                    }
                    Err(_) => {
                        tracing::warn!(
                            inbox,
                            from,
                            msg_id,
                            "whatsapp sender mutex exhausted; processing without lock"
                        );
                        true
                    }
                };
                // Phone and id-only payloads of one new customer can arrive together; the user id is
                // always locked last, so the two cannot deadlock.
                let _alias_guard = match ids.last().filter(|id| *id != from) {
                    Some(id) if !existing_conversation_only => tokio::time::timeout(
                        whatsapp_sender_lock_timeout(),
                        whatsapp_sender_lock(inbox, id).lock_owned(),
                    )
                    .await
                    .ok(),
                    _ => None,
                };
                process_message(
                    &st,
                    account,
                    inbox,
                    locked,
                    &cfg,
                    v,
                    msg,
                    echo,
                    existing_conversation_only,
                    &mut dedup,
                    &lock_arc,
                )
                .await?;
            }
        }
    }
    Ok(StatusCode::OK.into_response())
}
async fn process_status(
    st: &AppState,
    account: i64,
    inbox: i64,
    status: &Value,
) -> Result<(), ApiError> {
    let Some(id) = status["id"].as_str() else {
        return Ok(());
    };
    let n = match status["status"].as_str() {
        Some("sent") => 0,
        Some("delivered") => 1,
        Some("read") => 2,
        Some("failed") => 3,
        _ => return Ok(()),
    };
    // Forward only, except to or from failed (Chatwoot `Messages::StatusUpdateService`).
    let updated: Vec<(i64, i64)> = sqlx::query_as(
        "UPDATE messages SET status = $1, updated_at = now(), content_attributes = CASE
             WHEN $1 <> 3 THEN (content_attributes::jsonb - 'external_error')::json
             WHEN $4::text IS NULL THEN content_attributes
             ELSE (COALESCE(content_attributes::jsonb, '{}') || jsonb_build_object('external_error', $4::text))::json END
         WHERE inbox_id = $2 AND account_id = $5 AND source_id = $3 AND (status < $1 OR $1 = 3 OR status = 3)
         RETURNING conversation_id::bigint, id::bigint",
    )
    .bind(n)
    .bind(inbox as i32)
    .bind(id)
    .bind(status_error(status))
    .bind(account as i32)
    .fetch_all(&st.db)
    .await?;
    for (conv, message) in updated {
        crate::conversations::emit_message_updated(st, conv, message).await?;
    }
    // Chatwoot `CampaignRecipient#update_from_whatsapp_status!`: forward only, and a delivered or
    // read message never becomes failed.
    let recipient = match n {
        1 => 3,
        2 => 4,
        3 => 5,
        _ => return Ok(()),
    };
    sqlx::query(
        "UPDATE campaign_recipients SET status = $1, updated_at = now(),
             delivered_at = CASE WHEN $1 = 3 THEN now() ELSE delivered_at END,
             read_at = CASE WHEN $1 = 4 THEN now() ELSE read_at END,
             failed_at = CASE WHEN $1 = 5 THEN now() ELSE failed_at END,
             error_message = CASE WHEN $1 = 5 THEN $5 ELSE error_message END
         WHERE account_id = $2 AND inbox_id = $3 AND source_id = $4
           AND CASE WHEN $1 = 5 THEN status NOT IN (3, 4) ELSE status < $1 END",
    )
    .bind(recipient)
    .bind(account)
    .bind(inbox)
    .bind(id)
    .bind(status_error(status))
    .execute(&st.db)
    .await?;
    Ok(())
}

/// "code: title" from the first error of a failed delivery status.
fn status_error(status: &Value) -> Option<String> {
    let error = status["errors"].as_array()?.first()?;
    (status["status"] == "failed").then(|| {
        format!(
            "{}: {}",
            error["code"],
            error["title"].as_str().unwrap_or_default()
        )
    })
}

/// The customer's identifiers for a message, phone first then business-scoped user ids. Echoes are
/// sent by the business, so the customer is the recipient.
fn peer_ids(msg: &Value, value: &Value, echo: bool) -> Vec<String> {
    let contacts = value["contacts"].as_array().map_or(&[][..], Vec::as_slice);
    let same = |a: &Value, b: &Value| a.is_string() && a == b;
    let contact = contacts
        .iter()
        .find(|c| same(&c["wa_id"], &msg["from"]) || same(&c["user_id"], &msg["from_user_id"]))
        .or_else(|| contacts.first().filter(|_| contacts.len() == 1))
        .unwrap_or(&Value::Null);
    let keys = if echo {
        [&msg["to"], &msg["to_parent_user_id"], &msg["to_user_id"]]
    } else {
        let or = |a: &'static str, b: &'static str| {
            if msg[a].is_null() {
                &contact[b]
            } else {
                &msg[a]
            }
        };
        [
            &msg["from"],
            or("from_parent_user_id", "parent_user_id"),
            or("from_user_id", "user_id"),
        ]
    };
    keys.iter()
        .filter_map(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Chatwoot `message_content`; `order` is not rendered upstream and would show as an empty bubble.
fn message_content(msg: &Value) -> String {
    if !msg["interactive"]["nfm_reply"].is_null() {
        return "Submitted a flow response".into();
    }
    let kind = msg["type"].as_str().unwrap_or("");
    if kind == "order" {
        let items = msg["order"]["product_items"].as_array().map_or(0, Vec::len);
        let note = msg["order"]["text"].as_str().unwrap_or_default();
        return format!("Order: {items} item(s) {note}").trim().to_owned();
    }
    [
        &msg["text"]["body"],
        &msg["button"]["text"],
        &msg["interactive"]["button_reply"]["title"],
        &msg["interactive"]["list_reply"]["title"],
        &msg[kind]["caption"],
    ]
    .iter()
    .find_map(|v| v.as_str())
    .unwrap_or_default()
    .to_owned()
}

fn inbound_attributes(msg: &Value, echo: bool) -> Value {
    let mut attrs = json!({"__pulsar_source_id": msg["id"]});
    if let Some(reply) = msg["context"]["id"].as_str() {
        attrs["in_reply_to_external_id"] = json!(reply);
    }
    if echo {
        attrs["external_echo"] = json!(true);
    } else if msg["referral"].is_object() {
        attrs["referral"] = msg["referral"].clone();
    }
    let flow = &msg["interactive"]["nfm_reply"];
    if flow.is_object() {
        let mut response = flow.clone();
        if let Some(parsed) = flow["response_json"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(Value::is_object)
        {
            response["response_json"] = parsed;
        }
        attrs["whatsapp_flow_response"] = response;
    }
    attrs
}

fn location_attachment(location: &Value) -> Value {
    let title = location["name"].as_str().map(|name| {
        format!(
            "{name}, {}",
            location["address"].as_str().unwrap_or_default()
        )
        .chars()
        .take(255)
        .collect::<String>()
    });
    json!({"file_type": 4, "lat": location["latitude"], "long": location["longitude"],
        "title": title.unwrap_or_default(), "url": location["url"]})
}

/// One attachment per phone number of a shared contact card.
fn contact_attachments(contact: &Value) -> Value {
    let mut meta = json!({});
    for (from, to) in [("first_name", "firstName"), ("last_name", "lastName")] {
        if let Some(v) = contact["name"][from].as_str() {
            meta[to] = json!(v);
        }
    }
    let card = |phone: &str| json!({"file_type": 8, "title": phone, "meta": meta});
    match contact["phones"].as_array().filter(|a| !a.is_empty()) {
        Some(phones) => phones
            .iter()
            .map(|p| card(p["phone"].as_str().unwrap_or_default()))
            .collect(),
        None => json!([card("Phone number is not available")]),
    }
}

/// Links business-scoped user ids to a contact (Chatwoot `IdentifierSyncService`), so a later message
/// that carries only the id still reaches the same contact. An id held by another contact is left alone.
async fn link_identifiers(
    db: &Db,
    account: i64,
    inbox: i64,
    contact: i64,
    ids: &[String],
) -> Result<(), ApiError> {
    for id in ids {
        sqlx::query(
            "INSERT INTO contact_inboxes (contact_id, inbox_id, source_id, pubsub_token, created_at, updated_at)
             SELECT c.id, $3, $4, $5, now(), now() FROM contacts c WHERE c.id = $1 AND c.account_id = $2
             ON CONFLICT (inbox_id, source_id) DO NOTHING",
        )
        .bind(contact)
        .bind(account as i32)
        .bind(inbox)
        .bind(id)
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .execute(db)
        .await?;
    }
    Ok(())
}

/// Meta announces a changed user id or number in a `system` message. The new identifiers become
/// aliases of the contact that owned the previous ones (Chatwoot `UserIdRotationService`).
async fn rotate_identifiers(
    db: &Db,
    account: i64,
    inbox: i64,
    system: &Value,
) -> Result<(), ApiError> {
    let (previous, current) = rotation(system);
    if current.is_empty() {
        return Ok(());
    }
    let mut owners: Vec<i64> = Vec::new();
    for ids in [&previous, &current] {
        owners = sqlx::query_scalar(
            "SELECT DISTINCT contact_id::bigint FROM contact_inboxes WHERE inbox_id = $1 AND source_id = ANY($2)",
        )
        .bind(inbox)
        .bind(ids)
        .fetch_all(db)
        .await?;
        if !owners.is_empty() {
            break;
        }
    }
    let [contact] = owners[..] else {
        if owners.len() > 1 {
            tracing::warn!(
                inbox,
                "WhatsApp identity change matches several contacts; skipped"
            );
        }
        return Ok(());
    };
    link_identifiers(db, account, inbox, contact, &current).await?;
    if let Some(phone) = current.iter().find(|id| is_phone_id(id)) {
        sqlx::query(
            "UPDATE contacts SET phone_number = $1, name = CASE WHEN name = phone_number THEN $1 ELSE name END, updated_at = now()
             WHERE id = $2 AND account_id = $3
               AND NOT EXISTS (SELECT 1 FROM contacts o WHERE o.account_id = $3 AND o.phone_number = $1 AND o.id <> $2)
               AND EXISTS (SELECT 1 FROM contact_inboxes ci WHERE ci.inbox_id = $4 AND ci.source_id = $5 AND ci.contact_id = $2)",
        )
        .bind(format!("+{phone}"))
        .bind(contact)
        .bind(account as i32)
        .bind(inbox)
        .bind(phone)
        .execute(db)
        .await?;
    }
    Ok(())
}

fn is_phone_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|c| c.is_ascii_digit())
}

/// Previous and current identifiers of an identity change; both empty for other system messages.
fn rotation(system: &Value) -> (Vec<String>, Vec<String>) {
    let kind = system["type"].as_str().unwrap_or_default();
    let (mut previous, mut current) = (Vec::new(), Vec::new());
    if !["user_changed_number", "user_changed_user_id"].contains(&kind) {
        return (previous, current);
    }
    for (old, new) in [
        ("previous_parent_user_id", "parent_user_id"),
        ("previous_user_id", "user_id"),
    ] {
        if let (Some(o), Some(n)) = (system[old].as_str(), system[new].as_str())
            && !o.is_empty()
            && !n.is_empty()
            && o != n
        {
            previous.push(o.to_owned());
            current.push(n.to_owned());
        }
    }
    if kind == "user_changed_number"
        && let Some(phone) = system["wa_id"].as_str().filter(|p| is_phone_id(p))
    {
        current.push(phone.to_owned());
    }
    (previous, current)
}

/// The contact inbox of a customer, creating it (and the contact, matched by phone) when new.
async fn resolve_contact(
    st: &AppState,
    account: i64,
    inbox: i64,
    ids: &[String],
    profile_name: Option<&str>,
) -> Result<(i64, i64), ApiError> {
    let phone = ids
        .iter()
        .find(|id| is_phone_id(id))
        .map(|id| format!("+{id}"));
    // Keep the thread where its history is: a customer first seen by user id only stays there,
    // everyone else is anchored on the phone number (Chatwoot `IdentitySourceIdOrderer`).
    let mut ids = ids.to_vec();
    if ids.len() > 1 && is_phone_id(&ids[0]) {
        let with_history: Vec<String> = sqlx::query_scalar(
            "SELECT ci.source_id::text FROM contact_inboxes ci WHERE ci.inbox_id = $1 AND ci.source_id = ANY($2)
               AND EXISTS (SELECT 1 FROM conversations c WHERE c.contact_inbox_id = ci.id)",
        )
        .bind(inbox)
        .bind(&ids)
        .fetch_all(&st.db)
        .await?;
        if !with_history.contains(&ids[0])
            && let Some(i) = ids.iter().position(|id| with_history.contains(id))
        {
            ids[..=i].rotate_right(1);
        }
    }
    let ids = ids.as_slice();
    let found: Option<(i64, i64, String)> = sqlx::query_as(
        "SELECT id::bigint, contact_id::bigint, source_id::text FROM contact_inboxes WHERE inbox_id = $1 AND source_id = ANY($2)
         ORDER BY array_position($2, source_id::text) LIMIT 1",
    )
    .bind(inbox as i32)
    .bind(ids)
    .fetch_optional(&st.db)
    .await?;
    if let Some((ci, contact, source)) = found {
        // Replace a placeholder phone-number name once WhatsApp tells us the profile name.
        if let (Some(name), Some(phone)) = (profile_name, &phone) {
            sqlx::query("UPDATE contacts SET name = $1, updated_at = now() WHERE id = $2 AND account_id = $3 AND name IN ($4, $5)")
                .bind(name)
                .bind(contact)
                .bind(account as i32)
                .bind(phone)
                .bind(phone.trim_start_matches('+'))
                .execute(&st.db)
                .await?;
        }
        link_identifiers(&st.db, account, inbox, contact, ids).await?;
        if source == ids[0] {
            return Ok((ci, contact));
        }
        // Known only under an alias: anchor on the preferred identifier, on the same contact.
        let preferred: Option<i64> = sqlx::query_scalar(
            "SELECT id::bigint FROM contact_inboxes WHERE inbox_id = $1 AND source_id = $2 AND contact_id = $3",
        )
        .bind(inbox)
        .bind(&ids[0])
        .bind(contact)
        .fetch_optional(&st.db)
        .await?;
        return Ok((preferred.unwrap_or(ci), contact));
    }
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT id::bigint FROM contacts WHERE account_id = $1 AND phone_number = $2 ORDER BY id LIMIT 1",
    )
    .bind(account as i32)
    .bind(&phone)
    .fetch_optional(&st.db)
    .await?;
    let contact = match existing {
        Some(id) => id,
        None => {
            let name = profile_name.or(phone.as_deref()).unwrap_or(&ids[0]);
            sqlx::query_scalar("INSERT INTO contacts (name, phone_number, account_id, created_at, updated_at, last_activity_at) VALUES ($1, $2, $3, now(), now(), now()) RETURNING id::bigint").bind(name).bind(&phone).bind(account as i32).fetch_one(&st.db).await?
        }
    };
    let mut conn = st.db.acquire().await?;
    let (ci, _) =
        crate::contacts::build_contact_inbox(&mut conn, account, contact, inbox, Some(&ids[0]))
            .await?;
    link_identifiers(&st.db, account, inbox, contact, ids).await?;
    Ok((ci, contact))
}

#[allow(clippy::too_many_arguments)]
async fn process_message(
    st: &AppState,
    account: i64,
    inbox: i64,
    locked: bool,
    cfg: &Value,
    value: &Value,
    msg: &Value,
    echo: bool,
    existing_conversation_only: bool,
    dedup: &mut DedupGuard,
    lock_arc: &Arc<tokio::sync::Mutex<()>>,
) -> Result<(), ApiError> {
    let ids = peer_ids(msg, value, echo);
    let Some(id) = msg["id"].as_str() else {
        return Ok(());
    };
    let kind = msg["type"].as_str().unwrap_or("");
    if ids.is_empty()
        || ["ephemeral", "request_welcome"].contains(&kind)
        || (echo && kind == "reaction")
    {
        return Ok(());
    }
    if let Some(error) = msg["errors"].as_array().and_then(|a| a.first()) {
        tracing::warn!(inbox, code = %error["code"], title = %error["title"], "WhatsApp message error");
        if kind != "unsupported" {
            return Ok(());
        }
    }
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE inbox_id = $1 AND source_id = $2 AND account_id = $3)",
    )
    .bind(inbox as i32)
    .bind(id)
    .bind(account)
    .fetch_one(&st.db)
    .await?
    {
        return Ok(());
    }
    let profile_name = value["contacts"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|c| c["wa_id"].as_str().is_none_or(|w| w == ids[0]))
        })
        .and_then(|c| c["profile"]["name"].as_str())
        .filter(|s| !s.is_empty());
    let (ci, contact) = resolve_contact(st, account, inbox, &ids, profile_name).await?;
    if !echo
        && sqlx::query_scalar::<_, bool>(
            "SELECT blocked FROM contacts WHERE id = $1 AND account_id = $2",
        )
        .bind(contact)
        .bind(account as i32)
        .fetch_one(&st.db)
        .await?
    {
        return Ok(());
    }
    let conv: Option<i64> = sqlx::query_scalar("SELECT id::bigint FROM conversations WHERE contact_inbox_id = $1 AND account_id = $2 AND ($3 OR status <> 1) ORDER BY id DESC LIMIT 1").bind(ci).bind(account as i32).bind(locked).fetch_optional(&st.db).await?;
    let mut _fallback_guard = None;
    let conv = match conv {
        Some(id) => id,
        None => {
            if existing_conversation_only {
                // Release dedup lock while waiting on sender lock to create conversation cleanly (#17062).
                dedup.release();
                _fallback_guard = Some(lock_arc.clone().lock_owned().await);
            }
            let recheck: Option<i64> = sqlx::query_scalar("SELECT id::bigint FROM conversations WHERE contact_inbox_id = $1 AND account_id = $2 AND ($3 OR status <> 1) ORDER BY id DESC LIMIT 1").bind(ci).bind(account as i32).bind(locked).fetch_optional(&st.db).await?;
            match recheck {
                Some(id) => id,
                None => {
                    let id: i64 = sqlx::query_scalar("INSERT INTO conversations (account_id, inbox_id, status, contact_id, contact_inbox_id, additional_attributes, custom_attributes, last_activity_at, created_at, updated_at) VALUES ($1, $2, 0, $3, $4, '{}', '{}', now(), now(), now()) RETURNING id::bigint").bind(account as i32).bind(inbox as i32).bind(contact).bind(ci).fetch_one(&st.db).await?;
                    // Automations, webhooks and notifications hang off this event.
                    crate::conversations::emit_conv(st, id, "conversation.created").await?;
                    id
                }
            }
        }
    };
    let conv = reload(&st.db, conv).await?;
    if kind == "reaction" {
        return store_reaction(st, &conv, contact, id, &msg["reaction"]).await;
    }
    let sender = (!echo).then_some(("Contact", contact));
    let message_type = i32::from(echo);
    let mut parts: Vec<(String, Value)> = Vec::new();
    match kind {
        "contacts" => {
            for card in msg["contacts"].as_array().into_iter().flatten() {
                let mut attrs = inbound_attributes(msg, echo);
                attrs[ATTACHMENTS_KEY] = contact_attachments(card);
                let name = card["name"]["formatted_name"].as_str().unwrap_or_default();
                parts.push((name.to_owned(), attrs));
            }
        }
        "unsupported" => {
            let mut attrs = inbound_attributes(msg, echo);
            attrs["is_unsupported"] = json!(true);
            parts.push(("This message is unavailable.".into(), attrs));
        }
        _ => {
            let mut attrs = inbound_attributes(msg, echo);
            if kind == "location" {
                attrs[ATTACHMENTS_KEY] = json!([location_attachment(&msg["location"])]);
            }
            parts.push((message_content(msg), attrs));
        }
    }
    for (content, attrs) in parts {
        // A stored source_id is final for deduplication. Let Meta retry temporary download
        // failures before committing the message, without logging signed media URLs.
        let media = if matches!(
            kind,
            "image" | "video" | "audio" | "voice" | "document" | "sticker"
        ) {
            match download_media(cfg, msg, kind).await {
                Ok(file) => Some(file),
                Err(err) => {
                    tracing::warn!(inbox, kind, "WhatsApp media download failed");
                    if err.downcast_ref::<reqwest::Error>().is_some_and(|e| {
                        e.status().is_none_or(|s| {
                            s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS
                        })
                    }) {
                        return Err(ApiError(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "Media temporarily unavailable".into(),
                        ));
                    }
                    None
                }
            }
        } else {
            None
        };
        let created = insert_message(
            st,
            &conv,
            sender,
            &content,
            message_type,
            false,
            0,
            attrs,
            None,
        )
        .await?;
        if let Some(mid) = created["id"].as_i64()
            && (echo || media.is_some())
        {
            if let Some((bytes, mime)) = media {
                let filename = msg[kind]["filename"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("attachment");
                let file_type = match kind {
                    "image" | "sticker" => 0,
                    "audio" | "voice" => 1,
                    "video" => 2,
                    _ => 3,
                };
                crate::storage::attach_to_message(
                    &st.db,
                    account,
                    mid,
                    filename,
                    &mime,
                    &bytes,
                    Some(file_type),
                )
                .await?;
            }
            if echo {
                // Already delivered by the Business app.
                sqlx::query("UPDATE messages SET status = 1 WHERE id = $1 AND account_id = $2")
                    .bind(mid)
                    .bind(account as i32)
                    .execute(&st.db)
                    .await?;
            }
            crate::conversations::emit_message_updated(st, conv.id, mid).await?;
        }
    }
    Ok(())
}

/// A customer reaction is stored as a message holding the emoji, flagged `is_reaction` and linked
/// to the reacted message. Meta sends an empty emoji when the reaction is removed; that is skipped.
async fn store_reaction(
    st: &AppState,
    conv: &crate::conversations::Conv,
    contact: i64,
    wamid: &str,
    reaction: &Value,
) -> Result<(), ApiError> {
    let emoji = reaction["emoji"]
        .as_str()
        .map(str::trim)
        .unwrap_or_default();
    if emoji.is_empty() {
        return Ok(());
    }
    let mut attrs = json!({"__pulsar_source_id": wamid, "is_reaction": true});
    if let Some(target) = reaction["message_id"].as_str() {
        attrs["in_reply_to_external_id"] = json!(target);
    }
    insert_message(
        st,
        conv,
        Some(("Contact", contact)),
        emoji,
        0,
        false,
        0,
        attrs,
        None,
    )
    .await?;
    Ok(())
}

async fn download_media(cfg: &Value, msg: &Value, kind: &str) -> anyhow::Result<(Vec<u8>, String)> {
    let id = msg[kind]["id"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing media id"))?;
    if !safe_id(id) {
        anyhow::bail!("invalid media id")
    }
    let token = cfg["api_key"].as_str().unwrap_or("");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let info: Value = serde_json::from_slice(
        &client
            .get(format!("{}/v13.0/{id}", base()))
            .bearer_auth(token)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?,
    )?;
    let url = url::Url::parse(
        info["url"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing media URL"))?,
    )?;
    let api = url::Url::parse(&base())?;
    if url.scheme() != "https" && url.origin() != api.origin() {
        anyhow::bail!("unsafe media URL")
    }
    if url.origin() != api.origin()
        && !url.host_str().is_some_and(|h| {
            h == "facebook.com"
                || h.ends_with(".facebook.com")
                || h == "fbcdn.net"
                || h.ends_with(".fbcdn.net")
                || h == "fbsbx.com"
                || h.ends_with(".fbsbx.com")
        })
    {
        anyhow::bail!("untrusted media host")
    }
    let mut response = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await?
        .error_for_status()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len() + chunk.len() > crate::storage::MAX_BYTES {
            anyhow::bail!("media too large")
        }
        bytes.extend_from_slice(&chunk);
    }
    let mime = msg[kind]["mime_type"]
        .as_str()
        .or_else(|| info["mime_type"].as_str())
        .or_else(|| response.headers().get("content-type")?.to_str().ok())
        .unwrap_or("application/octet-stream");
    Ok((bytes, mime.to_owned()))
}

async fn graph_get(cfg: &Value, path: &str, query: &[(&str, &str)]) -> Result<Value, ApiError> {
    let token = field(cfg, "api_key")?;
    let response = reqwest::Client::new()
        .get(format!("{}{path}", base()))
        .bearer_auth(token)
        .query(query)
        .send()
        .await
        .map_err(|_| ApiError::bad("WhatsApp provider unavailable"))?;
    if !response.status().is_success() {
        return Err(ApiError::bad("WhatsApp provider request failed"));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|_| ApiError::bad("WhatsApp provider response failed"))?;
    serde_json::from_slice(&bytes).map_err(|_| ApiError::bad("Invalid WhatsApp provider response"))
}

async fn graph_get_with_error(
    token: &str,
    path: &str,
    query: &[(&str, &str)],
) -> Result<Value, (StatusCode, Option<Value>, String)> {
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .map_err(|e| (StatusCode::BAD_GATEWAY, None, e.to_string()))?
        .get(format!("{}{path}", base()))
        .bearer_auth(token)
        .query(query)
        .send()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, None, e.to_string()))?;
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .map_err(|e| (StatusCode::BAD_GATEWAY, None, e.to_string()))?;
    let val = serde_json::from_slice::<Value>(&bytes).ok();
    if !status.is_success() {
        return Err((status, val, "WhatsApp provider request failed".into()));
    }
    val.ok_or_else(|| (status, None, "Invalid WhatsApp provider response".into()))
}

fn is_not_messaging_account_err(err_val: Option<&Value>) -> bool {
    err_val
        .and_then(|v| v.pointer("/error/error_subcode"))
        .and_then(Value::as_i64)
        == Some(NOT_A_MESSAGING_ACCOUNT_SUBCODE)
}

async fn whatsapp_config_str(db: &Db, name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(name)
        && !v.trim().is_empty()
    {
        return Some(v);
    }
    let row: Option<(Value,)> =
        sqlx::query_as("SELECT serialized_value FROM installation_configs WHERE name = $1")
            .bind(name)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();
    row.and_then(|(v,)| {
        v.get("value")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| {
                v.as_str()
                    .and_then(|s| s.lines().find_map(|l| l.strip_prefix("value: ")))
                    .map(|s| s.trim().trim_matches('\'').trim_matches('"').to_owned())
            })
    })
    .filter(|s| !s.is_empty())
}

fn denied_cache_allows(key: &str) -> bool {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
        time::Instant,
    };
    static DENIED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
    let Ok(mut map) = DENIED.lock() else {
        return true;
    };
    let now = Instant::now();
    if let Some(&until) = map.get(key) {
        if now < until {
            return false;
        }
        map.remove(key);
    }
    true
}

fn mark_denied_cache(key: String, secs: u64) {
    use std::{
        collections::HashMap,
        sync::{LazyLock, Mutex},
        time::{Duration, Instant},
    };
    static DENIED: LazyLock<Mutex<HashMap<String, Instant>>> = LazyLock::new(Default::default);
    if let Ok(mut map) = DENIED.lock() {
        if map.len() > 10_000 {
            let now = Instant::now();
            map.retain(|_, until| *until > now);
        }
        map.insert(key, Instant::now() + Duration::from_secs(secs));
    }
}

async fn check_messaging_scope_access(
    db: &Db,
    channel_id: i64,
    cfg: &Value,
    entry_id: &str,
) -> bool {
    let api_key = cfg["api_key"].as_str().unwrap_or("");
    let app_secret = cfg["app_secret"].as_str().unwrap_or("");
    if api_key.is_empty() {
        return false;
    }
    use sha2_compat::Digest;
    let cache_key = hex::encode(sha2_compat::Sha256::digest(
        format!("{channel_id}:{entry_id}:{api_key}:{app_secret}").as_bytes(),
    ));
    if !denied_cache_allows(&cache_key) {
        return false;
    }

    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
    {
        Ok(c) => c,
        Err(_) => return false,
    };
    let ver = api_version();
    let app_access_token = if cfg["source"].as_str() == Some("embedded_signup") {
        let app_id = whatsapp_config_str(db, "WHATSAPP_APP_ID")
            .await
            .unwrap_or_default();
        let app_sec = whatsapp_config_str(db, "WHATSAPP_APP_SECRET")
            .await
            .unwrap_or_default();
        if app_id.is_empty() || app_sec.is_empty() {
            mark_denied_cache(cache_key, 3600);
            return false;
        }
        format!("{app_id}|{app_sec}")
    } else {
        if app_secret.is_empty() {
            mark_denied_cache(cache_key, 3600);
            return false;
        }
        let Ok(app_resp) = client
            .get(format!("{}/{ver}/app", base()))
            .bearer_auth(api_key)
            .send()
            .await
        else {
            mark_denied_cache(cache_key, 3600);
            return false;
        };
        if !app_resp.status().is_success() {
            mark_denied_cache(cache_key, 3600);
            return false;
        }
        let app_val = app_resp
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .unwrap_or(Value::Null);
        let Some(app_id) = app_val["id"].as_str().filter(|s| !s.is_empty()) else {
            mark_denied_cache(cache_key, 3600);
            return false;
        };
        format!("{app_id}|{app_secret}")
    };

    let Ok(dbg_resp) = client
        .get(format!("{}/{ver}/debug_token", base()))
        .bearer_auth(&app_access_token)
        .query(&[("input_token", api_key)])
        .send()
        .await
    else {
        mark_denied_cache(cache_key, 3600);
        return false;
    };
    if !dbg_resp.status().is_success() {
        mark_denied_cache(cache_key, 3600);
        return false;
    }
    let dbg_val = dbg_resp
        .bytes()
        .await
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .unwrap_or(Value::Null);
    let granted = dbg_val["data"]["granular_scopes"]
        .as_array()
        .is_some_and(|scopes| {
            scopes.iter().any(|s| {
                s["scope"].as_str() == Some(MESSAGING_SCOPE)
                    && s["target_ids"].as_array().is_some_and(|ids| {
                        ids.iter().any(|tid| {
                            tid.as_str() == Some(entry_id)
                                || tid.as_i64().map(|n| n.to_string()).as_deref() == Some(entry_id)
                        })
                    })
            })
        });
    if !granted {
        tracing::info!(
            channel_id,
            entry_id,
            "[WHATSAPP] Not naming Messaging account: token has no messaging access"
        );
        mark_denied_cache(cache_key, 86_400);
    }
    granted
}

async fn track_messaging_account(
    db: &Db,
    account: i64,
    channel_id: i64,
    cfg: &Value,
    entry_id: &str,
) {
    let business_id = cfg["business_account_id"].as_str().unwrap_or("");
    let confirmed_id = cfg["messaging_account_id"].as_str().unwrap_or("");
    let webhook_id = cfg["webhook_messaging_account_id"].as_str().unwrap_or("");

    if !business_id.is_empty() && business_id == entry_id && confirmed_id != entry_id {
        if check_messaging_scope_access(db, channel_id, cfg, entry_id).await
            && let Ok(mut tx) = db.begin().await
        {
            if let Ok(Some(mut live_cfg)) = sqlx::query_scalar::<_, Value>(
                "SELECT provider_config FROM channel_whatsapp WHERE id = $1 AND account_id = $2 FOR UPDATE",
            )
            .bind(channel_id)
            .bind(account)
            .fetch_optional(&mut *tx)
            .await
                && live_cfg["business_account_id"].as_str() == Some(entry_id)
                && live_cfg["messaging_account_id"].as_str() != Some(entry_id)
                && let Some(obj) = live_cfg.as_object_mut()
            {
                obj.insert("messaging_account_id".into(), json!(entry_id));
                let _ = sqlx::query(
                    "UPDATE channel_whatsapp SET provider_config = $2, updated_at = now() WHERE id = $1 AND account_id = $3",
                )
                .bind(channel_id)
                .bind(&live_cfg)
                .bind(account)
                .execute(&mut *tx)
                .await;
            }
            let _ = tx.commit().await;
        }
    } else if entry_id != business_id
        && entry_id != webhook_id
        && let Ok(mut tx) = db.begin().await
    {
        if let Ok(Some(mut live_cfg)) = sqlx::query_scalar::<_, Value>(
            "SELECT provider_config FROM channel_whatsapp WHERE id = $1 AND account_id = $2 FOR UPDATE",
        )
        .bind(channel_id)
        .bind(account)
        .fetch_optional(&mut *tx)
        .await
            && live_cfg["business_account_id"].as_str() != Some(entry_id)
            && live_cfg["webhook_messaging_account_id"].as_str() != Some(entry_id)
            && let Some(obj) = live_cfg.as_object_mut()
        {
            obj.insert("webhook_messaging_account_id".into(), json!(entry_id));
            let _ = sqlx::query(
                "UPDATE channel_whatsapp SET provider_config = $2, updated_at = now() WHERE id = $1 AND account_id = $3",
            )
            .bind(channel_id)
            .bind(&live_cfg)
            .bind(account)
            .execute(&mut *tx)
            .await;
        }
        let _ = tx.commit().await;
    }
}

async fn phone_number_listed_for_token(token: &str, waba_id: &str, phone_number_id: &str) -> bool {
    let ver = api_version();
    let mut after: Option<String> = None;
    for _ in 0..50 {
        let q = match after.as_deref() {
            Some(c) => vec![("after", c)],
            None => vec![],
        };
        let Ok(resp) =
            graph_get_with_error(token, &format!("/{ver}/{waba_id}/phone_numbers"), &q).await
        else {
            return false;
        };
        if resp["data"].as_array().is_some_and(|arr| {
            arr.iter()
                .any(|p| p["id"].as_str() == Some(phone_number_id))
        }) {
            return true;
        }
        let next = resp["paging"]["cursors"]["after"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if next.is_none() || next == after {
            break;
        }
        after = next;
    }
    false
}

async fn try_adopt_webhook_messaging_account(
    db: &Db,
    channel_id: i64,
    cfg: &Value,
    failed_business: &str,
) -> bool {
    let Some(candidate) = cfg["webhook_messaging_account_id"]
        .as_str()
        .filter(|s| safe_id(s))
    else {
        return false;
    };
    let phone_number_id = cfg["phone_number_id"].as_str().unwrap_or("");
    let api_key = cfg["api_key"].as_str().unwrap_or("");
    let template_token = cfg["business_management_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(api_key);
    if phone_number_id.is_empty() || api_key.is_empty() {
        return false;
    }
    let mut tokens = vec![template_token];
    if api_key != template_token {
        tokens.push(api_key);
    }
    for tok in tokens {
        if !phone_number_listed_for_token(tok, candidate, phone_number_id).await {
            tracing::warn!(
                channel_id,
                candidate,
                "[WHATSAPP] Business account switch rejected: number not under candidate"
            );
            return false;
        }
    }
    let Ok(mut tx) = db.begin().await else {
        return false;
    };
    let Ok(Some(mut live_cfg)) = sqlx::query_scalar::<_, Value>(
        "SELECT provider_config FROM channel_whatsapp WHERE id = $1 FOR UPDATE",
    )
    .bind(channel_id)
    .fetch_optional(&mut *tx)
    .await
    else {
        return false;
    };
    if live_cfg["webhook_messaging_account_id"].as_str() != Some(candidate)
        || live_cfg["business_account_id"].as_str() != Some(failed_business)
    {
        return false;
    }
    if let Some(obj) = live_cfg.as_object_mut() {
        obj.insert("business_account_id".into(), json!(candidate));
        obj.remove("webhook_messaging_account_id");
        obj.remove("messaging_account_id");
    }
    if sqlx::query(
        "UPDATE channel_whatsapp SET provider_config = $2, message_templates = '[]'::jsonb, updated_at = now() WHERE id = $1",
    )
    .bind(channel_id)
    .bind(&live_cfg)
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return false;
    }
    if tx.commit().await.is_err() {
        return false;
    }
    tracing::info!(
        channel_id,
        from = failed_business,
        to = candidate,
        "[WHATSAPP] Business account switched"
    );
    true
}

pub(crate) async fn sync_templates(db: &Db, id: i64) -> Result<(), ApiError> {
    let mut cfg = config(db, id).await?;
    let mut switched = false;
    loop {
        let business = field(&cfg, "business_account_id")?.to_owned();
        if !safe_id(&business) {
            return Err(ApiError::bad("Invalid business account ID"));
        }
        let template_token = cfg["business_management_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| cfg["api_key"].as_str())
            .unwrap_or("");
        if template_token.is_empty() {
            return Err(ApiError::bad("api_key can't be blank"));
        }
        let mut templates = Vec::new();
        let mut cursor = String::new();
        let mut should_retry = false;
        for _ in 0..100 {
            let query = if cursor.is_empty() {
                vec![]
            } else {
                vec![("after", cursor.as_str())]
            };
            let response = match graph_get_with_error(
                template_token,
                &format!("/v14.0/{business}/message_templates"),
                &query,
            )
            .await
            {
                Ok(v) => v,
                Err((_, err_val, msg)) => {
                    if !switched
                        && cursor.is_empty()
                        && is_not_messaging_account_err(err_val.as_ref())
                        && try_adopt_webhook_messaging_account(db, id, &cfg, &business).await
                    {
                        cfg = config(db, id).await?;
                        switched = true;
                        should_retry = true;
                        break;
                    }
                    return Err(ApiError::bad(msg));
                }
            };
            let data = response["data"]
                .as_array()
                .ok_or_else(|| ApiError::bad("Invalid templates response"))?;
            templates.extend(data.iter().cloned());
            let Some(next) = response["paging"]["cursors"]["after"]
                .as_str()
                .filter(|s| !s.is_empty())
            else {
                break;
            };
            if next == cursor {
                return Err(ApiError::bad("Invalid template pagination"));
            }
            cursor = next.to_owned();
        }
        if should_retry {
            continue;
        }
        sqlx::query("UPDATE channel_whatsapp SET message_templates = $2, message_templates_last_updated = now() WHERE id = $1").bind(id).bind(json!(templates)).execute(db).await?;
        return Ok(());
    }
}

pub(crate) async fn health(db: &Db, id: i64) -> Result<Value, ApiError> {
    let cfg = config(db, id).await?;
    let phone = field(&cfg, "phone_number_id")?;
    let business = field(&cfg, "business_account_id")?;
    if !safe_id(phone) || !safe_id(business) {
        return Err(ApiError::bad("Invalid provider ID"));
    }
    let mut result = graph_get(&cfg, &format!("/v24.0/{phone}"), &[("fields", "id,quality_rating,whatsapp_business_manager_messaging_limit,status,code_verification_status,account_mode,display_phone_number,name_status,verified_name,webhook_configuration,throughput,last_onboarded_time,is_on_biz_app,platform_type")]).await?;
    let business = graph_get(
        &cfg,
        &format!("/v24.0/{business}"),
        &[("fields", "id,name,owner_business_info")],
    )
    .await?;
    if !result.is_object() {
        return Err(ApiError::bad("Invalid health response"));
    }
    result["messaging_limit_tier"] = result["whatsapp_business_manager_messaging_limit"].clone();
    result["throughput_level"] = result["throughput"]["level"].clone();
    result["business_account_id"] = business["id"].clone();
    result["business_account_name"] = business["name"].clone();
    result["business_portfolio_id"] = business["owner_business_info"]["id"].clone();
    result["business_portfolio_name"] = business["owner_business_info"]["name"].clone();
    result["health_checked_at"] = json!(chrono::Utc::now().to_rfc3339());
    sqlx::query("UPDATE channel_whatsapp SET phone_number_health = $2, phone_number_health_checked_at = now(), phone_number_health_error = NULL WHERE id = $1").bind(id).bind(&result).execute(db).await?;
    Ok(result)
}

pub async fn outbound(st: AppState, ev: Event) {
    if ev.name != "message.created" {
        return;
    }
    if let Err(e) = send_outbound(&st, &ev).await {
        tracing::warn!(error = %e, "WhatsApp outbound failed");
    }
}
async fn send_outbound(st: &AppState, ev: &Event) -> anyhow::Result<()> {
    let Some(id) = ev.data["id"].as_i64() else {
        return Ok(());
    };
    let Some(row) = sqlx::query("SELECT m.content, m.content_type, m.content_attributes, m.additional_attributes, ci.source_id, w.provider_config, w.message_templates FROM messages m JOIN conversations c ON c.id = m.conversation_id AND c.account_id = m.account_id JOIN contact_inboxes ci ON ci.id = c.contact_inbox_id JOIN inboxes i ON i.id = c.inbox_id AND i.account_id = c.account_id AND i.channel_type = 'Channel::Whatsapp' JOIN channel_whatsapp w ON w.id = i.channel_id AND w.account_id = i.account_id AND w.provider = 'whatsapp_cloud' WHERE m.id = $1 AND m.account_id = $2 AND m.message_type = 1 AND NOT COALESCE(m.private, false) AND m.source_id IS NULL").bind(id).bind(ev.account_id).fetch_optional(&st.db).await? else { return Ok(()) };
    let cfg: Value = row.try_get("provider_config")?;
    let phone = cfg["phone_number_id"].as_str().unwrap_or("");
    let token = cfg["api_key"].as_str().unwrap_or("");
    let result: anyhow::Result<String> = async {
        if !safe_id(phone) || token.is_empty() { anyhow::bail!("Missing WhatsApp credentials") }
        let to: String = row.try_get("source_id")?; let content: Option<String> = row.try_get("content")?;
        let attrs: Option<Value> = row.try_get("additional_attributes")?; let template = attrs.as_ref().and_then(|v| v.get("template_params")).filter(|v| v.is_object());
        let attachments = crate::storage::attachments_json(&st.db, id).await;
        let content_type: i32 = row.try_get("content_type")?;
        let content_attrs: Option<Value> = row.try_get("content_attributes")?;
        let interactive_version = api_version();
        let mut payload = json!({"messaging_product":"whatsapp", "recipient_type":"individual"});
        // Business-scoped user ids ("ID.abc") go in `recipient`; Meta silently drops them in `to`.
        payload[if to.contains('.') { "recipient" } else { "to" }] = json!(to);
        insert_messaging_account_id(&mut payload, &cfg);
        let version;
        if let Some(t) = template {
            let name = t["name"].as_str().filter(|v| !v.is_empty()).ok_or_else(|| anyhow::anyhow!("Missing template name"))?;
            let language = t["language"].as_str().or_else(|| t["lang_code"].as_str()).unwrap_or("en");
            let components = match t["parameters"].as_array().filter(|a| !a.is_empty()) {
                Some(ready) => ready.clone(),
                None => {
                    let templates: Option<Value> = row.try_get("message_templates")?;
                    let template = templates.as_ref().and_then(|v| find_template(v, name, language));
                    build_template_components_from_processed_params(&t["processed_params"], template)
                        .map_err(anyhow::Error::msg)?
                }
            };
            payload["type"] = json!("template"); payload["template"] = json!({"name":name,"language":{"policy":"deterministic","code":language},"components":components}); version = "v13.0";
        } else if let Some(reaction) = reaction_payload(content_attrs.as_ref(), content.as_deref()) {
            payload["type"] = json!("reaction"); payload["reaction"] = reaction; version = interactive_version.as_str();
        } else if let Some(a) = attachments.first() {
            let kind = a["file_type"].as_str().unwrap_or("file"); let kind = if ["image", "audio", "video"].contains(&kind) { kind } else { "document" };
            let link = a["data_url"].as_str().ok_or_else(|| anyhow::anyhow!("Missing attachment URL"))?;
            let link = if link.starts_with('/') { format!("{}{}", st.frontend_url.trim_end_matches('/'), link) } else { link.to_owned() };
            payload["type"] = json!(kind); payload[kind] = json!({"link":link});
            if kind != "audio" { payload[kind]["caption"] = json!(content.unwrap_or_default()); } version = "v24.0";
        } else if let Some(interactive) = (content_type == INPUT_SELECT).then(|| interactive_payload(content_attrs.as_ref(), content.as_deref().unwrap_or_default())).flatten() {
            payload["type"] = json!("interactive"); payload["interactive"] = interactive; version = interactive_version.as_str();
        } else { payload["type"] = json!("text"); payload["text"] = json!({"body":content.unwrap_or_default()}); version = "v13.0"; }
        if payload["type"] != "reaction" && let Some(reply) = content_attrs.as_ref().and_then(|v| v["in_reply_to_external_id"].as_str()) { payload["context"] = json!({"message_id": reply}); }
        let response = reqwest::Client::new().post(format!("{}/{version}/{phone}/messages", base())).bearer_auth(token).header("content-type", "application/json").body(payload.to_string()).send().await?;
        let status = response.status(); let body: Value = serde_json::from_slice(&response.bytes().await?).unwrap_or(Value::Null);
        if !status.is_success() { anyhow::bail!("{}", body["error"]["message"].as_str().unwrap_or("WhatsApp provider request failed")); }
        Ok(body["messages"][0]["id"].as_str().ok_or_else(|| anyhow::anyhow!("Missing WhatsApp message ID"))?.to_owned())
    }.await;
    match result {
        Ok(source) => {
            sqlx::query("UPDATE messages SET source_id = $1, updated_at = now() WHERE id = $2 AND account_id = $3").bind(&source).bind(id).bind(ev.account_id).execute(&st.db).await?;
            record_campaign_send(&st.db, id, ev.account_id, Ok(&source)).await?;
        }
        Err(e) => {
            record_campaign_send(&st.db, id, ev.account_id, Err(&e.to_string())).await?;
            sqlx::query("UPDATE messages SET status = 3, content_attributes = COALESCE(content_attributes, '{}'::json)::jsonb || jsonb_build_object('external_error', $1::text), updated_at = now() WHERE id = $2 AND account_id = $3").bind(e.to_string()).bind(id).bind(ev.account_id).execute(&st.db).await?;
            // The open thread shows the error and the retry button without a reload.
            let conv: i64 = sqlx::query_scalar(
                "SELECT conversation_id::bigint FROM messages WHERE id = $1 AND account_id = $2",
            )
            .bind(id)
            .bind(ev.account_id)
            .fetch_one(&st.db)
            .await?;
            crate::conversations::emit_message_updated(st, conv, id)
                .await
                .map_err(|e| anyhow::anyhow!("{e:?}"))?;
        }
    }
    Ok(())
}

/// Records the provider result on the campaign recipient a message was sent for, if any.
async fn record_campaign_send(
    db: &Db,
    message: i64,
    account: i64,
    result: Result<&str, &str>,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE campaign_recipients r SET status = CASE WHEN $3::text IS NULL THEN 5 ELSE 2 END,
             source_id = $3, error_message = $4, updated_at = now(),
             sent_at = CASE WHEN $3::text IS NULL THEN r.sent_at ELSE now() END,
             failed_at = CASE WHEN $3::text IS NULL THEN now() END
         FROM messages m JOIN conversations c ON c.id = m.conversation_id
         WHERE m.id = $1 AND m.account_id = $2 AND r.account_id = m.account_id AND r.contact_id = c.contact_id
           AND r.campaign_id::text = m.additional_attributes ->> 'campaign_id'",
    )
    .bind(message)
    .bind(account)
    .bind(result.ok())
    .bind(result.err())
    .execute(db)
    .await?;
    Ok(())
}

/// `input_select` in Chatwoot's content type list.
const INPUT_SELECT: i32 = 4;
/// Meta limits: 3 reply buttons of 20 characters; lists take 10 rows of 24 characters and a
/// 20-character menu button.
const MAX_BUTTONS: usize = 3;
const MAX_ROWS: usize = 10;
const BUTTON_TITLE_LEN: usize = 20;
const ROW_TITLE_LEN: usize = 24;
const OPTION_ID_LEN: usize = 200;
const BODY_LEN: usize = 1024;

fn clip(s: &str, max: usize) -> String {
    s.trim().chars().take(max).collect()
}

/// Chatwoot `input_select` → WhatsApp interactive message: up to three options become reply
/// buttons, more become a list. Option ids fall back to the title so replies can be matched.
pub(crate) fn interactive_payload(attrs: Option<&Value>, body: &str) -> Option<Value> {
    let attrs = attrs?;
    let items: Vec<(String, String)> = attrs["items"]
        .as_array()?
        .iter()
        .filter_map(|i| {
            let title = i["title"]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())?;
            let value = i["value"]
                .as_str()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .unwrap_or(title);
            Some((title.to_owned(), clip(value, OPTION_ID_LEN)))
        })
        .take(MAX_ROWS)
        .collect();
    if items.is_empty() {
        return None;
    }
    let body = clip(body, BODY_LEN);
    let body = if body.is_empty() {
        "-".to_owned()
    } else {
        body
    };
    if items.len() <= MAX_BUTTONS {
        let buttons: Vec<Value> = items
            .iter()
            .map(|(title, id)| json!({"type": "reply", "reply": {"id": id, "title": clip(title, BUTTON_TITLE_LEN)}}))
            .collect();
        return Some(
            json!({"type": "button", "body": {"text": body}, "action": {"buttons": buttons}}),
        );
    }
    let rows: Vec<Value> = items
        .iter()
        .map(|(title, id)| json!({"id": id, "title": clip(title, ROW_TITLE_LEN)}))
        .collect();
    let label = attrs["button_label"]
        .as_str()
        .map(|l| clip(l, BUTTON_TITLE_LEN))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| "Options".into());
    Some(
        json!({"type": "list", "body": {"text": body}, "action": {"button": label, "sections": [{"rows": rows}]}}),
    )
}

/// An agent reaction is a message whose content is the emoji, flagged `is_reaction` and pointing at
/// the customer's message through `in_reply_to_external_id`.
pub(crate) fn reaction_payload(attrs: Option<&Value>, emoji: Option<&str>) -> Option<Value> {
    let attrs = attrs?;
    if attrs["is_reaction"].as_bool() != Some(true) {
        return None;
    }
    let target = attrs["in_reply_to_external_id"]
        .as_str()
        .filter(|s| !s.is_empty())?;
    Some(json!({"message_id": target, "emoji": emoji.unwrap_or_default().trim()}))
}

/// Shows "typing…" to the customer (and marks their last message read), as WhatsApp Cloud allows
/// only in reply to a message from the last 24 hours. Meta hides it after 25 seconds or on reply.
pub async fn send_typing(st: AppState, account_id: i64, conv_id: i64) {
    let row = sqlx::query(
        "SELECT m.source_id, w.provider_config FROM messages m
         JOIN conversations c ON c.id = m.conversation_id AND c.account_id = m.account_id
         JOIN inboxes i ON i.id = c.inbox_id AND i.account_id = c.account_id AND i.channel_type = 'Channel::Whatsapp'
         JOIN channel_whatsapp w ON w.id = i.channel_id AND w.account_id = i.account_id AND w.provider = 'whatsapp_cloud'
         WHERE c.id = $1 AND c.account_id = $2 AND m.message_type = 0 AND m.source_id IS NOT NULL
           AND m.created_at > now() - make_interval(hours => $3)
         ORDER BY m.created_at DESC LIMIT 1",
    )
    .bind(conv_id)
    .bind(account_id)
    .bind(crate::conversations::MESSAGING_WINDOW_HOURS as i32)
    .fetch_optional(&st.db)
    .await;
    let Ok(Some(row)) = row else { return };
    let (Ok(wamid), Ok(cfg)) = (
        row.try_get::<String, _>("source_id"),
        row.try_get::<Value, _>("provider_config"),
    ) else {
        return;
    };
    let phone = cfg["phone_number_id"].as_str().unwrap_or("");
    let token = cfg["api_key"].as_str().unwrap_or("");
    if !safe_id(phone) || token.is_empty() {
        return;
    }
    let payload = json!({"messaging_product": "whatsapp", "status": "read", "message_id": wamid, "typing_indicator": {"type": "text"}});
    let sent = reqwest::Client::new()
        .post(format!("{}/{}/{phone}/messages", base(), api_version()))
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(10))
        .header("content-type", "application/json")
        .body(payload.to_string())
        .send()
        .await;
    match sent {
        Ok(r) if !r.status().is_success() => {
            tracing::debug!(status = %r.status(), "WhatsApp typing indicator refused")
        }
        Err(e) => tracing::debug!(error = %e, "WhatsApp typing indicator failed"),
        _ => {}
    }
}

fn normalize_phone_plus(raw: &str) -> String {
    let digits: String = raw.chars().filter(|c| c.is_ascii_digit()).collect();
    format!("+{digits}")
}

fn api_version() -> String {
    std::env::var("WHATSAPP_API_VERSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "v22.0".into())
}

async fn meta_get(
    token: &str,
    path: &str,
    query: &[(&str, &str)],
    err_msg: &str,
) -> Result<Value, ApiError> {
    let resp = reqwest::Client::new()
        .get(format!("{}/{}{path}", base(), api_version()))
        .bearer_auth(token)
        .query(query)
        .send()
        .await
        .map_err(|e| ApiError::bad(format!("{err_msg}: {e}")))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ApiError::bad(format!("{err_msg}: {e}")))?;
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !status.is_success() {
        let detail = val["error"]["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(err_msg);
        return Err(ApiError::bad(detail));
    }
    Ok(val)
}

async fn meta_post(
    token: &str,
    path: &str,
    payload: Value,
    err_msg: &str,
) -> Result<Value, ApiError> {
    let body = serde_json::to_vec(&payload).map_err(|e| ApiError::bad(e.to_string()))?;
    let resp = reqwest::Client::new()
        .post(format!("{}/{}{path}", base(), api_version()))
        .bearer_auth(token)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|e| ApiError::bad(format!("{err_msg}: {e}")))?;
    let status = resp.status();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ApiError::bad(format!("{err_msg}: {e}")))?;
    let val: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !status.is_success() {
        let detail = val["error"]["message"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(err_msg);
        return Err(ApiError::bad(detail));
    }
    Ok(val)
}

async fn subscribe_webhook_meta(
    waba_id: &str,
    phone_number_id: &str,
    access_token: &str,
    callback_url: &str,
    verify_token: &str,
) -> Result<(), ApiError> {
    meta_post(
        access_token,
        &format!("/{waba_id}/subscribed_apps"),
        json!({ "subscribed_fields": ["messages", "smb_message_echoes"] }),
        "App subscription to WABA failed",
    )
    .await?;
    meta_post(
        access_token,
        &format!("/{phone_number_id}"),
        json!({
            "webhook_configuration": {
                "override_callback_uri": callback_url,
                "verify_token": verify_token,
            }
        }),
        "Phone number webhook callback override failed",
    )
    .await?;
    Ok(())
}

async fn validate_manual_setup(
    db: &Db,
    waba_id: &str,
    phone_number_id: &str,
    access_token: &str,
) -> Result<Value, ApiError> {
    if waba_id.trim().is_empty() {
        return Err(ApiError::bad("WABA ID is required"));
    }
    if phone_number_id.trim().is_empty() {
        return Err(ApiError::bad("Phone Number ID is required"));
    }
    if access_token.trim().is_empty() {
        return Err(ApiError::bad("Access token is required"));
    }
    if !safe_id(waba_id) || !safe_id(phone_number_id) {
        return Err(ApiError::bad("Invalid WABA or Phone Number ID"));
    }

    let numbers_resp = meta_get(
        access_token,
        &format!("/{waba_id}/phone_numbers"),
        &[],
        "WABA phone numbers fetch failed",
    )
    .await?;
    let Some(mut phone_data) = numbers_resp["data"].as_array().and_then(|arr| {
        arr.iter()
            .find(|p| p["id"].as_str() == Some(phone_number_id))
            .cloned()
    }) else {
        return Err(ApiError::bad(
            "This Phone Number ID does not belong to the WABA ID you entered.",
        ));
    };

    let status_data = meta_get(
        access_token,
        &format!("/{phone_number_id}"),
        &[("fields", "status,code_verification_status")],
        "Phone number fetch failed",
    )
    .await?;
    if let (Some(dst), Some(src)) = (phone_data.as_object_mut(), status_data.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let ready = phone_data["status"].as_str() == Some("CONNECTED")
        || phone_data["code_verification_status"].as_str() == Some("VERIFIED");
    if !ready {
        return Err(ApiError::bad(
            "Complete phone number verification in Meta before continuing.",
        ));
    }

    let display_phone = phone_data["display_phone_number"]
        .as_str()
        .unwrap_or_default();
    let phone_number = normalize_phone_plus(display_phone);
    let dup_phone: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM channel_whatsapp WHERE phone_number = $1)")
            .bind(&phone_number)
            .fetch_one(db)
            .await?;
    if dup_phone {
        return Err(ApiError::bad(
            "This WhatsApp number is already connected to another inbox.",
        ));
    }
    let dup_pid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM channel_whatsapp WHERE provider_config->>'phone_number_id' = $1)",
    )
    .bind(phone_number_id)
    .fetch_one(db)
    .await?;
    if dup_pid {
        return Err(ApiError::bad(
            "This Phone Number ID is already used by another WhatsApp inbox.",
        ));
    }

    if meta_get(
        access_token,
        &format!("/{waba_id}/message_templates"),
        &[("limit", "1")],
        "template access",
    )
    .await
    .is_err()
    {
        return Err(ApiError::bad(
            "The token can access the number but cannot access message templates. Generate a token with whatsapp_business_management permission.",
        ));
    }

    let perms = meta_get(
        access_token,
        "/me/permissions",
        &[],
        "permissions fetch failed",
    )
    .await
    .map_err(|_| {
        ApiError::bad(
            "The token cannot access WhatsApp messaging. Generate a token with whatsapp_business_messaging permission.",
        )
    })?;
    let granted = perms["data"].as_array().is_some_and(|arr| {
        arr.iter().any(|p| {
            p["permission"].as_str() == Some("whatsapp_business_messaging")
                && p["status"].as_str() == Some("granted")
        })
    });
    if !granted {
        return Err(ApiError::bad(
            "The token cannot access WhatsApp messaging. Generate a token with whatsapp_business_messaging permission.",
        ));
    }

    let verified_name = phone_data["verified_name"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let suggested = format!(
        "{} WhatsApp",
        verified_name.as_deref().unwrap_or(&phone_number)
    );
    Ok(json!({
        "verified_name": verified_name,
        "display_phone_number": phone_number,
        "phone_number_id": phone_number_id,
        "waba_id": waba_id,
        "template_access": true,
        "suggested_inbox_name": suggested,
    }))
}

/// POST /whatsapp/authorization — embedded signup create or reauthorize
async fn embedded_authorization(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let code = body["code"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Required parameters are missing: code"))?;
    let waba_id = body["waba_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && safe_id(s))
        .ok_or_else(|| ApiError::bad("Required parameters are missing: waba_id"))?;
    let phone_number_id_param = body["phone_number_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && safe_id(s));
    let inbox_id_param = body["inbox_id"].as_i64();

    let app_id = std::env::var("WHATSAPP_APP_ID").unwrap_or_default();
    let app_secret = std::env::var("WHATSAPP_APP_SECRET").unwrap_or_default();
    let tok_resp = reqwest::Client::new()
        .get(format!("{}/{}/oauth/access_token", base(), api_version()))
        .query(&[
            ("client_id", app_id.as_str()),
            ("client_secret", app_secret.as_str()),
            ("code", code),
        ])
        .send()
        .await
        .map_err(|e| ApiError::bad(format!("Token exchange failed: {e}")))?;
    if !tok_resp.status().is_success() {
        return Err(ApiError::bad("Token exchange failed"));
    }
    let tok_val: Value =
        serde_json::from_slice(&tok_resp.bytes().await.unwrap_or_default()).unwrap_or(Value::Null);
    let access_token = tok_val["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Token exchange returned empty access_token"))?;

    let numbers = meta_get(
        access_token,
        &format!("/{waba_id}/phone_numbers"),
        &[],
        "WABA phone numbers fetch failed",
    )
    .await?;
    let phone_entry = numbers["data"]
        .as_array()
        .and_then(|arr| {
            if let Some(pid) = phone_number_id_param {
                arr.iter().find(|p| p["id"].as_str() == Some(pid)).cloned()
            } else {
                arr.first().cloned()
            }
        })
        .ok_or_else(|| ApiError::bad("No phone numbers found for WABA"))?;
    let pid = phone_entry["id"]
        .as_str()
        .unwrap_or(phone_number_id_param.unwrap_or(""));
    let phone_number =
        normalize_phone_plus(phone_entry["display_phone_number"].as_str().unwrap_or(pid));
    let verified_name = phone_entry["verified_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(&phone_number);
    let verify_token = uuid::Uuid::new_v4().simple().to_string();
    let provider_config = json!({
        "api_key": access_token,
        "phone_number_id": pid,
        "business_account_id": waba_id,
        "webhook_verify_token": verify_token,
        "source": "embedded_signup",
    });

    let (inbox_id, inbox_name) = if let Some(iid) = inbox_id_param {
        let row = sqlx::query(
            "SELECT i.channel_id::bigint AS channel_id, i.name FROM inboxes i WHERE i.id::bigint = $1 AND i.account_id::bigint = $2 AND i.channel_type = 'Channel::Whatsapp'",
        )
        .bind(iid)
        .bind(account_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(ApiError::not_found)?;
        let ch_id: i64 = row.try_get("channel_id")?;
        let name: String = row.try_get("name")?;
        sqlx::query(
            "UPDATE channel_whatsapp SET phone_number = $2, provider_config = $3, updated_at = now() WHERE id::bigint = $1 AND account_id::bigint = $4",
        )
        .bind(ch_id)
        .bind(&phone_number)
        .bind(&provider_config)
        .bind(account_id)
        .execute(&st.db)
        .await?;
        (iid, name)
    } else {
        let mut tx = st.db.begin().await?;
        crate::inboxes::lock_and_check_inbox_limit(&mut tx, account_id).await?;
        let ch_id: i64 = sqlx::query_scalar(
            "INSERT INTO channel_whatsapp (account_id, phone_number, provider, provider_config, created_at, updated_at)
             VALUES ($1, $2, 'whatsapp_cloud', $3, now(), now()) RETURNING id::bigint",
        )
        .bind(account_id as i32)
        .bind(&phone_number)
        .bind(&provider_config)
        .fetch_one(&mut *tx)
        .await?;
        let iid: i64 = sqlx::query_scalar(
            "INSERT INTO inboxes (channel_id, account_id, name, channel_type, created_at, updated_at)
             VALUES ($1, $2, $3, 'Channel::Whatsapp', now(), now()) RETURNING id::bigint",
        )
        .bind(ch_id)
        .bind(account_id)
        .bind(verified_name)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO inbox_members (user_id, inbox_id, created_at, updated_at) VALUES ($1, $2, now(), now())",
        )
        .bind(user.id)
        .bind(iid)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        (iid, verified_name.to_string())
    };
    st.hub.invalidate_cache(account_id, "inbox");

    let callback_url = format!(
        "{}/webhooks/whatsapp/{phone_number}",
        st.frontend_url.trim_end_matches('/')
    );
    let _ = subscribe_webhook_meta(waba_id, pid, access_token, &callback_url, &verify_token).await;

    let mut resp = json!({
        "success": true,
        "id": inbox_id,
        "name": inbox_name,
        "channel_type": "whatsapp",
    });
    if inbox_id_param.is_some() {
        resp["message"] = json!("Inbox reauthorized successfully");
    }
    Ok(Json(resp))
}

/// POST /whatsapp/manual/preview
async fn manual_preview(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let waba_id = body["waba_id"].as_str().unwrap_or("");
    let phone_number_id = body["phone_number_id"].as_str().unwrap_or("");
    let access_token = body["access_token"].as_str().unwrap_or("");
    Ok(Json(
        validate_manual_setup(&st.db, waba_id, phone_number_id, access_token).await?,
    ))
}

/// POST /whatsapp/manual/connect
async fn manual_connect(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let waba_id = body["waba_id"].as_str().unwrap_or("");
    let phone_number_id = body["phone_number_id"].as_str().unwrap_or("");
    let access_token = body["access_token"].as_str().unwrap_or("");
    let app_secret = body["app_secret"].as_str().unwrap_or("");
    let preview = validate_manual_setup(&st.db, waba_id, phone_number_id, access_token).await?;
    let phone_number = preview["display_phone_number"].as_str().unwrap_or("");
    let inbox_name = body["inbox_name"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            preview["suggested_inbox_name"]
                .as_str()
                .unwrap_or("WhatsApp")
        });
    let verify_token = uuid::Uuid::new_v4().simple().to_string();
    let cfg = json!({
        "api_key": access_token,
        "phone_number_id": preview["phone_number_id"],
        "business_account_id": preview["waba_id"],
        "app_secret": app_secret,
        "webhook_verify_token": verify_token,
        "source": "manual_setup_v2",
    });

    let mut tx = st.db.begin().await?;
    crate::inboxes::lock_and_check_inbox_limit(&mut tx, account_id).await?;
    let ch_id: i64 = sqlx::query_scalar(
        "INSERT INTO channel_whatsapp (account_id, phone_number, provider, provider_config, created_at, updated_at)
         VALUES ($1, $2, 'whatsapp_cloud', $3, now(), now()) RETURNING id::bigint",
    )
    .bind(account_id as i32)
    .bind(phone_number)
    .bind(&cfg)
    .fetch_one(&mut *tx)
    .await?;
    let inbox_id: i64 = sqlx::query_scalar(
        "INSERT INTO inboxes (channel_id, account_id, name, channel_type, created_at, updated_at)
         VALUES ($1, $2, $3, 'Channel::Whatsapp', now(), now()) RETURNING id::bigint",
    )
    .bind(ch_id)
    .bind(account_id)
    .bind(inbox_name)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO inbox_members (user_id, inbox_id, created_at, updated_at) VALUES ($1, $2, now(), now())",
    )
    .bind(user.id)
    .bind(inbox_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    st.hub.invalidate_cache(account_id, "inbox");

    let callback_url = format!(
        "{}/webhooks/whatsapp/{phone_number}",
        st.frontend_url.trim_end_matches('/')
    );
    let webhook_err = subscribe_webhook_meta(
        preview["waba_id"].as_str().unwrap_or(waba_id),
        preview["phone_number_id"]
            .as_str()
            .unwrap_or(phone_number_id),
        access_token,
        &callback_url,
        &verify_token,
    )
    .await
    .err()
    .map(|e| format!("{e:?}"));

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": inbox_id,
            "name": inbox_name,
            "number_access": true,
            "template_access": true,
            "webhook_setup": webhook_err.is_none(),
            "webhook_error": webhook_err,
        })),
    ))
}

async fn load_manual_whatsapp_inbox(
    db: &Db,
    account_id: i64,
    inbox_id: i64,
) -> Result<(String, Value), ApiError> {
    let row = sqlx::query(
        "SELECT w.phone_number, w.provider_config
         FROM inboxes i
         JOIN channel_whatsapp w ON w.id = i.channel_id AND w.account_id = i.account_id
         WHERE i.id::bigint = $1 AND i.account_id::bigint = $2 AND i.channel_type = 'Channel::Whatsapp'",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let phone: String = row.try_get("phone_number")?;
    let cfg: Value = row.try_get("provider_config")?;
    if cfg["source"].as_str() != Some("manual_setup_v2") {
        return Err(ApiError::not_found());
    }
    Ok((phone, cfg))
}

async fn fetch_manual_webhook_status(
    frontend_url: &str,
    phone: &str,
    cfg: &Value,
) -> Result<Value, ApiError> {
    let token = cfg["api_key"].as_str().unwrap_or("");
    let pid = cfg["phone_number_id"].as_str().unwrap_or("");
    let waba_id = cfg["business_account_id"].as_str().unwrap_or("");
    let callback_url = format!(
        "{}/webhooks/whatsapp/{phone}",
        frontend_url.trim_end_matches('/')
    );
    let phone_resp = meta_get(
        token,
        &format!("/{pid}"),
        &[("fields", "webhook_configuration")],
        "Phone number fetch failed",
    )
    .await?;
    let wh_cfg = &phone_resp["webhook_configuration"];
    let callback_configured = [
        "override_callback_uri",
        "phone_number",
        "whatsapp_business_account",
        "application",
    ]
    .iter()
    .any(|k| wh_cfg[*k].as_str() == Some(callback_url.as_str()));
    let subs = meta_get(
        token,
        &format!("/{waba_id}/subscribed_apps"),
        &[],
        "WABA webhook subscription fetch failed",
    )
    .await?;
    let subscription_verified = subs["data"].as_array().is_some_and(|arr| !arr.is_empty());
    Ok(json!({
        "callback_verified": callback_configured,
        "callback_configured": callback_configured,
        "callback_url": callback_url,
        "subscription_verified": subscription_verified,
    }))
}

/// GET /whatsapp/manual/{inbox_id}/webhook_status
async fn manual_webhook_status(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, inbox_id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let (phone, cfg) = load_manual_whatsapp_inbox(&st.db, account_id, inbox_id).await?;
    Ok(Json(
        fetch_manual_webhook_status(&st.frontend_url, &phone, &cfg).await?,
    ))
}

/// POST /whatsapp/manual/{inbox_id}/setup_webhook
async fn manual_setup_webhook(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, inbox_id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let (phone, cfg) = load_manual_whatsapp_inbox(&st.db, account_id, inbox_id).await?;
    let token = cfg["api_key"].as_str().unwrap_or("");
    let pid = cfg["phone_number_id"].as_str().unwrap_or("");
    let waba_id = cfg["business_account_id"].as_str().unwrap_or("");
    let verify_token = cfg["webhook_verify_token"].as_str().unwrap_or("");
    let callback_url = format!(
        "{}/webhooks/whatsapp/{phone}",
        st.frontend_url.trim_end_matches('/')
    );
    subscribe_webhook_meta(waba_id, pid, token, &callback_url, verify_token).await?;
    Ok(Json(
        fetch_manual_webhook_status(&st.frontend_url, &phone, &cfg).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_fail_closed() {
        assert!(super::verify(
            "key",
            "sha256=9307b3b915efb5171ff14d8cb55fbcc798c6c0ef1456d66ded1a6aa723a58b7b",
            b"hello"
        ));
        assert!(!super::verify("", "sha256=00", b"hello"));
        assert!(!super::verify("key", "sha256=00", b"hello"));
    }

    #[tokio::test]
    async fn whatsapp_dedup_guard_and_lock_fallback() {
        let mut g1 = DedupGuard::acquire(99, "wamid.1").expect("first acquire");
        assert!(DedupGuard::acquire(99, "wamid.1").is_none());
        g1.release();
        let g2 = DedupGuard::acquire(99, "wamid.1").expect("re-acquire after release");
        drop(g2);

        let lock = whatsapp_sender_lock(99, "15550001");
        let _held = lock.clone().lock_owned().await;
        let res = tokio::time::timeout(
            std::time::Duration::from_millis(15),
            lock.clone().lock_owned(),
        )
        .await;
        assert!(res.is_err());
    }

    #[test]
    fn identity_changes_pair_previous_and_current_ids() {
        let (old, new) = rotation(&json!({"type": "user_changed_number", "wa_id": "62812",
            "previous_user_id": "ID.a", "user_id": "ID.b"}));
        assert_eq!(
            (old, new),
            (vec!["ID.a".into()], vec!["ID.b".into(), "62812".into()])
        );
        assert!(
            rotation(&json!({"type": "other", "user_id": "ID.b"}))
                .1
                .is_empty()
        );
    }

    #[test]
    fn inbound_payloads_follow_chatwoot() {
        assert_eq!(
            message_content(&json!({"type": "button", "button": {"text": "Yes"}})),
            "Yes"
        );
        assert_eq!(
            message_content(&json!({"type": "image", "image": {"caption": "c"}})),
            "c"
        );
        assert_eq!(
            status_error(
                &json!({"status": "failed", "errors": [{"code": 131047, "title": "Re-engagement"}]})
            )
            .as_deref(),
            Some("131047: Re-engagement")
        );
        assert_eq!(
            peer_ids(
                &json!({"from": "62811"}),
                &json!({"contacts": [{"user_id": "ID.a1"}]}),
                false
            ),
            ["62811", "ID.a1"]
        );
        assert_eq!(
            peer_ids(&json!({"from": "1", "to": "62811"}), &json!({}), true),
            ["62811"]
        );
        let cards = contact_attachments(
            &json!({"name": {"first_name": "A"}, "phones": [{"phone": "+1"}, {"phone": "+2"}]}),
        );
        assert_eq!(
            cards[1],
            json!({"file_type": 8, "title": "+2", "meta": {"firstName": "A"}})
        );
        let flow = inbound_attributes(
            &json!({"id": "w", "interactive": {"nfm_reply": {"response_json": "{\"a\":1}"}}}),
            false,
        );
        assert_eq!(flow["whatsapp_flow_response"]["response_json"]["a"], 1);
        assert_eq!(
            location_attachment(&json!({"latitude": 1.5, "name": "N", "address": "A"}))["title"],
            "N, A"
        );
    }

    #[test]
    fn messaging_account_id_and_processed_params_helpers_work() {
        let mut payload = json!({ "messaging_product": "whatsapp" });
        insert_messaging_account_id(&mut payload, &json!({ "messaging_account_id": "waba-99" }));
        assert_eq!(payload["messaging_account_id"], "waba-99");

        let mut unchanged = json!({ "messaging_product": "whatsapp" });
        insert_messaging_account_id(&mut unchanged, &json!({}));
        assert!(unchanged.get("messaging_account_id").is_none());

        assert!(is_not_messaging_account_err(Some(
            &json!({ "error": { "error_subcode": 2_388_339 } })
        )));
        assert!(!is_not_messaging_account_err(Some(
            &json!({ "error": { "error_subcode": 190 } })
        )));

        let comps = build_template_components_from_processed_params(
            &json!({
                "header": { "media_url": "https://example.com/a.png", "media_type": "image" },
                "body": { "1": "Priya", "2": "ORD-9" }
            }),
            None,
        )
        .unwrap();
        assert_eq!(comps.len(), 2);
        assert_eq!(comps[0]["type"], "header");
        assert_eq!(comps[1]["type"], "body");
    }

    fn texts(component: &Value) -> Vec<&str> {
        component["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["text"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn template_params_keep_numeric_order_and_accept_legacy_shapes() {
        let body: serde_json::Map<String, Value> = (1..=10)
            .map(|n| (n.to_string(), json!(format!("v{n}"))))
            .collect();
        let want: Vec<String> = (1..=10).map(|n| format!("v{n}")).collect();
        for input in [
            json!({ "body": body }),
            Value::Object(body.clone()),
            json!(want),
        ] {
            let c = build_template_components_from_processed_params(&input, None).unwrap();
            assert_eq!(c.len(), 1);
            assert_eq!(texts(&c[0]), want);
        }
    }

    #[test]
    fn template_named_params_document_header_and_buttons() {
        let templates = json!([{"name": "n", "language": "en_US", "status": "APPROVED",
            "parameter_format": "NAMED",
            "components": [{"type": "HEADER", "format": "DOCUMENT"}]}]);
        let template = find_template(&templates, "n", "en_us");
        assert!(template.is_some());
        let c = build_template_components_from_processed_params(
            &json!({
                "header": {"media_url": "https://e.com/a b.pdf", "media_type": "document", "media_name": "Invoice.pdf"},
                "body": {"name": "<Ayu>"},
                "buttons": [null, {"type": "url", "parameter": " x1 "}, {"type": "copy_code", "parameter": "SAVE"}]
            }),
            template,
        )
        .unwrap();
        assert_eq!(
            c[0]["parameters"][0]["document"],
            json!({"link": "https://e.com/a%20b.pdf", "filename": "Invoice.pdf"})
        );
        assert_eq!(
            c[1]["parameters"][0],
            json!({"type": "text", "parameter_name": "name", "text": "Ayu"})
        );
        assert_eq!(
            (
                &c[2]["index"],
                &c[2]["sub_type"],
                &c[2]["parameters"][0]["text"]
            ),
            (&json!(1), &json!("url"), &json!("x1"))
        );
        assert_eq!(
            c[3]["parameters"][0],
            json!({"type": "coupon_code", "coupon_code": "SAVE"})
        );
        assert!(
            build_template_components_from_processed_params(
                &json!({"buttons": [{"type": "copy_code", "parameter": "0123456789abcdef"}]}),
                None
            )
            .is_err()
        );
    }
}

/// Approved synced template matching name and language (Chatwoot `TemplateProcessorService#find_template`).
fn find_template<'a>(templates: &'a Value, name: &str, language: &str) -> Option<&'a Value> {
    templates.as_array()?.iter().find(|t| {
        t["name"].as_str() == Some(name)
            && t["language"]
                .as_str()
                .is_some_and(|l| l.eq_ignore_ascii_case(language))
            && t["status"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("approved"))
    })
}

/// Ruby's `present?` for a JSON parameter value.
fn present(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
        Value::Number(_) => true,
    }
}

fn plain(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

fn sanitize_parameter(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '"' | '\''))
        .take(1000)
        .collect()
}

/// Chatwoot `TemplateParameterConverterService`: legacy arrays and flat hashes become body params.
fn normalize_to_enhanced(processed: &Value) -> Result<Value, String> {
    let body: serde_json::Map<String, Value> = match processed {
        Value::Null => Default::default(),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .map(|(i, v)| ((i + 1).to_string(), json!(plain(v))))
            .collect(),
        Value::Object(o) => {
            let component = ["body", "header", "footer", "buttons"]
                .iter()
                .any(|k| o.contains_key(*k));
            let hash_or_null = |k: &str| processed[k].is_null() || processed[k].is_object();
            let buttons = &processed["buttons"];
            let valid_buttons = buttons.is_null()
                || buttons.as_array().is_some_and(|a| {
                    a.iter()
                        .all(|b| b.is_null() || (b.is_object() && !b["type"].is_null()))
                });
            if component && hash_or_null("body") && hash_or_null("header") && valid_buttons {
                return Ok(processed.clone());
            }
            o.iter()
                .map(|(k, v)| (k.clone(), json!(plain(v))))
                .collect()
        }
        other => return Err(format!("Unknown legacy template parameter format: {other}")),
    };
    Ok(if body.is_empty() {
        json!({})
    } else {
        json!({ "body": body })
    })
}

/// Present `(key, value)` pairs; positional keys in numeric order ("2" before "10").
fn ordered(map: &Value, named: bool) -> Vec<(&str, &Value)> {
    let mut entries: Vec<(&str, &Value)> = map
        .as_object()
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.as_str(), v))
        .filter(|(_, v)| present(v))
        .collect();
    if !named {
        entries.sort_by_key(|(k, _)| k.parse::<i64>().unwrap_or(0));
    }
    entries
}

fn build_parameter(value: &Value) -> Value {
    let pick = |keys: &[&str]| {
        Value::Object(
            keys.iter()
                .map(|k| ((*k).to_owned(), value[*k].clone()))
                .collect(),
        )
    };
    match value["type"].as_str() {
        Some("currency") => {
            json!({"type": "currency", "currency": pick(&["fallback_value", "code", "amount_1000"])})
        }
        Some("date_time") => {
            json!({"type": "date_time", "date_time": pick(&["fallback_value", "day_of_week", "day_of_month", "month", "year"])})
        }
        _ => json!({"type": "text", "text": sanitize_parameter(&plain(value))}),
    }
}

fn text_parameter(key: &str, value: &Value, named: bool) -> Value {
    if named {
        json!({"type": "text", "parameter_name": key, "text": sanitize_parameter(&plain(value))})
    } else {
        build_parameter(value)
    }
}

fn media_parameter(header: &Value) -> Result<Option<Value>, String> {
    let (Some(url), Some(kind)) = (
        header["media_url"]
            .as_str()
            .filter(|s| !s.trim().is_empty()),
        header["media_type"]
            .as_str()
            .filter(|s| !s.trim().is_empty()),
    ) else {
        return Ok(None);
    };
    let url = url::Url::parse(&sanitize_parameter(url))
        .map_err(|e| format!("Invalid URL format: {e}"))?;
    if !["http", "https"].contains(&url.scheme()) {
        return Err(format!("Invalid URL scheme: {}", url.scheme()));
    }
    let url = url.to_string();
    if url.len() > 2000 {
        return Err("URL too long (max 2000 characters)".into());
    }
    let kind = kind.to_lowercase();
    let mut media = json!({ "link": url });
    match kind.as_str() {
        "image" | "video" => {}
        "document" => {
            if let Some(name) = header["media_name"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
            {
                media["filename"] = json!(name);
            }
        }
        other => return Err(format!("Unsupported media type: {other}")),
    }
    let mut param = json!({ "type": kind });
    param[kind.as_str()] = media;
    Ok(Some(param))
}

fn button_parameter(button: &Value) -> Result<Value, String> {
    let parameter = plain(match &button["parameter"] {
        Value::Null => return text_or_coupon(button, String::new()),
        v => v,
    });
    text_or_coupon(button, parameter.trim().to_owned())
}

fn text_or_coupon(button: &Value, parameter: String) -> Result<Value, String> {
    if button["type"] != "copy_code" {
        return Ok(json!({"type": "text", "text": parameter}));
    }
    if parameter.is_empty() {
        return Err("Coupon code cannot be empty".into());
    }
    if parameter.chars().count() > 15 {
        return Err("Coupon code cannot exceed 15 characters".into());
    }
    Ok(json!({"type": "coupon_code", "coupon_code": parameter}))
}

/// Port of Chatwoot `TemplateProcessorService` + `PopulateTemplateParametersService`. `template` is
/// the synced template; without it parameters are positional and the header type follows the input.
pub(crate) fn build_template_components_from_processed_params(
    processed: &Value,
    template: Option<&Value>,
) -> Result<Vec<Value>, String> {
    let processed = normalize_to_enhanced(processed)?;
    let named = template.is_some_and(|t| t["parameter_format"] == "NAMED");
    let text_header = template
        .and_then(|t| t["components"].as_array())
        .and_then(|c| c.iter().find(|c| c["type"] == "HEADER"))
        .map(|h| h["format"] == "TEXT")
        .unwrap_or_else(|| processed["header"]["media_url"].is_null());
    let mut components = Vec::new();
    let mut push = |kind: &str, parameters: Vec<Value>| {
        if !parameters.is_empty() {
            components.push(json!({"type": kind, "parameters": parameters}));
        }
    };
    let header = &processed["header"];
    let header_params = if text_header {
        ordered(header, named)
            .into_iter()
            .map(|(k, v)| text_parameter(k, v, named))
            .collect()
    } else {
        media_parameter(header)?.into_iter().collect()
    };
    push("header", header_params);
    push(
        "body",
        ordered(&processed["body"], named)
            .into_iter()
            .map(|(k, v)| text_parameter(k, v, named))
            .collect(),
    );
    push(
        "footer",
        ordered(&processed["footer"], false)
            .into_iter()
            .map(|(_, v)| build_parameter(v))
            .collect(),
    );
    // The index is the button's position in the template, so empty slots still count.
    for (index, button) in processed["buttons"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if button.is_null() || !(button["type"] == "url" || present(&button["parameter"])) {
            continue;
        }
        components.push(json!({
            "type": "button",
            "sub_type": button["type"].as_str().unwrap_or("url"),
            "index": index,
            "parameters": [button_parameter(button)?],
        }));
    }
    Ok(components)
}

#[cfg(test)]
mod interactive_tests {
    use super::*;

    #[test]
    fn three_options_become_reply_buttons() {
        let attrs = json!({"items": [{"title": "Sí", "value": "yes"}, {"title": "No"}, {"title": "Hablar con un asesor humano ya"}]});
        let p = interactive_payload(Some(&attrs), "¿Confirmás el pedido?").unwrap();
        assert_eq!(p["type"], "button");
        assert_eq!(p["body"]["text"], "¿Confirmás el pedido?");
        let buttons = p["action"]["buttons"].as_array().unwrap();
        assert_eq!(buttons.len(), 3);
        assert_eq!(buttons[0]["reply"]["id"], "yes");
        assert_eq!(buttons[1]["reply"]["id"], "No");
        assert_eq!(
            buttons[2]["reply"]["title"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            20
        );
    }

    #[test]
    fn more_options_become_a_list() {
        let items: Vec<Value> = (1..=12)
            .map(|n| json!({"title": format!("Opción {n}")}))
            .collect();
        let attrs = json!({"items": items, "button_label": "Ver menú"});
        let p = interactive_payload(Some(&attrs), "Elegí").unwrap();
        assert_eq!(p["type"], "list");
        assert_eq!(p["action"]["button"], "Ver menú");
        assert_eq!(
            p["action"]["sections"][0]["rows"].as_array().unwrap().len(),
            10
        );
    }

    #[test]
    fn empty_items_send_nothing_interactive() {
        assert!(interactive_payload(Some(&json!({"items": [{"title": " "}]})), "x").is_none());
        assert!(interactive_payload(None, "x").is_none());
    }

    #[test]
    fn reaction_needs_flag_and_target() {
        let attrs = json!({"is_reaction": true, "in_reply_to_external_id": "wamid.1"});
        assert_eq!(
            reaction_payload(Some(&attrs), Some("👍")).unwrap(),
            json!({"message_id": "wamid.1", "emoji": "👍"})
        );
        assert!(reaction_payload(Some(&json!({"is_reaction": true})), Some("👍")).is_none());
        assert!(
            reaction_payload(
                Some(&json!({"in_reply_to_external_id": "wamid.1"})),
                Some("👍")
            )
            .is_none()
        );
    }
}
