//! Account Data Exports (contacts & conversations CSV/ZIP via ActiveStorage private blobs).
//! Mirrors Chatwoot DataExportsController + DataExports::Admission / Preview / Download.

pub mod jobs;
pub mod options;
pub mod rows;
pub mod selection;
pub mod writer;

use crate::tenant::Db;
use axum::{
    Json, Router,
    extract::{Path, RawQuery, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    common::{
        AccountUser, ApiError, ApiResult, AppState, CurrentUser, account_feature_enabled,
        require_account,
    },
    storage,
};

use options::{public_export_options, validate_contact_options, validate_conversation_options};
use rows::{iso_utc6, load_conversation_rows};
use selection::select_conversation_id_batch;

const PAGE_SIZE: i64 = 25;
const CAPACITY_LIMIT: i64 = 2;
const STALLED_AFTER_MINS: i64 = 15;
const EXPIRES_AFTER_DAYS: i64 = 30;
const DOWNLOAD_URL_TTL_SECS: i64 = 300;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/data_exports", get(index).post(create))
        .route("/data_exports/preview", post(preview))
        .route("/data_exports/{id}", get(show))
        .route("/data_exports/{id}/retry", post(retry))
        .route("/data_exports/{id}/rerun", post(rerun))
        .route("/data_exports/{id}/download", get(download))
}

pub(crate) async fn requester_still_authorized(
    db: &Db,
    account_id: i64,
    initiated_by_id: Option<i64>,
    data_type: &str,
) -> Result<bool, ApiError> {
    let Some(uid) = initiated_by_id else {
        return Ok(false);
    };
    let role: Option<(i32, Option<Vec<String>>)> = sqlx::query_as(
        "SELECT COALESCE(au.role, 0), cr.permissions
         FROM account_users au
         LEFT JOIN custom_roles cr ON cr.id = au.custom_role_id AND cr.account_id = au.account_id
         WHERE au.account_id = $1 AND au.user_id = $2",
    )
    .bind(account_id)
    .bind(uid)
    .fetch_optional(db)
    .await?;

    let Some((role_int, perms)) = role else {
        return Ok(false);
    };
    if data_type == "conversations" {
        return Ok(role_int == 1);
    }
    Ok(role_int == 1
        || perms
            .as_ref()
            .is_some_and(|p| p.iter().any(|x| x == "contact_manage")))
}

fn export_status_str(code: i32) -> &'static str {
    match code {
        0 => "pending",
        1 => "processing",
        2 => "completed",
        3 => "failed",
        _ => "failed",
    }
}

fn can_view_export(au: &AccountUser, data_type: &str) -> bool {
    if data_type == "conversations" {
        au.is_admin()
    } else {
        au.can_export_contacts()
    }
}

fn scoped_data_types(au: &AccountUser) -> Vec<&'static str> {
    let mut types = Vec::new();
    if au.can_export_contacts() {
        types.push("contacts");
    }
    if au.is_admin() {
        types.push("conversations");
    }
    types
}

struct ExportRowMeta {
    id: i64,
    account_id: i64,
    initiated_by_id: Option<i64>,
    name: String,
    data_type: String,
    status: i32,
    export_options: Value,
    processed_records: i32,
    total_records: Option<i32>,
    error_message: Option<String>,
    started_at: Option<NaiveDateTime>,
    completed_at: Option<NaiveDateTime>,
    artifacts_expired_at: Option<NaiveDateTime>,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
    user_name: Option<String>,
    user_email: Option<String>,
    blob_id: Option<i64>,
    blob_filename: Option<String>,
    blob_service_name: Option<String>,
}

