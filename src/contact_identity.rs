//! Chatwoot ContactIdentity verification (`#16779` JWT strategy foundation).
//! The default verifier strategy remains HMAC-only until widget/public API callers enable JWT.
#![allow(dead_code)]

use crate::tenant::Db;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::{Map, Value, json};
use sha2_compat::{Digest, Sha256};

use crate::common::{ApiError, now};

pub const MAX_KEYS_PER_INBOX: i64 = 2;
pub const JWT_ALGORITHM: &str = "HS256";
pub const VERIFIABLE_ATTRIBUTES: &[&str] = &["identifier", "name", "email", "phone_number"];
pub const VERIFICATION_SOURCES: &[&str] = &["jwt"];
pub const IDENTITY_LOCK_NAMESPACE: i32 = -2;
pub const ATTRIBUTE_CLAIMS: &[&str] = &[
    "name",
    "email",
    "phone_number",
    "avatar_url",
    "custom_attributes",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofStatus {
    None,
    Verified,
    Invalid,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Proof {
    pub status: ProofStatus,
    pub identifier: Option<String>,
    pub attributes: Map<String, Value>,
}

impl Proof {
    pub fn none() -> Self {
        Self {
            status: ProofStatus::None,
            identifier: None,
            attributes: Map::new(),
        }
    }

    pub fn verified(identifier: Option<String>, attributes: Map<String, Value>) -> Self {
        Self {
            status: ProofStatus::Verified,
            identifier,
            attributes,
        }
    }

    pub fn invalid() -> Self {
        Self {
            status: ProofStatus::Invalid,
            identifier: None,
            attributes: Map::new(),
        }
    }

    pub fn is_none(&self) -> bool {
        self.status == ProofStatus::None
    }

    pub fn is_verified(&self) -> bool {
        self.status == ProofStatus::Verified
    }

    pub fn is_invalid(&self) -> bool {
        self.status == ProofStatus::Invalid
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Hmac,
    Jwt,
}

/// Keeps JWT disabled by default until callers compare the identifier carried inside the token.
pub const DEFAULT_STRATEGIES: &[Strategy] = &[Strategy::Hmac];
pub const ALL_STRATEGIES: &[Strategy] = &[Strategy::Hmac, Strategy::Jwt];

pub struct VerifyInput<'a> {
    pub hmac_token: Option<&'a str>,
    pub identifier: Option<&'a str>,
    pub identifier_hash: Option<&'a str>,
    pub identity_token: Option<&'a Value>,
    pub signing_secrets: &'a [String],
}

fn hmac_presented(input: &VerifyInput<'_>) -> bool {
    input
        .identifier_hash
        .is_some_and(|hash| !hash.trim().is_empty())
}

fn jwt_presented(input: &VerifyInput<'_>) -> bool {
    match input.identity_token {
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Null) | None => false,
        Some(_) => true,
    }
}

pub fn verify_hmac_proof(
    hmac_token: Option<&str>,
    identifier: Option<&str>,
    identifier_hash: Option<&str>,
) -> Proof {
    let Some(token) = hmac_token.map(str::trim).filter(|s| !s.is_empty()) else {
        return Proof::invalid();
    };
    let Some(ident) = identifier.filter(|s| !s.trim().is_empty()) else {
        return Proof::invalid();
    };
    let Some(hash) = identifier_hash.map(str::trim).filter(|s| !s.is_empty()) else {
        return Proof::invalid();
    };
    let Ok(decoded) = hex::decode(hash) else {
        return Proof::invalid();
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(token.as_bytes()) else {
        return Proof::invalid();
    };
    mac.update(ident.as_bytes());
    if mac.verify_slice(&decoded).is_ok() {
        Proof::verified(None, Map::new())
    } else {
        Proof::invalid()
    }
}

fn verify_time_claims(claims: &Map<String, Value>, now_unix: i64) -> bool {
    // `iat` only has to be a number, clocks are not compared.
    if claims
        .get("iat")
        .is_some_and(|v| !v.as_f64().is_some_and(f64::is_finite))
    {
        return false;
    }
    // Reject non-numeric exp/nbf values before comparing against current unix timestamp.
    if let Some(exp_val) = claims.get("exp") {
        let Some(exp) = exp_val.as_f64().filter(|v| v.is_finite()) else {
            return false;
        };
        if (now_unix as f64) >= exp {
            return false;
        }
    }
    if let Some(nbf_val) = claims.get("nbf") {
        let Some(nbf) = nbf_val.as_f64().filter(|v| v.is_finite()) else {
            return false;
        };
        if (now_unix as f64) < nbf {
            return false;
        }
    }
    true
}

fn extract_identifier(claims: &Map<String, Value>) -> Option<String> {
    match claims.get("identifier")? {
        Value::String(s) => {
            if s.trim().is_empty() {
                None
            } else {
                Some(s.clone())
            }
        }
        Value::Number(n) => {
            if n.as_i64().is_some() || n.as_u64().is_some() {
                Some(n.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

pub fn verify_jwt_proof_at(
    identity_token: Option<&Value>,
    signing_secrets: &[String],
    now_unix: i64,
) -> Proof {
    let Some(Value::String(token)) = identity_token else {
        return Proof::invalid();
    };
    if signing_secrets.is_empty() {
        return Proof::invalid();
    }

    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Proof::invalid();
    };
    if header_b64.is_empty() || payload_b64.is_empty() || sig_b64.is_empty() {
        return Proof::invalid();
    }

    let Ok(header_bytes) = URL_SAFE_NO_PAD.decode(header_b64) else {
        return Proof::invalid();
    };
    let Ok(Value::Object(header)) = serde_json::from_slice::<Value>(&header_bytes) else {
        return Proof::invalid();
    };
    if header.get("alg").and_then(Value::as_str) != Some(JWT_ALGORITHM) {
        return Proof::invalid();
    }

    let Ok(sig_bytes) = URL_SAFE_NO_PAD.decode(sig_b64) else {
        return Proof::invalid();
    };
    let signing_input = format!("{header_b64}.{payload_b64}");

    // Token header does not identify the signing key; any current inbox secret may verify it.
    let valid_sig = signing_secrets.iter().any(|secret| {
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
            return false;
        };
        mac.update(signing_input.as_bytes());
        mac.verify_slice(&sig_bytes).is_ok()
    });
    if !valid_sig {
        return Proof::invalid();
    }

    let Ok(payload_bytes) = URL_SAFE_NO_PAD.decode(payload_b64) else {
        return Proof::invalid();
    };
    let Ok(Value::Object(claims)) = serde_json::from_slice::<Value>(&payload_bytes) else {
        return Proof::invalid();
    };

    if !verify_time_claims(&claims, now_unix) {
        return Proof::invalid();
    }

    let Some(identifier) = extract_identifier(&claims) else {
        return Proof::invalid();
    };

    let mut attributes = Map::new();
    for &key in ATTRIBUTE_CLAIMS {
        if let Some(val) = claims.get(key) {
            attributes.insert(key.to_string(), val.clone());
        }
    }

    Proof::verified(Some(identifier), attributes)
}

pub fn verify_jwt_proof(identity_token: Option<&Value>, signing_secrets: &[String]) -> Proof {
    verify_jwt_proof_at(
        identity_token,
        signing_secrets,
        chrono::Utc::now().timestamp(),
    )
}

pub fn verify_at(input: &VerifyInput<'_>, strategies: &[Strategy], now_unix: i64) -> Proof {
    let presented: Vec<Strategy> = strategies
        .iter()
        .copied()
        .filter(|strategy| match strategy {
            Strategy::Hmac => hmac_presented(input),
            Strategy::Jwt => jwt_presented(input),
        })
        .collect();

    match presented.as_slice() {
        [] => Proof::none(),
        [Strategy::Hmac] => {
            verify_hmac_proof(input.hmac_token, input.identifier, input.identifier_hash)
        }
        [Strategy::Jwt] => {
            verify_jwt_proof_at(input.identity_token, input.signing_secrets, now_unix)
        }
        _ => Proof::invalid(),
    }
}

pub fn verify(input: &VerifyInput<'_>, strategies: &[Strategy]) -> Proof {
    verify_at(input, strategies, chrono::Utc::now().timestamp())
}

pub async fn load_inbox_signing_secrets(
    db: &Db,
    account_id: i64,
    inbox_id: i64,
) -> Result<Vec<String>, ApiError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT secret FROM contact_identity_signing_keys WHERE inbox_id = $1 AND account_id = $2 ORDER BY id ASC",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_all(db)
    .await?;

    Ok(rows
        .into_iter()
        .map(|stored| crate::ar_encryption::decrypt(&stored))
        .collect())
}

pub async fn create_signing_key(
    db: &Db,
    account_id: i64,
    inbox_id: i64,
) -> Result<(i64, String), ApiError> {
    let mut tx = db.begin().await?;
    // Lock the inbox row so concurrent key creations cannot bypass MAX_KEYS_PER_INBOX.
    let inbox_exists: Option<i64> =
        sqlx::query_scalar("SELECT id FROM inboxes WHERE id = $1 AND account_id = $2 FOR UPDATE")
            .bind(inbox_id)
            .bind(account_id)
            .fetch_optional(&mut *tx)
            .await?;

    if inbox_exists.is_none() {
        return Err(ApiError::not_found());
    }

    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::bigint FROM contact_identity_signing_keys WHERE inbox_id = $1 AND account_id = $2",
    )
    .bind(inbox_id)
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;

    if count >= MAX_KEYS_PER_INBOX {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("An inbox can have at most {MAX_KEYS_PER_INBOX} signing keys"),
        ));
    }

    let mut buf = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut buf);
    let raw_secret = hex::encode(buf);
    let encrypted = crate::ar_encryption::encrypt(&raw_secret);
    let ts = now();

    let id: i64 = sqlx::query_scalar(
        "INSERT INTO contact_identity_signing_keys (account_id, inbox_id, secret, created_at, updated_at)
         VALUES ($1, $2, $3, $4, $4)
         RETURNING id",
    )
    .bind(account_id)
    .bind(inbox_id)
    .bind(&encrypted)
    .bind(ts)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((id, raw_secret))
}

