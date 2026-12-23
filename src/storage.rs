//! File storage, ActiveStorage-compatible blobs, attachments, and avatars.
//! `routes()` is merged at the root router (`/rails/active_storage/...`).

use std::path::{Path as FsPath, PathBuf};

use axum::{
    Json, Router,
    extract::{Multipart, Path, Query, State, multipart::Field, multipart::MultipartError},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::NaiveDateTime;
use rand::Rng;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;

use crate::common::{ApiError, ApiResult, AppState, CurrentUser, now, require_account};
use crate::conversations::{CONV_COLS, Conv, MSG_COLS, Msg, emit, msg_json, reload};

pub const MAX_BYTES: usize = 40 * 1024 * 1024;
const DEFAULT_SECRET: &str = "pulsar-dev-secret-change-me";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/widget/direct_uploads",
            post(widget_direct_upload_create),
        )
        .route(
            "/rails/active_storage/disk_uploads/{key}",
            put(disk_upload_put),
        )
        .route(
            "/rails/active_storage/blobs/redirect/{signed_id}/{filename}",
            get(serve),
        )
        .route(
            "/rails/active_storage/blobs/{signed_id}/{filename}",
            get(serve),
        )
}

// ---------- disk service (Rails ActiveStorage Disk layout) ----------

fn storage_root() -> PathBuf {
    PathBuf::from(std::env::var("STORAGE_DIR").unwrap_or_else(|_| "./storage".into()))
}

fn valid_key(key: &str) -> bool {
    key.len() >= 4
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn blob_path_in(root: &FsPath, key: &str) -> PathBuf {
    root.join(&key[0..2]).join(&key[2..4]).join(key)
}

fn blob_path(key: &str) -> PathBuf {
    blob_path_in(&storage_root(), key)
}

fn new_key() -> String {
    const C: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut rng = rand::thread_rng();
    (0..28)
        .map(|_| C[rng.gen_range(0..C.len())] as char)
        .collect()
}

fn io_err(e: std::io::Error) -> ApiError {
    tracing::error!("storage io: {e}");
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, "Internal error".into())
}

fn mp_err(e: MultipartError) -> ApiError {
    ApiError(e.status(), e.body_text())
}

async fn write_file(path: &FsPath, bytes: &[u8]) -> Result<(), ApiError> {
    if let Some(p) = path.parent() {
        tokio::fs::create_dir_all(p).await.map_err(io_err)?;
    }
    tokio::fs::write(path, bytes).await.map_err(io_err)
}

/// Strip path components and control chars, cap length.
fn clean_name(raw: &str) -> String {
    let base: String = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .take(255)
        .collect();
    let t = base.trim();
    if t.is_empty() {
        "file".into()
    } else {
        t.to_string()
    }
}

/// Keep only a plausible `type/subtype` value, otherwise octet-stream (header-safe).
fn clean_ct(raw: Option<&str>) -> String {
    match raw {
        Some(c)
            if c.contains('/')
                && c.bytes()
                    .all(|b| b.is_ascii_graphic() && b != b';' || b == b';')
                && c.len() <= 255 =>
        {
            c.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        }
        _ => "application/octet-stream".into(),
    }
}

pub(crate) fn is_private_storage() -> bool {
    !std::env::var("ACTIVE_STORAGE_PUBLIC")
        .is_ok_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
}

pub(crate) fn generate_blob_key() -> String {
    new_key()
}

/// Insert file on disk plus `active_storage_blobs` row. Returns (blob_id, key).
pub(crate) async fn save_blob(
    db: &PgPool,
    bytes: &[u8],
    filename: &str,
    content_type: &str,
) -> Result<(i64, String), ApiError> {
    let key = new_key();
    let path = blob_path(&key);
    write_file(&path, bytes).await?;
    // ponytail: checksum is base64(sha256[..16]), not Rails' base64(md5). Nothing verifies it on read.
    let checksum = B64.encode(&Sha256::digest(bytes).to_vec()[..16]);
    let res: Result<i64, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO active_storage_blobs (key, filename, content_type, metadata, byte_size, checksum, created_at, service_name)
         VALUES ($1, $2, $3, '{\"identified\":true}', $4, $5, $6, 'local') RETURNING id::bigint",
    )
    .bind(&key)
    .bind(filename)
    .bind(content_type)
    .bind(bytes.len() as i64)
    .bind(&checksum)
    .bind(now())
    .fetch_one(db)
    .await;
    match res {
        Ok(id) => Ok((id, key)),
        Err(e) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(e.into())
        }
    }
}

/// Persist a pre-generated key from a local file into ActiveStorage blobs without buffering into RAM.
pub(crate) async fn save_blob_from_file(
    db: &PgPool,
    key: &str,
    src_path: &FsPath,
    filename: &str,
    content_type: &str,
) -> Result<i64, ApiError> {
    use tokio::io::AsyncReadExt;

    if !valid_key(key) {
        return Err(ApiError::bad("Invalid storage key"));
    }
    let dst_path = blob_path(key);
    if let Some(p) = dst_path.parent() {
        tokio::fs::create_dir_all(p).await.map_err(io_err)?;
    }
    tokio::fs::copy(src_path, &dst_path).await.map_err(io_err)?;

    let mut file = tokio::fs::File::open(&dst_path).await.map_err(io_err)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut byte_size: i64 = 0;
    loop {
        let n = file.read(&mut buf).await.map_err(io_err)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        byte_size += n as i64;
    }
    let checksum = B64.encode(&hasher.finalize()[..16]);
    let res: Result<i64, sqlx::Error> = sqlx::query_scalar(
        "INSERT INTO active_storage_blobs (key, filename, content_type, metadata, byte_size, checksum, created_at, service_name)
         VALUES ($1, $2, $3, '{\"identified\":true}', $4, $5, $6, 'local') RETURNING id::bigint",
    )
    .bind(key)
    .bind(filename)
    .bind(content_type)
    .bind(byte_size)
    .bind(&checksum)
    .bind(now())
    .fetch_one(db)
    .await;
    match res {
        Ok(id) => Ok(id),
        Err(e) => {
            let _ = tokio::fs::remove_file(&dst_path).await;
            Err(e.into())
        }
    }
}

