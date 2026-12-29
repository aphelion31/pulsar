use crate::common::{ApiError, ApiResult, AppState};
use crate::conversations::{
    CONV_COLS, Conv, MSG_COLS, Msg, emit, emit_conv, insert_message, msg_json, reload,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2_compat::Sha256;

pub fn routes() -> Router<AppState> {
    Router::new().route("/public/api/v1/inboxes/{inbox_identifier}", get(show))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts", axum::routing::post(contact_create))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}", get(contact_show).patch(contact_update).put(contact_update))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations", get(conv_index).post(conv_create))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations/{id}", get(conv_show))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations/{id}/toggle_status", axum::routing::post(toggle_status))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations/{id}/toggle_typing", axum::routing::post(toggle_typing))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations/{id}/update_last_seen", axum::routing::post(update_last_seen))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations/{id}/messages", get(message_index).post(message_create))
        .route("/public/api/v1/inboxes/{inbox_identifier}/contacts/{contact_identifier}/conversations/{id}/messages/{message_id}", axum::routing::patch(message_update).put(message_update))
        .route("/public/api/v1/csat_survey/{uuid}", get(csat_show).patch(csat_update).put(csat_update))
}

// ---------- csat_survey (public/api/v1/csat_survey_controller.rb) ----------

const INPUT_CSAT_TYPE: i32 = 9;

fn csat_expired_response(window: i64) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "error": format!("You cannot update the CSAT survey after {window} days"),
            "error_code": "csat_survey_expired"
        })),
    )
        .into_response()
}

/// Survey message of a conversation addressed by its uuid. Mirrors `@conversation.messages.find_by!(content_type: 'input_csat')`.
async fn csat_message(st: &AppState, uuid: &str) -> Result<(Msg, Conv), ApiError> {
    let uuid = uuid::Uuid::parse_str(uuid).map_err(|_| ApiError::not_found())?;
    let mid: i64 = sqlx::query_scalar(
        "SELECT m.id::bigint FROM conversations c JOIN messages m ON m.conversation_id = c.id
         WHERE c.uuid = $1 AND m.account_id = c.account_id AND m.private = false AND m.content_type = $2 ORDER BY m.id LIMIT 1",
    )
    .bind(uuid)
    .bind(INPUT_CSAT_TYPE)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let m: Msg = sqlx::query_as(&format!(
        "SELECT {MSG_COLS} FROM messages m WHERE m.id = $1"
    ))
    .bind(mid as i32)
    .fetch_one(&st.db)
    .await?;
    let c = reload(&st.db, m.conversation_id).await?;
    Ok((m, c))
}

/// Mirrors public/api/v1/models/_csat_survey.json.jbuilder.
async fn csat_json(st: &AppState, m: &Msg, c: &Conv) -> Result<Value, ApiError> {
    let row: Option<(Option<Value>, String, i32)> = sqlx::query_as(
        "SELECT i.csat_config, i.name, COALESCE(a.locale, 0) FROM inboxes i JOIN accounts a ON a.id = i.account_id WHERE i.id = $1",
    )
    .bind(c.inbox_id as i32)
    .fetch_optional(&st.db)
    .await?;
    let (config, inbox_name, locale) = row.ok_or_else(ApiError::not_found)?;
    // #17079: public and unauthenticated, expose only what the customer submitted.
    let response: Option<Value> = sqlx::query_scalar(
        "SELECT row_to_json(r)::jsonb FROM (SELECT rating, feedback_message FROM csat_survey_responses WHERE message_id = $1) r",
    )
    .bind(m.id as i32)
    .fetch_optional(&st.db)
    .await?;
    let config = config.unwrap_or(json!({}));
    Ok(json!({
        "id": m.id,
        "csat_survey_response": response,
        "display_type": config["display_type"].as_str().unwrap_or("emoji"),
        "content": config["message"],
        "inbox_avatar_url": "",
        "inbox_name": inbox_name,
        "locale": crate::auth::locale_code(locale),
        "conversation_id": c.display_id,
        "created_at": m.created_at.and_utc().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    }))
}

