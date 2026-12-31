//! Conversations, messages, labels, assignments.
//! Port of Api::V1::Accounts::{Conversations,Conversations::Messages,Conversations::Labels,Conversations::Assignments}Controller.
use crate::tenant::Db;
use std::collections::HashMap;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, post},
};
use chrono::NaiveDateTime;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::auth::{availability_name, role_name};
use crate::common::*;

const STATUSES: [&str; 4] = ["open", "resolved", "pending", "snoozed"];
const PRIORITIES: [&str; 4] = ["low", "medium", "high", "urgent"];
const MSG_STATUSES: [&str; 4] = ["sent", "delivered", "read", "failed"];
const MSG_TYPES: [&str; 4] = ["incoming", "outgoing", "activity", "template"];
// Chatwoot Message.awaiting_contact_input, using the enum discriminants below.
pub(crate) const AWAITING_CONTACT_INPUT_SQL: &str =
    "m.private = false AND m.message_type IN (1, 3) AND m.content_type IN (1, 2, 3, 4, 6, 9)";
const CONTENT_TYPES: [&str; 13] = [
    "text",
    "input_text",
    "input_textarea",
    "input_email",
    "input_select",
    "cards",
    "form",
    "article",
    "incoming_email",
    "input_csat",
    "integrations",
    "sticker",
    "voice_call",
];
const CONTACT_TYPES: [&str; 3] = ["visitor", "lead", "customer"];
const PER_PAGE: i64 = 25;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/conversations", get(index).post(create))
        .route("/conversations/meta", get(meta))
        .route("/conversations/search", get(search))
        .route("/conversations/filter", post(filter_conversations))
        .route("/conversations/unread_counts", get(unread_counts_index))
        .route(
            "/conversations/{id}",
            get(show)
                .patch(update_conversation)
                .put(update_conversation)
                .delete(destroy_conversation),
        )
        .route(
            "/conversations/{id}/draft_messages",
            get(draft_show)
                .put(draft_update)
                .patch(draft_update)
                .delete(draft_destroy),
        )
        .route(
            "/conversations/{id}/direct_uploads",
            post(crate::storage::conversation_direct_upload),
        )
        .route("/upload", post(crate::storage::account_upload))
        .route("/bulk_actions", post(bulk_actions_create))
        .route("/conversations/{id}/toggle_status", post(toggle_status))
        .route("/conversations/{id}/toggle_priority", post(toggle_priority))
        .route(
            "/conversations/{id}/toggle_typing_status",
            post(toggle_typing),
        )
        .route("/conversations/{id}/assignments", post(assign))
        .route(
            "/conversations/{id}/update_last_seen",
            post(update_last_seen),
        )
        .route("/conversations/{id}/unread", post(unread))
        .route(
            "/conversations/{id}/custom_attributes",
            post(custom_attributes),
        )
        .route(
            "/conversations/{id}/destroy_custom_attributes",
            post(destroy_custom_attributes),
        )
        .route("/conversations/{id}/mute", post(mute))
        .route("/conversations/{id}/unmute", post(unmute))
        .route("/conversations/{id}/transcript", post(transcript))
        .route(
            "/conversations/{id}/labels",
            get(labels_index).post(labels_create),
        )
        .route("/conversations/{id}/labels/add", post(labels_add))
        .route("/conversations/{id}/labels/remove", post(labels_remove))
        .route(
            "/conversations/{id}/participants",
            get(participants_show)
                .post(participants_create)
                .patch(participants_update)
                .put(participants_update)
                .delete(participants_destroy),
        )
        .route("/conversations/{id}/attachments", get(attachments_index))
        .route(
            "/conversations/{id}/messages",
            get(messages_index).post(messages_create_any).layer(
                axum::extract::DefaultBodyLimit::max(crate::storage::MAX_BYTES + 1024 * 1024),
            ),
        )
        .route(
            "/conversations/{id}/messages/{message_id}",
            delete(messages_destroy)
                .patch(messages_update)
                .put(messages_update),
        )
        .route(
            "/conversations/{id}/messages/{message_id}/retry",
            post(messages_retry),
        )
        .route(
            "/conversations/{id}/messages/{message_id}/translate",
            post(messages_translate),
        )
        .route(
            "/conversations/{id}/messages/{message_id}/transcribe",
            post(crate::voice::transcribe_message),
        )
        .route(
            "/conversations/{id}/messages/auto_translate",
            post(messages_auto_translate),
        )
        .route(
            "/conversations/{id}/request_contact_info",
            post(request_contact_info),
        )
        .route(
            "/conversations/{id}/contact_info_request",
            get(contact_info_request_show).post(request_contact_info),
        )
        .route(
            "/conversations/{id}/reporting_events",
            get(conversation_reporting_events),
        )
        .route(
            "/conversations/{id}/campaign_history",
            get(conversation_campaign_history),
        )
}

