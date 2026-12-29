//! OWNED BY A WORKER. See WORKERS.md for the contract.
//! Inboxes, inbox members, agents, assignable agents, teams. Relative to /api/v1/accounts/{account_id}.
use crate::tenant::Db;
use axum::http::StatusCode;
use axum::{
    Json, Router,
    extract::{Path, RawQuery, State},
    routing::{delete, get, patch, post},
};
use serde_json::{Map, Value, json};
use sqlx::Row;

use crate::{auth, cable, common::*};

// Chatwoot channel_web_widgets.feature_flags bit order (has_flags in channel/web_widget.rb).
const FEATURE_BITS: [(&str, i64); 4] = [
    ("attachments", 1),
    ("emoji_picker", 2),
    ("end_conversation", 4),
    ("use_inbox_avatar_for_bot", 8),
];

pub const DEFAULT_CSAT_RESPONSE_WINDOW_DAYS: i64 = 14;

pub async fn csat_response_window_days(db: &Db, inbox_id: i64) -> i64 {
    let raw: Option<Value> =
        sqlx::query_scalar("SELECT csat_config->'response_window_days' FROM inboxes WHERE id = $1")
            .bind(inbox_id)
            .fetch_optional(db)
            .await
            .ok()
            .flatten();
    raw.and_then(|v| v.as_i64())
        .filter(|&d| d >= 1)
        .unwrap_or(DEFAULT_CSAT_RESPONSE_WINDOW_DAYS)
}

pub fn csat_survey_expired(
    content_type: i32,
    created_at_epoch: i64,
    now_epoch: i64,
    window_days: i64,
) -> bool {
    let days = window_days.max(1);
    content_type == 9 && (now_epoch - created_at_epoch) >= days * 86_400
}

fn validate_and_normalize_csat_config(raw: &Value) -> Result<Value, ApiError> {
    let Some(obj) = raw.as_object() else {
        return Err(ApiError::bad("csat_config must be an object"));
    };
    let mut out = obj.clone();
    if let Some(v) = out.get("response_window_days")
        && !v.is_null()
    {
        let valid_int = v.as_i64().filter(|&n| n >= 1 && (v.is_i64() || v.is_u64()));
        let Some(n) = valid_int else {
            return Err(ApiError::bad(
                "response_window_days must be a positive integer",
            ));
        };
        out.insert("response_window_days".into(), json!(n));
    }
    Ok(Value::Object(out))
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/inboxes", get(inbox_index).post(inbox_create))
        .route(
            "/inboxes/{id}",
            get(inbox_show)
                .patch(inbox_update)
                .put(inbox_update)
                .delete(inbox_destroy),
        )
        .route("/inboxes/{id}/assignable_agents", get(inbox_assignable))
        .route("/inboxes/{id}/avatar", delete(inbox_avatar_destroy))
        .route("/inboxes/{id}/campaigns", get(inbox_campaigns))
        .route("/assignable_agents", get(assignable_index))
        .route(
            "/inbox_members",
            post(members_replace)
                .patch(members_replace)
                .delete(members_remove),
        )
        .route("/inbox_members/destroy", delete(members_remove))
        .route("/inbox_members/{inbox_id}", get(members_show))
        .route("/agents", get(agents_index).post(agent_create))
        .route("/agents/bulk_create", post(agents_bulk_create))
        .route(
            "/agents/{id}",
            patch(agent_update).put(agent_update).delete(agent_destroy),
        )
        .route("/teams", get(teams_index).post(team_create))
        .route(
            "/teams/{id}",
            get(team_show)
                .patch(team_update)
                .put(team_update)
                .delete(team_destroy),
        )
        .route(
            "/teams/{id}/team_members",
            get(team_members_index)
                .post(team_members_add)
                .patch(team_members_replace)
                .delete(team_members_remove),
        )
}

// ---------- helpers ----------

fn token() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

async fn hash_pw(pw: String) -> Result<String, ApiError> {
    crate::auth::hash_password_async(pw).await
}

/// Accept `{key: {...}}` (Rails nested params) or a flat body.
fn pick<'a>(b: &'a Value, key: &str) -> &'a Value {
    if b[key].is_object() { &b[key] } else { b }
}

fn ostr(b: &Value, k: &str) -> Option<String> {
    b[k].as_str().map(str::to_string)
}

fn obool(b: &Value, k: &str) -> Option<bool> {
    b[k].as_bool()
}

fn reply_time_to_int(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => match s.as_str() {
            "in_a_few_minutes" => Some(0),
            "in_a_few_hours" => Some(1),
            "in_a_day" => Some(2),
            _ => None,
        },
        Value::Number(n) => n.as_i64(),
        _ => None,
    }
}

fn reply_time_name(i: i64) -> &'static str {
    match i {
        1 => "in_a_few_hours",
        2 => "in_a_day",
        _ => "in_a_few_minutes",
    }
}

fn flags_to_names(f: i64) -> Vec<&'static str> {
    FEATURE_BITS
        .iter()
        .filter(|(_, b)| f & b != 0)
        .map(|(n, _)| *n)
        .collect()
}

fn names_to_flags(v: &Value) -> i64 {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .filter_map(|n| FEATURE_BITS.iter().find(|(k, _)| *k == n).map(|(_, b)| *b))
                .fold(0, |acc, b| acc | b)
        })
        .unwrap_or(0)
}

fn widget_script(base: &str, token: &str) -> String {
    format!("<script src=\"{base}/sdk.js\" data-website-token=\"{token}\" async></script>")
}

/// Rails `ids` array param: `user_ids` in body must be an array of integers.
fn user_ids_of(b: &Value, key: &str) -> Result<Vec<i64>, ApiError> {
    let arr = b[key]
        .as_array()
        .ok_or_else(|| ApiError::bad("Invalid User IDs"))?;
    let ids: Vec<i64> = arr
        .iter()
        .map(|v| v.as_i64().ok_or_else(|| ApiError::bad("Invalid User IDs")))
        .collect::<Result<_, _>>()?;
    Ok(ids)
}

/// Every id must be a member of this account.
async fn check_users(db: &Db, account_id: i64, ids: &[i64]) -> Result<(), ApiError> {
    let mut uniq = ids.to_vec();
    uniq.sort_unstable();
    uniq.dedup();
    let (n,): (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM account_users WHERE account_id::bigint = $1 AND user_id::bigint = ANY($2::bigint[])",
    )
    .bind(account_id)
    .bind(&uniq)
    .fetch_one(db)
    .await?;
    if n as usize != uniq.len() {
        return Err(ApiError::bad("Invalid User IDs"));
    }
    Ok(())
}

/// Mirrors api/v1/models/_agent.json.jbuilder. `ids = None` lists all account agents.
async fn agents_for(
    db: &Db,
    account_id: i64,
    ids: Option<Vec<i64>>,
) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT u.id::bigint AS id, u.email, u.name, u.display_name,
                u.confirmed_at IS NOT NULL AS confirmed, COALESCE(au.role, 0)::int AS role,
                au.auto_offline, cr.id AS custom_role_id
         FROM account_users au JOIN users u ON u.id = au.user_id
         LEFT JOIN custom_roles cr ON cr.id = au.custom_role_id AND cr.account_id = au.account_id
         WHERE au.account_id::bigint = $1 AND ($2::bigint[] IS NULL OR u.id::bigint = ANY($2::bigint[]))
         ORDER BY u.name",
    )
    .bind(account_id)
    .bind(ids)
    .fetch_all(db)
    .await?;
    let snap = cable::presence_snapshot();
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: i64 = r.try_get("id")?;
        let name: String = r.try_get("name")?;
        let display: Option<String> = r.try_get("display_name")?;
        let role: i32 = r.try_get("role")?;
        out.push(json!({
            "id": id,
            "account_id": account_id,
            "availability_status": if snap.is_online(account_id, id) { "online" } else { "offline" },
            "auto_offline": r.try_get::<bool, _>("auto_offline")?,
            "confirmed": r.try_get::<bool, _>("confirmed")?,
            "email": r.try_get::<Option<String>, _>("email")?,
            "provider": "email",
            "available_name": display.unwrap_or_else(|| name.clone()),
            "name": name,
            "role": auth::role_name(role),
            "thumbnail": "",
            "custom_role_id": r.try_get::<Option<i64>, _>("custom_role_id")?,
        }));
    }
    Ok(out)
}

async fn inbox_in_account(db: &Db, account_id: i64, inbox_id: i64) -> Result<(), ApiError> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    found.map(|_| ()).ok_or_else(ApiError::not_found)
}

/// Admins see every inbox of the account; agents only inboxes they are members of.
async fn can_see_inbox(db: &Db, au: &AccountUser, inbox_id: i64) -> Result<(), ApiError> {
    inbox_in_account(db, au.account_id, inbox_id).await?;
    if au.is_admin() {
        return Ok(());
    }
    let member: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM inbox_members WHERE user_id::bigint = $1 AND inbox_id::bigint = $2)",
    )
    .bind(au.user_id)
    .bind(inbox_id)
    .fetch_one(db)
    .await?;
    if member {
        Ok(())
    } else {
        Err(ApiError::forbidden())
    }
}

async fn member_ids(db: &Db, inbox_id: i64) -> Result<Vec<i64>, ApiError> {
    Ok(
        sqlx::query_scalar("SELECT user_id::bigint FROM inbox_members WHERE inbox_id::bigint = $1")
            .bind(inbox_id)
            .fetch_all(db)
            .await?,
    )
}

/// Mirrors Inbox#assignable_agents: intersection of member sets, plus account administrators.
async fn assignable(db: &Db, account_id: i64, inbox_ids: &[i64]) -> Result<Vec<Value>, ApiError> {
    let mut uniq = inbox_ids.to_vec();
    uniq.sort_unstable();
    uniq.dedup();
    let n = uniq.len() as i64;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT user_id::bigint FROM account_users WHERE account_id::bigint = $1 AND role = 1
         UNION
         SELECT user_id::bigint FROM inbox_members
         WHERE $3 > 0 AND inbox_id::bigint = ANY($2::bigint[])
         GROUP BY user_id
         HAVING count(DISTINCT inbox_id) = $3",
    )
    .bind(account_id)
    .bind(&uniq)
    .bind(n)
    .fetch_all(db)
    .await?;
    agents_for(db, account_id, Some(ids)).await
}

/// `inbox_ids[]=1&inbox_ids[]=2` (Vue axios array encoding) or `inbox_ids=1`.
fn parse_inbox_ids(raw: Option<String>) -> Vec<i64> {
    raw.unwrap_or_default()
        .split('&')
        .filter_map(|kv| {
            let (k, v) = kv.split_once('=')?;
            let k = k.replace("%5B", "[").replace("%5D", "]");
            (k == "inbox_ids[]" || k == "inbox_ids")
                .then(|| v.parse::<i64>().ok())
                .flatten()
        })
        .collect()
}

