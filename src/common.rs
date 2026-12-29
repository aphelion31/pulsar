//! Shared state, errors, auth extractor. Every handler module uses these.
use crate::tenant::Db;
use axum::{
    Json,
    extract::{FromRef, FromRequestParts},
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

use crate::cable::Hub;

#[derive(Clone)]
pub struct AppState {
    pub db: crate::tenant::Db,
    pub hub: Hub,
    pub public_dir: std::path::PathBuf,
    pub frontend_url: String,
}

/// `account_users.accepts_conversations` / `accepts_calls` exist only after Chatwoot's
/// AddWorkPreferencesToAccountUsers migration (Chatwoot main, not in released v4.19.1).
/// Detected once at startup; when absent, Pulsar reports Chatwoot's defaults (true) and ignores writes,
/// so it runs on a stock 4.19.1 database without altering Chatwoot's schema.
pub static HAS_WORK_PREFERENCES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub fn has_work_preferences() -> bool {
    *HAS_WORK_PREFERENCES.get().unwrap_or(&true)
}

/// SQL for the two work-preference columns of `account_users au`, or Chatwoot's defaults when absent.
pub fn work_pref_cols(alias: &str) -> String {
    if has_work_preferences() {
        format!("{alias}.accepts_conversations, {alias}.accepts_calls")
    } else {
        "true AS accepts_conversations, true AS accepts_calls".into()
    }
}

impl FromRef<AppState> for crate::tenant::Db {
    fn from_ref(s: &AppState) -> crate::tenant::Db {
        s.db.clone()
    }
}

/// Uniform error type. `?` on sqlx errors gives 500, `ApiError::not_found()` etc for others.
#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub String);

impl ApiError {
    pub fn not_found() -> Self {
        Self(StatusCode::NOT_FOUND, "Resource could not be found".into())
    }
    pub fn unauthorized() -> Self {
        Self(
            StatusCode::UNAUTHORIZED,
            "You need to sign in or sign up before continuing.".into(),
        )
    }
    pub fn forbidden() -> Self {
        Self(
            StatusCode::FORBIDDEN,
            "You are not authorized to do this action".into(),
        )
    }
    pub fn bad(msg: impl Into<String>) -> Self {
        Self(StatusCode::UNPROCESSABLE_ENTITY, msg.into())
    }
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::RowNotFound => Self::not_found(),
            e => {
                tracing::error!("db error: {e}");
                Self(StatusCode::INTERNAL_SERVER_ERROR, "Internal error".into())
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = if self.0 == StatusCode::UNAUTHORIZED {
            json!({ "errors": [self.1] })
        } else {
            json!({ "error": self.1, "message": self.1 })
        };
        (self.0, Json(body)).into_response()
    }
}

pub type ApiResult<T = Json<Value>> = Result<T, ApiError>;

/// Authenticated user. Accepts devise_token_auth headers (access-token, client, uid)
/// or `api_access_token` header (access_tokens table).
#[derive(Clone, Debug)]
pub struct CurrentUser {
    pub id: i64,
    pub email: String,
    pub name: String,
    pub pubsub_token: Option<String>,
    /// client id of the devise token used, for sign_out
    pub client: Option<String>,
}

/// Optional peer socket address extracted from `ConnectInfo` without failing in unit tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct OptionalPeerIp(pub Option<std::net::SocketAddr>);

impl<S: Send + Sync> FromRequestParts<S> for OptionalPeerIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
                .map(|ci| ci.0),
        ))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for CurrentUser
where
    crate::tenant::Db: FromRef<S>,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let db = crate::tenant::Db::from_ref(state);
        let h = |k: &str| {
            parts
                .headers
                .get(k)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };

        let api_token = h("api_access_token").or_else(|| {
            h("authorization").and_then(|a| a.strip_prefix("Bearer ").map(str::to_string))
        });
        if let (None, Some(tok)) = (h("access-token"), api_token) {
            let row: Option<(i64, String, String, Option<String>)> = sqlx::query_as(
                "SELECT u.id::bigint, COALESCE(u.email,''), u.name, u.pubsub_token FROM access_tokens t
                 JOIN users u ON u.id = t.owner_id AND t.owner_type = 'User' WHERE t.token = $1",
            )
            .bind(&tok)
            .fetch_optional(&db)
            .await?;
            let (id, email, name, pubsub_token) = row.ok_or_else(ApiError::unauthorized)?;
            return Ok(Self {
                id,
                email,
                name,
                pubsub_token,
                client: None,
            });
        }

        let (Some(token), Some(client), Some(uid)) = (h("access-token"), h("client"), h("uid"))
        else {
            return Err(ApiError::unauthorized());
        };
        let row: Option<(i64, String, String, Option<String>, Option<Value>)> = sqlx::query_as(
            "SELECT id::bigint, COALESCE(email,''), name, pubsub_token, tokens::jsonb FROM users WHERE uid = $1 AND provider = 'email'",
        )
        .bind(&uid)
        .fetch_optional(&db)
        .await?;
        let (id, email, name, pubsub_token, tokens) = row.ok_or_else(ApiError::unauthorized)?;
        if !crate::auth::token_valid(tokens.as_ref(), &client, &token) {
            return Err(ApiError::unauthorized());
        }
        Ok(Self {
            id,
            email,
            name,
            pubsub_token,
            client: Some(client),
        })
    }
}