/// Remove a disk file and unattached `active_storage_blobs` row by key (no-op if attached).
pub(crate) async fn purge_unattached_blob_by_key(db: &PgPool, key: &str) -> Result<(), ApiError> {
    if !valid_key(key) {
        return Ok(());
    }
    let unattached: Option<i64> = sqlx::query_scalar(
        "SELECT b.id::bigint FROM active_storage_blobs b
         WHERE b.key = $1 AND NOT EXISTS (SELECT 1 FROM active_storage_attachments a WHERE a.blob_id = b.id)",
    )
    .bind(key)
    .fetch_optional(db)
    .await?;
    let Some(blob_id) = unattached else {
        return Ok(());
    };
    let path = blob_path(key);
    if let Err(e) = tokio::fs::remove_file(&path).await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(io_err(e));
    }
    sqlx::query(
        "DELETE FROM active_storage_blobs b WHERE b.id = $1
         AND NOT EXISTS (SELECT 1 FROM active_storage_attachments a WHERE a.blob_id = b.id)",
    )
    .bind(blob_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Look up an attachment's blob `(blob_id, key, filename, service_name)`.
pub(crate) async fn find_attachment_blob(
    db: &PgPool,
    record_type: &str,
    record_id: i64,
    name: &str,
) -> Result<Option<(i64, String, String, String)>, ApiError> {
    let row = sqlx::query_as(
        "SELECT b.id::bigint, b.key, b.filename, COALESCE(b.service_name, 'local')
         FROM active_storage_attachments a
         JOIN active_storage_blobs b ON b.id = a.blob_id
         WHERE a.record_type = $1 AND a.record_id = $2 AND a.name = $3
         ORDER BY a.id LIMIT 1",
    )
    .bind(record_type)
    .bind(record_id)
    .bind(name)
    .fetch_optional(db)
    .await?;
    Ok(row)
}

/// Detach an attachment, deleting the underlying disk file & blob row only when no other attachment shares it.
pub(crate) async fn detach_and_purge_exclusive(
    db: &PgPool,
    record_type: &str,
    record_id: i64,
    name: &str,
) -> Result<(), ApiError> {
    let Some((blob_id, key, _, _)) = find_attachment_blob(db, record_type, record_id, name).await?
    else {
        return Ok(());
    };
    let mut tx = db.begin().await?;
    let locked_key: Option<String> =
        sqlx::query_scalar("SELECT key FROM active_storage_blobs WHERE id = $1 FOR UPDATE")
            .bind(blob_id)
            .fetch_optional(&mut *tx)
            .await?;
    let other_refs: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM active_storage_attachments
         WHERE blob_id = $1 AND NOT (record_type = $2 AND record_id = $3 AND name = $4)",
    )
    .bind(blob_id)
    .bind(record_type)
    .bind(record_id)
    .bind(name)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM active_storage_attachments WHERE record_type = $1 AND record_id = $2 AND name = $3",
    )
    .bind(record_type)
    .bind(record_id)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    if other_refs == 0
        && let Some(k) = locked_key
            .filter(|k| valid_key(k))
            .or_else(|| valid_key(&key).then_some(key))
    {
        let path = blob_path(&k);
        if let Err(e) = tokio::fs::remove_file(&path).await
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(io_err(e));
        }
        sqlx::query("DELETE FROM active_storage_blobs WHERE id = $1")
            .bind(blob_id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

// ---------- staging helpers for chunked conversation exports ----------

fn valid_staging_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 80
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn staging_root() -> PathBuf {
    storage_root().join("data-export-staging")
}

fn resolve_staging_dir(prefix: &str) -> Result<PathBuf, ApiError> {
    let trimmed = prefix.trim_matches('/');
    let mut dir = storage_root();
    let mut parts = trimmed.split('/');
    if parts.next() != Some("data-export-staging") {
        return Err(ApiError::bad("Invalid staging prefix"));
    }
    dir = dir.join("data-export-staging");
    for seg in parts {
        if !valid_staging_segment(seg) {
            return Err(ApiError::bad("Invalid staging prefix"));
        }
        dir = dir.join(seg);
    }
    Ok(dir)
}

pub(crate) fn staging_file_path(prefix: &str, filename: &str) -> Result<PathBuf, ApiError> {
    if !matches!(filename, "conversations.csv" | "messages.jsonl") {
        return Err(ApiError::bad("Invalid staging filename"));
    }
    Ok(resolve_staging_dir(prefix)?.join(filename))
}

pub(crate) async fn staging_write_file(
    prefix: &str,
    filename: &str,
    src_path: &FsPath,
) -> Result<(), ApiError> {
    let dst = staging_file_path(prefix, filename)?;
    if let Some(p) = dst.parent() {
        tokio::fs::create_dir_all(p).await.map_err(io_err)?;
    }
    tokio::fs::copy(src_path, &dst).await.map_err(io_err)?;
    Ok(())
}

pub(crate) async fn staging_delete_prefix(prefix: &str) -> Result<(), ApiError> {
    let dir = resolve_staging_dir(prefix)?;
    match tokio::fs::remove_dir_all(&dir).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

pub(crate) async fn staging_delete_export(export_id: i64) -> Result<(), ApiError> {
    let dir = staging_root().join(export_id.to_string());
    match tokio::fs::remove_dir_all(&dir).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

/// Link blob to a record (Rails `attach`). Used for `Attachment#file` and `User#avatar`.
pub(crate) async fn attach(
    db: &PgPool,
    record_type: &str,
    record_id: i64,
    name: &str,
    blob_id: i64,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(name)
    .bind(record_type)
    .bind(record_id)
    .bind(blob_id)
    .bind(now())
    .execute(db)
    .await?;
    Ok(())
}

/// Replace the single attachment `(record_type, record_id, name)` in one transaction.
/// Returns the blob ids that were detached so the caller can purge them.
pub(crate) async fn swap_attachment(
    db: &PgPool,
    record_type: &str,
    record_id: i64,
    name: &str,
    blob_id: Option<i64>,
) -> Result<Vec<i64>, ApiError> {
    let mut tx = db.begin().await?;
    let old: Vec<i64> = sqlx::query_scalar(
        "DELETE FROM active_storage_attachments WHERE record_type = $1 AND record_id = $2 AND name = $3 RETURNING blob_id",
    )
    .bind(record_type)
    .bind(record_id)
    .bind(name)
    .fetch_all(&mut *tx)
    .await?;
    if let Some(b) = blob_id {
        sqlx::query("INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at) VALUES ($1, $2, $3, $4, $5)")
            .bind(name)
            .bind(record_type)
            .bind(record_id)
            .bind(b)
            .bind(now())
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(old)
}

/// Delete blob rows (and files) that no attachment references anymore.
async fn purge_blobs(db: &PgPool, ids: &[i64]) {
    for id in ids {
        let key: Option<String> = sqlx::query_scalar(
            "DELETE FROM active_storage_blobs b WHERE b.id = $1
               AND NOT EXISTS (SELECT 1 FROM active_storage_attachments a WHERE a.blob_id = b.id)
             RETURNING key",
        )
        .bind(id)
        .fetch_optional(db)
        .await
        .unwrap_or_else(|e| {
            tracing::error!("purge blob {id}: {e}");
            None
        });
        if let Some(k) = key {
            let _ = tokio::fs::remove_file(blob_path(&k)).await;
        }
    }
}

// ---------- signed URLs ----------

fn secret() -> String {
    std::env::var("SECRET_KEY_BASE").unwrap_or_else(|_| DEFAULT_SECRET.into())
}

/// RFC 2104 HMAC-SHA256 built on sha2 (no extra crate).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        let d = Sha256::digest(key).to_vec();
        k[..32].copy_from_slice(&d);
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    let mut inner = Sha256::new();
    inner.update(&ipad);
    inner.update(msg);
    let inner = inner.finalize().to_vec();
    let mut outer = Sha256::new();
    outer.update(&opad);
    outer.update(&inner);
    outer.finalize().to_vec()
}

fn sig_for(blob_id: i64) -> String {
    hex::encode(hmac_sha256(
        secret().as_bytes(),
        format!("blob:{blob_id}").as_bytes(),
    ))[..32]
        .to_string()
}

pub(crate) fn signed_id(blob_id: i64) -> String {
    format!("{blob_id}--{}", sig_for(blob_id))
}

pub(crate) fn verify_signed_id(s: &str) -> Option<i64> {
    let (id_s, sig) = s.split_once("--")?;
    let id: i64 = id_s.parse().ok()?;
    if id <= 0 {
        return None;
    }
    let expected = sig_for(id);
    // constant-time compare
    if sig.len() != expected.len() {
        return None;
    }
    let diff = sig
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    if diff == 0 { Some(id) } else { None }
}

/// Percent-encode everything except RFC 3986 unreserved chars.
fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'.' || b == b'_' || b == b'~' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub(crate) fn blob_url(blob_id: i64, filename: &str) -> String {
    format!(
        "/rails/active_storage/blobs/redirect/{}/{}",
        signed_id(blob_id),
        pct(filename)
    )
}

fn dl_sig(blob_id: i64, exp: i64, disp: &str) -> String {
    hex::encode(hmac_sha256(
        secret().as_bytes(),
        format!("dl:{blob_id}:{exp}:{disp}").as_bytes(),
    ))[..32]
        .to_string()
}

pub(crate) fn blob_download_url(blob_id: i64, filename: &str, expires_in_secs: i64) -> String {
    let exp = chrono::Utc::now().timestamp() + expires_in_secs.max(1);
    let disp = "attachment";
    let sig = dl_sig(blob_id, exp, disp);
    format!(
        "/rails/active_storage/blobs/redirect/{}/{}?exp={exp}&disp={disp}&sig={sig}",
        signed_id(blob_id),
        pct(filename)
    )
}

#[derive(serde::Deserialize, Default)]
struct ServeQuery {
    exp: Option<i64>,
    disp: Option<String>,
    sig: Option<String>,
}

// ---------- serving ----------

fn inline_ok(ct: &str) -> bool {
    (ct.starts_with("image/") && ct != "image/svg+xml")
        || ct.starts_with("audio/")
        || ct.starts_with("video/")
        || ct == "application/pdf"
        || ct == "text/plain"
}

fn ct_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

async fn serve(
    State(st): State<AppState>,
    Path((signed, _filename)): Path<(String, String)>,
    Query(q): Query<ServeQuery>,
) -> ApiResult<Response> {
    let blob_id = verify_signed_id(&signed).ok_or_else(ApiError::not_found)?;
    let force_attachment = if q.exp.is_some() || q.disp.is_some() || q.sig.is_some() {
        let (Some(exp), Some(disp), Some(sig)) = (q.exp, q.disp.as_deref(), q.sig.as_deref())
        else {
            return Err(ApiError::not_found());
        };
        if exp <= chrono::Utc::now().timestamp() {
            return Err(ApiError::not_found());
        }
        let expected = dl_sig(blob_id, exp, disp);
        if !ct_eq(sig, &expected) {
            return Err(ApiError::not_found());
        }
        disp == "attachment"
    } else {
        false
    };
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT key, filename, content_type FROM active_storage_blobs WHERE id = $1",
    )
    .bind(blob_id)
    .fetch_optional(&st.db)
    .await?;
    let (key, filename, ct) = row.ok_or_else(ApiError::not_found)?;
    if !valid_key(&key) {
        return Err(ApiError::not_found());
    }
    let bytes = tokio::fs::read(blob_path(&key))
        .await
        .map_err(|_| ApiError::not_found())?;
    let ct = ct
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "application/octet-stream".into());
    let disp = if force_attachment || !inline_ok(&ct) {
        "attachment"
    } else {
        "inline"
    };
    let ascii: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cd = format!(
        "{disp}; filename=\"{ascii}\"; filename*=UTF-8''{}",
        pct(&filename)
    );
    Ok((
        [
            (header::CONTENT_TYPE, ct),
            (header::CONTENT_DISPOSITION, cd),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
        ],
        bytes,
    )
        .into_response())
}

// ---------- attachments in messages ----------

fn file_type_name(t: i32) -> &'static str {
    match t {
        0 => "image",
        1 => "audio",
        2 => "video",
        4 => "location",
        5 => "fallback",
        6 => "share",
        7 => "story_mention",
        8 => "contact",
        _ => "file",
    }
}