// ---------- inboxes ----------

async fn validate_portal_id(db: &Db, account_id: i64, portal_id: i64) -> Result<(), ApiError> {
    let portal_vis: Option<Option<String>> = sqlx::query_scalar(
        "SELECT config->>'visibility' FROM portals WHERE id = $1::bigint AND account_id = $2::bigint",
    )
    .bind(portal_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    let Some(vis) = portal_vis else {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Portal is invalid".into(),
        ));
    };
    if vis.as_deref() == Some("private_with_password") {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Portal cannot be password protected".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SmtpTlsMode {
    Tls,
    StartTls,
    Plain,
}

fn smtp_tls_mode(ssl_tls: bool, starttls_auto: bool) -> SmtpTlsMode {
    if ssl_tls {
        SmtpTlsMode::Tls
    } else if starttls_auto {
        SmtpTlsMode::StartTls
    } else {
        SmtpTlsMode::Plain
    }
}

async fn validate_email_channel_before_update(ch: &Value) -> Result<(), ApiError> {
    if let Some(email) = ch.get("email") {
        if !email
            .as_str()
            .is_some_and(|v| v.parse::<lettre::Address>().is_ok())
        {
            return Err(ApiError::bad("Email is invalid"));
        }
    }
    if std::env::var("PULSAR_ENFORCE_PUBLIC_MAIL_SERVER").as_deref() == Ok("1") {
        if ch["imap_enabled"].as_bool() == Some(true)
            && let Some(addr) = ch["imap_address"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let port = ch["imap_port"]
                .as_i64()
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(993);
            if crate::email_inbound::resolve_mail_host(addr, port)
                .await
                .is_err()
            {
                return Err(ApiError::bad("Invalid IMAP server address"));
            }
        }
        if ch["smtp_enabled"].as_bool() == Some(true)
            && let Some(addr) = ch["smtp_address"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let port = ch["smtp_port"]
                .as_i64()
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(587);
            if crate::email_inbound::resolve_mail_host(addr, port)
                .await
                .is_err()
            {
                return Err(ApiError::bad("Invalid SMTP server address"));
            }
        }
    }
    if std::env::var("PULSAR_VERIFY_EMAIL_CONNECTION").as_deref() == Ok("0") {
        return Ok(());
    }

    if ch["smtp_enabled"].as_bool() == Some(true) {
        let addr = ch["smtp_address"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::bad("SMTP address can't be blank"))?;
        let port = ch["smtp_port"]
            .as_i64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)
            .ok_or_else(|| ApiError::bad("SMTP port is invalid"))?;
        let ssl_tls = ch["smtp_enable_ssl_tls"].as_bool().unwrap_or(false);
        let starttls_auto = ch["smtp_enable_starttls_auto"].as_bool().unwrap_or(true);
        let mut builder = match smtp_tls_mode(ssl_tls, starttls_auto) {
            SmtpTlsMode::Tls => {
                lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::relay(addr)
                    .map_err(|e| ApiError::bad(format!("SMTP connection failed: {e}")))?
            }
            SmtpTlsMode::StartTls => {
                lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::starttls_relay(addr)
                    .map_err(|e| ApiError::bad(format!("SMTP connection failed: {e}")))?
            }
            SmtpTlsMode::Plain => {
                lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::builder_dangerous(addr)
            }
        }
        .port(port);
        if let Some(login) = ch["smtp_login"].as_str().filter(|s| !s.is_empty()) {
            let pass = ch["smtp_password"].as_str().unwrap_or_default().to_owned();
            builder = builder.credentials(
                lettre::transport::smtp::authentication::Credentials::new(login.to_owned(), pass),
            );
        }
        let transport: lettre::AsyncSmtpTransport<lettre::Tokio1Executor> = builder.build();
        let ok = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            transport.test_connection(),
        )
        .await
        .map_err(|_| ApiError::bad("SMTP connection timed out"))?
        .map_err(|e| ApiError::bad(format!("SMTP connection failed: {e}")))?;
        if !ok {
            return Err(ApiError::bad("SMTP connection check failed"));
        }
    }

    if ch["imap_enabled"].as_bool() == Some(true) {
        let addr = ch["imap_address"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ApiError::bad("IMAP address can't be blank"))?;
        let port = ch["imap_port"]
            .as_i64()
            .and_then(|p| u16::try_from(p).ok())
            .filter(|p| *p > 0)
            .ok_or_else(|| ApiError::bad("IMAP port is invalid"))?;
        let use_ssl = ch["imap_enable_ssl"].as_bool().unwrap_or(true);
        let login = ch["imap_login"].as_str().unwrap_or_default().to_owned();
        let pass = ch["imap_password"].as_str().unwrap_or_default().to_owned();
        let check = async {
            let tcp = tokio::net::TcpStream::connect((addr, port))
                .await
                .map_err(|e| ApiError::bad(format!("IMAP connection failed: {e}")))?;
            if use_ssl {
                let mut roots = tokio_rustls::rustls::RootCertStore::empty();
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                let cfg = tokio_rustls::rustls::ClientConfig::builder()
                    .with_root_certificates(roots)
                    .with_no_client_auth();
                let server = tokio_rustls::rustls::pki_types::ServerName::try_from(addr.to_owned())
                    .map_err(|e| ApiError::bad(format!("Invalid IMAP server name: {e}")))?;
                let tls = tokio_rustls::TlsConnector::from(std::sync::Arc::new(cfg))
                    .connect(server, tcp)
                    .await
                    .map_err(|e| ApiError::bad(format!("IMAP TLS failed: {e}")))?;
                let client = async_imap::Client::new(tls);
                if !login.is_empty() {
                    let mut session = client
                        .login(&login, &pass)
                        .await
                        .map_err(|(e, _)| ApiError::bad(format!("IMAP login failed: {e}")))?;
                    let _ = session.logout().await;
                }
            } else {
                let client = async_imap::Client::new(tcp);
                if !login.is_empty() {
                    let mut session = client
                        .login(&login, &pass)
                        .await
                        .map_err(|(e, _)| ApiError::bad(format!("IMAP login failed: {e}")))?;
                    let _ = session.logout().await;
                }
            }
            Ok::<(), ApiError>(())
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), check)
            .await
            .map_err(|_| ApiError::bad("IMAP connection timed out"))??;
    }

    Ok(())
}

async fn update_email_channel(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    id: i64,
    ch: &Value,
) -> Result<(), ApiError> {
    if let Some(email) = ch.get("email") {
        if !email
            .as_str()
            .is_some_and(|v| v.parse::<lettre::Address>().is_ok())
        {
            return Err(ApiError::bad("Email is invalid"));
        }
    }
    if std::env::var("PULSAR_ENFORCE_PUBLIC_MAIL_SERVER").as_deref() == Ok("1") {
        if ch["imap_enabled"].as_bool() == Some(true)
            && let Some(addr) = ch["imap_address"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let port = ch["imap_port"]
                .as_i64()
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(993);
            if crate::email_inbound::resolve_mail_host(addr, port)
                .await
                .is_err()
            {
                return Err(ApiError::bad("Invalid IMAP server address"));
            }
        }
        if ch["smtp_enabled"].as_bool() == Some(true)
            && let Some(addr) = ch["smtp_address"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            let port = ch["smtp_port"]
                .as_i64()
                .and_then(|p| u16::try_from(p).ok())
                .unwrap_or(587);
            if crate::email_inbound::resolve_mail_host(addr, port)
                .await
                .is_err()
            {
                return Err(ApiError::bad("Invalid SMTP server address"));
            }
        }
    }
    let keys = [
        "email",
        "imap_enabled",
        "imap_address",
        "imap_port",
        "imap_login",
        "imap_password",
        "imap_enable_ssl",
        "imap_authentication",
        "smtp_enabled",
        "smtp_address",
        "smtp_port",
        "smtp_login",
        "smtp_password",
        "smtp_domain",
        "smtp_enable_starttls_auto",
        "smtp_authentication",
        "smtp_openssl_verify_mode",
        "smtp_enable_ssl_tls",
    ];
    // Passwords are never sent back to the client, so a blank password field means "keep the stored one".
    let fields: serde_json::Map<String, Value> = keys
        .iter()
        .filter_map(|key| {
            ch.get(*key)
                .filter(|v| !v.is_null() && !(key.ends_with("_password") && v.as_str() == Some("")))
                .map(|v| {
                    (
                        (*key).to_owned(),
                        if key.ends_with("_password") {
                            v.as_str()
                                .map(|s| Value::String(crate::ar_encryption::encrypt(s)))
                                .unwrap_or_else(|| v.clone())
                        } else {
                            v.clone()
                        },
                    )
                })
        })
        .collect();
    sqlx::query("UPDATE channel_email c SET (email, imap_enabled, imap_address, imap_port, imap_login, imap_password, imap_enable_ssl, imap_authentication, smtp_enabled, smtp_address, smtp_port, smtp_login, smtp_password, smtp_domain, smtp_enable_starttls_auto, smtp_authentication, smtp_openssl_verify_mode, smtp_enable_ssl_tls, updated_at) = (SELECT x.email, x.imap_enabled, x.imap_address, x.imap_port, x.imap_login, x.imap_password, x.imap_enable_ssl, x.imap_authentication, x.smtp_enabled, x.smtp_address, x.smtp_port, x.smtp_login, x.smtp_password, x.smtp_domain, x.smtp_enable_starttls_auto, x.smtp_authentication, x.smtp_openssl_verify_mode, x.smtp_enable_ssl_tls, now() FROM jsonb_populate_record(c, $3::jsonb) x) WHERE c.id = $1 AND c.account_id::bigint = $2")
        .bind(id).bind(account_id).bind(Value::Object(fields)).execute(&mut **tx).await?;
    Ok(())
}

/// The Meta app secret is write-only (Pulsar-only key): clients learn whether it is set, not its value.
pub(crate) fn hide_app_secret(cfg: Option<Value>) -> Option<Value> {
    let mut cfg = cfg?;
    if let Some(o) = cfg.as_object_mut() {
        let secret = o.remove("app_secret");
        let set = secret
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty());
        o.insert("app_secret_configured".into(), json!(set));
    }
    Some(cfg)
}