async fn csat_show(State(st): State<AppState>, Path(uuid): Path<String>) -> ApiResult {
    let (m, c) = csat_message(&st, &uuid).await?;
    Ok(Json(csat_json(&st, &m, &c).await?))
}

/// Mirrors CsatSurveyController#update: locked after inbox CSAT window (default 14 days), otherwise store `submitted_values` (permitted keys
/// only) and emit message.updated so the csat listener records the rating.
async fn csat_update(
    State(st): State<AppState>,
    Path(uuid): Path<String>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let (m, c) = csat_message(&st, &uuid).await?;
    let window = crate::inboxes::csat_response_window_days(&st.db, c.inbox_id).await;
    if crate::inboxes::csat_survey_expired(
        INPUT_CSAT_TYPE,
        m.created_at.and_utc().timestamp(),
        chrono::Utc::now().timestamp(),
        window,
    ) {
        return Ok(csat_expired_response(window));
    }
    let sv = &body["message"]["submitted_values"];
    if !sv.is_null() {
        let resp = &sv["csat_survey_response"];
        if let Some(r) = resp.get("rating").filter(|r| !r.is_null()) {
            let ok = r
                .as_i64()
                .or_else(|| r.as_str().and_then(|s| s.parse().ok()))
                .is_some_and(|n| (1..=5).contains(&n));
            if !ok {
                return Err(ApiError::bad("Rating is not included in the list"));
            }
        }
        let mut permitted = json!({});
        for k in ["name", "title", "value"] {
            if let Some(v) = sv.get(k).filter(|v| !v.is_null()) {
                permitted[k] = v.clone();
            }
        }
        if resp.is_object() {
            let mut r = json!({});
            for k in ["feedback_message", "rating"] {
                if let Some(v) = resp.get(k).filter(|v| !v.is_null()) {
                    r[k] = v.clone();
                }
            }
            permitted["csat_survey_response"] = r;
        }
        sqlx::query("UPDATE messages SET content_attributes = jsonb_set(coalesce(content_attributes::jsonb,'{}'::jsonb), '{submitted_values}', $1::jsonb), updated_at = now() WHERE id = $2")
            .bind(permitted)
            .bind(m.id as i32)
            .execute(&st.db)
            .await?;
        let fresh: Msg = sqlx::query_as(&format!(
            "SELECT {MSG_COLS} FROM messages m WHERE m.id = $1"
        ))
        .bind(m.id as i32)
        .fetch_one(&st.db)
        .await?;
        let data = msg_json(&st.db, &fresh, &c).await;
        emit(&st, &c, "message.updated", data).await;
    }
    Ok(Json(csat_json(&st, &m, &c).await?).into_response())
}

