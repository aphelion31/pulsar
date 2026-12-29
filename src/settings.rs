//! Labels, canned responses, custom attributes, custom filters, notifications, notification settings,
//! cache keys, search, working hours, branded email layout, and reporting events.
use crate::tenant::Db;
use std::collections::{HashMap, HashSet};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    routing::{get, patch, post},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};

use crate::common::*;

const NOTIFICATION_TYPES: [&str; 9] = [
    "conversation_creation",
    "conversation_assignment",
    "assigned_conversation_new_message",
    "conversation_mention",
    "participating_conversation_new_message",
    "sla_missed_first_response",
    "sla_missed_next_response",
    "sla_missed_resolution",
    "voice_call_missed",
];

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/labels", get(labels_index).post(labels_create))
        .route(
            "/labels/{id}",
            get(labels_show)
                .patch(labels_update)
                .put(labels_update)
                .delete(labels_destroy),
        )
        .route("/canned_responses", get(canned_index).post(canned_create))
        .route(
            "/canned_responses/{id}",
            patch(canned_update)
                .put(canned_update)
                .delete(canned_destroy),
        )
        .route(
            "/custom_attribute_definitions",
            get(cad_index).post(cad_create),
        )
        .route(
            "/custom_attribute_definitions/{id}",
            get(cad_show)
                .patch(cad_update)
                .put(cad_update)
                .delete(cad_destroy),
        )
        .route("/custom_filters", get(cf_index).post(cf_create))
        .route(
            "/custom_filters/{id}",
            get(cf_show)
                .patch(cf_update)
                .put(cf_update)
                .delete(cf_destroy),
        )
        .route("/notifications", get(notif_index))
        .route("/notifications/unread_count", get(notif_unread))
        .route("/notifications/read_all", post(notif_read_all))
        .route("/notifications/destroy_all", post(notif_destroy_all))
        .route(
            "/notifications/{id}",
            patch(notif_read).put(notif_read).delete(notif_destroy),
        )
        .route("/notifications/{id}/snooze", post(notif_snooze))
        .route("/notifications/{id}/unread", post(notif_unread_one))
        .route(
            "/notification_settings",
            get(ns_show).patch(ns_update).put(ns_update),
        )
        .route("/cache_keys", get(cache_keys))
        .route("/search", get(search_all))
        .route("/search/contacts", get(search_all))
        .route("/search/conversations", get(search_all))
        .route("/search/messages", get(search_all))
        .route("/working_hours", get(working_hours_index))
        .route("/integrations/apps", get(integration_apps_index))
        .route("/integrations/apps/{id}", get(integration_apps_show))
        .route(
            "/branded_email_layout",
            get(branded_email_layout_show)
                .put(branded_email_layout_update)
                .patch(branded_email_layout_update),
        )
        .route("/reporting_events", get(reporting_events_index))
}

fn s(b: &Value, k: &str) -> Option<String> {
    b[k].as_str().map(str::to_string)
}

// ---------- labels ----------

#[derive(sqlx::FromRow)]
struct Label {
    id: i64,
    title: Option<String>,
    description: Option<String>,
    color: String,
    show_on_sidebar: Option<bool>,
}
impl Label {
    fn json(&self) -> Value {
        json!({ "id": self.id, "title": self.title, "description": self.description, "color": self.color, "show_on_sidebar": self.show_on_sidebar })
    }
}
const LABEL_COLS: &str = "id, title, description, color, show_on_sidebar";

async fn labels_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let rows: Vec<Label> = sqlx::query_as(&format!(
        "SELECT {LABEL_COLS} FROM labels WHERE account_id = $1 ORDER BY title"
    ))
    .bind(account_id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(
        json!({ "payload": rows.iter().map(Label::json).collect::<Vec<_>>() }),
    ))
}

async fn labels_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let l: Label = sqlx::query_as(&format!(
        "SELECT {LABEL_COLS} FROM labels WHERE id = $1 AND account_id = $2"
    ))
    .bind(id)
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(l.json()))
}

/// Rails Label: title lowercase, letters/digits/_/- only, unique per account.
fn label_title(b: &Value) -> Result<Option<String>, ApiError> {
    let Some(t) = b["title"].as_str() else {
        return Ok(None);
    };
    let t = t.trim().to_lowercase();
    if t.is_empty()
        || !t
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
    {
        return Err(ApiError::bad("Title is invalid"));
    }
    Ok(Some(t))
}

async fn title_taken(
    st: &AppState,
    account_id: i64,
    title: &str,
    except: i64,
) -> Result<bool, ApiError> {
    let r: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM labels WHERE account_id = $1 AND title = $2 AND id <> $3",
    )
    .bind(account_id)
    .bind(title)
    .bind(except)
    .fetch_optional(&st.db)
    .await?;
    Ok(r.is_some())
}

async fn labels_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let title = label_title(&b)?.ok_or_else(|| ApiError::bad("Title can't be blank"))?;
    if title_taken(&st, account_id, &title, 0).await? {
        return Err(ApiError::bad("Title has already been taken"));
    }
    let l: Label = sqlx::query_as(&format!(
        "INSERT INTO labels (title, description, color, show_on_sidebar, account_id, created_at, updated_at)
         VALUES ($1, $2, COALESCE($3, '#3B7AF5'), $4, $5, now(), now()) RETURNING {LABEL_COLS}"
    ))
    .bind(&title)
    .bind(s(&b, "description"))
    .bind(s(&b, "color"))
    .bind(b["show_on_sidebar"].as_bool())
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    st.hub.invalidate_cache(account_id, "label");
    Ok(Json(l.json()))
}

