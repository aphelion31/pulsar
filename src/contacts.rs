//! Contacts endpoints. Owned by this worker.
//! See WORKERS.md and ../chatwoot/app/controllers/api/v1/accounts/contacts_controller.rb.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use chrono::NaiveDateTime;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::common::{
    AccountUser, ApiError, ApiResult, AppState, CurrentUser, now, require_account, ts,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/contacts", get(index).post(create))
        .route("/contacts/search", get(search))
        .route("/contacts/active", get(active))
        .route("/contacts/filter", post(filter))
        .route("/contacts/import", post(import_contacts))
        .route("/contacts/export", post(export_contacts))
        .route("/contact_inboxes/filter", post(filter_contact_inbox))
        .route(
            "/contacts/{id}",
            get(show).patch(update).put(update).delete(destroy),
        )
        .route("/contacts/{id}/conversations", get(conversations))
        .route("/contacts/{id}/attachments", get(attachments))
        .route(
            "/contacts/{id}/labels",
            get(labels_index).post(labels_create),
        )
        .route(
            "/contacts/{id}/contact_inboxes",
            get(contact_inboxes_list).post(contact_inbox_create),
        )
        .route(
            "/contacts/{id}/contactable_inboxes",
            get(contactable_inboxes),
        )
        .route(
            "/contacts/{id}/destroy_custom_attributes",
            post(destroy_custom_attributes),
        )
        .route("/contacts/{id}/avatar", delete(destroy_avatar))
        .route("/contacts/{id}/notes", get(notes_index).post(notes_create))
        .route(
            "/contacts/{id}/notes/{note_id}",
            get(notes_show)
                .patch(notes_update)
                .put(notes_update)
                .delete(notes_destroy),
        )
        .route("/actions/contact_merge", post(contact_merge))
}

const RESULTS_PER_PAGE: i64 = 15;

// Delegates contact export creation to DataExports::CreationService (200 empty body, 409 capacity, 422 invalid).
async fn export_contacts(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    RawQuery(raw_q): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    if !au.can_export_contacts() {
        return Err(ApiError::unauthorized());
    }
    let mut opts = serde_json::Map::new();
    if !body.is_empty() {
        let v: Value =
            serde_json::from_slice(&body).map_err(|_| ApiError::bad("Invalid JSON body"))?;
        if let Some(obj) = v.as_object() {
            for (k, val) in obj {
                opts.insert(k.clone(), val.clone());
            }
        } else if !v.is_null() {
            return Err(ApiError::bad("Export options must be an object"));
        }
    }
    // GET query overrides POST body (matching Ruby request.POST.merge(request.GET)).
    if let Some(q_str) = raw_q {
        let mut q_cols: Option<Vec<Value>> = None;
        for (k, v) in url::form_urlencoded::parse(q_str.as_bytes()) {
            if k == "column_names[]" {
                q_cols
                    .get_or_insert_with(Vec::new)
                    .push(Value::String(v.into_owned()));
            } else if k == "column_names" {
                q_cols = Some(vec![Value::String(v.into_owned())]);
            } else if matches!(k.as_ref(), "label" | "scope_name" | "data_type") {
                opts.insert(k.into_owned(), Value::String(v.into_owned()));
            } else if k == "payload" {
                if let Ok(parsed) = serde_json::from_str::<Value>(&v) {
                    opts.insert("payload".into(), parsed);
                } else {
                    opts.insert("payload".into(), Value::String(v.into_owned()));
                }
            }
        }
        if let Some(cols) = q_cols {
            opts.insert("column_names".into(), Value::Array(cols));
        }
    }
    if let Some(resp) =
        crate::data_exports::create_contact_export_from_contacts(&st, &au, Value::Object(opts))
            .await?
    {
        return Ok(resp);
    }
    Ok(StatusCode::OK.into_response())
}

pub(crate) fn parse_csv(input: &str) -> Result<Vec<Vec<String>>, ApiError> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = input.trim_start_matches('\u{feff}').chars().peekable();
    let mut quoted = false;
    let mut closed = false;
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                    closed = true;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() && !closed => quoted = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                    closed = false;
                }
                '\n' | '\r' => {
                    if c == '\r' && chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                    closed = false;
                }
                _ if closed || c == '"' => return Err(ApiError::bad("Malformed CSV")),
                _ => field.push(c),
            }
        }
    }
    if quoted {
        return Err(ApiError::bad("Malformed CSV"));
    }
    if !row.is_empty() || !field.is_empty() || closed {
        row.push(field);
        rows.push(row);
    }
    Ok(rows)
}

pub(crate) fn unescape_csv_formula(value: &str) -> &str {
    match value.strip_prefix('\'') {
        Some(rest) if rest.starts_with(['=', '+', '-', '@', '\t', '\r']) => rest,
        _ => value,
    }
}

async fn import_contacts(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    mut multipart: axum::extract::Multipart,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let mut input = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|_| ApiError::bad("Invalid multipart"))?
    {
        if field.name() == Some("import_file") {
            input = Some(
                field
                    .text()
                    .await
                    .map_err(|_| ApiError::bad("Invalid CSV"))?,
            );
            break;
        }
    }
    let rows = parse_csv(&input.ok_or_else(|| ApiError::bad("import_file required"))?)?;
    let (headers, data) = rows
        .split_first()
        .ok_or_else(|| ApiError::bad("CSV header required"))?;
    let mut tx = st.db.begin().await?;
    let (ff, ff1): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(feature_flags, 0)::bigint, COALESCE(feature_flags_ext_1, 0)::bigint
         FROM accounts WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?
    .unwrap_or((0, 0));
    let companies_enabled = crate::auth::enabled_features(ff, ff1).contains_key("companies");
    let preserve_company_domain = !companies_enabled
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(
                SELECT 1 FROM custom_attribute_definitions
                WHERE account_id = $1 AND attribute_model = 1 AND attribute_key = 'company_domain'
             )",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
    let mut count = 0;
    for row in data {
        if row.len() != headers.len() {
            return Err(ApiError::bad("CSV column count mismatch"));
        }
        let mut attrs = serde_json::Map::new();
        for (key, value) in headers.iter().zip(row) {
            if key == "errors" {
                continue;
            }
            if !value.trim().is_empty() {
                attrs.insert(key.clone(), json!(unescape_csv_formula(value.trim())));
            }
        }
        let get = |k: &str| attrs.get(k).and_then(Value::as_str).map(str::to_string);
        let name = get("name");
        let email = get("email").map(|e| e.to_ascii_lowercase());
        let identifier = get("identifier");
        let phone = get("phone_number").map(|p| {
            let stripped = p.trim_start_matches('\'');
            if stripped.starts_with('+') {
                stripped.to_string()
            } else {
                format!("+{stripped}")
            }
        });
        let existing: Option<(i32, Option<i64>)> = sqlx::query_as(
            "SELECT id, company_id::bigint FROM contacts WHERE account_id=$1 AND (($2::text IS NOT NULL AND identifier=$2) OR ($3::text IS NOT NULL AND lower(email)=lower($3)) OR ($4::text IS NOT NULL AND phone_number=$4)) ORDER BY CASE WHEN identifier=$2 THEN 0 WHEN lower(email)=lower($3) THEN 1 ELSE 2 END LIMIT 1",
        )
        .bind(account_id)
        .bind(&identifier)
        .bind(&email)
        .bind(&phone)
        .fetch_optional(&mut *tx)
        .await?;
        let company_name = get("company_name");
        let company_domain = get("company_domain");
        let mut additional = serde_json::Map::new();
        for key in ["city", "country", "country_code"] {
            if let Some(v) = attrs.get(key) {
                additional.insert(key.into(), v.clone());
            }
        }
        for key in [
            "name",
            "email",
            "identifier",
            "phone_number",
            "labels",
            "company_name",
            "company_domain",
            "errors",
        ] {
            attrs.remove(key);
        }
        if preserve_company_domain && let Some(ref raw_cd) = company_domain {
            attrs.insert("company_domain".into(), json!(raw_cd));
        }
        let mut new_company_id: Option<i64> = None;
        if company_name.is_some() || company_domain.is_some() {
            if companies_enabled {
                if let Some((cid, cname)) = crate::companies::find_or_create_by_name_or_domain(
                    &mut tx,
                    account_id,
                    company_name.as_deref(),
                    company_domain.as_deref(),
                )
                .await?
                {
                    new_company_id = Some(cid);
                    additional.insert("company_name".into(), json!(cname));
                }
            } else {
                if let Some(ref cn) = company_name {
                    additional.insert("company_name".into(), json!(cn));
                }
                if let Some(ref cd) = company_domain {
                    additional.insert("company_domain".into(), json!(cd));
                }
            }
        }
        let prev_company_id = existing.as_ref().and_then(|(_, cid)| *cid);
        if let Some((id, _)) = existing {
            sqlx::query("UPDATE contacts SET name=COALESCE($1,name),email=COALESCE($2,email),phone_number=COALESCE($3,phone_number),identifier=COALESCE($4,identifier),company_id=COALESCE($5,company_id),additional_attributes=COALESCE(additional_attributes,'{}'::jsonb)||$6,custom_attributes=COALESCE(custom_attributes,'{}'::jsonb)||$7,updated_at=$8 WHERE account_id=$9 AND id=$10")
                .bind(name).bind(email).bind(phone).bind(identifier).bind(new_company_id).bind(json!(additional)).bind(json!(attrs)).bind(now()).bind(account_id).bind(id).execute(&mut *tx).await?;
        } else {
            sqlx::query("INSERT INTO contacts (name,email,phone_number,identifier,account_id,company_id,additional_attributes,custom_attributes,created_at,updated_at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$9)")
                .bind(name).bind(email).bind(phone).bind(identifier).bind(account_id).bind(new_company_id).bind(json!(additional)).bind(json!(attrs)).bind(now()).execute(&mut *tx).await?;
        }
        if let Some(cid) = new_company_id {
            crate::companies::update_company_counts(
                &mut tx,
                account_id,
                prev_company_id,
                Some(cid),
            )
            .await?;
        }
        count += 1;
    }
    tx.commit().await?;
    Ok(Json(json!({"processed_records":count})))
}