async fn message_index(
    State(st): State<AppState>,
    Path((ident, source, id)): Path<(String, String, i64)>,
    query: axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let c = scoped_conv(&st, &ident, &source, id).await?;
    let before = query
        .get("before")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(i64::MAX);
    let mut rows: Vec<Msg> = sqlx::query_as(&format!(
        "SELECT {MSG_COLS} FROM messages m WHERE m.conversation_id = $1 AND m.account_id = $2 AND m.private = false AND m.message_type <> 2 AND m.id < $3 ORDER BY m.created_at DESC, m.id DESC LIMIT 20"
    ))
    .bind(c.id as i32)
    .bind(c.account_id as i32)
    .bind(before)
    .fetch_all(&st.db)
    .await?;
    rows.reverse();
    let preloaded = crate::conversations::preload_message_payloads(&st.db, &c, &rows, false).await;
    let result: Vec<Value> = preloaded
        .messages
        .into_iter()
        .map(|v| shape_public_message(&v))
        .collect();
    Ok(Json(json!(result)))
}
async fn message_create(
    State(st): State<AppState>,
    Path((ident, source, id)): Path<(String, String, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let c = scoped_conv(&st, &ident, &source, id).await?;
    let content = body["content"]
        .as_str()
        .ok_or_else(|| ApiError::bad("Content is required"))?;
    let value = insert_message(
        &st,
        &c,
        c.contact_id.map(|id| ("Contact", id)),
        content,
        0,
        false,
        0,
        json!({}),
        body["echo_id"].as_str(),
    )
    .await?;
    let mid = value["id"]
        .as_i64()
        .ok_or_else(|| ApiError::bad("Message creation failed"))?;
    let m: Msg = sqlx::query_as(&format!("SELECT {MSG_COLS} FROM messages m WHERE m.id = $1 AND m.conversation_id = $2 AND m.account_id = $3"))
        .bind(mid as i32).bind(c.id as i32).bind(c.account_id as i32).fetch_one(&st.db).await?;
    Ok(Json(public_message(&st, &c, &m).await))
}
async fn message_update(
    State(st): State<AppState>,
    Path((ident, source, id, mid)): Path<(String, String, i64, i64)>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let mid = i32::try_from(mid).map_err(|_| ApiError::not_found())?;
    let c = scoped_conv(&st, &ident, &source, id).await?;
    let m: Msg = sqlx::query_as(&format!("SELECT {MSG_COLS} FROM messages m WHERE m.id = $1 AND m.conversation_id = $2 AND m.account_id = $3 AND {}", crate::conversations::AWAITING_CONTACT_INPUT_SQL))
        .bind(mid as i32).bind(c.id as i32).bind(c.account_id as i32).fetch_one(&st.db).await?;
    let window = crate::inboxes::csat_response_window_days(&st.db, c.inbox_id).await;
    if crate::inboxes::csat_survey_expired(
        m.content_type,
        m.created_at.and_utc().timestamp(),
        chrono::Utc::now().timestamp(),
        window,
    ) {
        return Ok(csat_expired_response(window));
    }
    let attrs = body.get("submitted_values").cloned().unwrap_or(Value::Null);
    if !attrs.is_null() {
        sqlx::query("UPDATE messages SET content_attributes = jsonb_set(coalesce(content_attributes::jsonb,'{}'::jsonb), '{submitted_values}', $1::jsonb), updated_at = now() WHERE id = $2 AND conversation_id = $3 AND account_id = $4")
            .bind(attrs).bind(mid as i32).bind(c.id as i32).bind(c.account_id as i32).execute(&st.db).await?;
    }
    let updated: Msg = sqlx::query_as(&format!("SELECT {MSG_COLS} FROM messages m WHERE m.id = $1 AND m.conversation_id = $2 AND m.account_id = $3"))
        .bind(mid as i32).bind(c.id as i32).bind(c.account_id as i32).fetch_one(&st.db).await?;
    Ok(Json(public_message(&st, &c, &updated).await).into_response())
}

// Legacy API sessions keep their inbox scope. JWT proof grants the contact's account history.
const PUBLIC_CONVERSATION_SCOPE: &str = "c.account_id = $1 AND EXISTS (
    SELECT 1 FROM contact_inboxes ci JOIN contacts ct ON ct.id = ci.contact_id AND ct.account_id = c.account_id
     WHERE ci.inbox_id = $2 AND ci.source_id = $3 AND (
         (c.inbox_id = ci.inbox_id AND c.contact_inbox_id = ci.id) OR
         (c.contact_id = ct.id AND pulsar_session_verified(ci.verified_identifier, false, ct.identifier, ct.verified_attributes))
     ))";

async fn scoped_conv(
    st: &AppState,
    ident: &str,
    source: &str,
    display_id: i64,
) -> Result<Conv, ApiError> {
    let display_id = i32::try_from(display_id).map_err(|_| ApiError::not_found())?;
    let (inbox_id, account_id, _, _) = inbox(st, ident).await?;
    Ok(sqlx::query_as(&format!("SELECT {CONV_COLS} FROM conversations c WHERE {PUBLIC_CONVERSATION_SCOPE} AND c.display_id = $4"))
        .bind(account_id as i32).bind(inbox_id).bind(source).bind(display_id).fetch_one(&st.db).await?)
}