/// Mirrors api/v1/models/_inbox.json.jbuilder (+ channel-specific attrs).
pub(crate) async fn inbox_json(
    db: &Db,
    account_id: i64,
    inbox_id: i64,
    admin: bool,
) -> Result<Value, ApiError> {
    let r = sqlx::query(
        "SELECT channel_id::bigint AS channel_id, name, channel_type, greeting_enabled, greeting_message,
                working_hours_enabled, enable_email_collect, csat_survey_enabled, csat_config,
                enable_auto_assignment, auto_assignment_config, out_of_office_message, timezone,
                allow_messages_after_resolved, lock_to_single_conversation, sender_name_type, business_name,
                portal_id::bigint AS portal_id
         FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let channel_id: i64 = r.try_get("channel_id")?;
    let channel_type: Option<String> = r.try_get("channel_type")?;
    let ct = channel_type.clone().unwrap_or_default();
    let sender: i32 = r.try_get("sender_name_type")?;
    let sender_name = if sender == 1 { "external" } else { "friendly" };

    let mut working_hours: Vec<Value> = sqlx::query_as::<
        _,
        (
            i32,
            bool,
            bool,
            Option<i32>,
            Option<i32>,
            Option<i32>,
            Option<i32>,
        ),
    >(
        "SELECT day_of_week, COALESCE(closed_all_day, false), COALESCE(open_all_day, false),
                open_hour, open_minutes, close_hour, close_minutes
         FROM working_hours WHERE inbox_id::bigint = $1 AND account_id::bigint = $2 ORDER BY day_of_week",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_all(db)
    .await?
    .into_iter()
    .map(|wh| {
        json!({
            "day_of_week": wh.0,
            "closed_all_day": wh.1,
            "open_all_day": wh.2,
            "open_hour": wh.3,
            "open_minutes": wh.4,
            "close_hour": wh.5,
            "close_minutes": wh.6,
        })
    })
    .collect();
    if working_hours.is_empty() {
        working_hours = Vec::new();
    }

    let branded_email_layout: Option<String> = if admin {
        sqlx::query_scalar(
            "SELECT body FROM email_templates
             WHERE inbox_id = $1 AND account_id = $2 AND name = 'base' AND template_type = 0 AND locale = 0
             LIMIT 1",
        )
        .bind(inbox_id as i32)
        .bind(account_id as i32)
        .fetch_optional(db)
        .await?
    } else {
        None
    };

    let mut out = json!({
        "id": inbox_id,
        "avatar_url": "",
        "channel_id": channel_id,
        "name": r.try_get::<String, _>("name")?,
        "channel_type": channel_type,
        "greeting_enabled": r.try_get::<Option<bool>, _>("greeting_enabled")?,
        "greeting_message": r.try_get::<Option<String>, _>("greeting_message")?,
        "working_hours_enabled": r.try_get::<Option<bool>, _>("working_hours_enabled")?,
        "enable_email_collect": r.try_get::<Option<bool>, _>("enable_email_collect")?,
        "csat_survey_enabled": r.try_get::<Option<bool>, _>("csat_survey_enabled")?,
        "csat_config": r.try_get::<Option<Value>, _>("csat_config")?,
        "enable_auto_assignment": r.try_get::<Option<bool>, _>("enable_auto_assignment")?,
        "auto_assignment_config": r.try_get::<Option<Value>, _>("auto_assignment_config")?,
        "out_of_office_message": r.try_get::<Option<String>, _>("out_of_office_message")?,
        "working_hours": working_hours,
        "timezone": r.try_get::<Option<String>, _>("timezone")?,
        "callback_webhook_url": null,
        "allow_messages_after_resolved": r.try_get::<Option<bool>, _>("allow_messages_after_resolved")?,
        "lock_to_single_conversation": r.try_get::<bool, _>("lock_to_single_conversation")?,
        "sender_name_type": sender_name,
        "business_name": r.try_get::<Option<String>, _>("business_name")?,
        "portal_id": r.try_get::<Option<i64>, _>("portal_id")?,
    });
    if admin && let Some(layout) = branded_email_layout {
        out["branded_email_layout"] = json!(layout);
    }
    let obj = out.as_object_mut().expect("object");

    match ct.as_str() {
        "Channel::Email" => {
            let c: Option<Value> = sqlx::query_scalar("SELECT to_jsonb(c) - 'imap_password' - 'smtp_password' - 'provider_config' FROM channel_email c WHERE id = $1 AND account_id = $2")
                .bind(channel_id).bind(account_id).fetch_optional(db).await?;
            if let Some(Value::Object(fields)) = c {
                for (key, value) in fields {
                    if key == "email"
                        || key == "forward_to_email"
                        || (admin && (key.starts_with("imap_") || key.starts_with("smtp_")))
                    {
                        obj.insert(key, value);
                    }
                }
                obj.insert(
                    "forwarding_enabled".into(),
                    json!(
                        std::env::var("MAILER_INBOUND_EMAIL_DOMAIN").is_ok_and(|v| !v.is_empty())
                    ),
                );
            }
        }
        "Channel::TwilioSms" => {
            // _inbox.json.jbuilder: medium/phone/content_templates for everyone, credentials for admins only
            let c = sqlx::query(
                "SELECT medium, phone_number, messaging_service_sid, content_templates, account_sid, auth_token, api_key_sid, voice_enabled, twiml_app_sid, provider_config
                 FROM channel_twilio_sms WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                let medium = if c.try_get::<Option<i32>, _>("medium")?.unwrap_or(0) == 1 {
                    "whatsapp"
                } else {
                    "sms"
                };
                obj.insert("medium".into(), json!(medium));
                obj.insert(
                    "phone_number".into(),
                    c.try_get::<Option<String>, _>("phone_number")?.into(),
                );
                obj.insert(
                    "messaging_service_sid".into(),
                    c.try_get::<Option<String>, _>("messaging_service_sid")?
                        .into(),
                );
                obj.insert(
                    "content_templates".into(),
                    c.try_get::<Option<Value>, _>("content_templates")?.into(),
                );
                let voice_enabled = c.try_get::<bool, _>("voice_enabled").unwrap_or(false);
                obj.insert("voice_enabled".into(), json!(voice_enabled));
                obj.insert("voice_call_enabled".into(), json!(voice_enabled));
                obj.insert(
                    "provider_config".into(),
                    c.try_get::<Option<Value>, _>("provider_config")?
                        .unwrap_or_else(|| json!({})),
                );
                if admin {
                    obj.insert(
                        "account_sid".into(),
                        c.try_get::<Option<String>, _>("account_sid")?.into(),
                    );
                    obj.insert(
                        "auth_token".into(),
                        c.try_get::<Option<String>, _>("auth_token")?
                            .map(|s| crate::ar_encryption::decrypt(&s))
                            .into(),
                    );
                    obj.insert(
                        "api_key_sid".into(),
                        c.try_get::<Option<String>, _>("api_key_sid")?.into(),
                    );
                    obj.insert(
                        "twiml_app_sid".into(),
                        c.try_get::<Option<String>, _>("twiml_app_sid")?.into(),
                    );
                }
            }
        }
        "Channel::Api" => {
            let c = sqlx::query(
                "SELECT webhook_url, identifier, hmac_token, hmac_mandatory, secret, additional_attributes
                 FROM channel_api WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "webhook_url".into(),
                    c.try_get::<Option<String>, _>("webhook_url")?.into(),
                );
                obj.insert(
                    "inbox_identifier".into(),
                    c.try_get::<Option<String>, _>("identifier")?.into(),
                );
                obj.insert(
                    "hmac_mandatory".into(),
                    c.try_get::<Option<bool>, _>("hmac_mandatory")?.into(),
                );
                obj.insert(
                    "additional_attributes".into(),
                    c.try_get::<Option<Value>, _>("additional_attributes")?
                        .into(),
                );
                if admin {
                    obj.insert(
                        "hmac_token".into(),
                        c.try_get::<Option<String>, _>("hmac_token")?.into(),
                    );
                    obj.insert(
                        "secret".into(),
                        c.try_get::<Option<String>, _>("secret")?
                            .map(|s| crate::ar_encryption::decrypt(&s))
                            .into(),
                    );
                }
            }
        }
        "Channel::Sms" => {
            // _inbox.json.jbuilder: phone_number for everyone; provider_config (sliced to 3 keys), callback_auth_enforced, secret for admins
            let c = sqlx::query(
                "SELECT phone_number, provider_config, callback_auth_enforced, secret
                 FROM channel_sms WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "phone_number".into(),
                    c.try_get::<Option<String>, _>("phone_number")?.into(),
                );
                obj.insert("messaging_service_sid".into(), Value::Null);
                if admin {
                    let cfg: Value = c
                        .try_get::<Option<Value>, _>("provider_config")?
                        .unwrap_or(json!({}));
                    let sliced: Map<String, Value> = ["account_id", "application_id", "client_id"]
                        .iter()
                        .filter_map(|k| cfg.get(*k).map(|v| (k.to_string(), v.clone())))
                        .collect();
                    obj.insert("provider_config".into(), Value::Object(sliced));
                    obj.insert(
                        "callback_auth_enforced".into(),
                        c.try_get::<bool, _>("callback_auth_enforced")?.into(),
                    );
                    if let Some(secret) = c.try_get::<Option<String>, _>("secret")? {
                        obj.insert("secret".into(), json!(secret));
                    }
                }
            }
        }
        "Channel::WebWidget" => {
            let c = sqlx::query(
                "SELECT website_url, widget_color, website_token, welcome_title, welcome_tagline, hmac_token,
                        hmac_mandatory, pre_chat_form_enabled, pre_chat_form_options, reply_time,
                        feature_flags::bigint AS feature_flags, continuity_via_email, allowed_domains
                 FROM channel_web_widgets WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                let token: Option<String> = c.try_get("website_token")?;
                let rt: Option<i32> = c.try_get("reply_time")?;
                let flags: i64 = c.try_get("feature_flags")?;
                obj.insert(
                    "website_url".into(),
                    c.try_get::<Option<String>, _>("website_url")?.into(),
                );
                obj.insert(
                    "widget_color".into(),
                    c.try_get::<Option<String>, _>("widget_color")?.into(),
                );
                obj.insert("website_token".into(), token.clone().into());
                obj.insert(
                    "welcome_title".into(),
                    c.try_get::<Option<String>, _>("welcome_title")?.into(),
                );
                obj.insert(
                    "welcome_tagline".into(),
                    c.try_get::<Option<String>, _>("welcome_tagline")?.into(),
                );
                let base = std::env::var("FRONTEND_URL")
                    .unwrap_or_else(|_| "http://localhost:3000".into());
                obj.insert(
                    "web_widget_script".into(),
                    json!(widget_script(&base, &token.clone().unwrap_or_default())),
                );
                obj.insert(
                    "pre_chat_form_enabled".into(),
                    c.try_get::<Option<bool>, _>("pre_chat_form_enabled")?
                        .into(),
                );
                obj.insert(
                    "pre_chat_form_options".into(),
                    c.try_get::<Option<Value>, _>("pre_chat_form_options")?
                        .into(),
                );
                obj.insert(
                    "reply_time".into(),
                    json!(reply_time_name(rt.unwrap_or(0) as i64)),
                );
                obj.insert(
                    "selected_feature_flags".into(),
                    json!(flags_to_names(flags)),
                );
                obj.insert(
                    "continuity_via_email".into(),
                    c.try_get::<Option<bool>, _>("continuity_via_email")?.into(),
                );
                obj.insert(
                    "allowed_domains".into(),
                    c.try_get::<Option<String>, _>("allowed_domains")?.into(),
                );
                obj.insert(
                    "hmac_mandatory".into(),
                    c.try_get::<Option<bool>, _>("hmac_mandatory")?.into(),
                );
                if admin {
                    obj.insert(
                        "hmac_token".into(),
                        c.try_get::<Option<String>, _>("hmac_token")?.into(),
                    );
                }
            }
        }
        "Channel::FacebookPage" => {
            let c = sqlx::query(
                "SELECT page_id, provider_name, user_access_token
                 FROM channel_facebook_pages WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "page_id".into(),
                    c.try_get::<Option<String>, _>("page_id")?.into(),
                );
                obj.insert(
                    "provider_name".into(),
                    c.try_get::<Option<String>, _>("provider_name")?.into(),
                );
                let tok = c.try_get::<Option<String>, _>("user_access_token")?;
                obj.insert(
                    "reauthorization_required".into(),
                    json!(tok.is_none_or(|s| s.is_empty())),
                );
            }
        }
        "Channel::Instagram" => {
            let c = sqlx::query(
                "SELECT instagram_id, provider_name, auth_type, configuration_id, access_token, expires_at
                 FROM channel_instagram WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "instagram_id".into(),
                    c.try_get::<Option<String>, _>("instagram_id")?.into(),
                );
                obj.insert(
                    "provider_name".into(),
                    c.try_get::<Option<String>, _>("provider_name")?.into(),
                );
                obj.insert(
                    "auth_type".into(),
                    c.try_get::<Option<String>, _>("auth_type")?.into(),
                );
                obj.insert(
                    "configuration_id".into(),
                    c.try_get::<Option<String>, _>("configuration_id")?.into(),
                );
                let tok = c.try_get::<Option<String>, _>("access_token")?;
                let exp = c.try_get::<Option<chrono::NaiveDateTime>, _>("expires_at")?;
                let expired = exp.is_some_and(|e| e < chrono::Utc::now().naive_utc());
                obj.insert(
                    "reauthorization_required".into(),
                    json!(tok.is_none_or(|s| s.is_empty()) || expired),
                );
            }
        }
        "Channel::Tiktok" => {
            let c = sqlx::query(
                "SELECT business_id, provider_name, access_token, expires_at
                 FROM channel_tiktok WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "business_id".into(),
                    c.try_get::<Option<String>, _>("business_id")?.into(),
                );
                obj.insert(
                    "provider_name".into(),
                    c.try_get::<Option<String>, _>("provider_name")?.into(),
                );
                let tok = c.try_get::<Option<String>, _>("access_token")?;
                let exp = c.try_get::<Option<chrono::NaiveDateTime>, _>("expires_at")?;
                let expired = exp.is_some_and(|e| e < chrono::Utc::now().naive_utc());
                obj.insert(
                    "reauthorization_required".into(),
                    json!(tok.is_none_or(|s| s.is_empty()) || expired),
                );
            }
        }
        "Channel::TwitterProfile" => {
            let c = sqlx::query(
                "SELECT profile_id, tweets_enabled
                 FROM channel_twitter_profiles WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "profile_id".into(),
                    c.try_get::<Option<String>, _>("profile_id")?.into(),
                );
                obj.insert(
                    "tweets_enabled".into(),
                    c.try_get::<Option<bool>, _>("tweets_enabled")?.into(),
                );
            }
        }
        "Channel::Whatsapp" => {
            let c = sqlx::query(
                "SELECT phone_number, provider, provider_config, message_templates
                 FROM channel_whatsapp WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?;
            if let Some(c) = c {
                obj.insert(
                    "phone_number".into(),
                    c.try_get::<Option<String>, _>("phone_number")?.into(),
                );
                obj.insert(
                    "provider".into(),
                    c.try_get::<Option<String>, _>("provider")?.into(),
                );
                let tmpl = c
                    .try_get::<Option<Value>, _>("message_templates")?
                    .filter(|v| v.is_array())
                    .unwrap_or_else(|| json!([]));
                obj.insert("message_templates".into(), tmpl);
                let cfg = c.try_get::<Option<Value>, _>("provider_config")?;
                if admin {
                    obj.insert(
                        "provider_config".into(),
                        hide_app_secret(cfg.clone()).into(),
                    );
                }
                let is_embedded = cfg
                    .as_ref()
                    .and_then(|v| v["source"].as_str())
                    .is_some_and(|s| s == "embedded_signup");
                let has_key = cfg
                    .as_ref()
                    .and_then(|v| v["api_key"].as_str())
                    .is_some_and(|s| !s.is_empty());
                obj.insert(
                    "reauthorization_required".into(),
                    json!(is_embedded && !has_key),
                );
            }
        }
        "Channel::Telegram" => {
            let bot_name: Option<String> = sqlx::query_scalar(
                "SELECT bot_name FROM channel_telegram WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?
            .flatten();
            obj.insert("bot_name".into(), bot_name.into());
        }
        "Channel::Line" => {
            let line_channel_id: Option<String> = sqlx::query_scalar(
                "SELECT line_channel_id FROM channel_line WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .fetch_optional(db)
            .await?
            .flatten();
            obj.insert("line_channel_id".into(), line_channel_id.into());
        }
        _ => {}
    }
    Ok(out)
}

async fn inbox_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id::bigint FROM inboxes WHERE account_id::bigint = $1
           AND ($2::bool OR id::bigint IN (SELECT inbox_id::bigint FROM inbox_members WHERE user_id::bigint = $3))
         ORDER BY name",
    )
    .bind(account_id)
    .bind(au.is_admin())
    .bind(user.id)
    .fetch_all(&st.db)
    .await?;
    let mut payload = Vec::with_capacity(ids.len());
    for id in ids {
        payload.push(inbox_json(&st.db, account_id, id, au.is_admin()).await?);
    }
    Ok(Json(json!({ "payload": payload })))
}