async fn attachments(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(params): Query<ContactsQuery>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id = $1 AND id = $2)",
    )
    .bind(account_id)
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    if !exists {
        return Err(ApiError::not_found());
    }
    let scope = au.custom_scope_sql("$3");
    let base = format!(
        "FROM attachments a JOIN messages m ON m.id = a.message_id JOIN conversations c ON c.id = m.conversation_id WHERE c.account_id = $1 AND c.contact_id = $2 AND ($4 OR c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = $3)) AND ({scope})"
    );
    let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) {base}"))
        .bind(account_id)
        .bind(id)
        .bind(user.id)
        .bind(au.is_admin())
        .fetch_one(&st.db)
        .await?;
    let rows: Vec<(i64, i64, i32, NaiveDateTime)> = sqlx::query_as(&format!("SELECT a.id::bigint, m.id::bigint, c.display_id, m.created_at {base} ORDER BY a.created_at DESC, a.id DESC LIMIT 100 OFFSET $5"))
        .bind(account_id).bind(id).bind(user.id).bind(au.is_admin())
        .bind((params.page.unwrap_or(1).max(1) - 1) * 100).fetch_all(&st.db).await?;
    let mut payload = Vec::new();
    for (attachment_id, message_id, conversation_id, created_at) in rows {
        for mut item in crate::storage::attachments_json(&st.db, message_id).await {
            if item["id"].as_i64() == Some(attachment_id) {
                item["conversation_id"] = json!(conversation_id);
                item["created_at"] = json!(created_at.and_utc().timestamp());
                payload.push(item);
            }
        }
    }
    Ok(Json(
        json!({"meta": {"total_count": count}, "payload": payload}),
    ))
}

#[derive(Debug, Deserialize, Default)]
struct ContactsQuery {
    page: Option<i64>,
    sort: Option<String>,
    include_contact_inboxes: Option<Value>,
    q: Option<String>,
    #[serde(default)]
    labels: Option<Value>,
}

fn parse_include_inboxes(v: Option<&Value>) -> bool {
    match v {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s != "false",
        _ => true,
    }
}

#[allow(dead_code)]
#[derive(Debug, sqlx::FromRow)]
struct ContactRow {
    id: i32,
    name: Option<String>,
    email: Option<String>,
    phone_number: Option<String>,
    account_id: i32,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    additional_attributes: Option<Value>,
    identifier: Option<String>,
    custom_attributes: Option<Value>,
    last_activity_at: Option<NaiveDateTime>,
    blocked: bool,
    company_id: Option<i64>,
}

#[derive(Debug, sqlx::FromRow)]
struct ContactInboxRow {
    source_id: String,
    inbox_id: i32,
    inbox_name: String,
    inbox_channel_type: Option<String>,
}

async fn fetch_contact_inboxes(db: &PgPool, contact_id: i64, au: &AccountUser) -> Vec<Value> {
    let rows = sqlx::query_as::<_, ContactInboxRow>(
        &format!("SELECT ci.source_id, i.id AS inbox_id, i.name AS inbox_name, i.channel_type AS inbox_channel_type
         FROM contact_inboxes ci
         JOIN contacts ct ON ct.id = ci.contact_id AND ct.account_id = $2
         JOIN inboxes i ON i.id = ci.inbox_id AND i.account_id = $2
         WHERE ci.contact_id = $1
           AND ($3 OR EXISTS (SELECT 1 FROM inbox_members im WHERE im.inbox_id = i.id AND im.user_id = $4))
           AND ($5 OR EXISTS (SELECT 1 FROM conversations c WHERE c.account_id = $2 AND c.contact_inbox_id = ci.id AND {}))
         ORDER BY ci.id ASC", au.custom_scope_sql("$4"))
    )
    .bind(contact_id)
    .bind(au.account_id)
    .bind(au.is_admin())
    .bind(au.user_id)
    .bind(unrestricted_contact_inboxes(au))
    .fetch_all(db)
    .await
    .unwrap_or_default();

    rows.into_iter()
        .map(|r| {
            json!({
                "source_id": r.source_id,
                "inbox": {
                    "id": r.inbox_id,
                    "name": r.inbox_name,
                    "channel_type": r.inbox_channel_type.unwrap_or_default(),
                    "avatar_url": "",
                    "channel_id": null,
                    "provider": null
                }
            })
        })
        .collect()
}

fn unrestricted_contact_inboxes(au: &AccountUser) -> bool {
    au.is_admin()
        || au.custom_perms.as_ref().is_none_or(|permissions| {
            permissions
                .iter()
                .any(|permission| permission == "conversation_manage")
        })
}

async fn require_contact_inbox_scope(
    db: &PgPool,
    au: &AccountUser,
    contact_id: i64,
    inbox_id: i64,
) -> Result<(), ApiError> {
    if unrestricted_contact_inboxes(au) {
        return Ok(());
    }
    let visible: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM conversations c WHERE c.account_id = $1 AND c.contact_id = $2 AND c.inbox_id = $3 AND $4::bigint IS NOT NULL AND {})",
        au.custom_scope_sql("$4")
    ))
    .bind(au.account_id)
    .bind(contact_id)
    .bind(inbox_id)
    .bind(au.user_id)
    .fetch_one(db)
    .await?;
    if !visible {
        return Err(ApiError::not_found());
    }
    Ok(())
}

fn contact_to_json(c: &ContactRow, inboxes: Option<Vec<Value>>) -> Value {
    let mut obj = json!({
        "additional_attributes": c.additional_attributes.clone().unwrap_or_else(|| json!({})),
        "availability_status": "offline",
        "email": c.email,
        "id": c.id,
        "name": c.name.clone().unwrap_or_default(),
        "phone_number": c.phone_number,
        "blocked": c.blocked,
        "identifier": c.identifier,
        "thumbnail": "",
        "custom_attributes": c.custom_attributes.clone().unwrap_or_else(|| json!({})),
        "created_at": ts(Some(c.created_at)),
    });

    if let Some(la) = c.last_activity_at {
        obj.as_object_mut()
            .unwrap()
            .insert("last_activity_at".into(), json!(ts(Some(la))));
    } else {
        obj.as_object_mut()
            .unwrap()
            .insert("last_activity_at".into(), Value::Null);
    }

    if let Some(ci) = c.company_id {
        obj.as_object_mut()
            .unwrap()
            .insert("company_id".into(), json!(ci));
    }

    if let Some(inboxes_list) = inboxes {
        obj.as_object_mut()
            .unwrap()
            .insert("contact_inboxes".into(), json!(inboxes_list));
    }

    obj
}

async fn build_contact_json(
    db: &PgPool,
    c: &ContactRow,
    include_inboxes: bool,
    au: &AccountUser,
) -> Value {
    let inboxes = if include_inboxes {
        Some(fetch_contact_inboxes(db, c.id as i64, au).await)
    } else {
        None
    };
    // Chatwoot PR #14966: thumbnail is the avatar URL (Chatwoot-uploaded avatars live in active_storage).
    let mut v = contact_to_json(c, inboxes);
    v["thumbnail"] = json!(crate::storage::avatar_url(db, "Contact", c.id as i64).await);
    v
}

fn parse_sort_clause(sort: Option<&str>) -> &'static str {
    match sort {
        Some("email") => "email ASC NULLS LAST, id DESC",
        Some("-email") => "email DESC NULLS LAST, id DESC",
        Some("phone_number") => "phone_number ASC NULLS LAST, id DESC",
        Some("-phone_number") => "phone_number DESC NULLS LAST, id DESC",
        Some("last_activity_at") => "last_activity_at ASC NULLS LAST, id DESC",
        Some("-last_activity_at") => "last_activity_at DESC NULLS LAST, id DESC",
        Some("created_at") => "created_at ASC, id DESC",
        Some("-created_at") => "created_at DESC, id DESC",
        Some("-name") => "name DESC NULLS LAST, id DESC",
        _ => "name ASC NULLS LAST, id DESC",
    }
}