fn idx(list: &[&str], s: &str) -> Option<i32> {
    list.iter().position(|x| *x == s).map(|i| i as i32)
}
fn name_of(list: &[&'static str], i: i32) -> &'static str {
    list.get(i as usize).copied().unwrap_or(list[0])
}
fn num(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

// ---------- rows ----------

#[derive(sqlx::FromRow, Clone)]
pub(crate) struct Conv {
    pub(crate) id: i64,
    pub(crate) account_id: i64,
    pub(crate) inbox_id: i64,
    pub(crate) status: i32,
    pub(crate) assignee_id: Option<i64>,
    pub(crate) created_at: NaiveDateTime,
    pub(crate) updated_at: NaiveDateTime,
    pub(crate) contact_id: Option<i64>,
    pub(crate) display_id: i64,
    pub(crate) contact_last_seen_at: Option<NaiveDateTime>,
    pub(crate) agent_last_seen_at: Option<NaiveDateTime>,
    pub(crate) additional_attributes: Option<Value>,
    pub(crate) contact_inbox_id: Option<i64>,
    pub(crate) uuid: String,
    pub(crate) last_activity_at: NaiveDateTime,
    pub(crate) team_id: Option<i64>,
    pub(crate) snoozed_until: Option<NaiveDateTime>,
    pub(crate) custom_attributes: Option<Value>,
    pub(crate) assignee_last_seen_at: Option<NaiveDateTime>,
    pub(crate) first_reply_created_at: Option<NaiveDateTime>,
    pub(crate) priority: Option<i32>,
    pub(crate) waiting_since: Option<NaiveDateTime>,
    pub(crate) cached_label_list: Option<String>,
    pub(crate) sla_policy_id: Option<i64>,
    pub(crate) last_message_at: Option<NaiveDateTime>,
    pub(crate) assignee_agent_bot_id: Option<i64>,
}

pub(crate) const CONV_COLS: &str = "c.id::bigint AS id, c.account_id::bigint AS account_id, c.inbox_id::bigint AS inbox_id, c.status,
  c.assignee_id::bigint AS assignee_id, c.created_at, c.updated_at, c.contact_id, c.display_id::bigint AS display_id,
  c.contact_last_seen_at, c.agent_last_seen_at, c.additional_attributes, c.contact_inbox_id, c.uuid::text AS uuid,
  c.last_activity_at, c.team_id, c.snoozed_until, c.custom_attributes, c.assignee_last_seen_at, c.first_reply_created_at,
  c.priority, c.waiting_since, c.cached_label_list, c.sla_policy_id::bigint AS sla_policy_id, c.last_message_at,
  c.assignee_agent_bot_id::bigint AS assignee_agent_bot_id";

#[derive(sqlx::FromRow)]
pub(crate) struct Msg {
    pub(crate) id: i64,
    pub(crate) content: Option<String>,
    pub(crate) account_id: i64,
    pub(crate) inbox_id: i64,
    pub(crate) conversation_id: i64,
    pub(crate) message_type: i32,
    pub(crate) created_at: NaiveDateTime,
    pub(crate) updated_at: NaiveDateTime,
    pub(crate) private: bool,
    pub(crate) status: Option<i32>,
    pub(crate) source_id: Option<String>,
    pub(crate) content_type: i32,
    pub(crate) content_attributes: Option<Value>,
    pub(crate) sender_type: Option<String>,
    pub(crate) sender_id: Option<i64>,
    pub(crate) external_source_ids: Option<Value>,
    pub(crate) additional_attributes: Option<Value>,
    pub(crate) processed_message_content: Option<String>,
    pub(crate) sentiment: Option<Value>,
}

pub(crate) const MSG_COLS: &str = "m.id::bigint AS id, m.content, m.account_id::bigint AS account_id, m.inbox_id::bigint AS inbox_id,
  m.conversation_id::bigint AS conversation_id, m.message_type, m.created_at, m.updated_at, m.private, m.status, m.source_id,
  m.content_type, m.content_attributes::jsonb AS content_attributes, m.sender_type, m.sender_id, m.external_source_ids,
  m.additional_attributes, m.processed_message_content, m.sentiment";

impl Conv {
    pub(crate) fn labels(&self) -> Vec<String> {
        self.cached_label_list
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

pub(crate) async fn load(db: &Db, au: &AccountUser, display_id: i64) -> Result<Conv, ApiError> {
    let c: Conv = sqlx::query_as(&format!(
        "SELECT {CONV_COLS} FROM conversations c WHERE c.account_id = $1 AND c.display_id = $2"
    ))
    .bind(au.account_id)
    .bind(display_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    if !au.is_admin() && !is_inbox_member(db, c.inbox_id, au.user_id).await? {
        return Err(ApiError::not_found());
    }
    if au.custom_perms.is_some() && !au.is_admin() {
        let ok: bool = sqlx::query_scalar(&format!(
            "SELECT {} FROM conversations c WHERE c.id = $1 AND $2::bigint IS NOT NULL",
            au.custom_scope_sql("$2")
        ))
        .bind(c.id)
        .bind(au.user_id)
        .fetch_one(db)
        .await?;
        if !ok {
            return Err(ApiError::not_found());
        }
    }
    Ok(c)
}

pub(crate) async fn reload(db: &Db, id: i64) -> Result<Conv, ApiError> {
    Ok(sqlx::query_as(&format!(
        "SELECT {CONV_COLS} FROM conversations c WHERE c.id = $1"
    ))
    .bind(id)
    .fetch_one(db)
    .await?)
}

pub(crate) async fn is_inbox_member(
    db: &Db,
    inbox_id: i64,
    user_id: i64,
) -> Result<bool, ApiError> {
    let r: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM inbox_members WHERE inbox_id = $1 AND user_id = $2")
            .bind(inbox_id)
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    Ok(r.is_some())
}

// ---------- serializers ----------

/// contact push_event_data + _contact.json.jbuilder fields (superset).
type ContactRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<Value>,
    Option<Value>,
    bool,
    Option<i32>,
    Option<NaiveDateTime>,
    NaiveDateTime,
);

type UserRow = (
    i64,
    String,
    Option<String>,
    Option<String>,
    Option<i32>,
    Option<bool>,
    Option<i32>,
    Option<NaiveDateTime>,
);

type TeamRow = (i64, String, Option<String>, Option<bool>, i64);

fn contact_value(r: &ContactRow, thumbnail: String) -> Value {
    json!({
        "id": r.0, "name": r.1, "email": r.2, "phone_number": r.3, "identifier": r.4,
        "additional_attributes": r.5.clone().unwrap_or(json!({})), "custom_attributes": r.6.clone().unwrap_or(json!({})),
        "blocked": r.7, "contact_type": name_of(&CONTACT_TYPES, r.8.unwrap_or(0)), "type": "contact",
        "thumbnail": thumbnail, "availability_status": "offline",
        "last_activity_at": r.9.map(|t| t.and_utc().timestamp()), "created_at": r.10.and_utc().timestamp(),
    })
}

fn user_value(r: &UserRow, account_id: i64) -> Value {
    let online = crate::cable::presence_snapshot().is_online(account_id, r.0);
    json!({
        "id": r.0, "name": r.1, "available_name": r.2.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| r.1.clone()),
        "email": r.3, "avatar_url": "", "thumbnail": "", "type": "user",
        "availability_status": if online { availability_name(r.4.unwrap_or(0)) } else { "offline" },
        "auto_offline": r.5.unwrap_or(true), "role": role_name(r.6.unwrap_or(0)), "confirmed": r.7.is_some(),
        "provider": "email", "account_id": account_id,
    })
}

fn team_value(r: &TeamRow) -> Value {
    json!({ "id": r.0, "name": r.1, "description": r.2, "allow_auto_assign": r.3, "account_id": r.4 })
}

#[allow(clippy::too_many_arguments)]
fn build_msg_value(
    m: &Msg,
    c: &Conv,
    sender: Value,
    source_id: Option<&str>,
    unread: i64,
    atts: Vec<Value>,
    external_error: Option<&str>,
) -> Value {
    let mut v = json!({
        "id": m.id, "content": m.content, "account_id": m.account_id, "inbox_id": m.inbox_id,
        "conversation_id": c.display_id, "message_type": m.message_type,
        "content_type": name_of(&CONTENT_TYPES, m.content_type),
        "status": name_of(&MSG_STATUSES, m.status.unwrap_or(0)),
        "content_attributes": m.content_attributes.clone().unwrap_or(json!({})),
        "created_at": m.created_at.and_utc().timestamp(), "updated_at": m.updated_at,
        "private": m.private, "source_id": m.source_id, "sender_type": m.sender_type, "sender_id": m.sender_id,
        "external_source_ids": m.external_source_ids.clone().unwrap_or(json!({})),
        "additional_attributes": m.additional_attributes.clone().unwrap_or(json!({})),
        "processed_message_content": m.processed_message_content, "sentiment": m.sentiment.clone().unwrap_or(json!({})),
        "conversation": {
            "assignee_id": c.assignee_id, "unread_count": unread,
            "last_activity_at": c.last_activity_at.and_utc().timestamp(),
            "last_message_at": c.last_message_at.map(|t| t.and_utc().timestamp_millis() as f64 / 1000.0),
            "contact_inbox": { "source_id": source_id },
        },
    });
    if !sender.is_null() {
        v["sender"] = sender;
    }
    if !atts.is_empty() {
        v["attachments"] = json!(atts);
    }
    if let Some(err) = external_error {
        v["external_error"] = json!(err);
    }
    v
}

#[allow(clippy::too_many_arguments)]
fn build_conv_value(
    c: &Conv,
    channel: Option<String>,
    sid: Option<String>,
    hmac: Option<bool>,
    participant_ids: Vec<i64>,
    sender: Value,
    assignee: Option<Value>,
    team: Option<Value>,
    unread: i64,
    last_any: Value,
    last_non_activity: Value,
    window: Option<Option<NaiveDateTime>>,
) -> Value {
    let (can_reply, window_ends_at) = reply_window(window, chrono::Utc::now().naive_utc());
    let mut meta = json!({
        "sender": sender,
        "channel": channel,
        "hmac_verified": hmac,
        "participant_ids": participant_ids,
    });
    if let Some(a) = assignee {
        meta["assignee"] = a;
        meta["assignee_type"] = json!("User");
    }
    if let Some(t) = team
        && !t.is_null()
    {
        meta["team"] = t;
    }
    let muted = sender
        .get("blocked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ts = |t: Option<NaiveDateTime>| t.map(|t| t.and_utc().timestamp()).unwrap_or(0);
    json!({
        "meta": meta, "id": c.display_id, "messages": if last_any.is_null() { json!([]) } else { json!([last_any]) },
        "account_id": c.account_id, "uuid": c.uuid, "inbox_id": c.inbox_id, "channel": channel,
        "additional_attributes": c.additional_attributes.clone().unwrap_or(json!({})),
        "custom_attributes": c.custom_attributes.clone().unwrap_or(json!({})),
        "agent_last_seen_at": ts(c.agent_last_seen_at), "assignee_last_seen_at": ts(c.assignee_last_seen_at),
        "contact_last_seen_at": ts(c.contact_last_seen_at), "can_reply": can_reply, "messaging_window_ends_at": window_ends_at, "anonymous_caller": false,
        "contact_inbox": { "source_id": sid },
        "labels": c.labels(), "muted": muted, "snoozed_until": c.snoozed_until,
        "status": name_of(&STATUSES, c.status), "created_at": c.created_at.and_utc().timestamp(),
        "updated_at": c.updated_at.and_utc().timestamp_millis() as f64 / 1000.0,
        "timestamp": c.last_activity_at.and_utc().timestamp(), "last_activity_at": c.last_activity_at.and_utc().timestamp(),
        "last_message_at": c.last_message_at.map(|t| t.and_utc().timestamp_millis() as f64 / 1000.0),
        "first_reply_created_at": ts(c.first_reply_created_at), "unread_count": unread,
        "last_non_activity_message": last_non_activity,
        "priority": c.priority.map(|p| name_of(&PRIORITIES, p)), "waiting_since": ts(c.waiting_since),
        "sla_policy_id": c.sla_policy_id,
    })
}

/// contact push_event_data + _contact.json.jbuilder fields (superset).
pub(crate) async fn contact_json(db: &Db, id: Option<i64>) -> Value {
    let Some(id) = id else { return json!({}) };
    let r: Option<ContactRow> = sqlx::query_as(
        "SELECT id::bigint, name, email, phone_number, identifier, additional_attributes, custom_attributes, blocked, contact_type,
                last_activity_at, created_at FROM contacts WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    let Some(r) = r else { return json!({}) };
    let thumb = crate::storage::avatar_url(db, "Contact", r.0).await;
    contact_value(&r, thumb)
}

/// user push_event_data + _agent.json.jbuilder fields (superset).
pub(crate) async fn user_json(db: &Db, account_id: i64, uid: i64) -> Value {
    let r: Option<UserRow> = sqlx::query_as(
        "SELECT u.id::bigint, u.name, u.display_name, u.email, au.availability, au.auto_offline, au.role, u.confirmed_at
         FROM users u LEFT JOIN account_users au ON au.user_id = u.id AND au.account_id = $2 WHERE u.id = $1",
    )
    .bind(uid)
    .bind(account_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    r.map(|r| user_value(&r, account_id)).unwrap_or(Value::Null)
}

async fn team_json(db: &Db, team_id: Option<i64>) -> Value {
    let Some(t) = team_id else { return Value::Null };
    let r: Option<TeamRow> = sqlx::query_as(
        "SELECT id::bigint, name, description, allow_auto_assign, account_id::bigint FROM teams WHERE id = $1",
    )
    .bind(t)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    r.map(|r| team_value(&r)).unwrap_or(Value::Null)
}

async fn unread_count(db: &Db, c: &Conv) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM (SELECT 1 FROM messages WHERE conversation_id = $1 AND account_id = $2 AND message_type = 0
           AND created_at > COALESCE($3::timestamp, '-infinity'::timestamp) ORDER BY created_at DESC LIMIT 10) s",
    )
    .bind(c.id)
    .bind(c.account_id)
    .bind(c.agent_last_seen_at)
    .fetch_one(db)
    .await
    .unwrap_or(0)
}

async fn source_id(db: &Db, c: &Conv) -> (Option<String>, Option<bool>) {
    let Some(ci) = c.contact_inbox_id else {
        return (None, None);
    };
    sqlx::query_as("SELECT ci.source_id, pulsar_session_verified(ci.verified_identifier, ci.hmac_verified, c.identifier, c.verified_attributes) FROM contact_inboxes ci LEFT JOIN contacts c ON c.id = ci.contact_id WHERE ci.id = $1")
        .bind(ci)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .map(|(s, h): (String, Option<bool>)| (Some(s), h))
        .unwrap_or((None, None))
}

/// Batch-preloaded payloads for a conversation message page (#16914, #16915).
#[derive(Default)]
pub(crate) struct PreloadedMessages {
    pub messages: Vec<Value>,
    pub contacts: HashMap<i64, Value>,
    pub users: HashMap<i64, Value>,
}

/// Preloads attachments, errors, and unique senders once for a slice of messages (`Message.preload_payload`).
pub(crate) async fn preload_message_payloads(
    db: &Db,
    c: &Conv,
    rows: &[Msg],
    include_account_users: bool,
) -> PreloadedMessages {
    if rows.is_empty() {
        return PreloadedMessages::default();
    }
    let mut msg_ids: Vec<i64> = Vec::with_capacity(rows.len());
    let mut contact_ids: Vec<i64> = Vec::new();
    let mut user_ids: Vec<i64> = Vec::new();
    for m in rows {
        msg_ids.push(m.id);
        match (m.sender_type.as_deref(), m.sender_id) {
            (Some("Contact"), Some(id)) => contact_ids.push(id),
            (Some("User"), Some(id)) => user_ids.push(id),
            _ => {}
        }
    }
    contact_ids.sort_unstable();
    contact_ids.dedup();
    user_ids.sort_unstable();
    user_ids.dedup();

    let (sid, _) = source_id(db, c).await;
    let unread = unread_count(db, c).await;
    let atts_map = crate::storage::attachments_json_batch(db, &msg_ids).await;
    let errors_map: HashMap<i64, String> = sqlx::query_as::<_, (i64, String)>(
        "SELECT message_id::bigint, external_error FROM pulsar_message_errors WHERE message_id = ANY($1)",
    )
    .bind(&msg_ids)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .collect();

    let contacts: HashMap<i64, Value> = if contact_ids.is_empty() {
        HashMap::new()
    } else {
        let thumbs = crate::storage::avatar_urls_batch(db, "Contact", &contact_ids).await;
        sqlx::query_as::<_, ContactRow>(
            "SELECT id::bigint, name, email, phone_number, identifier, additional_attributes, custom_attributes, blocked, contact_type,
                    last_activity_at, created_at FROM contacts WHERE id = ANY($1) AND account_id = $2",
        )
        .bind(&contact_ids)
        .bind(c.account_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            let thumb = thumbs.get(&r.0).cloned().unwrap_or_default();
            (r.0, contact_value(&r, thumb))
        })
        .collect()
    };

    let users: HashMap<i64, Value> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        let sql = if include_account_users {
            "SELECT u.id::bigint, u.name, u.display_name, u.email, au.availability, au.auto_offline, au.role, u.confirmed_at
             FROM users u LEFT JOIN account_users au ON au.user_id = u.id AND au.account_id = $2 WHERE u.id = ANY($1)"
        } else {
            "SELECT u.id::bigint, u.name, u.display_name, u.email, NULL::int AS availability, NULL::boolean AS auto_offline, NULL::int AS role, u.confirmed_at
             FROM users u WHERE u.id = ANY($1) AND $2 = $2"
        };
        sqlx::query_as::<_, UserRow>(sql)
            .bind(&user_ids)
            .bind(c.account_id)
            .fetch_all(db)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.0, user_value(&r, c.account_id)))
            .collect()
    };

    let messages = rows
        .iter()
        .map(|m| {
            let sender = match (m.sender_type.as_deref(), m.sender_id) {
                (Some("User"), Some(uid)) => users.get(&uid).cloned().unwrap_or(Value::Null),
                (Some("Contact"), Some(cid)) => {
                    contacts.get(&cid).cloned().unwrap_or_else(|| json!({}))
                }
                _ => Value::Null,
            };
            let atts = atts_map.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
            let err = errors_map.get(&m.id).map(String::as_str);
            build_msg_value(m, c, sender, sid.as_deref(), unread, atts.to_vec(), err)
        })
        .collect();

    PreloadedMessages {
        messages,
        contacts,
        users,
    }
}

/// Message#push_event_data (also used for the REST message payload, superset of _message.json.jbuilder).
pub(crate) async fn msg_json(db: &Db, m: &Msg, c: &Conv) -> Value {
    let sender = match (m.sender_type.as_deref(), m.sender_id) {
        (Some("User"), Some(id)) => user_json(db, m.account_id, id).await,
        (Some("Contact"), Some(id)) => contact_json(db, Some(id)).await,
        _ => Value::Null,
    };
    let (sid, _) = source_id(db, c).await;
    let unread = unread_count(db, c).await;
    let atts = crate::storage::attachments_json(db, m.id).await;
    let err: Option<String> = sqlx::query_scalar(
        "SELECT external_error FROM pulsar_message_errors WHERE message_id = $1",
    )
    .bind(m.id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    build_msg_value(m, c, sender, sid.as_deref(), unread, atts, err.as_deref())
}

/// conversations/partials/_conversation.json.jbuilder + EventDataPresenter#push_data.
/// How long Meta lets a business reply freely after the customer's last message.
pub(crate) const MESSAGING_WINDOW_HOURS: i64 = 24;

/// Chatwoot `can_reply?`: `None` means the channel has no reply window; `Some(None)` means a
/// windowed conversation where the customer never wrote. Returns (can_reply, window end as epoch).
fn reply_window(window: Option<Option<NaiveDateTime>>, now: NaiveDateTime) -> (bool, Option<i64>) {
    match window {
        None => (true, None),
        Some(None) => (false, None),
        Some(Some(last_incoming)) => {
            let ends = last_incoming + chrono::Duration::hours(MESSAGING_WINDOW_HOURS);
            (ends > now, Some(ends.and_utc().timestamp()))
        }
    }
}

/// Last incoming message time for each conversation whose channel has a 24-hour reply window
/// (WhatsApp, Facebook, Instagram, Twilio WhatsApp). Conversations on other channels are absent.
async fn load_messaging_windows(db: &Db, conv_ids: &[i64]) -> HashMap<i64, Option<NaiveDateTime>> {
    sqlx::query_as::<_, (i64, Option<NaiveDateTime>)>(
        "SELECT c.id::bigint,
                (SELECT max(m.created_at) FROM messages m
                  WHERE m.conversation_id = c.id AND m.account_id = c.account_id AND m.message_type = 0)
         FROM conversations c
         JOIN inboxes i ON i.id = c.inbox_id AND i.account_id = c.account_id
         LEFT JOIN channel_twilio_sms tw ON i.channel_type = 'Channel::TwilioSms' AND tw.id = i.channel_id
         WHERE c.id = ANY($1)
           AND (i.channel_type IN ('Channel::Whatsapp', 'Channel::FacebookPage', 'Channel::Instagram')
                OR (i.channel_type = 'Channel::TwilioSms' AND tw.medium = 1))",
    )
    .bind(conv_ids)
    .fetch_all(db)
    .await
    .unwrap_or_default()
    .into_iter()
    .collect()
}

pub(crate) async fn conv_json(db: &Db, c: &Conv) -> Value {
    convs_json_batch(db, c.account_id, std::slice::from_ref(c))
        .await
        .into_iter()
        .next()
        .unwrap_or(Value::Null)
}

/// One statement for the whole page: latest message id, latest non-activity message id and unread count
/// per conversation (Chatwoot #16825 Conversations::MessageSummaryQuery). Each value reads the
/// conversation newest first and stops early; no lookup searches by a single message type.
async fn load_message_summaries(
    db: &Db,
    conv_ids: &[i64],
) -> Vec<(i64, Option<i64>, Option<i64>, i64)> {
    sqlx::query_as(
        "SELECT c.id::bigint,
                (SELECT m.id::bigint FROM messages m
                  WHERE m.conversation_id = c.id AND m.account_id = c.account_id
                  ORDER BY m.created_at DESC, m.id DESC LIMIT 1),
                (SELECT m.id::bigint FROM messages m
                  WHERE m.conversation_id = c.id AND m.account_id = c.account_id AND m.message_type <> 2
                  ORDER BY m.created_at DESC, m.id DESC LIMIT 1),
                (SELECT COUNT(*)::bigint FROM (
                    SELECT 1 FROM messages m
                     WHERE m.conversation_id = c.id AND m.account_id = c.account_id AND m.message_type = 0
                       AND m.created_at > COALESCE(c.agent_last_seen_at, '-infinity'::timestamp)
                     ORDER BY m.created_at DESC LIMIT 10) s)
         FROM conversations c WHERE c.id = ANY($1)",
    )
    .bind(conv_ids)
    .fetch_all(db)
    .await
    .unwrap_or_default()
}

/// Set-based batch serializer for conversation listings, avoiding N+1 lookups.
pub(crate) async fn convs_json_batch(db: &Db, account_id: i64, rows: &[Conv]) -> Vec<Value> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut conv_ids: Vec<i64> = Vec::with_capacity(rows.len());
    let mut inbox_ids: Vec<i64> = Vec::new();
    let mut contact_inbox_ids: Vec<i64> = Vec::new();
    let mut contact_ids: Vec<i64> = Vec::new();
    let mut user_ids: Vec<i64> = Vec::new();
    let mut team_ids: Vec<i64> = Vec::new();

    for c in rows {
        conv_ids.push(c.id);
        inbox_ids.push(c.inbox_id);
        if let Some(ci) = c.contact_inbox_id {
            contact_inbox_ids.push(ci);
        }
        if let Some(cid) = c.contact_id {
            contact_ids.push(cid);
        }
        if let Some(aid) = c.assignee_id {
            user_ids.push(aid);
        }
        if let Some(tid) = c.team_id {
            team_ids.push(tid);
        }
    }
    inbox_ids.sort_unstable();
    inbox_ids.dedup();
    contact_inbox_ids.sort_unstable();
    contact_inbox_ids.dedup();
    team_ids.sort_unstable();
    team_ids.dedup();

    let summaries = load_message_summaries(db, &conv_ids).await;
    let windows = load_messaging_windows(db, &conv_ids).await;
    let mut summaries_map: HashMap<i64, (Option<i64>, Option<i64>, i64)> =
        HashMap::with_capacity(summaries.len());
    let mut msg_ids: Vec<i64> = Vec::with_capacity(summaries.len() * 2);
    for (cid, last_any_id, last_non_id, unread) in summaries {
        if let Some(id) = last_any_id {
            msg_ids.push(id);
        }
        if let Some(id) = last_non_id {
            msg_ids.push(id);
        }
        summaries_map.insert(cid, (last_any_id, last_non_id, unread));
    }
    msg_ids.sort_unstable();
    msg_ids.dedup();

    let msgs_by_id: HashMap<i64, Msg> = if msg_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, Msg>(&format!(
            "SELECT {MSG_COLS} FROM messages m WHERE m.id = ANY($1) AND m.account_id = $2"
        ))
        .bind(&msg_ids)
        .bind(account_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|m| (m.id, m))
        .collect()
    };

    for m in msgs_by_id.values() {
        if let (Some("User"), Some(uid)) = (m.sender_type.as_deref(), m.sender_id) {
            user_ids.push(uid);
        } else if let (Some("Contact"), Some(cid)) = (m.sender_type.as_deref(), m.sender_id) {
            contact_ids.push(cid);
        }
    }
    contact_ids.sort_unstable();
    contact_ids.dedup();
    user_ids.sort_unstable();
    user_ids.dedup();

    let channels: HashMap<i64, Option<String>> = if inbox_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, Option<String>)>(
            "SELECT id::bigint, channel_type FROM inboxes WHERE id = ANY($1) AND account_id = $2",
        )
        .bind(&inbox_ids)
        .bind(account_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
    };

    let contact_inboxes: HashMap<i64, (Option<String>, Option<bool>)> = if contact_inbox_ids
        .is_empty()
    {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, String, Option<bool>)>(
            "SELECT ci.id::bigint, ci.source_id, pulsar_session_verified(ci.verified_identifier, ci.hmac_verified, c.identifier, c.verified_attributes) FROM contact_inboxes ci LEFT JOIN contacts c ON c.id = ci.contact_id WHERE ci.id = ANY($1)",
        )
        .bind(&contact_inbox_ids)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|(id, s, h)| (id, (Some(s), h)))
        .collect()
    };

    let contact_thumbs = crate::storage::avatar_urls_batch(db, "Contact", &contact_ids).await;
    let contacts: HashMap<i64, Value> = if contact_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, ContactRow>(
            "SELECT id::bigint, name, email, phone_number, identifier, additional_attributes, custom_attributes, blocked, contact_type,
                    last_activity_at, created_at FROM contacts WHERE id = ANY($1) AND account_id = $2",
        )
        .bind(&contact_ids)
        .bind(account_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| {
            let thumb = contact_thumbs.get(&r.0).cloned().unwrap_or_default();
            (r.0, contact_value(&r, thumb))
        })
        .collect()
    };

    let users: HashMap<i64, Value> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, UserRow>(
            "SELECT u.id::bigint, u.name, u.display_name, u.email, au.availability, au.auto_offline, au.role, u.confirmed_at
             FROM users u LEFT JOIN account_users au ON au.user_id = u.id AND au.account_id = $2 WHERE u.id = ANY($1)",
        )
        .bind(&user_ids)
        .bind(account_id)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.0, user_value(&r, account_id)))
        .collect()
    };

    let teams: HashMap<i64, Value> = if team_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, TeamRow>(
            "SELECT id::bigint, name, description, allow_auto_assign, account_id::bigint FROM teams WHERE id = ANY($1)",
        )
        .bind(&team_ids)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|r| (r.0, team_value(&r)))
        .collect()
    };

    let mut participants_map: HashMap<i64, Vec<i64>> = HashMap::new();
    let participant_rows: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT conversation_id::bigint, user_id::bigint FROM conversation_participants WHERE conversation_id = ANY($1) AND account_id = $2 ORDER BY id ASC",
    )
    .bind(&conv_ids)
    .bind(account_id)
    .fetch_all(db)
    .await
    .unwrap_or_default();
    for (cid, uid) in participant_rows {
        participants_map.entry(cid).or_default().push(uid);
    }

    let atts_map = crate::storage::attachments_json_batch(db, &msg_ids).await;
    let errors_map: HashMap<i64, String> = if msg_ids.is_empty() {
        HashMap::new()
    } else {
        sqlx::query_as::<_, (i64, String)>(
            "SELECT message_id::bigint, external_error FROM pulsar_message_errors WHERE message_id = ANY($1)",
        )
        .bind(&msg_ids)
        .fetch_all(db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
    };

    let format_msg = |m: &Msg, c: &Conv, sid: Option<&str>, unread: i64| {
        let sender = match (m.sender_type.as_deref(), m.sender_id) {
            (Some("User"), Some(uid)) => users.get(&uid).cloned().unwrap_or(Value::Null),
            (Some("Contact"), Some(cid)) => {
                contacts.get(&cid).cloned().unwrap_or_else(|| json!({}))
            }
            _ => Value::Null,
        };
        let atts = atts_map.get(&m.id).map(Vec::as_slice).unwrap_or(&[]);
        let err = errors_map.get(&m.id).map(String::as_str);
        build_msg_value(m, c, sender, sid, unread, atts.to_vec(), err)
    };

    rows.iter()
        .map(|c| {
            let channel = channels.get(&c.inbox_id).cloned().flatten();
            let (sid, hmac) = c
                .contact_inbox_id
                .and_then(|ci| contact_inboxes.get(&ci).cloned())
                .unwrap_or((None, None));
            let participant_ids = participants_map.remove(&c.id).unwrap_or_default();
            let sender = c
                .contact_id
                .and_then(|cid| contacts.get(&cid).cloned())
                .unwrap_or_else(|| json!({}));
            let assignee = c
                .assignee_id
                .map(|aid| users.get(&aid).cloned().unwrap_or(Value::Null));
            let team = c.team_id.and_then(|tid| teams.get(&tid).cloned());
            let (last_any_id, last_non_id, unread) =
                summaries_map.get(&c.id).copied().unwrap_or((None, None, 0));
            let last_any = last_any_id
                .and_then(|id| msgs_by_id.get(&id))
                .map(|m| format_msg(m, c, sid.as_deref(), unread))
                .unwrap_or(Value::Null);
            let last_non = if last_non_id == last_any_id {
                last_any.clone()
            } else {
                last_non_id
                    .and_then(|id| msgs_by_id.get(&id))
                    .map(|m| format_msg(m, c, sid.as_deref(), unread))
                    .unwrap_or(Value::Null)
            };
            build_conv_value(
                c,
                channel,
                sid,
                hmac,
                participant_ids,
                sender,
                assignee,
                team,
                unread,
                last_any,
                last_non,
                windows.get(&c.id).copied(),
            )
        })
        .collect()
}

