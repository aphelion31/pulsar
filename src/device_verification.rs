//! Emailed code for password sign-ins from an unrecognized device (Chatwoot `DeviceVerification`).
//! Off unless `DEVICE_VERIFICATION_ENABLED` is set in the super admin settings.
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use rand::Rng;
use serde_json::{Value, json};

use crate::auth::{check_window_rate_limit, random_token, reset_digest};
use crate::common::{ApiError, ApiResult, sign_oauth_claims, verify_oauth_claims};
use crate::listeners::notifications::html_escape;
use crate::registration::load_config;
use crate::tenant::Db;

const CHALLENGE: &str = "device_verification";
const TRUST: &str = "device_trust";
const CODE_TTL_SECS: i64 = 600;
const TRUST_TTL_SECS: i64 = 30 * 86_400;
const MAX_ATTEMPTS: usize = 5;
const DAILY_CHALLENGES: usize = 10;

#[derive(sqlx::FromRow)]
pub struct User {
    id: i64,
    email: String,
    name: String,
    encrypted_password: String,
    device_trust_version: i32,
}

impl User {
    /// Changes with the email, the password or "forget trusted devices", so every trust cookie, pending
    /// code and used-up daily budget ends with the credentials it was made for.
    fn stamp(&self) -> String {
        reset_digest(&format!(
            "device:{}:{}:{}:{}",
            self.id, self.email, self.encrypted_password, self.device_trust_version
        ))
    }
}

/// Only confirmed password users without an authenticator app are asked for an emailed code.
async fn find_user(db: &Db, id: i64) -> ApiResult<Option<User>> {
    Ok(sqlx::query_as(
        "SELECT id::bigint AS id, email, name, encrypted_password, device_trust_version FROM users
         WHERE id = $1 AND provider = 'email' AND confirmed_at IS NOT NULL
           AND NOT COALESCE(otp_required_for_login, false) AND email IS NOT NULL",
    )
    .bind(id)
    .fetch_optional(db)
    .await?)
}

pub(crate) fn is_on(value: &str) -> bool {
    matches!(value.trim(), "true" | "1")
}

fn is_exempt(list: &str, email: &str) -> bool {
    list.lines().any(|l| l.trim().eq_ignore_ascii_case(email))
}

fn cookie_name(id: i64) -> String {
    format!("pulsar_device_{id}")
}

fn is_trusted(headers: &HeaderMap, user: &User) -> bool {
    crate::super_admin::cookie_value(headers, &cookie_name(user.id))
        .and_then(|c| verify_oauth_claims(TRUST, &c))
        .is_some_and(|c| c["stamp"] == user.stamp())
}

pub fn trust_cookie(user: &User) -> HeaderValue {
    let exp = chrono::Utc::now().timestamp() + TRUST_TTL_SECS;
    let value = sign_oauth_claims(TRUST, &json!({ "stamp": user.stamp(), "exp": exp }));
    let secure = if std::env::var("FRONTEND_URL").is_ok_and(|u| u.starts_with("https://")) {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={TRUST_TTL_SECS}{secure}",
        cookie_name(user.id)
    ))
    .expect("URL-safe cookie value")
}

fn code_digest(jti: &str, code: &str) -> String {
    reset_digest(&format!("device-code:{jti}:{code}"))
}