async fn labels_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let title = label_title(&b)?;
    if let Some(t) = &title {
        if title_taken(&st, account_id, t, id).await? {
            return Err(ApiError::bad("Title has already been taken"));
        }
    }
    let mut tx = st.db.begin().await?;
    let old: Option<Label> = sqlx::query_as(&format!(
        "SELECT {LABEL_COLS} FROM labels WHERE id = $1 AND account_id = $2 FOR UPDATE"
    ))
    .bind(id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let old = old.ok_or_else(ApiError::not_found)?;

    let l: Label = sqlx::query_as(&format!(
        "UPDATE labels SET title = COALESCE($1, title), description = COALESCE($2, description), color = COALESCE($3, color),
           show_on_sidebar = COALESCE($4, show_on_sidebar), updated_at = now()
         WHERE id = $5 AND account_id = $6 RETURNING {LABEL_COLS}"
    ))
    .bind(&title)
    .bind(s(&b, "description"))
    .bind(s(&b, "color"))
    .bind(b["show_on_sidebar"].as_bool())
    .bind(id)
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;

    if let (Some(old_t), Some(new_t)) = (old.title.as_deref(), l.title.as_deref()) {
        if old_t != new_t {
            let new_tag_id: i32 = sqlx::query_scalar(
                "INSERT INTO tags (name) VALUES ($1) ON CONFLICT (name) DO UPDATE SET name = EXCLUDED.name RETURNING id",
            )
            .bind(new_t)
            .fetch_one(&mut *tx)
            .await?;

            let old_tag_id: Option<i32> = sqlx::query_scalar("SELECT id FROM tags WHERE name = $1")
                .bind(old_t)
                .fetch_optional(&mut *tx)
                .await?;

            if let Some(old_tag_id) = old_tag_id {
                let affected_conv_ids: Vec<i64> = sqlx::query_scalar(
                    "SELECT DISTINCT c.id::bigint
                     FROM conversations c
                     JOIN taggings tg ON tg.taggable_id = c.id
                                     AND tg.taggable_type = 'Conversation'
                                     AND tg.context = 'labels'
                     WHERE c.account_id::bigint = $1
                       AND tg.tag_id = $2",
                )
                .bind(account_id)
                .bind(old_tag_id)
                .fetch_all(&mut *tx)
                .await?;

                sqlx::query(
                    "DELETE FROM taggings tg
                     WHERE tg.tag_id = $1
                       AND tg.context = 'labels'
                       AND (
                         (tg.taggable_type = 'Conversation' AND EXISTS (
                             SELECT 1 FROM conversations c
                             WHERE c.id = tg.taggable_id AND c.account_id::bigint = $2
                         ))
                         OR
                         (tg.taggable_type = 'Contact' AND EXISTS (
                             SELECT 1 FROM contacts ct
                             WHERE ct.id = tg.taggable_id AND ct.account_id::bigint = $2
                         ))
                       )
                       AND EXISTS (
                         SELECT 1 FROM taggings dup
                         WHERE dup.tag_id = $3
                           AND dup.taggable_type = tg.taggable_type
                           AND dup.taggable_id = tg.taggable_id
                           AND dup.context = 'labels'
                       )",
                )
                .bind(old_tag_id)
                .bind(account_id)
                .bind(new_tag_id)
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "DELETE FROM taggings tg
                     WHERE tg.tag_id = $1
                       AND tg.context = 'labels'
                       AND (
                         (tg.taggable_type = 'Conversation' AND EXISTS (
                             SELECT 1 FROM conversations c
                             WHERE c.id = tg.taggable_id AND c.account_id::bigint = $2
                         ))
                         OR
                         (tg.taggable_type = 'Contact' AND EXISTS (
                             SELECT 1 FROM contacts ct
                             WHERE ct.id = tg.taggable_id AND ct.account_id::bigint = $2
                         ))
                       )
                       AND tg.id NOT IN (
                         SELECT MIN(x.id)
                         FROM taggings x
                         WHERE x.tag_id = $1
                           AND x.context = 'labels'
                           AND x.taggable_type = tg.taggable_type
                           AND x.taggable_id = tg.taggable_id
                       )",
                )
                .bind(old_tag_id)
                .bind(account_id)
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "UPDATE taggings tg
                     SET tag_id = $3
                     WHERE tg.tag_id = $1
                       AND tg.context = 'labels'
                       AND (
                         (tg.taggable_type = 'Conversation' AND EXISTS (
                             SELECT 1 FROM conversations c
                             WHERE c.id = tg.taggable_id AND c.account_id::bigint = $2
                         ))
                         OR
                         (tg.taggable_type = 'Contact' AND EXISTS (
                             SELECT 1 FROM contacts ct
                             WHERE ct.id = tg.taggable_id AND ct.account_id::bigint = $2
                         ))
                       )",
                )
                .bind(old_tag_id)
                .bind(account_id)
                .bind(new_tag_id)
                .execute(&mut *tx)
                .await?;

                if !affected_conv_ids.is_empty() {
                    sqlx::query(
                        "UPDATE conversations c
                         SET cached_label_list = (
                             SELECT string_agg(t.name, ', ' ORDER BY t.name)
                             FROM taggings tg
                             JOIN tags t ON t.id = tg.tag_id
                             WHERE tg.taggable_type = 'Conversation'
                               AND tg.taggable_id = c.id
                               AND tg.context = 'labels'
                         ),
                         updated_at = now()
                         WHERE c.account_id::bigint = $1
                           AND c.id::bigint = ANY($2::bigint[])",
                    )
                    .bind(account_id)
                    .bind(&affected_conv_ids)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
    }

    tx.commit().await?;
    st.hub.invalidate_cache(account_id, "label");
    Ok(Json(l.json()))
}

async fn labels_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let n = sqlx::query("DELETE FROM labels WHERE id = $1 AND account_id = $2")
        .bind(id)
        .bind(account_id)
        .execute(&st.db)
        .await?;
    if n.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    st.hub.invalidate_cache(account_id, "label");
    Ok(Json(json!({})))
}

// ---------- canned responses ----------

const MAX_CANNED_FILES: usize = 15;

#[derive(sqlx::FromRow)]
struct Canned {
    id: i64,
    account_id: i64,
    short_code: Option<String>,
    content: Option<String>,
    visibility: i32,
    created_by_id: Option<i64>,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
}
fn canned_visibility_name(v: i32) -> &'static str {
    if v == 1 { "personal" } else { "shared" }
}
impl Canned {
    fn json_with_files(&self, files: Vec<Value>) -> Value {
        json!({
            "id": self.id,
            "account_id": self.account_id,
            "short_code": self.short_code,
            "content": self.content,
            "visibility": canned_visibility_name(self.visibility),
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "files": files,
        })
    }
}
const CANNED_COLS: &str = "id::bigint AS id, account_id::bigint AS account_id, short_code, content, visibility, created_by_id, created_at, updated_at";

async fn canned_files_batch(db: &Db, ids: &[i64]) -> HashMap<i64, Vec<Value>> {
    let mut out: HashMap<i64, Vec<Value>> = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let rows: Vec<(i64, i64, String, Option<String>, i64)> = sqlx::query_as(
        "SELECT asa.record_id::bigint, b.id::bigint, b.filename, b.content_type, b.byte_size
         FROM active_storage_attachments asa
         JOIN active_storage_blobs b ON b.id = asa.blob_id
         WHERE asa.record_type = 'CannedResponse' AND asa.name = 'files' AND asa.record_id = ANY($1)
         ORDER BY asa.record_id, asa.id",
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("canned files batch: {e}");
        vec![]
    });
    for (record_id, blob_id, filename, content_type, byte_size) in rows {
        out.entry(record_id).or_default().push(json!({
            "signed_id": crate::storage::signed_id(blob_id),
            "filename": filename,
            "content_type": content_type,
            "byte_size": byte_size,
            "file_url": crate::storage::blob_url(blob_id, &filename),
        }));
    }
    out
}

/// Parses and validates `files` signed IDs (#16840): absent -> `Ok(None)` (leave unchanged on update).
async fn parse_canned_files(
    db: &Db,
    account_id: i64,
    body: &Value,
) -> Result<Option<Vec<i64>>, ApiError> {
    let raw = body
        .get("files")
        .or_else(|| body.get("canned_response").and_then(|v| v.get("files")));
    let Some(val) = raw else {
        return Ok(None);
    };
    let Some(arr) = val.as_array() else {
        return Err(ApiError::bad("Attachment is invalid"));
    };
    let mut seen = HashSet::new();
    let mut signed_ids = Vec::new();
    for item in arr {
        let Some(sid) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(ApiError::bad("Attachment is invalid"));
        };
        if seen.insert(sid.to_string()) {
            signed_ids.push(sid.to_string());
        }
    }
    let mut blob_ids = Vec::with_capacity(signed_ids.len());
    for sid in signed_ids.iter().take(MAX_CANNED_FILES + 1) {
        let Some((blob_id, _, _)) = crate::storage::find_account_blob(db, account_id, sid).await?
        else {
            return Err(ApiError::bad("Attachment is invalid"));
        };
        blob_ids.push(blob_id);
    }
    if blob_ids.len() > MAX_CANNED_FILES {
        return Err(ApiError::bad("You can attach up to 15 files"));
    }
    Ok(Some(blob_ids))
}