pub(crate) async fn emit_changed(
    st: &AppState,
    c: &Conv,
    event: &str,
    mut data: Value,
    changed: Option<Value>,
) {
    if let Some(verified) = data.pointer("/meta/hmac_verified").cloned()
        && let Some(inbox) = data.get_mut("contact_inbox").and_then(Value::as_object_mut)
    {
        inbox.insert("hmac_verified".into(), verified);
    }
    crate::events::publish(event, c.account_id, data.clone(), changed.clone());
    st.hub
        .to_conversation(
            &st.db,
            c.account_id,
            c.id,
            c.inbox_id,
            c.contact_inbox_id,
            c.assignee_id,
            c.assignee_agent_bot_id,
            event,
            data,
            changed.as_ref(),
        )
        .await;
}

pub(crate) async fn emit(st: &AppState, c: &Conv, event: &str, data: Value) {
    emit_changed(st, c, event, data, None).await;
}

pub(crate) async fn emit_conv_changed(
    st: &AppState,
    id: i64,
    event: &str,
    changed: Option<Value>,
) -> Result<Conv, ApiError> {
    let c = reload(&st.db, id).await?;
    let data = conv_json(&st.db, &c).await;
    let handoff = event == "conversation.status_changed"
        && c.status == 0
        && changed
            .as_ref()
            .and_then(|change| change["status"]["previous_value"].as_i64())
            == Some(2);
    if handoff {
        emit(st, &c, "conversation.bot_handoff", data.clone()).await;
    }
    emit_changed(st, &c, event, data, changed).await;
    Ok(c)
}

pub(crate) async fn emit_conv(st: &AppState, id: i64, event: &str) -> Result<Conv, ApiError> {
    emit_conv_changed(st, id, event, None).await
}

/// 24-hour customer messaging window check for WhatsApp/Meta channels (Chatwoot `can_reply?`).
pub(crate) async fn within_messaging_window(db: &Db, conv_id: i64) -> bool {
    let row: Option<(String, Option<i32>)> = sqlx::query_as(
        "SELECT i.channel_type, tw.medium
         FROM conversations c
         JOIN inboxes i ON i.id = c.inbox_id
         LEFT JOIN channel_twilio_sms tw ON i.channel_type = 'Channel::TwilioSms' AND tw.id = i.channel_id
         WHERE c.id = $1",
    )
    .bind(conv_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    let Some((ch, tw_medium)) = row else {
        return true;
    };
    let is_windowed = matches!(
        ch.as_str(),
        "Channel::Whatsapp" | "Channel::FacebookPage" | "Channel::Instagram"
    ) || (ch == "Channel::TwilioSms" && tw_medium == Some(1));
    if !is_windowed {
        return true;
    }
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = $1 AND message_type = 0 AND created_at > now() - make_interval(hours => $2))",
    )
    .bind(conv_id as i32)
    .bind(MESSAGING_WINDOW_HOURS as i32)
    .fetch_one(db)
    .await
    .unwrap_or(true)
}

pub(crate) async fn attach_label_by_name(
    db: &Db,
    account_id: i64,
    conv_id: i64,
    label: &str,
) -> Result<(), ApiError> {
    let valid = known_labels(db, account_id, vec![label.to_string()]).await?;
    if !valid.is_empty() {
        let _ = patch_labels(db, conv_id, &valid, &[]).await?;
    }
    Ok(())
}

/// Internal carrier for messages.source_id through insert_message; never stored in content_attributes.
const SOURCE_ID_KEY: &str = "__pulsar_source_id";
/// Internal carrier for blob-less attachments (location, contact card) saved with the message, so
/// `message.created` already contains them. Items: {file_type, lat, long, title, url, meta}.
pub(crate) const ATTACHMENTS_KEY: &str = "__pulsar_attachments";
/// Internal carrier for merging into messages.additional_attributes inside insert_message.
pub(crate) const EXTRA_ADDITIONAL_ATTRS_KEY: &str = "__pulsar_additional_attributes";

/// Insert a message, bump conversation activity, broadcast message.created. Returns the push payload.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn insert_message(
    st: &AppState,
    c: &Conv,
    sender: Option<(&str, i64)>,
    content: &str,
    message_type: i32,
    private: bool,
    content_type: i32,
    mut content_attributes: Value,
    echo_id: Option<&str>,
) -> Result<Value, ApiError> {
    let source_id = content_attributes
        .as_object_mut()
        .and_then(|o| o.remove(SOURCE_ID_KEY))
        .and_then(|v| v.as_str().map(str::to_string));
    let attachments = content_attributes
        .as_object_mut()
        .and_then(|o| o.remove(ATTACHMENTS_KEY));
    let mut extra_add_attrs = content_attributes
        .as_object_mut()
        .and_then(|o| o.remove(EXTRA_ADDITIONAL_ATTRS_KEY))
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(e) = echo_id.filter(|e| !e.is_empty()) {
        extra_add_attrs.insert("echo_id".into(), json!(e));
    }
    let add_attrs = Value::Object(extra_add_attrs);
    resolve_in_reply_to(&st.db, c.id, message_type, &mut content_attributes).await?;
    // chatwoot#15743: a client retrying a send with the same echo_id gets the original message back
    // instead of a duplicate. The echo_id is kept in additional_attributes; the advisory lock makes
    // concurrent retries safe without a schema change.
    let mut tx = st.db.begin().await?;
    if let Some(e) = echo_id.filter(|e| !e.is_empty()) {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pulsar_echo'), hashtext($1 || ':' || $2::text))")
            .bind(e)
            .bind(c.id)
            .execute(&mut *tx)
            .await?;
        let prior: Option<Msg> = sqlx::query_as(&format!(
            "SELECT {MSG_COLS} FROM messages m
             WHERE m.conversation_id = $1 AND m.account_id = $2 AND m.additional_attributes ->> 'echo_id' = $3
             ORDER BY m.id LIMIT 1"
        ))
        .bind(c.id as i32)
        .bind(c.account_id as i32)
        .bind(e)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(m) = prior {
            tx.commit().await?;
            let mut data = msg_json(&st.db, &m, c).await;
            data["echo_id"] = json!(e);
            return Ok(data);
        }
    }
    let m: Msg = sqlx::query_as(&format!(
        "INSERT INTO messages AS m (content, account_id, inbox_id, conversation_id, message_type, private, status, content_type,
            content_attributes, sender_type, sender_id, additional_attributes, source_id, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, 0, $7, $8::json, $9, $10, $11::jsonb, $12, now(), now()) RETURNING {MSG_COLS}"
    ))
    .bind(content)
    .bind(c.account_id as i32)
    .bind(c.inbox_id as i32)
    .bind(c.id as i32)
    .bind(message_type)
    .bind(private)
    .bind(content_type)
    .bind(content_attributes)
    .bind(sender.map(|s| s.0))
    .bind(sender.map(|s| s.1))
    .bind(add_attrs)
    .bind(source_id)
    .fetch_one(&mut *tx)
    .await?;
    for a in attachments
        .as_ref()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        sqlx::query(
            "INSERT INTO attachments (file_type, message_id, account_id, coordinates_lat, coordinates_long, fallback_title, external_url, meta, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, now(), now())",
        )
        .bind(a["file_type"].as_i64().unwrap_or(5) as i32)
        .bind(m.id as i32)
        .bind(c.account_id as i32)
        .bind(a["lat"].as_f64().unwrap_or(0.0))
        .bind(a["long"].as_f64().unwrap_or(0.0))
        .bind(a["title"].as_str())
        .bind(a["url"].as_str())
        .bind(a.get("meta").cloned().unwrap_or_else(|| json!({})))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    if message_type != 2 {
        // outgoing public reply: first reply + clear waiting; incoming: start waiting
        sqlx::query(
            "UPDATE conversations SET last_activity_at = now(), updated_at = now(),
               first_reply_created_at = CASE WHEN $2 = 1 AND NOT $3 THEN COALESCE(first_reply_created_at, now()) ELSE first_reply_created_at END,
               waiting_since = CASE WHEN $2 = 1 AND NOT $3 THEN NULL WHEN $2 = 0 THEN COALESCE(waiting_since, now()) ELSE waiting_since END,
               last_message_at = CASE WHEN NOT $3 AND (last_message_at IS NULL OR last_message_at < $4) THEN $4 ELSE last_message_at END
             WHERE id = $1 AND account_id = $5",
        )
        .bind(c.id)
        .bind(message_type)
        .bind(private)
        .bind(m.created_at)
        .bind(c.account_id)
        .execute(&st.db)
        .await?;
    }
    if message_type == 0 {
        reopen_conversation(st, c.id).await?;
    }
    let c = reload(&st.db, c.id).await?;
    let mut data = msg_json(&st.db, &m, &c).await;
    if let Some(e) = echo_id {
        data["echo_id"] = json!(e);
    }
    emit(st, &c, "message.created", data.clone()).await;
    Ok(data)
}

/// Chatwoot `Message#reopen_conversation`: a customer reply opens a snoozed or resolved conversation,
/// or hands a resolved one back to the inbox's bot as pending. Blocked contacts never reopen.
async fn reopen_conversation(st: &AppState, id: i64) -> Result<(), ApiError> {
    let row: Option<(i32, bool, bool)> = sqlx::query_as(
        "SELECT c.status,
                EXISTS (SELECT 1 FROM agent_bot_inboxes b WHERE b.inbox_id = c.inbox_id AND b.status = 0),
                EXISTS (SELECT 1 FROM captain_inboxes ci WHERE ci.inbox_id = c.inbox_id)
         FROM conversations c LEFT JOIN contacts ct ON ct.id = c.contact_id
         WHERE c.id = $1 AND c.status IN (1, 3) AND NOT COALESCE(ct.blocked, false)",
    )
    .bind(id)
    .fetch_optional(&st.db)
    .await?;
    let Some((previous, bot, captain)) = row else {
        return Ok(());
    };
    // Captain only answers when a model is configured; pending would hide the reply otherwise.
    let to_bot = previous == 1
        && (bot
            || (captain
                && crate::captain::resolve_llm_config(&st.db, None)
                    .await
                    .is_ok()));
    let next = if to_bot { 2 } else { 0 };
    let changed = sqlx::query(
        "UPDATE conversations SET status = $2, snoozed_until = NULL, status_changed_at = now(), updated_at = now()
         WHERE id = $1 AND status = $3",
    )
    .bind(id)
    .bind(next)
    .bind(previous)
    .execute(&st.db)
    .await?
    .rows_affected();
    if changed > 0 {
        let change = json!({ "status": { "previous_value": previous, "current_value": next } });
        emit_conv_changed(st, id, "conversation.status_changed", Some(change)).await?;
    }
    Ok(())
}

/// Re-broadcasts a message after a channel changed it (delivery status, late attachment).
pub(crate) async fn emit_message_updated(
    st: &AppState,
    conv_id: i64,
    message_id: i64,
) -> Result<(), ApiError> {
    let c = reload(&st.db, conv_id).await?;
    let m: Msg = sqlx::query_as(&format!(
        "SELECT {MSG_COLS} FROM messages m WHERE m.id = $1 AND m.conversation_id = $2"
    ))
    .bind(message_id)
    .bind(c.id)
    .fetch_one(&st.db)
    .await?;
    let data = msg_json(&st.db, &m, &c).await;
    emit(st, &c, "message.updated", data).await;
    Ok(())
}

async fn activity(st: &AppState, c: &Conv, content: String) -> Result<(), ApiError> {
    insert_message(st, c, None, &content, 2, false, 0, json!({}), None)
        .await
        .map(|_| ())
}

// ---------- conversations ----------

struct Filter {
    status: String,
    status_i: i32,
    inbox_id: Option<i64>,
    team_id: Option<i64>,
    labels: Option<Vec<String>>,
    q: Option<String>,
    conv_type: Option<String>,
    assignee: &'static str,
    page: i64,
    sort: &'static str,
}

/// Chatwoot `Conversations::SortService`: newest/oldest public message (nulls last), behind the
/// `last_message_sort` account feature.
const LAST_MESSAGE_ASC: &str = "c.last_message_at ASC NULLS LAST, c.display_id ASC";
const LAST_MESSAGE_DESC: &str = "c.last_message_at DESC NULLS LAST, c.display_id DESC";
const DEFAULT_SORT: &str = "c.last_activity_at DESC, c.id DESC";

async fn last_message_sort_enabled(db: &Db, account_id: i64) -> bool {
    let flags: Option<(i64, i64)> = sqlx::query_as(
        "SELECT COALESCE(feature_flags, 0)::bigint, COALESCE(feature_flags_ext_1, 0)::bigint FROM accounts WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    flags
        .is_some_and(|(a, b)| crate::auth::enabled_features(a, b).contains_key("last_message_sort"))
}

fn parse_filter(q: &[(String, String)]) -> Filter {
    let get = |k: &str| {
        q.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };
    let labels: Vec<String> = q
        .iter()
        .filter(|(k, _)| k == "labels[]" || k == "labels")
        .map(|(_, v)| v.clone())
        .collect();
    let status = get("status").unwrap_or_else(|| "open".into());
    Filter {
        status_i: idx(&STATUSES, &status).unwrap_or(-1),
        status,
        inbox_id: get("inbox_id").and_then(|v| v.parse().ok()),
        team_id: get("team_id").and_then(|v| v.parse().ok()),
        labels: if labels.is_empty() {
            None
        } else {
            Some(labels)
        },
        q: get("q").map(|s| format!("%{s}%")),
        conv_type: get("conversation_type")
            .filter(|t| ["mention", "participating", "unattended"].contains(&t.as_str())),
        assignee: match get("assignee_type").as_deref() {
            Some("me") => "c.assignee_id = $8",
            Some("unassigned") => "c.assignee_id IS NULL",
            Some("assigned") => "c.assignee_id IS NOT NULL",
            _ => "TRUE",
        },
        page: get("page")
            .and_then(|v| v.parse().ok())
            .unwrap_or(1i64)
            .max(1),
        sort: match get("sort_by").as_deref() {
            Some("last_activity_at_asc") => "c.last_activity_at ASC, c.id ASC",
            Some("last_message_at_asc") => LAST_MESSAGE_ASC,
            Some("last_message_at_desc") => LAST_MESSAGE_DESC,
            Some("created_at_desc") => "c.created_at DESC, c.id DESC",
            Some("created_at_asc") => "c.created_at ASC, c.id ASC",
            Some("priority_desc") => "c.priority DESC NULLS LAST, c.last_activity_at DESC",
            Some("priority_asc") => "c.priority ASC NULLS LAST, c.last_activity_at DESC",
            Some("priority_desc_created_at_asc") => {
                "c.priority DESC NULLS LAST, c.created_at ASC, c.id ASC"
            }
            Some("unread") => {
                "(SELECT COUNT(*) FROM messages um WHERE um.conversation_id = c.id
                AND um.account_id = c.account_id AND um.message_type = 0
                AND (c.agent_last_seen_at IS NULL OR um.created_at > c.agent_last_seen_at)) DESC,
                c.last_activity_at DESC, c.id DESC"
            }
            Some("waiting_since_desc") => "c.waiting_since DESC NULLS LAST, c.id DESC",
            Some("waiting_since_asc") => "c.waiting_since ASC NULLS LAST, c.id ASC",
            _ => DEFAULT_SORT,
        },
    }
}

/// Shared WHERE for list + counts. $1 account, $2 status name, $3 status int, $4 inbox, $5 team, $6 labels,
/// $7 q pattern, $8 user id, $9 is_admin, $10 conversation_type.
const BASE: &str = "FROM conversations c WHERE c.account_id = $1
  AND ($2::text = 'all' OR c.status = $3)
  AND ($4::bigint IS NULL OR c.inbox_id = $4)
  AND ($5::bigint IS NULL OR c.team_id = $5)
  AND ($6::text[] IS NULL OR c.id IN (SELECT tg.taggable_id FROM taggings tg JOIN tags t ON t.id = tg.tag_id
       WHERE tg.taggable_type = 'Conversation' AND tg.context = 'labels' AND t.name = ANY($6)))
  AND ($7::text IS NULL OR c.id IN (SELECT m.conversation_id FROM messages m
       WHERE m.account_id = $1 AND m.message_type IN (0, 1) AND m.content ILIKE $7))
  AND ($9 OR c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = $8))
  AND ($10::text IS NULL
       OR ($10 = 'mention' AND c.id IN (SELECT conversation_id FROM mentions WHERE user_id = $8 AND account_id = $1))
       OR ($10 = 'participating' AND c.id IN (SELECT conversation_id FROM conversation_participants WHERE user_id = $8 AND account_id = $1))
       OR ($10 = 'unattended' AND (c.first_reply_created_at IS NULL OR c.waiting_since IS NOT NULL)))";

macro_rules! bind_base {
    ($q:expr, $f:expr, $au:expr) => {
        $q.bind($au.account_id)
            .bind(&$f.status)
            .bind($f.status_i)
            .bind($f.inbox_id)
            .bind($f.team_id)
            .bind(&$f.labels)
            .bind(&$f.q)
            .bind($au.user_id)
            .bind($au.is_admin())
            .bind(&$f.conv_type)
    };
}

async fn counts(db: &Db, f: &Filter, au: &AccountUser) -> Result<Value, ApiError> {
    let sql = format!(
        "SELECT COUNT(*) FILTER (WHERE c.assignee_id = $8), COUNT(*) FILTER (WHERE c.assignee_id IS NULL), COUNT(*) {BASE} AND {}",
        au.custom_scope_sql("$8")
    );
    let (mine, unassigned, all): (i64, i64, i64) = bind_base!(sqlx::query_as(&sql), f, au)
        .fetch_one(db)
        .await?;
    Ok(
        json!({ "mine_count": mine, "unassigned_count": unassigned, "assigned_count": all - unassigned, "all_count": all }),
    )
}

async fn enforce_conv_rate_limit(
    db: &Db,
    key_prefix: &str,
    env_var: &str,
    user_id: i64,
    account_id: i64,
) -> Option<axum::response::Response> {
    let limit = std::env::var(env_var)
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1000);
    if limit == 0 {
        return None;
    }
    let key = format!("{key_prefix}:{user_id}:{account_id}");
    let retry_after = crate::auth::check_window_rate_limit(db, &key, 60, limit).await?;
    let mut resp = axum::response::IntoResponse::into_response((
        axum::http::StatusCode::TOO_MANY_REQUESTS,
        Json(json!({
            "error": "Rate limit exceeded. Please try again later.",
            "retry_after": retry_after,
        })),
    ));
    if let Ok(val) = axum::http::HeaderValue::from_str(&retry_after.to_string()) {
        resp.headers_mut()
            .insert(axum::http::header::RETRY_AFTER, val);
    }
    Some(resp)
}

