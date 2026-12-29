//! Shopify integration: OAuth auth/callback, orders lookup, disconnect, and webhooks.
//! Mirrors chatwoot/app/controllers/api/v1/accounts/integrations/shopify_controller.rb,
//! chatwoot/app/controllers/shopify/callbacks_controller.rb,
//! chatwoot/app/controllers/webhooks/shopify_controller.rb,
//! chatwoot/app/helpers/shopify/integration_helper.rb, and
//! chatwoot/app/services/shopify/{callback_service,shop_domain,uninstallation_service}.rb.

use crate::tenant::Db;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{delete, get, post},
};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD as B64_STD, URL_SAFE_NO_PAD as B64_URL},
};
use chrono::SecondsFormat;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2_compat::Sha256;

use crate::{
    ar_encryption,
    common::{ApiError, AppState, CurrentUser, require_account},
};

const REQUIRED_SCOPES: &str = "read_customers,read_orders,read_fulfillments";
const SHOPIFY_API_VERSION: &str = "2025-01";
const REFRESH_WINDOW_SECS: i64 = 60;
const TOKEN_REQUEST_TIMEOUT_SECS: u64 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ShopifyTokenError {
    ReauthorizationRequired,
    UpdateInProgress,
    RenewalFailed,
    CredentialsChanged,
}

impl ShopifyTokenError {
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::ReauthorizationRequired => "Reconnect your Shopify store to continue",
            Self::UpdateInProgress => "Shopify credentials are being updated. Try again shortly.",
            Self::RenewalFailed => "Shopify could not renew its access token",
            Self::CredentialsChanged => {
                "Shopify credentials changed while renewing the access token"
            }
        }
    }
}

struct ExpiringTokenData {
    access_token: String,
    refresh_token: String,
    scope: String,
    access_token_expires_at: i64,
    refresh_token_expires_at: i64,
}

struct ShopTokenLock {
    conn: sqlx::pool::PoolConnection<sqlx::Postgres>,
    key: String,
}

impl ShopTokenLock {
    async fn try_acquire(db: &Db, shop: &str) -> Result<Option<Self>, sqlx::Error> {
        let mut conn = db.acquire().await?;
        let key = format!("shopify_offline_token:{shop}");
        let locked: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1)::bigint)")
            .bind(&key)
            .fetch_one(&mut *conn)
            .await?;
        if locked {
            Ok(Some(Self { conn, key }))
        } else {
            Ok(None)
        }
    }

    async fn release(mut self) {
        let _ = sqlx::query("SELECT pg_advisory_unlock(hashtext($1)::bigint)")
            .bind(&self.key)
            .execute(&mut *self.conn)
            .await;
    }
}

fn shopify_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(TOKEN_REQUEST_TIMEOUT_SECS))
        .build()
        .unwrap_or_default()
}

fn parse_expiring_token_payload(
    v: &Value,
    fallback_scope: Option<&str>,
) -> Option<ExpiringTokenData> {
    let access_token = v
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let refresh_token = v
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let scope = v
        .get("scope")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(fallback_scope)
        .filter(|s| !s.is_empty())?
        .to_string();
    let expires_in = v
        .get("expires_in")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)?;
    let refresh_expires_in = v
        .get("refresh_token_expires_in")
        .and_then(Value::as_i64)
        .filter(|&n| n > 0)?;
    let now_ts = chrono::Utc::now().timestamp();
    Some(ExpiringTokenData {
        access_token,
        refresh_token,
        scope,
        access_token_expires_at: now_ts + expires_in,
        refresh_token_expires_at: now_ts + refresh_expires_in,
    })
}

fn is_invalid_grant_response(status: reqwest::StatusCode, body: &Value) -> bool {
    status == reqwest::StatusCode::UNAUTHORIZED
        || body.get("error").and_then(Value::as_str) == Some("invalid_grant")
}

async fn exchange_expiring_code(
    shop: &str,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
) -> Result<ExpiringTokenData, ()> {
    let token_url = format!("{}/admin/oauth/access_token", shopify_api_base(shop));
    let resp = shopify_http_client()
        .post(&token_url)
        .header("Content-Type", "application/json")
        .body(
            json!({
                "client_id": client_id,
                "client_secret": client_secret,
                "code": code,
                "redirect_uri": redirect_uri,
                "expiring": 1,
            })
            .to_string(),
        )
        .send()
        .await
        .map_err(|e| {
            tracing::error!("Shopify callback token exchange error: {e}");
        })?;
    if !resp.status().is_success() {
        tracing::error!(
            "Shopify callback token exchange failed: HTTP {}",
            resp.status()
        );
        return Err(());
    }
    let token_json: Value = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    parse_expiring_token_payload(&token_json, None).ok_or_else(|| {
        tracing::error!("Shopify callback error: invalid expiring token response");
    })
}

fn access_token_refresh_due(settings: &Value, now_ts: i64) -> bool {
    let Some(exp) = settings
        .get("access_token_expires_at")
        .and_then(Value::as_i64)
    else {
        return false;
    };
    exp <= now_ts + REFRESH_WINDOW_SECS
}