async fn fetch_export_meta(
    db: &Db,
    account_id: i64,
    id: i64,
) -> Result<Option<ExportRowMeta>, ApiError> {
    let r = sqlx::query(
        "SELECT de.id, de.account_id::bigint AS account_id, de.initiated_by_id,
                de.name, de.data_type, de.status, de.export_options,
                de.processed_records, de.total_records, de.error_message,
                de.started_at, de.completed_at, de.artifacts_expired_at,
                de.created_at, de.updated_at,
                u.name AS user_name, u.email AS user_email,
                b.id::bigint AS blob_id, b.filename AS blob_filename, b.service_name AS blob_service_name
         FROM data_exports de
         LEFT JOIN users u ON u.id = de.initiated_by_id
         LEFT JOIN active_storage_attachments a
           ON a.record_type = 'DataExport' AND a.record_id = de.id AND a.name = 'export_file'
         LEFT JOIN active_storage_blobs b ON b.id = a.blob_id
         WHERE de.id = $1 AND de.account_id = $2",
    )
    .bind(id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;

    let Some(r) = r else {
        return Ok(None);
    };
    Ok(Some(ExportRowMeta {
        id: r.try_get("id")?,
        account_id: r.try_get("account_id")?,
        initiated_by_id: r.try_get("initiated_by_id")?,
        name: r.try_get("name")?,
        data_type: r.try_get("data_type")?,
        status: r.try_get("status")?,
        export_options: r.try_get("export_options")?,
        processed_records: r.try_get("processed_records")?,
        total_records: r.try_get("total_records")?,
        error_message: r.try_get("error_message")?,
        started_at: r.try_get("started_at")?,
        completed_at: r.try_get("completed_at")?,
        artifacts_expired_at: r.try_get("artifacts_expired_at")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        user_name: r.try_get("user_name")?,
        user_email: r.try_get("user_email")?,
        blob_id: r.try_get("blob_id")?,
        blob_filename: r.try_get("blob_filename")?,
        blob_service_name: r.try_get("blob_service_name")?,
    }))
}

impl ExportRowMeta {
    fn file_format(&self) -> &'static str {
        if self.data_type == "conversations"
            && self
                .export_options
                .get("include_message_history")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            "zip"
        } else {
            "csv"
        }
    }

    fn expires_at_dt(&self) -> Option<NaiveDateTime> {
        self.completed_at
            .map(|c| c + chrono::Duration::days(EXPIRES_AFTER_DAYS))
    }

    fn stalled(&self, now_dt: NaiveDateTime) -> bool {
        matches!(self.status, 0 | 1)
            && self.updated_at <= now_dt - chrono::Duration::minutes(STALLED_AFTER_MINS)
    }

    fn expired(&self, now_dt: NaiveDateTime) -> bool {
        self.artifacts_expired_at.is_some() || self.expires_at_dt().is_some_and(|exp| exp <= now_dt)
    }

    fn download_expires_in(&self, now_dt: NaiveDateTime) -> i64 {
        let Some(exp) = self.expires_at_dt() else {
            return 0;
        };
        (exp - now_dt).num_seconds().clamp(0, DOWNLOAD_URL_TTL_SECS)
    }

    fn downloadable(&self, now_dt: NaiveDateTime) -> bool {
        self.status == 2
            && !self.expired(now_dt)
            && self.download_expires_in(now_dt) > 0
            && self.blob_id.is_some()
            && storage::is_private_storage()
            && self.blob_service_name.as_deref() != Some("public")
    }

    fn retryable(&self, now_dt: NaiveDateTime) -> bool {
        !self.expired(now_dt) && (self.status == 3 || self.stalled(now_dt))
    }

    fn can_rerun(&self, now_dt: NaiveDateTime) -> bool {
        self.data_type != "conversations"
            && (self.status == 2 || self.status == 3 || self.stalled(now_dt))
    }
}