async fn index_inner(
    st: &AppState,
    au: &AccountUser,
    account_id: i64,
    q: &[(String, String)],
) -> Result<Value, ApiError> {
    let mut f = parse_filter(q);
    if (f.sort == LAST_MESSAGE_ASC || f.sort == LAST_MESSAGE_DESC)
        && !last_message_sort_enabled(&st.db, account_id).await
    {
        f.sort = DEFAULT_SORT;
    }
    let meta = counts(&st.db, &f, au).await?;
    let sql = format!(
        "SELECT {CONV_COLS} {BASE} AND {} AND {} ORDER BY {} LIMIT {PER_PAGE} OFFSET {}",
        au.custom_scope_sql("$8"),
        f.assignee,
        f.sort,
        (f.page - 1) * PER_PAGE
    );
    let rows: Vec<Conv> = bind_base!(sqlx::query_as(&sql), f, au)
        .fetch_all(&st.db)
        .await?;
    let payload = convs_json_batch(&st.db, account_id, &rows).await;
    Ok(json!({ "data": { "meta": meta, "payload": payload } }))
}

async fn index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<Vec<(String, String)>>,
) -> Result<axum::response::Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    if let Some(resp) = enforce_conv_rate_limit(
        &st.db,
        "conv_list",
        "RATE_LIMIT_CONVERSATIONS_LIST",
        user.id,
        account_id,
    )
    .await
    {
        return Ok(resp);
    }
    let data = index_inner(&st, &au, account_id, &q).await?;
    Ok(axum::response::IntoResponse::into_response(Json(data)))
}

async fn meta(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<Vec<(String, String)>>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let f = parse_filter(&q);
    Ok(Json(json!({ "meta": counts(&st.db, &f, &au).await? })))
}

async fn show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    Ok(Json(conv_json(&st.db, &c).await))
}

async fn search(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(mut q): Query<Vec<(String, String)>>,
) -> ApiResult {
    if !q.iter().any(|(k, _)| k == "status") {
        q.push(("status".into(), "all".into()));
    }
    let au = require_account(&st.db, &user, account_id).await?;
    let result = index_inner(&st, &au, account_id, &q).await?;
    Ok(Json(result["data"].clone()))
}

fn validate_filter_conditions(filters: &[Value]) -> Result<(), ApiError> {
    for condition in filters {
        validate_condition_keys(condition)?;
    }
    if filters
        .last()
        .and_then(|c| c["query_operator"].as_str())
        .is_some_and(|s| !s.is_empty())
    {
        return Err(ApiError::bad("Invalid query operator"));
    }
    Ok(())
}

async fn filter_conversations(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Result<axum::response::Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    if let Some(resp) = enforce_conv_rate_limit(
        &st.db,
        "conv_filter",
        "RATE_LIMIT_CONVERSATIONS_FILTER",
        user.id,
        account_id,
    )
    .await
    {
        return Ok(resp);
    }
    let filters = body
        .get("payload")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad("payload required"))?;
    validate_filter_conditions(filters)?;
    let mut sql = sqlx::QueryBuilder::<sqlx::Postgres>::new(format!(
        "SELECT {CONV_COLS} FROM conversations c WHERE c.account_id = "
    ));
    sql.push_bind(account_id)
        .push(" AND (")
        .push_bind(au.is_admin())
        .push(" OR c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = ")
        .push_bind(au.user_id)
        .push(")) AND ")
        .push(au.custom_scope_sql(&au.user_id.to_string()));
    sql.push(" AND (");
    if filters.is_empty() {
        sql.push("TRUE");
    }
    for (i, f) in filters.iter().enumerate() {
        if i > 0 {
            let op = filters[i - 1]
                .get("query_operator")
                .and_then(Value::as_str)
                .unwrap_or("and");
            sql.push(match op.to_ascii_lowercase().as_str() {
                "" | "and" => " AND ",
                "or" => " OR ",
                _ => return Err(ApiError::bad("Invalid query operator")),
            });
        }
        let key = f["attribute_key"].as_str().unwrap_or("");
        let column = match key {
            "status" => "c.status",
            "assignee_id" => "c.assignee_id",
            "inbox_id" => "c.inbox_id",
            "team_id" => "c.team_id",
            "priority" => "c.priority",
            "display_id" => "c.display_id",
            "created_at" => "c.created_at",
            "last_activity_at" => "c.last_activity_at",
            "labels" => "c.cached_label_list",
            _ => return Err(ApiError::bad("Invalid attribute")),
        };
        let op = f["filter_operator"].as_str().unwrap_or("");
        let values = f["values"].as_array().cloned().unwrap_or_default();
        if op == "is_present" || op == "is_not_present" {
            sql.push(column).push(if op == "is_present" {
                " IS NOT NULL"
            } else {
                " IS NULL"
            });
            continue;
        }
        if values.is_empty() {
            return Err(ApiError::bad("Invalid value"));
        }
        let negative = matches!(op, "not_equal_to" | "does_not_contain");
        if !matches!(
            op,
            "equal_to"
                | "not_equal_to"
                | "contains"
                | "does_not_contain"
                | "is_greater_than"
                | "is_less_than"
                | "days_before"
        ) {
            return Err(ApiError::bad("Invalid operator"));
        }
        sql.push("(");
        for (n, v) in values.iter().enumerate() {
            if n > 0 {
                sql.push(if negative { " AND " } else { " OR " });
            }
            if key == "created_at" || key == "last_activity_at" {
                if op == "days_before" {
                    let days = num(v)
                        .filter(|d| *d >= 0 && *d < 100000)
                        .ok_or_else(|| ApiError::bad("Invalid value"))?;
                    sql.push(column)
                        .push(" < now() - ")
                        .push_bind(days)
                        .push(" * interval '1 day'");
                } else {
                    let s = v.as_str().ok_or_else(|| ApiError::bad("Invalid value"))?;
                    let date = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                        .map_err(|_| ApiError::bad("Invalid date"))?;
                    sql.push(column)
                        .push(match op {
                            "equal_to" => "::date = ",
                            "not_equal_to" => "::date <> ",
                            "is_greater_than" => "::date > ",
                            "is_less_than" => "::date < ",
                            _ => return Err(ApiError::bad("Invalid operator")),
                        })
                        .push_bind(date);
                }
            } else if key == "labels" {
                let s = v.as_str().ok_or_else(|| ApiError::bad("Invalid value"))?;
                sql.push("COALESCE(")
                    .push(column)
                    .push(", '')")
                    .push(if negative { " NOT ILIKE " } else { " ILIKE " })
                    .push_bind(format!("%{s}%"));
            } else {
                let value = match key {
                    "status" => v.as_str().and_then(|s| idx(&STATUSES, s)).map(i64::from),
                    "priority" => v.as_str().and_then(|s| idx(&PRIORITIES, s)).map(i64::from),
                    _ => num(v),
                }
                .ok_or_else(|| ApiError::bad("Invalid value"))?;
                sql.push(column)
                    .push(match op {
                        "equal_to" => " = ",
                        "not_equal_to" => " <> ",
                        "is_greater_than" => " > ",
                        "is_less_than" => " < ",
                        _ => return Err(ApiError::bad("Invalid operator")),
                    })
                    .push_bind(value);
            }
        }
        sql.push(")");
    }
    sql.push(") ORDER BY c.last_activity_at DESC, c.id DESC");
    let rows: Vec<Conv> = sql.build_query_as().fetch_all(&st.db).await?;
    let mine = rows
        .iter()
        .filter(|c| c.assignee_id == Some(au.user_id))
        .count();
    let unassigned = rows.iter().filter(|c| c.assignee_id.is_none()).count();
    let count = rows.len();
    let page = q
        .get("page")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let page_rows: Vec<Conv> = rows
        .into_iter()
        .skip(page.saturating_sub(1).saturating_mul(PER_PAGE as usize))
        .take(PER_PAGE as usize)
        .collect();
    let payload = convs_json_batch(&st.db, account_id, &page_rows).await;
    Ok(axum::response::IntoResponse::into_response(Json(
        json!({"meta":{"mine_count":mine,"unassigned_count":unassigned,"all_count":count},"payload":payload}),
    )))
}

async fn set_mute(
    st: AppState,
    user: CurrentUser,
    account_id: i64,
    id: i64,
    blocked: bool,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    if let Some(contact_id) = c.contact_id {
        let mut tx = st.db.begin().await?;
        sqlx::query("UPDATE contacts SET blocked = $1, updated_at = now() WHERE id = $2 AND account_id = $3").bind(blocked).bind(contact_id).bind(account_id).execute(&mut *tx).await?;
        if blocked {
            sqlx::query("UPDATE conversations SET status = 1, updated_at = now() WHERE id = $1 AND account_id = $2")
                .bind(c.id)
                .bind(account_id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        activity(
            &st,
            &c,
            format!(
                "{} has {} the conversation",
                user.name,
                if blocked { "muted" } else { "unmuted" }
            ),
        )
        .await?;
        emit_conv(&st, c.id, "conversation.updated").await?;
    }
    Ok(Json(json!({})))
}
async fn mute(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((a, id)): Path<(i64, i64)>,
) -> ApiResult {
    set_mute(st, user, a, id, true).await
}
async fn unmute(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((a, id)): Path<(i64, i64)>,
) -> ApiResult {
    set_mute(st, user, a, id, false).await
}

async fn transcript(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let email = b["email"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad("email param missing"))?;
    let messages: Vec<Option<String>> = sqlx::query_scalar("SELECT content FROM messages WHERE conversation_id = $1 AND account_id = $2 AND private = false AND message_type IN (0, 1) AND content_attributes::jsonb ->> 'forwarded_message_id' IS NULL ORDER BY created_at, id").bind(c.id).bind(account_id).fetch_all(&st.db).await?;
    let mut html = String::from("<html><body><ul>");
    for m in messages.into_iter().flatten() {
        html.push_str("<li>");
        html.push_str(
            &m.replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;")
                .replace('"', "&quot;")
                .replace('\'', "&#39;"),
        );
        html.push_str("</li>");
    }
    html.push_str("</ul></body></html>");
    crate::mailer::send_html(email, "Conversation transcript", html)
        .await
        .map_err(|e| {
            tracing::error!("transcript email: {e}");
            ApiError::bad("Unable to send transcript")
        })?;
    Ok(Json(json!({})))
}

async fn destroy_custom_attributes(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let mut attrs = c.custom_attributes.unwrap_or(json!({}));
    if let (Some(map), Some(keys)) = (attrs.as_object_mut(), b["custom_attributes"].as_array()) {
        for key in keys.iter().filter_map(Value::as_str) {
            map.remove(key);
        }
    }
    sqlx::query(
        "UPDATE conversations SET custom_attributes = $1, updated_at = now() WHERE id = $2 AND account_id = $3",
    )
    .bind(&attrs)
    .bind(c.id)
    .bind(account_id)
    .execute(&st.db)
    .await?;
    emit_conv(&st, c.id, "conversation.updated").await?;
    Ok(Json(json!({"custom_attributes":attrs})))
}

async fn update_conversation(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    if let Some(priority) = b.get("priority") {
        let p = if priority.is_null() {
            None
        } else {
            Some(
                idx(&PRIORITIES, priority.as_str().unwrap_or(""))
                    .ok_or_else(|| ApiError::bad("Invalid priority"))?,
            )
        };
        sqlx::query("UPDATE conversations SET priority = $1, updated_at = now() WHERE id = $2 AND account_id = $3")
            .bind(p)
            .bind(c.id)
            .bind(account_id)
            .execute(&st.db)
            .await?;
    }
    if let Some(sla_val) = b.get("sla_policy_id") {
        let sla_id = if sla_val.is_null() {
            None
        } else {
            let sid = num(sla_val).ok_or_else(|| ApiError::bad("Invalid sla_policy_id"))?;
            let ok: Option<i64> = sqlx::query_scalar(
                "SELECT id::bigint FROM sla_policies WHERE id = $1 AND account_id = $2",
            )
            .bind(sid)
            .bind(account_id)
            .fetch_optional(&st.db)
            .await?;
            if ok.is_none() {
                return Err(ApiError::not_found());
            }
            Some(sid)
        };
        sqlx::query(
            "UPDATE conversations SET sla_policy_id = $1, updated_at = now() WHERE id = $2 AND account_id = $3",
        )
        .bind(sla_id)
        .bind(c.id)
        .bind(account_id)
        .execute(&st.db)
        .await?;
        if let Some(sid) = sla_id {
            sqlx::query(
                "INSERT INTO applied_slas (account_id, sla_policy_id, conversation_id, sla_status, created_at, updated_at)
                 VALUES ($1, $2, $3, 0, now(), now())
                 ON CONFLICT (account_id, sla_policy_id, conversation_id) DO NOTHING",
            )
            .bind(account_id)
            .bind(sid)
            .bind(c.id)
            .execute(&st.db)
            .await?;
        }
    }
    let c = emit_conv(&st, c.id, "conversation.updated").await?;
    Ok(Json(conv_json(&st.db, &c).await))
}

async fn destroy_conversation(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    if !au.is_admin() {
        return Err(ApiError::forbidden());
    }
    let mut tx = st.db.begin().await?;
    for statement in [
        "DELETE FROM active_storage_attachments WHERE record_type = 'Attachment' AND record_id IN (SELECT a.id FROM attachments a JOIN messages m ON m.id = a.message_id WHERE m.conversation_id = $1)",
        "DELETE FROM attachments WHERE message_id IN (SELECT id FROM messages WHERE conversation_id = $1)",
        "DELETE FROM mentions WHERE conversation_id = $1",
        "DELETE FROM conversation_participants WHERE conversation_id = $1",
        "DELETE FROM csat_survey_responses WHERE conversation_id = $1",
        "DELETE FROM reporting_events WHERE conversation_id = $1",
        "DELETE FROM sla_events WHERE conversation_id = $1",
        "DELETE FROM applied_slas WHERE conversation_id = $1",
        "DELETE FROM automation_rule_pending_executions WHERE conversation_id = $1",
        "DELETE FROM notifications WHERE primary_actor_type = 'Conversation' AND primary_actor_id = $1",
        "DELETE FROM taggings WHERE taggable_type = 'Conversation' AND taggable_id = $1",
        "DELETE FROM messages WHERE conversation_id = $1",
    ] {
        sqlx::query(statement).bind(c.id).execute(&mut *tx).await?;
    }
    sqlx::query("DELETE FROM conversations WHERE id = $1 AND account_id = $2")
        .bind(c.id)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({})))
}

async fn participant_values(db: &Db, c: &Conv, ids: Option<&[i64]>) -> Result<Value, ApiError> {
    let users: Vec<i64> = sqlx::query_scalar("SELECT user_id FROM conversation_participants WHERE conversation_id = $1 AND account_id = $2 ORDER BY id")
        .bind(c.id).bind(c.account_id).fetch_all(db).await?;
    let mut result = Vec::new();
    for uid in users {
        if ids.is_none_or(|ids| ids.contains(&uid)) {
            result.push(user_json(db, c.account_id, uid).await);
        }
    }
    Ok(json!(result))
}

async fn participants_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    Ok(Json(participant_values(&st.db, &c, None).await?))
}