fn file_type_of(ct: &str) -> i32 {
    if ct.starts_with("image/") {
        0
    } else if ct.starts_with("audio/") {
        1
    } else if ct.starts_with("video/") {
        2
    } else {
        3
    }
}

fn extension_of(filename: &str) -> Option<String> {
    let (_, e) = filename.rsplit_once('.')?;
    if e.is_empty() || e.len() > 16 {
        None
    } else {
        Some(e.to_ascii_lowercase())
    }
}

pub(crate) fn record_table_for_blob(record_type: &str) -> Option<&'static str> {
    match record_type {
        "Attachment" => Some("attachments"),
        "Portal" => Some("portals"),
        "Article" => Some("articles"),
        "Inbox" => Some("inboxes"),
        "Contact" => Some("contacts"),
        "AutomationRule" => Some("automation_rules"),
        "CannedResponse" => Some("canned_responses"),
        "Macro" => Some("macros"),
        "Campaign" => Some("campaigns"),
        "DataImport" => Some("data_imports"),
        "DataExport" => Some("data_exports"),
        "Captain::Document" | "CaptainDocument" => Some("captain_documents"),
        "Account" => Some("AccountSelf"),
        _ => None,
    }
}

/// Resolves a signed blob ID only if the blob is unattached or all of its attachments belong to `account_id` (#16882).
pub(crate) async fn find_account_blob(
    db: &PgPool,
    account_id: i64,
    signed: &str,
) -> Result<Option<(i64, String, String)>, ApiError> {
    let Some(blob_id) = verify_signed_id(signed.trim()) else {
        return Ok(None);
    };
    let blob: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT filename, content_type FROM active_storage_blobs WHERE id = $1::bigint",
    )
    .bind(blob_id)
    .fetch_optional(db)
    .await?;
    let Some((filename, ct)) = blob else {
        return Ok(None);
    };
    let record_types: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT record_type FROM active_storage_attachments WHERE blob_id = $1::bigint",
    )
    .bind(blob_id)
    .fetch_all(db)
    .await?;
    for rt in record_types {
        let Some(target) = record_table_for_blob(&rt) else {
            return Ok(None);
        };
        let outside: bool = if target == "AccountSelf" {
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM active_storage_attachments
                 WHERE blob_id = $1::bigint AND record_type = 'Account' AND record_id::bigint <> $2::bigint)",
            )
            .bind(blob_id)
            .bind(account_id)
            .fetch_one(db)
            .await?
        } else {
            let sql = format!(
                "SELECT EXISTS(SELECT 1 FROM active_storage_attachments asa
                 LEFT JOIN {target} r ON r.id::bigint = asa.record_id::bigint
                 WHERE asa.blob_id = $1::bigint AND asa.record_type = $2
                   AND r.account_id::bigint IS DISTINCT FROM $3::bigint)"
            );
            sqlx::query_scalar(&sql)
                .bind(blob_id)
                .bind(&rt)
                .bind(account_id)
                .fetch_one(db)
                .await?
        };
        if outside {
            return Ok(None);
        }
    }
    Ok(Some((
        blob_id,
        filename,
        ct.unwrap_or_else(|| "application/octet-stream".into()),
    )))
}