async fn inbox_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    can_see_inbox(&st.db, &au, id).await?;
    Ok(Json(
        inbox_json(&st.db, account_id, id, au.is_admin()).await?,
    ))
}

/// DELETE /inboxes/{id}/avatar (inboxes_controller#avatar). Admin only, like Chatwoot check_authorization.
async fn inbox_avatar_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    inbox_in_account(&st.db, account_id, id).await?;
    crate::storage::remove_avatar(&st.db, "Inbox", id).await?;
    Ok(Json(json!({})))
}

// Same row shape as bots.rs CAMPAIGN_SELECT (campaigns.json.jbuilder), kept local so bots.rs stays untouched.
const INBOX_CAMPAIGN_SELECT: &str = "SELECT jsonb_build_object('id',c.display_id,'title',c.title,'description',c.description,'account_id',c.account_id,'inbox',to_jsonb(i) - 'account_id','sender',CASE WHEN u.id IS NULL THEN '{}'::jsonb ELSE jsonb_build_object('id',u.id,'name',u.name,'email',u.email,'account_id',c.account_id) END,'message',c.message,'template_params',c.template_params,'campaign_status',(ARRAY['active','completed','processing'])[c.campaign_status+1],'enabled',c.enabled,'campaign_type',(ARRAY['ongoing','one_off'])[c.campaign_type+1],'trigger_rules',c.trigger_rules,'trigger_only_during_business_hours',c.trigger_only_during_business_hours,'created_at',c.created_at,'updated_at',c.updated_at) || CASE WHEN c.campaign_type=1 THEN jsonb_build_object('scheduled_at',COALESCE(EXTRACT(EPOCH FROM c.scheduled_at)::bigint,0),'started_at',EXTRACT(EPOCH FROM c.started_at)::bigint,'completed_at',EXTRACT(EPOCH FROM c.completed_at)::bigint,'audience',c.audience) ELSE '{}'::jsonb END FROM campaigns c JOIN inboxes i ON i.id=c.inbox_id AND i.account_id=c.account_id LEFT JOIN users u ON u.id=c.sender_id AND EXISTS (SELECT 1 FROM account_users au WHERE au.account_id=c.account_id AND au.user_id=u.id) WHERE c.account_id=$1";

/// GET /inboxes/{id}/campaigns (inboxes_controller#campaigns + campaigns.json.jbuilder). Admin only, as in
/// Chatwoot's InboxPolicy#campaigns. Same row shape as GET /campaigns.
async fn inbox_campaigns(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    inbox_in_account(&st.db, account_id, id).await?;
    let rows: Vec<Value> = sqlx::query_scalar(&format!(
        "{INBOX_CAMPAIGN_SELECT} AND c.inbox_id=$2 ORDER BY c.id"
    ))
    .bind(account_id)
    .bind(id)
    .fetch_all(&st.db)
    .await?;
    Ok(Json(json!(rows)))
}

pub(crate) const CREATE_LIMIT_LOCK_NAMESPACE: i32 = -1;

/// Serializes concurrent inbox creation per account and enforces `accounts.limits.inboxes` (#16902).
pub(crate) async fn lock_and_check_inbox_limit(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
) -> Result<(), ApiError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1::int4, $2::int4)")
        .bind(CREATE_LIMIT_LOCK_NAMESPACE)
        .bind(account_id as i32)
        .execute(&mut **tx)
        .await?;

    let limits: Option<Value> = sqlx::query_scalar("SELECT limits FROM accounts WHERE id = $1")
        .bind(account_id as i32)
        .fetch_optional(&mut **tx)
        .await?
        .flatten();

    if let Some(limit) = limits
        .as_ref()
        .and_then(|v| v.get("inboxes"))
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str()?.trim().parse::<i64>().ok())
        })
        .filter(|&n| n >= 0)
    {
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*)::bigint FROM inboxes WHERE account_id = $1")
                .bind(account_id)
                .fetch_one(&mut **tx)
                .await?;
        if count >= limit {
            return Err(ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "Account inbox limit exceeded".into(),
            ));
        }
    }
    Ok(())
}