fn shape_public_message(v: &Value) -> Value {
    let mut out = json!({"id":v["id"],"content":v["content"],"message_type":v["message_type"],"content_type":v["content_type"],"content_attributes":v["content_attributes"],"created_at":v["created_at"],"conversation_id":v["conversation_id"]});
    if let Some(sender) = v.get("sender").filter(|s| s.is_object()) {
        out["sender"] = json!({"id": sender["id"], "name": sender["name"], "type": sender["type"]});
    }
    if let Some(attachments) = v.get("attachments") {
        out["attachments"] = attachments.clone();
    }
    out
}

async fn public_message(st: &AppState, c: &Conv, m: &Msg) -> Value {
    let v = msg_json(&st.db, m, c).await;
    shape_public_message(&v)
}

async fn public_conv(st: &AppState, c: &Conv) -> Result<Value, ApiError> {
    let messages: Vec<Msg> = sqlx::query_as(&format!("SELECT {MSG_COLS} FROM messages m WHERE m.conversation_id = $1 AND m.account_id = $2 AND m.private = false AND m.message_type <> 2 ORDER BY m.id"))
        .bind(c.id as i32).bind(c.account_id as i32).fetch_all(&st.db).await?;
    let mut values = Vec::new();
    for m in &messages {
        values.push(public_message(st, c, m).await);
    }
    let status = ["open", "resolved", "pending", "snoozed"]
        .get(c.status as usize)
        .unwrap_or(&"open");
    let contact: Option<(i64, Option<String>)> =
        sqlx::query_as("SELECT id::bigint, name FROM contacts WHERE account_id = $1 AND id = $2")
            .bind(c.account_id)
            .bind(c.contact_id)
            .fetch_optional(&st.db)
            .await?;
    let contact = contact.map(|(id, name)| json!({"id": id, "name": name}));
    Ok(
        json!({"id":c.display_id,"uuid":c.uuid,"inbox_id":c.inbox_id,"contact_last_seen_at":c.contact_last_seen_at.map(|v| v.and_utc().timestamp()).unwrap_or(0),"agent_last_seen_at":c.agent_last_seen_at.map(|v| v.and_utc().timestamp()).unwrap_or(0),"status":status,"messages":values,"contact":contact}),
    )
}

async fn conv_index(
    State(st): State<AppState>,
    Path((ident, source)): Path<(String, String)>,
) -> ApiResult {
    let (inbox_id, account_id, _, _) = inbox(&st, &ident).await?;
    contact(&st, inbox_id, &source).await?;
    let rows: Vec<Conv> = sqlx::query_as(&format!("SELECT {CONV_COLS} FROM conversations c WHERE {PUBLIC_CONVERSATION_SCOPE} ORDER BY c.id DESC"))
        .bind(account_id as i32).bind(inbox_id).bind(source).fetch_all(&st.db).await?;
    let mut out = Vec::new();
    for c in &rows {
        out.push(public_conv(&st, c).await?);
    }
    Ok(Json(json!(out)))
}

