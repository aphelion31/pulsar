//! Async export execution, chunked conversation staging/assembly, notification, expiry & recovery.

use std::{
    collections::HashMap,
    fs::{File, OpenOptions},
    io::{BufWriter, Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use chrono::{NaiveDateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};

use crate::{
    common::{ApiError, AppState},
    mailer, storage,
};

use super::{
    rows::{
        TranscriptMessageRow, csv_header_for, format_transcript_lines, iso_utc6,
        load_conversation_rows,
    },
    selection::{
        build_contact_scope, max_contact_id, select_contact_batch, select_conversation_id_batch,
    },
    writer::{StreamingZipWriter, build_manifest_json, format_csv_line, write_csv_headers},
};

const GROUP_SIZE: i64 = 100;
const CONTACT_BATCH_SIZE: i64 = 1000;
const PAGE_MESSAGE_LIMIT: usize = 250;
const PAGE_BYTE_LIMIT: usize = 4 * 1024 * 1024;
const MESSAGE_FETCH_SIZE: usize = 32;
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(60);

struct TempFileGuard(PathBuf);

impl TempFileGuard {
    fn new(tag: &str, ext: &str) -> Self {
        let name = format!("pulsar_export_{tag}_{}.{ext}", uuid::Uuid::new_v4());
        Self(std::env::temp_dir().join(name))
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn spawn_export_job(st: AppState, export_id: i64, run_id: String, data_type: String) {
    tokio::spawn(async move {
        if data_type == "conversations" {
            run_conversation_export(&st, export_id, &run_id).await;
        } else {
            run_contact_export(&st, export_id, &run_id).await;
        }
    });
}

async fn check_owner_and_access(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
) -> Result<(i64, Option<i64>, String, Value, bool), Option<String>> {
    let row = sqlx::query(
        "SELECT account_id::bigint, initiated_by_id, data_type, export_options, status, active_run_id
         FROM data_exports WHERE id = $1",
    )
    .bind(export_id)
    .fetch_optional(db)
    .await
    .map_err(|_| None)?;

    let Some(r) = row else {
        return Err(None);
    };
    let status: i32 = r.try_get("status").unwrap_or(-1);
    let active_run: Option<String> = r.try_get("active_run_id").unwrap_or(None);
    if !matches!(status, 0 | 1) || active_run.as_deref() != Some(run_id) {
        return Err(None);
    }
    let account_id: i64 = r.try_get("account_id").map_err(|_| None)?;
    let initiated_by_id: Option<i64> = r.try_get("initiated_by_id").map_err(|_| None)?;
    let data_type: String = r.try_get("data_type").map_err(|_| None)?;
    let export_options: Value = r.try_get("export_options").map_err(|_| None)?;
    let authorized = super::requester_still_authorized(db, account_id, initiated_by_id, &data_type)
        .await
        .unwrap_or(false);
    if !authorized {
        return Err(Some(
            "The requesting user no longer has export access.".into(),
        ));
    }
    Ok((
        account_id,
        initiated_by_id,
        data_type,
        export_options,
        status == 1,
    ))
}

async fn mark_export_failed(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    error_message: &str,
    is_conversations: bool,
) {
    let mut tx = match db.begin().await {
        Ok(t) => t,
        Err(_) => return,
    };
    let row =
        sqlx::query("SELECT status, active_run_id FROM data_exports WHERE id = $1 FOR UPDATE")
            .bind(export_id)
            .fetch_optional(&mut *tx)
            .await
            .ok()
            .flatten();
    if let Some(r) = row {
        let status: i32 = r.try_get("status").unwrap_or(-1);
        let active_run: Option<String> = r.try_get("active_run_id").unwrap_or(None);
        if matches!(status, 0 | 1) && active_run.as_deref() == Some(run_id) {
            let _ = sqlx::query(
                "UPDATE data_exports SET status = 3, completed_at = now(), error_message = $2, updated_at = now()
                 WHERE id = $1",
            )
            .bind(export_id)
            .bind(error_message)
            .execute(&mut *tx)
            .await;
            let _ = tx.commit().await;
        }
    }
    if is_conversations {
        let _ = cleanup_export_run(db, export_id, Some(run_id)).await;
    }
}

async fn publish_export_file(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    data_type: &str,
    src_path: &std::path::Path,
    filename: &str,
    content_type: &str,
) -> Result<bool, String> {
    if !storage::is_private_storage() {
        return Err("Exports require private storage.".into());
    }
    let key = storage::generate_blob_key();
    let blob_id = storage::save_blob_from_file(db, &key, src_path, filename, content_type)
        .await
        .map_err(|e| format!("blob upload failed: {}", e.1))?;

    let mut tx = match db.begin().await {
        Ok(t) => t,
        Err(e) => {
            let _ = storage::purge_unattached_blob_by_key(db, &key).await;
            return Err(format!("db error: {e}"));
        }
    };

    let row = sqlx::query(
        "SELECT account_id::bigint, initiated_by_id, status, active_run_id, processed_records
         FROM data_exports WHERE id = $1 FOR UPDATE",
    )
    .bind(export_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|e| format!("db lock failed: {e}"))?;

    let Some(r) = row else {
        drop(tx);
        let _ = storage::purge_unattached_blob_by_key(db, &key).await;
        return Ok(false);
    };
    let status: i32 = r.try_get("status").unwrap_or(-1);
    let active_run: Option<String> = r.try_get("active_run_id").unwrap_or(None);
    let account_id: i64 = r.try_get("account_id").unwrap_or(0);
    let initiated_by_id: Option<i64> = r.try_get("initiated_by_id").ok().flatten();
    if status != 1 || active_run.as_deref() != Some(run_id) {
        drop(tx);
        let _ = storage::purge_unattached_blob_by_key(db, &key).await;
        return Ok(false);
    }
    if !super::requester_still_authorized(db, account_id, initiated_by_id, data_type)
        .await
        .unwrap_or(false)
    {
        drop(tx);
        let _ = storage::purge_unattached_blob_by_key(db, &key).await;
        return Err("The requesting user no longer has export access.".into());
    }

    sqlx::query(
        "INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at)
         VALUES ('export_file', 'DataExport', $1, $2, now())",
    )
    .bind(export_id)
    .bind(blob_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("attach failed: {e}"))?;

    sqlx::query(
        "UPDATE data_exports
         SET status = 2, completed_at = now(), total_records = processed_records, updated_at = now()
         WHERE id = $1",
    )
    .bind(export_id)
    .execute(&mut *tx)
    .await
    .map_err(|e| format!("complete failed: {e}"))?;

    tx.commit()
        .await
        .map_err(|e| format!("commit failed: {e}"))?;
    Ok(true)
}

async fn run_contact_export(st: &AppState, export_id: i64, run_id: &str) {
    let (account_id, _uid, _dt, options, _) =
        match check_owner_and_access(&st.db, export_id, run_id).await {
            Ok(v) => v,
            Err(Some(msg)) => {
                mark_export_failed(&st.db, export_id, run_id, &msg, false).await;
                return;
            }
            Err(None) => return,
        };

    // Claim processing atomically under run ownership.
    let claimed: Option<i64> = sqlx::query_scalar(
        "UPDATE data_exports SET status = 1, started_at = COALESCE(started_at, now()), updated_at = now()
         WHERE id = $1 AND active_run_id = $2 AND status IN (0, 1) RETURNING id",
    )
    .bind(export_id)
    .bind(run_id)
    .fetch_optional(&st.db)
    .await
    .ok()
    .flatten();
    if claimed.is_none() {
        return;
    }

    match execute_contact_export(&st.db, export_id, run_id, account_id, &options).await {
        Ok(true) => {
            send_export_notification(st, export_id).await;
        }
        Ok(false) => {}
        Err(err_msg) => {
            mark_export_failed(&st.db, export_id, run_id, &err_msg, false).await;
        }
    }
}

async fn execute_contact_export(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    account_id: i64,
    options: &Value,
) -> Result<bool, String> {
    let columns: Vec<String> = options["column_names"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty())
        .unwrap_or_else(|| {
            super::options::DEFAULT_CONTACT_COLUMNS
                .iter()
                .map(|s| (*s).to_string())
                .collect()
        });

    let scope = build_contact_scope(db, account_id, options)
        .await
        .map_err(|_| "The export could not finish. Run the export again to retry.".to_string())?;
    let max_id = max_contact_id(db, account_id, &scope)
        .await
        .map_err(|_| "The export could not finish. Run the export again to retry.".to_string())?;

    let tmp = TempFileGuard::new("contacts", "csv");
    {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp.0)
            .map_err(|_| {
                "The export could not finish. Run the export again to retry.".to_string()
            })?;
        let mut w = BufWriter::new(file);
        let hdr_refs: Vec<&str> = columns.iter().map(String::as_str).collect();
        write_csv_headers(&mut w, &hdr_refs).map_err(|_| {
            "The export could not finish. Run the export again to retry.".to_string()
        })?;

        if let Some(ceiling) = max_id {
            let mut after_id = 0i64;
            let mut total_written = 0i32;
            loop {
                match check_owner_and_access(db, export_id, run_id).await {
                    Ok(_) => {}
                    Err(Some(msg)) => return Err(msg),
                    Err(None) => return Ok(false),
                }
                let batch = select_contact_batch(
                    db,
                    account_id,
                    &scope,
                    after_id,
                    ceiling,
                    CONTACT_BATCH_SIZE,
                )
                .await
                .map_err(|_| {
                    "The export could not finish. Run the export again to retry.".to_string()
                })?;
                if batch.is_empty() {
                    break;
                }
                for row in &batch {
                    after_id = row.try_get("id").unwrap_or(after_id);
                    let cells: Vec<Value> = columns
                        .iter()
                        .map(|c| extract_contact_cell(row, c))
                        .collect();
                    w.write_all(format_csv_line(cells.iter()).as_bytes())
                        .map_err(|_| {
                            "The export could not finish. Run the export again to retry."
                                .to_string()
                        })?;
                    total_written += 1;
                }
                let _ = sqlx::query(
                    "UPDATE data_exports SET processed_records = $2, updated_at = now()
                     WHERE id = $1 AND active_run_id = $3",
                )
                .bind(export_id)
                .bind(total_written)
                .bind(run_id)
                .execute(db)
                .await;
            }
        }
        w.flush().map_err(|_| {
            "The export could not finish. Run the export again to retry.".to_string()
        })?;
    }

    let filename = format!("contacts-{export_id}.csv");
    publish_export_file(
        db, export_id, run_id, "contacts", &tmp.0, &filename, "text/csv",
    )
    .await
}

fn extract_contact_cell(row: &sqlx::postgres::PgRow, col: &str) -> Value {
    match col {
        "id" | "account_id" | "company_id" => row
            .try_get::<Option<i64>, _>(col)
            .ok()
            .flatten()
            .map(|v| json!(v))
            .unwrap_or(Value::Null),
        "contact_type" => row
            .try_get::<Option<i32>, _>(col)
            .ok()
            .flatten()
            .map(|v| json!(v))
            .unwrap_or(Value::Null),
        "blocked" => row
            .try_get::<Option<bool>, _>(col)
            .ok()
            .flatten()
            .map(|v| json!(v))
            .unwrap_or(Value::Null),
        "created_at" | "updated_at" | "last_activity_at" => {
            iso_utc6(row.try_get::<Option<NaiveDateTime>, _>(col).ok().flatten())
        }
        "additional_attributes" | "custom_attributes" | "verified_attributes" => row
            .try_get::<Option<Value>, _>(col)
            .ok()
            .flatten()
            .unwrap_or(Value::Null),
        _ => row
            .try_get::<Option<String>, _>(col)
            .ok()
            .flatten()
            .map(Value::String)
            .unwrap_or(Value::Null),
    }
}

async fn run_conversation_export(st: &AppState, export_id: i64, run_id: &str) {
    for attempt in 1..=3 {
        match execute_conversation_export(st, export_id, run_id).await {
            Ok(true) => {
                send_export_notification(st, export_id).await;
                let _ = cleanup_export_run(&st.db, export_id, Some(run_id)).await;
                return;
            }
            Ok(false) => {
                // Superseded or already completed/deleted.
                return;
            }
            Err((true, msg)) | Err((false, msg)) if attempt == 3 => {
                mark_export_failed(&st.db, export_id, run_id, &msg, true).await;
                return;
            }
            Err((fatal, msg)) => {
                if fatal {
                    mark_export_failed(&st.db, export_id, run_id, &msg, true).await;
                    return;
                }
                tokio::time::sleep(Duration::from_millis(200 * attempt)).await;
            }
        }
    }
}

async fn execute_conversation_export(
    st: &AppState,
    export_id: i64,
    run_id: &str,
) -> Result<bool, (bool, String)> {
    let db = &st.db;
    let (account_id, _uid, _dt, options, already_processing) =
        check_owner_and_access(db, export_id, run_id)
            .await
            .map_err(|opt| match opt {
                Some(m) => (true, m),
                None => (false, "superseded".into()),
            })?;
    if !matches!(
        options.get("schema_version").and_then(Value::as_i64),
        Some(1)
    ) {
        return Err((true, "Unsupported export file version.".into()));
    }

    if !already_processing {
        let claimed = batch_selection(db, export_id, run_id, account_id, &options).await?;
        if !claimed {
            return Ok(false);
        }
    }

    let columns: Vec<String> = options["columns"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let include_history = options
        .get("include_message_history")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    // Step B: Process all unfinished batches for (export_id, run_id).
    loop {
        match check_owner_and_access(db, export_id, run_id).await {
            Ok(_) => {}
            Err(Some(m)) => return Err((true, m)),
            Err(None) => return Ok(false),
        }

        let batch = sqlx::query(
            "SELECT id, group_position, page_position, conversation_ids, start_cursor
             FROM data_export_batches
             WHERE data_export_id = $1 AND run_id = $2 AND completed_at IS NULL
             ORDER BY group_position ASC, page_position ASC, id ASC LIMIT 1",
        )
        .bind(export_id)
        .bind(run_id)
        .fetch_optional(db)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;

        let Some(b) = batch else {
            break;
        };
        let batch_id: i64 = b
            .try_get("id")
            .map_err(|_| (false, "invalid batch".into()))?;
        let group_pos: i32 = b.try_get("group_position").unwrap_or(0);
        let page_pos: i32 = b.try_get("page_position").unwrap_or(0);
        let mut group_ids: Option<Vec<i64>> = b.try_get("conversation_ids").ok().flatten();
        if group_ids.is_none() {
            group_ids = sqlx::query_scalar(
                "SELECT conversation_ids FROM data_export_batches
                 WHERE data_export_id = $1 AND run_id = $2 AND group_position = $3 AND page_position = 0",
            )
            .bind(export_id)
            .bind(run_id)
            .bind(group_pos)
            .fetch_optional(db)
            .await
            .ok()
            .flatten()
            .flatten();
        }
        let ids = group_ids.unwrap_or_default();
        let cursor = b.try_get::<Option<Value>, _>("start_cursor").ok().flatten();
        if !process_single_batch(
            db,
            export_id,
            run_id,
            account_id,
            batch_id,
            group_pos,
            page_pos,
            &ids,
            cursor.as_ref(),
            &columns,
            include_history,
        )
        .await?
        {
            return Ok(false);
        }
    }

    // Step C: Assemble fragments and publish.
    assemble_and_publish(db, export_id, run_id, account_id, &columns, include_history).await
}

async fn batch_selection(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    account_id: i64,
    options: &Value,
) -> Result<bool, (bool, String)> {
    let mut tx = db
        .begin()
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    let row = sqlx::query(
        "SELECT initiated_by_id, status, active_run_id FROM data_exports WHERE id = $1 FOR UPDATE",
    )
    .bind(export_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    let Some(r) = row else {
        return Ok(false);
    };
    let status: i32 = r.try_get("status").unwrap_or(-1);
    let active_run: Option<String> = r.try_get("active_run_id").unwrap_or(None);
    let initiated_by_id: Option<i64> = r.try_get("initiated_by_id").ok().flatten();
    if status != 0 || active_run.as_deref() != Some(run_id) {
        return Ok(false);
    }
    if !super::requester_still_authorized(db, account_id, initiated_by_id, "conversations")
        .await
        .unwrap_or(false)
    {
        return Err((
            true,
            "The requesting user no longer has export access.".into(),
        ));
    }

    let filters = &options["filters"];
    let mut before_id: Option<i64> = None;
    let mut group_pos = 0i32;
    let mut total = 0i32;
    loop {
        let ids =
            select_conversation_id_batch(&mut *tx, account_id, filters, before_id, GROUP_SIZE)
                .await
                .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        if ids.is_empty() {
            break;
        }
        before_id = ids.last().copied();
        total += ids.len() as i32;
        sqlx::query(
            "INSERT INTO data_export_batches
               (data_export_id, run_id, group_position, page_position, conversation_ids, start_cursor, created_at, updated_at)
             VALUES ($1, $2, $3, 0, $4, '{\"index\":0}'::jsonb, now(), now())",
        )
        .bind(export_id)
        .bind(run_id)
        .bind(group_pos)
        .bind(&ids)
        .execute(&mut *tx)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        group_pos += 1;
    }

    sqlx::query(
        "UPDATE data_exports
         SET status = 1, started_at = now(), total_records = $2, updated_at = now()
         WHERE id = $1",
    )
    .bind(export_id)
    .bind(total)
    .execute(&mut *tx)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    tx.commit()
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn process_single_batch(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    account_id: i64,
    batch_id: i64,
    group_pos: i32,
    page_pos: i32,
    group_ids: &[i64],
    start_cursor: Option<&Value>,
    columns: &[String],
    include_history: bool,
) -> Result<bool, (bool, String)> {
    let offset = start_cursor
        .and_then(|c| c.get("index"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let remaining_ids = group_ids.get(offset..).unwrap_or(&[]);
    let resume_msg_cursor = start_cursor.and_then(|c| {
        let id = c.get("id")?.as_i64()?;
        let ca_str = c.get("created_at")?.as_str()?;
        let dt = chrono::DateTime::parse_from_rfc3339(ca_str)
            .ok()?
            .with_timezone(&Utc)
            .naive_utc();
        Some((dt, id))
    });

    let loaded = load_conversation_rows(db, account_id, remaining_ids, columns)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    let mut row_map: HashMap<i64, serde_json::Map<String, Value>> = loaded.into_iter().collect();

    // Preload small remaining groups in one query when not resuming mid-transcript.
    let mut preloaded_msgs: Option<HashMap<i64, Vec<TranscriptMessageRow>>> = None;
    if include_history && resume_msg_cursor.is_none() && !remaining_ids.is_empty() {
        let i32_ids: Vec<i32> = remaining_ids
            .iter()
            .filter_map(|&v| i32::try_from(v).ok())
            .collect();
        let probe = sqlx::query(
            "SELECT m.id::bigint AS id, c.display_id::bigint AS did, m.conversation_id::bigint AS cid,
                    m.created_at, m.message_type, m.private, m.content_type, m.content,
                    m.content_attributes::jsonb AS content_attributes, m.sender_type, m.sender_id
             FROM messages m
             JOIN conversations c ON c.id = m.conversation_id AND c.account_id = m.account_id
             WHERE m.account_id = $1 AND m.conversation_id = ANY($2::int4[])
             ORDER BY m.created_at ASC, m.id ASC
             LIMIT $3",
        )
        .bind(account_id as i32)
        .bind(&i32_ids)
        .bind((MESSAGE_FETCH_SIZE + 1) as i64)
        .fetch_all(db)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        if probe.len() <= MESSAGE_FETCH_SIZE {
            let mut map: HashMap<i64, Vec<TranscriptMessageRow>> = HashMap::new();
            for r in probe {
                let cid: i64 = r.try_get("cid").unwrap_or(0);
                if let Ok(m) = decode_transcript_row(&r) {
                    map.entry(cid).or_default().push(m);
                }
            }
            preloaded_msgs = Some(map);
        }
    }

    let tmp_csv = TempFileGuard::new("batch_csv", "csv");
    let tmp_msg = TempFileGuard::new("batch_msg", "jsonl");
    let mut csv_writer = BufWriter::new(
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp_csv.0)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?,
    );
    let mut msg_writer = if include_history {
        Some(BufWriter::new(
            OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&tmp_msg.0)
                .map_err(|_| (false, "The conversation export could not finish.".into()))?,
        ))
    } else {
        None
    };

    let mut msg_count = 0usize;
    let mut total_bytes = 0usize;
    let mut finished_count = 0i32;
    let mut skipped_count = 0i32;
    let mut next_cursor: Option<Value> = None;

    'outer: for (rel_idx, &conv_id) in remaining_ids.iter().enumerate() {
        let abs_idx = offset + rel_idx;
        let is_resuming_here = rel_idx == 0 && resume_msg_cursor.is_some();

        if msg_count >= PAGE_MESSAGE_LIMIT || total_bytes >= PAGE_BYTE_LIMIT {
            next_cursor = Some(json!({ "index": abs_idx }));
            break 'outer;
        }

        let Some(row_obj) = row_map.remove(&conv_id) else {
            if is_resuming_here {
                finished_count += 1;
            } else {
                skipped_count += 1;
            }
            continue;
        };

        if !is_resuming_here {
            let cells: Vec<&Value> = columns.iter().filter_map(|c| row_obj.get(c)).collect();
            let line = format_csv_line(cells);
            total_bytes += line.len();
            csv_writer
                .write_all(line.as_bytes())
                .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        }

        if include_history {
            let mw = msg_writer.as_mut().expect("msg_writer initialized");
            if let Some(ref mut map) = preloaded_msgs {
                if let Some(msgs) = map.remove(&conv_id) {
                    let lines = format_transcript_lines(db, account_id, &msgs)
                        .await
                        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
                    for (m, line) in msgs.iter().zip(lines) {
                        msg_count += 1;
                        total_bytes += line.len() + 1;
                        mw.write_all(line.as_bytes())
                            .and_then(|_| mw.write_all(b"\n"))
                            .map_err(|_| {
                                (false, "The conversation export could not finish.".into())
                            })?;
                        let _ = m;
                    }
                }
            } else {
                let mut cur = if is_resuming_here {
                    resume_msg_cursor
                } else {
                    None
                };
                let mut wrote_any = is_resuming_here;
                loop {
                    let page_msgs = fetch_conv_messages(db, account_id, conv_id, cur).await?;
                    if page_msgs.is_empty() {
                        break;
                    }
                    let lines = format_transcript_lines(db, account_id, &page_msgs)
                        .await
                        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
                    for (m, line) in page_msgs.iter().zip(lines) {
                        if wrote_any
                            && (msg_count >= PAGE_MESSAGE_LIMIT || total_bytes >= PAGE_BYTE_LIMIT)
                        {
                            let cursor_ts = cur
                                .map(|(dt, _)| {
                                    dt.and_utc().to_rfc3339_opts(SecondsFormat::Micros, true)
                                })
                                .unwrap_or_default();
                            let cursor_id = cur.map(|(_, id)| id).unwrap_or(0);
                            next_cursor = Some(json!({
                                "index": abs_idx,
                                "created_at": cursor_ts,
                                "id": cursor_id,
                            }));
                            break 'outer;
                        }
                        mw.write_all(line.as_bytes())
                            .and_then(|_| mw.write_all(b"\n"))
                            .map_err(|_| {
                                (false, "The conversation export could not finish.".into())
                            })?;
                        msg_count += 1;
                        total_bytes += line.len() + 1;
                        wrote_any = true;
                        cur = Some((m.created_at, m.id));
                    }
                    if page_msgs.len() < MESSAGE_FETCH_SIZE {
                        break;
                    }
                }
            }
        }
        finished_count += 1;
    }

    csv_writer
        .flush()
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    if let Some(ref mut mw) = msg_writer {
        mw.flush()
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    }

    if !storage::is_private_storage() {
        return Err((true, "Exports require private storage.".into()));
    }
    match check_owner_and_access(db, export_id, run_id).await {
        Ok(_) => {}
        Err(Some(m)) => return Err((true, m)),
        Err(None) => return Ok(false),
    }

    let prefix = format!(
        "data-export-staging/{export_id}/{run_id}/{group_pos}/{page_pos}/{}",
        uuid::Uuid::new_v4()
    );
    storage::staging_write_file(&prefix, "conversations.csv", &tmp_csv.0)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    if include_history {
        storage::staging_write_file(&prefix, "messages.jsonl", &tmp_msg.0)
            .await
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    }

    // Atomic commit_page! under export & batch locks.
    let mut tx = db
        .begin()
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    let erow = sqlx::query(
        "SELECT account_id::bigint, initiated_by_id, status, active_run_id
         FROM data_exports WHERE id = $1 FOR UPDATE",
    )
    .bind(export_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    let brow = sqlx::query("SELECT completed_at FROM data_export_batches WHERE id = $1 FOR UPDATE")
        .bind(batch_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    let accepted = match (erow, brow) {
        (Some(er), Some(br)) => {
            let status: i32 = er.try_get("status").unwrap_or(-1);
            let active_run: Option<String> = er.try_get("active_run_id").unwrap_or(None);
            let completed_at: Option<NaiveDateTime> = br.try_get("completed_at").ok().flatten();
            status == 1 && active_run.as_deref() == Some(run_id) && completed_at.is_none()
        }
        _ => false,
    };

    if !accepted {
        drop(tx);
        let _ = storage::staging_delete_prefix(&prefix).await;
        return Ok(false);
    }

    sqlx::query(
        "UPDATE data_export_batches
         SET storage_prefix = $2, completed_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(batch_id)
    .bind(&prefix)
    .execute(&mut *tx)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    if let Some(cursor_val) = next_cursor {
        sqlx::query(
            "INSERT INTO data_export_batches
               (data_export_id, run_id, group_position, page_position, start_cursor, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, now(), now())
             ON CONFLICT (data_export_id, run_id, group_position, page_position) DO NOTHING",
        )
        .bind(export_id)
        .bind(run_id)
        .bind(group_pos)
        .bind(page_pos + 1)
        .bind(&cursor_val)
        .execute(&mut *tx)
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    }

    sqlx::query(
        "UPDATE data_exports
         SET processed_records = processed_records + $2,
             total_records = GREATEST(COALESCE(total_records, 0) - $3, processed_records + $2),
             updated_at = now()
         WHERE id = $1",
    )
    .bind(export_id)
    .bind(finished_count)
    .bind(skipped_count)
    .execute(&mut *tx)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    tx.commit()
        .await
        .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    Ok(true)
}

fn decode_transcript_row(r: &sqlx::postgres::PgRow) -> Result<TranscriptMessageRow, sqlx::Error> {
    Ok(TranscriptMessageRow {
        id: r.try_get("id")?,
        conversation_display_id: r.try_get("did")?,
        created_at: r.try_get("created_at")?,
        message_type: r.try_get("message_type")?,
        private: r.try_get("private")?,
        content_type: r.try_get("content_type")?,
        content: r.try_get("content")?,
        content_attributes: r
            .try_get::<Option<Value>, _>("content_attributes")?
            .unwrap_or_else(|| json!({})),
        sender_type: r.try_get("sender_type")?,
        sender_id: r.try_get("sender_id")?,
    })
}

async fn fetch_conv_messages(
    db: &PgPool,
    account_id: i64,
    conv_id: i64,
    cursor: Option<(NaiveDateTime, i64)>,
) -> Result<Vec<TranscriptMessageRow>, (bool, String)> {
    let rows = if let Some((ts, mid)) = cursor {
        sqlx::query(
            "SELECT m.id::bigint AS id, c.display_id::bigint AS did, m.created_at, m.message_type,
                    m.private, m.content_type, m.content,
                    m.content_attributes::jsonb AS content_attributes, m.sender_type, m.sender_id
             FROM messages m
             JOIN conversations c ON c.id = m.conversation_id AND c.account_id = m.account_id
             WHERE m.account_id = $1 AND m.conversation_id = $2
               AND (m.created_at, m.id) > ($3, $4)
             ORDER BY m.created_at ASC, m.id ASC
             LIMIT $5",
        )
        .bind(account_id as i32)
        .bind(conv_id as i32)
        .bind(ts)
        .bind(mid as i32)
        .bind(MESSAGE_FETCH_SIZE as i64)
        .fetch_all(db)
        .await
    } else {
        sqlx::query(
            "SELECT m.id::bigint AS id, c.display_id::bigint AS did, m.created_at, m.message_type,
                    m.private, m.content_type, m.content,
                    m.content_attributes::jsonb AS content_attributes, m.sender_type, m.sender_id
             FROM messages m
             JOIN conversations c ON c.id = m.conversation_id AND c.account_id = m.account_id
             WHERE m.account_id = $1 AND m.conversation_id = $2
             ORDER BY m.created_at ASC, m.id ASC
             LIMIT $3",
        )
        .bind(account_id as i32)
        .bind(conv_id as i32)
        .bind(MESSAGE_FETCH_SIZE as i64)
        .fetch_all(db)
        .await
    }
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    rows.iter()
        .map(decode_transcript_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| (false, "The conversation export could not finish.".into()))
}

async fn touch_heartbeat(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    last_beat: &mut Instant,
) -> Result<bool, (bool, String)> {
    if last_beat.elapsed() < HEARTBEAT_INTERVAL {
        return Ok(true);
    }
    *last_beat = Instant::now();
    match check_owner_and_access(db, export_id, run_id).await {
        Ok(_) => {}
        Err(Some(m)) => return Err((true, m)),
        Err(None) => return Ok(false),
    }
    let _ = sqlx::query(
        "UPDATE data_exports SET updated_at = now() WHERE id = $1 AND active_run_id = $2",
    )
    .bind(export_id)
    .bind(run_id)
    .execute(db)
    .await;
    Ok(true)
}

async fn assemble_and_publish(
    db: &PgPool,
    export_id: i64,
    run_id: &str,
    account_id: i64,
    columns: &[String],
    include_history: bool,
) -> Result<bool, (bool, String)> {
    let counts: (i32, Option<i32>, i64) = sqlx::query_as(
        "SELECT de.processed_records, de.total_records,
                (SELECT count(*)::bigint FROM data_export_batches b WHERE b.data_export_id = de.id AND b.run_id = $2 AND b.completed_at IS NULL)
         FROM data_exports de WHERE de.id = $1",
    )
    .bind(export_id)
    .bind(run_id)
    .fetch_optional(db)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?
    .ok_or((false, "superseded".into()))?;

    if counts.2 > 0 || Some(counts.0) != counts.1 {
        return Err((
            false,
            "Export record count does not match completed batches.".into(),
        ));
    }

    let prefixes: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT storage_prefix FROM data_export_batches
         WHERE data_export_id = $1 AND run_id = $2
         ORDER BY group_position ASC, page_position ASC, id ASC",
    )
    .bind(export_id)
    .bind(run_id)
    .fetch_all(db)
    .await
    .map_err(|_| (false, "The conversation export could not finish.".into()))?;

    let headers: Vec<&str> = columns.iter().map(|c| csv_header_for(c)).collect();
    let csv_tmp = TempFileGuard::new("assemble_csv", "csv");
    {
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&csv_tmp.0)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        let mut w = BufWriter::new(f);
        write_csv_headers(&mut w, &headers)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        let mut last_beat = Instant::now();
        let mut buf = [0u8; 64 * 1024];
        for p_opt in prefixes.iter().flatten() {
            if !touch_heartbeat(db, export_id, run_id, &mut last_beat).await? {
                return Ok(false);
            }
            let part_path = storage::staging_file_path(p_opt, "conversations.csv")
                .map_err(|_| (false, "The conversation export could not finish.".into()))?;
            let mut part = File::open(&part_path)
                .map_err(|_| (false, "The conversation export could not finish.".into()))?;
            loop {
                let n = part
                    .read(&mut buf)
                    .map_err(|_| (false, "The conversation export could not finish.".into()))?;
                if n == 0 {
                    break;
                }
                w.write_all(&buf[..n])
                    .map_err(|_| (false, "The conversation export could not finish.".into()))?;
            }
        }
        w.flush()
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    }

    if !include_history {
        let filename = format!("conversations-v1-{export_id}.csv");
        return publish_export_file(
            db,
            export_id,
            run_id,
            "conversations",
            &csv_tmp.0,
            &filename,
            "text/csv",
        )
        .await
        .map_err(|e| (true, e));
    }

    let msg_tmp = TempFileGuard::new("assemble_msg", "jsonl");
    let mut message_count: u64 = 0;
    {
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&msg_tmp.0)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        let mut w = BufWriter::new(f);
        let mut last_beat = Instant::now();
        let mut buf = [0u8; 64 * 1024];
        for p_opt in prefixes.iter().flatten() {
            if !touch_heartbeat(db, export_id, run_id, &mut last_beat).await? {
                return Ok(false);
            }
            let part_path = storage::staging_file_path(p_opt, "messages.jsonl")
                .map_err(|_| (false, "The conversation export could not finish.".into()))?;
            let mut part = File::open(&part_path)
                .map_err(|_| (false, "The conversation export could not finish.".into()))?;
            loop {
                let n = part
                    .read(&mut buf)
                    .map_err(|_| (false, "The conversation export could not finish.".into()))?;
                if n == 0 {
                    break;
                }
                message_count += buf[..n].iter().filter(|&&b| b == b'\n').count() as u64;
                w.write_all(&buf[..n])
                    .map_err(|_| (false, "The conversation export could not finish.".into()))?;
            }
        }
        w.flush()
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    }

    let zip_tmp = TempFileGuard::new("assemble_zip", "zip");
    {
        let zip_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&zip_tmp.0)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        let mut zw = StreamingZipWriter::new(zip_file);

        let mut csv_in = File::open(&csv_tmp.0)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        zw.write_entry_from_reader("conversations.csv", &mut csv_in, |_| Ok(()))
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;

        let mut msg_in = File::open(&msg_tmp.0)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        zw.write_entry_from_reader("messages.jsonl", &mut msg_in, |_| Ok(()))
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;

        let manifest = build_manifest_json(
            export_id,
            account_id,
            columns,
            &headers,
            i64::from(counts.0),
            message_count,
        );
        zw.write_entry_bytes("manifest.json", &manifest)
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
        zw.finish()
            .map_err(|_| (false, "The conversation export could not finish.".into()))?;
    }

    let filename = format!("conversations-v1-{export_id}.zip");
    publish_export_file(
        db,
        export_id,
        run_id,
        "conversations",
        &zip_tmp.0,
        &filename,
        "application/zip",
    )
    .await
    .map_err(|e| (true, e))
}

pub async fn cleanup_export_run(
    db: &PgPool,
    export_id: i64,
    run_id: Option<&str>,
) -> Result<(), ApiError> {
    let row = sqlx::query("SELECT status, active_run_id FROM data_exports WHERE id = $1")
        .bind(export_id)
        .fetch_optional(db)
        .await?;

    if let Some(r) = row {
        let Some(rid) = run_id else {
            return Ok(());
        };
        let status: i32 = r.try_get("status")?;
        let active_run: Option<String> = r.try_get("active_run_id")?;
        if matches!(status, 0 | 1) && active_run.as_deref() == Some(rid) {
            return Ok(());
        }
        let prefix = format!("data-export-staging/{export_id}/{rid}");
        storage::staging_delete_prefix(&prefix).await?;
        sqlx::query("DELETE FROM data_export_batches WHERE data_export_id = $1 AND run_id = $2")
            .bind(export_id)
            .bind(rid)
            .execute(db)
            .await?;
    } else {
        storage::staging_delete_export(export_id).await?;
    }
    Ok(())
}

pub async fn send_export_notification(st: &AppState, export_id: i64) {
    if !mailer::configured() {
        return;
    }
    let mut tx = match st.db.begin().await {
        Ok(t) => t,
        Err(_) => return,
    };
    let row = sqlx::query(
        "SELECT de.account_id::bigint, de.initiated_by_id, de.data_type, de.status,
                de.completed_at, de.artifacts_expired_at, de.notification_sent_at, u.email
         FROM data_exports de
         LEFT JOIN users u ON u.id = de.initiated_by_id
         WHERE de.id = $1 FOR UPDATE OF de",
    )
    .bind(export_id)
    .fetch_optional(&mut *tx)
    .await
    .ok()
    .flatten();

    let Some(r) = row else {
        return;
    };
    let status: i32 = r.try_get("status").unwrap_or(-1);
    let completed_at: Option<NaiveDateTime> = r.try_get("completed_at").ok().flatten();
    let expired_at: Option<NaiveDateTime> = r.try_get("artifacts_expired_at").ok().flatten();
    let notif_sent_at: Option<NaiveDateTime> = r.try_get("notification_sent_at").ok().flatten();
    let account_id: i64 = r.try_get("account_id").unwrap_or(0);
    let uid: Option<i64> = r.try_get("initiated_by_id").ok().flatten();
    let data_type: String = r.try_get("data_type").unwrap_or_default();
    let email: Option<String> = r.try_get("email").ok().flatten();

    let now_dt = crate::common::now();
    let unexpired = completed_at.is_some_and(|c| c + chrono::Duration::days(30) > now_dt);
    if status != 2 || expired_at.is_some() || !unexpired || notif_sent_at.is_some() {
        return;
    }
    let Some(to_email) = email.filter(|e| !e.trim().is_empty()) else {
        return;
    };
    if !super::requester_still_authorized(&st.db, account_id, uid, &data_type)
        .await
        .unwrap_or(false)
    {
        return;
    }
    if storage::find_attachment_blob(&st.db, "DataExport", export_id, "export_file")
        .await
        .ok()
        .flatten()
        .is_none()
    {
        return;
    }

    let action_url = format!(
        "{}/app/accounts/{account_id}/settings/data/exports/{export_id}",
        st.frontend_url.trim_end_matches('/')
    );
    let (subject, html) = if data_type == "conversations" {
        (
            "Your conversation export is ready",
            format!(
                "<p>Your conversation export is ready. Sign in to download it from Settings → Data → Exports within 30 days.</p><p><a href=\"{action_url}\">View your export</a></p>"
            ),
        )
    } else {
        let custom_body: Option<String> = sqlx::query_scalar(
            "SELECT body FROM email_templates WHERE account_id = $1 AND name = 'contact_export_complete' LIMIT 1",
        )
        .bind(account_id as i32)
        .fetch_optional(&st.db)
        .await
        .ok()
        .flatten();
        let body = match custom_body {
            Some(tpl) => tpl.replace("{{ action_url }}", &action_url),
            None => format!(
                "<p>Your contact export file is ready to download.</p><p><a href=\"{action_url}\">View your export</a></p>"
            ),
        };
        ("Your contact export is ready", body)
    };

    if mailer::send_html(&to_email, subject, html).await.is_ok() {
        let _ = sqlx::query("UPDATE data_exports SET notification_sent_at = now() WHERE id = $1")
            .bind(export_id)
            .execute(&mut *tx)
            .await;
        let _ = tx.commit().await;
    }
}

/// Hourly recovery sweep (`RecoverDataExportsJob` equivalent): fail >1d stale runs, re-enqueue >=5m idle runs, sweep inactive batches & pending emails.
pub async fn recover_data_exports(st: &AppState) -> anyhow::Result<()> {
    let mut tx = st.db.begin().await?;
    let rows = sqlx::query(
        "SELECT id, data_type, status, active_run_id, updated_at
         FROM data_exports
         WHERE status IN (0, 1) AND updated_at <= now() - interval '5 minutes'
         ORDER BY id ASC LIMIT 100
         FOR UPDATE SKIP LOCKED",
    )
    .fetch_all(&mut *tx)
    .await?;

    let cutoff_1d = crate::common::now() - chrono::Duration::days(1);
    let mut to_spawn: Vec<(i64, String, String)> = Vec::new();
    let mut to_cleanup: Vec<(i64, String)> = Vec::new();

    for r in rows {
        let id: i64 = r.try_get("id")?;
        let dt: String = r.try_get("data_type")?;
        let status: i32 = r.try_get("status")?;
        let run_id: Option<String> = r.try_get("active_run_id")?;
        let updated_at: NaiveDateTime = r.try_get("updated_at")?;
        let Some(rid) = run_id else { continue };

        if updated_at <= cutoff_1d {
            sqlx::query(
                "UPDATE data_exports
                 SET status = 3, completed_at = now(), error_message = 'The export stopped making progress.', updated_at = now()
                 WHERE id = $1",
            )
            .bind(id)
            .execute(&mut *tx)
            .await?;
            if dt == "conversations" {
                to_cleanup.push((id, rid));
            }
        } else if dt == "conversations" || (dt == "contacts" && status == 0) {
            to_spawn.push((id, rid, dt));
        }
    }
    tx.commit().await?;

    for (id, rid) in to_cleanup {
        let _ = cleanup_export_run(&st.db, id, Some(&rid)).await;
    }
    for (id, rid, dt) in to_spawn {
        spawn_export_job(st.clone(), id, rid, dt);
    }

    // Reap inactive staging runs.
    let stale_batches: Vec<(i64, String)> = sqlx::query_as(
        "SELECT DISTINCT b.data_export_id, b.run_id
         FROM data_export_batches b
         JOIN data_exports de ON de.id = b.data_export_id
         WHERE b.group_position = 0 AND b.page_position = 0
           AND (de.active_run_id IS DISTINCT FROM b.run_id OR de.status IN (2, 3))
         LIMIT 100",
    )
    .fetch_all(&st.db)
    .await?;
    for (id, rid) in stale_batches {
        let _ = cleanup_export_run(&st.db, id, Some(&rid)).await;
    }

    if mailer::configured() {
        let pending_notifs: Vec<i64> = sqlx::query_scalar(
            "SELECT id FROM data_exports
             WHERE status = 2 AND notification_sent_at IS NULL
               AND artifacts_expired_at IS NULL AND completed_at >= now() - interval '30 days'
             ORDER BY id ASC LIMIT 50",
        )
        .fetch_all(&st.db)
        .await?;
        for id in pending_notifs {
            send_export_notification(st, id).await;
        }
    }
    Ok(())
}

/// Daily expiration sweep (`ExpireDataOperationFilesJob` / `ExpireJob`): detach & delete exclusive blobs + staging dirs after 30 days.
pub async fn expire_data_exports(st: &AppState) -> anyhow::Result<()> {
    let ids: Vec<(i64, String)> = sqlx::query_as(
        "SELECT id, data_type FROM data_exports
         WHERE status IN (2, 3) AND artifacts_expired_at IS NULL
           AND completed_at <= now() - interval '30 days'
         ORDER BY completed_at ASC LIMIT 100",
    )
    .fetch_all(&st.db)
    .await?;

    for (id, dt) in ids {
        if storage::detach_and_purge_exclusive(&st.db, "DataExport", id, "export_file")
            .await
            .is_err()
        {
            continue;
        }
        if dt == "conversations" && storage::staging_delete_export(id).await.is_err() {
            continue;
        }
        let _ = sqlx::query(
            "UPDATE data_exports SET artifacts_expired_at = now(), updated_at = now()
             WHERE id = $1 AND artifacts_expired_at IS NULL",
        )
        .bind(id)
        .execute(&st.db)
        .await;
    }
    Ok(())
}