async fn render_export_json(
    db: &Db,
    au: &AccountUser,
    meta: &ExportRowMeta,
) -> Result<Value, ApiError> {
    let now_dt = crate::common::now();
    let stalled = meta.stalled(now_dt);
    let downloadable = meta.downloadable(now_dt);
    let can_retry = if meta.retryable(now_dt) && can_view_export(au, &meta.data_type) {
        let feature_ok = meta.data_type == "contacts"
            || account_feature_enabled(db, meta.account_id, "reports").await?;
        feature_ok
            && requester_still_authorized(
                db,
                meta.account_id,
                meta.initiated_by_id,
                &meta.data_type,
            )
            .await?
    } else {
        false
    };
    let initiated_by = match (meta.initiated_by_id, meta.user_name.as_ref()) {
        (Some(uid), Some(name)) => json!({
            "id": uid,
            "name": name,
            "email": meta.user_email,
        }),
        _ => Value::Null,
    };

    Ok(json!({
        "id": meta.id,
        "name": meta.name,
        "data_type": meta.data_type,
        "status": export_status_str(meta.status),
        "processed_records": meta.processed_records,
        "total_records": meta.total_records,
        "error_message": meta.error_message,
        "created_at": iso_utc6(Some(meta.created_at)),
        "updated_at": iso_utc6(Some(meta.updated_at)),
        "started_at": iso_utc6(meta.started_at),
        "completed_at": iso_utc6(meta.completed_at),
        "artifacts_expired_at": iso_utc6(meta.artifacts_expired_at),
        "export_options": public_export_options(&meta.data_type, &meta.export_options),
        "file_format": meta.file_format(),
        "expires_at": iso_utc6(meta.expires_at_dt()),
        "can_retry": can_retry,
        "initiated_by": initiated_by,
        "stalled": stalled,
        "downloadable": downloadable,
        "can_rerun": meta.can_rerun(now_dt),
    }))
}

async fn count_account_active_exports<'e, E>(
    exec: E,
    account_id: i64,
    exclude_id: Option<i64>,
) -> Result<i64, ApiError>
where
    E: sqlx::PgExecutor<'e>,
{
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM data_exports
         WHERE account_id = $1 AND status IN (0, 1) AND ($2::bigint IS NULL OR id <> $2)",
    )
    .bind(account_id)
    .bind(exclude_id)
    .fetch_one(exec)
    .await?;
    Ok(n)
}

async fn build_index_payload(
    db: &Db,
    au: &AccountUser,
    before_id: Option<i64>,
    active_only: bool,
    limit: i64,
) -> Result<(Vec<Value>, bool, i64), ApiError> {
    let allowed_types: Vec<String> = scoped_data_types(au)
        .into_iter()
        .map(str::to_string)
        .collect();
    let ids: Vec<i64> = if allowed_types.is_empty() {
        Vec::new()
    } else if active_only {
        sqlx::query_scalar(
            "SELECT id FROM data_exports
             WHERE account_id = $1 AND data_type = ANY($2::varchar[])
               AND status IN (0, 1) AND ($3::bigint IS NULL OR id < $3)
             ORDER BY id DESC LIMIT $4",
        )
        .bind(au.account_id)
        .bind(&allowed_types)
        .bind(before_id)
        .bind(limit + 1)
        .fetch_all(db)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT id FROM data_exports
             WHERE account_id = $1 AND data_type = ANY($2::varchar[])
               AND ($3::bigint IS NULL OR id < $3)
             ORDER BY id DESC LIMIT $4",
        )
        .bind(au.account_id)
        .bind(&allowed_types)
        .bind(before_id)
        .bind(limit + 1)
        .fetch_all(db)
        .await?
    };

    let has_more = ids.len() as i64 > limit;
    let mut payload = Vec::new();
    for id in ids.into_iter().take(limit as usize) {
        if let Some(meta) = fetch_export_meta(db, au.account_id, id).await? {
            payload.push(render_export_json(db, au, &meta).await?);
        }
    }
    let in_use = count_account_active_exports(db, au.account_id, None).await?;
    Ok((payload, has_more, in_use))
}

async fn capacity_conflict_response(db: &Db, au: &AccountUser) -> Result<Response, ApiError> {
    let (payload, has_more, in_use) =
        build_index_payload(db, au, None, true, CAPACITY_LIMIT).await?;
    Ok((
        StatusCode::CONFLICT,
        Json(json!({
            "payload": payload,
            "has_more": has_more,
            "capacity": { "limit": CAPACITY_LIMIT, "in_use": in_use },
            "code": "export_limit_reached",
        })),
    )
        .into_response())
}