async fn resolve_shopify_access_token(
    db: &Db,
    hook_id: i64,
) -> Result<String, Result<ShopifyTokenError, ApiError>> {
    let row: Option<(
        Option<i32>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<Value>,
    )> = sqlx::query_as(
        "SELECT status, reference_id, access_token, shopify_refresh_token, settings
             FROM integrations_hooks WHERE id = $1::bigint",
    )
    .bind(hook_id)
    .fetch_optional(db)
    .await
    .map_err(ApiError::from)
    .map_err(Err)?;
    let (status, shop_opt, stored_tok, stored_refresh, settings_opt) =
        row.ok_or(Err(ApiError::not_found()))?;
    if status != Some(1) {
        return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
    }
    let shop = shop_opt
        .filter(|s| !s.is_empty())
        .ok_or(Err(ApiError::not_found()))?;
    let tok_enc = stored_tok
        .filter(|s| !s.is_empty())
        .ok_or(Ok(ShopifyTokenError::ReauthorizationRequired))?;
    let settings = settings_opt.unwrap_or_else(|| json!({}));
    let now_ts = chrono::Utc::now().timestamp();
    if !access_token_refresh_due(&settings, now_ts) {
        let plain = ar_encryption::decrypt_deterministic(&tok_enc).map_err(Err)?;
        if plain.is_empty() {
            return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
        }
        return Ok(plain);
    }

    // Custom apps use non-expiring tokens unless expires metadata was recorded.
    if settings.get("custom_app_id").is_some_and(|v| !v.is_null()) {
        return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
    }

    let lock = match ShopTokenLock::try_acquire(db, &shop)
        .await
        .map_err(ApiError::from)
        .map_err(Err)?
    {
        Some(l) => l,
        None => {
            // Contention fallback: if a sibling worker just refreshed, return still-valid token.
            let latest: Option<(Option<i32>, Option<String>, Option<Value>)> = sqlx::query_as(
                "SELECT status, access_token, settings FROM integrations_hooks WHERE id = $1::bigint",
            )
            .bind(hook_id)
            .fetch_optional(db)
            .await
            .map_err(ApiError::from)
            .map_err(Err)?;
            if let Some((Some(1), Some(tok), Some(s))) = latest
                && !tok.is_empty()
                && s.get("custom_app_id").is_none_or(Value::is_null)
                && s.get("access_token_expires_at")
                    .and_then(Value::as_i64)
                    .is_some_and(|exp| exp > chrono::Utc::now().timestamp())
            {
                return ar_encryption::decrypt_deterministic(&tok).map_err(Err);
            }
            return Err(Ok(ShopifyTokenError::UpdateInProgress));
        }
    };

    let res = refresh_under_lock(db, hook_id, &shop, stored_refresh.as_deref()).await;
    lock.release().await;
    res
}