/// Membership of the current user in the account from the URL. Use via `require_account`.
#[derive(Clone, Debug)]
pub struct AccountUser {
    pub account_id: i64,
    pub user_id: i64,
    pub role: i32, // 0 agent, 1 administrator
    /// Custom role permissions for agents that have one (Chatwoot enterprise). None = plain agent/admin.
    pub custom_perms: Option<Vec<String>>,
}

impl AccountUser {
    pub fn is_admin(&self) -> bool {
        self.role == 1
    }
    pub fn can_export_contacts(&self) -> bool {
        self.is_admin()
            || self
                .custom_perms
                .as_ref()
                .is_some_and(|p| p.iter().any(|x| x == "contact_manage"))
    }
    pub fn require_admin(&self) -> Result<(), ApiError> {
        if self.is_admin() {
            Ok(())
        } else {
            Err(ApiError::forbidden())
        }
    }
    /// SQL predicate over conversation alias `c` for the custom-role scope (Chatwoot
    /// Enterprise::Conversations::PermissionFilterService). Chatwoot #11885/#13193: list, show and
    /// search must all honor it. Only constants are interpolated; `$uid` is replaced by the bound user param.
    pub fn custom_scope_sql(&self, uid_param: &str) -> String {
        let Some(p) = self.custom_perms.as_ref().filter(|_| !self.is_admin()) else {
            return "TRUE".into();
        };
        let has = |k: &str| p.iter().any(|x| x == k);
        if has("conversation_manage") {
            return "TRUE".into();
        }
        let mut clauses = Vec::new();
        if has("conversation_unassigned_manage") {
            clauses.push("(c.assignee_id IS NULL AND c.assignee_agent_bot_id IS NULL)".to_string());
        }
        if has("conversation_participating_manage") {
            clauses.push(format!(
                "c.id IN (SELECT conversation_id FROM conversation_participants WHERE user_id = {uid_param})"
            ));
        }
        if clauses.is_empty() {
            "FALSE".into()
        } else {
            format!(
                "((c.assignee_id = {uid_param}) OR {})",
                clauses.join(" OR ")
            )
        }
    }
}

/// Verify `user` belongs to `account_id`. Every `/api/v1/accounts/{account_id}/...` handler must call this.
pub async fn require_account(
    db: &Db,
    user: &CurrentUser,
    account_id: i64,
) -> Result<AccountUser, ApiError> {
    let role: Option<(i32, Option<Vec<String>>, bool)> = sqlx::query_as(
        "SELECT COALESCE(au.role,0), CASE WHEN au.custom_role_id IS NULL THEN NULL ELSE COALESCE(cr.permissions, ARRAY[]::text[]) END,
                COALESCE(a.settings->>'enforce_mfa', 'false') = 'true' AND u.otp_required_for_login IS NOT TRUE
         FROM account_users au
         JOIN accounts a ON a.id = au.account_id
         JOIN users u ON u.id = au.user_id
         LEFT JOIN custom_roles cr ON cr.id = au.custom_role_id AND cr.account_id = au.account_id
         WHERE au.account_id = $1 AND au.user_id = $2",
    )
    .bind(account_id)
    .bind(user.id)
    .fetch_optional(db)
    .await?;
    let (role, custom_perms, needs_mfa) = role.ok_or_else(ApiError::unauthorized)?;
    if needs_mfa {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Enable MFA in your profile to access this account".into(),
        ));
    }
    Ok(AccountUser {
        account_id,
        user_id: user.id,
        role,
        custom_perms,
    })
}

pub async fn account_feature_enabled(
    db: &Db,
    account_id: i64,
    feature: &str,
) -> Result<bool, ApiError> {
    let flags: Option<(i64, i64)> = sqlx::query_as(
        "SELECT COALESCE(feature_flags, 0)::bigint, COALESCE(feature_flags_ext_1, 0)::bigint
         FROM accounts WHERE id = $1",
    )
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    Ok(flags.is_some_and(|(ff, ext)| crate::auth::enabled_features(ff, ext).contains_key(feature)))
}