/// Attaches an already-stored blob row to a message.
pub(crate) async fn attach_existing_blob_to_message(
    db: &PgPool,
    account_id: i64,
    message_id: i64,
    blob_id: i64,
    fname: &str,
    content_type: &str,
) -> Result<(), ApiError> {
    let att_id: i64 = sqlx::query_scalar(
        "INSERT INTO attachments (file_type, message_id, account_id, extension, created_at, updated_at)
         VALUES ($1, $2, $3, $4, now(), now()) RETURNING id::bigint",
    )
    .bind(file_type_of(content_type))
    .bind(message_id as i32)
    .bind(account_id as i32)
    .bind(extension_of(fname))
    .fetch_one(db)
    .await?;
    attach(db, "Attachment", att_id, "file", blob_id).await?;
    Ok(())
}

/// Store `bytes` as an attachment of an existing message (channel inbound media). `file_type` overrides the
/// content-type guess when the channel knows better (e.g. Telegram voice notes).
pub(crate) async fn attach_to_message(
    db: &PgPool,
    account_id: i64,
    message_id: i64,
    fname: &str,
    content_type: &str,
    bytes: &[u8],
    file_type: Option<i32>,
) -> Result<(), ApiError> {
    if bytes.len() > MAX_BYTES {
        return Err(ApiError::bad("Attachment too large"));
    }
    let (blob_id, _) = save_blob(db, bytes, fname, content_type).await?;
    let att_id: i64 = sqlx::query_scalar(
        "INSERT INTO attachments (file_type, message_id, account_id, extension, created_at, updated_at)
         VALUES ($1, $2, $3, $4, now(), now()) RETURNING id::bigint",
    )
    .bind(file_type.unwrap_or_else(|| file_type_of(content_type)))
    .bind(message_id as i32)
    .bind(account_id as i32)
    .bind(extension_of(fname))
    .fetch_one(db)
    .await?;
    attach(db, "Attachment", att_id, "file", blob_id).await?;
    Ok(())
}

