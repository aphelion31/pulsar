//! Keyset batch selection for conversation and contact exports.

use crate::tenant::Db;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;
use sqlx::PgExecutor;

use crate::{
    common::{ApiError, account_feature_enabled},
    contacts::{FilterPayloadItem, build_contact_filter_where},
};

pub fn conversation_status_code(s: &str) -> Option<i32> {
    match s {
        "open" => Some(0),
        "resolved" => Some(1),
        "pending" => Some(2),
        "snoozed" => Some(3),
        _ => None,
    }
}

pub fn conversation_priority_code(s: &str) -> Option<i32> {
    match s {
        "low" => Some(0),
        "medium" => Some(1),
        "high" => Some(2),
        "urgent" => Some(3),
        _ => None,
    }
}

#[derive(Clone, Debug)]
enum BindArg {
    Ts(NaiveDateTime),
    I32Slice(Vec<i32>),
    I64Slice(Vec<i64>),
}

fn push_bind(binds: &mut Vec<BindArg>, next_idx: &mut usize, arg: BindArg) -> String {
    binds.push(arg);
    let p = format!("${}", *next_idx);
    *next_idx += 1;
    p
}

fn build_conversation_where(
    filters: &Value,
    before_id: Option<i64>,
) -> Result<(String, Vec<BindArg>, i64), ApiError> {
    let mut clauses: Vec<String> = vec!["c.account_id = $1".into()];
    let mut binds: Vec<BindArg> = Vec::new();
    let mut next_idx = 2usize;

    if let Some(obj) = filters.as_object() {
        if let Some(ca) = obj.get("created_at").and_then(Value::as_object) {
            if let Some(gte) = ca.get("gte").and_then(Value::as_str) {
                let dt = DateTime::parse_from_rfc3339(gte)
                    .map_err(|_| ApiError::bad("Invalid created_at timestamp."))?
                    .with_timezone(&Utc)
                    .naive_utc();
                let p = push_bind(&mut binds, &mut next_idx, BindArg::Ts(dt));
                clauses.push(format!("c.created_at >= {p}"));
            }
            if let Some(lt) = ca.get("lt").and_then(Value::as_str) {
                let dt = DateTime::parse_from_rfc3339(lt)
                    .map_err(|_| ApiError::bad("Invalid created_at timestamp."))?
                    .with_timezone(&Utc)
                    .naive_utc();
                let p = push_bind(&mut binds, &mut next_idx, BindArg::Ts(dt));
                clauses.push(format!("c.created_at < {p}"));
            }
        }

        if let Some(arr) = obj.get("inbox_ids").and_then(Value::as_array) {
            let ids: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            if !ids.is_empty() {
                let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                clauses.push(format!("c.inbox_id::bigint = ANY({p}::bigint[])"));
            }
        }

        if let Some(arr) = obj.get("team_ids").and_then(Value::as_array) {
            let include_null = arr.iter().any(Value::is_null);
            let ids: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            match (ids.is_empty(), include_null) {
                (false, true) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                    clauses.push(format!(
                        "(c.team_id = ANY({p}::bigint[]) OR c.team_id IS NULL)"
                    ));
                }
                (false, false) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                    clauses.push(format!("c.team_id = ANY({p}::bigint[])"));
                }
                (true, true) => clauses.push("c.team_id IS NULL".into()),
                (true, false) => {}
            }
        }

        if let Some(arr) = obj.get("assignee_ids").and_then(Value::as_array) {
            let include_null = arr.iter().any(Value::is_null);
            let ids: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            let unassigned = "(c.assignee_id IS NULL AND c.assignee_agent_bot_id IS NULL)";
            match (ids.is_empty(), include_null) {
                (false, true) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                    clauses.push(format!(
                        "(c.assignee_id::bigint = ANY({p}::bigint[]) OR {unassigned})"
                    ));
                }
                (false, false) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                    clauses.push(format!("c.assignee_id::bigint = ANY({p}::bigint[])"));
                }
                (true, true) => clauses.push(unassigned.into()),
                (true, false) => {}
            }
        }

        if let Some(arr) = obj.get("statuses").and_then(Value::as_array) {
            let codes: Vec<i32> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter_map(conversation_status_code)
                .collect();
            if !codes.is_empty() {
                let p = push_bind(&mut binds, &mut next_idx, BindArg::I32Slice(codes));
                clauses.push(format!("c.status = ANY({p}::int4[])"));
            }
        }

        if let Some(arr) = obj.get("priorities").and_then(Value::as_array) {
            let include_null = arr.iter().any(Value::is_null);
            let codes: Vec<i32> = arr
                .iter()
                .filter_map(Value::as_str)
                .filter_map(conversation_priority_code)
                .collect();
            match (codes.is_empty(), include_null) {
                (false, true) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I32Slice(codes));
                    clauses.push(format!(
                        "(c.priority = ANY({p}::int4[]) OR c.priority IS NULL)"
                    ));
                }
                (false, false) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I32Slice(codes));
                    clauses.push(format!("c.priority = ANY({p}::int4[])"));
                }
                (true, true) => clauses.push("c.priority IS NULL".into()),
                (true, false) => {}
            }
        }

        if let Some(arr) = obj.get("label_ids").and_then(Value::as_array) {
            let include_null = arr.iter().any(Value::is_null);
            let ids: Vec<i64> = arr.iter().filter_map(Value::as_i64).collect();
            let unlabelled = "(c.cached_label_list IS NULL OR c.cached_label_list = '')";
            match (ids.is_empty(), include_null) {
                (false, true) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                    clauses.push(format!(
                        "(c.id IN (SELECT tg.taggable_id FROM taggings tg JOIN tags t ON t.id = tg.tag_id JOIN labels l ON l.title = t.name AND l.account_id = $1 WHERE tg.context = 'labels' AND tg.taggable_type = 'Conversation' AND l.id = ANY({p}::bigint[])) OR {unlabelled})"
                    ));
                }
                (false, false) => {
                    let p = push_bind(&mut binds, &mut next_idx, BindArg::I64Slice(ids));
                    clauses.push(format!(
                        "c.id IN (SELECT tg.taggable_id FROM taggings tg JOIN tags t ON t.id = tg.tag_id JOIN labels l ON l.title = t.name AND l.account_id = $1 WHERE tg.context = 'labels' AND tg.taggable_type = 'Conversation' AND l.id = ANY({p}::bigint[]))"
                    ));
                }
                (true, true) => clauses.push(unlabelled.into()),
                (true, false) => {}
            }
        }
    }

    let mut limit_idx = next_idx as i64;
    if before_id.is_some() {
        clauses.push(format!("c.id::bigint < ${next_idx}"));
        limit_idx += 1;
    }

    Ok((clauses.join(" AND "), binds, limit_idx))
}