/// Mails a code and returns the challenge token, or `None` when this sign-in needs no code.
pub async fn challenge(
    db: &Db,
    user_id: i64,
    headers: &HeaderMap,
    ip: &str,
) -> ApiResult<Option<String>> {
    if !is_on(&load_config(db, "DEVICE_VERIFICATION_ENABLED", "false").await) {
        return Ok(None);
    }
    let Some(user) = find_user(db, user_id).await? else {
        return Ok(None);
    };
    let exempt = load_config(db, "DEVICE_VERIFICATION_EXEMPT_EMAILS", "").await;
    if is_exempt(&exempt, &user.email) || is_trusted(headers, &user) {
        return Ok(None);
    }
    let undelivered = || {
        ApiError(
            StatusCode::SERVICE_UNAVAILABLE,
            "The verification code could not be emailed, try again later".into(),
        )
    };
    if !crate::mailer::configured() {
        tracing::error!("device verification is on but SMTP is not configured");
        return Err(undelivered());
    }
    let stamp = user.stamp();
    if check_window_rate_limit(
        db,
        &format!("device:issue:{stamp}"),
        86_400,
        DAILY_CHALLENGES,
    )
    .await
    .is_some()
    {
        return Err(ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many verification attempts, try again later or reset your password".into(),
        ));
    }
    let jti = random_token(12);
    let code = format!("{:06}", rand::thread_rng().gen_range(0..1_000_000));
    let brand = brand(db).await;
    let html = mail_html(
        &user.name,
        &format!(
            "We noticed a sign-in to your {brand}account from a device we haven't seen before. Enter this code to finish signing in. It expires in 10 minutes."
        ),
        Some(&code),
        &device_label(headers),
        ip,
        "If this wasn't you, you can safely ignore this email.",
    );
    crate::mailer::send_html(&user.email, &format!("Your {brand}verification code"), html)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, user_id, "device verification mail failed");
            undelivered()
        })?;
    Ok(Some(sign_oauth_claims(
        CHALLENGE,
        &json!({
            "uid": user.id,
            "stamp": stamp,
            "code": code_digest(&jti, &code),
            "jti": jti,
            "exp": chrono::Utc::now().timestamp() + CODE_TTL_SECS,
        }),
    )))
}

/// Claims of a challenge token. `None` means the token belongs to the authenticator app step.
pub fn decode(token: &str) -> Option<Value> {
    verify_oauth_claims(CHALLENGE, token).filter(|c| c["uid"].is_i64() && c["jti"].is_string())
}

fn code_matches(claims: &Value, code: &str) -> bool {
    let digest = code_digest(claims["jti"].as_str().unwrap_or_default(), code.trim());
    claims["code"]
        .as_str()
        .is_some_and(|c| crate::mfa::ct_eq(c.as_bytes(), digest.as_bytes()))
}

fn refused(msg: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, msg.into())
}

pub async fn redeem(db: &Db, claims: &Value, code: Option<&str>) -> ApiResult<User> {
    let jti = claims["jti"].as_str().unwrap_or_default();
    let user = match claims["uid"].as_i64() {
        Some(id) => find_user(db, id).await?,
        None => None,
    };
    let user = user
        .filter(|u| claims["stamp"] == u.stamp())
        .ok_or_else(|| refused("Your account changed since this code was issued, sign in again"))?;
    let code = code
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| refused("Enter the 6-digit code we sent to your email."))?;
    // Counted before the comparison, so parallel guesses cannot pass the cap.
    if check_window_rate_limit(
        db,
        &format!("device:try:{jti}"),
        CODE_TTL_SECS,
        MAX_ATTEMPTS,
    )
    .await
    .is_some()
    {
        return Err(refused(
            "Too many incorrect codes, sign in again to get a new one",
        ));
    }
    if !code_matches(claims, code) {
        return Err(refused(
            "Incorrect code. Enter the 6-digit code we sent to your email.",
        ));
    }
    if check_window_rate_limit(db, &format!("device:used:{jti}"), CODE_TTL_SECS, 1)
        .await
        .is_some()
    {
        return Err(refused(
            "Verification code expired, sign in again to get a new one",
        ));
    }
    Ok(user)
}

/// Tells the user about the new device. Sign-in is already done, so a mail failure is only logged.
pub fn notify_new_device(db: &Db, user: User, headers: &HeaderMap, ip: &str) {
    let (db, device, ip) = (db.clone(), device_label(headers), ip.to_owned());
    tokio::spawn(async move {
        let brand = brand(&db).await;
        let html = mail_html(
            &user.name,
            &format!("A new device just signed in to your {brand}account."),
            None,
            &device,
            &ip,
            "If this was you, no action is needed. If you don't recognize this activity, reset your password and sign out of your other devices from Profile Settings.",
        );
        let subject = format!("A new device signed in to your {brand}account");
        if let Err(e) = crate::mailer::send_html(&user.email, &subject, html).await {
            tracing::warn!(error = %e, "new device mail failed");
        }
    });
}

/// Brand name with a trailing space, or nothing for an instance that is unbranded on purpose.
async fn brand(db: &Db) -> String {
    match crate::web::global_config(db).await.get("BRAND_NAME") {
        Some(Value::String(s)) if s.trim().is_empty() => String::new(),
        Some(Value::String(s)) => format!("{} ", s.trim()),
        _ => "Pulsar ".into(),
    }
}