/// Read the first audio attachment bytes of a message for Whisper transcription.
pub(crate) async fn read_first_audio_blob(
    db: &PgPool,
    message_id: i64,
) -> Result<(String, String, Vec<u8>), ApiError> {
    let row: Option<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT b.key, b.filename, b.content_type
         FROM attachments at
         JOIN active_storage_attachments asa
           ON asa.record_type = 'Attachment' AND asa.record_id = at.id AND asa.name = 'file'
         JOIN active_storage_blobs b ON b.id = asa.blob_id
         WHERE at.message_id = $1::bigint
           AND (at.file_type = 1 OR b.content_type LIKE 'audio/%' OR b.content_type = 'video/webm')
         ORDER BY at.id LIMIT 1",
    )
    .bind(message_id)
    .fetch_optional(db)
    .await?;
    let (key, filename, ct) =
        row.ok_or_else(|| ApiError::bad("Message has no audio attachment"))?;
    if !valid_key(&key) {
        return Err(ApiError::not_found());
    }
    let bytes = tokio::fs::read(blob_path(&key))
        .await
        .map_err(|_| ApiError::not_found())?;
    let ct = ct
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "audio/ogg".into());
    Ok((filename, ct, bytes))
}

/// Attachment JSON in the shape of `_attachment.json.jbuilder`. Empty when the message has none.
pub(crate) async fn attachments_json(db: &PgPool, message_id: i64) -> Vec<Value> {
    attachments_json_batch(db, &[message_id])
        .await
        .remove(&message_id)
        .unwrap_or_default()
}

pub(crate) async fn attachments_json_batch(
    db: &PgPool,
    message_ids: &[i64],
) -> std::collections::HashMap<i64, Vec<Value>> {
    let mut out = std::collections::HashMap::new();
    if message_ids.is_empty() {
        return out;
    }
    let rows: Vec<(i64, i32, Option<String>, i64, i64, NaiveDateTime, i64, String, Option<String>, i64)> = sqlx::query_as(
        "SELECT at.id::bigint, COALESCE(at.file_type, 3), at.extension, at.account_id::bigint, at.message_id::bigint, at.created_at,
                b.id, b.filename, b.content_type, b.byte_size
         FROM attachments at
         JOIN active_storage_attachments asa ON asa.record_type = 'Attachment' AND asa.record_id = at.id AND asa.name = 'file'
         JOIN active_storage_blobs b ON b.id = asa.blob_id
         WHERE at.message_id = ANY($1) ORDER BY at.message_id, at.id",
    )
    .bind(message_ids)
    .fetch_all(db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("attachments batch: {e}");
        vec![]
    });
    for (id, ft, ext, account_id, msg_id, created, blob_id, filename, ct, size) in rows {
        let data_url = blob_url(blob_id, &filename);
        // #17093: skip TIFF (plus BMP/ICO/PSD) decoding/variants; return empty thumb_url while keeping data_url downloadable.
        let non_variable_image = matches!(
            ct.as_deref().map(|c| c.to_ascii_lowercase()).as_deref(),
            Some(
                "image/bmp"
                    | "image/vnd.microsoft.icon"
                    | "image/x-icon"
                    | "image/vnd.adobe.photoshop"
                    | "image/tiff"
                    | "image/x-tiff"
            )
        );
        let has_thumb =
            ct.as_deref().is_some_and(|c| c.starts_with("image/")) && !non_variable_image;
        out.entry(msg_id).or_insert_with(Vec::new).push(json!({
            "id": id, "message_id": msg_id, "account_id": account_id,
            "file_type": file_type_name(ft), "extension": ext,
            "data_url": data_url,
            "thumb_url": if has_thumb { data_url.clone() } else { String::new() },
            "file_size": size, "width": null, "height": null,
            "created_at": created.and_utc().timestamp(),
        }));
    }
    // Location and contact cards have no file (`Attachment#push_event_data`).
    type Card = (
        i64,
        i32,
        i64,
        i64,
        Option<f64>,
        Option<f64>,
        Option<String>,
        Option<String>,
        Option<Value>,
    );
    let cards: Vec<Card> = sqlx::query_as(
        "SELECT id::bigint, file_type, account_id::bigint, message_id::bigint, coordinates_lat, coordinates_long,
                fallback_title, external_url, meta
         FROM attachments WHERE message_id = ANY($1) AND file_type IN (4, 8) ORDER BY message_id, id",
    )
    .bind(message_ids)
    .fetch_all(db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("attachment cards batch: {e}");
        vec![]
    });
    for (id, ft, account_id, msg_id, lat, long, title, url, meta) in cards {
        let mut a = json!({
            "id": id, "message_id": msg_id, "account_id": account_id,
            "file_type": file_type_name(ft), "fallback_title": title,
        });
        if ft == 4 {
            a["coordinates_lat"] = json!(lat);
            a["coordinates_long"] = json!(long);
            a["data_url"] = json!(url);
        } else {
            a["meta"] = meta.unwrap_or_else(|| json!({}));
        }
        out.entry(msg_id).or_insert_with(Vec::new).push(a);
    }
    out
}