async fn inbox_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let name = ostr(&body, "name")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad("Name can't be blank"))?;
    let ch = &body["channel"];
    let b = pick(&body, "inbox");
    let csat_config = match b.get("csat_config").filter(|v| !v.is_null()) {
        Some(raw) => Some(validate_and_normalize_csat_config(raw)?),
        None => None,
    };
    let portal_id: Option<i64> = match b.get("portal_id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let pid = v
                .as_i64()
                .or_else(|| v.as_str()?.parse::<i64>().ok())
                .ok_or_else(|| {
                    ApiError(StatusCode::UNPROCESSABLE_ENTITY, "Portal is invalid".into())
                })?;
            validate_portal_id(&st.db, account_id, pid).await?;
            Some(pid)
        }
    };

    let mut tx = st.db.begin().await?;
    lock_and_check_inbox_limit(&mut tx, account_id).await?;
    let (channel_id, channel_type): (i64, &str) = match ch["type"].as_str() {
        Some("email") => {
            let email = ostr(ch, "email")
                .filter(|s| s.parse::<lettre::Address>().is_ok())
                .ok_or_else(|| ApiError::bad("Email is invalid"))?;
            let domain = std::env::var("MAILER_INBOUND_EMAIL_DOMAIN")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "localhost".into());
            let id: i64 = sqlx::query_scalar("INSERT INTO channel_email (account_id, email, forward_to_email, created_at, updated_at) VALUES ($1, $2, $3, now(), now()) RETURNING id")
                .bind(account_id as i32).bind(email).bind(format!("{}@{}", token(), domain)).fetch_one(&mut *tx).await?;
            update_email_channel(&mut tx, account_id, id, ch).await?;
            (id, "Channel::Email")
        }
        Some("api") => {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO channel_api (account_id, webhook_url, identifier, hmac_token, secret, created_at, updated_at)
                 VALUES ($1::bigint, $2, $3, $4, $5, now(), now()) RETURNING id::bigint",
            )
            .bind(account_id)
            .bind(ostr(ch, "webhook_url"))
            .bind(token())
            .bind(token())
            .bind(crate::ar_encryption::new_secret().1)
            .fetch_one(&mut *tx)
            .await?;
            (id, "Channel::Api")
        }
        Some("web_widget") => {
            let website_url = ostr(ch, "website_url")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ApiError::bad("Website url can't be blank"))?;
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO channel_web_widgets (account_id, website_url, widget_color, welcome_title, welcome_tagline,
                    website_token, hmac_token, reply_time, created_at, updated_at)
                 VALUES ($1::bigint, $2, COALESCE($3::varchar, '#3B7AF5'), $4, $5, $6, $7, 0, now(), now())
                 RETURNING id::bigint",
            )
            .bind(account_id)
            .bind(website_url)
            .bind(ostr(ch, "widget_color"))
            .bind(ostr(ch, "welcome_title"))
            .bind(ostr(ch, "welcome_tagline"))
            .bind(token())
            .bind(token())
            .fetch_one(&mut *tx)
            .await?;
            (id, "Channel::WebWidget")
        }
        Some("telegram") => {
            crate::channels::telegram::create_channel(&mut tx, account_id, ch, &st.frontend_url)
                .await?
        }
        Some("line") => crate::channels::line::create_channel(&mut tx, account_id, ch).await?,
        Some("twilio") | Some("twilio_sms") | Some("voice") => {
            crate::channels::twilio::create_channel(&mut tx, account_id, ch).await?
        }
        Some("sms") => crate::channels::sms::create_channel(&mut tx, account_id, ch).await?,
        _ => return Err(ApiError::bad("Invalid channel type")),
    };

    let inbox_id: i64 = sqlx::query_scalar(
        "INSERT INTO inboxes (channel_id, account_id, name, channel_type, csat_config, portal_id, created_at, updated_at)
         VALUES ($1::bigint, $2::bigint, $3, $4, COALESCE($5::jsonb, '{}'::jsonb), $6::bigint, now(), now()) RETURNING id::bigint",
    )
    .bind(channel_id)
    .bind(account_id)
    .bind(&name)
    .bind(channel_type)
    .bind(&csat_config)
    .bind(portal_id)
    .fetch_one(&mut *tx)
    .await?;

    // Creator becomes a member so agents can see the inbox they just made.
    sqlx::query(
        "INSERT INTO inbox_members (user_id, inbox_id, created_at, updated_at) VALUES ($1::bigint, $2::bigint, now(), now())",
    )
    .bind(user.id)
    .bind(inbox_id)
    .execute(&mut *tx)
    .await?;

    // Default 7-day working hours (Sun/Sat closed, Mon-Fri 09:00-17:00), matching OutOfOffisable.
    for day in 0..7i32 {
        let closed = day == 0 || day == 6;
        let (oh, om, ch_hr, cm) = if closed {
            (None, None, None, None)
        } else {
            (Some(9), Some(0), Some(17), Some(0))
        };
        sqlx::query(
            "INSERT INTO working_hours (inbox_id, account_id, day_of_week, closed_all_day, open_all_day, open_hour, open_minutes, close_hour, close_minutes, created_at, updated_at)
             VALUES ($1, $2, $3, $4, false, $5, $6, $7, $8, now(), now())",
        )
        .bind(inbox_id)
        .bind(account_id)
        .bind(day)
        .bind(closed)
        .bind(oh)
        .bind(om)
        .bind(ch_hr)
        .bind(cm)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    st.hub.invalidate_cache(account_id, "inbox");
    Ok(Json(inbox_json(&st.db, account_id, inbox_id, true).await?))
}

