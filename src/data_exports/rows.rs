//! Conversation CSV row loading, measurements, and transcript JSONL formatting.

use crate::tenant::Db;
use std::collections::HashMap;

use chrono::NaiveDateTime;
use serde_json::{Map, Value, json};
use sqlx::Row;

use crate::common::ApiError;

pub fn csv_header_for(col: &str) -> &'static str {
    match col {
        "conversation_display_id" => "conversation.display_id",
        "created_at" => "conversation.created_at",
        "last_activity_at" => "conversation.last_activity_at",
        "last_resolved_at" => "conversation.last_resolved_at",
        "inbox_name" => "inbox.name",
        "team_name" => "team.name",
        "assignee_name" => "assignee.name",
        "contact_name" => "contact.name",
        "status" => "conversation.status",
        "priority" => "conversation.priority",
        "labels" => "conversation.labels",
        "contact_id" => "contact.id",
        "channel" => "inbox.channel",
        "contact_phone_number" => "contact.phone_number",
        "contact_email" => "contact.email",
        "contact_country" => "contact.country",
        "first_reply_at" => "conversation.first_reply_at",
        "first_response_time_seconds" => "conversation.first_response_time_seconds",
        "resolution_time_seconds" => "conversation.resolution_time_seconds",
        "avg_next_response_time_seconds" => "conversation.avg_next_response_time_seconds",
        "sla_policy_name" => "sla_policy.name",
        "sla_status" => "applied_sla.status",
        "last_captain_handoff_at" => "conversation.last_captain_handoff_at",
        _ => "",
    }
}

pub fn iso_utc6(dt: Option<NaiveDateTime>) -> Value {
    match dt {
        Some(t) => Value::String(
            t.and_utc()
                .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
        ),
        None => Value::Null,
    }
}

fn status_name(code: i32) -> &'static str {
    match code {
        0 => "open",
        1 => "resolved",
        2 => "pending",
        3 => "snoozed",
        _ => "open",
    }
}

fn priority_name(code: Option<i32>) -> Value {
    match code {
        Some(0) => Value::String("low".into()),
        Some(1) => Value::String("medium".into()),
        Some(2) => Value::String("high".into()),
        Some(3) => Value::String("urgent".into()),
        _ => Value::Null,
    }
}

fn sla_status_name(code: Option<i32>) -> Value {
    match code {
        Some(0) => Value::String("active".into()),
        Some(1) => Value::String("hit".into()),
        Some(2) => Value::String("missed".into()),
        Some(3) => Value::String("active_with_misses".into()),
        _ => Value::Null,
    }
}

fn channel_display_name(channel_type: Option<&str>, twilio_medium: Option<i32>) -> Value {
    let Some(ct) = channel_type else {
        return Value::Null;
    };
    let name = match ct {
        "Channel::WebWidget" => "Website",
        "Channel::Email" => "Email",
        "Channel::Api" => "API",
        "Channel::FacebookPage" => "Facebook",
        "Channel::TwitterProfile" => "Twitter",
        "Channel::Whatsapp" => "Whatsapp",
        "Channel::Telegram" => "Telegram",
        "Channel::Line" => "LINE",
        "Channel::Sms" => "Sms",
        "Channel::Instagram" => "Instagram",
        "Channel::Tiktok" => "Tiktok",
        "Channel::TwilioSms" => {
            if twilio_medium == Some(0) {
                "Twilio SMS"
            } else {
                "Whatsapp"
            }
        }
        other => other,
    };
    Value::String(name.to_string())
}

pub fn labels_array(raw: Option<&str>) -> Value {
    let items: Vec<Value> = raw
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| Value::String(s.to_string()))
        .collect();
    Value::Array(items)
}

#[allow(dead_code)]
struct ConvCoreRow {
    id: i64,
    display_id: i64,
    status: i32,
    priority: Option<i32>,
    cached_label_list: Option<String>,
    created_at: NaiveDateTime,
    last_activity_at: NaiveDateTime,
    first_reply_created_at: Option<NaiveDateTime>,
    contact_id: Option<i64>,
    contact_name: Option<String>,
    contact_phone_number: Option<String>,
    contact_email: Option<String>,
    contact_country: Option<String>,
    inbox_name: Option<String>,
    channel_type: Option<String>,
    twilio_medium: Option<i32>,
    team_name: Option<String>,
    assignee_name: Option<String>,
}