// GET /contacts?page=&sort=&include_contact_inboxes=
async fn index(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(params): Query<ContactsQuery>,
    axum::extract::RawQuery(raw): axum::extract::RawQuery,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let page = params.page.unwrap_or(1).max(1);
    let offset = (page - 1) * RESULTS_PER_PAGE;
    let include_inboxes = parse_include_inboxes(params.include_contact_inboxes.as_ref());
    let order_by = parse_sort_clause(params.sort.as_deref());

    // Check optional label filter: axios sends arrays as `labels[]=a&labels[]=b`; also accept `labels=a`.
    let from_raw: Vec<String> = raw
        .as_deref()
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .filter(|(k, v)| (k == "labels[]" || k == "labels") && !v.trim().is_empty())
                .map(|(_, v)| v.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    let label_filter = if !from_raw.is_empty() {
        Some(from_raw)
    } else {
        match &params.labels {
            Some(Value::String(s)) if !s.trim().is_empty() => Some(vec![s.trim().to_string()]),
            Some(Value::Array(arr)) => {
                let list: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect();
                if list.is_empty() { None } else { Some(list) }
            }
            _ => None,
        }
    };

    let (contacts, count): (Vec<ContactRow>, i64) = if let Some(labels) = label_filter {
        let count: (i64,) = sqlx::query_as(
            "SELECT COUNT(DISTINCT c.id) FROM contacts c
             JOIN taggings tg ON tg.taggable_type = 'Contact' AND tg.taggable_id = c.id AND tg.context = 'labels'
             JOIN tags t ON t.id = tg.tag_id
             WHERE c.account_id = $1 AND t.name = ANY($2)"
        )
        .bind(account_id)
        .bind(&labels)
        .fetch_one(&st.db)
        .await?;

        let sql = format!(
            "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                    additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
             FROM contacts
             WHERE account_id = $1 AND id IN (
               SELECT tg.taggable_id FROM taggings tg JOIN tags t ON t.id = tg.tag_id
               WHERE tg.taggable_type = 'Contact' AND tg.context = 'labels' AND t.name = ANY($2))
             ORDER BY {order_by}
             LIMIT $3 OFFSET $4"
        );
        let rows = sqlx::query_as::<_, ContactRow>(&sql)
            .bind(account_id)
            .bind(&labels)
            .bind(RESULTS_PER_PAGE)
            .bind(offset)
            .fetch_all(&st.db)
            .await?;
        (rows, count.0)
    } else {
        let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM contacts WHERE account_id = $1")
            .bind(account_id)
            .fetch_one(&st.db)
            .await?;

        let sql = format!(
            "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                    additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
             FROM contacts
             WHERE account_id = $1
             ORDER BY {order_by}
             LIMIT $2 OFFSET $3"
        );
        let rows = sqlx::query_as::<_, ContactRow>(&sql)
            .bind(account_id)
            .bind(RESULTS_PER_PAGE)
            .bind(offset)
            .fetch_all(&st.db)
            .await?;
        (rows, count.0)
    };

    let mut payload = Vec::with_capacity(contacts.len());
    for c in &contacts {
        payload.push(build_contact_json(&st.db, c, include_inboxes, &au).await);
    }

    Ok(Json(json!({
        "meta": {
            "count": count,
            "current_page": page
        },
        "payload": payload
    })))
}

// GET /contacts/search?q=
async fn search(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(params): Query<ContactsQuery>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let q = match params.q.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => s,
        _ => return Err(ApiError::bad("Specify search string with parameter q")),
    };

    let page = params.page.unwrap_or(1).max(1);
    let offset = (page - 1) * RESULTS_PER_PAGE;
    let include_inboxes = parse_include_inboxes(params.include_contact_inboxes.as_ref());
    let order_by = parse_sort_clause(params.sort.as_deref());
    let pattern = format!("%{q}%");

    // Fetch limit + 1 to detect has_more
    let sql = format!(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts
         WHERE account_id = $1 AND (
             name ILIKE $2 OR email ILIKE $2 OR phone_number ILIKE $2 OR identifier ILIKE $2
         )
         ORDER BY {order_by}
         LIMIT $3 OFFSET $4"
    );

    let mut rows = sqlx::query_as::<_, ContactRow>(&sql)
        .bind(account_id)
        .bind(&pattern)
        .bind(RESULTS_PER_PAGE + 1)
        .bind(offset)
        .fetch_all(&st.db)
        .await?;

    let has_more = rows.len() > RESULTS_PER_PAGE as usize;
    if has_more {
        rows.truncate(RESULTS_PER_PAGE as usize);
    }
    let count = rows.len();

    let mut payload = Vec::with_capacity(rows.len());
    for c in &rows {
        payload.push(build_contact_json(&st.db, c, include_inboxes, &au).await);
    }

    Ok(Json(json!({
        "meta": {
            "count": count,
            "current_page": page,
            "has_more": has_more
        },
        "payload": payload
    })))
}

// GET /contacts/active
async fn active(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(params): Query<ContactsQuery>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let page = params.page.unwrap_or(1).max(1);
    // mirrors ContactsController#active: contacts with a live widget presence
    let ids = crate::cable::presence_snapshot().online_contact_ids(account_id);
    let include_inboxes = parse_include_inboxes(params.include_contact_inboxes.as_ref());
    let sql = format!(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts WHERE account_id = $1 AND id = ANY($2)
         ORDER BY {} LIMIT $3 OFFSET $4",
        parse_sort_clause(params.sort.as_deref())
    );
    let rows = sqlx::query_as::<_, ContactRow>(&sql)
        .bind(account_id)
        .bind(&ids)
        .bind(RESULTS_PER_PAGE)
        .bind((page - 1) * RESULTS_PER_PAGE)
        .fetch_all(&st.db)
        .await?;
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM contacts WHERE account_id = $1 AND id = ANY($2)")
            .bind(account_id)
            .bind(&ids)
            .fetch_one(&st.db)
            .await?;
    let mut payload = Vec::with_capacity(rows.len());
    for c in &rows {
        payload.push(build_contact_json(&st.db, c, include_inboxes, &au).await);
    }
    Ok(Json(json!({
        "meta": {
            "count": count,
            "current_page": page
        },
        "payload": payload
    })))
}

#[allow(dead_code)]
#[derive(Debug, Deserialize)]
pub(crate) struct FilterPayloadItem {
    pub(crate) attribute_key: String,
    pub(crate) filter_operator: String,
    pub(crate) values: Option<Vec<Value>>,
    pub(crate) custom_attribute_type: Option<String>,
    #[serde(default)]
    pub(crate) query_operator: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FilterBody {
    payload: Option<Vec<FilterPayloadItem>>,
}

#[derive(Deserialize)]
struct InboxFilter {
    inbox_id: i64,
    source_id: String,
}

async fn filter_contact_inbox(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<InboxFilter>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM inboxes WHERE account_id = $1 AND id = $2)",
    )
    .bind(account_id)
    .bind(body.inbox_id)
    .fetch_one(&st.db)
    .await?;
    if !exists {
        return Err(ApiError::not_found());
    }
    if !au.is_admin() {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM inbox_members WHERE user_id = $1 AND inbox_id = $2)",
        )
        .bind(user.id)
        .bind(body.inbox_id)
        .fetch_one(&st.db)
        .await?;
        if !member {
            return Err(ApiError::forbidden());
        }
    }
    let contact: Option<ContactRow> = sqlx::query_as("SELECT c.id, c.name, c.email, c.phone_number, c.account_id, c.created_at, c.updated_at, c.additional_attributes, c.identifier, c.custom_attributes, c.last_activity_at, c.blocked, c.company_id FROM contacts c JOIN contact_inboxes ci ON ci.contact_id = c.id WHERE c.account_id = $1 AND ci.inbox_id = $2 AND ci.source_id = $3 LIMIT 1")
        .bind(account_id).bind(body.inbox_id).bind(body.source_id).fetch_optional(&st.db).await?;
    let contact = contact.ok_or_else(ApiError::not_found)?;
    require_contact_inbox_scope(&st.db, &au, contact.id as i64, body.inbox_id).await?;
    Ok(Json(build_contact_json(&st.db, &contact, true, &au).await))
}

pub(crate) async fn build_contact_filter_where(
    db: &PgPool,
    account_id: i64,
    filters: &[FilterPayloadItem],
) -> Result<(String, Vec<String>), ApiError> {
    let mut conditions = Vec::new();
    let mut binds: Vec<String> = Vec::new();

    let mut previous_operator = "AND";
    for f in filters {
        let col = match f.attribute_key.as_str() {
            "name" => "name",
            "email" => "email",
            "phone_number" => "phone_number",
            "identifier" => "identifier",
            "country_code" => "additional_attributes->>'country_code'",
            "city" => "additional_attributes->>'city'",
            "company" | "company_name" => "additional_attributes->>'company_name'",
            "created_at" => "created_at::text",
            "last_activity_at" => "last_activity_at::text",
            "blocked" => "blocked::text",
            "labels" => {
                "(SELECT string_agg(t.name, ',') FROM taggings tg JOIN tags t ON t.id = tg.tag_id WHERE tg.taggable_type = 'Contact' AND tg.context = 'labels' AND tg.taggable_id = contacts.id)"
            }
            _ => {
                let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM custom_attribute_definitions WHERE account_id = $1 AND attribute_model = 1 AND attribute_key = $2)")
                    .bind(account_id).bind(&f.attribute_key).fetch_one(db).await?;
                if !exists {
                    return Err(ApiError::bad("Invalid attribute"));
                }
                binds.push(f.attribute_key.clone());
                // Key is bound, never inserted into SQL.
                "custom_attributes->>$CUSTOM_KEY"
            }
        };
        let col = col.replace("$CUSTOM_KEY", &format!("${}", binds.len() + 1));
        let start = conditions.len();

        let val = f.values.as_ref().and_then(|v| v.first()).and_then(|v| {
            if let Some(s) = v.as_str() {
                Some(s.to_string())
            } else if v.is_null() {
                None
            } else {
                Some(v.to_string())
            }
        });

        match f.filter_operator.as_str() {
            "equal_to" => {
                if let Some(v) = val {
                    binds.push(v);
                    conditions.push(format!("{col} = ${}", binds.len() + 1));
                }
            }
            "not_equal_to" => {
                if let Some(v) = val {
                    binds.push(v);
                    conditions.push(format!("{col} != ${}", binds.len() + 1));
                }
            }
            "contains" => {
                if let Some(v) = val {
                    binds.push(format!(
                        "%{}%",
                        v.replace('\\', "\\\\")
                            .replace('%', "\\%")
                            .replace('_', "\\_")
                    ));
                    conditions.push(format!("{col} ILIKE ${}", binds.len() + 1));
                }
            }
            "does_not_contain" => {
                if let Some(v) = val {
                    binds.push(format!(
                        "%{}%",
                        v.replace('\\', "\\\\")
                            .replace('%', "\\%")
                            .replace('_', "\\_")
                    ));
                    conditions.push(format!("{col} NOT ILIKE ${}", binds.len() + 1));
                }
            }
            // chatwoot#15926: no value needed. `col` is from the whitelist above, never user input.
            "is_present" => conditions.push(format!("({col} IS NOT NULL AND {col} <> '')")),
            "is_not_present" => conditions.push(format!("({col} IS NULL OR {col} = '')")),
            "is_greater_than" | "is_less_than" | "days_before" => {
                let mut value = val.ok_or_else(|| ApiError::bad("Filter value required"))?;
                if f.filter_operator == "days_before" {
                    let days: i64 = value.parse().map_err(|_| ApiError::bad("Invalid days"))?;
                    let date = chrono::Utc::now()
                        .date_naive()
                        .checked_sub_signed(
                            chrono::Duration::try_days(days)
                                .ok_or_else(|| ApiError::bad("Invalid days"))?,
                        )
                        .ok_or_else(|| ApiError::bad("Invalid days"))?;
                    value = date.to_string();
                }
                binds.push(value);
                let op = if f.filter_operator == "is_greater_than" {
                    ">"
                } else if f.filter_operator == "is_less_than" {
                    "<"
                } else {
                    "="
                };
                let expr = if f.filter_operator == "days_before" {
                    format!("left({col}, 10)")
                } else {
                    col.clone()
                };
                conditions.push(format!("{expr} {op} ${}", binds.len() + 1));
            }
            _ => return Err(ApiError::bad("Invalid operator")),
        }
        if conditions.len() == start {
            return Err(ApiError::bad("Filter value required"));
        }
        if start > 0 {
            conditions.insert(start, previous_operator.to_string());
        }
        previous_operator = match f.query_operator.as_deref() {
            None | Some("") | Some("AND") | Some("and") => "AND",
            Some("OR") | Some("or") => "OR",
            _ => return Err(ApiError::bad("Invalid query operator")),
        };
    }

    let where_clause = if conditions.is_empty() {
        String::new()
    } else {
        format!("AND ({})", conditions.join(" "))
    };
    Ok((where_clause, binds))
}