async fn sync_canned_files(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    canned_id: i64,
    blob_ids: &[i64],
) -> Result<(), ApiError> {
    sqlx::query(
        "DELETE FROM active_storage_attachments
         WHERE record_type = 'CannedResponse' AND record_id = $1 AND name = 'files'",
    )
    .bind(canned_id)
    .execute(&mut **tx)
    .await?;
    for blob_id in blob_ids {
        sqlx::query(
            "INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at)
             VALUES ('files', 'CannedResponse', $1, $2, now())
             ON CONFLICT (record_type, record_id, name, blob_id) DO NOTHING",
        )
        .bind(canned_id)
        .bind(*blob_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

pub(crate) fn parse_canned_visibility(body: &Value) -> Result<Option<i32>, ApiError> {
    let b = if body["canned_response"].is_object() {
        &body["canned_response"]
    } else {
        body
    };
    let Some(val) = b.get("visibility") else {
        return Ok(None);
    };
    match val {
        Value::Null => Ok(None),
        Value::String(s) if s == "shared" => Ok(Some(0)),
        Value::String(s) if s == "personal" => Ok(Some(1)),
        Value::Number(n) if n.as_i64() == Some(0) => Ok(Some(0)),
        Value::Number(n) if n.as_i64() == Some(1) => Ok(Some(1)),
        _ => Err(ApiError::bad("Visibility is not included in the list")),
    }
}

pub(crate) async fn remove_personal_canned_responses(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    user_id: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "DELETE FROM active_storage_attachments
         WHERE record_type = 'CannedResponse'
           AND record_id IN (
             SELECT id FROM canned_responses
             WHERE account_id = $1 AND visibility = 1 AND created_by_id = $2
           )",
    )
    .bind(account_id as i32)
    .bind(user_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM canned_responses
         WHERE account_id = $1 AND visibility = 1 AND created_by_id = $2",
    )
    .bind(account_id as i32)
    .bind(user_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn canned_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let clean = q
        .get("search")
        .map(|s| s.replace('\0', ""))
        .filter(|s| !s.is_empty());
    let pat = clean.as_ref().map(|s| format!("%{s}%"));
    let prefix = clean.as_ref().map(|s| format!("{s}%"));
    let rows: Vec<Canned> = sqlx::query_as(&format!(
        "SELECT {CANNED_COLS} FROM canned_responses
         WHERE account_id = $1
           AND (visibility = 0 OR (visibility = 1 AND created_by_id = $2))
           AND ($3::text IS NULL OR short_code ILIKE $3 OR content ILIKE $3)
         ORDER BY CASE
             WHEN $3::text IS NULL THEN 0
             WHEN short_code ILIKE $4 THEN 3
             WHEN short_code ILIKE $3 THEN 2
             WHEN content ILIKE $3 THEN 1
             ELSE 0
           END DESC, short_code"
    ))
    .bind(account_id)
    .bind(user.id)
    .bind(pat)
    .bind(prefix)
    .fetch_all(&st.db)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut files_map = canned_files_batch(&st.db, &ids).await;
    Ok(Json(json!(
        rows.iter()
            .map(|r| r.json_with_files(files_map.remove(&r.id).unwrap_or_default()))
            .collect::<Vec<_>>()
    )))
}

fn canned_fields(b: &Value) -> (Option<String>, Option<String>) {
    let b = if b["canned_response"].is_object() {
        &b["canned_response"]
    } else {
        b
    };
    (s(b, "short_code"), s(b, "content"))
}

async fn canned_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let (code, content) = canned_fields(&b);
    let (Some(code), Some(content)) = (
        code.filter(|c| !c.trim().is_empty()),
        content.filter(|c| !c.trim().is_empty()),
    ) else {
        return Err(ApiError::bad("Short code and content can't be blank"));
    };
    let visibility = parse_canned_visibility(&b)?.unwrap_or(0);
    let blob_ids = parse_canned_files(&st.db, account_id, &b).await?;
    let taken: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM canned_responses WHERE account_id = $1 AND short_code = $2",
    )
    .bind(account_id as i32)
    .bind(&code)
    .fetch_optional(&st.db)
    .await?;
    if taken.is_some() {
        return Err(ApiError::bad("Short code has already been taken"));
    }
    let mut tx = st.db.begin().await?;
    let c: Canned = sqlx::query_as(&format!(
        "INSERT INTO canned_responses (account_id, short_code, content, visibility, created_by_id, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, now(), now()) RETURNING {CANNED_COLS}"
    ))
    .bind(account_id as i32)
    .bind(code)
    .bind(content)
    .bind(visibility)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(ref bids) = blob_ids {
        sync_canned_files(&mut tx, c.id, bids).await?;
    }
    tx.commit().await?;
    let files = canned_files_batch(&st.db, &[c.id])
        .await
        .remove(&c.id)
        .unwrap_or_default();
    Ok(Json(c.json_with_files(files)))
}

async fn canned_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let (code, content) = canned_fields(&b);
    let next_vis = parse_canned_visibility(&b)?;
    let blob_ids = parse_canned_files(&st.db, account_id, &b).await?;
    let mut tx = st.db.begin().await?;
    let existing: Canned = sqlx::query_as(&format!(
        "SELECT {CANNED_COLS} FROM canned_responses
         WHERE id = $1 AND account_id = $2
           AND (visibility = 0 OR (visibility = 1 AND created_by_id = $3))
         FOR UPDATE"
    ))
    .bind(id as i32)
    .bind(account_id as i32)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::not_found)?;
    if let Some(ref c_code) = code {
        let taken: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM canned_responses WHERE account_id = $1 AND short_code = $2 AND id <> $3",
        )
        .bind(account_id as i32)
        .bind(c_code)
        .bind(id as i32)
        .fetch_optional(&mut *tx)
        .await?;
        if taken.is_some() {
            return Err(ApiError::bad("Short code has already been taken"));
        }
    }
    let final_vis = next_vis.unwrap_or(existing.visibility);
    let final_created_by = if final_vis != existing.visibility {
        Some(user.id)
    } else {
        existing.created_by_id
    };
    let c: Canned = sqlx::query_as(&format!(
        "UPDATE canned_responses
         SET short_code = COALESCE($1, short_code),
             content = COALESCE($2, content),
             visibility = $3,
             created_by_id = $4,
             updated_at = now()
         WHERE id = $5 AND account_id = $6 RETURNING {CANNED_COLS}"
    ))
    .bind(code)
    .bind(content)
    .bind(final_vis)
    .bind(final_created_by)
    .bind(id as i32)
    .bind(account_id as i32)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(ref bids) = blob_ids {
        sync_canned_files(&mut tx, c.id, bids).await?;
    }
    tx.commit().await?;
    let files = canned_files_batch(&st.db, &[c.id])
        .await
        .remove(&c.id)
        .unwrap_or_default();
    Ok(Json(c.json_with_files(files)))
}

async fn canned_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let mut tx = st.db.begin().await?;
    let n = sqlx::query(
        "DELETE FROM canned_responses
         WHERE id = $1 AND account_id = $2
           AND (visibility = 0 OR (visibility = 1 AND created_by_id = $3))",
    )
    .bind(id as i32)
    .bind(account_id as i32)
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    if n.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    sqlx::query(
        "DELETE FROM active_storage_attachments
         WHERE record_type = 'CannedResponse' AND record_id = $1",
    )
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(json!({})))
}

// ---------- custom attribute definitions ----------
// attribute_model: 0 conversation_attribute, 1 contact_attribute.
// attribute_display_type: text number currency percent link date list checkbox.

const DISPLAY_TYPES: [&str; 8] = [
    "text", "number", "currency", "percent", "link", "date", "list", "checkbox",
];
const ATTR_MODELS: [&str; 2] = ["conversation_attribute", "contact_attribute"];

#[derive(sqlx::FromRow)]
struct Cad {
    id: i64,
    attribute_display_name: Option<String>,
    attribute_key: Option<String>,
    attribute_display_type: Option<i32>,
    default_value: Option<i32>,
    attribute_model: Option<i32>,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    attribute_description: Option<String>,
    attribute_values: Option<Value>,
    regex_pattern: Option<String>,
    regex_cue: Option<String>,
}
impl Cad {
    fn json(&self) -> Value {
        fn pick(l: &[&'static str], i: Option<i32>) -> &'static str {
            l.get(i.unwrap_or(0) as usize).copied().unwrap_or(l[0])
        }
        json!({
            "id": self.id, "attribute_display_name": self.attribute_display_name,
            "attribute_display_type": pick(&DISPLAY_TYPES, self.attribute_display_type),
            "attribute_description": self.attribute_description, "attribute_key": self.attribute_key,
            "regex_pattern": self.regex_pattern, "regex_cue": self.regex_cue,
            "attribute_values": self.attribute_values.clone().unwrap_or(json!([])),
            "attribute_model": pick(&ATTR_MODELS, self.attribute_model), "default_value": self.default_value,
            "created_at": self.created_at, "updated_at": self.updated_at,
        })
    }
}
const CAD_COLS: &str = "id, attribute_display_name, attribute_key, attribute_display_type, default_value, attribute_model,
  created_at, updated_at, attribute_description, attribute_values, regex_pattern, regex_cue";

/// Accepts int or enum-name for display type / model.
fn enum_val(v: &Value, list: &[&str]) -> Option<i32> {
    if let Some(i) = v.as_i64() {
        return Some(i as i32);
    }
    let s = v.as_str()?;
    s.parse()
        .ok()
        .or_else(|| list.iter().position(|x| *x == s).map(|i| i as i32))
}

async fn cad_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let model = q
        .get("attribute_model")
        .and_then(|m| enum_val(&json!(m), &ATTR_MODELS));
    let rows: Vec<Cad> = sqlx::query_as(&format!(
        "SELECT {CAD_COLS} FROM custom_attribute_definitions WHERE account_id = $1 AND ($2::int IS NULL OR attribute_model = $2) ORDER BY id"
    ))
    .bind(account_id)
    .bind(model)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!(rows.iter().map(Cad::json).collect::<Vec<_>>())))
}