/// Load and project requested columns for `ids`, preserving exact input ID order and skipping deleted rows.
pub async fn load_conversation_rows(
    db: &Db,
    account_id: i64,
    ids: &[i64],
    columns: &[String],
) -> Result<Vec<(i64, Map<String, Value>)>, ApiError> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let i32_ids: Vec<i32> = ids.iter().filter_map(|&v| i32::try_from(v).ok()).collect();
    if i32_ids.is_empty() {
        return Ok(Vec::new());
    }

    let core_rows = sqlx::query(
        "SELECT c.id::bigint AS id, c.display_id::bigint AS display_id, c.status, c.priority,
                c.cached_label_list, c.created_at, c.last_activity_at, c.first_reply_created_at,
                c.contact_id,
                ct.name AS contact_name, ct.phone_number AS contact_phone_number,
                ct.email AS contact_email, ct.additional_attributes->>'country' AS contact_country,
                i.name AS inbox_name, i.channel_type AS channel_type, tw.medium AS twilio_medium,
                tm.name AS team_name,
                CASE
                  WHEN c.assignee_agent_bot_id IS NOT NULL AND c.ai_assignee_type = 'Captain::Assistant' THEN ca.name
                  WHEN c.assignee_agent_bot_id IS NOT NULL AND c.ai_assignee_type = 'AgentBot' THEN ab.name
                  WHEN c.assignee_agent_bot_id IS NOT NULL THEN NULL
                  ELSE u.name
                END AS assignee_name
         FROM conversations c
         LEFT JOIN contacts ct ON ct.id = c.contact_id AND ct.account_id = c.account_id
         LEFT JOIN inboxes i ON i.id = c.inbox_id AND i.account_id = c.account_id
         LEFT JOIN channel_twilio_sms tw ON i.channel_type = 'Channel::TwilioSms' AND tw.id = i.channel_id
         LEFT JOIN teams tm ON tm.id = c.team_id AND tm.account_id = c.account_id
         LEFT JOIN users u ON u.id = c.assignee_id
         LEFT JOIN agent_bots ab ON c.assignee_agent_bot_id IS NOT NULL AND c.ai_assignee_type = 'AgentBot' AND ab.id = c.assignee_agent_bot_id
         LEFT JOIN captain_assistants ca ON c.assignee_agent_bot_id IS NOT NULL AND c.ai_assignee_type = 'Captain::Assistant' AND ca.id = c.assignee_agent_bot_id
         WHERE c.account_id = $1 AND c.id = ANY($2::int4[])",
    )
    .bind(account_id as i32)
    .bind(&i32_ids)
    .fetch_all(db)
    .await?;

    let mut by_id: HashMap<i64, ConvCoreRow> = HashMap::with_capacity(core_rows.len());
    for r in core_rows {
        let id: i64 = r.try_get("id")?;
        by_id.insert(
            id,
            ConvCoreRow {
                id,
                display_id: r.try_get("display_id")?,
                status: r.try_get("status")?,
                priority: r.try_get("priority")?,
                cached_label_list: r.try_get("cached_label_list")?,
                created_at: r.try_get("created_at")?,
                last_activity_at: r.try_get("last_activity_at")?,
                first_reply_created_at: r.try_get("first_reply_created_at")?,
                contact_id: r.try_get("contact_id")?,
                contact_name: r.try_get("contact_name")?,
                contact_phone_number: r.try_get("contact_phone_number")?,
                contact_email: r.try_get("contact_email")?,
                contact_country: r.try_get("contact_country")?,
                inbox_name: r.try_get("inbox_name")?,
                channel_type: r.try_get("channel_type")?,
                twilio_medium: r.try_get("twilio_medium")?,
                team_name: r.try_get("team_name")?,
                assignee_name: r.try_get("assignee_name")?,
            },
        );
    }

    let need_resolved = columns
        .iter()
        .any(|c| matches!(c.as_str(), "last_resolved_at" | "resolution_time_seconds"));
    let need_frt = columns.iter().any(|c| c == "first_response_time_seconds");
    let need_avg_reply = columns
        .iter()
        .any(|c| c == "avg_next_response_time_seconds");
    let need_sla = columns
        .iter()
        .any(|c| matches!(c.as_str(), "sla_policy_name" | "sla_status"));
    let need_handoff = columns.iter().any(|c| c == "last_captain_handoff_at");

    let mut resolved_map: HashMap<i64, (NaiveDateTime, Option<f64>)> = HashMap::new();
    if need_resolved {
        let rows = sqlx::query(
            "SELECT DISTINCT ON (conversation_id) conversation_id::bigint AS cid, event_end_time, value
             FROM reporting_events
             WHERE account_id = $1 AND conversation_id = ANY($2::int4[])
               AND name = 'conversation_resolved' AND event_end_time IS NOT NULL
             ORDER BY conversation_id, COALESCE(event_end_time, created_at) DESC, id DESC",
        )
        .bind(account_id as i32)
        .bind(&i32_ids)
        .fetch_all(db)
        .await?;
        for r in rows {
            let cid: i64 = r.try_get("cid")?;
            let end: NaiveDateTime = r.try_get("event_end_time")?;
            let val: Option<f64> = r.try_get("value")?;
            resolved_map.insert(cid, (end, val));
        }
    }

    let mut frt_map: HashMap<i64, Option<f64>> = HashMap::new();
    if need_frt {
        let rows = sqlx::query(
            "SELECT DISTINCT ON (conversation_id) conversation_id::bigint AS cid, value
             FROM reporting_events
             WHERE account_id = $1 AND conversation_id = ANY($2::int4[]) AND name = 'first_response'
             ORDER BY conversation_id, COALESCE(event_end_time, created_at) ASC, id ASC",
        )
        .bind(account_id as i32)
        .bind(&i32_ids)
        .fetch_all(db)
        .await?;
        for r in rows {
            frt_map.insert(r.try_get("cid")?, r.try_get("value")?);
        }
    }

    let mut reply_map: HashMap<i64, Option<f64>> = HashMap::new();
    if need_avg_reply {
        let rows = sqlx::query(
            "SELECT conversation_id::bigint AS cid, AVG(value) AS avg_val
             FROM reporting_events
             WHERE account_id = $1 AND conversation_id = ANY($2::int4[]) AND name = 'reply_time'
             GROUP BY conversation_id",
        )
        .bind(account_id as i32)
        .bind(&i32_ids)
        .fetch_all(db)
        .await?;
        for r in rows {
            reply_map.insert(r.try_get("cid")?, r.try_get("avg_val")?);
        }
    }

    let mut sla_map: HashMap<i64, (String, Option<i32>)> = HashMap::new();
    if need_sla {
        let rows = sqlx::query(
            "SELECT DISTINCT ON (a.conversation_id) a.conversation_id AS cid, sp.name, a.sla_status
             FROM applied_slas a
             JOIN sla_policies sp ON sp.id = a.sla_policy_id
             WHERE a.account_id = $1 AND a.conversation_id = ANY($2::bigint[])
             ORDER BY a.conversation_id, a.id DESC",
        )
        .bind(account_id)
        .bind(ids)
        .fetch_all(db)
        .await?;
        for r in rows {
            sla_map.insert(
                r.try_get("cid")?,
                (r.try_get("name")?, r.try_get("sla_status")?),
            );
        }
    }

    let mut handoff_map: HashMap<i64, Option<NaiveDateTime>> = HashMap::new();
    if need_handoff {
        let rows = sqlx::query(
            "SELECT conversation_id AS cid, MAX(handoff_at) AS max_handoff
             FROM conversation_outcomes
             WHERE account_id = $1 AND conversation_id = ANY($2::bigint[])
               AND handoff_at IS NOT NULL
               AND (first_captain_reply_at IS NOT NULL OR handoff_reason_category IS DISTINCT FROM 'usage_limit')
             GROUP BY conversation_id",
        )
        .bind(account_id)
        .bind(ids)
        .fetch_all(db)
        .await?;
        for r in rows {
            handoff_map.insert(r.try_get("cid")?, r.try_get("max_handoff")?);
        }
    }

    let mut result = Vec::with_capacity(by_id.len());
    for &id in ids {
        let Some(c) = by_id.get(&id) else {
            continue;
        };
        let mut obj = Map::with_capacity(columns.len());
        for col in columns {
            let val = match col.as_str() {
                "conversation_display_id" => json!(c.display_id),
                "status" => Value::String(status_name(c.status).to_string()),
                "priority" => priority_name(c.priority),
                "labels" => labels_array(c.cached_label_list.as_deref()),
                "created_at" => iso_utc6(Some(c.created_at)),
                "last_activity_at" => iso_utc6(Some(c.last_activity_at)),
                "first_reply_at" => iso_utc6(c.first_reply_created_at),
                "last_resolved_at" => iso_utc6(resolved_map.get(&id).map(|v| v.0)),
                "resolution_time_seconds" => resolved_map
                    .get(&id)
                    .and_then(|v| v.1)
                    .map(|f| json!(f))
                    .unwrap_or(Value::Null),
                "first_response_time_seconds" => frt_map
                    .get(&id)
                    .and_then(|v| *v)
                    .map(|f| json!(f))
                    .unwrap_or(Value::Null),
                "avg_next_response_time_seconds" => reply_map
                    .get(&id)
                    .and_then(|v| *v)
                    .map(|f| json!(f))
                    .unwrap_or(Value::Null),
                "contact_id" => c.contact_id.map(|v| json!(v)).unwrap_or(Value::Null),
                "contact_name" => c
                    .contact_name
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "contact_phone_number" => c
                    .contact_phone_number
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "contact_email" => c
                    .contact_email
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "contact_country" => c
                    .contact_country
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "inbox_name" => c
                    .inbox_name
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "channel" => channel_display_name(c.channel_type.as_deref(), c.twilio_medium),
                "assignee_name" => c
                    .assignee_name
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "team_name" => c
                    .team_name
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                "sla_policy_name" => sla_map
                    .get(&id)
                    .map(|v| Value::String(v.0.clone()))
                    .unwrap_or(Value::Null),
                "sla_status" => sla_map
                    .get(&id)
                    .map(|v| sla_status_name(v.1))
                    .unwrap_or(Value::Null),
                "last_captain_handoff_at" => iso_utc6(handoff_map.get(&id).and_then(|v| *v)),
                _ => Value::Null,
            };
            obj.insert(col.clone(), val);
        }
        result.push((id, obj));
    }
    Ok(result)
}