// POST /contacts/filter
async fn filter(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(params): Query<ContactsQuery>,
    Json(body): Json<FilterBody>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let page = params.page.unwrap_or(1).max(1);
    let offset = (page - 1) * RESULTS_PER_PAGE;
    let include_inboxes = parse_include_inboxes(params.include_contact_inboxes.as_ref());
    let order_by = parse_sort_clause(params.sort.as_deref());

    let filters = body.payload.unwrap_or_default();
    let (where_clause, binds) = build_contact_filter_where(&st.db, account_id, &filters).await?;

    let count_sql = format!("SELECT COUNT(*) FROM contacts WHERE account_id = $1 {where_clause}");
    let mut count_query = sqlx::query_scalar::<_, i64>(&count_sql).bind(account_id);
    for b in &binds {
        count_query = count_query.bind(b);
    }
    let count = count_query.fetch_one(&st.db).await?;

    let select_sql = format!(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts
         WHERE account_id = $1 {where_clause}
         ORDER BY {order_by}
         LIMIT ${} OFFSET ${}",
        binds.len() + 2,
        binds.len() + 3
    );

    let mut select_query = sqlx::query_as::<_, ContactRow>(&select_sql).bind(account_id);
    for b in &binds {
        select_query = select_query.bind(b);
    }
    select_query = select_query.bind(RESULTS_PER_PAGE).bind(offset);

    let rows = select_query.fetch_all(&st.db).await?;

    let mut payload = Vec::with_capacity(rows.len());
    for c in &rows {
        payload.push(build_contact_json(&st.db, c, include_inboxes, &au).await);
    }

    Ok(Json(json!({
        "meta": {
            "count": count,
            "current_page": page
        },
        "payload": payload
    })))
}

// GET /contacts/{id}
async fn show(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(params): Query<ContactsQuery>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let include_inboxes = parse_include_inboxes(params.include_contact_inboxes.as_ref());

    let contact = sqlx::query_as::<_, ContactRow>(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts WHERE account_id = $1 AND id = $2"
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let payload = build_contact_json(&st.db, &contact, include_inboxes, &au).await;
    Ok(Json(json!({ "payload": payload })))
}

#[derive(Debug, Deserialize, Default)]
struct CreateContactBody {
    name: Option<String>,
    email: Option<String>,
    phone_number: Option<String>,
    identifier: Option<String>,
    additional_attributes: Option<Value>,
    custom_attributes: Option<Value>,
    inbox_id: Option<i64>,
    source_id: Option<String>,
}

/// 422 naming the conflicting attribute and the existing contact id (chatwoot#15917).
fn conflict(message: &str, attribute: &str, existing_id: i32) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({
            "message": message,
            "attributes": [attribute],
            "data": { "id": existing_id }
        })),
    )
        .into_response()
}

/// Channels where a `source_id` held by another contact is moved aside instead of rejected
/// (Chatwoot `ContactInboxBuilder#allowed_channels?`).
fn reclaimable_source_id(channel_type: &str) -> bool {
    matches!(
        channel_type,
        "Channel::Email" | "Channel::Sms" | "Channel::TwilioSms" | "Channel::Whatsapp"
    )
}

/// Chatwoot `ContactInboxBuilder#generate_source_id`.
fn generate_source_id(
    channel_type: &str,
    twilio_whatsapp: bool,
    email: Option<&str>,
    phone: Option<&str>,
) -> Result<String, ApiError> {
    let phone = || {
        phone.filter(|p| !p.trim().is_empty()).ok_or_else(|| {
            ApiError::bad("param is missing or the value is empty: contact phone number")
        })
    };
    Ok(match channel_type {
        "Channel::Whatsapp" => phone()?.replace('+', ""),
        "Channel::TwilioSms" if twilio_whatsapp => format!("whatsapp:{}", phone()?),
        "Channel::TwilioSms" | "Channel::Sms" => phone()?.to_owned(),
        "Channel::Email" => email
            .filter(|e| !e.trim().is_empty())
            .ok_or_else(|| ApiError::bad("param is missing or the value is empty: contact email"))?
            .to_owned(),
        "Channel::Api" | "Channel::WebWidget" => uuid::Uuid::new_v4().to_string(),
        other => {
            return Err(ApiError::bad(format!(
                "Unsupported operation for this channel: {other}"
            )));
        }
    })
}

