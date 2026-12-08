//! Validation and public projection of contact and conversation export options.

use std::collections::HashSet;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgPool;

use crate::{
    common::{ApiError, account_feature_enabled},
    contacts::FilterPayloadItem,
};

pub const DEFAULT_CONTACT_COLUMNS: &[&str] = &["id", "name", "email", "phone_number", "labels"];

const CONTACT_ALLOWED_COLUMNS: &[&str] = &[
    "id",
    "name",
    "email",
    "phone_number",
    "account_id",
    "created_at",
    "updated_at",
    "additional_attributes",
    "identifier",
    "custom_attributes",
    "last_activity_at",
    "contact_type",
    "middle_name",
    "last_name",
    "location",
    "country_code",
    "blocked",
    "company_id",
    "verified_attributes",
    "labels",
];

const CONTACT_OPTION_KEYS: &[&str] = &["column_names", "payload", "label", "scope_name"];
const CONTACT_PAYLOAD_KEYS: &[&str] = &[
    "attribute_key",
    "attribute_model",
    "filter_operator",
    "query_operator",
    "custom_attribute_type",
    "values",
    "timezone",
];

pub const DEFAULT_CONVERSATION_COLUMNS: &[&str] = &[
    "conversation_display_id",
    "created_at",
    "inbox_name",
    "assignee_name",
    "status",
];

const CONVERSATION_BASE_COLUMNS: &[&str] = &[
    "conversation_display_id",
    "created_at",
    "last_activity_at",
    "last_resolved_at",
    "inbox_name",
    "team_name",
    "assignee_name",
    "contact_name",
    "status",
    "priority",
    "labels",
    "contact_id",
    "channel",
    "contact_phone_number",
    "contact_email",
    "contact_country",
    "first_reply_at",
    "first_response_time_seconds",
    "resolution_time_seconds",
    "avg_next_response_time_seconds",
];

const CONVERSATION_OPTION_KEYS: &[&str] =
    &["data_type", "columns", "filters", "include_message_history"];

const CONVERSATION_FILTER_KEYS: &[&str] = &[
    "created_at",
    "inbox_ids",
    "team_ids",
    "assignee_ids",
    "label_ids",
    "statuses",
    "priorities",
];

const VALID_STATUSES: &[&str] = &["open", "resolved", "pending", "snoozed"];
const VALID_PRIORITIES: &[&str] = &["low", "medium", "high", "urgent"];

pub async fn validate_contact_options(
    db: &PgPool,
    account_id: i64,
    raw: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let mut unknown: Vec<&str> = raw
        .keys()
        .map(String::as_str)
        .filter(|k| !CONTACT_OPTION_KEYS.contains(k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(ApiError::bad(format!(
            "Unsupported export options: {}.",
            unknown.join(", ")
        )));
    }

    let mut out = Map::new();

    // column_names
    let col_names = match raw.get("column_names") {
        None | Some(Value::Null) => DEFAULT_CONTACT_COLUMNS
            .iter()
            .map(|s| Value::String((*s).to_string()))
            .collect::<Vec<_>>(),
        Some(Value::Array(arr)) => {
            let mut seen = HashSet::new();
            let mut cols = Vec::new();
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(ApiError::bad(
                        "Export columns must be an array of column names.",
                    ));
                };
                if !CONTACT_ALLOWED_COLUMNS.contains(&s) {
                    return Err(ApiError::bad("Unsupported export columns."));
                }
                if seen.insert(s.to_string()) {
                    cols.push(Value::String(s.to_string()));
                }
            }
            if cols.is_empty() {
                DEFAULT_CONTACT_COLUMNS
                    .iter()
                    .map(|s| Value::String((*s).to_string()))
                    .collect()
            } else {
                cols
            }
        }
        Some(_) => {
            return Err(ApiError::bad(
                "Export columns must be an array of column names.",
            ));
        }
    };
    out.insert("column_names".into(), Value::Array(col_names));

    // label & scope_name
    for key in ["label", "scope_name"] {
        if let Some(v) = raw.get(key)
            && !v.is_null()
        {
            let Some(s) = v.as_str() else {
                return Err(ApiError::bad(format!("{key} must be a string.")));
            };
            if key == "label" && !s.trim().is_empty() {
                let exists: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM labels WHERE account_id = $1 AND title = $2)",
                )
                .bind(account_id)
                .bind(s.trim())
                .fetch_one(db)
                .await?;
                if !exists {
                    return Err(ApiError::bad("The selected label is unavailable."));
                }
                out.insert("label".into(), Value::String(s.trim().to_string()));
            } else if !s.is_empty() {
                out.insert(key.into(), Value::String(s.to_string()));
            }
        }
    }

    // payload
    if let Some(payload_val) = raw.get("payload")
        && !payload_val.is_null()
    {
        let Some(arr) = payload_val.as_array() else {
            return Err(ApiError::bad("Export payload must be an array."));
        };
        let mut parsed_items = Vec::with_capacity(arr.len());
        for item in arr {
            let Some(obj) = item.as_object() else {
                return Err(ApiError::bad("Each filter entry must be an object."));
            };
            for k in obj.keys() {
                if !CONTACT_PAYLOAD_KEYS.contains(&k.as_str()) {
                    return Err(ApiError::bad(format!(
                        "Unsupported filter attribute key: {k}."
                    )));
                }
            }
            let fp: FilterPayloadItem = serde_json::from_value(item.clone())
                .map_err(|_| ApiError::bad("Invalid filter payload."))?;
            parsed_items.push(fp);
        }
        // Validate attribute keys & operators before acquiring account lock.
        if !parsed_items.is_empty() {
            crate::contacts::build_contact_filter_where(db, account_id, &parsed_items).await?;
        }
        out.insert("payload".into(), payload_val.clone());
    }

    Ok(Value::Object(out))
}