pub struct TranscriptMessageRow {
    pub id: i64,
    pub conversation_display_id: i64,
    pub created_at: NaiveDateTime,
    pub message_type: i32,
    pub private: bool,
    pub content_type: i32,
    pub content: Option<String>,
    pub content_attributes: Value,
    pub sender_type: Option<String>,
    pub sender_id: Option<i64>,
}

fn msg_type_str(t: i32) -> &'static str {
    match t {
        0 => "incoming",
        1 => "outgoing",
        2 => "activity",
        3 => "template",
        _ => "incoming",
    }
}

fn content_type_str(t: i32) -> &'static str {
    match t {
        0 => "text",
        1 => "input_text",
        2 => "input_textarea",
        3 => "input_email",
        4 => "input_select",
        5 => "cards",
        6 => "form",
        7 => "article",
        8 => "incoming_email",
        9 => "input_csat",
        10 => "integrations",
        11 => "sticker",
        12 => "voice_call",
        _ => "text",
    }
}

fn attachment_type_str(t: Option<i32>) -> &'static str {
    match t {
        Some(0) => "image",
        Some(1) => "audio",
        Some(2) => "video",
        Some(3) => "file",
        Some(4) => "location",
        Some(5) => "fallback",
        Some(6) => "share",
        Some(7) => "story_mention",
        Some(8) => "contact",
        Some(9) => "ig_reel",
        Some(10) => "ig_post",
        Some(11) => "ig_story",
        Some(12) => "embed",
        _ => "file",
    }
}