/// Port of Chatwoot `ContactInboxBuilder`: finds or creates the contact inbox of a contact,
/// generating the channel's `source_id` when none is given. Returns `(id, source_id)`.
pub(crate) async fn build_contact_inbox(
    db: &mut sqlx::PgConnection,
    account_id: i64,
    contact_id: i64,
    inbox_id: i64,
    source_id: Option<&str>,
) -> Result<(i64, String), ApiError> {
    let (channel_type, twilio_medium): (String, Option<i32>) = sqlx::query_as(
        "SELECT i.channel_type, t.medium FROM inboxes i
         LEFT JOIN channel_twilio_sms t ON i.channel_type = 'Channel::TwilioSms' AND t.id = i.channel_id
         WHERE i.id = $1 AND i.account_id = $2",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let (email, phone): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT email, phone_number FROM contacts WHERE id = $1 AND account_id = $2",
    )
    .bind(contact_id)
    .bind(account_id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let source = match source_id.filter(|s| !s.trim().is_empty()) {
        Some(s) => s.to_owned(),
        None => generate_source_id(
            &channel_type,
            twilio_medium == Some(1),
            email.as_deref(),
            phone.as_deref(),
        )?,
    };
    for _ in 0..3 {
        let inserted: Option<i64> = sqlx::query_scalar(
            "INSERT INTO contact_inboxes (contact_id, inbox_id, source_id, pubsub_token, created_at, updated_at)
             VALUES ($1, $2, $3, $4, now(), now())
             ON CONFLICT (inbox_id, source_id) DO NOTHING RETURNING id::bigint",
        )
        .bind(contact_id)
        .bind(inbox_id)
        .bind(&source)
        .bind(uuid::Uuid::new_v4().simple().to_string())
        .fetch_optional(&mut *db)
        .await?;
        if let Some(id) = inserted {
            return Ok((id, source));
        }
        let holder: Option<(i64, i64)> = sqlx::query_as(
            "SELECT id::bigint, contact_id::bigint FROM contact_inboxes WHERE inbox_id = $1 AND source_id = $2",
        )
        .bind(inbox_id)
        .bind(&source)
        .fetch_optional(&mut *db)
        .await?;
        let Some((id, holder_contact)) = holder else {
            continue;
        };
        if holder_contact == contact_id {
            return Ok((id, source));
        }
        if !reclaimable_source_id(&channel_type) {
            break;
        }
        // The phone/email moved to this contact (edit or merge): move the stale session aside.
        let salt = uuid::Uuid::new_v4().as_u128();
        let moved = if channel_type == "Channel::Email" {
            format!("{}{source}", salt % 10)
        } else {
            format!("whatsapp:{source}{}", salt % 100)
        };
        sqlx::query("UPDATE contact_inboxes SET source_id = $1, updated_at = now() WHERE id = $2 AND inbox_id = $3")
            .bind(moved)
            .bind(id)
            .bind(inbox_id)
            .execute(&mut *db)
            .await?;
    }
    Err(ApiError::bad("Source id has already been taken"))
}

// POST /contacts
async fn create(
    Path(account_id): Path<i64>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<CreateContactBody>,
) -> Result<Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    if body.inbox_id.is_some() && !unrestricted_contact_inboxes(&au) {
        return Err(ApiError::not_found());
    }

    // Chatwoot #15453 / PR #15496: check-then-insert raced, so two concurrent creates with the same phone
    // (or email/identifier) both passed. Serialize creates per account; schema is Chatwoot's, no new index.
    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pulsar_contact_create'), $1::int)")
        .bind(account_id as i32)
        .execute(&mut *tx)
        .await?;

    // Uniqueness per account. Lookups are scoped to account_id, so only same-account contacts are named.
    let norm_email = body
        .email
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if let Some(e) = norm_email {
        let exists: Option<(i32,)> = sqlx::query_as(
            "SELECT id FROM contacts WHERE account_id = $1 AND lower(email) = lower($2) LIMIT 1",
        )
        .bind(account_id)
        .bind(e)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((id,)) = exists {
            return Ok(conflict("Email has already been taken", "email", id));
        }
    }

    let norm_phone = body
        .phone_number
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(p) = norm_phone {
        let exists: Option<(i32,)> = sqlx::query_as(
            "SELECT id FROM contacts WHERE account_id = $1 AND phone_number = $2 LIMIT 1",
        )
        .bind(account_id)
        .bind(p)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((id,)) = exists {
            return Ok(conflict(
                "Phone number has already been taken",
                "phone_number",
                id,
            ));
        }
    }

    let norm_identifier = body
        .identifier
        .as_ref()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if let Some(ident) = norm_identifier {
        let exists: Option<(i32,)> = sqlx::query_as(
            "SELECT id FROM contacts WHERE account_id = $1 AND identifier = $2 LIMIT 1",
        )
        .bind(account_id)
        .bind(ident)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((id,)) = exists {
            return Ok(conflict(
                "Identifier has already been taken",
                "identifier",
                id,
            ));
        }
    }

    let name = body.name.unwrap_or_default();
    let additional_attributes = body.additional_attributes.unwrap_or_else(|| json!({}));
    let custom_attributes = body.custom_attributes.unwrap_or_else(|| json!({}));
    let created_at = now();

    let row = sqlx::query_as::<_, ContactRow>(
        "INSERT INTO contacts (name, email, phone_number, account_id, created_at, updated_at,
                               additional_attributes, identifier, custom_attributes, last_activity_at)
         VALUES ($1, $2, $3, $4, $5, $5, $6, $7, $8, $5)
         RETURNING id, name, email, phone_number, account_id, created_at, updated_at,
                   additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id"
    )
    .bind(&name)
    .bind(norm_email)
    .bind(body.phone_number.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(account_id)
    .bind(created_at)
    .bind(&additional_attributes)
    .bind(norm_identifier)
    .bind(&custom_attributes)
    .fetch_one(&mut *tx)
    .await?;

    let mut contact_inbox_payload = json!({
        "inbox": Value::Null,
        "source_id": Value::Null
    });

    if let Some(inbox_id) = body.inbox_id {
        if !au.is_admin()
            && !crate::conversations::is_inbox_member(&st.db, inbox_id, user.id).await?
        {
            return Err(ApiError::not_found());
        }
        let inbox: Option<(i32, String, Option<String>)> = sqlx::query_as(
            "SELECT id, name, channel_type FROM inboxes WHERE account_id = $1 AND id = $2",
        )
        .bind(account_id)
        .bind(inbox_id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some((iid, iname, ichannel)) = inbox {
            let (_, source_id) = build_contact_inbox(
                &mut tx,
                account_id,
                row.id as i64,
                inbox_id,
                body.source_id.as_deref(),
            )
            .await?;

            contact_inbox_payload = json!({
                "source_id": source_id,
                "inbox": {
                    "id": iid,
                    "name": iname,
                    "channel_type": ichannel.unwrap_or_default(),
                    "avatar_url": "",
                    "channel_id": null,
                    "provider": null
                }
            });
        }
    }
    tx.commit().await?;

    let contact_json = build_contact_json(&st.db, &row, true, &au).await;
    st.hub.to_account(
        account_id,
        "contact.created",
        build_contact_json(&st.db, &row, false, &au).await,
    );

    Ok(Json(json!({
        "payload": {
            "contact": contact_json,
            "contact_inbox": contact_inbox_payload
        }
    }))
    .into_response())
}

#[derive(Debug, Deserialize, Default)]
struct UpdateContactBody {
    name: Option<String>,
    email: Option<Value>,
    phone_number: Option<Value>,
    identifier: Option<Value>,
    blocked: Option<bool>,
    additional_attributes: Option<Value>,
    custom_attributes: Option<Value>,
}

// PATCH/PUT /contacts/{id}
async fn update(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<UpdateContactBody>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;

    let existing = sqlx::query_as::<_, ContactRow>(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts WHERE account_id = $1 AND id = $2"
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let new_email = match body.email {
        Some(Value::String(s)) => {
            let s = s.trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
        Some(Value::Null) => None,
        Some(_) => existing.email.clone(),
        None => existing.email.clone(),
    };

    if let Some(ref e) = new_email {
        let conflict: Option<(i32,)> = sqlx::query_as(
            "SELECT id FROM contacts WHERE account_id = $1 AND lower(email) = lower($2) AND id != $3"
        )
        .bind(account_id)
        .bind(e)
        .bind(id)
        .fetch_optional(&st.db)
        .await?;

        if conflict.is_some() {
            return Err(ApiError::bad("Email has already been taken"));
        }
    }

    let new_identifier = match body.identifier {
        Some(Value::String(s)) => {
            let s = s.trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
        Some(Value::Null) => None,
        Some(_) => existing.identifier.clone(),
        None => existing.identifier.clone(),
    };

    if let Some(ref ident) = new_identifier {
        let conflict: Option<(i32,)> = sqlx::query_as(
            "SELECT id FROM contacts WHERE account_id = $1 AND identifier = $2 AND id != $3",
        )
        .bind(account_id)
        .bind(ident)
        .bind(id)
        .fetch_optional(&st.db)
        .await?;

        if conflict.is_some() {
            return Err(ApiError::bad("Identifier has already been taken"));
        }
    }

    let new_phone = match body.phone_number {
        Some(Value::String(s)) => {
            let s = s.trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
        Some(Value::Null) => None,
        Some(_) => existing.phone_number.clone(),
        None => existing.phone_number.clone(),
    };

    let new_name = body
        .name
        .unwrap_or_else(|| existing.name.clone().unwrap_or_default());
    let new_blocked = body.blocked.unwrap_or(existing.blocked);

    // Merge additional_attributes and custom_attributes like Rails
    let mut add_attr = existing.additional_attributes.unwrap_or_else(|| json!({}));
    if let Some(Value::Object(map)) = body.additional_attributes {
        if let Some(dest) = add_attr.as_object_mut() {
            for (k, v) in map {
                dest.insert(k, v);
            }
        }
    }

    let mut cust_attr = existing.custom_attributes.unwrap_or_else(|| json!({}));
    if let Some(Value::Object(map)) = body.custom_attributes {
        if let Some(dest) = cust_attr.as_object_mut() {
            for (k, v) in map {
                dest.insert(k, v);
            }
        }
    }

    let updated_at = now();

    let updated_row = sqlx::query_as::<_, ContactRow>(
        "UPDATE contacts
         SET name = $1, email = $2, phone_number = $3, identifier = $4, blocked = $5,
             additional_attributes = $6, custom_attributes = $7, updated_at = $8
         WHERE account_id = $9 AND id = $10
         RETURNING id, name, email, phone_number, account_id, created_at, updated_at,
                   additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id"
    )
    .bind(&new_name)
    .bind(&new_email)
    .bind(&new_phone)
    .bind(&new_identifier)
    .bind(new_blocked)
    .bind(&add_attr)
    .bind(&cust_attr)
    .bind(updated_at)
    .bind(account_id)
    .bind(id)
    .fetch_one(&st.db)
    .await?;

    let contact_json = build_contact_json(&st.db, &updated_row, true, &au).await;
    st.hub.to_account(
        account_id,
        "contact.updated",
        build_contact_json(&st.db, &updated_row, false, &au).await,
    );

    Ok(Json(json!({ "payload": contact_json })))
}

// DELETE /contacts/{id} (admin only)
async fn destroy(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;

    let contact = sqlx::query_as::<_, ContactRow>(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts WHERE account_id = $1 AND id = $2"
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let contact_json = build_contact_json(&st.db, &contact, false, &au).await;

    // Delete contact inboxes, notes, taggings, and contact
    sqlx::query("DELETE FROM contact_inboxes WHERE contact_id = $1")
        .bind(id)
        .execute(&st.db)
        .await?;
    sqlx::query("DELETE FROM notes WHERE account_id = $1 AND contact_id = $2")
        .bind(account_id)
        .bind(id)
        .execute(&st.db)
        .await?;
    sqlx::query("DELETE FROM taggings WHERE taggable_type = 'Contact' AND taggable_id = $1")
        .bind(id)
        .execute(&st.db)
        .await?;
    sqlx::query("DELETE FROM contacts WHERE account_id = $1 AND id = $2")
        .bind(account_id)
        .bind(id)
        .execute(&st.db)
        .await?;

    st.hub
        .to_account(account_id, "contact.deleted", contact_json);

    Ok(Json(json!({ "message": "Contact deleted successfully" })))
}

// POST /contacts/{id}/destroy_custom_attributes
#[derive(Debug, Deserialize)]
struct DestroyCustomAttributesBody {
    custom_attributes: Vec<String>,
}

async fn destroy_custom_attributes(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<DestroyCustomAttributesBody>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;

    let existing: Option<(Option<Value>,)> =
        sqlx::query_as("SELECT custom_attributes FROM contacts WHERE account_id = $1 AND id = $2")
            .bind(account_id)
            .bind(id)
            .fetch_optional(&st.db)
            .await?;

    let (mut cust_attr,) = existing.ok_or_else(ApiError::not_found)?;
    let mut attr_obj = cust_attr.take().unwrap_or_else(|| json!({}));
    if let Some(map) = attr_obj.as_object_mut() {
        for k in body.custom_attributes {
            map.remove(&k);
        }
    }

    sqlx::query("UPDATE contacts SET custom_attributes = $1, updated_at = $2 WHERE account_id = $3 AND id = $4")
        .bind(&attr_obj)
        .bind(now())
        .bind(account_id)
        .bind(id)
        .execute(&st.db)
        .await?;

    Ok(Json(json!({ "message": "Custom attributes deleted" })))
}

// DELETE /contacts/{id}/avatar
async fn destroy_avatar(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;
    let exists: Option<i64> =
        sqlx::query_scalar("SELECT id::bigint FROM contacts WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(account_id)
            .fetch_optional(&st.db)
            .await?;
    if exists.is_none() {
        return Err(ApiError::not_found());
    }
    crate::storage::remove_avatar(&st.db, "Contact", id).await?;
    Ok(Json(json!({ "message": "Avatar deleted" })))
}

#[derive(Deserialize, Default)]
struct ContactConversationsQuery {
    conversation_id: Option<i64>,
}

// GET /contacts/{id}/conversations -> {payload:[conversation]}
async fn conversations(
    Path((account_id, id)): Path<(i64, i64)>,
    Query(q): Query<ContactConversationsQuery>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;

    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id = $1 AND id = $2)",
    )
    .bind(account_id)
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    if !exists {
        return Err(ApiError::not_found());
    }

    let scope = au.custom_scope_sql("$4");
    let permitted = format!(
        "c.account_id = $1 AND c.contact_id = $2 \
         AND ($3::bool OR c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = $4)) \
         AND ({scope})"
    );

    let rows: Vec<crate::conversations::Conv> = if let Some(display_id) = q.conversation_id {
        let target: crate::conversations::Conv = sqlx::query_as(&format!(
            "SELECT {} FROM conversations c WHERE {permitted} AND c.display_id = $5 LIMIT 1",
            crate::conversations::CONV_COLS
        ))
        .bind(account_id)
        .bind(id)
        .bind(au.is_admin())
        .bind(au.user_id)
        .bind(display_id)
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(ApiError::not_found)?;

        let older: Option<crate::conversations::Conv> = sqlx::query_as(&format!(
            "SELECT {} FROM conversations c WHERE {permitted} AND (c.created_at, c.id) < ($5, $6)
             ORDER BY c.created_at DESC, c.id DESC LIMIT 1",
            crate::conversations::CONV_COLS
        ))
        .bind(account_id)
        .bind(id)
        .bind(au.is_admin())
        .bind(au.user_id)
        .bind(target.created_at)
        .bind(target.id as i32)
        .fetch_optional(&st.db)
        .await?;

        let newer: Option<crate::conversations::Conv> = sqlx::query_as(&format!(
            "SELECT {} FROM conversations c WHERE {permitted} AND (c.created_at, c.id) > ($5, $6)
             ORDER BY c.created_at ASC, c.id ASC LIMIT 1",
            crate::conversations::CONV_COLS
        ))
        .bind(account_id)
        .bind(id)
        .bind(au.is_admin())
        .bind(au.user_id)
        .bind(target.created_at)
        .bind(target.id as i32)
        .fetch_optional(&st.db)
        .await?;

        [older, Some(target), newer].into_iter().flatten().collect()
    } else {
        sqlx::query_as(&format!(
            "SELECT {} FROM conversations c WHERE {permitted}
             ORDER BY c.last_activity_at DESC, c.id DESC LIMIT 25",
            crate::conversations::CONV_COLS
        ))
        .bind(account_id)
        .bind(id)
        .bind(au.is_admin())
        .bind(au.user_id)
        .fetch_all(&st.db)
        .await?
    };

    let payload = crate::conversations::convs_json_batch(&st.db, account_id, &rows).await;
    Ok(Json(json!({ "payload": payload })))
}

// GET/POST /contacts/{id}/labels -> {payload:[titles]}
async fn labels_index(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;

    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id = $1 AND id = $2)",
    )
    .bind(account_id)
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    if !exists {
        return Err(ApiError::not_found());
    }

    let labels: Vec<String> = sqlx::query_scalar(
        "SELECT t.name FROM tags t
         JOIN taggings tg ON tg.tag_id = t.id
         JOIN contacts c ON c.id = tg.taggable_id AND c.account_id = $2
         WHERE tg.taggable_type = 'Contact' AND tg.taggable_id = $1 AND tg.context = 'labels'
         ORDER BY t.name ASC",
    )
    .bind(id)
    .bind(account_id)
    .fetch_all(&st.db)
    .await?;

    Ok(Json(json!({ "payload": labels })))
}

#[derive(Debug, Deserialize)]
struct LabelsBody {
    labels: Vec<String>,
}

async fn labels_create(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<LabelsBody>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;

    // Verify contact belongs to account
    let exists: Option<(i32,)> =
        sqlx::query_as("SELECT id FROM contacts WHERE account_id = $1 AND id = $2")
            .bind(account_id)
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
    if exists.is_none() {
        return Err(ApiError::not_found());
    }

    // Delete existing contact taggings
    sqlx::query("DELETE FROM taggings WHERE taggable_type = 'Contact' AND taggable_id = $1 AND context = 'labels'")
        .bind(id)
        .execute(&st.db)
        .await?;

    let mut out_labels = Vec::new();
    for label in body.labels {
        let label = label.trim().to_string();
        if label.is_empty() {
            continue;
        }

        // Upsert tag
        let tag_id: i32 = sqlx::query_scalar(
            "INSERT INTO tags (name, taggings_count) VALUES ($1, 0)
             ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name
             RETURNING id",
        )
        .bind(&label)
        .fetch_one(&st.db)
        .await?;

        // Insert tagging
        let tag_now = now();
        sqlx::query(
            "INSERT INTO taggings (tag_id, taggable_type, taggable_id, context, created_at)
             VALUES ($1, 'Contact', $2, 'labels', $3)",
        )
        .bind(tag_id)
        .bind(id)
        .bind(tag_now)
        .execute(&st.db)
        .await?;

        out_labels.push(label);
    }

    st.hub.invalidate_cache(account_id, "label");

    Ok(Json(json!({ "payload": out_labels })))
}

// GET /contacts/{id}/contact_inboxes
async fn contact_inboxes_list(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM contacts WHERE account_id = $1 AND id = $2)",
    )
    .bind(account_id)
    .bind(id)
    .fetch_one(&st.db)
    .await?;
    if !exists {
        return Err(ApiError::not_found());
    }
    let inboxes = fetch_contact_inboxes(&st.db, id, &au).await;
    Ok(Json(json!({ "payload": inboxes })))
}

#[derive(Debug, Deserialize)]
struct CreateContactInboxBody {
    inbox_id: i64,
    source_id: Option<String>,
}

// POST /contacts/{id}/contact_inboxes
async fn contact_inbox_create(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<CreateContactInboxBody>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;

    // Verify contact belongs to account
    let contact_exists: Option<(i32,)> =
        sqlx::query_as("SELECT id FROM contacts WHERE account_id = $1 AND id = $2")
            .bind(account_id)
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
    if contact_exists.is_none() {
        return Err(ApiError::not_found());
    }

    // A WhatsApp source id moves here from its current contact, so the inbox must be the agent's own.
    if !au.is_admin()
        && !crate::conversations::is_inbox_member(&st.db, body.inbox_id, user.id).await?
    {
        return Err(ApiError::not_found());
    }

    let inbox: Option<(i32, String, Option<String>)> = sqlx::query_as(
        "SELECT id, name, channel_type FROM inboxes WHERE account_id = $1 AND id = $2",
    )
    .bind(account_id)
    .bind(body.inbox_id)
    .fetch_optional(&st.db)
    .await?;

    let (iid, iname, ichannel) = inbox.ok_or_else(ApiError::not_found)?;
    require_contact_inbox_scope(&st.db, &au, id, body.inbox_id).await?;
    let mut tx = st.db.begin().await?;
    let (_, source_id) = build_contact_inbox(
        &mut tx,
        account_id,
        id,
        body.inbox_id,
        body.source_id.as_deref(),
    )
    .await?;
    tx.commit().await?;

    Ok(Json(json!({
        "source_id": source_id,
        "inbox": {
            "id": iid,
            "name": iname,
            "channel_type": ichannel.unwrap_or_default(),
            "avatar_url": "",
            "channel_id": null,
            "provider": null
        }
    })))
}

// GET /contacts/{id}/contactable_inboxes
#[derive(Debug, sqlx::FromRow)]
struct InboxSlimRow {
    id: i32,
    name: String,
    channel_type: Option<String>,
}

async fn contactable_inboxes(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;

    let contact = sqlx::query_as::<_, ContactRow>(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts WHERE account_id = $1 AND id = $2"
    )
    .bind(account_id)
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let inboxes = sqlx::query_as::<_, InboxSlimRow>(
        "SELECT id, name, channel_type FROM inboxes i WHERE account_id = $1
           AND ($2 OR EXISTS (SELECT 1 FROM inbox_members m WHERE m.inbox_id = i.id AND m.user_id = $3))
         ORDER BY id ASC",
    )
    .bind(account_id)
    .bind(au.is_admin())
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;

    let mut payload = Vec::new();
    for ib in inboxes {
        let ch_type = ib.channel_type.as_deref().unwrap_or_default();
        let source_id = match ch_type {
            "Channel::Email" => {
                if let Some(ref em) = contact.email {
                    Some(em.clone())
                } else {
                    None
                }
            }
            "Channel::TwilioSms" | "Channel::Sms" => contact.phone_number.clone(),
            "Channel::Whatsapp" => contact.phone_number.as_ref().map(|p| p.replace('+', "")),
            "Channel::Api" => {
                let existing_source: Option<(String,)> = sqlx::query_as(
                    "SELECT source_id FROM contact_inboxes WHERE inbox_id = $1 AND contact_id = $2 ORDER BY id DESC LIMIT 1"
                )
                .bind(ib.id)
                .bind(id)
                .fetch_optional(&st.db)
                .await
                .unwrap_or(None);

                Some(
                    existing_source
                        .map(|r| r.0)
                        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                )
            }
            "Channel::WebWidget" => {
                let existing_source: Option<(String,)> = sqlx::query_as(
                    "SELECT ci.source_id FROM contact_inboxes ci
                     LEFT JOIN conversations c ON c.contact_inbox_id = ci.id
                     WHERE ci.inbox_id = $1 AND ci.contact_id = $2 AND c.id IS NULL
                     ORDER BY ci.id DESC LIMIT 1",
                )
                .bind(ib.id)
                .bind(id)
                .fetch_optional(&st.db)
                .await
                .unwrap_or(None);

                existing_source.map(|r| r.0)
            }
            _ => None,
        };

        if let Some(sid) = source_id {
            payload.push(json!({
                "source_id": sid,
                "inbox": {
                    "id": ib.id,
                    "name": ib.name,
                    "channel_type": ch_type,
                    "avatar_url": "",
                    "channel_id": null,
                    "provider": null
                }
            }));
        }
    }

    Ok(Json(json!({ "payload": payload })))
}

// Notes
#[derive(Debug, sqlx::FromRow)]
struct NoteRow {
    id: i64,
    content: String,
    account_id: i64,
    contact_id: i64,
    user_id: Option<i64>,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    user_name: Option<String>,
    user_email: Option<String>,
}

fn note_to_json(n: &NoteRow) -> Value {
    let mut obj = json!({
        "id": n.id,
        "content": n.content,
        "account_id": n.account_id,
        "contact_id": n.contact_id,
        "created_at": ts(Some(n.created_at)),
        "updated_at": ts(Some(n.updated_at)),
    });

    if let Some(uid) = n.user_id {
        obj.as_object_mut().unwrap().insert(
            "user".into(),
            json!({
                "id": uid,
                "name": n.user_name.clone().unwrap_or_default(),
                "email": n.user_email.clone().unwrap_or_default(),
                "avatar_url": "",
                "thumbnail": ""
            }),
        );
    }

    obj
}

// GET /contacts/{id}/notes
const NOTES_PER_PAGE: i64 = 20;

#[derive(Deserialize)]
struct NotesPage {
    page: Option<String>,
}

async fn notes_index(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Query(q): Query<NotesPage>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;
    let page = q
        .page
        .and_then(|p| p.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let offset = (page - 1).saturating_mul(NOTES_PER_PAGE);

    let total_count: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM notes n WHERE n.account_id = c.account_id AND n.contact_id = c.id)
         FROM contacts c WHERE c.account_id = $1 AND c.id = $2",
    )
    .bind(account_id)
    .bind(id)
    .fetch_one(&st.db)
    .await?;

    let rows = sqlx::query_as::<_, NoteRow>(
        "SELECT n.id, n.content, n.account_id, n.contact_id, n.user_id, n.created_at, n.updated_at,
                u.name AS user_name, u.email AS user_email
         FROM notes n
         LEFT JOIN users u ON u.id = n.user_id
         WHERE n.account_id = $1 AND n.contact_id = $2
         ORDER BY n.created_at DESC, n.id DESC LIMIT $3 OFFSET $4",
    )
    .bind(account_id)
    .bind(id)
    .bind(NOTES_PER_PAGE)
    .bind(offset)
    .fetch_all(&st.db)
    .await?;

    let payload: Vec<Value> = rows.iter().map(note_to_json).collect();
    let total_pages = (total_count + NOTES_PER_PAGE - 1) / NOTES_PER_PAGE;
    Ok(Json(
        json!({"payload": payload, "meta": {"total_count": total_count, "page": page, "total_pages": total_pages}}),
    ))
}