async fn create_export_internal(
    st: &AppState,
    au: &AccountUser,
    data_type: &str,
    validated_options: Value,
) -> Result<Result<Value, Response>, ApiError> {
    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id = $1 FOR UPDATE")
        .bind(au.account_id)
        .fetch_one(&mut *tx)
        .await?;

    let active_count = count_account_active_exports(&mut *tx, au.account_id, None).await?;
    if active_count >= CAPACITY_LIMIT {
        drop(tx);
        return Ok(Err(capacity_conflict_response(&st.db, au).await?));
    }

    let prefix = if data_type == "conversations" {
        "Conversations"
    } else {
        "Contacts"
    };
    let today = chrono::Utc::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    let export_name = format!("{prefix} - {today}");
    let run_id = uuid::Uuid::new_v4().to_string();

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO data_exports
           (account_id, initiated_by_id, name, data_type, status, export_options, active_run_id, processed_records, created_at, updated_at)
         VALUES ($1, $2, $3, $4, 0, $5, $6, 0, now(), now())
         RETURNING id",
    )
    .bind(au.account_id)
    .bind(au.user_id)
    .bind(&export_name)
    .bind(data_type)
    .bind(&validated_options)
    .bind(&run_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    jobs::spawn_export_job(st.clone(), id, run_id, data_type.to_string());

    let meta = fetch_export_meta(&st.db, au.account_id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Ok(render_export_json(&st.db, au, &meta).await?))
}

/// Entrypoint called by `POST /api/v1/accounts/{account_id}/contacts/export`.
pub(crate) async fn create_contact_export_from_contacts(
    st: &AppState,
    au: &AccountUser,
    body: Value,
) -> Result<Option<Response>, ApiError> {
    let raw = body
        .as_object()
        .ok_or_else(|| ApiError::bad("Export options must be an object."))?;
    let validated = validate_contact_options(&st.db, au.account_id, raw).await?;
    match create_export_internal(st, au, "contacts", validated).await? {
        Ok(_) => Ok(None),
        Err(conflict_resp) => Ok(Some(conflict_resp)),
    }
}

// GET /data_exports
async fn index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    RawQuery(raw_q): RawQuery,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    if !au.can_export_contacts() {
        return Err(ApiError::unauthorized());
    }

    let mut before_id: Option<i64> = None;
    let mut active_only = false;
    if let Some(q_str) = raw_q {
        for (k, v) in url::form_urlencoded::parse(q_str.as_bytes()) {
            if k == "before_id" {
                let parsed = v
                    .parse::<i64>()
                    .ok()
                    .filter(|&id| id > 0 && id.to_string() == v.as_ref())
                    .ok_or_else(|| ApiError::bad("before_id must be a positive export ID."))?;
                before_id = Some(parsed);
            } else if k == "status" {
                if v != "active" {
                    return Err(ApiError::bad("Unsupported export status filter."));
                }
                active_only = true;
            }
        }
    }

    let (payload, has_more, in_use) =
        build_index_payload(&st.db, &au, before_id, active_only, PAGE_SIZE).await?;
    if active_only {
        Ok(Json(json!({
            "payload": payload,
            "has_more": has_more,
            "capacity": { "limit": CAPACITY_LIMIT, "in_use": in_use },
        })))
    } else {
        Ok(Json(json!({
            "payload": payload,
            "has_more": has_more,
        })))
    }
}

// GET /data_exports/{id}
async fn show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let meta = fetch_export_meta(&st.db, account_id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if !can_view_export(&au, &meta.data_type) {
        return Err(ApiError::unauthorized());
    }
    Ok(Json(render_export_json(&st.db, &au, &meta).await?))
}