pub async fn available_conversation_columns(
    db: &PgPool,
    account_id: i64,
) -> Result<Vec<&'static str>, ApiError> {
    let mut cols: Vec<&'static str> = CONVERSATION_BASE_COLUMNS.to_vec();
    if account_feature_enabled(db, account_id, "sla").await? {
        cols.push("sla_policy_name");
        cols.push("sla_status");
    }
    if account_feature_enabled(db, account_id, "captain_integration").await? {
        cols.push("last_captain_handoff_at");
    }
    Ok(cols)
}

pub async fn validate_conversation_options(
    db: &PgPool,
    account_id: i64,
    raw: &Map<String, Value>,
) -> Result<Value, ApiError> {
    if raw
        .keys()
        .any(|k| !CONVERSATION_OPTION_KEYS.contains(&k.as_str()))
    {
        return Err(ApiError::bad("Unsupported conversation export options."));
    }
    if raw.get("data_type").and_then(Value::as_str) != Some("conversations") {
        return Err(ApiError::bad("Unsupported export type."));
    }

    let include_message_history = match raw.get("include_message_history") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(ApiError::bad("Invalid message history setting.")),
    };

    let allowed_cols = available_conversation_columns(db, account_id).await?;
    let columns = match raw.get("columns") {
        None => DEFAULT_CONVERSATION_COLUMNS
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>(),
        Some(Value::Array(arr)) if !arr.is_empty() => {
            let mut seen = HashSet::new();
            let mut cols = Vec::with_capacity(arr.len());
            for v in arr {
                let Some(s) = v.as_str() else {
                    return Err(ApiError::bad("Invalid conversation columns."));
                };
                if !allowed_cols.contains(&s) || !seen.insert(s.to_string()) {
                    return Err(ApiError::bad("Invalid conversation columns."));
                }
                cols.push(s.to_string());
            }
            if cols.first().map(String::as_str) != Some("conversation_display_id") {
                return Err(ApiError::bad("Invalid conversation columns."));
            }
            cols
        }
        Some(_) => return Err(ApiError::bad("Invalid conversation columns.")),
    };

    let filters = match raw.get("filters") {
        None => Map::new(),
        Some(Value::Object(obj)) => validate_conversation_filters(db, account_id, obj).await?,
        Some(_) => return Err(ApiError::bad("Expected a conversation filter object.")),
    };

    Ok(json!({
        "schema_version": 1,
        "columns": columns,
        "include_message_history": include_message_history,
        "filters": Value::Object(filters),
    }))
}