async fn participants_change(
    st: AppState,
    user: CurrentUser,
    account_id: i64,
    id: i64,
    b: Value,
    mode: &str,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let ids: Vec<i64> = b
        .get("user_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| ApiError::bad("user_ids required"))?
        .iter()
        .map(|v| num(v).ok_or_else(|| ApiError::bad("Invalid participant IDs")))
        .collect::<Result<_, _>>()?;
    if mode != "delete" {
        let valid: i64 = sqlx::query_scalar("SELECT count(DISTINCT user_id) FROM inbox_members WHERE inbox_id = $1 AND user_id = ANY($2)").bind(c.inbox_id).bind(&ids).fetch_one(&st.db).await?;
        let unique: std::collections::HashSet<_> = ids.iter().collect();
        if valid as usize != unique.len() {
            return Err(ApiError::bad("Invalid participant IDs"));
        }
    }
    let mut tx = st.db.begin().await?;
    if mode == "update" {
        sqlx::query("DELETE FROM conversation_participants WHERE conversation_id = $1 AND account_id = $2 AND NOT (user_id = ANY($3))").bind(c.id).bind(account_id).bind(&ids).execute(&mut *tx).await?;
    }
    if mode == "delete" {
        sqlx::query("DELETE FROM conversation_participants WHERE conversation_id = $1 AND account_id = $2 AND user_id = ANY($3)").bind(c.id).bind(account_id).bind(&ids).execute(&mut *tx).await?;
    } else {
        for uid in &ids {
            sqlx::query("INSERT INTO conversation_participants (account_id, conversation_id, user_id, created_at, updated_at) VALUES ($1,$2,$3,now(),now()) ON CONFLICT (user_id, conversation_id) DO NOTHING").bind(account_id).bind(c.id).bind(uid).execute(&mut *tx).await?;
        }
    }
    tx.commit().await?;
    if mode == "delete" {
        return Ok(Json(json!({})));
    }
    Ok(Json(
        participant_values(&st.db, &c, if mode == "create" { Some(&ids) } else { None }).await?,
    ))
}
async fn participants_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((a, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    participants_change(st, user, a, id, b, "create").await
}
async fn participants_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((a, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    participants_change(st, user, a, id, b, "update").await
}
async fn participants_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((a, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    participants_change(st, user, a, id, b, "delete").await
}

async fn attachments_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments a JOIN messages m ON m.id = a.message_id WHERE m.conversation_id = $1 AND a.account_id = $2").bind(c.id).bind(account_id).fetch_one(&st.db).await?;
    let page = q
        .get("page")
        .and_then(|p| p.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let rows: Vec<(i64,i64)> = sqlx::query_as("SELECT a.id::bigint, a.message_id::bigint FROM attachments a JOIN messages m ON m.id = a.message_id WHERE m.conversation_id = $1 AND a.account_id = $2 ORDER BY a.created_at DESC, a.id DESC LIMIT 100 OFFSET $3").bind(c.id).bind(account_id).bind(page.saturating_sub(1).saturating_mul(100)).fetch_all(&st.db).await?;
    let mut payload = Vec::new();
    for (id, message_id) in rows {
        if let Some(a) = crate::storage::attachments_json(&st.db, message_id)
            .await
            .into_iter()
            .find(|a| a["id"].as_i64() == Some(id))
        {
            payload.push(a);
        }
    }
    Ok(Json(
        json!({"meta":{"total_count":total},"payload":payload}),
    ))
}

/// POST /conversations {inbox_id, contact_id, source_id?, status?, assignee_id?, team_id?, message:{content}}
async fn create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let message_attrs = template_attrs(&b["message"])?.unwrap_or_else(|| json!({}));
    let inbox_id = num(&b["inbox_id"]).ok_or_else(|| ApiError::bad("inbox_id is required"))?;
    let ok: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM inboxes WHERE id = $1 AND account_id = $2")
            .bind(inbox_id)
            .bind(account_id)
            .fetch_optional(&st.db)
            .await?;
    if ok.is_none() || (!au.is_admin() && !is_inbox_member(&st.db, inbox_id, user.id).await?) {
        return Err(ApiError::not_found());
    }
    let contact_id =
        num(&b["contact_id"]).ok_or_else(|| ApiError::bad("contact_id is required"))?;
    let ok: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM contacts WHERE id = $1 AND account_id = $2")
            .bind(contact_id)
            .bind(account_id)
            .fetch_optional(&st.db)
            .await?;
    ok.ok_or_else(ApiError::not_found)?;

    let team_id = num(&b["team_id"]);
    if let Some(team_id) = team_id {
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM teams WHERE account_id = $1 AND id = $2)",
        )
        .bind(account_id)
        .bind(team_id)
        .fetch_one(&st.db)
        .await?;
        if !exists {
            return Err(ApiError::not_found());
        }
    }

    let ci: Option<i64> = sqlx::query_scalar("SELECT id FROM contact_inboxes WHERE contact_id = $1 AND inbox_id = $2 ORDER BY (source_id = $3) DESC NULLS LAST, id LIMIT 1")
        .bind(contact_id)
        .bind(inbox_id)
        .bind(b["source_id"].as_str())
        .fetch_optional(&st.db)
        .await?;
    let ci = match ci {
        Some(ci) => ci,
        None => {
            let mut tx = st.db.begin().await?;
            let (ci, _) = crate::contacts::build_contact_inbox(
                &mut tx,
                account_id,
                contact_id,
                inbox_id,
                b["source_id"].as_str(),
            )
            .await?;
            tx.commit().await?;
            ci
        }
    };
    let status = b["status"]
        .as_str()
        .and_then(|s| idx(&STATUSES, s))
        .unwrap_or(0);
    let assignee = num(&b["assignee_id"]);
    if let Some(a) = assignee {
        require_member(&st.db, account_id, a).await?;
    }
    // Chatwoot `ConversationBuilder`: a single-conversation inbox reuses the contact's last one.
    let existing: Option<i64> = sqlx::query_scalar(
        "SELECT c.id::bigint FROM conversations c JOIN inboxes i ON i.id = c.inbox_id
         WHERE c.contact_inbox_id = $1 AND c.account_id = $2 AND i.lock_to_single_conversation ORDER BY c.id DESC LIMIT 1",
    )
    .bind(ci)
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    let c = if let Some(id) = existing {
        reload(&st.db, id).await?
    } else {
        let id: i64 = sqlx::query_scalar(
        "INSERT INTO conversations (account_id, inbox_id, status, assignee_id, contact_id, contact_inbox_id, team_id,
            additional_attributes, custom_attributes, last_activity_at, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now(), now(), now()) RETURNING id::bigint",
    )
    .bind(account_id as i32)
    .bind(inbox_id as i32)
    .bind(status)
    .bind(assignee.map(|a| a as i32))
    .bind(contact_id)
    .bind(ci)
    .bind(team_id)
    .bind(b.get("additional_attributes").filter(|v| v.is_object()).cloned().unwrap_or(json!({})))
    .bind(b.get("custom_attributes").filter(|v| v.is_object()).cloned().unwrap_or(json!({})))
    .fetch_one(&st.db)
    .await?;
        // chatwoot#16151: labels in the create payload are applied before conversation.created fires,
        // so listeners never see the conversation without them.
        let labels = known_labels(&st.db, account_id, parse_labels(&b["labels"])).await?;
        if !labels.is_empty() {
            set_labels(&st.db, id, &labels).await?;
        }
        emit_conv(&st, id, "conversation.created").await?
    };
    if let Some(content) = b["message"]["content"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
    {
        insert_message(
            &st,
            &c,
            Some(("User", user.id)),
            content,
            1,
            false,
            0,
            message_attrs,
            None,
        )
        .await?;
    }
    let c = reload(&st.db, c.id).await?;
    Ok(Json(conv_json(&st.db, &c).await))
}

async fn require_member(db: &Db, account_id: i64, user_id: i64) -> Result<(), ApiError> {
    let ok: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM account_users WHERE account_id = $1 AND user_id = $2")
            .bind(account_id)
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    ok.map(|_| ())
        .ok_or_else(|| ApiError::bad("Assignee is not a member of this account"))
}

/// POST /conversations/{id}/toggle_status {status?, snoozed_until?(unix)}
async fn toggle_status(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let b = body.map(|b| b.0).unwrap_or_default();
    let new = match b["status"].as_str() {
        Some(s) => idx(&STATUSES, s).ok_or_else(|| ApiError::bad("Invalid status"))?,
        None => {
            if c.status == 0 {
                1
            } else {
                0
            }
        }
    };
    let snooze = if new == 3 {
        num(&b["snoozed_until"])
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|t| t.naive_utc())
    } else {
        None
    };
    sqlx::query("UPDATE conversations SET status = $1, snoozed_until = $2, status_changed_at = now(), updated_at = now() WHERE id = $3 AND account_id = $4")
        .bind(new)
        .bind(snooze)
        .bind(c.id)
        .bind(account_id)
        .execute(&st.db)
        .await?;
    if new != c.status {
        let text = match new {
            1 => format!("Conversation was marked resolved by {}", user.name),
            2 => format!("Conversation was marked as pending by {}", user.name),
            3 => format!("Conversation was snoozed by {}", user.name),
            _ => format!("Conversation was reopened by {}", user.name),
        };
        activity(&st, &c, text).await?;
    }
    let changed = (new != c.status)
        .then(|| json!({ "status": { "previous_value": c.status, "current_value": new } }));
    emit_conv_changed(&st, c.id, "conversation.status_changed", changed).await?;
    Ok(Json(json!({ "meta": {}, "payload": {
        "success": true, "conversation_id": c.display_id, "current_status": name_of(&STATUSES, new), "snoozed_until": snooze,
    } })))
}

/// POST /conversations/{id}/toggle_priority {priority: low|medium|high|urgent|null}
async fn toggle_priority(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let new = match b["priority"]
        .as_str()
        .filter(|s| !s.is_empty() && *s != "none")
    {
        Some(p) => Some(idx(&PRIORITIES, p).ok_or_else(|| ApiError::bad("Invalid priority"))?),
        None => None,
    };
    sqlx::query("UPDATE conversations SET priority = $1, updated_at = now() WHERE id = $2 AND account_id = $3")
        .bind(new)
        .bind(c.id)
        .bind(account_id)
        .execute(&st.db)
        .await?;
    if new != c.priority {
        let text = match (c.priority, new) {
            (None, Some(n)) => format!(
                "{} set the priority to {}",
                user.name,
                name_of(&PRIORITIES, n)
            ),
            (Some(o), Some(n)) => format!(
                "{} changed the priority from {} to {}",
                user.name,
                name_of(&PRIORITIES, o),
                name_of(&PRIORITIES, n)
            ),
            _ => format!("{} removed the priority", user.name),
        };
        activity(&st, &c, text).await?;
    }
    emit_conv(&st, c.id, "conversation.updated").await?;
    Ok(Json(json!({})))
}

/// POST /conversations/{id}/toggle_typing_status {typing_status: on|off, is_private}
async fn toggle_typing(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let event = if b["typing_status"] == "on" {
        "conversation.typing_on"
    } else {
        "conversation.typing_off"
    };
    let data = json!({
        "conversation": { "id": c.display_id, "inbox_id": c.inbox_id, "account_id": c.account_id },
        "user": user_json(&st.db, account_id, user.id).await,
        "is_private": b["is_private"].as_bool().unwrap_or(false),
    });
    emit(&st, &c, event, data).await;
    if event == "conversation.typing_on" && !b["is_private"].as_bool().unwrap_or(false) {
        tokio::spawn(crate::channels::whatsapp::send_typing(
            st.clone(),
            account_id,
            c.id,
        ));
    }
    Ok(Json(json!({})))
}

/// POST /conversations/{id}/assignments {assignee_id} | {team_id}
async fn assign(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    if let Some(v) = b.get("assignee_id") {
        let new = num(v).filter(|a| *a > 0);
        if let Some(a) = new {
            require_member(&st.db, account_id, a).await?;
        }
        sqlx::query("UPDATE conversations SET assignee_id = $1, updated_at = now() WHERE id = $2 AND account_id = $3")
            .bind(new.map(|a| a as i32))
            .bind(c.id)
            .bind(account_id)
            .execute(&st.db)
            .await?;
        let agent = match new {
            Some(a) => user_json(&st.db, account_id, a).await,
            None => Value::Null,
        };
        if new != c.assignee_id {
            let text = match new {
                Some(a) if a == user.id => format!("{} self-assigned this conversation", user.name),
                Some(_) => format!(
                    "Assigned to {} by {}",
                    agent["available_name"].as_str().unwrap_or_default(),
                    user.name
                ),
                None => format!("Conversation unassigned by {}", user.name),
            };
            activity(&st, &c, text).await?;
        }
        emit_conv_changed(
            &st,
            c.id,
            "assignee.changed",
            Some(json!({ "actor_id": user.id, "previous_assignee_id": c.assignee_id, "assigned_user_id": new })),
        )
        .await?;
        return Ok(Json(agent));
    }
    if let Some(v) = b.get("team_id") {
        let new = num(v).filter(|t| *t > 0);
        if let Some(t) = new {
            let ok: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM teams WHERE id = $1 AND account_id = $2")
                    .bind(t)
                    .bind(account_id)
                    .fetch_optional(&st.db)
                    .await?;
            ok.ok_or_else(ApiError::not_found)?;
        }
        sqlx::query("UPDATE conversations SET team_id = $1, updated_at = now() WHERE id = $2 AND account_id = $3")
            .bind(new)
            .bind(c.id)
            .bind(account_id)
            .execute(&st.db)
            .await?;
        let team = team_json(&st.db, new).await;
        if new != c.team_id {
            let text = match new {
                Some(_) => format!(
                    "Assigned to {} by {}",
                    team["name"].as_str().unwrap_or_default(),
                    user.name
                ),
                None => {
                    let old = team_json(&st.db, c.team_id).await;
                    format!(
                        "Unassigned from {} by {}",
                        old["name"].as_str().unwrap_or_default(),
                        user.name
                    )
                }
            };
            activity(&st, &c, text).await?;
        }
        emit_conv(&st, c.id, "team.changed").await?;
        return Ok(Json(team));
    }
    Err(ApiError::bad("assignee_id or team_id is required"))
}

async fn update_last_seen(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    sqlx::query(
        "UPDATE conversations SET agent_last_seen_at = now(),
           assignee_last_seen_at = CASE WHEN assignee_id = $2 THEN now() ELSE assignee_last_seen_at END WHERE id = $1 AND account_id = $3",
    )
    .bind(c.id)
    .bind(user.id)
    .bind(account_id)
    .execute(&st.db)
    .await?;
    let c = reload(&st.db, c.id).await?;
    Ok(Json(conv_json(&st.db, &c).await))
}

/// POST /conversations/{id}/unread: move last-seen to just before the latest incoming message.
async fn unread(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    sqlx::query(
        "UPDATE conversations SET agent_last_seen_at = x.t, assignee_last_seen_at = x.t
         FROM (SELECT MAX(created_at) - interval '1 second' AS t FROM messages WHERE conversation_id = $1 AND message_type = 0) x
         WHERE id = $1 AND account_id = $2 AND x.t IS NOT NULL",
    )
    .bind(c.id)
    .bind(account_id)
    .execute(&st.db)
    .await?;
    let c = emit_conv(&st, c.id, "conversation.updated").await?;
    Ok(Json(conv_json(&st.db, &c).await))
}

async fn custom_attributes(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let mut attrs = b
        .get("custom_attributes")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(json!({}));
    if b.get("merge").and_then(Value::as_bool).unwrap_or(false) {
        let mut merged = c
            .custom_attributes
            .clone()
            .filter(Value::is_object)
            .unwrap_or(json!({}));
        if let (Some(dst), Some(src)) = (merged.as_object_mut(), attrs.as_object()) {
            dst.extend(src.clone());
        }
        attrs = merged;
    }
    sqlx::query(
        "UPDATE conversations SET custom_attributes = $1, updated_at = now() WHERE id = $2 AND account_id = $3",
    )
    .bind(&attrs)
    .bind(c.id)
    .bind(account_id)
    .execute(&st.db)
    .await?;
    emit_conv(&st, c.id, "conversation.updated").await?;
    Ok(Json(json!({ "custom_attributes": attrs })))
}

// ---------- labels ----------

async fn labels_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    Ok(Json(json!({ "payload": c.labels() })))
}