async fn cad_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let c: Cad = sqlx::query_as(&format!(
        "SELECT {CAD_COLS} FROM custom_attribute_definitions WHERE id = $1 AND account_id = $2"
    ))
    .bind(id)
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(c.json()))
}

fn cad_body(b: &Value) -> &Value {
    if b["custom_attribute_definition"].is_object() {
        &b["custom_attribute_definition"]
    } else {
        b
    }
}

async fn cad_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let b = cad_body(&b);
    let key = s(b, "attribute_key")
        .filter(|k| !k.trim().is_empty())
        .ok_or_else(|| ApiError::bad("Attribute key can't be blank"))?;
    let model = enum_val(&b["attribute_model"], &ATTR_MODELS).unwrap_or(0);
    let taken: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM custom_attribute_definitions WHERE account_id = $1 AND attribute_key = $2 AND attribute_model = $3")
            .bind(account_id)
            .bind(&key)
            .bind(model)
            .fetch_optional(&st.db)
            .await?;
    if taken.is_some() {
        return Err(ApiError::bad("Attribute key has already been taken"));
    }
    let c: Cad = sqlx::query_as(&format!(
        "INSERT INTO custom_attribute_definitions (attribute_display_name, attribute_key, attribute_display_type, attribute_model,
            account_id, attribute_description, attribute_values, regex_pattern, regex_cue, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, '[]'::jsonb), $8, $9, now(), now()) RETURNING {CAD_COLS}"
    ))
    .bind(s(b, "attribute_display_name"))
    .bind(key)
    .bind(enum_val(&b["attribute_display_type"], &DISPLAY_TYPES).unwrap_or(0))
    .bind(model)
    .bind(account_id)
    .bind(s(b, "attribute_description"))
    .bind(b.get("attribute_values").filter(|v| v.is_array()))
    .bind(s(b, "regex_pattern"))
    .bind(s(b, "regex_cue"))
    .fetch_one(&st.db)
    .await?;
    Ok(Json(c.json()))
}

async fn cad_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let b = cad_body(&b);
    let c: Cad = sqlx::query_as(&format!(
        "UPDATE custom_attribute_definitions SET attribute_display_name = COALESCE($1, attribute_display_name),
           attribute_description = COALESCE($2, attribute_description), attribute_values = COALESCE($3, attribute_values),
           regex_pattern = COALESCE($4, regex_pattern), regex_cue = COALESCE($5, regex_cue), updated_at = now()
         WHERE id = $6 AND account_id = $7 RETURNING {CAD_COLS}"
    ))
    .bind(s(b, "attribute_display_name"))
    .bind(s(b, "attribute_description"))
    .bind(b.get("attribute_values").filter(|v| v.is_array()))
    .bind(s(b, "regex_pattern"))
    .bind(s(b, "regex_cue"))
    .bind(id)
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(c.json()))
}

async fn cad_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let n =
        sqlx::query("DELETE FROM custom_attribute_definitions WHERE id = $1 AND account_id = $2")
            .bind(id)
            .bind(account_id)
            .execute(&st.db)
            .await?;
    if n.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({})))
}

// ---------- custom filters (per user) ----------
// filter_type: 0 conversation, 1 contact, 2 report.

const FILTER_TYPES: [&str; 3] = ["conversation", "contact", "report"];

#[derive(sqlx::FromRow)]
struct Cf {
    id: i64,
    name: String,
    filter_type: i32,
    query: Value,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
}
impl Cf {
    fn json(&self) -> Value {
        json!({
            "id": self.id, "name": self.name, "filter_type": FILTER_TYPES.get(self.filter_type as usize).copied().unwrap_or("conversation"),
            "query": self.query, "created_at": self.created_at, "updated_at": self.updated_at,
        })
    }
}
const CF_COLS: &str = "id, name, filter_type, query, created_at, updated_at";

async fn cf_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let ft = q
        .get("filter_type")
        .and_then(|t| enum_val(&json!(t), &FILTER_TYPES))
        .unwrap_or(0);
    let rows: Vec<Cf> = sqlx::query_as(&format!(
        "SELECT {CF_COLS} FROM custom_filters WHERE account_id = $1 AND user_id = $2 AND filter_type = $3 ORDER BY id"
    ))
    .bind(account_id)
    .bind(user.id)
    .bind(ft)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!(rows.iter().map(Cf::json).collect::<Vec<_>>())))
}

async fn cf_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let c: Cf = sqlx::query_as(&format!(
        "SELECT {CF_COLS} FROM custom_filters WHERE id = $1 AND account_id = $2 AND user_id = $3"
    ))
    .bind(id)
    .bind(account_id)
    .bind(user.id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(c.json()))
}

async fn cf_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let b = if b["custom_filter"].is_object() {
        &b["custom_filter"]
    } else {
        &b
    };
    let name = s(b, "name")
        .filter(|n| !n.trim().is_empty())
        .ok_or_else(|| ApiError::bad("Name can't be blank"))?;
    let c: Cf = sqlx::query_as(&format!(
        "INSERT INTO custom_filters (name, filter_type, query, account_id, user_id, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, now(), now()) RETURNING {CF_COLS}"
    ))
    .bind(name)
    .bind(enum_val(&b["filter_type"], &FILTER_TYPES).unwrap_or(0))
    .bind(b.get("query").cloned().unwrap_or(json!({})))
    .bind(account_id)
    .bind(user.id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(c.json()))
}

async fn cf_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let b = if b["custom_filter"].is_object() {
        &b["custom_filter"]
    } else {
        &b
    };
    let c: Cf = sqlx::query_as(&format!(
        "UPDATE custom_filters SET name = COALESCE($1, name), query = COALESCE($2, query), updated_at = now()
         WHERE id = $3 AND account_id = $4 AND user_id = $5 RETURNING {CF_COLS}"
    ))
    .bind(s(b, "name"))
    .bind(b.get("query").filter(|q| !q.is_null()))
    .bind(id)
    .bind(account_id)
    .bind(user.id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(c.json()))
}

async fn cf_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let n = sqlx::query(
        "DELETE FROM custom_filters WHERE id = $1 AND account_id = $2 AND user_id = $3",
    )
    .bind(id)
    .bind(account_id)
    .bind(user.id)
    .execute(&st.db)
    .await?;
    if n.rows_affected() == 0 {
        return Err(ApiError::not_found());
    }
    Ok(Json(json!({})))
}

// ---------- notifications ----------
// Notifications are generated asynchronously by src/listeners/notifications.rs on conversation/message/mention events.

#[derive(sqlx::FromRow)]
struct Notif {
    id: i64,
    notification_type: i32,
    primary_actor_type: String,
    primary_actor_id: i64,
    read_at: Option<NaiveDateTime>,
    created_at: NaiveDateTime,
    last_activity_at: Option<NaiveDateTime>,
    snoozed_until: Option<NaiveDateTime>,
    meta: Option<Value>,
}
impl Notif {
    fn json(&self, user: &CurrentUser, available: bool) -> Value {
        let mut out = json!({
            "id": self.id,
            "notification_type": NOTIFICATION_TYPES.get((self.notification_type - 1).max(0) as usize).copied().unwrap_or("conversation_creation"),
            "available": available,
            "primary_actor_type": self.primary_actor_type,
            "primary_actor_id": self.primary_actor_id,
            "read_at": self.read_at,
            "created_at": self.created_at.and_utc().timestamp(),
            "last_activity_at": ts(self.last_activity_at),
            "snoozed_until": self.snoozed_until,
        });
        if available {
            let obj = out.as_object_mut().expect("object");
            obj.insert("push_message_title".into(), json!(""));
            obj.insert("push_message_body".into(), json!(""));
            obj.insert(
                "primary_actor".into(),
                json!({ "id": self.primary_actor_id }),
            );
            obj.insert("secondary_actor".into(), Value::Null);
            obj.insert(
                "user".into(),
                json!({ "id": user.id, "name": user.name, "type": "user" }),
            );
            obj.insert("meta".into(), self.meta.clone().unwrap_or(json!({})));
        }
        out
    }
}