async fn inbox_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    inbox_in_account(&st.db, account_id, id).await?;
    let b = pick(&body, "inbox");
    let ch = &body["channel"];
    let csat_config = match b.get("csat_config").filter(|v| !v.is_null()) {
        Some(raw) => Some(validate_and_normalize_csat_config(raw)?),
        None => None,
    };
    let (set_portal, new_portal_id): (bool, Option<i64>) = match b.get("portal_id") {
        None => (false, None),
        Some(Value::Null) => (true, None),
        Some(v) => {
            let pid = v
                .as_i64()
                .or_else(|| v.as_str()?.parse::<i64>().ok())
                .ok_or_else(|| {
                    ApiError(StatusCode::UNPROCESSABLE_ENTITY, "Portal is invalid".into())
                })?;
            let current_portal_id: Option<i64> = sqlx::query_scalar(
                "SELECT portal_id::bigint FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(id)
            .bind(account_id)
            .fetch_one(&st.db)
            .await?;
            if current_portal_id != Some(pid) {
                validate_portal_id(&st.db, account_id, pid).await?;
            }
            (true, Some(pid))
        }
    };

    // Run email connection check before starting DB transaction so failures leave inbox/channel untouched (#16913).
    if ch.is_object() {
        let ct: Option<String> = sqlx::query_scalar(
            "SELECT channel_type FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2",
        )
        .bind(id)
        .bind(account_id)
        .fetch_optional(&st.db)
        .await?
        .flatten();
        if ct.as_deref() == Some("Channel::Email") {
            validate_email_channel_before_update(ch).await?;
        }
    }

    let mut tx = st.db.begin().await?;
    sqlx::query(
        "UPDATE inboxes SET
            name = COALESCE($3, name),
            enable_auto_assignment = COALESCE($4, enable_auto_assignment),
            greeting_enabled = COALESCE($5, greeting_enabled),
            greeting_message = COALESCE($6, greeting_message),
            working_hours_enabled = COALESCE($7, working_hours_enabled),
            out_of_office_message = COALESCE($8, out_of_office_message),
            timezone = COALESCE($9, timezone),
            enable_email_collect = COALESCE($10, enable_email_collect),
            csat_survey_enabled = COALESCE($11, csat_survey_enabled),
            allow_messages_after_resolved = COALESCE($12, allow_messages_after_resolved),
            lock_to_single_conversation = COALESCE($13, lock_to_single_conversation),
            business_name = COALESCE($14, business_name),
            csat_config = COALESCE($15::jsonb, csat_config),
            portal_id = CASE WHEN $16 THEN $17::bigint ELSE portal_id END,
            updated_at = now()
         WHERE id::bigint = $1 AND account_id::bigint = $2",
    )
    .bind(id)
    .bind(account_id)
    .bind(ostr(b, "name").filter(|s| !s.trim().is_empty()))
    .bind(obool(b, "enable_auto_assignment"))
    .bind(obool(b, "greeting_enabled"))
    .bind(ostr(b, "greeting_message"))
    .bind(obool(b, "working_hours_enabled"))
    .bind(ostr(b, "out_of_office_message"))
    .bind(ostr(b, "timezone"))
    .bind(obool(b, "enable_email_collect"))
    .bind(obool(b, "csat_survey_enabled"))
    .bind(obool(b, "allow_messages_after_resolved"))
    .bind(obool(b, "lock_to_single_conversation"))
    .bind(ostr(b, "business_name"))
    .bind(&csat_config)
    .bind(set_portal)
    .bind(new_portal_id)
    .execute(&mut *tx)
    .await?;

    if ch.is_object() {
        let row: Option<(i64, Option<String>)> = sqlx::query_as(
            "SELECT channel_id::bigint, channel_type FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2",
        )
        .bind(id)
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((channel_id, Some(ct))) = row {
            match ct.as_str() {
                "Channel::Email" => {
                    update_email_channel(&mut tx, account_id, channel_id, ch).await?
                }
                "Channel::Api" => {
                    sqlx::query(
                        "UPDATE channel_api SET webhook_url = COALESCE($3, webhook_url),
                            hmac_mandatory = COALESCE($4, hmac_mandatory), updated_at = now()
                         WHERE id::bigint = $1 AND account_id::bigint = $2",
                    )
                    .bind(channel_id)
                    .bind(account_id)
                    .bind(ostr(ch, "webhook_url"))
                    .bind(obool(ch, "hmac_mandatory"))
                    .execute(&mut *tx)
                    .await?;
                }
                "Channel::WebWidget" => {
                    let flags: Option<i64> = ch["selected_feature_flags"]
                        .is_array()
                        .then(|| names_to_flags(&ch["selected_feature_flags"]));
                    let reply: Option<i64> = reply_time_to_int(&ch["reply_time"]);
                    let pre_chat: Option<Value> = ch
                        .get("pre_chat_form_options")
                        .filter(|v| v.is_object())
                        .cloned();
                    sqlx::query(
                        "UPDATE channel_web_widgets SET
                            website_url = COALESCE($3, website_url),
                            widget_color = COALESCE($4, widget_color),
                            welcome_title = COALESCE($5, welcome_title),
                            welcome_tagline = COALESCE($6, welcome_tagline),
                            reply_time = COALESCE($7::bigint, reply_time),
                            pre_chat_form_enabled = COALESCE($8, pre_chat_form_enabled),
                            pre_chat_form_options = COALESCE($9::jsonb, pre_chat_form_options),
                            continuity_via_email = COALESCE($10, continuity_via_email),
                            feature_flags = COALESCE($11::bigint, feature_flags),
                            updated_at = now()
                         WHERE id::bigint = $1 AND account_id::bigint = $2",
                    )
                    .bind(channel_id)
                    .bind(account_id)
                    .bind(ostr(ch, "website_url"))
                    .bind(ostr(ch, "widget_color"))
                    .bind(ostr(ch, "welcome_title"))
                    .bind(ostr(ch, "welcome_tagline"))
                    .bind(reply)
                    .bind(obool(ch, "pre_chat_form_enabled"))
                    .bind(pre_chat)
                    .bind(obool(ch, "continuity_via_email"))
                    .bind(flags)
                    .execute(&mut *tx)
                    .await?;
                }
                "Channel::Whatsapp" => {
                    if let Some(patch_cfg) = ch.get("provider_config").and_then(Value::as_object) {
                        let existing: Option<Value> = sqlx::query_scalar(
                            "SELECT provider_config FROM channel_whatsapp WHERE id::bigint = $1 AND account_id::bigint = $2",
                        )
                        .bind(channel_id)
                        .bind(account_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                        if let Some(mut cfg) = existing
                            && let Some(obj) = cfg.as_object_mut()
                        {
                            let creds_changed = ["api_key", "business_account_id"]
                                .iter()
                                .any(|k| patch_cfg.get(*k).is_some_and(|v| obj.get(*k) != Some(v)));
                            for (k, v) in patch_cfg {
                                if k != "app_secret_configured" {
                                    obj.insert(k.clone(), v.clone());
                                }
                            }
                            if creds_changed {
                                obj.remove("messaging_account_id");
                            }
                            sqlx::query(
                                "UPDATE channel_whatsapp SET provider_config = $3, updated_at = now()
                                 WHERE id::bigint = $1 AND account_id::bigint = $2",
                            )
                            .bind(channel_id)
                            .bind(account_id)
                            .bind(&cfg)
                            .execute(&mut *tx)
                            .await?;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if let Some(hours) = body["working_hours"].as_array() {
        for wh in hours {
            let Some(dow) = wh["day_of_week"].as_i64() else {
                continue;
            };
            let closed = wh["closed_all_day"].as_bool().unwrap_or(false);
            let open_all = wh["open_all_day"].as_bool().unwrap_or(false);
            let oh = wh["open_hour"].as_i64().map(|v| v as i32);
            let om = wh["open_minutes"].as_i64().map(|v| v as i32);
            let ch_hr = wh["close_hour"].as_i64().map(|v| v as i32);
            let cm = wh["close_minutes"].as_i64().map(|v| v as i32);
            let updated = sqlx::query(
                "UPDATE working_hours
                 SET closed_all_day = $3, open_all_day = $4, open_hour = $5, open_minutes = $6,
                     close_hour = $7, close_minutes = $8, updated_at = now()
                 WHERE inbox_id = $1 AND day_of_week = $2 AND account_id = $9",
            )
            .bind(id)
            .bind(dow as i32)
            .bind(closed)
            .bind(open_all)
            .bind(oh)
            .bind(om)
            .bind(ch_hr)
            .bind(cm)
            .bind(account_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if updated == 0 {
                sqlx::query(
                    "INSERT INTO working_hours (inbox_id, account_id, day_of_week, closed_all_day, open_all_day, open_hour, open_minutes, close_hour, close_minutes, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, now(), now())",
                )
                .bind(id)
                .bind(account_id)
                .bind(dow as i32)
                .bind(closed)
                .bind(open_all)
                .bind(oh)
                .bind(om)
                .bind(ch_hr)
                .bind(cm)
                .execute(&mut *tx)
                .await?;
            }
        }
    }

    if body.get("branded_email_layout").is_some() {
        let layout_val = match &body["branded_email_layout"] {
            Value::Null => None,
            Value::String(s) if s == "null" || s.trim().is_empty() => None,
            Value::String(s) => Some(s.clone()),
            _ => {
                return Err(ApiError::bad(
                    "branded_email_layout must be a string or null",
                ));
            }
        };
        if let Some(ref html) = layout_val {
            if !html.contains("content_for_layout") {
                return Err(ApiError::bad("Body must include {{ content_for_layout }}"));
            }
            let existing: Option<i64> = sqlx::query_scalar(
                "SELECT id FROM email_templates WHERE inbox_id = $1 AND account_id = $2 AND name = 'base' AND template_type = 0 AND locale = 0",
            )
            .bind(id as i32)
            .bind(account_id as i32)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(eid) = existing {
                sqlx::query(
                    "UPDATE email_templates SET body = $2, updated_at = now() WHERE id = $1 AND account_id = $3",
                )
                .bind(eid)
                .bind(html)
                .bind(account_id as i32)
                .execute(&mut *tx)
                .await?;
            } else {
                sqlx::query(
                    "INSERT INTO email_templates (account_id, inbox_id, name, body, template_type, locale, created_at, updated_at)
                     VALUES ($1, $2, 'base', $3, 0, 0, now(), now())",
                )
                .bind(account_id as i32)
                .bind(id as i32)
                .bind(html)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            sqlx::query(
                "DELETE FROM email_templates WHERE inbox_id = $1 AND account_id = $2 AND name = 'base' AND template_type = 0 AND locale = 0",
            )
            .bind(id as i32)
            .bind(account_id as i32)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;

    st.hub.invalidate_cache(account_id, "inbox");
    Ok(Json(inbox_json(&st.db, account_id, id, true).await?))
}

async fn inbox_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    inbox_in_account(&st.db, account_id, id).await?;

    // Guard: refuse rather than silently destroy conversation history.
    let has_conv: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE inbox_id::bigint = $1 AND account_id::bigint = $2)",
    )
    .bind(id)
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    if has_conv {
        return Err(ApiError::bad("Inbox has conversations; delete them first"));
    }

    let mut tx = st.db.begin().await?;
    let (channel_id, channel_type): (i64, Option<String>) = sqlx::query_as(
        "SELECT channel_id::bigint, channel_type FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2",
    )
    .bind(id)
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM contact_identity_signing_keys WHERE inbox_id::bigint = $1 AND account_id::bigint = $2")
        .bind(id)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM contact_inboxes WHERE inbox_id::bigint = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM inbox_members WHERE inbox_id::bigint = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "DELETE FROM working_hours WHERE inbox_id::bigint = $1 AND account_id::bigint = $2",
    )
    .bind(id)
    .bind(account_id)
    .execute(&mut *tx)
    .await?;
    match channel_type.as_deref() {
        Some("Channel::Api") => {
            sqlx::query(
                "DELETE FROM channel_api WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        }
        Some("Channel::WebWidget") => {
            sqlx::query(
                "DELETE FROM channel_web_widgets WHERE id::bigint = $1 AND account_id::bigint = $2",
            )
            .bind(channel_id)
            .bind(account_id)
            .execute(&mut *tx)
            .await?;
        }
        _ => {}
    }
    sqlx::query("DELETE FROM inboxes WHERE id::bigint = $1 AND account_id::bigint = $2")
        .bind(id)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    st.hub.invalidate_cache(account_id, "inbox");
    Ok(Json(json!({ "message": "Inbox deleted successfully" })))
}

async fn inbox_assignable(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    can_see_inbox(&st.db, &au, id).await?;
    let agents = assignable(&st.db, account_id, &[id]).await?;
    Ok(Json(json!({ "payload": agents })))
}

async fn assignable_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    RawQuery(raw): RawQuery,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    let ids = parse_inbox_ids(raw);
    for id in &ids {
        can_see_inbox(&st.db, &au, *id).await?;
    }
    let agents = assignable(&st.db, account_id, &ids).await?;
    Ok(Json(json!({ "payload": agents })))
}

// ---------- inbox members ----------

async fn members_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, inbox_id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    can_see_inbox(&st.db, &au, inbox_id).await?;
    let ids = member_ids(&st.db, inbox_id).await?;
    Ok(Json(
        json!({ "payload": agents_for(&st.db, account_id, Some(ids)).await? }),
    ))
}

/// POST/PATCH /inbox_members {inbox_id, user_ids}: replace the member set.
async fn members_replace(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let inbox_id = body["inbox_id"]
        .as_i64()
        .ok_or_else(|| ApiError::bad("Invalid inbox"))?;
    inbox_in_account(&st.db, account_id, inbox_id).await?;
    let ids = user_ids_of(&body, "user_ids")?;
    check_users(&st.db, account_id, &ids).await?;

    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM inbox_members WHERE inbox_id::bigint = $1 AND NOT (user_id::bigint = ANY($2::bigint[]))")
        .bind(inbox_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    for uid in &ids {
        sqlx::query(
            "INSERT INTO inbox_members (user_id, inbox_id, created_at, updated_at)
             VALUES ($1::bigint, $2::bigint, now(), now()) ON CONFLICT DO NOTHING",
        )
        .bind(uid)
        .bind(inbox_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    st.hub.invalidate_cache(account_id, "inbox");

    let agents = agents_for(
        &st.db,
        account_id,
        Some(member_ids(&st.db, inbox_id).await?),
    )
    .await?;
    Ok(Json(json!({ "payload": agents })))
}

/// DELETE /inbox_members and /inbox_members/destroy {inbox_id, user_ids}.
async fn members_remove(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let inbox_id = body["inbox_id"]
        .as_i64()
        .ok_or_else(|| ApiError::bad("Invalid inbox"))?;
    inbox_in_account(&st.db, account_id, inbox_id).await?;
    let ids = user_ids_of(&body, "user_ids")?;

    sqlx::query("DELETE FROM inbox_members WHERE inbox_id::bigint = $1 AND user_id::bigint = ANY($2::bigint[])")
        .bind(inbox_id)
        .bind(&ids)
        .execute(&st.db)
        .await?;
    st.hub.invalidate_cache(account_id, "inbox");

    let agents = agents_for(
        &st.db,
        account_id,
        Some(member_ids(&st.db, inbox_id).await?),
    )
    .await?;
    Ok(Json(json!({ "payload": agents })))
}

// ---------- agents ----------

async fn agents_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    Ok(Json(json!(agents_for(&st.db, account_id, None).await?)))
}

async fn agent_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let b = pick(&body, "agent");
    let email = ostr(b, "email").unwrap_or_default().trim().to_lowercase();
    if !email.contains('@') {
        return Err(ApiError::bad("Email is invalid"));
    }
    let name = ostr(b, "name")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| email.split('@').next().unwrap_or("agent").to_string());
    let role: i64 = if b["role"].as_str() == Some("administrator") {
        1
    } else {
        0
    };

    let mut tx = st.db.begin().await?;
    let custom_role = find_agent_custom_role(&mut tx, account_id, &b["custom_role_id"]).await?;
    validate_saml_invitation(&mut tx, account_id, user.id, &email).await?;
    let (uid, invite_tok) = find_or_create_user(&mut tx, &email, &name).await?;
    if account_user_exists(&mut tx, account_id, uid).await? {
        return Err(ApiError::bad("Agent already exists in this account"));
    }
    insert_account_user(&mut tx, account_id, uid, role, custom_role.flatten()).await?;
    tx.commit().await?;
    if let Some(tok) = invite_tok {
        spawn_agent_invite(&st.frontend_url, email, tok);
    }

    let agent = agents_for(&st.db, account_id, Some(vec![uid]))
        .await?
        .pop()
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(agent))
}

/// Mirrors AgentsController#bulk_create (onboarding): one account_user per new email, existing users
/// reused, emails already in the account skipped, then clears the onboarding_step custom attribute.
async fn agents_bulk_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let emails: Vec<String> = body["emails"]
        .as_array()
        .ok_or_else(|| ApiError::bad("emails must be an array"))?
        .iter()
        .filter_map(|e| e.as_str())
        .map(|e| e.trim().to_lowercase())
        .collect();

    let mut tx = st.db.begin().await?;
    // serialise per account, like Current.account.with_lock; dropping tx on error rolls everything back
    sqlx::query("SELECT id FROM accounts WHERE id::bigint = $1 FOR UPDATE")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    let current: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM account_users WHERE account_id::bigint = $1")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
    if emails.len() as i64 > AGENT_LIMIT - current {
        return Err(ApiError(
            StatusCode::PAYMENT_REQUIRED,
            AGENT_LIMIT_MESSAGE.into(),
        ));
    }
    let mut invites = Vec::new();
    for email in emails.iter().filter(|e| e.contains('@')) {
        validate_saml_invitation(&mut tx, account_id, user.id, email).await?;
        let name = email.split('@').next().unwrap_or("agent");
        let (uid, invite_tok) = find_or_create_user(&mut tx, email, name).await?;
        if !account_user_exists(&mut tx, account_id, uid).await? {
            insert_account_user(&mut tx, account_id, uid, 0, None).await?;
        }
        if let Some(tok) = invite_tok {
            invites.push((email.clone(), tok));
        }
    }
    sqlx::query("UPDATE accounts SET custom_attributes = custom_attributes - 'onboarding_step', updated_at = now() WHERE id::bigint = $1")
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for (email, tok) in invites {
        spawn_agent_invite(&st.frontend_url, email, tok);
    }
    Ok(Json(json!({})))
}

/// Mirrors ChatwootApp.max_limit (agents) and AgentBuilder::LimitExceededError. Self-hosted has no license gate.
const AGENT_LIMIT: i64 = 100_000;
const AGENT_LIMIT_MESSAGE: &str = "Account limit exceeded. Please purchase more licenses";

fn spawn_agent_invite(frontend_url: &str, email: String, token: String) {
    let link = format!(
        "{}/app/auth/password/edit?reset_password_token={token}",
        frontend_url.trim_end_matches('/')
    );
    tokio::spawn(async move {
        if let Err(e) = crate::mailer::invite(&email, &link).await {
            tracing::warn!(to = email, error = %e, "agent invite email failed");
        }
    });
}

/// Blocks inviting a multi-account SAML user (or inviting into a SAML account) unless the target account
/// uses SAML, the inviter administers every existing account of that user, and all IdP settings match (#16880).
async fn validate_saml_invitation(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    inviter_id: i64,
    email: &str,
) -> Result<(), ApiError> {
    let existing: Option<(i64, String)> = sqlx::query_as(
        "SELECT id::bigint, COALESCE(provider, 'email') FROM users WHERE lower(email) = $1 LIMIT 1",
    )
    .bind(email)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((uid, provider)) = existing else {
        return Ok(());
    };
    let target_saml: Option<(Option<String>, String, String)> = sqlx::query_as(
        "SELECT idp_entity_id, sso_url, certificate
         FROM account_saml_settings
         WHERE account_id = $1 AND COALESCE(sso_url, '') <> '' AND COALESCE(certificate, '') <> ''
         LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&mut **tx)
    .await?;
    if target_saml.is_none() && provider != "saml" {
        return Ok(());
    }
    let other_accounts: Vec<i64> = sqlx::query_scalar(
        "SELECT account_id::bigint FROM account_users WHERE user_id = $1 AND account_id <> $2",
    )
    .bind(uid)
    .bind(account_id)
    .fetch_all(&mut **tx)
    .await?;
    if other_accounts.is_empty() {
        return Ok(());
    }
    let Some((t_idp, t_sso, t_cert)) = target_saml else {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Users signing in with SAML for another account cannot be added to a non-SAML account"
                .into(),
        ));
    };
    let admin_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT account_id) FROM account_users
         WHERE user_id = $1 AND role = 1 AND account_id = ANY($2)",
    )
    .bind(inviter_id)
    .bind(&other_accounts)
    .fetch_one(&mut **tx)
    .await?;
    if admin_count as usize != other_accounts.len() {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Multi-account SAML invitations require administrator access in all user accounts"
                .into(),
        ));
    }
    let matching_saml_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(DISTINCT account_id) FROM account_saml_settings
         WHERE account_id = ANY($1)
           AND sso_url = $2 AND certificate = $3 AND idp_entity_id IS NOT DISTINCT FROM $4",
    )
    .bind(&other_accounts)
    .bind(&t_sso)
    .bind(&t_cert)
    .bind(&t_idp)
    .fetch_one(&mut **tx)
    .await?;
    if matching_saml_count as usize != other_accounts.len() {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "SAML identity provider must match all existing accounts for this user".into(),
        ));
    }
    Ok(())
}