/// Parse a `labels` array: trimmed, non-empty, duplicates removed keeping first order.
fn parse_labels(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in v
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
    {
        let s = s.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

/// Write the label set on an open connection (taggings + cached_label_list).
async fn write_labels(
    conn: &mut sqlx::PgConnection,
    conv_id: i64,
    labels: &[String],
) -> Result<(), ApiError> {
    sqlx::query("DELETE FROM taggings WHERE taggable_type = 'Conversation' AND taggable_id = $1 AND context = 'labels'")
        .bind(conv_id as i32)
        .execute(&mut *conn)
        .await?;
    for l in labels {
        let tag: i32 = sqlx::query_scalar("INSERT INTO tags (name) VALUES ($1) ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name RETURNING id")
            .bind(l)
            .fetch_one(&mut *conn)
            .await?;
        sqlx::query("INSERT INTO taggings (tag_id, taggable_type, taggable_id, context, created_at) VALUES ($1, 'Conversation', $2, 'labels', now())")
            .bind(tag)
            .bind(conv_id as i32)
            .execute(&mut *conn)
            .await?;
    }
    sqlx::query(
        "UPDATE conversations SET cached_label_list = $1, updated_at = now() WHERE id = $2",
    )
    .bind(labels.join(", "))
    .bind(conv_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Replace the conversation's label set in one transaction (taggings + cached_label_list).
async fn set_labels(db: &Db, conv_id: i64, labels: &[String]) -> Result<(), ApiError> {
    let mut tx = db.begin().await?;
    write_labels(&mut *tx, conv_id, labels).await?;
    tx.commit().await?;
    Ok(())
}

/// Apply adds, then removes, to a label list. Order-preserving, no duplicates.
fn apply_label_patch(old: &[String], add: &[String], remove: &[String]) -> Vec<String> {
    let mut out: Vec<String> = old.to_vec();
    for l in add {
        if !out.contains(l) {
            out.push(l.clone());
        }
    }
    out.retain(|l| !remove.contains(l));
    out
}

/// Add/remove labels under a row lock, so concurrent writers converge. Returns (labels, added, removed).
async fn patch_labels(
    db: &Db,
    conv_id: i64,
    add: &[String],
    remove: &[String],
) -> Result<(Vec<String>, Vec<String>, Vec<String>), ApiError> {
    let mut tx = db.begin().await?;
    let cached: Option<String> =
        sqlx::query_scalar("SELECT cached_label_list FROM conversations WHERE id = $1 FOR UPDATE")
            .bind(conv_id)
            .fetch_one(&mut *tx)
            .await?;
    let old: Vec<String> = cached
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let new = apply_label_patch(&old, add, remove);
    let added: Vec<String> = new.iter().filter(|l| !old.contains(l)).cloned().collect();
    let removed: Vec<String> = old.iter().filter(|l| !new.contains(l)).cloned().collect();
    if !added.is_empty() || !removed.is_empty() {
        write_labels(&mut *tx, conv_id, &new).await?;
    }
    tx.commit().await?;
    Ok((new, added, removed))
}

fn labels_arg(b: &Value) -> Result<Vec<String>, ApiError> {
    if !b["labels"].is_array() {
        return Err(ApiError::bad("labels must be an array"));
    }
    Ok(parse_labels(&b["labels"]))
}

/// Chatwoot #13918 / PR #14159: only labels defined in the account may be attached. Unknown names are
/// dropped (case-insensitive match, stored with the account's spelling) instead of creating stray tags.
async fn known_labels(
    db: &Db,
    account_id: i64,
    wanted: Vec<String>,
) -> Result<Vec<String>, ApiError> {
    if wanted.is_empty() {
        return Ok(wanted);
    }
    let defined: Vec<String> = sqlx::query_scalar(
        "SELECT title FROM labels WHERE account_id = $1 AND lower(title) = ANY($2)",
    )
    .bind(account_id)
    .bind(wanted.iter().map(|l| l.to_lowercase()).collect::<Vec<_>>())
    .fetch_all(db)
    .await?;
    Ok(wanted
        .into_iter()
        .filter_map(|w| defined.iter().find(|d| d.eq_ignore_ascii_case(&w)).cloned())
        .collect())
}

async fn labels_patch(
    st: &AppState,
    user: &CurrentUser,
    account_id: i64,
    id: i64,
    add: Vec<String>,
    remove: Vec<String>,
) -> ApiResult {
    let au = require_account(&st.db, user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let (labels, added, removed) = patch_labels(&st.db, c.id, &add, &remove).await?;
    if !added.is_empty() {
        activity(st, &c, format!("{} added {}", user.name, added.join(", "))).await?;
    }
    if !removed.is_empty() {
        activity(
            st,
            &c,
            format!("{} removed {}", user.name, removed.join(", ")),
        )
        .await?;
    }
    emit_conv(st, c.id, "conversation.updated").await?;
    Ok(Json(json!({ "payload": labels })))
}

/// POST /conversations/{id}/labels/add {labels: [...]} adds only the given labels.
async fn labels_add(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let add = known_labels(&st.db, account_id, labels_arg(&b)?).await?;
    labels_patch(&st, &user, account_id, id, add, vec![]).await
}

/// POST /conversations/{id}/labels/remove {labels: [...]} removes only the given labels.
async fn labels_remove(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let remove = labels_arg(&b)?;
    labels_patch(&st, &user, account_id, id, vec![], remove).await
}

#[cfg(test)]
mod label_patch_tests {
    use super::apply_label_patch;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn add_keeps_existing_and_skips_duplicates() {
        assert_eq!(
            apply_label_patch(&s(&["a", "b"]), &s(&["b", "c"]), &[]),
            s(&["a", "b", "c"])
        );
    }

    #[test]
    fn remove_only_given_labels() {
        assert_eq!(
            apply_label_patch(&s(&["a", "b", "c"]), &[], &s(&["b", "x"])),
            s(&["a", "c"])
        );
    }

    #[test]
    fn add_then_remove_same_label_drops_it() {
        assert_eq!(
            apply_label_patch(&s(&["a"]), &s(&["z"]), &s(&["z"])),
            s(&["a"])
        );
    }
}

/// POST /conversations/{id}/labels {labels: [...]} replaces the label set.
async fn labels_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let labels = known_labels(&st.db, account_id, parse_labels(&b["labels"])).await?;
    let old = c.labels();
    set_labels(&st.db, c.id, &labels).await?;
    let added: Vec<&String> = labels.iter().filter(|l| !old.contains(l)).collect();
    let removed: Vec<&String> = old.iter().filter(|l| !labels.contains(l)).collect();
    let fmt = |v: &[&String]| v.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ");
    if !added.is_empty() {
        activity(&st, &c, format!("{} added {}", user.name, fmt(&added))).await?;
    }
    if !removed.is_empty() {
        activity(&st, &c, format!("{} removed {}", user.name, fmt(&removed))).await?;
    }
    emit_conv(&st, c.id, "conversation.updated").await?;
    Ok(Json(json!({ "payload": labels })))
}

// ---------- messages ----------

/// Message fields Chatwoot's messages/index.json.jbuilder does not render.
const INDEX_ONLY_OMIT: &[&str] = &[
    "account_id",
    "additional_attributes",
    "conversation",
    "external_source_ids",
    "processed_message_content",
    "sender_id",
    "sender_type",
    "sentiment",
    "updated_at",
];

/// GET /conversations/{id}/messages?before=&after=
async fn messages_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Query(p): Query<HashMap<String, String>>,
) -> ApiResult {
    const MESSAGE_ID_MAX: i64 = i32::MAX as i64;
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let before = p
        .get("before")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|b| *b <= MESSAGE_ID_MAX);
    let after = p.get("after").and_then(|v| v.parse::<i64>().ok());

    let (mut rows, reversed): (Vec<Msg>, bool) = match (before, after) {
        (Some(b), Some(a)) => (
            sqlx::query_as(&format!(
                "SELECT {MSG_COLS} FROM messages m
                 WHERE m.conversation_id = $1 AND m.id > $2 AND m.id < $3 AND m.account_id = $4
                 ORDER BY m.created_at ASC, m.id ASC LIMIT 100"
            ))
            .bind(c.id)
            .bind(a)
            .bind(b)
            .bind(c.account_id)
            .fetch_all(&st.db)
            .await?,
            false,
        ),
        (Some(b), None) => (
            sqlx::query_as(&format!(
                "SELECT {MSG_COLS} FROM messages m
                 WHERE m.conversation_id = $1 AND m.account_id = $2 AND m.id < $3
                 ORDER BY m.created_at DESC, m.id DESC LIMIT 20"
            ))
            .bind(c.id)
            .bind(c.account_id)
            .bind(b)
            .fetch_all(&st.db)
            .await?,
            true,
        ),
        (None, Some(a)) => (
            sqlx::query_as(&format!(
                "SELECT {MSG_COLS} FROM messages m
                 WHERE m.conversation_id = $1 AND m.id > $2 AND m.account_id = $3
                 ORDER BY m.created_at ASC, m.id ASC LIMIT 100"
            ))
            .bind(c.id)
            .bind(a)
            .bind(c.account_id)
            .fetch_all(&st.db)
            .await?,
            false,
        ),
        (None, None) => (
            sqlx::query_as(&format!(
                "SELECT {MSG_COLS} FROM messages m
                 WHERE m.conversation_id = $1 AND m.account_id = $2
                 ORDER BY m.created_at DESC, m.id DESC LIMIT 20"
            ))
            .bind(c.id)
            .bind(c.account_id)
            .fetch_all(&st.db)
            .await?,
            true,
        ),
    };
    if reversed {
        rows.reverse();
    }

    let preloaded = preload_message_payloads(&st.db, &c, &rows, true).await;
    let mut payload = Vec::with_capacity(preloaded.messages.len());
    for mut j in preloaded.messages {
        // msg_json is the push_event_data superset (cable events need it). messages/index.json.jbuilder
        // omits these, and they roughly doubled the body; drop them to match Chatwoot 4.19.1.
        if let Some(o) = j.as_object_mut() {
            for k in INDEX_ONLY_OMIT {
                o.remove(*k);
            }
            if let Some(s) = o.get_mut("sender").and_then(Value::as_object_mut) {
                for k in [
                    "account_id",
                    "auto_offline",
                    "confirmed",
                    "email",
                    "provider",
                    "role",
                ] {
                    s.remove(k);
                }
            }
        }
        payload.push(j);
    }

    let contact = match c.contact_id {
        Some(cid) => match preloaded.contacts.get(&cid) {
            Some(cached) => cached.clone(),
            None => contact_json(&st.db, Some(cid)).await,
        },
        None => json!({}),
    };
    let mut meta = json!({
        "labels": c.labels(),
        "additional_attributes": c.additional_attributes.clone().unwrap_or(json!({})),
        "contact": contact,
        "agent_last_seen_at": c.agent_last_seen_at,
        "assignee_last_seen_at": c.assignee_last_seen_at,
    });
    if let Some(a) = c.assignee_id {
        meta["assignee"] = match preloaded.users.get(&a) {
            Some(cached) => cached.clone(),
            None => user_json(&st.db, account_id, a).await,
        };
    }
    Ok(Json(json!({ "meta": meta, "payload": payload })))
}

/// POST /conversations/{id}/messages: JSON, or multipart/form-data with `attachments[]` files (handled by storage).
async fn messages_create_any(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    req: axum::extract::Request,
) -> ApiResult {
    use axum::extract::FromRequest;
    let is_multipart = req
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    if is_multipart {
        let mp = axum::extract::Multipart::from_request(req, &st)
            .await
            .map_err(|e| ApiError::bad(e.to_string()))?;
        return crate::storage::create_with_attachments(&st, &user, account_id, id, mp).await;
    }
    let Json(b) = Json::<Value>::from_request(req, &st)
        .await
        .map_err(|e| ApiError::bad(e.to_string()))?;
    messages_create(State(st), user, Path((account_id, id)), Json(b)).await
}

fn unsupported_message_type_error(raw: Option<&Value>) -> ApiError {
    let val = match raw {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    ApiError(
        StatusCode::UNPROCESSABLE_ENTITY,
        format!("Invalid message_type \"{val}\". Use one of: outgoing, incoming."),
    )
}

/// Chatwoot keeps `template_params` in additional_attributes; the WhatsApp sender reads it there.
/// Returns the carrier attributes for `insert_message`, or `None` without a template.
fn template_attrs(body: &Value) -> Result<Option<Value>, ApiError> {
    let Some(tp) = body.get("template_params").filter(|v| v.is_object()) else {
        return Ok(None);
    };
    if ["name", "language"]
        .iter()
        .any(|k| tp[*k].as_str().is_none_or(str::is_empty))
    {
        return Err(ApiError::bad("template_params requires name and language"));
    }
    Ok(Some(
        json!({EXTRA_ADDITIONAL_ATTRS_KEY: {"template_params": tp}}),
    ))
}

/// WhatsApp interactive messages take at most 10 options (3 as buttons, otherwise a list).
const MAX_SELECT_ITEMS: usize = 10;

fn validate_select_items(attrs: &Value) -> Result<(), ApiError> {
    let items = attrs["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if items.is_empty() || items.len() > MAX_SELECT_ITEMS {
        return Err(ApiError::bad(
            "content_attributes.items needs between 1 and 10 options",
        ));
    }
    if items
        .iter()
        .any(|i| i["title"].as_str().is_none_or(|t| t.trim().is_empty()))
    {
        return Err(ApiError::bad("Every option needs a title"));
    }
    Ok(())
}

fn parse_message_type(v: Option<&Value>) -> Result<i32, ApiError> {
    match v {
        None | Some(Value::Null) => Ok(1),
        // Older integrations still send the numeric values.
        Some(v) if *v == 0 || v == "0" => Ok(0),
        Some(v) if *v == 1 || v == "1" => Ok(1),
        Some(Value::String(s)) => {
            idx(&MSG_TYPES, s).ok_or_else(|| unsupported_message_type_error(v))
        }
        _ => Err(unsupported_message_type_error(v)),
    }
}

/// POST /conversations/{id}/messages {content, private, message_type?, content_type?, content_attributes?, echo_id?}
async fn messages_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let content = b["content"].as_str().unwrap_or_default();
    let att_ids: Vec<&str> = b
        .get("attachments")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if content.trim().is_empty() && att_ids.is_empty() {
        return Err(ApiError::bad("Message content can't be blank"));
    }
    let mut validated_blobs: Vec<(i64, String, String)> = Vec::with_capacity(att_ids.len());
    for signed in att_ids {
        let blob = crate::storage::find_account_blob(&st.db, account_id, signed)
            .await?
            .ok_or_else(|| {
                ApiError(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Attachment blob is invalid".into(),
                )
            })?;
        validated_blobs.push(blob);
    }
    let message_type = parse_message_type(b.get("message_type"))?;
    if message_type == 0 {
        let channel_type: Option<String> =
            sqlx::query_scalar("SELECT channel_type FROM inboxes WHERE id = $1")
                .bind(c.inbox_id)
                .fetch_optional(&st.db)
                .await?;
        if channel_type.as_deref() != Some("Channel::Api") {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "message_type \"incoming\" is only allowed in API inboxes.".into(),
            ));
        }
    }
    let content_type = b["content_type"]
        .as_str()
        .and_then(|s| idx(&CONTENT_TYPES, s))
        .unwrap_or(0);
    let mut attrs = b
        .get("content_attributes")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or(json!({}));
    // API channels pass the external id so later replies can reference it (Chatwoot permits source_id here).
    // Client-sent carrier keys are dropped first, so only the top-level source_id is honored.
    if let Some(o) = attrs.as_object_mut() {
        o.remove(SOURCE_ID_KEY);
        o.remove(EXTRA_ADDITIONAL_ATTRS_KEY);
        o.remove(ATTACHMENTS_KEY);
    }
    if let Some(sid) = b["source_id"].as_str().filter(|s| !s.is_empty()) {
        attrs[SOURCE_ID_KEY] = json!(sid);
    }
    let private = b["private"].as_bool().unwrap_or(false);
    // Chatwoot keeps `template_params` in additional_attributes; the WhatsApp sender reads it there.
    if message_type == 1
        && let Some(Value::Object(template)) = template_attrs(&b)?
        && let Some(o) = attrs.as_object_mut()
    {
        o.extend(template);
    }
    if Some(content_type) == idx(&CONTENT_TYPES, "input_select") {
        validate_select_items(&attrs)?;
    }
    let sender = if message_type == 0 {
        c.contact_id.map(|id| ("Contact", id))
    } else {
        Some(("User", user.id))
    };
    let mut data = insert_message(
        &st,
        &c,
        sender,
        content,
        message_type,
        private,
        content_type,
        attrs,
        b["echo_id"].as_str(),
    )
    .await?;
    if !validated_blobs.is_empty()
        && let Some(msg_id) = data["id"].as_i64()
    {
        for (blob_id, fname, ct) in &validated_blobs {
            crate::storage::attach_existing_blob_to_message(
                &st.db, account_id, msg_id, *blob_id, fname, ct,
            )
            .await?;
        }
        data["attachments"] = json!(crate::storage::attachments_json(&st.db, msg_id).await);
    }
    Ok(Json(data))
}

fn resolved_in_reply_to(
    is_incoming: bool,
    found: Option<(i64, Option<String>)>,
    incoming_ext: Option<String>,
) -> (Option<i64>, Option<String>) {
    let reply_id = found.as_ref().map(|(id, _)| *id);
    // Chatwoot #16851: incoming messages keep the provider's external id when the quoted message
    // lives in another conversation; outgoing messages drop it so senders do not forward stale context.
    let reply_ext = if is_incoming {
        found.and_then(|(_, sid)| sid).or(incoming_ext)
    } else {
        found.and_then(|(_, sid)| sid)
    };
    (reply_id, reply_ext)
}

/// Chatwoot #10859 & #16851 (Messages::InReplyToMessageBuilder): `in_reply_to` (message id) or
/// `in_reply_to_external_id` (source_id) is looked up in the same conversation and resolved per direction.
pub(crate) async fn resolve_in_reply_to(
    db: &Db,
    conv_id: i64,
    message_type: i32,
    attrs: &mut Value,
) -> Result<(), ApiError> {
    let id = attrs
        .get("in_reply_to")
        .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()));
    let ext = attrs
        .get("in_reply_to_external_id")
        .and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_i64().map(|n| n.to_string()))
        })
        .filter(|s| !s.is_empty());
    if id.is_none() && ext.is_none() {
        return Ok(());
    }
    let found: Option<(i64, Option<String>)> = match id {
        Some(id) => sqlx::query_as(
            "SELECT id::bigint, source_id FROM messages WHERE conversation_id = $1 AND id = $2",
        )
        .bind(conv_id)
        .bind(id),
        None => sqlx::query_as(
            "SELECT id::bigint, source_id FROM messages WHERE conversation_id = $1 AND source_id = $2 ORDER BY id LIMIT 1",
        )
        .bind(conv_id)
        .bind(ext.clone().unwrap_or_default()),
    }
    .fetch_optional(db)
    .await?;
    let (reply_id, reply_ext) = resolved_in_reply_to(message_type == 0, found, ext);
    attrs["in_reply_to"] = json!(reply_id);
    attrs["in_reply_to_external_id"] = json!(reply_ext);
    Ok(())
}

/// DELETE /conversations/{id}/messages/{message_id}: soft delete like Rails.
async fn messages_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id, message_id)): Path<(i64, i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let m: Msg = sqlx::query_as(&format!(
        "UPDATE messages AS m SET content = 'This message was deleted',
           content_attributes = (COALESCE(m.content_attributes::jsonb, '{{}}'::jsonb) || '{{\"deleted\": true}}'::jsonb)::json, updated_at = now()
         WHERE m.id = $1 AND m.conversation_id = $2 AND m.account_id = $3 RETURNING {MSG_COLS}"
    ))
    .bind(message_id)
    .bind(c.id)
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let data = msg_json(&st.db, &m, &c).await;
    emit(&st, &c, "message.updated", data.clone()).await;
    Ok(Json(data))
}

/// PATCH /conversations/{id}/messages/{message_id} {status, external_error}. Chatwoot
/// messages_controller#update: only API inboxes, transitions go through StatusUpdateService.
async fn messages_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id, message_id)): Path<(i64, i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    if !is_api_inbox(&st.db, c.inbox_id).await? {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Message status update is only allowed for API inboxes".into(),
        ));
    }
    let m = load_msg(&st.db, &c, message_id).await?;
    let status = b["status"].as_str().unwrap_or_default();
    if let Some(ext_err) = b.get("external_error").and_then(Value::as_str) {
        let trimmed = ext_err.trim();
        if trimmed.is_empty() {
            sqlx::query("DELETE FROM pulsar_message_errors WHERE message_id = $1")
                .bind(m.id)
                .execute(&st.db)
                .await?;
        } else {
            sqlx::query(
                "INSERT INTO pulsar_message_errors (message_id, external_error, updated_at)
                 VALUES ($1, $2, now())
                 ON CONFLICT (message_id) DO UPDATE SET external_error = EXCLUDED.external_error, updated_at = now()",
            )
            .bind(m.id)
            .bind(trimmed)
            .execute(&st.db)
            .await?;
        }
    }
    let Some(next) = status_transition(m.status.unwrap_or(0), status) else {
        // StatusUpdateService returns false for a backward transition; the record is returned unchanged.
        return Ok(Json(msg_json(&st.db, &m, &c).await));
    };
    let m: Msg = sqlx::query_as(&format!(
        "UPDATE messages AS m SET status = $2, updated_at = now() WHERE m.id = $1 RETURNING {MSG_COLS}"
    ))
    .bind(m.id)
    .bind(next)
    .fetch_one(&st.db)
    .await?;
    let data = msg_json(&st.db, &m, &c).await;
    emit(&st, &c, "message.updated", data.clone()).await;
    Ok(Json(data))
}

/// POST /conversations/{id}/messages/{message_id}/retry (messages_controller#retry). A failed outgoing
/// message is reset to sent and re-emitted as message.created so the channel listeners send it again.
async fn messages_retry(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id, message_id)): Path<(i64, i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let m = load_msg(&st.db, &c, message_id).await?;
    // Chatwoot clears source_id on retry for channels other than API and web widget. Those two keep it.
    let keep_source = is_api_or_widget(&st.db, c.inbox_id).await?;
    let claimed: Option<Msg> = sqlx::query_as(&format!(
        "UPDATE messages AS m SET status = 0, source_id = CASE WHEN $2 THEN m.source_id ELSE NULL END,
            content_attributes = (content_attributes::jsonb - 'external_error')::json, updated_at = now()
         WHERE m.id = $1 AND m.account_id = $3 AND m.status = 3 AND m.message_type = 1 RETURNING {MSG_COLS}"
    ))
    .bind(m.id)
    .bind(keep_source)
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    let Some(m) = claimed else {
        return Ok(Json(msg_json(&st.db, &m, &c).await));
    };
    let data = msg_json(&st.db, &m, &c).await;
    emit(&st, &c, "message.created", data.clone()).await;
    Ok(Json(data))
}