async fn accessible_conversation_ids(
    db: &Db,
    au: &AccountUser,
    conv_ids: &[i64],
) -> Result<HashSet<i64>, ApiError> {
    if conv_ids.is_empty() {
        return Ok(HashSet::new());
    }
    let rows: Vec<i64> = if au.is_admin() {
        sqlx::query_scalar(
            "SELECT id::bigint FROM conversations WHERE account_id = $1 AND id = ANY($2)",
        )
        .bind(au.account_id)
        .bind(conv_ids)
        .fetch_all(db)
        .await?
    } else {
        let sql = format!(
            "SELECT c.id::bigint FROM conversations c
             WHERE c.account_id = $1 AND c.id = ANY($2)
               AND (c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = $3)
                    OR c.team_id IN (SELECT team_id FROM team_members WHERE user_id = $3))
               AND {}",
            au.custom_scope_sql("$3")
        );
        sqlx::query_scalar(&sql)
            .bind(au.account_id)
            .bind(conv_ids)
            .bind(au.user_id)
            .fetch_all(db)
            .await?
    };
    Ok(rows.into_iter().collect())
}

async fn ensure_notif_accessible(db: &Db, au: &AccountUser, n: &Notif) -> Result<(), ApiError> {
    if n.primary_actor_type != "Conversation" {
        return Ok(());
    }
    let allowed = accessible_conversation_ids(db, au, &[n.primary_actor_id]).await?;
    if !allowed.contains(&n.primary_actor_id) {
        return Err(ApiError::not_found());
    }
    Ok(())
}

async fn unread(st: &AppState, account_id: i64, user_id: i64) -> Result<i64, ApiError> {
    Ok(sqlx::query_scalar("SELECT COUNT(*) FROM notifications WHERE account_id = $1 AND user_id = $2 AND read_at IS NULL")
        .bind(account_id)
        .bind(user_id)
        .fetch_one(&st.db)
        .await?)
}

async fn notif_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let page = q
        .get("page")
        .and_then(|p| p.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let rows: Vec<Notif> = sqlx::query_as(
        "SELECT id, notification_type, primary_actor_type, primary_actor_id, read_at, created_at, last_activity_at, snoozed_until, meta
         FROM notifications WHERE account_id = $1 AND user_id = $2 ORDER BY last_activity_at DESC NULLS LAST, id DESC LIMIT 15 OFFSET $3",
    )
    .bind(account_id)
    .bind(user.id)
    .bind((page - 1) * 15)
    .fetch_all(&st.db)
    .await?;
    let conv_ids: Vec<i64> = rows
        .iter()
        .filter(|n| n.primary_actor_type == "Conversation")
        .map(|n| n.primary_actor_id)
        .collect();
    let accessible = accessible_conversation_ids(&st.db, &au, &conv_ids).await?;
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notifications WHERE account_id = $1 AND user_id = $2",
    )
    .bind(account_id)
    .bind(user.id)
    .fetch_one(&st.db)
    .await?;
    Ok(Json(json!({ "data": {
        "meta": { "unread_count": unread(&st, account_id, user.id).await?, "count": count, "current_page": page },
        "payload": rows.iter().map(|n| {
            let available = n.primary_actor_type != "Conversation" || accessible.contains(&n.primary_actor_id);
            n.json(&user, available)
        }).collect::<Vec<_>>(),
    } })))
}

async fn notif_unread(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    Ok(Json(json!(unread(&st, account_id, user.id).await?)))
}

async fn notif_read_all(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    body: Bytes,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let parsed: Option<Value> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        Some(serde_json::from_slice(&body).map_err(|_| ApiError::bad("invalid json"))?)
    };
    if let Some(ref b) = parsed
        && b.get("primary_actor_type").and_then(Value::as_str) == Some("Conversation")
        && let Some(actor_id) = b
            .get("primary_actor_id")
            .and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
    {
        let accessible = accessible_conversation_ids(&st.db, &au, &[actor_id]).await?;
        if !accessible.contains(&actor_id) {
            return Err(ApiError::not_found());
        }
        sqlx::query(
            "UPDATE notifications SET read_at = now()
             WHERE account_id = $1 AND user_id = $2
               AND primary_actor_type = 'Conversation' AND primary_actor_id = $3 AND read_at IS NULL",
        )
        .bind(account_id)
        .bind(user.id)
        .bind(actor_id)
        .execute(&st.db)
        .await?;
        return Ok(Json(json!({})));
    }
    sqlx::query("UPDATE notifications SET read_at = now() WHERE account_id = $1 AND user_id = $2 AND read_at IS NULL")
        .bind(account_id)
        .bind(user.id)
        .execute(&st.db)
        .await?;
    Ok(Json(json!({})))
}

async fn notif_read(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let n = notif_one(&st, &user, account_id, id).await?;
    ensure_notif_accessible(&st.db, &au, &n).await?;
    sqlx::query("UPDATE notifications SET read_at = now() WHERE id = $1 AND account_id = $2 AND user_id = $3")
        .bind(id)
        .bind(account_id)
        .bind(user.id)
        .execute(&st.db)
        .await?;
    Ok(Json(json!({})))
}

async fn notif_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    sqlx::query("DELETE FROM notifications WHERE id = $1 AND account_id = $2 AND user_id = $3")
        .bind(id)
        .bind(account_id)
        .bind(user.id)
        .execute(&st.db)
        .await?;
    Ok(Json(json!({})))
}

/// Mirrors NotificationsController#destroy_all: type=read deletes read ones, anything else deletes all.
async fn notif_destroy_all(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let read_only = q.get("type").map(String::as_str) == Some("read");
    sqlx::query("DELETE FROM notifications WHERE account_id = $1 AND user_id = $2 AND ($3 = false OR read_at IS NOT NULL)")
        .bind(account_id)
        .bind(user.id)
        .bind(read_only)
        .execute(&st.db)
        .await?;
    Ok(Json(json!({})))
}

async fn notif_one(
    st: &AppState,
    user: &CurrentUser,
    account_id: i64,
    id: i64,
) -> Result<Notif, ApiError> {
    sqlx::query_as(
        "SELECT id, notification_type, primary_actor_type, primary_actor_id, read_at, created_at, last_activity_at, snoozed_until, meta
         FROM notifications WHERE id = $1 AND account_id = $2 AND user_id = $3",
    )
    .bind(id)
    .bind(account_id)
    .bind(user.id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)
}

/// Mirrors NotificationsController#snooze: `snoozed_until` is a unix timestamp; clears last_snoozed_at in meta.
async fn notif_snooze(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let n = notif_one(&st, &user, account_id, id).await?;
    ensure_notif_accessible(&st.db, &au, &n).await?;
    let until = match &body["snoozed_until"] {
        Value::Null => None,
        v => {
            let secs = v
                .as_i64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                .ok_or_else(|| ApiError::bad("snoozed_until must be a unix timestamp"))?;
            Some(
                chrono::DateTime::from_timestamp(secs, 0)
                    .ok_or_else(|| ApiError::bad("snoozed_until is out of range"))?
                    .naive_utc(),
            )
        }
    };
    if body.get("snoozed_until").is_some() {
        let mut meta = n.meta.clone().unwrap_or(json!({}));
        if let Some(m) = meta.as_object_mut() {
            m.insert("last_snoozed_at".into(), Value::Null);
        }
        sqlx::query("UPDATE notifications SET snoozed_until = $1, meta = $2, updated_at = now() WHERE id = $3 AND account_id = $4 AND user_id = $5")
            .bind(until)
            .bind(meta)
            .bind(id)
            .bind(account_id)
            .bind(user.id)
            .execute(&st.db)
            .await?;
    }
    let n = notif_one(&st, &user, account_id, id).await?;
    Ok(Json(n.json(&user, true)))
}