async fn refresh_under_lock(
    db: &Db,
    hook_id: i64,
    shop: &str,
    _initial_refresh: Option<&str>,
) -> Result<String, Result<ShopifyTokenError, ApiError>> {
    let row: Option<(Option<i32>, Option<String>, Option<String>, Option<Value>)> = sqlx::query_as(
        "SELECT status, access_token, shopify_refresh_token, settings
             FROM integrations_hooks WHERE id = $1::bigint",
    )
    .bind(hook_id)
    .fetch_optional(db)
    .await
    .map_err(ApiError::from)
    .map_err(Err)?;
    let (status, tok_opt, refresh_opt, settings_opt) =
        row.ok_or(Ok(ShopifyTokenError::ReauthorizationRequired))?;
    let settings = settings_opt.unwrap_or_else(|| json!({}));
    if status != Some(1)
        || tok_opt.as_deref().is_none_or(str::is_empty)
        || settings.get("custom_app_id").is_some_and(|v| !v.is_null())
    {
        return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
    }
    let now_ts = chrono::Utc::now().timestamp();
    if !access_token_refresh_due(&settings, now_ts) {
        return ar_encryption::decrypt_deterministic(tok_opt.as_deref().unwrap_or("")).map_err(Err);
    }

    let refresh_enc = refresh_opt
        .filter(|s| !s.is_empty())
        .ok_or(Ok(ShopifyTokenError::ReauthorizationRequired))?;
    let refresh_exp = settings
        .get("refresh_token_expires_at")
        .and_then(Value::as_i64);
    if refresh_exp.is_none_or(|exp| exp <= now_ts) {
        return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
    }
    let plain_refresh = ar_encryption::decrypt(&refresh_enc);
    if plain_refresh.is_empty() {
        return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
    }
    let installation_id = settings
        .get("installation_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    let prev_scope = settings
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_string);

    let client_id = config_value(db, "SHOPIFY_CLIENT_ID")
        .await
        .unwrap_or_default();
    let client_secret = config_value(db, "SHOPIFY_CLIENT_SECRET")
        .await
        .unwrap_or_default();
    if client_id.is_empty() || client_secret.is_empty() {
        return Err(Ok(ShopifyTokenError::RenewalFailed));
    }

    let token_url = format!("{}/admin/oauth/access_token", shopify_api_base(shop));
    let resp = shopify_http_client()
        .post(&token_url)
        .header("Content-Type", "application/json")
        .body(
            json!({
                "client_id": client_id,
                "client_secret": client_secret,
                "grant_type": "refresh_token",
                "refresh_token": plain_refresh,
            })
            .to_string(),
        )
        .send()
        .await
        .map_err(|_| Ok(ShopifyTokenError::RenewalFailed))?;

    let status_code = resp.status();
    let body_json: Value = resp
        .text()
        .await
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    if !status_code.is_success() {
        if is_invalid_grant_response(status_code, &body_json) {
            return Err(Ok(ShopifyTokenError::ReauthorizationRequired));
        }
        return Err(Ok(ShopifyTokenError::RenewalFailed));
    }
    let Some(new_tokens) = parse_expiring_token_payload(&body_json, prev_scope.as_deref()) else {
        return Err(Ok(ShopifyTokenError::RenewalFailed));
    };

    let enc_access = ar_encryption::encrypt_deterministic(&new_tokens.access_token).map_err(Err)?;
    let enc_refresh = ar_encryption::encrypt(&new_tokens.refresh_token);

    let mut tx = db.begin().await.map_err(ApiError::from).map_err(Err)?;
    let cur: Option<(Option<i32>, Option<String>, Option<Value>)> = sqlx::query_as(
        "SELECT status, shopify_refresh_token, settings FROM integrations_hooks WHERE id = $1::bigint FOR UPDATE",
    )
    .bind(hook_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(ApiError::from)
    .map_err(Err)?;

    let Some((Some(1), Some(cur_refresh), Some(mut cur_settings))) = cur else {
        return Err(Ok(ShopifyTokenError::CredentialsChanged));
    };
    let cur_install = cur_settings
        .get("installation_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    if cur_install != installation_id || cur_refresh != refresh_enc {
        return Err(Ok(ShopifyTokenError::CredentialsChanged));
    }

    if !cur_settings.is_object() {
        cur_settings = json!({});
    }
    cur_settings["scope"] = json!(new_tokens.scope);
    cur_settings["access_token_expires_at"] = json!(new_tokens.access_token_expires_at);
    cur_settings["refresh_token_expires_at"] = json!(new_tokens.refresh_token_expires_at);

    sqlx::query(
        "UPDATE integrations_hooks
         SET access_token = $2, shopify_refresh_token = $3, settings = $4, updated_at = now()
         WHERE id = $1::bigint",
    )
    .bind(hook_id)
    .bind(&enc_access)
    .bind(&enc_refresh)
    .bind(&cur_settings)
    .execute(&mut *tx)
    .await
    .map_err(ApiError::from)
    .map_err(Err)?;
    tx.commit().await.map_err(ApiError::from).map_err(Err)?;

    Ok(new_tokens.access_token)
}

pub fn account_routes() -> Router<AppState> {
    Router::new()
        .route("/integrations/shopify/auth", post(auth))
        .route(
            "/integrations/shopify/complete_install",
            post(complete_install),
        )
        .route("/integrations/shopify/orders", get(orders))
        .route("/integrations/shopify", delete(destroy))
        .route(
            "/integrations/shopify_storefront_widget",
            get(storefront_widget_show)
                .patch(storefront_widget_update)
                .put(storefront_widget_update),
        )
        .route(
            "/integrations/shopify_custom_app",
            get(custom_app_show)
                .post(custom_app_create)
                .patch(custom_app_update)
                .put(custom_app_update)
                .delete(custom_app_destroy),
        )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/shopify/callback", get(callback))
        .route(
            "/shopify/accounts/{account_id}/callback",
            get(custom_callback),
        )
        .route("/webhooks/shopify", post(webhook_events))
        .route(
            "/webhooks/shopify/accounts/{account_id}",
            post(custom_webhook_events),
        )
}

// ---------- Config & ShopDomain helpers ----------

fn parse_config_scalar(v: &Value) -> Option<String> {
    if let Some(o) = v.as_object() {
        return o.get("value").and_then(|x| {
            x.as_str()
                .map(str::to_string)
                .or_else(|| x.as_bool().map(|b| b.to_string()))
        });
    }
    let s = v.as_str()?;
    let line = s.lines().find_map(|l| l.strip_prefix("value: "))?;
    Some(line.trim().trim_matches('\'').trim_matches('"').to_string())
}

async fn config_value(db: &Db, key: &str) -> Option<String> {
    if let Ok(v) = std::env::var(key) {
        if !v.is_empty() {
            return Some(v);
        }
    }
    let row: Option<Value> = sqlx::query_scalar(
        "SELECT serialized_value FROM installation_configs WHERE name = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(key)
    .fetch_optional(db)
    .await
    .ok()
    .flatten();
    row.and_then(|v| parse_config_scalar(&v))
        .filter(|s| !s.is_empty())
}

async fn shopify_enabled(db: &Db) -> bool {
    match config_value(db, "ENABLE_SHOPIFY_INTEGRATION")
        .await
        .as_deref()
    {
        Some("false") | Some("0") | Some("no") => false,
        _ => true,
    }
}

fn normalize_shop_domain(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn valid_shop_domain(value: &str) -> bool {
    let norm = normalize_shop_domain(value);
    let sub = norm
        .strip_suffix(".myshopify.com")
        .or_else(|| norm.strip_suffix(".myshopify.io"));
    let Some(sub) = sub else { return false };
    if sub.is_empty() {
        return false;
    }
    let bytes = sub.as_bytes();
    bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
}

fn shopify_api_base(shop_domain: &str) -> String {
    std::env::var("SHOPIFY_API_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("https://{shop_domain}"))
        .trim_end_matches('/')
        .to_string()
}

// ---------- Signed state JWT (mirrors Shopify::IntegrationHelper) ----------

#[derive(Serialize, Deserialize)]
struct StateClaims {
    sub: i64,
    iat: i64,
    exp: i64,
}

fn sign_state_token(account_id: i64, secret: &str) -> Option<String> {
    if secret.is_empty() {
        return None;
    }
    let now = chrono::Utc::now().timestamp();
    let claims = StateClaims {
        sub: account_id,
        iat: now,
        exp: now + 600,
    };
    let head = B64_URL.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let body = B64_URL.encode(serde_json::to_vec(&claims).ok()?);
    let input = format!("{head}.{body}");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(input.as_bytes());
    let sig = B64_URL.encode(mac.finalize().into_bytes());
    Some(format!("{input}.{sig}"))
}

fn verify_state_token(token: &str, secret: &str) -> Option<i64> {
    if token.is_empty() || secret.is_empty() {
        return None;
    }
    let mut it = token.split('.');
    let (h, p, s) = (it.next()?, it.next()?, it.next()?);
    if it.next().is_some() {
        return None;
    }
    let input = &token[..h.len() + 1 + p.len()];
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(input.as_bytes());
    let got = B64_URL.decode(s).ok()?;
    mac.verify_slice(&got).ok()?;
    let claims: StateClaims = serde_json::from_slice(&B64_URL.decode(p).ok()?).ok()?;
    if claims.exp < chrono::Utc::now().timestamp() {
        return None;
    }
    Some(claims.sub)
}

fn verify_callback_hmac(params: &[(String, String)], secret: &str) -> bool {
    let Some((_, hmac_val)) = params.iter().find(|(k, _)| k == "hmac") else {
        return false;
    };
    if hmac_val.len() != 64
        || !hmac_val
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return false;
    }
    let Ok(expected_bytes) = hex::decode(hmac_val) else {
        return false;
    };
    let mut filtered: Vec<(&str, &str)> = params
        .iter()
        .filter(|(k, _)| k != "hmac")
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    filtered.sort_by(|a, b| a.0.cmp(b.0).then_with(|| a.1.cmp(b.1)));
    let query_string = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(filtered)
        .finish();
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(query_string.as_bytes());
    mac.verify_slice(&expected_bytes).is_ok()
}

fn verify_webhook_hmac(body: &[u8], hmac_header: &str, secret: &str) -> bool {
    if secret.is_empty() || hmac_header.is_empty() {
        return false;
    }
    let Ok(got) = B64_STD.decode(hmac_header.trim()) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&got).is_ok()
}

// ---------- Account handlers ----------

async fn auth(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    if !shopify_enabled(&st.db).await {
        return Err(ApiError::not_found());
    }
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;

    let Some(shop_domain) = body.get("shop_domain").and_then(|v| v.as_str()) else {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Invalid Shopify shop domain" })),
        )
            .into_response());
    };
    if !valid_shop_domain(shop_domain) {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Invalid Shopify shop domain" })),
        )
            .into_response());
    }

    let client_id = config_value(&st.db, "SHOPIFY_CLIENT_ID")
        .await
        .unwrap_or_default();
    let client_secret = config_value(&st.db, "SHOPIFY_CLIENT_SECRET")
        .await
        .unwrap_or_default();
    let state = sign_state_token(account_id, &client_secret);
    if client_id.is_empty() || state.is_none() {
        return Err(ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Shopify OAuth is not configured".into(),
        ));
    }

    let norm_shop = normalize_shop_domain(shop_domain);
    let redirect_uri = format!("{}/shopify/callback", st.frontend_url.trim_end_matches('/'));
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("response_type", "code")
        .append_pair("scope", REQUIRED_SCOPES)
        .append_pair("state", state.as_deref().unwrap_or(""))
        .finish();
    let redirect_url = format!("https://{norm_shop}/admin/oauth/authorize?{query}");
    Ok(Json(json!({ "redirect_url": redirect_url })).into_response())
}