fn parse_utc_rfc3339(raw: &str) -> Result<DateTime<Utc>, ApiError> {
    if !(raw.contains('T') || raw.contains('t')) || !raw.ends_with('Z') {
        return Err(ApiError::bad(
            "created_at filter timestamps must be ISO-8601 UTC strings ending in Z.",
        ));
    }
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| ApiError::bad("Invalid created_at timestamp."))
}

async fn verify_account_ids(
    db: &PgPool,
    sql: &str,
    account_id: i64,
    ids: &[i64],
    filter_name: &str,
) -> Result<(), ApiError> {
    if ids.is_empty() {
        return Ok(());
    }
    let count: i64 = sqlx::query_scalar(sql)
        .bind(account_id)
        .bind(ids)
        .fetch_one(db)
        .await?;
    if count != ids.len() as i64 {
        return Err(ApiError::bad(format!(
            "Invalid conversation filter: {filter_name}."
        )));
    }
    Ok(())
}

async fn validate_conversation_filters(
    db: &PgPool,
    account_id: i64,
    obj: &Map<String, Value>,
) -> Result<Map<String, Value>, ApiError> {
    for k in obj.keys() {
        if !CONVERSATION_FILTER_KEYS.contains(&k.as_str()) {
            return Err(ApiError::bad(format!("Invalid conversation filter: {k}.")));
        }
    }

    let mut out = Map::new();

    if let Some(ca_val) = obj.get("created_at") {
        let Some(ca) = ca_val.as_object() else {
            return Err(ApiError::bad("Invalid conversation filter: created_at."));
        };
        if ca.is_empty() || ca.keys().any(|k| !matches!(k.as_str(), "gte" | "lt")) {
            return Err(ApiError::bad("Invalid conversation filter: created_at."));
        }
        let gte = ca
            .get("gte")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| ApiError::bad("Invalid conversation filter: created_at."))
                    .and_then(parse_utc_rfc3339)
            })
            .transpose()?;
        let lt = ca
            .get("lt")
            .map(|v| {
                v.as_str()
                    .ok_or_else(|| ApiError::bad("Invalid conversation filter: created_at."))
                    .and_then(parse_utc_rfc3339)
            })
            .transpose()?;
        if let (Some(g), Some(l)) = (gte, lt)
            && g >= l
        {
            return Err(ApiError::bad("Invalid conversation filter: created_at."));
        }
        let mut norm_ca = Map::new();
        if let Some(g) = gte {
            norm_ca.insert(
                "gte".into(),
                Value::String(g.to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
        }
        if let Some(l) = lt {
            norm_ca.insert(
                "lt".into(),
                Value::String(l.to_rfc3339_opts(SecondsFormat::Micros, true)),
            );
        }
        out.insert("created_at".into(), Value::Object(norm_ca));
    }

    if let Some(v) = obj.get("inbox_ids") {
        let ids = parse_id_filter_array(v, "inbox_ids", false)?;
        let raw_ids: Vec<i64> = ids.iter().filter_map(Value::as_i64).collect();
        verify_account_ids(
            db,
            "SELECT count(DISTINCT id)::bigint FROM inboxes WHERE account_id = $1 AND id = ANY($2::bigint[])",
            account_id,
            &raw_ids,
            "inbox_ids",
        )
        .await?;
        out.insert("inbox_ids".into(), Value::Array(ids));
    }

    if let Some(v) = obj.get("team_ids") {
        let ids = parse_id_filter_array(v, "team_ids", true)?;
        let raw_ids: Vec<i64> = ids.iter().filter_map(Value::as_i64).collect();
        verify_account_ids(
            db,
            "SELECT count(DISTINCT id)::bigint FROM teams WHERE account_id = $1 AND id = ANY($2::bigint[])",
            account_id,
            &raw_ids,
            "team_ids",
        )
        .await?;
        out.insert("team_ids".into(), Value::Array(ids));
    }

    if let Some(v) = obj.get("assignee_ids") {
        let ids = parse_id_filter_array(v, "assignee_ids", true)?;
        let raw_ids: Vec<i64> = ids.iter().filter_map(Value::as_i64).collect();
        verify_account_ids(
            db,
            "SELECT count(DISTINCT user_id)::bigint FROM account_users WHERE account_id = $1 AND user_id = ANY($2::bigint[])",
            account_id,
            &raw_ids,
            "assignee_ids",
        )
        .await?;
        out.insert("assignee_ids".into(), Value::Array(ids));
    }

    if let Some(v) = obj.get("label_ids") {
        let ids = parse_id_filter_array(v, "label_ids", true)?;
        let raw_ids: Vec<i64> = ids.iter().filter_map(Value::as_i64).collect();
        verify_account_ids(
            db,
            "SELECT count(DISTINCT id)::bigint FROM labels WHERE account_id = $1 AND id = ANY($2::bigint[])",
            account_id,
            &raw_ids,
            "label_ids",
        )
        .await?;
        out.insert("label_ids".into(), Value::Array(ids));
    }

    if let Some(v) = obj.get("statuses") {
        let arr = parse_string_filter_array(v, "statuses", VALID_STATUSES, false)?;
        out.insert("statuses".into(), Value::Array(arr));
    }

    if let Some(v) = obj.get("priorities") {
        let arr = parse_string_filter_array(v, "priorities", VALID_PRIORITIES, true)?;
        out.insert("priorities".into(), Value::Array(arr));
    }

    Ok(out)
}