/// Mirrors NotificationsController#unread: clears read_at and returns the notification.
async fn notif_unread_one(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let n = notif_one(&st, &user, account_id, id).await?;
    ensure_notif_accessible(&st.db, &au, &n).await?;
    sqlx::query("UPDATE notifications SET read_at = NULL, updated_at = now() WHERE id = $1 AND account_id = $2 AND user_id = $3")
        .bind(id)
        .bind(account_id)
        .bind(user.id)
        .execute(&st.db)
        .await?;
    let n = notif_one(&st, &user, account_id, id).await?;
    Ok(Json(n.json(&user, true)))
}

// ---------- notification settings (bit flags, bit i <-> NOTIFICATION_TYPES[i]) ----------

fn flags_to_names(prefix: &str, flags: i32) -> Vec<String> {
    NOTIFICATION_TYPES
        .iter()
        .enumerate()
        .filter(|(i, _)| flags >> i & 1 == 1)
        .map(|(_, n)| format!("{prefix}_{n}"))
        .collect()
}
fn names_to_flags(prefix: &str, v: &Value) -> Option<i32> {
    let arr = v.as_array()?;
    Some(
        NOTIFICATION_TYPES
            .iter()
            .enumerate()
            .fold(0, |acc, (i, n)| {
                if arr
                    .iter()
                    .any(|x| x.as_str() == Some(&format!("{prefix}_{n}")))
                {
                    acc | 1 << i
                } else {
                    acc
                }
            }),
    )
}

async fn ns_json(st: &AppState, account_id: i64, user_id: i64) -> Result<Value, ApiError> {
    let r: Option<(i64, i32, i32)> = sqlx::query_as("SELECT id, email_flags, push_flags FROM notification_settings WHERE account_id = $1 AND user_id = $2")
        .bind(account_id as i32)
        .bind(user_id as i32)
        .fetch_optional(&st.db)
        .await?;
    let (id, e, p) = match r {
        Some(r) => r,
        None => sqlx::query_as(
            "INSERT INTO notification_settings (account_id, user_id, email_flags, push_flags, created_at, updated_at)
             VALUES ($1, $2, 0, 0, now(), now()) RETURNING id, email_flags, push_flags",
        )
        .bind(account_id as i32)
        .bind(user_id as i32)
        .fetch_one(&st.db)
        .await?,
    };
    Ok(json!({
        "id": id, "user_id": user_id, "account_id": account_id,
        "all_email_flags": flags_to_names("email", -1), "selected_email_flags": flags_to_names("email", e),
        "all_push_flags": flags_to_names("push", -1), "selected_push_flags": flags_to_names("push", p),
    }))
}

async fn ns_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    Ok(Json(ns_json(&st, account_id, user.id).await?))
}

async fn ns_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(b): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    ns_json(&st, account_id, user.id).await?; // ensure row exists
    let ns = &b["notification_settings"];
    sqlx::query(
        "UPDATE notification_settings SET email_flags = COALESCE($1, email_flags), push_flags = COALESCE($2, push_flags), updated_at = now()
         WHERE account_id = $3 AND user_id = $4",
    )
    .bind(names_to_flags("email", &ns["selected_email_flags"]))
    .bind(names_to_flags("push", &ns["selected_push_flags"]))
    .bind(account_id as i32)
    .bind(user.id as i32)
    .execute(&st.db)
    .await?;
    Ok(Json(ns_json(&st, account_id, user.id).await?))
}

// ---------- cache keys, search ----------

async fn cache_keys(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    Ok(Json(
        json!({ "cache_keys": crate::cable::cache_keys(account_id) }),
    ))
}

/// GET /search?q= (and /search/{contacts,conversations,messages}): ILIKE over contacts, messages. 15 per kind.
/// Agents only see conversations/messages from inboxes they belong to.
async fn search_all(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let Some(term) = q.get("q").map(|s| s.trim()).filter(|s| !s.is_empty()) else {
        return Ok(Json(
            json!({ "payload": { "contacts": [], "conversations": [], "messages": [], "articles": [] } }),
        ));
    };
    let pat = format!("%{term}%");
    let contacts: Vec<(i64, Option<String>, Option<String>, Option<String>, Option<String>, Option<NaiveDateTime>)> = sqlx::query_as(
        "SELECT id::bigint, name, email, phone_number, identifier, last_activity_at FROM contacts WHERE account_id = $1
           AND (name ILIKE $2 OR email ILIKE $2 OR phone_number ILIKE $2 OR identifier ILIKE $2)
         ORDER BY last_activity_at DESC NULLS LAST LIMIT 15",
    )
    .bind(account_id)
    .bind(&pat)
    .fetch_all(&st.db)
    .await?;
    // Chatwoot #11885/#15895: search must honor the custom role scope, email subject, and transcribed audio text.
    let visible = format!(
        "($3 OR c.inbox_id IN (SELECT inbox_id FROM inbox_members WHERE user_id = $4)) AND {}",
        au.custom_scope_sql("$4")
    );
    let msg_match = "(m.content ILIKE $2
        OR COALESCE(m.content_attributes::jsonb->'email'->>'subject', '') ILIKE $2
        OR EXISTS (SELECT 1 FROM attachments a WHERE a.message_id = m.id AND COALESCE(a.meta->>'transcribed_text', '') ILIKE $2))";
    let messages: Vec<(i64, Option<String>, i32, i64, i32, NaiveDateTime, bool, Option<String>, Option<i64>)> = sqlx::query_as(&format!(
        "SELECT m.id::bigint, m.content, m.message_type, c.display_id::bigint, m.inbox_id, m.created_at, m.private, m.sender_type, m.sender_id
         FROM messages m JOIN conversations c ON c.id = m.conversation_id
         WHERE m.account_id = $1 AND m.message_type IN (0, 1) AND {msg_match} AND {visible}
         ORDER BY m.created_at DESC LIMIT 15"
    ))
    .bind(account_id)
    .bind(&pat)
    .bind(au.is_admin())
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;
    let convs: Vec<(i64, NaiveDateTime, i64, Option<String>, Option<String>, Option<String>)> = sqlx::query_as(&format!(
        "SELECT DISTINCT ON (c.id) c.display_id::bigint, c.created_at, c.inbox_id::bigint, ct.name, ct.email, i.name
         FROM conversations c
         LEFT JOIN messages m ON m.conversation_id = c.id AND m.account_id = $1 AND m.message_type IN (0, 1)
         LEFT JOIN contacts ct ON ct.id = c.contact_id LEFT JOIN inboxes i ON i.id = c.inbox_id
         WHERE c.account_id = $1
           AND ((m.id IS NOT NULL AND {msg_match}) OR ct.name ILIKE $2 OR ct.email ILIKE $2 OR COALESCE(c.additional_attributes->>'mail_subject', '') ILIKE $2)
           AND {visible}
         ORDER BY c.id DESC LIMIT 15"
    ))
    .bind(account_id)
    .bind(&pat)
    .bind(au.is_admin())
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;
    let mut contact_rows = Vec::with_capacity(contacts.len());
    for c in &contacts {
        contact_rows.push(json!({
            "id": c.0, "name": c.1, "email": c.2, "phone_number": c.3, "identifier": c.4,
            "thumbnail": crate::storage::avatar_url(&st.db, "Contact", c.0).await,
            "additional_attributes": {}, "last_activity_at": ts(c.5),
        }));
    }
    Ok(Json(json!({ "payload": {
        "contacts": contact_rows,
        "messages": messages.iter().map(|m| json!({
            "id": m.0, "content": m.1, "message_type": m.2, "conversation_id": m.3, "inbox_id": m.4,
            "created_at": m.5.and_utc().timestamp(), "private": m.6, "sender_type": m.7, "sender_id": m.8,
            "content_type": "text", "content_attributes": {}, "attachments": [],
        })).collect::<Vec<_>>(),
        "conversations": convs.iter().map(|c| json!({
            "id": c.0, "account_id": account_id, "created_at": c.1.and_utc().timestamp(),
            "contact": { "name": c.3, "email": c.4 }, "inbox": { "id": c.2, "name": c.5 }, "message": {}, "agent": {},
        })).collect::<Vec<_>>(),
        "articles": [],
    } })))
}

// ---------- working hours ----------