fn multipart_text_flag(s: &str) -> bool {
    matches!(s.trim(), "true" | "1")
}

/// POST messages with multipart fields: content, private, echo_id, content_attributes (JSON string),
/// attachments[] (files). Writes blobs first, then the message, then attachment rows, then broadcasts
/// one message.created with attachments already populated.
pub(crate) async fn create_with_attachments(
    st: &AppState,
    user: &CurrentUser,
    account_id: i64,
    display_id: i64,
    mut multipart: Multipart,
) -> ApiResult {
    let au = require_account(&st.db, user, account_id).await?;
    let conv: Conv = sqlx::query_as(&format!(
        "SELECT {CONV_COLS} FROM conversations c WHERE c.account_id = $1 AND c.display_id = $2"
    ))
    .bind(account_id)
    .bind(display_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;
    if !au.is_admin() {
        let member: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM inbox_members WHERE inbox_id = $1 AND user_id = $2")
                .bind(conv.inbox_id)
                .bind(user.id)
                .fetch_optional(&st.db)
                .await?;
        if member.is_none() {
            return Err(ApiError::not_found());
        }
    }

    let mut content: Option<String> = None;
    let mut private = false;
    let mut echo_id: Option<String> = None;
    let mut content_attributes = json!({});
    let mut files: Vec<(String, String, Vec<u8>)> = Vec::new();
    let mut signed_blobs: Vec<(i64, String, String)> = Vec::new();
    while let Some(field) = multipart.next_field().await.map_err(mp_err)? {
        match field.name().unwrap_or("") {
            "content" => content = Some(field.text().await.map_err(mp_err)?),
            "private" => private = multipart_text_flag(&field.text().await.map_err(mp_err)?),
            "echo_id" => echo_id = Some(field.text().await.map_err(mp_err)?),
            "content_attributes" => {
                let t = field.text().await.map_err(mp_err)?;
                if !t.trim().is_empty() {
                    content_attributes = serde_json::from_str(&t)
                        .map_err(|_| ApiError::bad("content_attributes must be JSON"))?;
                    if !content_attributes.is_object() {
                        return Err(ApiError::bad("content_attributes must be an object"));
                    }
                }
            }
            "attachments[]" | "attachments" => {
                if let Some(fname) = field.file_name().map(clean_name) {
                    let ct = clean_ct(field.content_type());
                    let bytes = field.bytes().await.map_err(mp_err)?;
                    if bytes.len() > MAX_BYTES {
                        return Err(ApiError::bad("File is too large (max 40 MB)"));
                    }
                    files.push((fname, ct, bytes.to_vec()));
                } else {
                    let raw = field.text().await.map_err(mp_err)?;
                    let signed = raw.trim();
                    if !signed.is_empty() {
                        let blob = find_account_blob(&st.db, account_id, signed)
                            .await?
                            .ok_or_else(|| {
                                ApiError(
                                    StatusCode::UNPROCESSABLE_ENTITY,
                                    "Attachment blob is invalid".into(),
                                )
                            })?;
                        signed_blobs.push(blob);
                    }
                }
            }
            _ => {}
        }
    }
    let content = content.filter(|c| !c.trim().is_empty());
    if content.is_none() && files.is_empty() && signed_blobs.is_empty() {
        return Err(ApiError::bad("Content or attachments required"));
    }
    crate::conversations::resolve_in_reply_to(&st.db, conv.id, 1, &mut content_attributes).await?;

    // 1. blobs on disk first (orphans are harmless, purge later)
    let mut blobs: Vec<(i64, String, String)> =
        Vec::with_capacity(files.len() + signed_blobs.len());
    for (fname, ct, bytes) in &files {
        let (blob_id, _) = save_blob(&st.db, bytes, fname, ct).await?;
        blobs.push((blob_id, fname.clone(), ct.clone()));
    }
    blobs.extend(signed_blobs);

    // 2. message row (outgoing, 1)
    let msg_id: i64 = sqlx::query_scalar(
        "INSERT INTO messages (content, account_id, inbox_id, conversation_id, message_type, private, status, content_type,
            content_attributes, sender_type, sender_id, created_at, updated_at)
         VALUES ($1, $2, $3, $4, 1, $5, 0, 0, $6::json, 'User', $7, now(), now()) RETURNING id::bigint",
    )
    .bind(&content)
    .bind(conv.account_id as i32)
    .bind(conv.inbox_id as i32)
    .bind(conv.id as i32)
    .bind(private)
    .bind(&content_attributes)
    .bind(user.id)
    .fetch_one(&st.db)
    .await?;
    // ponytail: mirrors the activity bookkeeping of conversations::insert_message for outgoing messages
    sqlx::query(
        "UPDATE conversations SET last_activity_at = now(), updated_at = now(),
           first_reply_created_at = CASE WHEN NOT $2 THEN COALESCE(first_reply_created_at, now()) ELSE first_reply_created_at END,
           waiting_since = CASE WHEN NOT $2 THEN NULL ELSE waiting_since END,
           last_message_at = CASE WHEN NOT $2 THEN now() ELSE last_message_at END
         WHERE id = $1",
    )
    .bind(conv.id)
    .bind(private)
    .execute(&st.db)
    .await?;

    // 3. attachment rows + blob links
    for (blob_id, fname, ct) in &blobs {
        let att_id: i64 = sqlx::query_scalar(
            "INSERT INTO attachments (file_type, message_id, account_id, extension, created_at, updated_at)
             VALUES ($1, $2, $3, $4, now(), now()) RETURNING id::bigint",
        )
        .bind(file_type_of(ct))
        .bind(msg_id as i32)
        .bind(conv.account_id as i32)
        .bind(extension_of(fname))
        .fetch_one(&st.db)
        .await?;
        attach(&st.db, "Attachment", att_id, "file", *blob_id).await?;
    }

    // 4. broadcast with attachments populated
    let m: Msg = sqlx::query_as(&format!(
        "SELECT {MSG_COLS} FROM messages m WHERE m.id = $1"
    ))
    .bind(msg_id)
    .fetch_one(&st.db)
    .await?;
    let conv = reload(&st.db, conv.id).await?;
    let mut data = msg_json(&st.db, &m, &conv).await;
    data["attachments"] = json!(attachments_json(&st.db, msg_id).await);
    if let Some(e) = echo_id {
        data["echo_id"] = json!(e);
    }
    emit(st, &conv, "message.created", data.clone()).await;
    Ok(Json(data))
}