#[derive(Deserialize, Default)]
struct OrdersQuery {
    contact_id: Option<i64>,
}

async fn orders(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Query(q): Query<OrdersQuery>,
) -> Result<Response, ApiError> {
    if !shopify_enabled(&st.db).await {
        return Err(ApiError::not_found());
    }
    require_account(&st.db, &user, account_id).await?;

    let (hook_id, shop_opt): (i64, Option<String>) = sqlx::query_as(
        "SELECT id::bigint, reference_id FROM integrations_hooks
         WHERE account_id = $1::bigint AND app_id = 'shopify' AND status = 1 ORDER BY id LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ApiError::not_found)?;

    let shop = shop_opt
        .filter(|s| !s.is_empty())
        .ok_or_else(ApiError::not_found)?;
    let access_token = match resolve_shopify_access_token(&st.db, hook_id).await {
        Ok(t) => t,
        Err(Ok(tok_err)) => {
            return Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "error": tok_err.message() })),
            )
                .into_response());
        }
        Err(Err(api_err)) => return Err(api_err),
    };

    let contact = match q.contact_id {
        Some(cid) => {
            sqlx::query_as::<_, (Option<String>, Option<String>)>(
                "SELECT email, phone_number FROM contacts WHERE id = $1::bigint AND account_id = $2::bigint",
            )
            .bind(cid)
            .bind(account_id)
            .fetch_optional(&st.db)
            .await?
        }
        None => None,
    };
    let Some((email, phone)) = contact else {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Contact information missing" })),
        )
            .into_response());
    };
    let Some(search_query) = build_customer_query(email.as_deref(), phone.as_deref()) else {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Contact information missing" })),
        )
            .into_response());
    };

    let base = shopify_api_base(&shop);
    let client = reqwest::Client::new();
    let graphql_url = format!("{base}/admin/api/{SHOPIFY_API_VERSION}/graphql.json");
    let payload = serde_json::to_vec(&json!({
        "query": CUSTOMER_ORDERS_QUERY,
        "variables": {
            "query": search_query,
            "orderLimit": ORDER_LIMIT,
        }
    }))
    .unwrap_or_default();
    let gql_resp = client
        .post(&graphql_url)
        .header("X-Shopify-Access-Token", &access_token)
        .header("Content-Type", "application/json")
        .body(payload)
        .send()
        .await;

    let Ok(resp) = gql_resp else {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Shopify could not load orders" })),
        )
            .into_response());
    };
    if !resp.status().is_success() {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Shopify could not load orders" })),
        )
            .into_response());
    }
    let bytes = resp.bytes().await.unwrap_or_default();
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if body["errors"]
        .as_array()
        .is_some_and(|errs| !errs.is_empty())
    {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": "Shopify could not load orders" })),
        )
            .into_response());
    }

    let orders: Vec<Value> = body["data"]["customers"]["edges"]
        .as_array()
        .and_then(|edges| edges.first())
        .and_then(|edge| edge["node"]["orders"]["edges"].as_array())
        .map(|edges| {
            edges
                .iter()
                .map(|edge| format_graphql_order(&edge["node"], &shop))
                .collect()
        })
        .unwrap_or_default();

    Ok(Json(json!({ "orders": orders })).into_response())
}

const ORDER_LIMIT: usize = 50;

const CUSTOMER_ORDERS_QUERY: &str = r#"
query CustomerOrders($query: String!, $orderLimit: Int!) {
  customers(first: 1, query: $query) {
    edges {
      node {
        orders(first: $orderLimit, sortKey: CREATED_AT, reverse: true) {
          edges {
            node {
              legacyResourceId
              name
              createdAt
              currencyCode
              displayFinancialStatus
              displayFulfillmentStatus
              totalPriceSet {
                shopMoney {
                  amount
                  currencyCode
                }
              }
            }
          }
        }
      }
    }
  }
}
"#;

fn escape_shopify_search_value(v: &str) -> String {
    v.replace('\\', "\\\\").replace('"', "\\\"")
}

fn build_customer_query(email: Option<&str>, phone: Option<&str>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(e) = email.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("email:\"{}\"", escape_shopify_search_value(e)));
    }
    if let Some(p) = phone.map(str::trim).filter(|s| !s.is_empty()) {
        parts.push(format!("phone:\"{}\"", escape_shopify_search_value(p)));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" OR "))
    }
}

fn map_fulfillment_status(raw: Option<&str>) -> Value {
    match raw {
        Some("FULFILLED") => json!("fulfilled"),
        Some("PARTIALLY_FULFILLED") => json!("partial"),
        Some("RESTOCKED") => json!("restocked"),
        Some(other) if !other.is_empty() => json!(other.to_lowercase()),
        _ => Value::Null,
    }
}

fn format_graphql_order(node: &Value, shop_domain: &str) -> Value {
    let legacy_str = node["legacyResourceId"]
        .as_str()
        .map(str::to_string)
        .or_else(|| node["legacyResourceId"].as_i64().map(|n| n.to_string()))
        .unwrap_or_default();
    let id_val = legacy_str
        .parse::<i64>()
        .map(|n| json!(n))
        .unwrap_or_else(|_| json!(legacy_str));
    let money = &node["totalPriceSet"]["shopMoney"];
    let currency = node["currencyCode"]
        .as_str()
        .or_else(|| money["currencyCode"].as_str())
        .map(|s| json!(s))
        .unwrap_or(Value::Null);
    let financial_status = node["displayFinancialStatus"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| json!(s.to_lowercase()))
        .unwrap_or(Value::Null);
    json!({
        "id": id_val,
        "name": node["name"],
        "created_at": node["createdAt"],
        "total_price": money["amount"],
        "currency": currency,
        "fulfillment_status": map_fulfillment_status(node["displayFulfillmentStatus"].as_str()),
        "financial_status": financial_status,
        "admin_url": format!("https://{shop_domain}/admin/orders/{legacy_str}"),
    })
}