async fn working_hours_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let inbox_id: Option<i64> = q.get("inbox_id").and_then(|v| v.parse().ok());
    let rows: Vec<(i64, Option<i64>, i32, bool, bool, Option<i32>, Option<i32>, Option<i32>, Option<i32>)> = sqlx::query_as(
        "SELECT id, inbox_id, day_of_week, COALESCE(closed_all_day, false), COALESCE(open_all_day, false),
                open_hour, open_minutes, close_hour, close_minutes
         FROM working_hours
         WHERE account_id = $1 AND ($2::bigint IS NULL OR inbox_id = $2)
         ORDER BY inbox_id NULLS FIRST, day_of_week",
    )
    .bind(account_id)
    .bind(inbox_id)
    .fetch_all(&st.db)
    .await?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "id": r.0,
                "inbox_id": r.1,
                "day_of_week": r.2,
                "closed_all_day": r.3,
                "open_all_day": r.4,
                "open_hour": r.5,
                "open_minutes": r.6,
                "close_hour": r.7,
                "close_minutes": r.8,
            })
        })
        .collect();
    Ok(Json(Value::Array(items)))
}

// ---------- integration apps catalog ----------

struct AppDef {
    id: &'static str,
    name: &'static str,
    short_description: &'static str,
    description: &'static str,
    logo: &'static str,
    hook_type: &'static str,
    allow_multiple_hooks: bool,
    visible_properties: &'static [&'static str],
    action: &'static str,
}

const INTEGRATION_APPS: &[AppDef] = &[
    AppDef {
        id: "webhook",
        name: "Webhooks",
        short_description: "Receive HTTP callbacks on account events.",
        description: "Webhook events provide real-time updates about activities in your Chatwoot account.",
        logo: "webhooks.png",
        hook_type: "account",
        allow_multiple_hooks: true,
        visible_properties: &[],
        action: "/webhook",
    },
    AppDef {
        id: "dashboard_apps",
        name: "Dashboard Apps",
        short_description: "Embed custom applications inside conversation sidebars.",
        description: "Dashboard Apps allow you to create and embed applications that display user information, orders, or payment history.",
        logo: "dashboard_apps.png",
        hook_type: "account",
        allow_multiple_hooks: true,
        visible_properties: &[],
        action: "/dashboard_apps",
    },
    AppDef {
        id: "openai",
        name: "OpenAI",
        short_description: "AI-powered reply suggestions, summarization, and message enhancement.",
        description: "Leverage large language models from OpenAI for reply suggestions, summarization, message rephrasing, and spell-checking.",
        logo: "openai.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &[],
        action: "/openai",
    },
    AppDef {
        id: "stripe",
        name: "Stripe",
        short_description: "View customer billing details in conversations.",
        description: "View customer details, subscriptions, and recent invoices from Stripe alongside your conversations.",
        logo: "stripe.svg",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &[],
        action: "/stripe",
    },
    AppDef {
        id: "linear",
        name: "Linear",
        short_description: "Create and link Linear issues directly from conversations.",
        description: "Create issues in Linear directly from your conversation window or link existing Linear issues.",
        logo: "linear.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &[],
        action: "https://linear.app/oauth/authorize",
    },
    AppDef {
        id: "notion",
        name: "Notion",
        short_description: "Integrate databases, documents and pages directly with Captain.",
        description: "Connect your Notion workspace to enable Captain to access and generate responses using your pages.",
        logo: "notion.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &[],
        action: "/notion",
    },
    AppDef {
        id: "slack",
        name: "Slack",
        short_description: "Receive notifications and respond to conversations directly in Slack.",
        description: "Integrate with Slack to receive notifications for new conversations and respond directly within Slack.",
        logo: "slack.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &["channel_name", "message_mode"],
        action: "https://slack.com/oauth/v2/authorize?scope=commands,chat:write,channels:read,channels:manage,channels:join,groups:read,groups:write,im:write,mpim:write,users:read,users:read.email,chat:write.customize,channels:history,groups:history,mpim:history,im:history,files:read,files:write",
    },
    AppDef {
        id: "dialogflow",
        name: "Dialogflow",
        short_description: "Build chatbots to handle initial queries before transferring to agents.",
        description: "Build chatbots with Dialogflow and integrate them into your inbox to handle initial queries.",
        logo: "dialogflow.png",
        hook_type: "inbox",
        allow_multiple_hooks: true,
        visible_properties: &["project_id", "region", "language_code"],
        action: "/dialogflow",
    },
    AppDef {
        id: "google_translate",
        name: "Google Translate",
        short_description: "Automatically translate customer messages for agents.",
        description: "Integrate Google Translate to detect message language and translate customer messages.",
        logo: "google-translate.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &["project_id"],
        action: "/google_translate",
    },
    AppDef {
        id: "dyte",
        name: "Cloudflare RealtimeKit",
        short_description: "Start video/voice calls with customers directly from Chatwoot.",
        description: "Start video/voice calls with customers directly from conversations.",
        logo: "dyte.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &["account_id", "app_id"],
        action: "/dyte",
    },
    AppDef {
        id: "shopify",
        name: "Shopify",
        short_description: "Access order details and customer data from your Shopify store.",
        description: "Connect your Shopify store to access order details, customer information, and product data.",
        logo: "shopify.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &[],
        action: "/shopify",
    },
    AppDef {
        id: "leadsquared",
        name: "LeadSquared",
        short_description: "Sync leads and conversation activities with LeadSquared.",
        description: "Connect LeadSquared CRM to capture leads and sync conversation transcripts.",
        logo: "leadsquared.png",
        hook_type: "account",
        allow_multiple_hooks: false,
        visible_properties: &["endpoint_url", "app_url", "timezone"],
        action: "/leadsquared",
    },
];

async fn app_json(st: &AppState, au: &AccountUser, def: &AppDef) -> Result<Value, ApiError> {
    let hooks_rows: Vec<(
        i64,
        i32,
        Option<i64>,
        Option<String>,
        i32,
        Option<Value>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT h.id, COALESCE(h.status, 1), h.inbox_id::bigint, i.name, COALESCE(h.hook_type, 0),
                h.settings, h.reference_id
         FROM integrations_hooks h
         LEFT JOIN inboxes i ON i.id = h.inbox_id AND i.account_id = h.account_id
         WHERE h.account_id = $1 AND h.app_id = $2
         ORDER BY h.id",
    )
    .bind(au.account_id as i32)
    .bind(def.id)
    .fetch_all(&st.db)
    .await?;

    let enabled = match def.id {
        "webhook" => {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM webhooks WHERE account_id = $1)",
            )
            .bind(au.account_id as i32)
            .fetch_one(&st.db)
            .await?
        }
        "dashboard_apps" => {
            sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM dashboard_apps WHERE account_id = $1)",
            )
            .bind(au.account_id)
            .fetch_one(&st.db)
            .await?
        }
        "shopify" | "stripe" => hooks_rows.iter().any(|h| h.1 == 1),
        _ => !hooks_rows.is_empty(),
    };

    let hooks: Vec<Value> = hooks_rows
        .into_iter()
        .map(|h| {
            let mut item = json!({
                "id": h.0,
                "app_id": def.id,
                "status": h.1 == 1,
                "inbox": h.2.map(|iid| json!({ "id": iid, "name": h.3 })),
                "account_id": au.account_id,
                "hook_type": if h.4 == 1 { "inbox" } else { "account" },
            });
            if au.is_admin() {
                let mut filtered = serde_json::Map::new();
                if let Some(Value::Object(map)) = h.5 {
                    for (k, v) in map {
                        if k == "refresh_token" {
                            continue;
                        }
                        if def.visible_properties.is_empty()
                            || def.visible_properties.contains(&k.as_str())
                        {
                            filtered.insert(k, v);
                        }
                    }
                }
                item["settings"] = Value::Object(filtered);
                item["reference_id"] = json!(h.6);
            }
            item
        })
        .collect();

    let mut out = json!({
        "id": def.id,
        "name": def.name,
        "description": def.description,
        "short_description": def.short_description,
        "enabled": enabled,
        "hooks": hooks,
    });
    if au.is_admin() {
        out["logo"] = json!(def.logo);
        out["hook_type"] = json!(def.hook_type);
        out["allow_multiple_hooks"] = json!(def.allow_multiple_hooks);
        out["visible_properties"] = json!(def.visible_properties);
        out["action"] = json!(def.action);
        out["button"] = json!(def.action);
    }
    Ok(out)
}