/// Chatwoot filter and automation conditions share the same key types.
pub fn validate_condition_keys(c: &Value) -> Result<(), ApiError> {
    if !c["attribute_key"].is_string()
        || !c["filter_operator"].is_string()
        || !(c["custom_attribute_type"].is_null() || c["custom_attribute_type"].is_string())
    {
        return Err(ApiError::bad("Invalid value"));
    }
    if !c["query_operator"].is_null()
        && !c["query_operator"].as_str().is_some_and(|op| {
            op.is_empty() || op.eq_ignore_ascii_case("and") || op.eq_ignore_ascii_case("or")
        })
    {
        return Err(ApiError::bad("Invalid query operator"));
    }
    Ok(())
}

/// Rails-style `to_i` for optional timestamps (nil -> 0).
pub fn ts(t: Option<chrono::NaiveDateTime>) -> i64 {
    t.map(|t| t.and_utc().timestamp()).unwrap_or(0)
}

pub fn now() -> chrono::NaiveDateTime {
    chrono::Utc::now().naive_utc()
}

/// Sign JSON claims for one purpose. A token is only valid for the purpose it was signed for.
pub(crate) fn sign_oauth_claims(purpose: &str, claims: &Value) -> String {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use hmac::{Hmac, Mac};
    use sha2_compat::Sha256;

    let secret =
        std::env::var("SECRET_KEY_BASE").unwrap_or_else(|_| "pulsar-dev-secret-change-me".into());
    let body = serde_json::to_vec(claims).unwrap_or_default();
    let payload_b64 = URL_SAFE_NO_PAD.encode(&body);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(purpose.as_bytes());
    mac.update(b"\0");
    mac.update(payload_b64.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{payload_b64}.{sig_b64}")
}

/// Verify HMAC signature and `exp` on an OAuth state token signed by `sign_oauth_claims`.
pub(crate) fn verify_oauth_claims(purpose: &str, token: &str) -> Option<Value> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use hmac::{Hmac, Mac};
    use sha2_compat::Sha256;

    let (payload_b64, sig_b64) = token.split_once('.')?;
    let sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let secret =
        std::env::var("SECRET_KEY_BASE").unwrap_or_else(|_| "pulsar-dev-secret-change-me".into());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
    mac.update(purpose.as_bytes());
    mac.update(b"\0");
    mac.update(payload_b64.as_bytes());
    mac.verify_slice(&sig).ok()?;
    let bytes = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    if claims["exp"].as_i64()? <= chrono::Utc::now().timestamp() {
        return None;
    }
    Some(claims)
}

const CONNECTION_OAUTH_TTL: i64 = 15 * 60;

pub(crate) fn secret_key_base_is_placeholder(value: Option<&str>) -> bool {
    matches!(
        value
            .unwrap_or_default()
            .trim()
            .replace(['\'', '"'], "")
            .as_str(),
        "" | "pulsar-dev-secret-change-me"
            | "replace_with_lengthy_secure_hex"
            | "replace_with_your_own_secret_string"
            | "replace_with_your_super_duper_secret_key_base"
            | "wsedrfghjhygtfrdecfvbhnygtfvbtyftctdrxresxcygvujhb"
            | "precompile_placeholder"
            | "<long-secret-key>"
    )
}

pub(crate) fn secret_key_base_status() -> &'static str {
    if secret_key_base_is_placeholder(std::env::var("SECRET_KEY_BASE").ok().as_deref()) {
        "placeholder"
    } else {
        "configured"
    }
}

fn oauth_browser_cookie(
    provider: &str,
    value: &str,
    ttl: i64,
    frontend: &str,
) -> axum::http::HeaderValue {
    let secure = if frontend.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    axum::http::HeaderValue::from_str(&format!(
        "pulsar_{provider}_connection_state={value}; Path=/{provider}/callback; HttpOnly; SameSite=Lax; Max-Age={ttl}{secure}"
    )).expect("static provider and URL-safe cookie value")
}

