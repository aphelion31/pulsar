//! Chatwoot ContactIdentity verification (`#16779` JWT strategy foundation).
//! The default verifier strategy remains HMAC-only until widget/public API callers enable JWT.
#![allow(dead_code)]

use crate::tenant::Db;
use axum::http::StatusCode;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use rand::RngCore;
use serde_json::{Map, Value};
use sha2_compat::Sha256;

use crate::common::{ApiError, now};

pub const MAX_KEYS_PER_INBOX: i64 = 2;
pub const JWT_ALGORITHM: &str = "HS256";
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
        [Strategy::Hmac] => verify_hmac_proof(
            input.hmac_token,
            input.identifier,
            input.identifier_hash,
        ),
        [Strategy::Jwt] => verify_jwt_proof_at(
            input.identity_token,
            input.signing_secrets,
            now_unix,
        ),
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
    let inbox_exists: Option<i64> = sqlx::query_scalar(
        "SELECT id FROM inboxes WHERE id = $1 AND account_id = $2 FOR UPDATE",
    )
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
        assert!(verify_jwt_proof_at(Some(&Value::String(unsigned_b64)), &secrets, 1_700_000_000).is_invalid());

        let wrong_alg = sign_hs256(
            json!({ "alg": "HS512" }),
            json!({ "identifier": "u1" }),
            "secret-one",
        );
        assert!(verify_jwt_proof_at(Some(&wrong_alg), &secrets, 1_700_000_000).is_invalid());
        assert!(verify_jwt_proof_at(Some(&json!("not-a-token")), &secrets, 1_700_000_000).is_invalid());
        assert!(verify_jwt_proof_at(Some(&json!({ "nested": "value" })), &secrets, 1_700_000_000).is_invalid());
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
}