/// POST /conversations/{id}/messages/{message_id}/translate. Needs a Google Translate hook that Pulsar
async fn translate_one_message(
    db: &Db,
    account_id: i64,
    conv_id: i64,
    msg_id: i64,
    content: &str,
    content_attrs: &Value,
    target_language: &str,
) -> Result<String, ApiError> {
    if let Some(existing) = content_attrs
        .get("translations")
        .and_then(|t| t.get(target_language))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Ok(existing.to_string());
    }
    let acct_settings: Value =
        sqlx::query_scalar("SELECT COALESCE(settings, '{}'::jsonb) FROM accounts WHERE id = $1")
            .bind(account_id as i32)
            .fetch_optional(db)
            .await?
            .unwrap_or_else(|| json!({}));
    let provider = acct_settings
        .get("translation_provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let use_captain = provider == Some("captain")
        || (acct_settings.get("auto_translate").and_then(Value::as_bool) == Some(true)
            && provider != Some("google_translate"));
    if use_captain
        && let Some(translated) = crate::captain::captain_translate_message(
            db,
            account_id,
            conv_id,
            msg_id,
            content,
            target_language,
        )
        .await?
    {
        sqlx::query(
            "UPDATE messages
             SET content_attributes = (COALESCE(content_attributes, '{}'::json)::jsonb || jsonb_build_object('translation_provider', 'captain', 'translations', COALESCE(content_attributes::jsonb->'translations', '{}'::jsonb) || jsonb_build_object($2::text, $3::text)))::json,
                 updated_at = now()
             WHERE id = $1 AND account_id = $4",
        )
        .bind(msg_id)
        .bind(target_language)
        .bind(&translated)
        .bind(account_id as i32)
        .execute(db)
        .await?;
        return Ok(translated);
    }
    let settings: Option<Value> = sqlx::query_scalar(
        "SELECT COALESCE(settings, '{}'::jsonb) FROM integrations_hooks
         WHERE account_id = $1 AND app_id = 'google_translate' AND status = 1
         ORDER BY id LIMIT 1",
    )
    .bind(account_id as i32)
    .fetch_optional(db)
    .await?;
    let Some(settings) = settings else {
        return Err(ApiError::bad("translation not configured"));
    };
    let api_url = std::env::var("GOOGLE_TRANSLATE_API_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://translation.googleapis.com/language/translate/v2".into());
    let body = serde_json::to_vec(&json!({
        "q": content,
        "target": target_language,
        "format": "text",
        "project_id": settings["project_id"],
    }))
    .map_err(|e| ApiError::bad(e.to_string()))?;
    let mut req = reqwest::Client::new()
        .post(&api_url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body);
    if let Some(key) = settings["api_key"].as_str().filter(|s| !s.is_empty()) {
        req = req.query(&[("key", key)]);
    }
    let resp = req
        .send()
        .await
        .map_err(|e| ApiError::bad(format!("Translation failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::bad("Translation provider failed"));
    }
    let res_val: Value =
        serde_json::from_slice(&resp.bytes().await.unwrap_or_default()).unwrap_or(Value::Null);
    let translated = res_val["data"]["translations"][0]["translatedText"]
        .as_str()
        .or_else(|| res_val["translatedText"].as_str())
        .unwrap_or(content)
        .to_string();

    sqlx::query(
        "UPDATE messages
         SET content_attributes = (COALESCE(content_attributes, '{}'::json)::jsonb || jsonb_build_object('translation_provider', 'google_translate', 'translations', COALESCE(content_attributes::jsonb->'translations', '{}'::jsonb) || jsonb_build_object($2::text, $3::text)))::json,
             updated_at = now()
         WHERE id = $1 AND account_id = $4",
    )
    .bind(msg_id)
    .bind(target_language)
    .bind(&translated)
    .bind(account_id as i32)
    .execute(db)
    .await?;
    Ok(translated)
}

/// POST /conversations/{id}/messages/{message_id}/translate (google_translate).
async fn messages_translate(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id, message_id)): Path<(i64, i64, i64)>,
    body: Option<Json<Value>>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let m = load_msg(&st.db, &c, message_id).await?;
    let target = body
        .as_ref()
        .and_then(|Json(v)| v["target_language"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en");
    let attrs = m.content_attributes.clone().unwrap_or(json!({}));
    let text = m.content.as_deref().unwrap_or("");
    let content =
        translate_one_message(&st.db, account_id, c.id, m.id, text, &attrs, target).await?;
    Ok(Json(json!({ "content": content })))
}

/// Skip Google Translate language detection when Captain auto-translate owns it (#16982).
pub(crate) fn should_skip_google_language_detection(
    account_settings: &Value,
    conv_additional_attrs: &Value,
) -> bool {
    let acct_enabled = account_settings
        .get("auto_translate")
        .and_then(Value::as_bool)
        == Some(true);
    let conv_disabled = conv_additional_attrs
        .get("auto_translate_disabled")
        .and_then(Value::as_bool)
        == Some(true);
    let provider = account_settings
        .get("translation_provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("captain");
    acct_enabled && !conv_disabled && provider == "captain"
}

/// POST /conversations/{id}/messages/auto_translate
async fn messages_auto_translate(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    if body.get("detect_language").and_then(Value::as_bool) == Some(true) {
        let acct_settings: Value = sqlx::query_scalar(
            "SELECT COALESCE(settings, '{}'::jsonb) FROM accounts WHERE id = $1",
        )
        .bind(account_id as i32)
        .fetch_optional(&st.db)
        .await?
        .unwrap_or_else(|| json!({}));
        let conv_attrs = c.additional_attributes.clone().unwrap_or_else(|| json!({}));
        if should_skip_google_language_detection(&acct_settings, &conv_attrs) {
            tracing::info!(
                conversation_id = c.id,
                "[AutoTranslate] Skipping Google language detection: Captain detects it"
            );
            return Ok((
                StatusCode::ACCEPTED,
                Json(json!({ "translations": {}, "skipped": true })),
            ));
        }
    }
    let target = body["target_language"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("en");
    let ids: Vec<i64> = body["message_ids"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
        .unwrap_or_default();
    if ids.is_empty() {
        return Err(ApiError::bad("message_ids is required"));
    }
    let mut out = serde_json::Map::new();
    for mid in ids {
        let m = load_msg(&st.db, &c, mid).await?;
        let attrs = m.content_attributes.clone().unwrap_or(json!({}));
        let text = m.content.as_deref().unwrap_or("");
        let tr =
            translate_one_message(&st.db, account_id, c.id, m.id, text, &attrs, target).await?;
        out.insert(mid.to_string(), json!(tr));
    }
    Ok((StatusCode::ACCEPTED, Json(json!({ "translations": out }))))
}

/// GET /conversations/{id}/contact_info_request (contact_info_requests_controller#show).
async fn contact_info_request_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let channel: Option<String> =
        sqlx::query_scalar("SELECT channel_type FROM inboxes WHERE id = $1")
            .bind(c.inbox_id)
            .fetch_optional(&st.db)
            .await?
            .flatten();
    if channel.as_deref() != Some("Channel::Whatsapp") {
        return Ok(Json(
            json!({ "available": false, "reason": "unsupported_provider" }),
        ));
    }
    let window_ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = $1 AND account_id = $2 AND message_type = 0 AND created_at > now() - interval '24 hours')",
    )
    .bind(c.id as i32)
    .bind(c.account_id as i32)
    .fetch_one(&st.db)
    .await?;
    if !window_ok {
        return Ok(Json(
            json!({ "available": false, "reason": "outside_messaging_window" }),
        ));
    }
    Ok(Json(json!({ "available": true })))
}

/// GET /conversations/{id}/reporting_events
async fn conversation_reporting_events(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let rows: Vec<(i64, Option<String>, Option<f64>, Option<f64>, Option<NaiveDateTime>, Option<NaiveDateTime>, Option<i32>, Option<i32>, Option<i32>, Option<i32>, NaiveDateTime, NaiveDateTime)> = sqlx::query_as(
        "SELECT id, name, value, value_in_business_hours, event_start_time, event_end_time,
                account_id, inbox_id, user_id, conversation_id, created_at, updated_at
         FROM reporting_events WHERE account_id = $1 AND conversation_id = $2 ORDER BY created_at DESC",
    )
    .bind(account_id as i32)
    .bind(c.id as i32)
    .fetch_all(&st.db)
    .await?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0, "name": r.1, "value": r.2, "value_in_business_hours": r.3,
                "event_start_time": r.4, "event_end_time": r.5, "account_id": r.6,
                "inbox_id": r.7, "user_id": r.8, "conversation_id": r.9,
                "created_at": r.10, "updated_at": r.11,
            })
        })
        .collect();
    Ok(Json(Value::Array(out)))
}

/// POST /conversations/{id}/request_contact_info (contact_info_requests_controller#create). WhatsApp
/// Cloud only; any other channel is refused with the eligibility reason Chatwoot reports.
async fn request_contact_info(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let channel: Option<String> =
        sqlx::query_scalar("SELECT channel_type FROM inboxes WHERE id = $1")
            .bind(c.inbox_id)
            .fetch_optional(&st.db)
            .await?
            .flatten();
    if channel.as_deref() != Some("Channel::Whatsapp") {
        return Err(ApiError::bad("unsupported_provider"));
    }
    Err(ApiError::bad("outside_messaging_window"))
}

async fn is_api_inbox(db: &Db, inbox_id: i64) -> Result<bool, ApiError> {
    let ch: Option<String> = sqlx::query_scalar("SELECT channel_type FROM inboxes WHERE id = $1")
        .bind(inbox_id)
        .fetch_optional(db)
        .await?
        .flatten();
    Ok(ch.as_deref() == Some("Channel::Api"))
}

async fn is_api_or_widget(db: &Db, inbox_id: i64) -> Result<bool, ApiError> {
    let ch: Option<String> = sqlx::query_scalar("SELECT channel_type FROM inboxes WHERE id = $1")
        .bind(inbox_id)
        .fetch_optional(db)
        .await?
        .flatten();
    Ok(matches!(
        ch.as_deref(),
        Some("Channel::Api" | "Channel::WebWidget")
    ))
}

async fn load_msg(db: &Db, c: &Conv, message_id: i64) -> Result<Msg, ApiError> {
    sqlx::query_as(&format!("SELECT {MSG_COLS} FROM messages m WHERE m.id = $1 AND m.conversation_id = $2 AND m.account_id = $3"))
        .bind(message_id)
        .bind(c.id)
        .bind(c.account_id)
        .fetch_optional(db)
        .await?
        .ok_or_else(ApiError::not_found)
}

/// Message::statuses priority: sent=0 < delivered=1 < read=2 < failed=3. `failed` may move anywhere and
/// anything may leave `failed`; otherwise only forward moves. Returns the new status code when allowed.
fn status_transition(current: i32, next: &str) -> Option<i32> {
    let to = MSG_STATUSES.iter().position(|s| *s == next)? as i32;
    let ok = next == "failed" || current == 3 || to >= current;
    ok.then_some(to)
}

// ---------- draft_messages ----------

/// GET /api/v1/accounts/{account_id}/conversations/{id}/draft_messages
async fn draft_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let row: Option<String> =
        sqlx::query_scalar("SELECT message FROM pulsar_draft_messages WHERE conversation_id = $1")
            .bind(c.id)
            .fetch_optional(&st.db)
            .await?;
    match row {
        Some(message) => Ok(Json(json!({ "has_draft": true, "message": message }))),
        None => Ok(Json(json!({ "has_draft": false }))),
    }
}

/// PUT/PATCH /api/v1/accounts/{account_id}/conversations/{id}/draft_messages
async fn draft_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    body: Option<Json<Value>>,
) -> Result<axum::http::StatusCode, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    let msg = body
        .as_ref()
        .and_then(|b| {
            b.0.get("draft_message")
                .and_then(|d| d.get("message"))
                .and_then(|v| v.as_str())
        })
        .unwrap_or("");
    sqlx::query(
        "INSERT INTO pulsar_draft_messages (conversation_id, message, updated_at)
         VALUES ($1, $2, now())
         ON CONFLICT (conversation_id) DO UPDATE SET message = EXCLUDED.message, updated_at = now()",
    )
    .bind(c.id)
    .bind(msg)
    .execute(&st.db)
    .await?;
    Ok(axum::http::StatusCode::OK)
}

/// DELETE /api/v1/accounts/{account_id}/conversations/{id}/draft_messages
async fn draft_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> Result<axum::http::StatusCode, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, id).await?;
    sqlx::query("DELETE FROM pulsar_draft_messages WHERE conversation_id = $1")
        .bind(c.id)
        .execute(&st.db)
        .await?;
    Ok(axum::http::StatusCode::OK)
}

// ---------- unread_counts ----------

/// GET /api/v1/accounts/{account_id}/conversations/unread_counts
async fn unread_counts_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let (flags, flags_ext): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(feature_flags, 0)::bigint, COALESCE(feature_flags_ext_1, 0)::bigint FROM accounts WHERE id = $1",
    )
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    let features = crate::auth::enabled_features(flags, flags_ext);
    if !features.contains_key("conversation_unread_counts") {
        return Err(ApiError(
            axum::http::StatusCode::FORBIDDEN,
            "Unread counts feature is not enabled for this account".into(),
        ));
    }

    let mut scope_parts = vec!["c.account_id = $1 AND $2::bigint IS NOT NULL".to_string()];
    if !au.is_admin() {
        scope_parts.push(
            "c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = $2)".to_string(),
        );
    }
    if au.custom_perms.is_some() && !au.is_admin() {
        scope_parts.push(au.custom_scope_sql("$2"));
    }
    let scope_sql = scope_parts.join(" AND ");

    // Base unread condition: open conversation (status=0) with at least one incoming message (message_type=0)
    // created after agent_last_seen_at (or agent_last_seen_at IS NULL).
    let unread_cond = format!(
        "{scope_sql} AND c.status = 0 AND EXISTS (
            SELECT 1 FROM messages m
            WHERE m.conversation_id = c.id AND m.account_id = c.account_id
              AND m.message_type = 0
              AND (c.agent_last_seen_at IS NULL OR m.created_at > c.agent_last_seen_at)
        )"
    );

    let inbox_rows: Vec<(i64, i64)> = sqlx::query_as(&format!(
        "SELECT c.inbox_id::bigint, COUNT(DISTINCT c.id)::bigint
         FROM conversations c
         WHERE {unread_cond}
         GROUP BY c.inbox_id"
    ))
    .bind(account_id)
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;

    let mut all_count: i64 = 0;
    let mut inboxes_map = serde_json::Map::new();
    for (inbox_id, cnt) in inbox_rows {
        all_count += cnt;
        if cnt > 0 {
            inboxes_map.insert(inbox_id.to_string(), json!(cnt));
        }
    }

    let label_rows: Vec<(i64, i64)> = sqlx::query_as(&format!(
        "SELECT l.id::bigint, COUNT(DISTINCT c.id)::bigint
         FROM conversations c
         JOIN taggings tg ON tg.taggable_type = 'Conversation' AND tg.taggable_id = c.id AND tg.context = 'labels'
         JOIN tags t ON t.id = tg.tag_id
         JOIN labels l ON l.account_id = c.account_id AND l.title = t.name AND l.show_on_sidebar = true
         WHERE {unread_cond}
         GROUP BY l.id"
    ))
    .bind(account_id)
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;

    let mut labels_map = serde_json::Map::new();
    for (lid, cnt) in label_rows {
        if cnt > 0 {
            labels_map.insert(lid.to_string(), json!(cnt));
        }
    }

    let team_filter = if au.is_admin() {
        ""
    } else {
        "AND c.team_id IN (SELECT team_id FROM team_members WHERE user_id = $2)"
    };
    let team_rows: Vec<(i64, i64)> = sqlx::query_as(&format!(
        "SELECT c.team_id::bigint, COUNT(DISTINCT c.id)::bigint
         FROM conversations c
         WHERE {unread_cond} AND c.team_id IS NOT NULL {team_filter}
         GROUP BY c.team_id"
    ))
    .bind(account_id)
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;

    let mut teams_map = serde_json::Map::new();
    for (tid, cnt) in team_rows {
        if cnt > 0 {
            teams_map.insert(tid.to_string(), json!(cnt));
        }
    }

    Ok(Json(json!({
        "payload": {
            "all_count": all_count,
            "inboxes": inboxes_map,
            "labels": labels_map,
            "teams": teams_map,
        }
    })))
}

// ---------- bulk_actions ----------