pub fn verified_value_digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

pub fn attribute_verified(marks: &Value, attribute: &str, current_value: Option<&str>) -> bool {
    let Some(mark) = marks.get(attribute).and_then(Value::as_object) else {
        return false;
    };
    let Some(digest) = mark.get("digest").and_then(Value::as_str) else {
        return false;
    };
    digest == verified_value_digest(current_value.unwrap_or(""))
}

pub fn any_attribute_verified(
    marks: &Value,
    identifier: Option<&str>,
    name: Option<&str>,
    email: Option<&str>,
    phone_number: Option<&str>,
) -> bool {
    attribute_verified(marks, "identifier", identifier)
        || attribute_verified(marks, "name", name)
        || attribute_verified(marks, "email", email)
        || attribute_verified(marks, "phone_number", phone_number)
}

pub fn identity_verified(marks: &Value, identifier: Option<&str>) -> bool {
    identifier.is_some_and(|s| !s.is_empty()) && attribute_verified(marks, "identifier", identifier)
}

pub fn drop_stale_marks(
    marks: &Value,
    identifier: Option<&str>,
    name: Option<&str>,
    email: Option<&str>,
    phone_number: Option<&str>,
) -> Value {
    let Some(obj) = marks.as_object() else {
        return json!({});
    };
    let mut kept = Map::new();
    for (attr, current) in [
        ("identifier", identifier),
        ("name", name),
        ("email", email),
        ("phone_number", phone_number),
    ] {
        if attribute_verified(marks, attr, current)
            && let Some(entry) = obj.get(attr)
        {
            kept.insert(attr.into(), entry.clone());
        }
    }
    Value::Object(kept)
}