fn pick_keys(src: Option<&Value>, keys: &[&str]) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = src.and_then(Value::as_object) else {
        return out;
    };
    for &k in keys {
        if let Some(v) = obj.get(k) {
            out.insert(k.to_string(), v.clone());
        }
    }
    out
}

fn pick_array_of_objects(src: Option<&Value>, keys: &[&str]) -> Value {
    let Some(arr) = src.and_then(Value::as_array) else {
        return Value::Null;
    };
    let items: Vec<Value> = arr
        .iter()
        .filter_map(|item| {
            item.as_object()
                .map(|_| Value::Object(pick_keys(Some(item), keys)))
        })
        .collect();
    Value::Array(items)
}

fn project_email_details(attrs: &Value) -> Value {
    let Some(email) = attrs.get("email").and_then(Value::as_object) else {
        return json!({});
    };
    let mut out_email = Map::new();
    if let Some(subj) = email.get("subject") {
        out_email.insert("subject".into(), subj.clone());
    }
    if let Some(tc) = email.get("text_content").and_then(Value::as_object) {
        let mut out_tc = Map::new();
        let reply = tc.get("reply");
        if let Some(full) = tc.get("full") {
            let restored = match (full.as_str(), reply.and_then(Value::as_str)) {
                (Some(f), Some(r))
                    if f.contains("<img src=") && f.contains("/rails/active_storage/blobs/") =>
                {
                    Value::String(r.to_string())
                }
                _ => full.clone(),
            };
            out_tc.insert("full".into(), restored);
        }
        if let Some(r) = reply {
            out_tc.insert("reply".into(), r.clone());
        }
        if let Some(q) = tc.get("quoted") {
            out_tc.insert("quoted".into(), q.clone());
        }
        if !out_tc.is_empty() {
            out_email.insert("text_content".into(), Value::Object(out_tc));
        }
    }
    if let Some(hc) = email.get("html_content").and_then(Value::as_object) {
        let mut out_hc = Map::new();
        for k in ["reply", "quoted"] {
            if let Some(v) = hc.get(k) {
                out_hc.insert(k.into(), v.clone());
            }
        }
        if !out_hc.is_empty() {
            out_email.insert("html_content".into(), Value::Object(out_hc));
        }
    }
    json!({ "email": Value::Object(out_email) })
}