async fn conv_create(
    State(st): State<AppState>,
    Path((ident, source)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let (inbox_id, account_id, _, _) = inbox(&st, &ident).await?;
    let (ci, cid) = contact(&st, inbox_id, &source).await?;
    let id: i64 = sqlx::query_scalar("INSERT INTO conversations (account_id,inbox_id,status,contact_id,contact_inbox_id,additional_attributes,custom_attributes,last_activity_at,created_at,updated_at) VALUES ($1,$2,0,$3,$4,'{}'::jsonb,$5,now(),now(),now()) RETURNING id::bigint")
        .bind(account_id as i32).bind(inbox_id as i32).bind(cid).bind(ci).bind(body.get("custom_attributes").cloned().unwrap_or(json!({}))).fetch_one(&st.db).await?;
    let c = emit_conv(&st, id, "conversation.created").await?;
    Ok(Json(public_conv(&st, &c).await?))
}

async fn conv_show(
    State(st): State<AppState>,
    Path((ident, source, id)): Path<(String, String, i64)>,
) -> ApiResult {
    let c = scoped_conv(&st, &ident, &source, id).await?;
    Ok(Json(public_conv(&st, &c).await?))
}
async fn toggle_status(
    State(st): State<AppState>,
    Path((ident, source, id)): Path<(String, String, i64)>,
) -> ApiResult {
    let mut c = scoped_conv(&st, &ident, &source, id).await?;
    if c.status != 1 {
        sqlx::query("UPDATE conversations SET status = 1, updated_at = now() WHERE id = $1 AND account_id = $2 AND inbox_id = $3 AND contact_inbox_id = $4").bind(c.id as i32).bind(c.account_id as i32).bind(c.inbox_id as i32).bind(c.contact_inbox_id).execute(&st.db).await?;
        c = emit_conv(&st, c.id, "conversation.status_changed").await?;
    }
    Ok(Json(public_conv(&st, &c).await?))
}
async fn toggle_typing(
    State(st): State<AppState>,
    Path((ident, source, id)): Path<(String, String, i64)>,
    Json(body): Json<Value>,
) -> Result<axum::http::StatusCode, ApiError> {
    let c = scoped_conv(&st, &ident, &source, id).await?;
    if let Some(event) = match body["typing_status"].as_str() {
        Some("on") => Some("conversation.typing_on"),
        Some("off") => Some("conversation.typing_off"),
        _ => None,
    } {
        let conversation = public_conv(&st, &c).await?;
        emit(
            &st,
            &c,
            event,
            json!({"user": conversation["contact"], "conversation": conversation}),
        )
        .await;
    }
    Ok(axum::http::StatusCode::OK)
}
async fn update_last_seen(
    State(st): State<AppState>,
    Path((ident, source, id)): Path<(String, String, i64)>,
) -> Result<axum::http::StatusCode, ApiError> {
    let c = scoped_conv(&st, &ident, &source, id).await?;
    sqlx::query("UPDATE conversations SET contact_last_seen_at = now(), updated_at = now() WHERE id = $1 AND account_id = $2 AND inbox_id = $3 AND contact_inbox_id = $4").bind(c.id as i32).bind(c.account_id as i32).bind(c.inbox_id as i32).bind(c.contact_inbox_id).execute(&st.db).await?;
    Ok(axum::http::StatusCode::OK)
}

async fn inbox(
    st: &AppState,
    identifier: &str,
) -> Result<(i64, i64, bool, Option<String>), ApiError> {
    Ok(sqlx::query_as("SELECT i.id::bigint, i.account_id::bigint, coalesce(a.hmac_mandatory, false), a.hmac_token FROM channel_api a JOIN inboxes i ON i.channel_id = a.id AND i.channel_type = 'Channel::Api' AND i.account_id = a.account_id WHERE a.identifier = $1")
        .bind(identifier).fetch_one(&st.db).await?)
}

async fn contact(st: &AppState, inbox_id: i64, source: &str) -> Result<(i64, i64), ApiError> {
    Ok(sqlx::query_as(
        "SELECT id, contact_id FROM contact_inboxes WHERE inbox_id = $1 AND source_id = $2",
    )
    .bind(inbox_id)
    .bind(source)
    .fetch_one(&st.db)
    .await?)
}

fn verify_hmac(
    mandatory: bool,
    token: Option<&str>,
    identifier: Option<&str>,
    supplied_id: Option<&str>,
    hash: Option<&str>,
) -> Result<bool, ApiError> {
    if !mandatory && hash.is_none_or(str::is_empty) {
        return Ok(false);
    }
    let fail = || {
        ApiError(
            axum::http::StatusCode::UNAUTHORIZED,
            "HMAC failed: Invalid Identifier Hash Provided".into(),
        )
    };
    let id = identifier.filter(|s| !s.is_empty()).ok_or_else(fail)?;
    if supplied_id != Some(id) {
        return Err(fail());
    }
    let bytes = hex::decode(hash.unwrap_or_default()).map_err(|_| fail())?;
    let key = token.filter(|s| !s.is_empty()).ok_or_else(fail)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).map_err(|_| fail())?;
    mac.update(id.as_bytes());
    mac.verify_slice(&bytes).map_err(|_| fail())?;
    Ok(true)
}