pub async fn select_conversation_id_batch<'e, E>(
    exec: E,
    account_id: i64,
    filters: &Value,
    before_id: Option<i64>,
    limit: i64,
) -> Result<Vec<i64>, ApiError>
where
    E: PgExecutor<'e>,
{
    let (where_sql, binds, limit_idx) = build_conversation_where(filters, before_id)?;
    let sql = format!(
        "SELECT c.id::bigint FROM conversations c WHERE {where_sql} ORDER BY c.id DESC LIMIT ${limit_idx}"
    );
    let mut q = sqlx::query_scalar::<_, i64>(&sql).bind(account_id);
    for b in binds {
        q = match b {
            BindArg::Ts(ts) => q.bind(ts),
            BindArg::I32Slice(v) => q.bind(v),
            BindArg::I64Slice(v) => q.bind(v),
        };
    }
    if let Some(bid) = before_id {
        q = q.bind(bid);
    }
    q = q.bind(limit);
    Ok(q.fetch_all(exec).await?)
}

pub struct ContactScopeSql {
    pub where_clause: String,
    pub binds: Vec<String>,
}

pub async fn build_contact_scope(
    db: &Db,
    account_id: i64,
    options: &Value,
) -> Result<ContactScopeSql, ApiError> {
    let payload = options.get("payload").and_then(Value::as_array);
    if let Some(arr) = payload
        && !arr.is_empty()
    {
        let items: Vec<FilterPayloadItem> = arr
            .iter()
            .map(|v| serde_json::from_value(v.clone()))
            .collect::<Result<_, _>>()
            .map_err(|_| ApiError::bad("Invalid filter payload."))?;
        let (where_clause, binds) = build_contact_filter_where(db, account_id, &items).await?;
        return Ok(ContactScopeSql {
            where_clause,
            binds,
        });
    }

    if let Some(label) = options
        .get("label")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(ContactScopeSql {
            where_clause: "AND contacts.id IN (SELECT tg.taggable_id FROM taggings tg JOIN tags t ON t.id = tg.tag_id WHERE tg.taggable_type = 'Contact' AND tg.context = 'labels' AND t.name = $2)".into(),
            binds: vec![label.to_string()],
        });
    }

    let crm_v2 = account_feature_enabled(db, account_id, "crm_v2").await?;
    let where_clause = if crm_v2 {
        "AND contacts.contact_type = 1".into()
    } else {
        "AND (COALESCE(contacts.email, '') <> '' OR COALESCE(contacts.phone_number, '') <> '' OR COALESCE(contacts.identifier, '') <> '')".into()
    };
    Ok(ContactScopeSql {
        where_clause,
        binds: Vec::new(),
    })
}