async fn find_or_create_user(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    email: &str,
    name: &str,
) -> Result<(i64, Option<String>), ApiError> {
    let existing: Option<i64> =
        sqlx::query_scalar("SELECT id::bigint FROM users WHERE lower(email) = $1 LIMIT 1")
            .bind(email)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(u) = existing {
        return Ok((u, None));
    }
    let hash = hash_pw(token()).await?;
    let reset_raw = crate::auth::random_token(24);
    let reset_hash = crate::auth::reset_digest(&reset_raw);
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (provider, uid, encrypted_password, name, email, confirmed_at, pubsub_token,
            reset_password_token, reset_password_sent_at, created_at, updated_at, tokens)
         VALUES ('email', $1, $2, $3, $1, now(), $4, $5, now(), now(), now(), '{}') RETURNING id::bigint",
    )
    .bind(email)
    .bind(hash)
    .bind(name)
    .bind(token())
    .bind(reset_hash)
    .fetch_one(&mut **tx)
    .await?;
    Ok((id, Some(reset_raw)))
}

async fn account_user_exists(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    uid: i64,
) -> Result<bool, ApiError> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM account_users WHERE account_id::bigint = $1 AND user_id::bigint = $2",
    )
    .bind(account_id)
    .bind(uid)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}

async fn insert_account_user(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    uid: i64,
    role: i64,
    custom_role_id: Option<i64>,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO account_users (account_id, user_id, role, custom_role_id, created_at, updated_at)
         VALUES ($1::bigint, $2::bigint, $3::bigint, $4, now(), now())",
    )
    .bind(account_id)
    .bind(uid)
    .bind(role)
    .bind(custom_role_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// `None` preserves a stale role on downgrade. A blank value clears it even then.
async fn find_agent_custom_role(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    value: &Value,
) -> Result<Option<Option<i64>>, ApiError> {
    if value.is_null() || value.as_str().is_some_and(|s| s.trim().is_empty()) {
        return Ok(Some(None));
    }
    let (flags, flags_ext): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(feature_flags, 0), COALESCE(feature_flags_ext_1, 0) FROM accounts WHERE id = $1",
    )
    .bind(account_id)
    .fetch_one(&mut **tx)
    .await?;
    if !auth::enabled_features(flags, flags_ext).contains_key("custom_roles") {
        return Ok(None);
    }
    let id = value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .ok_or_else(ApiError::not_found)?;
    let role = sqlx::query_scalar(
        "SELECT id FROM custom_roles WHERE account_id = $1 AND id = $2 FOR SHARE",
    )
    .bind(account_id)
    .bind(id)
    .fetch_one(&mut **tx)
    .await?;
    Ok(Some(Some(role)))
}

/// A user's name is shared by every account they belong to (Chatwoot CW-6818). An admin may rename an agent
/// only when the agent belongs to no other account; a request that keeps the current name is never blocked.
fn shared_agent_rename_blocked(
    current_name: &str,
    requested: Option<&str>,
    other_memberships: i64,
) -> bool {
    matches!(requested, Some(name) if name != current_name) && other_memberships > 0
}

const SHARED_AGENT_RENAME_MSG: &str =
    "This agent belongs to multiple accounts. Their name can only be changed from their profile.";

async fn agent_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let b = pick(&body, "agent");
    let mut tx = st.db.begin().await?;
    let custom_role = find_agent_custom_role(&mut tx, account_id, &b["custom_role_id"]).await?;

    // Checked before any write so a rejected rename leaves the availability and role untouched.
    let requested_name = ostr(b, "name").filter(|s| !s.trim().is_empty());
    if let Some(requested) = requested_name.as_deref() {
        let row = sqlx::query(
            "SELECT u.name AS name,
                (SELECT count(*) FROM account_users o
                  WHERE o.user_id::bigint = u.id::bigint AND o.account_id::bigint <> $1)::bigint AS others
             FROM users u JOIN account_users au ON au.user_id = u.id
             WHERE au.account_id::bigint = $1 AND u.id::bigint = $2",
        )
        .bind(account_id)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(ApiError::not_found)?;
        let current: String = row.try_get("name")?;
        let others: i64 = row.try_get("others")?;
        if shared_agent_rename_blocked(&current, Some(requested), others) {
            return Err(ApiError::bad(SHARED_AGENT_RENAME_MSG));
        }
    }

    let avail: Option<i32> = match ostr(b, "availability").as_deref() {
        None => None,
        Some("online") => Some(0),
        Some("offline") => Some(1),
        Some("busy") => Some(2),
        Some(_) => return Err(ApiError::bad("Invalid availability")),
    };
    let role: Option<i64> = match ostr(b, "role").as_deref() {
        None => None,
        Some("administrator") => Some(1),
        Some("agent") => Some(0),
        Some(_) => return Err(ApiError::bad("Invalid role")),
    };

    let n = sqlx::query(
        "UPDATE account_users SET
            role = COALESCE($3::bigint, role),
            availability = COALESCE($4::int, availability),
            auto_offline = COALESCE($5, auto_offline),
            custom_role_id = CASE WHEN $6 THEN $7 ELSE custom_role_id END,
            updated_at = now()
         WHERE account_id::bigint = $1 AND user_id::bigint = $2",
    )
    .bind(account_id)
    .bind(id)
    .bind(role)
    .bind(avail)
    .bind(obool(b, "auto_offline"))
    .bind(custom_role.is_some())
    .bind(custom_role.flatten())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found());
    }
    if let Some(name) = requested_name {
        sqlx::query("UPDATE users SET name = $2, updated_at = now() WHERE id::bigint = $1")
            .bind(id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;

    if role.is_some() {
        st.hub.invalidate_cache(account_id, "inbox");
    }
    let agent = agents_for(&st.db, account_id, Some(vec![id]))
        .await?
        .pop()
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(agent))
}