fn oauth_browser_digest(value: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub(crate) fn start_connection_oauth(
    provider: &str,
    frontend: &str,
    mut claims: Value,
) -> (String, axum::http::HeaderValue) {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    claims["browser"] = json!(oauth_browser_digest(&nonce));
    claims["provider"] = json!(provider);
    claims["exp"] = json!(chrono::Utc::now().timestamp() + CONNECTION_OAUTH_TTL);
    (
        sign_oauth_claims(&format!("connection_oauth:{provider}"), &claims),
        oauth_browser_cookie(provider, &nonce, CONNECTION_OAUTH_TTL, frontend),
    )
}

pub(crate) fn connection_oauth_claims(
    provider: &str,
    headers: &axum::http::HeaderMap,
    state: Option<&String>,
) -> Option<Value> {
    let cookie =
        crate::super_admin::cookie_value(headers, &format!("pulsar_{provider}_connection_state"))?;
    let claims = verify_oauth_claims(&format!("connection_oauth:{provider}"), state?)?;
    let digest = claims["browser"].as_str()?;
    let expiration = claims["exp"].as_i64()?;
    if claims["provider"].as_str()? != provider
        || expiration <= chrono::Utc::now().timestamp()
        || !crate::mfa::ct_eq(digest.as_bytes(), oauth_browser_digest(&cookie).as_bytes())
    {
        return None;
    }
    Some(claims)
}

pub(crate) fn consume_connection_oauth(
    provider: &str,
    frontend: &str,
    mut response: Response,
) -> Response {
    response.headers_mut().append(
        axum::http::header::SET_COOKIE,
        oauth_browser_cookie(provider, "", 0, frontend),
    );
    response
}

#[cfg(test)]
mod upstream_guard_tests {
    use super::*;
    use axum::http::{HeaderMap, header};

    #[test]
    fn connection_oauth_requires_the_starting_browser_and_provider() {
        for provider in ["google", "microsoft", "instagram", "tiktok", "notion"] {
            let base = "https://example.test";
            let (state, cookie) = start_connection_oauth(provider, base, json!({"account_id": 42}));
            let (other_state, _) =
                start_connection_oauth(provider, base, json!({"account_id": 42}));
            assert_ne!(state, other_state);
            let mut headers = HeaderMap::new();
            assert!(connection_oauth_claims(provider, &headers, Some(&state)).is_none());
            let cookie = cookie.to_str().unwrap();
            assert!(cookie.contains(&format!("Path=/{provider}/callback")));
            assert!(cookie.contains("HttpOnly; SameSite=Lax; Max-Age=900; Secure"));
            headers.insert(
                header::COOKIE,
                cookie.split(';').next().unwrap().parse().unwrap(),
            );
            assert!(connection_oauth_claims(provider, &headers, Some(&other_state)).is_none());
            assert!(connection_oauth_claims(provider, &headers, None).is_none());
            assert_eq!(
                connection_oauth_claims(provider, &headers, Some(&state)).unwrap()["account_id"],
                42
            );
            let response = consume_connection_oauth(provider, base, StatusCode::OK.into_response());
            assert!(
                response.headers()[header::SET_COOKIE]
                    .to_str()
                    .unwrap()
                    .contains("Max-Age=0")
            );
        }
    }

    #[test]
    fn signed_claims_are_separated_by_purpose() {
        let claims = json!({"exp": chrono::Utc::now().timestamp() + 60});
        let token = sign_oauth_claims("one", &claims);
        assert_eq!(verify_oauth_claims("one", &token), Some(claims));
        assert!(verify_oauth_claims("two", &token).is_none());
    }

    #[test]
    fn signed_claims_require_an_expiry() {
        for claims in [json!({}), json!({"exp": "invalid"}), json!({"exp": 0})] {
            assert!(verify_oauth_claims("test", &sign_oauth_claims("test", &claims)).is_none());
        }
        let claims = json!({"exp": chrono::Utc::now().timestamp() + 60});
        assert_eq!(
            verify_oauth_claims("test", &sign_oauth_claims("test", &claims)),
            Some(claims)
        );
    }

    #[test]
    fn detects_known_secret_placeholders_not_configured_values() {
        for key in [
            None,
            Some(""),
            Some(" \"replace_with_lengthy_secure_hex\"\n"),
            Some("replace_with_your_own_secret_string"),
            Some("replace_with_your_super_duper_secret_key_base"),
            Some("wsedrfghjhygtfrdecfvbhnygtfvbtyftctdrxresxcygvujhb"),
            Some("precompile_placeholder"),
            Some("<long-secret-key>"),
            Some("pulsar-dev-secret-change-me"),
        ] {
            assert!(secret_key_base_is_placeholder(key));
        }
        for key in [
            uuid::Uuid::new_v4().simple().to_string(),
            format!("{}{}", uuid::Uuid::new_v4(), uuid::Uuid::new_v4()),
        ] {
            assert!(!secret_key_base_is_placeholder(Some(&key)));
        }
    }
}