// ---------- avatars ----------

/// Store an uploaded image as the record's `avatar`, replacing the previous one. Returns its URL.
pub(crate) async fn set_avatar(
    db: &PgPool,
    record_type: &str,
    record_id: i64,
    field: Field<'_>,
) -> Result<String, ApiError> {
    let ct = clean_ct(field.content_type());
    if !ct.starts_with("image/") {
        return Err(ApiError::bad("Avatar must be an image"));
    }
    let fname = clean_name(field.file_name().unwrap_or("avatar"));
    let bytes = field.bytes().await.map_err(mp_err)?;
    if bytes.len() > MAX_BYTES {
        return Err(ApiError::bad("File is too large (max 40 MB)"));
    }
    let (blob_id, _) = save_blob(db, &bytes, &fname, &ct).await?;
    let old = swap_attachment(db, record_type, record_id, "avatar", Some(blob_id)).await?;
    purge_blobs(db, &old).await;
    Ok(blob_url(blob_id, &fname))
}

/// URL of the record's avatar, or "" when none.
pub(crate) async fn avatar_url(db: &PgPool, record_type: &str, record_id: i64) -> String {
    avatar_urls_batch(db, record_type, &[record_id])
        .await
        .remove(&record_id)
        .unwrap_or_default()
}

pub(crate) async fn avatar_urls_batch(
    db: &PgPool,
    record_type: &str,
    record_ids: &[i64],
) -> std::collections::HashMap<i64, String> {
    let mut out = std::collections::HashMap::new();
    if record_ids.is_empty() {
        return out;
    }
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT DISTINCT ON (a.record_id) a.record_id::bigint, b.id::bigint, b.filename
         FROM active_storage_attachments a
         JOIN active_storage_blobs b ON b.id = a.blob_id
         WHERE a.record_type = $1 AND a.record_id = ANY($2) AND a.name = 'avatar'
         ORDER BY a.record_id, a.id DESC",
    )
    .bind(record_type)
    .bind(record_ids)
    .fetch_all(db)
    .await
    .unwrap_or_else(|e| {
        tracing::error!("avatar_urls_batch: {e}");
        vec![]
    });
    for (record_id, blob_id, fname) in rows {
        out.insert(record_id, blob_url(blob_id, &fname));
    }
    out
}