// POST /data_exports
async fn create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    body: Option<Json<Value>>,
) -> Result<Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let val = body.map(|b| b.0).unwrap_or_else(|| json!({}));
    let Some(obj) = val.as_object() else {
        return Err(ApiError::bad("Invalid export payload."));
    };

    let data_type = match obj.get("data_type") {
        None | Some(Value::Null) => "contacts",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Err(ApiError::bad("Unsupported export type.")),
    };

    match data_type {
        "conversations" => {
            if !au.is_admin() || !account_feature_enabled(&st.db, account_id, "reports").await? {
                return Err(ApiError::unauthorized());
            }
            let validated = validate_conversation_options(&st.db, account_id, obj).await?;
            match create_export_internal(&st, &au, "conversations", validated).await? {
                Ok(v) => Ok(Json(v).into_response()),
                Err(conflict) => Ok(conflict),
            }
        }
        "contacts" => {
            if !au.can_export_contacts() {
                return Err(ApiError::unauthorized());
            }
            let mut stripped = obj.clone();
            stripped.remove("data_type");
            let validated = validate_contact_options(&st.db, account_id, &stripped).await?;
            match create_export_internal(&st, &au, "contacts", validated).await? {
                Ok(v) => Ok(Json(v).into_response()),
                Err(conflict) => Ok(conflict),
            }
        }
        _ => Err(ApiError::bad("Unsupported export type.")),
    }
}