fn project_details(ct: &str, attrs: &Value) -> Value {
    match ct {
        "text" => {
            if attrs.get("email").is_some_and(Value::is_object) {
                project_email_details(attrs)
            } else {
                json!({})
            }
        }
        "incoming_email" => project_email_details(attrs),
        "input_select" => {
            let mut out = Map::new();
            let items =
                pick_array_of_objects(attrs.get("items"), &["title", "value", "description"]);
            if !items.is_null() {
                out.insert("items".into(), items);
            }
            let sub =
                pick_array_of_objects(attrs.get("submitted_values"), &["name", "title", "value"]);
            if !sub.is_null() {
                out.insert("submitted_values".into(), sub);
            }
            Value::Object(out)
        }
        "input_email" => Value::Object(pick_keys(Some(attrs), &["submitted_email"])),
        "input_text" | "input_textarea" => {
            let mut out = Map::new();
            let sub = pick_array_of_objects(attrs.get("submitted_values"), &["name", "value"]);
            if !sub.is_null() {
                out.insert("submitted_values".into(), sub);
            }
            Value::Object(out)
        }
        "form" => {
            let mut out = Map::new();
            if let Some(arr) = attrs.get("items").and_then(Value::as_array) {
                let items: Vec<Value> = arr
                    .iter()
                    .filter(|i| i.is_object())
                    .map(|item| {
                        let mut m = pick_keys(
                            Some(item),
                            &[
                                "type",
                                "name",
                                "label",
                                "title",
                                "placeholder",
                                "default",
                                "required",
                            ],
                        );
                        let opts = pick_array_of_objects(item.get("options"), &["label", "value"]);
                        if !opts.is_null() {
                            m.insert("options".into(), opts);
                        }
                        Value::Object(m)
                    })
                    .collect();
                out.insert("items".into(), Value::Array(items));
            }
            let sub =
                pick_array_of_objects(attrs.get("submitted_values"), &["name", "title", "value"]);
            if !sub.is_null() {
                out.insert("submitted_values".into(), sub);
            }
            Value::Object(out)
        }
        "cards" => {
            let mut out = Map::new();
            if let Some(arr) = attrs.get("items").and_then(Value::as_array) {
                let items: Vec<Value> = arr
                    .iter()
                    .filter(|i| i.is_object())
                    .map(|item| {
                        let mut m = pick_keys(Some(item), &["title", "description"]);
                        let actions = pick_array_of_objects(item.get("actions"), &["type", "text"]);
                        if !actions.is_null() {
                            m.insert("actions".into(), actions);
                        }
                        Value::Object(m)
                    })
                    .collect();
                out.insert("items".into(), Value::Array(items));
            }
            Value::Object(out)
        }
        "article" => {
            let mut out = Map::new();
            let items = pick_array_of_objects(attrs.get("items"), &["title", "description"]);
            if !items.is_null() {
                out.insert("items".into(), items);
            }
            Value::Object(out)
        }
        "input_csat" => {
            let mut out = Map::new();
            if let Some(dt) = attrs.get("display_type") {
                out.insert("display_type".into(), dt.clone());
            }
            if let Some(resp) = attrs
                .get("submitted_values")
                .and_then(|s| s.get("csat_survey_response"))
            {
                let inner = pick_keys(Some(resp), &["rating", "feedback_message"]);
                out.insert(
                    "submitted_values".into(),
                    json!({ "csat_survey_response": Value::Object(inner) }),
                );
            }
            Value::Object(out)
        }
        "voice_call" => {
            let mut out = Map::new();
            if let Some(data) = attrs.get("data").filter(|d| d.is_object()) {
                let mut m = pick_keys(
                    Some(data),
                    &[
                        "call_source",
                        "call_direction",
                        "status",
                        "duration_seconds",
                    ],
                );
                if data.get("accepted_by").is_some_and(Value::is_object) {
                    let ab = pick_keys(data.get("accepted_by"), &["id", "name"]);
                    m.insert("accepted_by".into(), Value::Object(ab));
                }
                out.insert("data".into(), Value::Object(m));
            }
            Value::Object(out)
        }
        "integrations" => Value::Object(pick_keys(Some(attrs), &["type"])),
        _ => json!({}),
    }
}