async fn destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    if !shopify_enabled(&st.db).await {
        return Err(ApiError::not_found());
    }
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;

    let hook_id: Option<i64> = sqlx::query_scalar(
        "SELECT id::bigint FROM integrations_hooks WHERE account_id = $1::bigint AND app_id = 'shopify' ORDER BY id LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    let hook_id = hook_id.ok_or_else(ApiError::not_found)?;

    sqlx::query("DELETE FROM integrations_hooks WHERE id = $1::bigint AND account_id = $2::bigint")
        .bind(hook_id)
        .bind(account_id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::OK)
}

// ---------- Public OAuth callback & webhook ----------

async fn callback(
    State(st): State<AppState>,
    Query(params): Query<Vec<(String, String)>>,
) -> Redirect {
    let frontend = st.frontend_url.trim_end_matches('/').to_string();
    let get = |k: &str| {
        params
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };

    let client_secret = config_value(&st.db, "SHOPIFY_CLIENT_SECRET")
        .await
        .unwrap_or_default();
    let account_id = get("state").and_then(|s| verify_state_token(s, &client_secret));
    let error_redirect = || match account_id {
        Some(aid) => {
            format!("{frontend}/app/accounts/{aid}/settings/integrations/shopify?error=true")
        }
        None => format!("{frontend}?error=true"),
    };

    if get("error").is_some_and(|e| !e.is_empty()) {
        return Redirect::to(&error_redirect());
    }
    let Some(aid) = account_id else {
        tracing::error!("Shopify callback error: Invalid state parameter");
        return Redirect::to(&error_redirect());
    };

    let acct_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM accounts WHERE id = $1::bigint)")
            .bind(aid)
            .fetch_one(&st.db)
            .await
            .unwrap_or(false);
    if !acct_exists || !shopify_enabled(&st.db).await {
        return Redirect::to(&error_redirect());
    }

    if !verify_callback_hmac(&params, &client_secret) {
        tracing::error!("Shopify callback error: Invalid HMAC signature");
        return Redirect::to(&error_redirect());
    }

    let Some(shop) = get("shop").filter(|s| valid_shop_domain(s)) else {
        tracing::error!("Shopify callback error: Invalid shop domain");
        return Redirect::to(&error_redirect());
    };
    let norm_shop = normalize_shop_domain(shop);

    let Some(code) = get("code").filter(|c| !c.is_empty()) else {
        tracing::error!("Shopify callback error: Missing authorization code");
        return Redirect::to(&error_redirect());
    };
    let client_id = config_value(&st.db, "SHOPIFY_CLIENT_ID")
        .await
        .unwrap_or_default();
    if client_id.is_empty() {
        tracing::error!("Shopify callback error: Missing SHOPIFY_CLIENT_ID");
        return Redirect::to(&error_redirect());
    }

    let redirect_uri = format!("{frontend}/shopify/callback");
    let lock = match ShopTokenLock::try_acquire(&st.db, &norm_shop).await {
        Ok(Some(l)) => l,
        _ => {
            tracing::error!("Shopify callback lock contention for {norm_shop}");
            return Redirect::to(&error_redirect());
        }
    };

    let Ok(tokens) =
        exchange_expiring_code(&norm_shop, &client_id, &client_secret, code, &redirect_uri).await
    else {
        lock.release().await;
        return Redirect::to(&error_redirect());
    };
    // Integrations::Hook encrypts access_token deterministically and refresh_token non-deterministically.
    let Ok(encrypted_token) = ar_encryption::encrypt_deterministic(&tokens.access_token) else {
        lock.release().await;
        tracing::error!("Shopify callback error: token encryption failed");
        return Redirect::to(&error_redirect());
    };
    let encrypted_refresh = ar_encryption::encrypt(&tokens.refresh_token);
    let settings = json!({
        "scope": tokens.scope,
        "connected_at": chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true),
        "installation_id": uuid::Uuid::new_v4().to_string(),
        "access_token_expires_at": tokens.access_token_expires_at,
        "refresh_token_expires_at": tokens.refresh_token_expires_at,
    });

    let existing_id: Option<i64> = sqlx::query_scalar(
        "SELECT id::bigint FROM integrations_hooks WHERE account_id = $1::bigint AND app_id = 'shopify' ORDER BY id LIMIT 1",
    )
    .bind(aid)
    .fetch_optional(&st.db)
    .await
    .ok()
    .flatten();

    let db_res = match existing_id {
        Some(id) => {
            sqlx::query(
                "UPDATE integrations_hooks
                 SET access_token = $2, shopify_refresh_token = $3, status = 1, reference_id = $4, settings = $5, updated_at = now()
                 WHERE id = $1::bigint AND account_id = $6::bigint",
            )
            .bind(id)
            .bind(&encrypted_token)
            .bind(&encrypted_refresh)
            .bind(&norm_shop)
            .bind(&settings)
            .bind(aid)
            .execute(&st.db)
            .await
        }
        None => {
            sqlx::query(
                "INSERT INTO integrations_hooks (account_id, app_id, hook_type, status, reference_id, access_token, shopify_refresh_token, settings, created_at, updated_at)
                 VALUES ($1::bigint, 'shopify', 0, 1, $2, $3, $4, $5, now(), now())",
            )
            .bind(aid)
            .bind(&norm_shop)
            .bind(&encrypted_token)
            .bind(&encrypted_refresh)
            .bind(&settings)
            .execute(&st.db)
            .await
        }
    };
    lock.release().await;
    if let Err(e) = db_res {
        tracing::error!("Shopify callback DB error: {e}");
        return Redirect::to(&error_redirect());
    }

    Redirect::to(&format!(
        "{frontend}/app/accounts/{aid}/settings/integrations/shopify"
    ))
}