// POST /data_exports/preview
async fn preview(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    if !au.is_admin() || !account_feature_enabled(&st.db, account_id, "reports").await? {
        return Err(ApiError::unauthorized());
    }
    let Some(obj) = body.as_object() else {
        return Err(ApiError::bad("Unsupported conversation export options."));
    };
    let validated = validate_conversation_options(&st.db, account_id, obj).await?;
    let columns: Vec<String> = validated["columns"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let include_history = validated
        .get("include_message_history")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ids =
        select_conversation_id_batch(&st.db, account_id, &validated["filters"], None, 5).await?;
    let rows = load_conversation_rows(&st.db, account_id, &ids, &columns).await?;
    let json_rows: Vec<Value> = rows.into_iter().map(|(_, m)| Value::Object(m)).collect();
    Ok(Json(json!({
        "file_format": if include_history { "zip" } else { "csv" },
        "rows": json_rows,
    })))
}

// POST /data_exports/{id}/retry
async fn retry(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> Result<Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let meta = fetch_export_meta(&st.db, account_id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if !can_view_export(&au, &meta.data_type)
        || (meta.data_type == "conversations"
            && !account_feature_enabled(&st.db, account_id, "reports").await?)
    {
        return Err(ApiError::unauthorized());
    }

    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id = $1 FOR UPDATE")
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
    let locked_meta_row = sqlx::query(
        "SELECT initiated_by_id, data_type, status, completed_at, artifacts_expired_at, updated_at
         FROM data_exports WHERE id = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let init_uid: Option<i64> = locked_meta_row.try_get("initiated_by_id")?;
    let dt: String = locked_meta_row.try_get("data_type")?;
    let status: i32 = locked_meta_row.try_get("status")?;
    let completed_at: Option<NaiveDateTime> = locked_meta_row.try_get("completed_at")?;
    let artifacts_expired_at: Option<NaiveDateTime> =
        locked_meta_row.try_get("artifacts_expired_at")?;
    let updated_at: NaiveDateTime = locked_meta_row.try_get("updated_at")?;

    let now_dt = crate::common::now();
    let expired = artifacts_expired_at.is_some()
        || completed_at.is_some_and(|c| c + chrono::Duration::days(EXPIRES_AFTER_DAYS) <= now_dt);
    let stalled = matches!(status, 0 | 1)
        && updated_at <= now_dt - chrono::Duration::minutes(STALLED_AFTER_MINS);
    if expired || (status != 3 && !stalled) {
        return Ok((
            StatusCode::CONFLICT,
            Json(json!({ "code": "export_retry_unavailable" })),
        )
            .into_response());
    }

    if !requester_still_authorized(&st.db, account_id, init_uid, &dt).await? {
        return Err(ApiError::unauthorized());
    }

    let active_others = count_account_active_exports(&mut *tx, account_id, Some(id)).await?;
    if active_others >= CAPACITY_LIMIT {
        drop(tx);
        return capacity_conflict_response(&st.db, &au).await;
    }

    let new_run_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "UPDATE data_exports
         SET status = 0, active_run_id = $2, started_at = NULL, completed_at = NULL,
             processed_records = 0, total_records = NULL, error_message = NULL,
             notification_sent_at = NULL, updated_at = now()
         WHERE id = $1 AND account_id = $3",
    )
    .bind(id)
    .bind(&new_run_id)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    jobs::spawn_export_job(st.clone(), id, new_run_id, dt);
    let refreshed = fetch_export_meta(&st.db, account_id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(render_export_json(&st.db, &au, &refreshed).await?).into_response())
}

// POST /data_exports/{id}/rerun (deprecated, contacts-only)
async fn rerun(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> Result<Response, ApiError> {
    let au = require_account(&st.db, &user, account_id).await?;
    let meta = fetch_export_meta(&st.db, account_id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if meta.data_type == "conversations" || !can_view_export(&au, &meta.data_type) {
        return Err(ApiError::unauthorized());
    }

    let raw_obj = meta.export_options.as_object().cloned().unwrap_or_default();
    let validated = validate_contact_options(&st.db, account_id, &raw_obj).await?;

    let mut tx = st.db.begin().await?;
    sqlx::query("SELECT id FROM accounts WHERE id = $1 FOR UPDATE")
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;

    let prev = sqlx::query(
        "SELECT status, updated_at FROM data_exports WHERE id = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(id)
    .bind(account_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(ApiError::not_found)?;
    let prev_status: i32 = prev.try_get("status")?;
    let prev_updated: NaiveDateTime = prev.try_get("updated_at")?;
    let now_dt = crate::common::now();
    if matches!(prev_status, 0 | 1) {
        if prev_updated > now_dt - chrono::Duration::minutes(STALLED_AFTER_MINS) {
            return Err(ApiError::bad("This export is still running."));
        }
        sqlx::query(
            "UPDATE data_exports
             SET status = 3, completed_at = now(), active_run_id = NULL,
                 error_message = 'The stalled export was replaced by a new export.', updated_at = now()
             WHERE id = $1 AND account_id = $2",
        )
        .bind(id)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    }

    let active_count = count_account_active_exports(&mut *tx, account_id, None).await?;
    if active_count >= CAPACITY_LIMIT {
        drop(tx);
        return capacity_conflict_response(&st.db, &au).await;
    }

    let today = chrono::Utc::now()
        .date_naive()
        .format("%Y-%m-%d")
        .to_string();
    let export_name = format!("Contacts - {today}");
    let run_id = uuid::Uuid::new_v4().to_string();
    let new_id: i64 = sqlx::query_scalar(
        "INSERT INTO data_exports
           (account_id, initiated_by_id, name, data_type, status, export_options, active_run_id, processed_records, created_at, updated_at)
         VALUES ($1, $2, $3, 'contacts', 0, $4, $5, 0, now(), now())
         RETURNING id",
    )
    .bind(account_id)
    .bind(au.user_id)
    .bind(&export_name)
    .bind(&validated)
    .bind(&run_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    jobs::spawn_export_job(st.clone(), new_id, run_id, "contacts".into());
    let created = fetch_export_meta(&st.db, account_id, new_id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(render_export_json(&st.db, &au, &created).await?).into_response())
}

// GET /data_exports/{id}/download
async fn download(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let meta = fetch_export_meta(&st.db, account_id, id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    if !can_view_export(&au, &meta.data_type) {
        return Err(ApiError::unauthorized());
    }
    let now_dt = crate::common::now();
    if !meta.downloadable(now_dt) {
        return Err(ApiError::not_found());
    }
    let (Some(blob_id), Some(filename)) = (meta.blob_id, meta.blob_filename.as_deref()) else {
        return Err(ApiError::not_found());
    };
    let ttl = meta.download_expires_in(now_dt);
    let url = storage::blob_download_url(blob_id, filename, ttl);
    Ok(Json(json!({ "download_url": url })))
}