/// POST /api/v1/accounts/{account_id}/bulk_actions
async fn bulk_actions_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<axum::http::StatusCode, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let kind = body["type"].as_str().unwrap_or("");

    if kind.eq_ignore_ascii_case("Conversation") {
        let fields = body.get("fields").and_then(|v| v.as_object());

        // Validate assignee_id if present and not null
        let assignee_opt: Option<Option<i64>> = match fields.and_then(|f| f.get("assignee_id")) {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let id = num(v).ok_or_else(|| ApiError::bad("Invalid assignee_id"))?;
                if id == 0 {
                    Some(None)
                } else {
                    let exists: Option<i32> = sqlx::query_scalar(
                        "SELECT 1 FROM account_users WHERE account_id = $1 AND user_id = $2",
                    )
                    .bind(account_id)
                    .bind(id)
                    .fetch_optional(&st.db)
                    .await?;
                    if exists.is_none() {
                        return Err(ApiError::bad("Invalid assignee_id"));
                    }
                    Some(Some(id))
                }
            }
        };

        // Validate team_id if present and not null
        let team_opt: Option<Option<i64>> = match fields.and_then(|f| f.get("team_id")) {
            None => None,
            Some(Value::Null) => Some(None),
            Some(v) => {
                let id = num(v).ok_or_else(|| ApiError::bad("Invalid team_id"))?;
                if id == 0 {
                    Some(None)
                } else {
                    let exists: Option<i32> =
                        sqlx::query_scalar("SELECT 1 FROM teams WHERE account_id = $1 AND id = $2")
                            .bind(account_id)
                            .bind(id)
                            .fetch_optional(&st.db)
                            .await?;
                    if exists.is_none() {
                        return Err(ApiError::bad("Invalid team_id"));
                    }
                    Some(Some(id))
                }
            }
        };

        // Status if present and not null
        let status_opt: Option<i32> = match fields
            .and_then(|f| f.get("status"))
            .and_then(|v| v.as_str())
        {
            None => None,
            Some(s) => Some(idx(&STATUSES, s).ok_or_else(|| ApiError::bad("Invalid status"))?),
        };

        let snoozed_until = if status_opt == Some(3) {
            body.get("snoozed_until")
                .and_then(num)
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                .map(|t| t.naive_utc())
        } else {
            None
        };

        let ids: Vec<i64> = body["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(num)
            .collect();

        let add_labels = body
            .get("labels")
            .and_then(|l| l.get("add"))
            .map(parse_labels)
            .unwrap_or_default();
        let remove_labels = body
            .get("labels")
            .and_then(|l| l.get("remove"))
            .map(parse_labels)
            .unwrap_or_default();

        for display_id in ids {
            let Ok(c) = load(&st.db, &au, display_id).await else {
                continue;
            };

            if !add_labels.is_empty() || !remove_labels.is_empty() {
                let (_, added, removed) =
                    patch_labels(&st.db, c.id, &add_labels, &remove_labels).await?;
                if !added.is_empty() {
                    activity(&st, &c, format!("{} added {}", user.name, added.join(", "))).await?;
                }
                if !removed.is_empty() {
                    activity(
                        &st,
                        &c,
                        format!("{} removed {}", user.name, removed.join(", ")),
                    )
                    .await?;
                }
                emit_conv(&st, c.id, "conversation.updated").await?;
            }

            if let Some(new_assignee) = assignee_opt {
                sqlx::query(
                    "UPDATE conversations SET assignee_id = $1, updated_at = now() WHERE id = $2 AND account_id = $3",
                )
                .bind(new_assignee.map(|a| a as i32))
                .bind(c.id)
                .bind(account_id)
                .execute(&st.db)
                .await?;
                if new_assignee != c.assignee_id {
                    let text = match new_assignee {
                        Some(a) if a == user.id => {
                            format!("{} self-assigned this conversation", user.name)
                        }
                        Some(a) => {
                            let agent = user_json(&st.db, account_id, a).await;
                            format!(
                                "Assigned to {} by {}",
                                agent["available_name"].as_str().unwrap_or_default(),
                                user.name
                            )
                        }
                        None => format!("Conversation unassigned by {}", user.name),
                    };
                    activity(&st, &c, text).await?;
                }
                emit_conv_changed(
                    &st,
                    c.id,
                    "assignee.changed",
                    Some(json!({ "actor_id": user.id, "previous_assignee_id": c.assignee_id, "assigned_user_id": new_assignee })),
                )
                .await?;
            }

            if let Some(new_team) = team_opt {
                sqlx::query(
                    "UPDATE conversations SET team_id = $1, updated_at = now() WHERE id = $2 AND account_id = $3",
                )
                .bind(new_team)
                .bind(c.id)
                .bind(account_id)
                .execute(&st.db)
                .await?;
                if new_team != c.team_id {
                    let text = match new_team {
                        Some(_) => {
                            let team = team_json(&st.db, new_team).await;
                            format!(
                                "Assigned to {} by {}",
                                team["name"].as_str().unwrap_or_default(),
                                user.name
                            )
                        }
                        None => {
                            let old = team_json(&st.db, c.team_id).await;
                            format!(
                                "Unassigned from {} by {}",
                                old["name"].as_str().unwrap_or_default(),
                                user.name
                            )
                        }
                    };
                    activity(&st, &c, text).await?;
                }
                emit_conv(&st, c.id, "team.changed").await?;
            }

            if let Some(new_status) = status_opt {
                let sn = if new_status == 3 { snoozed_until } else { None };
                sqlx::query(
                    "UPDATE conversations SET status = $1, snoozed_until = $2, status_changed_at = now(), updated_at = now() WHERE id = $3 AND account_id = $4",
                )
                .bind(new_status)
                .bind(sn)
                .bind(c.id)
                .bind(account_id)
                .execute(&st.db)
                .await?;
                if new_status != c.status {
                    let text = match new_status {
                        1 => format!("Conversation was marked resolved by {}", user.name),
                        2 => format!("Conversation was marked as pending by {}", user.name),
                        3 => format!("Conversation was snoozed by {}", user.name),
                        _ => format!("Conversation was reopened by {}", user.name),
                    };
                    activity(&st, &c, text).await?;
                }
                let changed = (new_status != c.status).then(|| {
                    json!({ "status": { "previous_value": c.status, "current_value": new_status } })
                });
                emit_conv_changed(&st, c.id, "conversation.status_changed", changed).await?;
            }
        }

        return Ok(axum::http::StatusCode::OK);
    }

    if kind.eq_ignore_ascii_case("Contact") {
        let action_name = body["action_name"].as_str().unwrap_or("");
        if action_name == "delete" {
            au.require_admin()?;
        }

        let ids: Vec<i64> = body["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(num)
            .collect();

        if action_name == "delete" {
            for cid in ids {
                let exists: Option<i64> = sqlx::query_scalar(
                    "SELECT id::bigint FROM contacts WHERE account_id = $1 AND id = $2",
                )
                .bind(account_id)
                .bind(cid)
                .fetch_optional(&st.db)
                .await?;
                if exists.is_none() {
                    continue;
                }
                sqlx::query("DELETE FROM contact_inboxes WHERE contact_id = $1 AND EXISTS (SELECT 1 FROM contacts WHERE id = $1 AND account_id = $2)")
                    .bind(cid)
                    .bind(account_id)
                    .execute(&st.db)
                    .await?;
                sqlx::query("DELETE FROM notes WHERE account_id = $1 AND contact_id = $2")
                    .bind(account_id)
                    .bind(cid)
                    .execute(&st.db)
                    .await?;
                sqlx::query("DELETE FROM taggings WHERE taggable_type = 'Contact' AND taggable_id = $1 AND EXISTS (SELECT 1 FROM contacts WHERE id = $1 AND account_id = $2)")
                    .bind(cid)
                    .bind(account_id)
                    .execute(&st.db)
                    .await?;
                sqlx::query("DELETE FROM contacts WHERE account_id = $1 AND id = $2")
                    .bind(account_id)
                    .bind(cid)
                    .execute(&st.db)
                    .await?;
            }
            return Ok(axum::http::StatusCode::OK);
        }

        let add_labels = body
            .get("labels")
            .and_then(|l| l.get("add"))
            .map(parse_labels)
            .unwrap_or_default();
        let remove_labels = body
            .get("labels")
            .and_then(|l| l.get("remove"))
            .map(parse_labels)
            .unwrap_or_default();

        if !add_labels.is_empty() || !remove_labels.is_empty() {
            for cid in ids {
                let exists: Option<i64> = sqlx::query_scalar(
                    "SELECT id::bigint FROM contacts WHERE account_id = $1 AND id = $2",
                )
                .bind(account_id)
                .bind(cid)
                .fetch_optional(&st.db)
                .await?;
                if exists.is_none() {
                    continue;
                }
                for l in &add_labels {
                    let tag_id: i32 = sqlx::query_scalar(
                        "INSERT INTO tags (name, taggings_count) VALUES ($1, 0)
                         ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name RETURNING id",
                    )
                    .bind(l)
                    .fetch_one(&st.db)
                    .await?;
                    sqlx::query(
                        "INSERT INTO taggings (tag_id, taggable_type, taggable_id, context, created_at)
                         SELECT $1, 'Contact', $2, 'labels', now()
                         WHERE NOT EXISTS (
                             SELECT 1 FROM taggings WHERE tag_id = $1 AND taggable_type = 'Contact' AND taggable_id = $2 AND context = 'labels'
                         )",
                    )
                    .bind(tag_id)
                    .bind(cid as i32)
                    .execute(&st.db)
                    .await?;
                }
                if !remove_labels.is_empty() {
                    sqlx::query(
                        "DELETE FROM taggings tg USING tags t
                         WHERE tg.tag_id = t.id AND tg.taggable_type = 'Contact'
                           AND tg.taggable_id = $1 AND tg.context = 'labels' AND t.name = ANY($2)",
                    )
                    .bind(cid as i32)
                    .bind(&remove_labels)
                    .execute(&st.db)
                    .await?;
                }
            }
        }

        return Ok(axum::http::StatusCode::OK);
    }

    Err(ApiError::bad("Invalid type"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conversation_filter_rejects_malformed_condition_keys() {
        let valid =
            json!({"attribute_key":"status", "filter_operator":"equal_to", "values":["open"]});
        assert!(validate_filter_conditions(&[valid.clone()]).is_ok());
        for key in [
            "attribute_key",
            "filter_operator",
            "custom_attribute_type",
            "query_operator",
        ] {
            let mut condition = valid.clone();
            condition[key] = json!([]);
            assert!(validate_filter_conditions(&[condition]).is_err(), "{key}");
        }
        let mut last = valid;
        last["query_operator"] = json!("AND");
        assert!(validate_filter_conditions(&[last]).is_err());
    }

    #[test]
    fn filter_parsing() {
        let q = vec![
            ("status".into(), "resolved".into()),
            ("assignee_type".into(), "me".into()),
            ("labels[]".into(), "vip".into()),
            ("sort_by".into(), "x; DROP TABLE users".into()),
            ("conversation_type".into(), "evil".into()),
        ];
        let f = parse_filter(&q);
        assert_eq!(f.status_i, 1);
        assert_eq!(f.assignee, "c.assignee_id = $8");
        assert_eq!(f.labels, Some(vec!["vip".to_string()]));
        assert_eq!(f.sort, "c.last_activity_at DESC, c.id DESC");
        assert_eq!(f.conv_type, None);
        let q = vec![("sort_by".to_string(), "last_message_at_desc".to_string())];
        assert_eq!(parse_filter(&q).sort, LAST_MESSAGE_DESC);
    }

    #[test]
    fn parse_message_type_names_and_legacy_numbers() {
        assert_eq!(parse_message_type(None).unwrap(), 1);
        assert_eq!(parse_message_type(Some(&Value::Null)).unwrap(), 1);
        assert_eq!(parse_message_type(Some(&json!("incoming"))).unwrap(), 0);
        assert_eq!(parse_message_type(Some(&json!("outgoing"))).unwrap(), 1);
        assert_eq!(parse_message_type(Some(&json!("activity"))).unwrap(), 2);
        assert_eq!(parse_message_type(Some(&json!("template"))).unwrap(), 3);
        for (value, expected) in [
            (json!(0), 0),
            (json!("0"), 0),
            (json!(1), 1),
            (json!("1"), 1),
        ] {
            assert_eq!(parse_message_type(Some(&value)).unwrap(), expected);
        }
        assert_eq!(
            parse_message_type(Some(&json!(2))).unwrap_err().1,
            "Invalid message_type \"2\". Use one of: outgoing, incoming."
        );
        assert!(parse_message_type(Some(&json!("2"))).is_err());
        assert!(parse_message_type(Some(&json!(3))).is_err());
        assert!(parse_message_type(Some(&json!("unknown"))).is_err());
        assert!(parse_message_type(Some(&json!(true))).is_err());
    }

    #[test]
    fn in_reply_to_external_id_incoming_vs_outgoing() {
        assert_eq!(
            resolved_in_reply_to(true, None, Some("wamid.OLD".into())),
            (None, Some("wamid.OLD".into()))
        );
        assert_eq!(
            resolved_in_reply_to(false, None, Some("wamid.OLD".into())),
            (None, None)
        );
        assert_eq!(
            resolved_in_reply_to(
                true,
                Some((42, Some("wamid.SAME".into()))),
                Some("wamid.SAME".into())
            ),
            (Some(42), Some("wamid.SAME".into()))
        );
        assert_eq!(
            resolved_in_reply_to(false, Some((42, Some("wamid.SAME".into()))), None),
            (Some(42), Some("wamid.SAME".into()))
        );
    }
}

/// Label patch for widget labels (widget/labels_controller). Same write path as the agent label routes.
pub(crate) async fn patch_labels_pub(
    db: &Db,
    conv_id: i64,
    add: &[String],
    remove: &[String],
) -> Result<(), ApiError> {
    patch_labels(db, conv_id, add, remove).await.map(|_| ())
}

#[derive(Deserialize, Default)]
struct CampaignHistoryQuery {
    before: Option<i64>,
}

async fn conversation_campaign_history(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, display_id)): Path<(i64, i64)>,
    Query(q): Query<CampaignHistoryQuery>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let c = load(&st.db, &au, display_id).await?;

    let rows = sqlx::query(
        "SELECT cr.id, cr.message_content, cr.source_id, cr.status,
                EXTRACT(EPOCH FROM cr.sent_at)::bigint AS sent_at,
                EXTRACT(EPOCH FROM cr.delivered_at)::bigint AS delivered_at,
                EXTRACT(EPOCH FROM cr.read_at)::bigint AS read_at,
                EXTRACT(EPOCH FROM cr.failed_at)::bigint AS failed_at,
                cp.display_id::bigint AS campaign_display_id, cp.title AS campaign_title
         FROM campaign_recipients cr
         JOIN campaigns cp ON cp.id = cr.campaign_id
         WHERE cr.account_id = $1 AND cr.contact_id = $2 AND cr.inbox_id = $3 AND cr.sent_at IS NOT NULL
           AND ($4::bigint IS NULL OR cr.id < $4)
         ORDER BY cr.sent_at DESC, cr.id DESC
         LIMIT 26",
    )
    .bind(account_id)
    .bind(c.contact_id)
    .bind(c.inbox_id)
    .bind(q.before)
    .fetch_all(&st.db)
    .await?;

    let has_more = rows.len() > 25;
    let payload: Vec<Value> = rows
        .into_iter()
        .take(25)
        .filter_map(|r| {
            let status_int: i32 = r.try_get("status").ok()?;
            let status = match status_int {
                2 => "sent",
                3 => "delivered",
                4 => "read",
                5 => "failed",
                _ => "pending",
            };
            Some(json!({
                "id": r.try_get::<i64, _>("id").ok()?,
                "campaign": {
                    "id": r.try_get::<i64, _>("campaign_display_id").ok()?,
                    "title": r.try_get::<String, _>("campaign_title").ok()?,
                },
                "message_content": r.try_get::<Option<String>, _>("message_content").ok()?,
                "source_id": r.try_get::<Option<String>, _>("source_id").ok()?,
                "status": status,
                "sent_at": r.try_get::<Option<i64>, _>("sent_at").ok()?,
                "delivered_at": r.try_get::<Option<i64>, _>("delivered_at").ok()?,
                "read_at": r.try_get::<Option<i64>, _>("read_at").ok()?,
                "failed_at": r.try_get::<Option<i64>, _>("failed_at").ok()?,
            }))
        })
        .collect();

    let next_before = if has_more {
        payload.last().and_then(|v| v["id"].as_i64())
    } else {
        None
    };

    let first_message_id: Option<i64> = sqlx::query_scalar(
        "SELECT MIN(id)::bigint FROM messages WHERE conversation_id = $1 AND account_id = $2",
    )
    .bind(c.id)
    .bind(account_id)
    .fetch_optional(&st.db)
    .await
    .ok()
    .flatten();

    Ok(Json(json!({
        "payload": payload,
        "meta": {
            "next_before": next_before,
            "first_message_id": first_message_id,
        }
    })))
}

#[cfg(test)]
mod google_translate_guard_tests {
    use super::should_skip_google_language_detection;
    use serde_json::json;

    #[test]
    fn skips_google_detection_only_when_captain_auto_translate_is_active() {
        assert!(should_skip_google_language_detection(
            &json!({ "auto_translate": true, "translation_provider": "captain" }),
            &json!({})
        ));
        assert!(should_skip_google_language_detection(
            &json!({ "auto_translate": true }),
            &json!({})
        ));
        assert!(!should_skip_google_language_detection(
            &json!({ "auto_translate": true, "translation_provider": "google_translate" }),
            &json!({})
        ));
        assert!(!should_skip_google_language_detection(
            &json!({ "auto_translate": true, "translation_provider": "captain" }),
            &json!({ "auto_translate_disabled": true })
        ));
        assert!(!should_skip_google_language_detection(
            &json!({ "auto_translate": false, "translation_provider": "captain" }),
            &json!({})
        ));
    }
}

#[cfg(test)]
mod reply_window_tests {
    use super::*;

    fn at(h: i64) -> NaiveDateTime {
        chrono::DateTime::from_timestamp(1_800_000_000 + h * 3600, 0)
            .unwrap()
            .naive_utc()
    }

    #[test]
    fn channels_without_window_can_always_reply() {
        assert_eq!(reply_window(None, at(0)), (true, None));
    }

    #[test]
    fn window_is_open_for_24_hours_after_the_last_customer_message() {
        let (open, ends) = reply_window(Some(Some(at(0))), at(23));
        assert!(open);
        assert_eq!(ends, Some(at(24).and_utc().timestamp()));
        assert!(!reply_window(Some(Some(at(0))), at(25)).0);
    }

    #[test]
    fn customer_never_wrote_means_template_only() {
        assert_eq!(reply_window(Some(None), at(0)), (false, None));
    }

    #[test]
    fn template_params_are_carried_and_validated() {
        let tp = json!({"name": "invite", "language": "id", "processed_params": {"body": {"1": "Tamu"}}});
        let attrs = template_attrs(&json!({"template_params": tp}))
            .unwrap()
            .unwrap();
        assert_eq!(attrs[EXTRA_ADDITIONAL_ATTRS_KEY]["template_params"], tp);
        assert!(
            template_attrs(&json!({"template_params": 42}))
                .unwrap()
                .is_none()
        );
        assert!(template_attrs(&json!({"template_params": {"name": "x"}})).is_err());
    }

    #[test]
    fn select_items_are_validated() {
        assert!(validate_select_items(&json!({"items": [{"title": "Sí"}]})).is_ok());
        assert!(validate_select_items(&json!({"items": []})).is_err());
        assert!(validate_select_items(&json!({"items": [{"value": "x"}]})).is_err());
        let many: Vec<Value> = (0..11).map(|n| json!({"title": n.to_string()})).collect();
        assert!(validate_select_items(&json!({"items": many})).is_err());
    }
}