async fn webhook_events(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let topic = headers
        .get("x-shopify-topic")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mandatory_cleanup = matches!(
        topic,
        "customers/data_request" | "customers/redact" | "shop/redact" | "app/uninstalled"
    );
    if !mandatory_cleanup && !shopify_enabled(&st.db).await {
        return Err(ApiError::not_found());
    }

    let secret = config_value(&st.db, "SHOPIFY_CLIENT_SECRET")
        .await
        .unwrap_or_default();
    let hmac_hdr = headers
        .get("x-shopify-hmac-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_webhook_hmac(&body, hmac_hdr, &secret) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "Invalid HMAC".into()));
    }

    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let triggered_at = headers
        .get("x-shopify-triggered-at")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));

    let shop_key = match topic {
        "app/uninstalled" => payload.get("myshopify_domain").and_then(|v| v.as_str()),
        "shop/redact" => payload.get("shop_domain").and_then(|v| v.as_str()),
        _ => None,
    };

    if let Some(shop) = shop_key.filter(|s| valid_shop_domain(s)) {
        let norm = normalize_shop_domain(shop);
        let rows: Vec<(i64, Value)> = sqlx::query_as(
            "SELECT id::bigint, COALESCE(settings, '{}'::jsonb) FROM integrations_hooks
             WHERE app_id = 'shopify' AND LOWER(reference_id) = $1",
        )
        .bind(&norm)
        .fetch_all(&st.db)
        .await?;

        for (id, settings) in rows {
            let stale = match (
                triggered_at,
                settings
                    .get("connected_at")
                    .and_then(|v| v.as_str())
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok()),
            ) {
                (Some(trig), Some(conn)) => trig < conn.with_timezone(&chrono::Utc),
                _ => false,
            };
            if !stale {
                sqlx::query("DELETE FROM integrations_hooks WHERE id = $1::bigint")
                    .bind(id)
                    .execute(&st.db)
                    .await?;
            }
        }
    }

    Ok(StatusCode::OK)
}

// ---------- Shopify Custom Apps + Complete Install ----------

async fn custom_app_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let row: Option<(String, String, bool)> = sqlx::query_as(
        "SELECT shop_domain, client_id, enabled FROM shopify_custom_apps WHERE account_id = $1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    let origin = st.frontend_url.trim_end_matches('/');
    let custom_app = row.map(|(shop_domain, client_id, enabled)| {
        json!({
            "shop_domain": shop_domain,
            "client_id": client_id,
            "enabled": enabled,
            "callback_url": format!("{origin}/shopify/accounts/{account_id}/callback"),
            "webhook_url": format!("{origin}/webhooks/shopify/accounts/{account_id}"),
        })
    });
    Ok(Json(json!({ "custom_app": custom_app })))
}

async fn custom_app_create(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM shopify_custom_apps WHERE account_id = $1)",
    )
    .bind(account_id)
    .fetch_one(&st.db)
    .await?;
    if exists {
        return Ok(StatusCode::CONFLICT.into_response());
    }
    let shop = body["shop_domain"]
        .as_str()
        .map(normalize_shop_domain)
        .filter(|s| valid_shop_domain(s))
        .ok_or_else(|| ApiError::bad("Invalid Shopify custom app configuration"))?;
    let client_id = body["client_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Invalid Shopify custom app configuration"))?;
    let client_secret = body["client_secret"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Invalid Shopify custom app configuration"))?;
    let install_url = body["install_url"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Invalid Shopify custom app configuration"))?;
    let enc_secret = ar_encryption::encrypt(client_secret);

    sqlx::query(
        "INSERT INTO shopify_custom_apps (account_id, shop_domain, client_id, client_secret, install_url, enabled, installation_generation, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $5, false, 0, now(), now())",
    )
    .bind(account_id)
    .bind(&shop)
    .bind(client_id)
    .bind(&enc_secret)
    .bind(install_url)
    .execute(&st.db)
    .await?;

    let origin = st.frontend_url.trim_end_matches('/');
    Ok(Json(json!({
        "custom_app": {
            "shop_domain": shop,
            "client_id": client_id,
            "enabled": false,
            "callback_url": format!("{origin}/shopify/accounts/{account_id}/callback"),
            "webhook_url": format!("{origin}/webhooks/shopify/accounts/{account_id}"),
        }
    }))
    .into_response())
}

async fn custom_app_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let existing: Option<(String, String, String, String, bool)> = sqlx::query_as(
        "SELECT shop_domain, client_id, client_secret, install_url, enabled
         FROM shopify_custom_apps WHERE account_id = $1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    let Some((shop_domain, client_id, cur_secret, cur_install, cur_enabled)) = existing else {
        return Err(ApiError::not_found());
    };
    let next_secret = body["client_secret"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ar_encryption::encrypt)
        .unwrap_or(cur_secret);
    let next_install = body["install_url"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&cur_install);
    let next_enabled = body["enabled"].as_bool().unwrap_or(cur_enabled);

    sqlx::query(
        "UPDATE shopify_custom_apps
         SET client_secret = $2, install_url = $3, enabled = $4,
             installation_generation = installation_generation + 1, updated_at = now()
         WHERE account_id = $1",
    )
    .bind(account_id)
    .bind(&next_secret)
    .bind(next_install)
    .bind(next_enabled)
    .execute(&st.db)
    .await?;
    let origin = st.frontend_url.trim_end_matches('/');
    Ok(Json(json!({
        "custom_app": {
            "shop_domain": shop_domain,
            "client_id": client_id,
            "enabled": next_enabled,
            "callback_url": format!("{origin}/shopify/accounts/{account_id}/callback"),
            "webhook_url": format!("{origin}/webhooks/shopify/accounts/{account_id}"),
        }
    })))
}

async fn custom_app_destroy(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let hook_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM integrations_hooks WHERE account_id = $1 AND app_id = 'shopify')",
    )
    .bind(account_id as i32)
    .fetch_one(&st.db)
    .await?;
    if hook_exists {
        return Ok(StatusCode::CONFLICT);
    }
    sqlx::query("DELETE FROM shopify_custom_apps WHERE account_id = $1")
        .bind(account_id)
        .execute(&st.db)
        .await?;
    Ok(StatusCode::OK)
}