async fn contact_value(st: &AppState, ci: i64) -> ApiResult {
    let row: (String, Option<String>, i64, Option<String>, Option<String>, Option<String>) = sqlx::query_as("SELECT ci.source_id, ci.pubsub_token, c.id::bigint, c.name, c.email, c.phone_number FROM contact_inboxes ci JOIN contacts c ON c.id = ci.contact_id WHERE ci.id = $1")
        .bind(ci).fetch_one(&st.db).await?;
    Ok(Json(
        json!({"source_id":row.0,"pubsub_token":row.1,"id":row.2,"name":row.3,"email":row.4,"phone_number":row.5}),
    ))
}

fn verified_lookup_identifier(verified: bool, identifier: Option<&str>) -> Option<&str> {
    if verified {
        identifier.filter(|id| !id.is_empty())
    } else {
        None
    }
}

async fn contact_create(
    State(st): State<AppState>,
    Path(ident): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult {
    let (inbox_id, account_id, mandatory, token) = inbox(&st, &ident).await?;
    let id = body["identifier"].as_str();
    let verified = verify_hmac(
        mandatory,
        token.as_deref(),
        id,
        id,
        body["identifier_hash"].as_str(),
    )?;
    let source = body["source_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    match contact(&st, inbox_id, &source).await {
        Ok((ci, cid)) => {
            let existing: Option<String> = sqlx::query_scalar(
                "SELECT identifier FROM contacts WHERE id = $1 AND account_id = $2",
            )
            .bind(cid as i32)
            .bind(account_id as i32)
            .fetch_one(&st.db)
            .await?;
            verify_hmac(
                mandatory,
                token.as_deref(),
                existing.as_deref(),
                id,
                body["identifier_hash"].as_str(),
            )?;
            return contact_value(&st, ci).await;
        }
        Err(ApiError(axum::http::StatusCode::NOT_FOUND, _)) => {}
        Err(e) => return Err(e),
    }
    let mut tx = st.db.begin().await?;
    let existing: Option<i64> = sqlx::query_scalar("SELECT id::bigint FROM contacts WHERE account_id = $1 AND $2::text IS NOT NULL AND identifier = $2 LIMIT 1")
        .bind(account_id as i32).bind(verified_lookup_identifier(verified, id)).fetch_optional(&mut *tx).await?;
    let contact_id = if let Some(id) = existing {
        if mandatory {
            let existing_identifier: Option<String> = sqlx::query_scalar(
                "SELECT identifier FROM contacts WHERE id = $1 AND account_id = $2",
            )
            .bind(id as i32)
            .bind(account_id as i32)
            .fetch_one(&mut *tx)
            .await?;
            if existing_identifier.as_deref() != body["identifier"].as_str() {
                return Err(ApiError::unauthorized());
            }
        }
        id
    } else {
        sqlx::query_scalar("INSERT INTO contacts (account_id, name, email, phone_number, identifier, custom_attributes, created_at, updated_at) VALUES ($1,$2,$3,$4,$5,$6,now(),now()) RETURNING id::bigint")
            .bind(account_id as i32).bind(body["name"].as_str().unwrap_or("")).bind(body["email"].as_str()).bind(body["phone_number"].as_str()).bind(id).bind(body.get("custom_attributes").cloned().unwrap_or(json!({}))).fetch_one(&mut *tx).await?
    };
    let ci: i64 = sqlx::query_scalar("INSERT INTO contact_inboxes (inbox_id, contact_id, source_id, pubsub_token, created_at, updated_at) VALUES ($1,$2,$3,$4,now(),now()) RETURNING id")
        .bind(inbox_id).bind(contact_id).bind(source).bind(uuid::Uuid::new_v4().simple().to_string()).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    contact_value(&st, ci).await
}

async fn contact_show(
    State(st): State<AppState>,
    Path((ident, source)): Path<(String, String)>,
    query: axum::extract::Query<std::collections::HashMap<String, String>>,
) -> ApiResult {
    let (inbox_id, account_id, mandatory, token) = inbox(&st, &ident).await?;
    let (ci, cid) = contact(&st, inbox_id, &source).await?;
    let identifier: Option<String> =
        sqlx::query_scalar("SELECT identifier FROM contacts WHERE id = $1 AND account_id = $2")
            .bind(cid as i32)
            .bind(account_id as i32)
            .fetch_one(&st.db)
            .await?;
    if verify_hmac(
        mandatory,
        token.as_deref(),
        identifier.as_deref(),
        query.get("identifier").map(String::as_str),
        query.get("identifier_hash").map(String::as_str),
    )? {
        sqlx::query(
            "UPDATE contact_inboxes SET hmac_verified = true WHERE id = $1 AND inbox_id = $2",
        )
        .bind(ci)
        .bind(inbox_id)
        .execute(&st.db)
        .await?;
    }
    contact_value(&st, ci).await
}

async fn contact_update(
    State(st): State<AppState>,
    Path((ident, source)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let (inbox_id, account_id, mandatory, token) = inbox(&st, &ident).await?;
    let (ci, cid) = contact(&st, inbox_id, &source).await?;
    let identifier: Option<String> =
        sqlx::query_scalar("SELECT identifier FROM contacts WHERE id = $1 AND account_id = $2")
            .bind(cid as i32)
            .bind(account_id as i32)
            .fetch_one(&st.db)
            .await?;
    let verified = verify_hmac(
        mandatory,
        token.as_deref(),
        identifier.as_deref(),
        body["identifier"].as_str(),
        body["identifier_hash"].as_str(),
    )?;
    sqlx::query("UPDATE contacts SET name = coalesce($1,name), email = coalesce($2,email), phone_number = coalesce($3,phone_number), custom_attributes = coalesce(custom_attributes,'{}'::jsonb) || $4::jsonb, updated_at = now() WHERE id = $5 AND account_id = $6")
        .bind(body["name"].as_str()).bind(body["email"].as_str()).bind(body["phone_number"].as_str()).bind(body.get("custom_attributes").cloned().unwrap_or(json!({}))).bind(cid as i32).bind(account_id as i32).execute(&st.db).await?;
    if verified {
        sqlx::query(
            "UPDATE contact_inboxes SET hmac_verified = true WHERE id = $1 AND inbox_id = $2",
        )
        .bind(ci)
        .bind(inbox_id)
        .execute(&st.db)
        .await?;
    }
    contact_value(&st, ci).await
}

async fn show(State(st): State<AppState>, Path(identifier): Path<String>) -> ApiResult {
    let row: (String, Option<bool>, String, Option<String>, Option<bool>, Option<bool>, Option<bool>) = sqlx::query_as(
        "SELECT a.identifier, a.hmac_mandatory, i.name, i.timezone, i.working_hours_enabled, i.csat_survey_enabled, i.greeting_enabled FROM channel_api a JOIN inboxes i ON i.channel_id = a.id AND i.channel_type = 'Channel::Api' AND i.account_id = a.account_id WHERE a.identifier = $1"
    ).bind(&identifier).fetch_one(&st.db).await?;
    Ok(Json(
        json!({"identifier":row.0,"identity_validation_enabled":row.1,"name":row.2,"timezone":row.3,"working_hours":[],"working_hours_enabled":row.4,"csat_survey_enabled":row.5,"greeting_enabled":row.6}),
    ))
}

#[cfg(test)]
mod security_regressions {
    use super::*;

    #[test]
    fn public_contact_lookup_requires_verified_identifier() {
        assert_eq!(verified_lookup_identifier(false, Some("person")), None);
        assert_eq!(
            verified_lookup_identifier(true, Some("person")),
            Some("person")
        );
        assert_eq!(verified_lookup_identifier(true, None), None);
    }

    #[test]
    fn public_message_shape_omits_internal_fields() {
        let shaped = shape_public_message(
            &json!({"id": 1, "private": false, "account_id": 2, "content": "hello", "sender": {"id": 3, "name": "Agent", "type": "user", "email": "private@example.com"}}),
        );
        assert_eq!(shaped["content"], "hello");
        assert!(shaped.get("private").is_none());
        assert!(shaped.get("account_id").is_none());
        assert_eq!(shaped["sender"]["name"], "Agent");
        assert!(shaped["sender"].get("email").is_none());
    }
}