fn parse_id_filter_array(
    val: &Value,
    name: &str,
    allow_none: bool,
) -> Result<Vec<Value>, ApiError> {
    let Some(arr) = val.as_array() else {
        return Err(ApiError::bad(format!(
            "Invalid conversation filter: {name}."
        )));
    };
    if arr.is_empty() {
        return Err(ApiError::bad(format!(
            "Invalid conversation filter: {name}."
        )));
    }
    let mut seen_null = false;
    let mut seen_ids = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_null() || item.as_str() == Some("none") {
            if !allow_none {
                return Err(ApiError::bad(format!(
                    "Invalid conversation filter: {name}."
                )));
            }
            if !seen_null {
                seen_null = true;
                out.push(Value::Null);
            }
            continue;
        }
        let Some(id) = item.as_i64().filter(|&id| id > 0) else {
            return Err(ApiError::bad(format!(
                "Invalid conversation filter: {name}."
            )));
        };
        if seen_ids.insert(id) {
            out.push(json!(id));
        }
    }
    Ok(out)
}

fn parse_string_filter_array(
    val: &Value,
    name: &str,
    allowed: &[&str],
    allow_none: bool,
) -> Result<Vec<Value>, ApiError> {
    let Some(arr) = val.as_array() else {
        return Err(ApiError::bad(format!(
            "Invalid conversation filter: {name}."
        )));
    };
    if arr.is_empty() {
        return Err(ApiError::bad(format!(
            "Invalid conversation filter: {name}."
        )));
    }
    let mut seen_null = false;
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        if item.is_null() || item.as_str() == Some("none") {
            if !allow_none {
                return Err(ApiError::bad(format!(
                    "Invalid conversation filter: {name}."
                )));
            }
            if !seen_null {
                seen_null = true;
                out.push(Value::Null);
            }
            continue;
        }
        let Some(s) = item.as_str() else {
            return Err(ApiError::bad(format!(
                "Invalid conversation filter: {name}."
            )));
        };
        if !allowed.contains(&s) {
            return Err(ApiError::bad(format!(
                "Invalid conversation filter: {name}."
            )));
        }
        if seen.insert(s.to_string()) {
            out.push(Value::String(s.to_string()));
        }
    }
    Ok(out)
}

/// Strip internal `schema_version` and restore `"none"` in conversation filters for API responses.
pub fn public_export_options(data_type: &str, stored: &Value) -> Value {
    if data_type != "conversations" {
        return stored.clone();
    }
    let mut public_filters = Map::new();
    if let Some(filters) = stored.get("filters").and_then(Value::as_object) {
        for (k, v) in filters {
            if let Some(arr) = v.as_array() {
                let mapped: Vec<Value> = arr
                    .iter()
                    .map(|el| {
                        if el.is_null() {
                            Value::String("none".into())
                        } else {
                            el.clone()
                        }
                    })
                    .collect();
                public_filters.insert(k.clone(), Value::Array(mapped));
            } else {
                public_filters.insert(k.clone(), v.clone());
            }
        }
    }
    json!({
        "columns": stored.get("columns").cloned().unwrap_or_else(|| json!([])),
        "include_message_history": stored.get("include_message_history").and_then(Value::as_bool).unwrap_or(false),
        "filters": Value::Object(public_filters),
    })
}