/// Removes the account_user and cleans up account-scoped associations.
async fn agent_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    if id == user.id {
        return Err(ApiError::bad("You cannot remove yourself from the account"));
    }
    let mut tx = st.db.begin().await?;
    let n = sqlx::query(
        "DELETE FROM account_users WHERE account_id::bigint = $1 AND user_id::bigint = $2",
    )
    .bind(account_id)
    .bind(id)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found());
    }
    sqlx::query(
        "DELETE FROM inbox_members im USING inboxes i
         WHERE im.inbox_id = i.id AND i.account_id::bigint = $1 AND im.user_id::bigint = $2",
    )
    .bind(account_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM team_members tm USING teams t
         WHERE tm.team_id = t.id AND t.account_id::bigint = $1 AND tm.user_id::bigint = $2",
    )
    .bind(account_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "DELETE FROM conversation_participants cp USING conversations c
         WHERE cp.conversation_id = c.id AND c.account_id::bigint = $1 AND cp.user_id::bigint = $2",
    )
    .bind(account_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    crate::settings::remove_personal_canned_responses(&mut tx, account_id, id).await?;
    sqlx::query(
        "UPDATE conversations SET assignee_id = NULL, updated_at = now()
         WHERE account_id::bigint = $1 AND assignee_id::bigint = $2",
    )
    .bind(account_id)
    .bind(id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    st.hub.invalidate_cache(account_id, "inbox");
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(json!({})))
}

// ---------- teams ----------

async fn teams_json(
    db: &Db,
    account_id: i64,
    user_id: i64,
    team_id: Option<i64>,
) -> Result<Vec<Value>, ApiError> {
    let rows = sqlx::query(
        "SELECT t.id::bigint AS id, t.name, t.description, t.allow_auto_assign, t.icon, t.icon_color,
                t.account_id::bigint AS account_id,
                EXISTS(SELECT 1 FROM team_members tm WHERE tm.team_id = t.id AND tm.user_id::bigint = $3::bigint) AS is_member
         FROM teams t
         WHERE t.account_id::bigint = $1::bigint AND ($2::bigint IS NULL OR t.id = $2::bigint)
         ORDER BY t.name",
    )
    .bind(account_id)
    .bind(team_id)
    .bind(user_id)
    .fetch_all(db)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(json!({
            "id": r.try_get::<i64, _>("id")?,
            "name": r.try_get::<String, _>("name")?,
            "description": r.try_get::<Option<String>, _>("description")?,
            "allow_auto_assign": r.try_get::<Option<bool>, _>("allow_auto_assign")?,
            "icon": r.try_get::<Option<String>, _>("icon")?,
            "icon_color": r.try_get::<Option<String>, _>("icon_color")?,
            "account_id": r.try_get::<i64, _>("account_id")?,
            "is_member": r.try_get::<bool, _>("is_member")?,
        }));
    }
    Ok(out)
}

async fn team_exists(db: &Db, account_id: i64, team_id: i64) -> Result<(), ApiError> {
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM teams WHERE id::bigint = $1 AND account_id::bigint = $2)",
    )
    .bind(team_id)
    .bind(account_id)
    .fetch_one(db)
    .await?;
    if ok {
        Ok(())
    } else {
        Err(ApiError::not_found())
    }
}

async fn teams_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    Ok(Json(json!(
        teams_json(&st.db, account_id, user.id, None).await?
    )))
}

async fn team_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    let t = teams_json(&st.db, account_id, user.id, Some(id))
        .await?
        .pop()
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(t))
}

async fn team_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    let b = pick(&body, "team");
    let name = ostr(b, "name")
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad("Name can't be blank"))?;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO teams (name, description, allow_auto_assign, icon, icon_color, account_id, created_at, updated_at)
         VALUES ($1, $2, COALESCE($3::bool, true), COALESCE($4::varchar, ''), COALESCE($5::varchar, ''), $6::bigint, now(), now())
         RETURNING id::bigint",
    )
    .bind(name)
    .bind(ostr(b, "description"))
    .bind(obool(b, "allow_auto_assign"))
    .bind(ostr(b, "icon"))
    .bind(ostr(b, "icon_color"))
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(
        teams_json(&st.db, account_id, user.id, Some(id))
            .await?
            .pop()
            .ok_or_else(ApiError::not_found)?,
    ))
}

async fn team_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    team_exists(&st.db, account_id, id).await?;
    let b = pick(&body, "team");
    sqlx::query(
        "UPDATE teams SET name = COALESCE($3, name), description = COALESCE($4, description),
            allow_auto_assign = COALESCE($5, allow_auto_assign), icon = COALESCE($6, icon),
            icon_color = COALESCE($7, icon_color), updated_at = now()
         WHERE id::bigint = $1 AND account_id::bigint = $2",
    )
    .bind(id)
    .bind(account_id)
    .bind(ostr(b, "name").filter(|s| !s.trim().is_empty()))
    .bind(ostr(b, "description"))
    .bind(obool(b, "allow_auto_assign"))
    .bind(ostr(b, "icon"))
    .bind(ostr(b, "icon_color"))
    .execute(&st.db)
    .await?;
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(
        teams_json(&st.db, account_id, user.id, Some(id))
            .await?
            .pop()
            .ok_or_else(ApiError::not_found)?,
    ))
}

async fn team_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    team_exists(&st.db, account_id, id).await?;

    // Guard: do not orphan or rewrite conversation assignments silently.
    let has_conv: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM conversations WHERE team_id::bigint = $1 AND account_id::bigint = $2)",
    )
    .bind(id)
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    if has_conv {
        return Err(ApiError::bad("Team has conversations; reassign them first"));
    }

    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM team_members WHERE team_id::bigint = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM teams WHERE id::bigint = $1 AND account_id::bigint = $2")
        .bind(id)
        .bind(account_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(json!({})))
}

async fn team_member_list(db: &Db, account_id: i64, team_id: i64) -> Result<Value, ApiError> {
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT user_id::bigint FROM team_members WHERE team_id::bigint = $1")
            .bind(team_id)
            .fetch_all(db)
            .await?;
    Ok(json!(agents_for(db, account_id, Some(ids)).await?))
}

async fn team_members_index(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
) -> ApiResult {
    require_account(&st.db, &user, account_id).await?;
    team_exists(&st.db, account_id, id).await?;
    Ok(Json(team_member_list(&st.db, account_id, id).await?))
}

async fn team_members_add(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    team_exists(&st.db, account_id, id).await?;
    let ids = user_ids_of(&body, "user_ids")?;
    check_users(&st.db, account_id, &ids).await?;
    for uid in &ids {
        sqlx::query(
            "INSERT INTO team_members (team_id, user_id, created_at, updated_at)
             VALUES ($1::bigint, $2::bigint, now(), now()) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(uid)
        .execute(&st.db)
        .await?;
    }
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(team_member_list(&st.db, account_id, id).await?))
}

async fn team_members_replace(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    team_exists(&st.db, account_id, id).await?;
    let ids = user_ids_of(&body, "user_ids")?;
    check_users(&st.db, account_id, &ids).await?;
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM team_members WHERE team_id::bigint = $1 AND NOT (user_id::bigint = ANY($2::bigint[]))")
        .bind(id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    for uid in &ids {
        sqlx::query(
            "INSERT INTO team_members (team_id, user_id, created_at, updated_at)
             VALUES ($1::bigint, $2::bigint, now(), now()) ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(uid)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(team_member_list(&st.db, account_id, id).await?))
}

async fn team_members_remove(
    State(st): State<AppState>,
    user: CurrentUser,
    Path((account_id, id)): Path<(i64, i64)>,
    Json(body): Json<Value>,
) -> ApiResult {
    let au = require_account(&st.db, &user, account_id).await?;
    au.require_admin()?;
    team_exists(&st.db, account_id, id).await?;
    let ids = user_ids_of(&body, "user_ids")?;
    sqlx::query("DELETE FROM team_members WHERE team_id::bigint = $1 AND user_id::bigint = ANY($2::bigint[])")
        .bind(id)
        .bind(&ids)
        .execute(&st.db)
        .await?;
    st.hub.invalidate_cache(account_id, "team");
    Ok(Json(team_member_list(&st.db, account_id, id).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_agent_rename_rules() {
        // Renaming an agent who belongs to another account is rejected.
        assert!(shared_agent_rename_blocked("Ana", Some("Bima"), 1));
        // Keeping the current name is never blocked, even for shared agents.
        assert!(!shared_agent_rename_blocked("Ana", Some("Ana"), 2));
        // Single-account agents can be renamed, and a request without a name is not a rename.
        assert!(!shared_agent_rename_blocked("Ana", Some("Bima"), 0));
        assert!(!shared_agent_rename_blocked("Ana", None, 3));
    }

    #[test]
    fn csat_config_validation() {
        assert!(validate_and_normalize_csat_config(&json!({})).is_ok());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": null})).is_ok());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": 1})).is_ok());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": 30})).is_ok());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": 0})).is_err());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": -1})).is_err());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": 1.5})).is_err());
        assert!(validate_and_normalize_csat_config(&json!({"response_window_days": "7"})).is_err());
    }

    #[test]
    fn csat_expiry_boundary() {
        let created = 1_700_000_000;
        let window = 7;
        assert!(!csat_survey_expired(
            9,
            created,
            created + window * 86_400 - 1,
            window
        ));
        assert!(csat_survey_expired(
            9,
            created,
            created + window * 86_400,
            window
        ));
        assert!(!csat_survey_expired(
            0,
            created,
            created + 30 * 86_400,
            window
        ));
    }

    #[test]
    fn smtp_plain_mode_disables_starttls_when_both_flags_false() {
        assert_eq!(smtp_tls_mode(true, false), SmtpTlsMode::Tls);
        assert_eq!(smtp_tls_mode(true, true), SmtpTlsMode::Tls);
        assert_eq!(smtp_tls_mode(false, true), SmtpTlsMode::StartTls);
        assert_eq!(smtp_tls_mode(false, false), SmtpTlsMode::Plain);
    }
}