/// Detach and purge the record's avatar.
pub(crate) async fn remove_avatar(
    db: &PgPool,
    record_type: &str,
    record_id: i64,
) -> Result<(), ApiError> {
    let old = swap_attachment(db, record_type, record_id, "avatar", None).await?;
    purge_blobs(db, &old).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_id_roundtrip() {
        let s = signed_id(42);
        assert_eq!(verify_signed_id(&s), Some(42));
        assert_eq!(verify_signed_id(&format!("43--{}", &s[4..])), None);
        assert_eq!(verify_signed_id("42--deadbeef"), None);
        assert_eq!(verify_signed_id("0--x"), None);
    }

    #[test]
    fn key_validation_and_layout() {
        assert!(valid_key("abcd1234x9"));
        assert!(!valid_key("../etc"));
        assert!(!valid_key("ab"));
        assert!(!valid_key("AB12cd34"));
        assert_eq!(
            blob_path_in(FsPath::new("s"), "abcdefgh"),
            PathBuf::from("s/ab/cd/abcdefgh")
        );
    }

    #[test]
    fn hmac_rfc4231_case2() {
        let out = hex::encode(hmac_sha256(b"Jefe", b"what do ya want for nothing?"));
        assert_eq!(
            out,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn account_blob_record_type_allowlist() {
        assert_eq!(record_table_for_blob("Attachment"), Some("attachments"));
        assert_eq!(record_table_for_blob("Portal"), Some("portals"));
        assert_eq!(
            record_table_for_blob("CannedResponse"),
            Some("canned_responses")
        );
        assert_eq!(
            record_table_for_blob("Captain::Document"),
            Some("captain_documents")
        );
        assert_eq!(record_table_for_blob("Account"), Some("AccountSelf"));
        assert_eq!(record_table_for_blob("User"), None);
        assert_eq!(record_table_for_blob("UnknownModel"), None);
    }
}

// ---------- direct uploads (ActiveStorage DirectUploadsController protocol) ----------

/// Signed PUT target for a pending blob. Rails signs the disk URL too; we HMAC the key.
fn direct_upload_token(key: &str) -> String {
    hex::encode(hmac_sha256(
        secret().as_bytes(),
        format!("upload:{key}").as_bytes(),
    ))[..32]
        .to_string()
}

fn direct_upload_url(key: &str) -> String {
    format!(
        "/rails/active_storage/disk_uploads/{key}?token={}",
        direct_upload_token(key)
    )
}

/// POST /api/v1/widget/direct_uploads?website_token= {blob:{filename,content_type,byte_size,checksum}}
/// Needs a visitor session (X-Auth-Token), same gate as Chatwoot's `set_contact`.
pub(crate) async fn widget_direct_upload_create(
    State(st): State<AppState>,
    headers: axum::http::HeaderMap,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let token = q.get("website_token").map(String::as_str);
    crate::widget::check_visitor(&st, token, &headers).await?;
    direct_upload_create(&st, body).await
}

pub(crate) async fn conversation_direct_upload(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, display_id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let visible: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM conversations c WHERE c.account_id = $1 AND c.display_id = $2
         AND ($3 OR EXISTS (SELECT 1 FROM inbox_members im WHERE im.inbox_id = c.inbox_id AND im.user_id = $4))",
    )
    .bind(account_id).bind(display_id).bind(au.is_admin()).bind(user.id)
    .fetch_optional(&st.db).await?;
    if visible.is_none() {
        return Err(ApiError::not_found());
    }
    direct_upload_create(&st, body).await
}

async fn direct_upload_create(st: &AppState, body: Value) -> ApiResult {
    let b = &body["blob"];
    let filename = clean_name(b["filename"].as_str().unwrap_or("file"));
    let ct = clean_ct(b["content_type"].as_str());
    let size = b["byte_size"]
        .as_i64()
        .filter(|s| *s >= 0)
        .ok_or_else(|| ApiError::bad("byte_size is required"))?;
    if size as usize > MAX_BYTES {
        return Err(ApiError::bad("File is too large (max 40 MB)"));
    }
    let checksum = b["checksum"].as_str().unwrap_or_default().to_string();
    let key = new_key();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO active_storage_blobs (key, filename, content_type, metadata, byte_size, checksum, created_at, service_name)
         VALUES ($1, $2, $3, '{\"identified\":true}', $4, $5, $6, 'local') RETURNING id::bigint",
    )
    .bind(&key)
    .bind(&filename)
    .bind(&ct)
    .bind(size)
    .bind(&checksum)
    .bind(now())
    .fetch_one(&st.db)
    .await?;
    Ok(Json(json!({
        "id": id,
        "key": key,
        "filename": filename,
        "content_type": ct,
        "metadata": { "identified": true },
        "byte_size": size,
        "checksum": checksum,
        "signed_id": signed_id(id),
        "direct_upload": {
            "url": direct_upload_url(&key),
            "headers": { "Content-Type": ct },
        },
    })))
}

pub(crate) async fn account_upload(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    mut multipart: Multipart,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    while let Some(field) = multipart.next_field().await.map_err(mp_err)? {
        if field.name() != Some("attachment") {
            continue;
        }
        let filename = clean_name(field.file_name().unwrap_or("file"));
        let ct = clean_ct(field.content_type());
        let bytes = field.bytes().await.map_err(mp_err)?;
        if bytes.len() > MAX_BYTES {
            return Err(ApiError::bad("File is too large (max 40 MB)"));
        }
        let (id, _) = save_blob(&st.db, &bytes, &filename, &ct).await?;
        return Ok(Json(
            json!({"file_url": blob_url(id, &filename), "blob_id": signed_id(id)}),
        ));
    }
    Err(ApiError::bad("Attachment is required"))
}

/// PUT /rails/active_storage/disk_uploads/{key}?token=: stores the bytes of a pending blob.
async fn disk_upload_put(
    State(st): State<AppState>,
    Path(key): Path<String>,
    axum::extract::Query(q): axum::extract::Query<std::collections::HashMap<String, String>>,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let tok = q.get("token").cloned().unwrap_or_default();
    let want = direct_upload_token(&key);
    // constant-time compare: the token is an HMAC, do not leak a prefix through timing
    let same = tok.len() == want.len()
        && tok
            .bytes()
            .zip(want.bytes())
            .fold(0u8, |a, (x, y)| a | (x ^ y))
            == 0;
    if !valid_key(&key) || !same {
        return Err(ApiError::forbidden());
    }
    let row: Option<(i64, i64)> =
        sqlx::query_as("SELECT id::bigint, byte_size FROM active_storage_blobs WHERE key = $1")
            .bind(&key)
            .fetch_optional(&st.db)
            .await?;
    let (_, size) = row.ok_or_else(ApiError::not_found)?;
    if body.len() as i64 != size {
        return Err(ApiError::bad("Uploaded size does not match byte_size"));
    }
    // A signed URL uploads once: an already stored blob is never overwritten through it.
    if tokio::fs::try_exists(blob_path(&key))
        .await
        .unwrap_or(false)
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "Blob already uploaded".into(),
        ));
    }
    write_file(&blob_path(&key), &body).await?;
    Ok(StatusCode::NO_CONTENT)
}