async fn complete_install(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<StatusCode, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let tok = body["pending_install_token"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("pending_install_token is required"))?;
    let claims = crate::common::verify_oauth_claims("shopify_install", tok)
        .ok_or_else(|| ApiError::bad("Invalid pending installation token"))?;
    let shop = claims["shop"]
        .as_str()
        .map(normalize_shop_domain)
        .filter(|s| valid_shop_domain(s))
        .ok_or_else(|| ApiError::bad("Invalid shop domain"))?;
    let access_token = claims["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad("Missing Shopify access token"))?;
    let enc_token = ar_encryption::encrypt_deterministic(access_token)
        .map_err(|_| ApiError::bad("Token encryption failed"))?;
    let enc_refresh = claims["refresh_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ar_encryption::encrypt);
    let mut settings = json!({
        "scope": claims["scope"].as_str().unwrap_or(REQUIRED_SCOPES),
        "connected_at": chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true),
        "installation_id": uuid::Uuid::new_v4().to_string(),
    });
    if let Some(exp) = claims["access_token_expires_at"].as_i64() {
        settings["access_token_expires_at"] = json!(exp);
    }
    if let Some(rexp) = claims["refresh_token_expires_at"].as_i64() {
        settings["refresh_token_expires_at"] = json!(rexp);
    }
    let existing_id: Option<i64> = sqlx::query_scalar(
        "SELECT id::bigint FROM integrations_hooks WHERE account_id = $1::bigint AND app_id = 'shopify' ORDER BY id LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    match existing_id {
        Some(id) => {
            sqlx::query(
                "UPDATE integrations_hooks SET access_token = $2, shopify_refresh_token = $3, status = 1, reference_id = $4, settings = $5, updated_at = now() WHERE id = $1::bigint AND account_id = $6::bigint",
            )
            .bind(id)
            .bind(&enc_token)
            .bind(enc_refresh.as_deref())
            .bind(&shop)
            .bind(&settings)
            .bind(account_id)
            .execute(&st.db)
            .await?;
        }
        None => {
            sqlx::query(
                "INSERT INTO integrations_hooks (account_id, app_id, hook_type, status, reference_id, access_token, shopify_refresh_token, settings, created_at, updated_at)
                 VALUES ($1::bigint, 'shopify', 0, 1, $2, $3, $4, $5, now(), now())",
            )
            .bind(account_id)
            .bind(&shop)
            .bind(&enc_token)
            .bind(enc_refresh.as_deref())
            .bind(&settings)
            .execute(&st.db)
            .await?;
        }
    }
    Ok(StatusCode::OK)
}

async fn custom_callback(
    State(st): State<AppState>,
    Path(account_id): Path<i64>,
    Query(params): Query<Vec<(String, String)>>,
) -> Redirect {
    let frontend = st.frontend_url.trim_end_matches('/').to_string();
    let dest = format!("{frontend}/app/accounts/{account_id}/settings/integrations/shopify");
    let err_dest = format!("{dest}?error=true");
    let get = |k: &str| {
        params
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };

    let row: Option<(i64, String, String, String, bool)> = sqlx::query_as(
        "SELECT id, shop_domain, client_id, client_secret, enabled
         FROM shopify_custom_apps WHERE account_id = $1 LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await
    .ok()
    .flatten();
    let Some((custom_app_id, shop_domain, client_id, enc_secret, enabled)) = row else {
        return Redirect::to(&err_dest);
    };
    if !enabled {
        return Redirect::to(&err_dest);
    }
    let client_secret = ar_encryption::decrypt(&enc_secret);
    if get("shop").is_none_or(|s| normalize_shop_domain(s) != shop_domain)
        || !verify_callback_hmac(&params, &client_secret)
    {
        return Redirect::to(&err_dest);
    }
    let Some(code) = get("code").filter(|c| !c.is_empty()) else {
        let auth_url = format!(
            "https://{}/admin/oauth/authorize?client_id={}&scope={}&redirect_uri={}/shopify/accounts/{}/callback",
            shop_domain, client_id, REQUIRED_SCOPES, frontend, account_id
        );
        return Redirect::to(&auth_url);
    };
    let token_url = format!(
        "{}/admin/oauth/access_token",
        shopify_api_base(&shop_domain)
    );
    let Ok(resp) = reqwest::Client::new()
        .post(&token_url)
        .header("Content-Type", "application/json")
        .body(
            json!({ "client_id": client_id, "client_secret": client_secret, "code": code })
                .to_string(),
        )
        .send()
        .await
    else {
        return Redirect::to(&err_dest);
    };
    let v: Value =
        serde_json::from_slice(&resp.bytes().await.unwrap_or_default()).unwrap_or(Value::Null);
    let Some(access_token) = v["access_token"].as_str().filter(|s| !s.is_empty()) else {
        return Redirect::to(&err_dest);
    };
    let Ok(enc_tok) = ar_encryption::encrypt_deterministic(access_token) else {
        return Redirect::to(&err_dest);
    };
    let settings = json!({
        "scope": v["scope"].as_str().unwrap_or(""),
        "connected_at": chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true),
        "installation_id": uuid::Uuid::new_v4().to_string(),
        "custom_app_id": custom_app_id,
    });
    let _ = sqlx::query(
        "DELETE FROM integrations_hooks WHERE account_id = $1::bigint AND app_id = 'shopify'",
    )
    .bind(account_id)
    .execute(&st.db)
    .await;
    let _ = sqlx::query(
        "INSERT INTO integrations_hooks (account_id, app_id, hook_type, status, reference_id, access_token, shopify_refresh_token, settings, created_at, updated_at)
         VALUES ($1::bigint, 'shopify', 0, 1, $2, $3, NULL, $4, now(), now())",
    )
    .bind(account_id)
    .bind(&shop_domain)
    .bind(&enc_tok)
    .bind(&settings)
    .execute(&st.db)
    .await;
    Redirect::to(&dest)
}

async fn custom_webhook_events(
    State(st): State<AppState>,
    Path(account_id): Path<i64>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let enc_secret: Option<String> = sqlx::query_scalar(
        "SELECT client_secret FROM shopify_custom_apps WHERE account_id = $1 AND enabled IS TRUE LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(&st.db)
    .await?;
    let Some(enc_secret) = enc_secret else {
        return Err(ApiError::not_found());
    };
    let secret = ar_encryption::decrypt(&enc_secret);
    let hmac_hdr = headers
        .get("x-shopify-hmac-sha256")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_webhook_hmac(&body, hmac_hdr, &secret) {
        return Err(ApiError(StatusCode::UNAUTHORIZED, "Invalid HMAC".into()));
    }
    let topic = headers
        .get("x-shopify-topic")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if matches!(topic, "app/uninstalled" | "shop/redact") {
        sqlx::query("DELETE FROM integrations_hooks WHERE account_id = $1 AND app_id = 'shopify'")
            .bind(account_id as i32)
            .execute(&st.db)
            .await?;
    }
    Ok(StatusCode::OK)
}

async fn shopify_public_hook(db: &Db, account_id: i64) -> Result<(i64, String, Value), ApiError> {
    let row: Option<(i64, Option<String>, Option<Value>)> = sqlx::query_as(
        "SELECT id::bigint, reference_id, settings FROM integrations_hooks
         WHERE account_id = $1::bigint AND app_id = 'shopify' AND status = 1
           AND COALESCE(settings->>'custom_app_id', '') = ''
         ORDER BY id LIMIT 1",
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    let (hook_id, shop_opt, settings_opt) = row.ok_or_else(ApiError::not_found)?;
    let shop = shop_opt.unwrap_or_default();
    let settings = settings_opt.unwrap_or_else(|| json!({}));
    Ok((hook_id, shop, settings))
}

fn shopify_theme_editor_url(shop: &str) -> Option<String> {
    let s = shop.trim();
    if s.is_empty() {
        None
    } else {
        Some(format!(
            "https://{s}/admin/themes/current/editor?context=apps"
        ))
    }
}

async fn storefront_widget_show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> Result<Json<Value>, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let (_hook_id, shop, settings) = shopify_public_hook(&st.db, account_id).await?;
    let token = settings["storefront_widget_website_token"]
        .as_str()
        .filter(|s| !s.is_empty());
    let inbox_id: Option<i64> = if let Some(tok) = token {
        sqlx::query_scalar(
            "SELECT i.id::bigint FROM inboxes i
             JOIN channel_web_widgets w ON w.id = i.channel_id AND i.channel_type = 'Channel::WebWidget'
             WHERE i.account_id = $1::bigint AND w.website_token = $2
             LIMIT 1",
        )
        .bind(account_id)
        .bind(tok)
        .fetch_optional(&st.db)
        .await?
    } else {
        None
    };
    let theme_editor_url = inbox_id.and_then(|_| shopify_theme_editor_url(&shop));
    Ok(Json(json!({
        "inbox_id": inbox_id,
        "theme_editor_url": theme_editor_url,
    })))
}

async fn storefront_widget_update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    require_account(&st.db, &user, account_id)
        .await?
        .require_admin()?;
    let (hook_id, shop, mut settings) = shopify_public_hook(&st.db, account_id).await?;
    let inbox_id = body["inbox_id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or_else(|| {
            ApiError(
                StatusCode::UNPROCESSABLE_ENTITY,
                "inbox_id is invalid".into(),
            )
        })?;
    let website_token: Option<String> = sqlx::query_scalar(
        "SELECT w.website_token FROM inboxes i
         JOIN channel_web_widgets w ON w.id = i.channel_id AND i.channel_type = 'Channel::WebWidget'
         WHERE i.account_id = $1::bigint AND i.id = $2::bigint
         LIMIT 1",
    )
    .bind(account_id)
    .bind(inbox_id)
    .fetch_optional(&st.db)
    .await?;
    let website_token = website_token.ok_or_else(|| {
        ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "WebWidget inbox not found".into(),
        )
    })?;
    if !settings.is_object() {
        settings = json!({});
    }
    settings["storefront_widget_website_token"] = json!(website_token);
    sqlx::query(
        "UPDATE integrations_hooks SET settings = $2, updated_at = now() WHERE id = $1::bigint AND account_id = $3::bigint",
    )
    .bind(hook_id)
    .bind(settings)
    .bind(account_id)
    .execute(&st.db)
    .await?;
    Ok(Json(json!({
        "inbox_id": inbox_id,
        "theme_editor_url": shopify_theme_editor_url(&shop),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shopify_customer_query_escaping() {
        assert_eq!(build_customer_query(None, Some("  ")), None);
        assert_eq!(
            build_customer_query(Some("a\"b\\c@example.com"), None),
            Some("email:\"a\\\"b\\\\c@example.com\"".into())
        );
        assert_eq!(
            build_customer_query(Some("a@b.com"), Some("+15551234")),
            Some("email:\"a@b.com\" OR phone:\"+15551234\"".into())
        );
    }

    #[test]
    fn shopify_graphql_order_formatting() {
        let node = json!({
            "legacyResourceId": "9001",
            "name": "#1001",
            "createdAt": "2026-11-28T00:00:00Z",
            "currencyCode": "USD",
            "displayFinancialStatus": "PAID",
            "displayFulfillmentStatus": "PARTIALLY_FULFILLED",
            "totalPriceSet": { "shopMoney": { "amount": "49.50", "currencyCode": "USD" } }
        });
        let out = format_graphql_order(&node, "demo.myshopify.com");
        assert_eq!(out["id"], 9001);
        assert_eq!(out["name"], "#1001");
        assert_eq!(out["total_price"], "49.50");
        assert_eq!(out["financial_status"], "paid");
        assert_eq!(out["fulfillment_status"], "partial");
        assert_eq!(
            out["admin_url"],
            "https://demo.myshopify.com/admin/orders/9001"
        );
    }

    #[test]
    fn shopify_expiring_token_parsing_and_window() {
        assert!(parse_expiring_token_payload(&json!({ "access_token": "x" }), None).is_none());
        let parsed = parse_expiring_token_payload(
            &json!({
                "access_token": "shpat_1",
                "refresh_token": "shprt_1",
                "scope": "read_orders",
                "expires_in": 3600,
                "refresh_token_expires_in": 86400
            }),
            None,
        )
        .unwrap();
        assert_eq!(parsed.access_token, "shpat_1");
        assert_eq!(parsed.refresh_token, "shprt_1");
        assert_eq!(parsed.scope, "read_orders");

        let now = chrono::Utc::now().timestamp();
        assert!(!access_token_refresh_due(&json!({}), now));
        assert!(access_token_refresh_due(
            &json!({ "access_token_expires_at": now + 60 }),
            now
        ));
        assert!(!access_token_refresh_due(
            &json!({ "access_token_expires_at": now + 61 }),
            now
        ));
        assert!(is_invalid_grant_response(
            reqwest::StatusCode::UNAUTHORIZED,
            &json!({})
        ));
        assert!(is_invalid_grant_response(
            reqwest::StatusCode::BAD_REQUEST,
            &json!({ "error": "invalid_grant" })
        ));
        assert!(!is_invalid_grant_response(
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
            &json!({})
        ));
    }
}