#[derive(Debug, Deserialize)]
struct NotePayload {
    content: String,
}

#[derive(Debug, Deserialize)]
struct CreateNoteBody {
    // Both { content } and { note: { content } } supported
    content: Option<String>,
    note: Option<NotePayload>,
}

impl CreateNoteBody {
    fn extract_content(&self) -> Option<String> {
        self.content
            .clone()
            .or_else(|| self.note.as_ref().map(|n| n.content.clone()))
    }
}

// POST /contacts/{id}/notes
async fn notes_create(
    Path((account_id, id)): Path<(i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<CreateNoteBody>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;
    let content = match body.extract_content() {
        Some(s) if !s.trim().is_empty() => s,
        _ => return Err(ApiError::bad("Content cannot be empty")),
    };

    // Verify contact belongs to account
    let exists: Option<(i32,)> =
        sqlx::query_as("SELECT id FROM contacts WHERE account_id = $1 AND id = $2")
            .bind(account_id)
            .bind(id)
            .fetch_optional(&st.db)
            .await?;
    if exists.is_none() {
        return Err(ApiError::not_found());
    }

    let note_now = now();
    let row = sqlx::query_as::<_, NoteRow>(
        "INSERT INTO notes (content, account_id, contact_id, user_id, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $5)
         RETURNING id, content, account_id, contact_id, user_id, created_at, updated_at,
                   NULL::varchar AS user_name, NULL::varchar AS user_email",
    )
    .bind(&content)
    .bind(account_id)
    .bind(id)
    .bind(user.id)
    .bind(note_now)
    .fetch_one(&st.db)
    .await?;

    let note_row = NoteRow {
        user_name: Some(user.name.clone()),
        user_email: Some(user.email.clone()),
        ..row
    };

    Ok(Json(note_to_json(&note_row)))
}

// GET /contacts/{id}/notes/{note_id}
async fn notes_show(
    Path((account_id, id, note_id)): Path<(i64, i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;

    let row = sqlx::query_as::<_, NoteRow>(
        "SELECT n.id, n.content, n.account_id, n.contact_id, n.user_id, n.created_at, n.updated_at,
                u.name AS user_name, u.email AS user_email
         FROM notes n
         LEFT JOIN users u ON u.id = n.user_id
         WHERE n.account_id = $1 AND n.contact_id = $2 AND n.id = $3",
    )
    .bind(account_id)
    .bind(id)
    .bind(note_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    Ok(Json(note_to_json(&row)))
}

// PATCH/PUT /contacts/{id}/notes/{note_id}
async fn notes_update(
    Path((account_id, id, note_id)): Path<(i64, i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
    Json(body): Json<CreateNoteBody>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;
    let content = match body.extract_content() {
        Some(s) if !s.trim().is_empty() => s,
        _ => return Err(ApiError::bad("Content cannot be empty")),
    };

    let updated = sqlx::query_as::<_, NoteRow>(
        "UPDATE notes
         SET content = $1, updated_at = $2
         WHERE account_id = $3 AND contact_id = $4 AND id = $5
         RETURNING id, content, account_id, contact_id, user_id, created_at, updated_at,
                   NULL::varchar AS user_name, NULL::varchar AS user_email",
    )
    .bind(&content)
    .bind(now())
    .bind(account_id)
    .bind(id)
    .bind(note_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    // Populate user info
    let user_info: Option<(String, String)> = if let Some(uid) = updated.user_id {
        sqlx::query_as("SELECT name, email FROM users WHERE id = $1")
            .bind(uid)
            .fetch_optional(&st.db)
            .await
            .unwrap_or(None)
    } else {
        None
    };

    let note_row = NoteRow {
        user_name: user_info.as_ref().map(|u| u.0.clone()),
        user_email: user_info.as_ref().map(|u| u.1.clone()),
        ..updated
    };

    Ok(Json(note_to_json(&note_row)))
}

// DELETE /contacts/{id}/notes/{note_id}
async fn notes_destroy(
    Path((account_id, id, note_id)): Path<(i64, i64, i64)>,
    user: CurrentUser,
    State(st): State<AppState>,
) -> ApiResult {
    let _au = require_account(&st.db, &user, account_id).await?;

    let res =
        sqlx::query("DELETE FROM notes WHERE account_id = $1 AND contact_id = $2 AND id = $3")
            .bind(account_id)
            .bind(id)
            .bind(note_id)
            .execute(&st.db)
            .await?;

    if res.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }

    Ok(Json(json!({ "message": "Note deleted successfully" })))
}

pub(crate) fn json_merge(base: &mut Value, overlay: &Value) {
    if let (Value::Object(b), Value::Object(o)) = (&mut *base, overlay) {
        for (k, v) in o {
            json_merge(b.entry(k).or_insert(Value::Null), v);
        }
    } else {
        *base = overlay.clone();
    }
}

#[derive(Debug, sqlx::FromRow)]
struct MergeContactRow {
    id: i32,
    name: Option<String>,
    email: Option<String>,
    phone_number: Option<String>,
    additional_attributes: Option<Value>,
    identifier: Option<String>,
    custom_attributes: Option<Value>,
    verified_attributes: Option<Value>,
}

fn pick_merged_verifiable_attr(
    attr: &str,
    base_val: Option<&str>,
    base_marks: &Value,
    mergee_val: Option<&str>,
    mergee_marks: &Value,
    out_marks: &mut serde_json::Map<String, Value>,
) -> Option<String> {
    let base_verified = crate::contact_identity::attribute_verified(base_marks, attr, base_val);
    let mergee_verified =
        crate::contact_identity::attribute_verified(mergee_marks, attr, mergee_val);
    if mergee_verified && !base_verified {
        if let Some(mark) = mergee_marks.get(attr) {
            out_marks.insert(attr.into(), mark.clone());
        }
        return mergee_val.map(str::to_string);
    }
    if base_val.is_some_and(|s| !s.trim().is_empty()) {
        return base_val.map(str::to_string);
    }
    if mergee_verified && let Some(mark) = mergee_marks.get(attr) {
        out_marks.insert(attr.into(), mark.clone());
    }
    mergee_val.map(str::to_string)
}

fn resolve_merged_contact_attrs(
    base_name: Option<&str>,
    base_email: Option<&str>,
    base_phone: Option<&str>,
    base_identifier: Option<&str>,
    base_marks_raw: &Value,
    mergee_name: Option<&str>,
    mergee_email: Option<&str>,
    mergee_phone: Option<&str>,
    mergee_identifier: Option<&str>,
    mergee_marks_raw: &Value,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Value,
) {
    let cleaned_base = crate::contact_identity::drop_stale_marks(
        base_marks_raw,
        base_identifier,
        base_name,
        base_email,
        base_phone,
    );
    let mut merged_marks = cleaned_base.as_object().cloned().unwrap_or_default();

    let final_name = pick_merged_verifiable_attr(
        "name",
        base_name,
        &cleaned_base,
        mergee_name,
        mergee_marks_raw,
        &mut merged_marks,
    );
    let final_email = pick_merged_verifiable_attr(
        "email",
        base_email,
        &cleaned_base,
        mergee_email,
        mergee_marks_raw,
        &mut merged_marks,
    );
    let final_phone = pick_merged_verifiable_attr(
        "phone_number",
        base_phone,
        &cleaned_base,
        mergee_phone,
        mergee_marks_raw,
        &mut merged_marks,
    );
    let final_identifier = pick_merged_verifiable_attr(
        "identifier",
        base_identifier,
        &cleaned_base,
        mergee_identifier,
        mergee_marks_raw,
        &mut merged_marks,
    );

    (
        final_name,
        final_email,
        final_phone,
        final_identifier,
        Value::Object(merged_marks),
    )
}

pub(crate) async fn merge_contacts_in_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    base_id: i64,
    mergee_id: i64,
) -> Result<(), ApiError> {
    if base_id == mergee_id {
        return Ok(());
    }
    let valid: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM contacts WHERE account_id = $1 AND id IN ($2, $3)",
    )
    .bind(account_id)
    .bind(base_id)
    .bind(mergee_id)
    .fetch_one(&mut **tx)
    .await?;
    if valid != 2 {
        return Err(ApiError::not_found());
    }

    // 1. Reassign conversations
    sqlx::query(
        "UPDATE conversations SET contact_id = $1 WHERE account_id = $2 AND contact_id = $3",
    )
    .bind(base_id)
    .bind(account_id)
    .bind(mergee_id)
    .execute(&mut **tx)
    .await?;

    // 2. Reassign notes
    sqlx::query("UPDATE notes SET contact_id = $1 WHERE account_id = $2 AND contact_id = $3")
        .bind(base_id)
        .bind(account_id)
        .bind(mergee_id)
        .execute(&mut **tx)
        .await?;

    // 3. Reassign messages sender (sender_type='Contact', sender_id=mergee_id)
    sqlx::query("UPDATE messages SET sender_id = $1 WHERE account_id = $2 AND sender_type = 'Contact' AND sender_id = $3")
        .bind(base_id)
        .bind(account_id as i32)
        .bind(mergee_id)
        .execute(&mut **tx)
        .await?;

    // Preserve individual sessions even when they share an inbox. Source IDs are unique per inbox.
    sqlx::query("UPDATE contact_inboxes SET contact_id = $1 WHERE contact_id = $2")
        .bind(base_id)
        .bind(mergee_id)
        .execute(&mut **tx)
        .await?;

    let base: MergeContactRow = sqlx::query_as::<_, MergeContactRow>(
        "SELECT id, name, email, phone_number, additional_attributes, identifier, custom_attributes, verified_attributes
           FROM contacts WHERE account_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(account_id)
    .bind(base_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let mergee: MergeContactRow = sqlx::query_as::<_, MergeContactRow>(
        "SELECT id, name, email, phone_number, additional_attributes, identifier, custom_attributes, verified_attributes
           FROM contacts WHERE account_id = $1 AND id = $2 FOR UPDATE",
    )
    .bind(account_id)
    .bind(mergee_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let base_marks = base.verified_attributes.as_ref().unwrap_or(&Value::Null);
    let mergee_marks = mergee.verified_attributes.as_ref().unwrap_or(&Value::Null);

    // 5 (#16780): Verified values on mergee beat unverified values on base; stale marks on base are dropped.
    let (final_name, final_email, final_phone, final_identifier, merged_verified_marks) =
        resolve_merged_contact_attrs(
            base.name.as_deref(),
            base.email.as_deref(),
            base.phone_number.as_deref(),
            base.identifier.as_deref(),
            base_marks,
            mergee.name.as_deref(),
            mergee.email.as_deref(),
            mergee.phone_number.as_deref(),
            mergee.identifier.as_deref(),
            mergee_marks,
        );

    let mut merged_additional = mergee
        .additional_attributes
        .clone()
        .unwrap_or_else(|| json!({}));
    if let Some(ref base_add) = base.additional_attributes {
        json_merge(&mut merged_additional, base_add);
    }

    let mut merged_custom = mergee
        .custom_attributes
        .clone()
        .unwrap_or_else(|| json!({}));
    if let Some(ref base_cust) = base.custom_attributes {
        json_merge(&mut merged_custom, base_cust);
    }

    // 6. Delete mergee contact
    sqlx::query("DELETE FROM contacts WHERE account_id = $1 AND id = $2")
        .bind(account_id)
        .bind(mergee.id as i64)
        .execute(&mut **tx)
        .await?;

    // 7. Update base contact with merged attributes
    sqlx::query(
        "UPDATE contacts SET
            name = $1, email = $2, phone_number = $3, identifier = $4,
            additional_attributes = $5, custom_attributes = $6, verified_attributes = $7, updated_at = now()
         WHERE account_id = $8 AND id = $9",
    )
    .bind(final_name)
    .bind(final_email)
    .bind(final_phone)
    .bind(&final_identifier)
    .bind(&merged_additional)
    .bind(&merged_custom)
    .bind(&merged_verified_marks)
    .bind(account_id)
    .bind(base.id as i64)
    .execute(&mut **tx)
    .await?;

    if crate::contact_identity::identity_verified(
        &merged_verified_marks,
        final_identifier.as_deref(),
    ) {
        crate::contact_identity::clear_hmac_sessions_tx(tx, base_id).await?;
    }

    Ok(())
}

/// POST /api/v1/accounts/{account_id}/actions/contact_merge
/// Merge mergee_contact into base_contact.
async fn contact_merge(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;

    let base_id = body["base_contact_id"]
        .as_i64()
        .or_else(|| {
            body["base_contact_id"]
                .as_str()
                .and_then(|s| s.parse().ok())
        })
        .ok_or_else(|| ApiError::bad("base_contact_id is required"))?;
    let mergee_id = body["mergee_contact_id"]
        .as_i64()
        .or_else(|| {
            body["mergee_contact_id"]
                .as_str()
                .and_then(|s| s.parse().ok())
        })
        .ok_or_else(|| ApiError::bad("mergee_contact_id is required"))?;

    let mut tx = st.db.begin().await?;
    merge_contacts_in_tx(&mut tx, account_id, base_id, mergee_id).await?;
    tx.commit().await?;

    let updated_base: ContactRow = sqlx::query_as::<_, ContactRow>(
        "SELECT id, name, email, phone_number, account_id, created_at, updated_at,
                additional_attributes, identifier, custom_attributes, last_activity_at, blocked, company_id
         FROM contacts WHERE account_id = $1 AND id = $2",
    )
    .bind(account_id)
    .bind(base_id)
    .fetch_one(&st.db)
    .await?;

    let payload = build_contact_json(&st.db, &updated_base, true, &au).await;
    st.hub.to_account(
        account_id,
        "contact.updated",
        build_contact_json(&st.db, &updated_base, false, &au).await,
    );
    Ok(Json(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_inbox_scope_respects_custom_conversation_roles() {
        let mut user = AccountUser {
            account_id: 1,
            user_id: 2,
            role: 0,
            custom_perms: None,
        };
        assert!(unrestricted_contact_inboxes(&user));
        user.custom_perms = Some(vec!["conversation_participating_manage".into()]);
        assert!(!unrestricted_contact_inboxes(&user));
        user.custom_perms = Some(vec!["conversation_manage".into()]);
        assert!(unrestricted_contact_inboxes(&user));
        user.custom_perms = Some(vec![]);
        assert!(!unrestricted_contact_inboxes(&user));
        user.role = 1;
        assert!(unrestricted_contact_inboxes(&user));
    }

    #[test]
    fn contact_filter_rejects_malformed_condition_keys() {
        let valid =
            json!({"attribute_key":"name", "filter_operator":"equal_to", "values":["Alice"]});
        for key in [
            "attribute_key",
            "filter_operator",
            "custom_attribute_type",
            "query_operator",
        ] {
            let mut condition = valid.clone();
            condition[key] = json!([]);
            assert!(
                serde_json::from_value::<FilterPayloadItem>(condition).is_err(),
                "{key}"
            );
        }
        assert!(serde_json::from_value::<FilterPayloadItem>(valid).is_ok());
    }

    #[test]
    fn merge_prefers_verified_attributes_and_drops_stale_marks() {
        let stale_base_marks = crate::contact_identity::merge_verified_marks(
            &json!({}),
            &[("identifier", "old-id"), ("name", "Old Base")],
            "jwt",
        )
        .unwrap();
        let mergee_marks = crate::contact_identity::merge_verified_marks(
            &json!({}),
            &[("email", "verified@example.com"), ("identifier", "jwt-id")],
            "jwt",
        )
        .unwrap();

        let (name, email, _phone, identifier, merged_marks) = resolve_merged_contact_attrs(
            Some("Agent Edited Base"),
            Some("unverified@example.com"),
            None,
            Some("manually-changed-id"),
            &stale_base_marks,
            Some("Mergee Name"),
            Some("verified@example.com"),
            Some("+15550001111"),
            Some("jwt-id"),
            &mergee_marks,
        );

        assert_eq!(name.as_deref(), Some("Agent Edited Base"));
        assert_eq!(email.as_deref(), Some("verified@example.com"));
        assert_eq!(identifier.as_deref(), Some("jwt-id"));
        assert!(crate::contact_identity::identity_verified(
            &merged_marks,
            identifier.as_deref()
        ));
        assert!(crate::contact_identity::attribute_verified(
            &merged_marks,
            "email",
            email.as_deref()
        ));
        assert!(!merged_marks.as_object().unwrap().contains_key("name"));
    }
}

#[cfg(test)]
mod source_id_tests {
    use super::generate_source_id;

    #[test]
    fn follows_chatwoot_per_channel() {
        let phone = Some("+62811");
        let make = |c, wa| generate_source_id(c, wa, Some("a@b.co"), phone).unwrap();
        assert_eq!(make("Channel::Whatsapp", false), "62811");
        assert_eq!(make("Channel::TwilioSms", false), "+62811");
        assert_eq!(make("Channel::TwilioSms", true), "whatsapp:+62811");
        assert_eq!(make("Channel::Sms", false), "+62811");
        assert_eq!(make("Channel::Email", false), "a@b.co");
        assert!(uuid::Uuid::parse_str(&make("Channel::Api", false)).is_ok());
        assert!(generate_source_id("Channel::Whatsapp", false, None, None).is_err());
        assert!(generate_source_id("Channel::Email", false, None, phone).is_err());
        assert!(generate_source_id("Channel::Telegram", false, None, phone).is_err());
    }
}