fn device_label(headers: &HeaderMap) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    // Order matters: Edge and Opera also say Chrome, Chrome also says Safari, Android also says Linux.
    let find = |names: &[(&str, &'static str)]| {
        names
            .iter()
            .find(|(needle, _)| ua.contains(needle))
            .map(|(_, name)| *name)
    };
    let browser = find(&[
        ("Edg", "Edge"),
        ("OPR/", "Opera"),
        ("Firefox/", "Firefox"),
        ("Chrome/", "Chrome"),
        ("Safari/", "Safari"),
    ]);
    let platform = find(&[
        ("iPhone", "iOS"),
        ("iPad", "iPadOS"),
        ("Android", "Android"),
        ("Windows", "Windows"),
        ("Mac OS X", "macOS"),
        ("Linux", "Linux"),
    ]);
    match (browser, platform) {
        (Some(b), Some(p)) => format!("{b} on {p}"),
        (Some(one), None) | (None, Some(one)) => one.into(),
        (None, None) => "Unknown".into(),
    }
}

fn mail_html(
    name: &str,
    intro: &str,
    code: Option<&str>,
    device: &str,
    ip: &str,
    outro: &str,
) -> String {
    let code = code
        .map(|c| format!("<p style=\"font-size:28px;letter-spacing:6px\"><strong>{c}</strong></p>"))
        .unwrap_or_default();
    format!(
        "<p>Hi {},</p><p>{}</p>{code}<p>Browser: {device}<br>IP address: {}</p><p>{}</p>",
        html_escape(name),
        html_escape(intro),
        html_escape(ip),
        html_escape(outro)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user() -> User {
        User {
            id: 7,
            email: "ann@example.com".into(),
            name: "Ann".into(),
            encrypted_password: "hash".into(),
            device_trust_version: 0,
        }
    }

    fn with_cookie(user: &User) -> HeaderMap {
        let set = trust_cookie(user);
        let pair = set.to_str().unwrap().split(';').next().unwrap();
        HeaderMap::from_iter([(header::COOKIE, pair.parse().unwrap())])
    }

    #[test]
    fn a_trusted_device_ends_with_the_credentials() {
        let headers = with_cookie(&user());
        assert!(is_trusted(&headers, &user()));
        assert!(!is_trusted(&HeaderMap::new(), &user()));
        for changed in [
            User {
                encrypted_password: "new".into(),
                ..user()
            },
            User {
                email: "bob@example.com".into(),
                ..user()
            },
            User {
                device_trust_version: 1,
                ..user()
            },
            User { id: 8, ..user() },
        ] {
            assert!(!is_trusted(&headers, &changed));
        }
    }

    #[test]
    fn a_trust_cookie_is_not_a_challenge() {
        let headers = with_cookie(&user());
        let cookie = crate::super_admin::cookie_value(&headers, &cookie_name(7)).unwrap();
        assert!(decode(&cookie).is_none());
        assert!(decode(&crate::mfa::issue_mfa_token(7)).is_none());
    }

    #[test]
    fn only_the_mailed_code_matches() {
        let claims = json!({ "jti": "a", "code": code_digest("a", "012345") });
        assert!(code_matches(&claims, " 012345 "));
        assert!(!code_matches(&claims, "12345"));
        assert!(!code_matches(
            &json!({ "jti": "b", "code": claims["code"] }),
            "012345"
        ));
        assert!(!code_matches(&json!({ "jti": "a" }), "012345"));
    }

    #[test]
    fn exempt_emails_are_one_per_line() {
        assert!(is_exempt(
            "bot@example.com\n Ann@Example.com \n",
            "ann@example.com"
        ));
        assert!(!is_exempt("", "ann@example.com"));
    }

    #[test]
    fn mail_escapes_the_name_and_names_the_device() {
        let ua =
            "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 Chrome/140.0 Safari/537.36 Edg/140.0";
        let headers = HeaderMap::from_iter([(header::USER_AGENT, ua.parse().unwrap())]);
        let html = mail_html(
            "<b>x",
            "Hi",
            Some("012345"),
            &device_label(&headers),
            "1.2.3.4",
            "Bye",
        );
        assert!(html.contains("Edge on Windows") && html.contains("012345"));
        assert!(!html.contains("<b>x"));
    }
}