pub fn merge_verified_marks(
    existing: &Value,
    updates: &[(&str, &str)],
    source: &str,
) -> Result<Value, ApiError> {
    if !VERIFICATION_SOURCES.contains(&source) {
        return Err(ApiError::bad(format!(
            "Unknown verification source: {source}"
        )));
    }
    let mut out = existing.as_object().cloned().unwrap_or_default();
    for (attr, val) in updates {
        if VERIFIABLE_ATTRIBUTES.contains(attr) && !val.trim().is_empty() {
            out.insert(
                (*attr).into(),
                json!({
                    "source": source,
                    "digest": verified_value_digest(val),
                }),
            );
        }
    }
    Ok(Value::Object(out))
}

pub async fn clear_hmac_sessions_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    contact_id: i64,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE contact_inboxes
            SET hmac_verified = false, updated_at = now()
          WHERE contact_id = $1::bigint
            AND hmac_verified = true",
    )
    .bind(contact_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub fn advisory_lock_key(account_id: i64, identifier: &str) -> i32 {
    let json_key = serde_json::to_string(&(account_id, identifier))
        .unwrap_or_else(|_| format!("[{account_id},{identifier:?}]"));
    let hash = Sha256::digest(json_key.as_bytes());
    i32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]])
}

pub fn sanitize_verified_email(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim().to_lowercase();
    let (local, domain) = trimmed.split_once('@')?;
    if local.is_empty()
        || domain.is_empty()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || trimmed.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(trimmed)
}