pub async fn max_contact_id(
    db: &Db,
    account_id: i64,
    scope: &ContactScopeSql,
) -> Result<Option<i64>, ApiError> {
    let sql = format!(
        "SELECT MAX(contacts.id)::bigint FROM contacts WHERE contacts.account_id = $1 {}",
        scope.where_clause
    );
    let mut q = sqlx::query_scalar::<_, Option<i64>>(&sql).bind(account_id);
    for b in &scope.binds {
        q = q.bind(b);
    }
    Ok(q.fetch_one(db).await?)
}

pub async fn select_contact_batch(
    db: &Db,
    account_id: i64,
    scope: &ContactScopeSql,
    after_id: i64,
    max_id: i64,
    limit: i64,
) -> Result<Vec<sqlx::postgres::PgRow>, ApiError> {
    let after_idx = scope.binds.len() + 2;
    let max_idx = scope.binds.len() + 3;
    let limit_idx = scope.binds.len() + 4;
    let sql = format!(
        "SELECT contacts.id::bigint AS id, contacts.name, contacts.email, contacts.phone_number,
                contacts.account_id::bigint AS account_id, contacts.created_at, contacts.updated_at,
                contacts.additional_attributes, contacts.identifier, contacts.custom_attributes,
                contacts.last_activity_at, contacts.contact_type, contacts.middle_name, contacts.last_name,
                contacts.location, contacts.country_code, contacts.blocked, contacts.company_id::bigint AS company_id,
                contacts.verified_attributes,
                COALESCE((SELECT string_agg(t.name, ',') FROM taggings tg JOIN tags t ON t.id = tg.tag_id JOIN labels l ON l.title = t.name AND l.account_id = contacts.account_id WHERE tg.taggable_type = 'Contact' AND tg.context = 'labels' AND tg.taggable_id = contacts.id), '') AS labels
         FROM contacts
         WHERE contacts.account_id = $1 {} AND contacts.id > ${after_idx} AND contacts.id <= ${max_idx}
         ORDER BY contacts.id ASC LIMIT ${limit_idx}",
        scope.where_clause
    );
    let mut q = sqlx::query(&sql).bind(account_id);
    for b in &scope.binds {
        q = q.bind(b);
    }
    q = q.bind(after_id).bind(max_id).bind(limit);
    Ok(q.fetch_all(db).await?)
}