async fn resolve_senders(
    db: &Db,
    account_id: i64,
    msgs: &[TranscriptMessageRow],
) -> Result<HashMap<(String, i64), Option<String>>, ApiError> {
    let mut users = Vec::new();
    let mut contacts = Vec::new();
    let mut bots = Vec::new();
    let mut assistants = Vec::new();
    let mut campaigns = Vec::new();

    for m in msgs {
        let (Some(st), Some(sid)) = (m.sender_type.as_deref(), m.sender_id) else {
            continue;
        };
        match st {
            "User" => users.push(sid),
            "Contact" => contacts.push(sid),
            "AgentBot" => bots.push(sid),
            "Captain::Assistant" => assistants.push(sid),
            "Campaign" => campaigns.push(sid),
            _ => {}
        }
    }

    let mut map = HashMap::new();
    if !users.is_empty() {
        let rows: Vec<(i64, Option<String>)> =
            sqlx::query_as("SELECT id::bigint, name FROM users WHERE id = ANY($1::bigint[])")
                .bind(&users)
                .fetch_all(db)
                .await?;
        for (id, name) in rows {
            map.insert(("User".into(), id), name);
        }
    }
    if !contacts.is_empty() {
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id::bigint, name FROM contacts WHERE account_id = $1 AND id = ANY($2::bigint[])",
        )
        .bind(account_id)
        .bind(&contacts)
        .fetch_all(db)
        .await?;
        for (id, name) in rows {
            map.insert(("Contact".into(), id), name);
        }
    }
    if !bots.is_empty() {
        let rows: Vec<(i64, Option<String>)> =
            sqlx::query_as("SELECT id::bigint, name FROM agent_bots WHERE id = ANY($1::bigint[]) AND (account_id = $2 OR account_id IS NULL)")
                .bind(&bots)
                .bind(account_id)
                .fetch_all(db)
                .await?;
        for (id, name) in rows {
            map.insert(("AgentBot".into(), id), name);
        }
    }
    if !assistants.is_empty() {
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id::bigint, name FROM captain_assistants WHERE account_id = $1 AND id = ANY($2::bigint[])",
        )
        .bind(account_id)
        .bind(&assistants)
        .fetch_all(db)
        .await?;
        for (id, name) in rows {
            map.insert(("Captain::Assistant".into(), id), name);
        }
    }
    if !campaigns.is_empty() {
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id::bigint, title FROM campaigns WHERE account_id = $1 AND id = ANY($2::bigint[])",
        )
        .bind(account_id)
        .bind(&campaigns)
        .fetch_all(db)
        .await?;
        for (id, title) in rows {
            map.insert(("Campaign".into(), id), title);
        }
    }
    Ok(map)
}