async fn integration_apps_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let mut payload = Vec::with_capacity(INTEGRATION_APPS.len());
    for def in INTEGRATION_APPS {
        if def.id == "slack" {
            payload.push(crate::slack::app(&st.db, au.account_id, au.is_admin()).await?);
        } else {
            payload.push(app_json(&st, &au, def).await?);
        }
    }
    Ok(Json(json!({ "payload": payload })))
}

async fn integration_apps_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, String)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    if id == "slack" {
        return Ok(Json(
            crate::slack::app(&st.db, au.account_id, au.is_admin()).await?,
        ));
    }
    let def = INTEGRATION_APPS
        .iter()
        .find(|d| d.id == id)
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(app_json(&st, &au, def).await?))
}

// ---------- branded email layout ----------

async fn branded_email_layout_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let body: Option<String> = sqlx::query_scalar(
        "SELECT body FROM email_templates
         WHERE account_id = $1 AND inbox_id IS NULL AND name = 'base' AND template_type = 0 AND locale = 0
         LIMIT 1",
    )
    .bind(account_id as i32)
    .fetch_optional(&st.db)
    .await?;
    Ok(Json(json!({ "branded_email_layout": body })))
}

async fn branded_email_layout_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    if body.get("branded_email_layout").is_some() {
        let raw = match &body["branded_email_layout"] {
            Value::Null => None,
            Value::String(s) if s == "null" || s.trim().is_empty() => None,
            Value::String(s) => Some(s.clone()),
            _ => {
                return Err(ApiError::bad(
                    "branded_email_layout must be a string or null",
                ));
            }
        };
        if let Some(ref html) = raw {
            if !html.contains("content_for_layout") {
                return Err(ApiError::bad("Body must include {{ content_for_layout }}"));
            }
            let existing_id: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM email_templates
                 WHERE account_id = $1 AND inbox_id IS NULL AND name = 'base' AND template_type = 0 AND locale = 0",
            )
            .bind(account_id as i32)
            .fetch_optional(&st.db)
            .await?;
            if let Some(eid) = existing_id {
                sqlx::query(
                    "UPDATE email_templates SET body = $2, updated_at = now() WHERE id = $1 AND account_id = $3",
                )
                .bind(eid)
                .bind(html)
                .bind(account_id as i32)
                .execute(&st.db)
                .await?;
            } else {
                sqlx::query(
                    "INSERT INTO email_templates (account_id, inbox_id, name, body, template_type, locale, created_at, updated_at)
                     VALUES ($1, NULL, 'base', $2, 0, 0, now(), now())",
                )
                .bind(account_id as i32)
                .bind(html)
                .execute(&st.db)
                .await?;
            }
        } else {
            sqlx::query(
                "DELETE FROM email_templates
                 WHERE account_id = $1 AND inbox_id IS NULL AND name = 'base' AND template_type = 0 AND locale = 0",
            )
            .bind(account_id as i32)
            .execute(&st.db)
            .await?;
        }
    }
    let current: Option<String> = sqlx::query_scalar(
        "SELECT body FROM email_templates
         WHERE account_id = $1 AND inbox_id IS NULL AND name = 'base' AND template_type = 0 AND locale = 0
         LIMIT 1",
    )
    .bind(account_id as i32)
    .fetch_optional(&st.db)
    .await?;
    Ok(Json(json!({ "branded_email_layout": current })))
}

// ---------- reporting events ----------

#[derive(sqlx::FromRow)]
struct ReportingEventRow {
    id: i64,
    name: Option<String>,
    value: Option<f64>,
    value_in_business_hours: Option<f64>,
    event_start_time: Option<NaiveDateTime>,
    event_end_time: Option<NaiveDateTime>,
    account_id: Option<i32>,
    inbox_id: Option<i32>,
    user_id: Option<i32>,
    conversation_id: Option<i32>,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
}

impl ReportingEventRow {
    fn json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "value": self.value,
            "value_in_business_hours": self.value_in_business_hours,
            "event_start_time": self.event_start_time,
            "event_end_time": self.event_end_time,
            "account_id": self.account_id,
            "inbox_id": self.inbox_id,
            "user_id": self.user_id,
            "conversation_id": self.conversation_id,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
        })
    }
}

async fn reporting_events_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> ApiResult {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let page = q
        .get("page")
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let offset = (page - 1) * 25;
    let since = q
        .get("since")
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0).map(|d| d.naive_utc()));
    let until = q
        .get("until")
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|s| chrono::DateTime::from_timestamp(s, 0).map(|d| d.naive_utc()));
    let inbox_id: Option<i32> = q.get("inbox_id").and_then(|v| v.parse().ok());
    let user_id: Option<i32> = q.get("user_id").and_then(|v| v.parse().ok());
    let name = q.get("name").filter(|v| !v.trim().is_empty()).cloned();

    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM reporting_events
         WHERE account_id = $1
           AND ($2::timestamp IS NULL OR created_at >= $2)
           AND ($3::timestamp IS NULL OR created_at <= $3)
           AND ($4::int IS NULL OR inbox_id = $4)
           AND ($5::int IS NULL OR user_id = $5)
           AND ($6::text IS NULL OR name = $6)",
    )
    .bind(account_id as i32)
    .bind(since)
    .bind(until)
    .bind(inbox_id)
    .bind(user_id)
    .bind(&name)
    .fetch_one(&st.db)
    .await?;

    let rows: Vec<ReportingEventRow> = sqlx::query_as(
        "SELECT id, name, value, value_in_business_hours, event_start_time, event_end_time,
                account_id, inbox_id, user_id, conversation_id, created_at, updated_at
         FROM reporting_events
         WHERE account_id = $1
           AND ($2::timestamp IS NULL OR created_at >= $2)
           AND ($3::timestamp IS NULL OR created_at <= $3)
           AND ($4::int IS NULL OR inbox_id = $4)
           AND ($5::int IS NULL OR user_id = $5)
           AND ($6::text IS NULL OR name = $6)
         ORDER BY created_at DESC
         LIMIT 25 OFFSET $7",
    )
    .bind(account_id as i32)
    .bind(since)
    .bind(until)
    .bind(inbox_id)
    .bind(user_id)
    .bind(&name)
    .bind(offset)
    .fetch_all(&st.db)
    .await?;

    Ok(Json(json!({
        "payload": rows.iter().map(ReportingEventRow::json).collect::<Vec<_>>(),
        "meta": { "count": total, "current_page": page },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notification_flags_roundtrip() {
        let names = flags_to_names("email", 0b101);
        assert_eq!(
            names,
            vec![
                "email_conversation_creation",
                "email_assigned_conversation_new_message"
            ]
        );
        assert_eq!(names_to_flags("email", &json!(names)), Some(0b101));
        assert_eq!(enum_val(&json!("contact_attribute"), &ATTR_MODELS), Some(1));
        assert_eq!(enum_val(&json!("1"), &ATTR_MODELS), Some(1));
    }

    #[test]
    fn canned_visibility_parsing() {
        assert_eq!(parse_canned_visibility(&json!({})).unwrap(), None);
        assert_eq!(
            parse_canned_visibility(&json!({ "visibility": null })).unwrap(),
            None
        );
        assert_eq!(
            parse_canned_visibility(&json!({ "visibility": "shared" })).unwrap(),
            Some(0)
        );
        assert_eq!(
            parse_canned_visibility(&json!({ "visibility": "personal" })).unwrap(),
            Some(1)
        );
        assert_eq!(
            parse_canned_visibility(&json!({ "canned_response": { "visibility": "personal" } }))
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            parse_canned_visibility(&json!({ "visibility": 0 })).unwrap(),
            Some(0)
        );
        assert_eq!(
            parse_canned_visibility(&json!({ "visibility": 1 })).unwrap(),
            Some(1)
        );
        assert!(parse_canned_visibility(&json!({ "visibility": "team" })).is_err());
        assert!(parse_canned_visibility(&json!({ "visibility": 2 })).is_err());
        assert!(parse_canned_visibility(&json!({ "visibility": true })).is_err());
    }
}