pub fn sanitize_verified_phone(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    let rest = trimmed.strip_prefix('+')?;
    if rest.len() < 7 || rest.len() > 15 || !rest.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(trimmed.to_string())
}

pub struct VerifiedIdentifyParams {
    pub account_id: i64,
    pub contact_inbox_id: i64,
    pub source: String,
    pub identifier: String,
    pub name: Option<String>,
    pub email: Option<String>,
    pub phone_number: Option<String>,
    pub custom_attributes: Option<Value>,
}

#[derive(sqlx::FromRow)]
struct IdentifyContactRow {
    id: i64,
    identifier: Option<String>,
    name: Option<String>,
    email: Option<String>,
    phone_number: Option<String>,
    custom_attributes: Option<Value>,
    verified_attributes: Option<Value>,
}

async fn load_contact_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    account_id: i64,
    contact_id: i64,
) -> Result<IdentifyContactRow, ApiError> {
    sqlx::query_as::<_, IdentifyContactRow>(
        "SELECT id::bigint, identifier, name, email, phone_number, custom_attributes, verified_attributes
           FROM contacts
          WHERE account_id = $1::bigint AND id = $2::bigint",
    )
    .bind(account_id)
    .bind(contact_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(Into::into)
}

pub async fn verified_identify(db: &Db, params: VerifiedIdentifyParams) -> Result<i64, ApiError> {
    if !VERIFICATION_SOURCES.contains(&params.source.as_str()) {
        return Err(ApiError::bad(format!(
            "Unknown verification source: {}",
            params.source
        )));
    }
    let identifier = params.identifier.trim().to_string();
    if identifier.is_empty() {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Identifier can't be blank".into(),
        ));
    }

    let signed_name = params
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut signed_email = sanitize_verified_email(params.email.as_deref());
    let mut signed_phone = sanitize_verified_phone(params.phone_number.as_deref());

    let mut tx = db.begin().await?;
    let lock_key = advisory_lock_key(params.account_id, &identifier);
    sqlx::query("SELECT pg_advisory_xact_lock($1, $2)")
        .bind(IDENTITY_LOCK_NAMESPACE)
        .bind(lock_key)
        .execute(&mut *tx)
        .await?;

    let session_contact_id: i64 = sqlx::query_scalar(
        "SELECT ci.contact_id FROM contact_inboxes ci
         JOIN inboxes i ON i.id = ci.inbox_id AND i.account_id = $2
         WHERE ci.id = $1",
    )
    .bind(params.contact_inbox_id)
    .bind(params.account_id)
    .fetch_one(&mut *tx)
    .await?;
    let mut contact = load_contact_tx(&mut tx, params.account_id, session_contact_id).await?;

    if let Some(existing_id) = contact.identifier.as_deref().filter(|s| !s.is_empty())
        && existing_id != identifier
    {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("Contact {} has another identifier", contact.id),
        ));
    }

    // Join existing identifier holder if another contact owns it.
    let holder: Option<IdentifyContactRow> = sqlx::query_as::<_, IdentifyContactRow>(
        "SELECT id::bigint, identifier, name, email, phone_number, custom_attributes, verified_attributes
           FROM contacts
          WHERE account_id = $1::bigint AND identifier = $2
          LIMIT 1",
    )
    .bind(params.account_id)
    .bind(&identifier)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(h) = holder
        && h.id != contact.id
    {
        crate::contacts::merge_contacts_in_tx(&mut tx, params.account_id, h.id, contact.id).await?;
        contact = load_contact_tx(&mut tx, params.account_id, h.id).await?;
    }

    // Resolve email clash first so phone resolution sees the email-merged contact.
    let compare_email = signed_email.clone();
    if let Some(ref em) = signed_email {
        let other: Option<IdentifyContactRow> = sqlx::query_as::<_, IdentifyContactRow>(
            "SELECT id::bigint, identifier, name, email, phone_number, custom_attributes, verified_attributes
               FROM contacts
              WHERE account_id = $1::bigint AND lower(email) = $2 AND id::bigint <> $3
              LIMIT 1",
        )
        .bind(params.account_id)
        .bind(em)
        .bind(contact.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(o) = other {
            let o_marks = o.verified_attributes.as_ref().unwrap_or(&Value::Null);
            if attribute_verified(o_marks, "email", o.email.as_deref()) {
                if identity_verified(o_marks, o.identifier.as_deref()) {
                    signed_email = None;
                } else {
                    let base = if contact.identifier.as_deref() == Some(identifier.as_str()) {
                        contact.id
                    } else {
                        o.id
                    };
                    let mergee = if base == contact.id { o.id } else { contact.id };
                    crate::contacts::merge_contacts_in_tx(&mut tx, params.account_id, base, mergee)
                        .await?;
                    contact = load_contact_tx(&mut tx, params.account_id, base).await?;
                }
            } else if o.identifier.as_deref().is_some_and(|s| !s.is_empty()) {
                sqlx::query(
                    "UPDATE contacts SET email = NULL, updated_at = now() WHERE id::bigint = $1 AND account_id = $2::bigint",
                )
                .bind(o.id)
                .bind(params.account_id)
                .execute(&mut *tx)
                .await?;
            } else {
                let base = if contact.identifier.as_deref() == Some(identifier.as_str()) {
                    contact.id
                } else {
                    o.id
                };
                let mergee = if base == contact.id { o.id } else { contact.id };
                crate::contacts::merge_contacts_in_tx(&mut tx, params.account_id, base, mergee)
                    .await?;
                contact = load_contact_tx(&mut tx, params.account_id, base).await?;
            }
        }
    }

    if let Some(ref ph) = signed_phone {
        let other: Option<IdentifyContactRow> = sqlx::query_as::<_, IdentifyContactRow>(
            "SELECT id::bigint, identifier, name, email, phone_number, custom_attributes, verified_attributes
               FROM contacts
              WHERE account_id = $1::bigint AND phone_number = $2 AND id::bigint <> $3
              LIMIT 1",
        )
        .bind(params.account_id)
        .bind(ph)
        .bind(contact.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(o) = other {
            let o_marks = o.verified_attributes.as_ref().unwrap_or(&Value::Null);
            if attribute_verified(o_marks, "phone_number", o.phone_number.as_deref()) {
                if identity_verified(o_marks, o.identifier.as_deref()) {
                    signed_phone = None;
                } else {
                    let base = if contact.identifier.as_deref() == Some(identifier.as_str()) {
                        contact.id
                    } else {
                        o.id
                    };
                    let mergee = if base == contact.id { o.id } else { contact.id };
                    crate::contacts::merge_contacts_in_tx(&mut tx, params.account_id, base, mergee)
                        .await?;
                    contact = load_contact_tx(&mut tx, params.account_id, base).await?;
                }
            } else if o.identifier.as_deref().is_some_and(|s| !s.is_empty()) {
                sqlx::query(
                    "UPDATE contacts SET phone_number = NULL, updated_at = now() WHERE id::bigint = $1 AND account_id = $2::bigint",
                )
                .bind(o.id)
                .bind(params.account_id)
                .execute(&mut *tx)
                .await?;
            } else {
                let own_email = compare_email.as_deref().or(contact.email.as_deref());
                let holds_other_email =
                    o.email
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .is_some_and(|oe| {
                            own_email
                                .filter(|s| !s.is_empty())
                                .is_some_and(|me| !oe.eq_ignore_ascii_case(me))
                        });
                if holds_other_email {
                    signed_phone = None;
                } else {
                    let base = if contact.identifier.as_deref() == Some(identifier.as_str()) {
                        contact.id
                    } else {
                        o.id
                    };
                    let mergee = if base == contact.id { o.id } else { contact.id };
                    crate::contacts::merge_contacts_in_tx(&mut tx, params.account_id, base, mergee)
                        .await?;
                    contact = load_contact_tx(&mut tx, params.account_id, base).await?;
                }
            }
        }
    }

    let final_name = signed_name.clone().or(contact.name);
    let final_email = signed_email.clone().or(contact.email);
    let final_phone = signed_phone.clone().or(contact.phone_number);

    let mut updates: Vec<(&str, &str)> = vec![("identifier", identifier.as_str())];
    if let Some(ref n) = signed_name {
        updates.push(("name", n.as_str()));
    }
    if let Some(ref e) = signed_email {
        updates.push(("email", e.as_str()));
    }
    if let Some(ref p) = signed_phone {
        updates.push(("phone_number", p.as_str()));
    }
    let existing_marks = contact.verified_attributes.unwrap_or_else(|| json!({}));
    let new_marks = merge_verified_marks(&existing_marks, &updates, &params.source)?;

    let mut merged_custom = contact.custom_attributes.unwrap_or_else(|| json!({}));
    if let Some(ref ca) = params.custom_attributes
        && ca.is_object()
    {
        crate::contacts::json_merge(&mut merged_custom, ca);
    }

    sqlx::query(
        "UPDATE contacts
            SET identifier = $1,
                name = $2,
                email = $3,
                phone_number = $4,
                custom_attributes = $5,
                verified_attributes = $6,
                updated_at = now()
          WHERE account_id = $7::bigint AND id = $8::bigint",
    )
    .bind(&identifier)
    .bind(final_name)
    .bind(final_email)
    .bind(final_phone)
    .bind(&merged_custom)
    .bind(&new_marks)
    .bind(params.account_id)
    .bind(contact.id)
    .execute(&mut *tx)
    .await?;

    clear_hmac_sessions_tx(&mut tx, contact.id).await?;
    sqlx::query(
        "UPDATE contact_inboxes ci SET verified_identifier = $2, updated_at = now()
        FROM inboxes i WHERE ci.id = $1 AND ci.inbox_id = i.id AND i.account_id = $3",
    )
    .bind(params.contact_inbox_id)
    .bind(&identifier)
    .bind(params.account_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(contact.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sign_hs256(header: Value, payload: Value, secret: &str) -> Value {
        let h_b64 = URL_SAFE_NO_PAD.encode(header.to_string().as_bytes());
        let p_b64 = URL_SAFE_NO_PAD.encode(payload.to_string().as_bytes());
        let signing_input = format!("{h_b64}.{p_b64}");
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
        mac.update(signing_input.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Value::String(format!("{signing_input}.{sig_b64}"))
    }

    fn hmac_hex(secret: &str, identifier: &str) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("hmac key");
        mac.update(identifier.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    #[test]
    fn jwt_strategy_verifies_claims_and_slices_allowed_attributes() {
        let secrets = vec!["secret-one".to_string()];
        let token = sign_hs256(
            json!({ "alg": "HS256", "typ": "JWT", "kid": "ignored-kid" }),
            json!({
                "identifier": "user-123",
                "name": "Priya",
                "email": "priya@example.com",
                "phone_number": "+919999888877",
                "avatar_url": "https://example.com/priya.png",
                "custom_attributes": { "plan": "pro" },
                "role": "admin",
                "account_id": 1
            }),
            "secret-one",
        );

        let proof = verify_jwt_proof_at(Some(&token), &secrets, 1_700_000_000);
        assert!(proof.is_verified());
        assert_eq!(proof.identifier.as_deref(), Some("user-123"));
        assert_eq!(
            Value::Object(proof.attributes),
            json!({
                "name": "Priya",
                "email": "priya@example.com",
                "phone_number": "+919999888877",
                "avatar_url": "https://example.com/priya.png",
                "custom_attributes": { "plan": "pro" }
            })
        );
    }

    #[test]
    fn jwt_strategy_converts_integer_identifier_and_supports_key_rotation() {
        let secrets = vec!["old-secret".to_string(), "new-secret".to_string()];
        let token_old = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": 42 }),
            "old-secret",
        );
        let token_new = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": 42 }),
            "new-secret",
        );

        let proof_old = verify_jwt_proof_at(Some(&token_old), &secrets, 1_700_000_000);
        let proof_new = verify_jwt_proof_at(Some(&token_new), &secrets, 1_700_000_000);
        assert!(proof_old.is_verified());
        assert_eq!(proof_old.identifier.as_deref(), Some("42"));
        assert!(proof_new.is_verified());

        let rotated = vec!["new-secret".to_string()];
        assert!(verify_jwt_proof_at(Some(&token_old), &rotated, 1_700_000_000).is_invalid());
        assert!(verify_jwt_proof_at(Some(&token_new), &rotated, 1_700_000_000).is_verified());
    }

    #[test]
    fn jwt_strategy_rejects_expired_not_yet_valid_and_non_numeric_time_claims() {
        let now_ts = 1_700_000_000i64;
        let secrets = vec!["secret-one".to_string()];

        let valid_exp = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": "u1", "exp": now_ts + 300 }),
            "secret-one",
        );
        assert!(verify_jwt_proof_at(Some(&valid_exp), &secrets, now_ts).is_verified());

        let expired = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": "u1", "exp": now_ts - 60 }),
            "secret-one",
        );
        assert!(verify_jwt_proof_at(Some(&expired), &secrets, now_ts).is_invalid());

        let not_valid_yet = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": "u1", "nbf": now_ts + 60 }),
            "secret-one",
        );
        assert!(verify_jwt_proof_at(Some(&not_valid_yet), &secrets, now_ts).is_invalid());

        for bad_claim in [
            json!({ "identifier": "u1", "exp": [1] }),
            json!({ "identifier": "u1", "exp": { "at": 1 } }),
            json!({ "identifier": "u1", "exp": true }),
            json!({ "identifier": "u1", "exp": null }),
            json!({ "identifier": "u1", "exp": "tomorrow" }),
            json!({ "identifier": "u1", "nbf": [1] }),
            json!({ "identifier": "u1", "nbf": "now" }),
            json!({ "identifier": "u1", "iat": "yesterday" }),
        ] {
            let tok = sign_hs256(json!({ "alg": "HS256" }), bad_claim, "secret-one");
            assert!(verify_jwt_proof_at(Some(&tok), &secrets, now_ts).is_invalid());
        }
    }

    #[test]
    fn jwt_strategy_rejects_tampered_wrong_alg_and_bad_identifier_tokens() {
        let secrets = vec!["secret-one".to_string()];
        let valid = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": "u1" }),
            "secret-one",
        );
        let raw = valid.as_str().expect("token string");
        let mut parts: Vec<&str> = raw.split('.').collect();
        let forged_payload = URL_SAFE_NO_PAD.encode(b"{\"identifier\":\"someone-else\"}");
        parts[1] = &forged_payload;
        let forged = Value::String(parts.join("."));
        assert!(verify_jwt_proof_at(Some(&forged), &secrets, 1_700_000_000).is_invalid());

        let unsigned_b64 = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(b"{\"alg\":\"none\"}"),
            URL_SAFE_NO_PAD.encode(b"{\"identifier\":\"u1\"}")
        );
        assert!(
            verify_jwt_proof_at(Some(&Value::String(unsigned_b64)), &secrets, 1_700_000_000)
                .is_invalid()
        );

        let wrong_alg = sign_hs256(
            json!({ "alg": "HS512" }),
            json!({ "identifier": "u1" }),
            "secret-one",
        );
        assert!(verify_jwt_proof_at(Some(&wrong_alg), &secrets, 1_700_000_000).is_invalid());
        assert!(
            verify_jwt_proof_at(Some(&json!("not-a-token")), &secrets, 1_700_000_000).is_invalid()
        );
        assert!(
            verify_jwt_proof_at(Some(&json!({ "nested": "value" })), &secrets, 1_700_000_000)
                .is_invalid()
        );
        assert!(verify_jwt_proof_at(Some(&valid), &[], 1_700_000_000).is_invalid());

        for bad_payload in [
            json!({ "name": "Priya" }),
            json!({ "identifier": "" }),
            json!({ "identifier": "   " }),
            json!({ "identifier": 42.5 }),
            json!({ "identifier": { "id": 1 } }),
            json!(["contact-identifier"]),
        ] {
            let tok = sign_hs256(json!({ "alg": "HS256" }), bad_payload, "secret-one");
            assert!(verify_jwt_proof_at(Some(&tok), &secrets, 1_700_000_000).is_invalid());
        }
    }

    #[test]
    fn verifier_enforces_default_isolation_and_single_strategy_rule() {
        let secrets = vec!["signing-secret".to_string()];
        let hmac_secret = "inbox-hmac-secret";
        let jwt = sign_hs256(
            json!({ "alg": "HS256" }),
            json!({ "identifier": "user-123", "name": "Priya" }),
            "signing-secret",
        );
        let id_hash = hmac_hex(hmac_secret, "user-123");

        // DEFAULT_STRATEGIES ignores identity_token.
        let default_with_jwt = VerifyInput {
            hmac_token: Some(hmac_secret),
            identifier: None,
            identifier_hash: None,
            identity_token: Some(&jwt),
            signing_secrets: &secrets,
        };
        assert!(verify_at(&default_with_jwt, DEFAULT_STRATEGIES, 1_700_000_000).is_none());

        // ALL_STRATEGIES rejects simultaneous HMAC + JWT proofs.
        let both_proofs = VerifyInput {
            hmac_token: Some(hmac_secret),
            identifier: Some("user-123"),
            identifier_hash: Some(&id_hash),
            identity_token: Some(&jwt),
            signing_secrets: &secrets,
        };
        assert!(verify_at(&both_proofs, ALL_STRATEGIES, 1_700_000_000).is_invalid());

        // ALL_STRATEGIES accepts single JWT or single HMAC.
        let jwt_only = VerifyInput {
            hmac_token: Some(hmac_secret),
            identifier: None,
            identifier_hash: None,
            identity_token: Some(&jwt),
            signing_secrets: &secrets,
        };
        let jwt_proof = verify_at(&jwt_only, ALL_STRATEGIES, 1_700_000_000);
        assert!(jwt_proof.is_verified());
        assert_eq!(jwt_proof.identifier.as_deref(), Some("user-123"));

        let hmac_only = VerifyInput {
            hmac_token: Some(hmac_secret),
            identifier: Some("user-123"),
            identifier_hash: Some(&id_hash),
            identity_token: None,
            signing_secrets: &secrets,
        };
        assert!(verify_at(&hmac_only, ALL_STRATEGIES, 1_700_000_000).is_verified());
    }

    #[test]
    fn verifiable_attributes_and_advisory_lock_rules() {
        let empty = serde_json::json!({});
        let updates = vec![("identifier", "user-42"), ("email", "alice@example.com")];
        let marks = merge_verified_marks(&empty, &updates, "jwt").unwrap();

        assert!(identity_verified(&marks, Some("user-42")));
        assert!(attribute_verified(
            &marks,
            "email",
            Some("alice@example.com")
        ));
        assert!(!attribute_verified(
            &marks,
            "email",
            Some("bob@example.com")
        ));
        assert!(!attribute_verified(&marks, "name", Some("Alice")));
        assert!(any_attribute_verified(
            &marks,
            Some("user-42"),
            Some("Alice"),
            Some("alice@example.com"),
            None,
        ));

        // Stale email mark drops when email changed, while valid identifier mark survives.
        let cleaned = drop_stale_marks(
            &marks,
            Some("user-42"),
            None,
            Some("other@example.com"),
            None,
        );
        assert!(identity_verified(&cleaned, Some("user-42")));
        assert!(!attribute_verified(
            &cleaned,
            "email",
            Some("alice@example.com")
        ));

        // Deterministic advisory lock key matches Chatwoot [account_id, identifier].to_json hashing.
        let k1 = advisory_lock_key(1, "user-42");
        let k2 = advisory_lock_key(1, "user-42");
        let k3 = advisory_lock_key(2, "user-42");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);

        assert_eq!(
            sanitize_verified_email(Some("  Alice@Example.COM ")).as_deref(),
            Some("alice@example.com")
        );
        assert_eq!(sanitize_verified_email(Some("not-an-email")), None);
        assert_eq!(
            sanitize_verified_phone(Some("+14155552671")).as_deref(),
            Some("+14155552671")
        );
        assert_eq!(sanitize_verified_phone(Some("4155552671")), None);
    }
}