pub async fn format_transcript_lines(
    db: &Db,
    account_id: i64,
    msgs: &[TranscriptMessageRow],
) -> Result<Vec<String>, ApiError> {
    if msgs.is_empty() {
        return Ok(Vec::new());
    }
    let msg_ids: Vec<i32> = msgs
        .iter()
        .filter_map(|m| i32::try_from(m.id).ok())
        .collect();
    let senders = resolve_senders(db, account_id, msgs).await?;

    let att_rows = sqlx::query(
        "SELECT a.message_id::bigint AS mid, a.file_type, b.filename
         FROM attachments a
         LEFT JOIN active_storage_attachments asa
           ON asa.record_type = 'Attachment' AND asa.record_id = a.id AND asa.name = 'file'
         LEFT JOIN active_storage_blobs b ON b.id = asa.blob_id
         WHERE a.message_id = ANY($1::int4[]) AND a.account_id = $2
         ORDER BY a.id ASC",
    )
    .bind(&msg_ids)
    .bind(account_id)
    .fetch_all(db)
    .await?;

    let mut att_map: HashMap<i64, Vec<Value>> = HashMap::new();
    for r in att_rows {
        let mid: i64 = r.try_get("mid")?;
        let ftype: Option<i32> = r.try_get("file_type")?;
        let fname: Option<String> = r.try_get("filename")?;
        att_map.entry(mid).or_default().push(json!({
            "name": fname,
            "type": attachment_type_str(ftype),
        }));
    }

    let mut lines = Vec::with_capacity(msgs.len());
    for m in msgs {
        let is_deleted = match m.content_attributes.get("deleted") {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => s == "true",
            _ => false,
        };
        let ct = content_type_str(m.content_type);
        let sender_val = match (m.sender_type.as_deref(), m.sender_id) {
            (Some(st), Some(sid)) => senders.get(&(st.to_string(), sid)).map(|name| {
                json!({
                    "type": st,
                    "id": sid,
                    "name": name,
                })
            }),
            _ => None,
        }
        .unwrap_or(Value::Null);

        let (content_val, details_val, atts_val) = if is_deleted {
            (Value::Null, json!({}), json!([]))
        } else {
            (
                m.content
                    .as_deref()
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
                project_details(ct, &m.content_attributes),
                Value::Array(att_map.remove(&m.id).unwrap_or_default()),
            )
        };

        let line_obj = json!({
            "conversation_display_id": m.conversation_display_id,
            "message_id": m.id,
            "created_at": iso_utc6(Some(m.created_at)),
            "message_type": msg_type_str(m.message_type),
            "private": m.private,
            "sender": sender_val,
            "content_type": ct,
            "content": content_val,
            "deleted": is_deleted,
            "details": details_val,
            "attachments": atts_val,
        });
        lines.push(serde_json::to_string(&line_obj).unwrap_or_else(|_| "{}".into()));
    }
    Ok(lines)
}
