//! Proves that the customer in a conversation can read an email address, by emailing a one-time code they type
//! back (Chatwoot Captain::EmailVerification). This is the only identity the Stripe tools trust.

use hmac::{Hmac, Mac};
use rand::Rng;
use serde_json::json;
use sha2_compat::{Digest, Sha256};
use sqlx::PgPool;

use super::state::{self, HOUR, MINUTE};

const CODE_TTL: i64 = 30 * MINUTE;
const MAX_ATTEMPTS: i64 = 5;
const SEND_LIMIT: i64 = 5;

pub(crate) const UNVERIFIED: &str = "This tool needs a verified email, and this customer has not verified an email yet. \
Verify their email with a one-time code first, then call this tool again. \
If that is not possible, ask whether they want to talk to a support agent.";

pub(crate) struct Conversation {
    pub id: i64,
    pub contact_inbox_id: Option<i64>,
    pub email_channel: bool,
    pub inbox_name: String,
}

pub(crate) async fn verified_email(
    db: &PgPool,
    conversation_id: i64,
) -> sqlx::Result<Option<String>> {
    state::get(db, &format!("verified:{conversation_id}")).await
}

fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    // The address is placed in requests to Stripe, so it can only hold characters that cannot change one
    !local.is_empty()
        && local
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._+-".contains(&b))
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && domain
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b".-".contains(&b))
}

fn stored_value(conversation_id: i64, email: &str, code: &str) -> String {
    let secret =
        std::env::var("SECRET_KEY_BASE").unwrap_or_else(|_| "pulsar-dev-secret-change-me".into());
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("any key length");
    mac.update(format!("{conversation_id}:{email}:{code}").as_bytes());
    json!({ "email": email, "digest": hex::encode(mac.finalize().into_bytes()) }).to_string()
}

pub(crate) async fn send_code(
    db: &PgPool,
    conv: &Conversation,
    email: &str,
) -> sqlx::Result<String> {
    let email = email.trim().to_lowercase();
    if !valid_email(&email) {
        return Ok(
            "That is not a valid email address. Ask the customer for the correct email address."
                .into(),
        );
    }
    if verified_email(db, conv.id).await?.as_deref() == Some(email.as_str()) {
        return Ok("This email address is already verified for this customer. No code was sent. Continue with their request.".into());
    }
    if !crate::mailer::configured() {
        return Ok("Email verification is not available right now. Do not try again. Ask whether the customer wants a support agent.".into());
    }
    // The contact inbox is checked first, so a blocked contact inbox does not use up the address's budget
    let keys = [
        format!(
            "sends:contact_inbox:{}",
            conv.contact_inbox_id.unwrap_or(-conv.id)
        ),
        format!(
            "sends:email:{}",
            hex::encode(Sha256::digest(email.as_bytes()))
        ),
    ];
    for key in keys {
        if state::increment(db, &key, HOUR).await? > SEND_LIMIT {
            return Ok("Too many codes were sent recently. Do not try again now. Ask whether the customer wants to talk to a support agent.".into());
        }
    }
    let code = format!("{:06}", rand::rngs::OsRng.gen_range(0..1_000_000));
    state::set(
        db,
        &format!("code:{}", conv.id),
        &stored_value(conv.id, &email, &code),
        CODE_TTL,
    )
    .await?;
    state::delete(db, &format!("attempts:{}", conv.id)).await?;

    // The code stays out of the subject, which is written to mail logs
    let inbox = escape(&conv.inbox_name);
    let subject = format!(
        "Your verification code for {}",
        conv.inbox_name.replace(['\r', '\n'], " ")
    );
    let body = format!(
        "<h3>Your verification code</h3><p>Enter this code in your chat with {inbox} to confirm this email address. \
It expires in {} minutes.</p><p><strong>{code}</strong></p><p>If you did not ask for this code, you can ignore this \
email. Do not share the code with anyone else.</p>",
        CODE_TTL / MINUTE
    );
    let to = email.clone();
    tokio::spawn(async move {
        if let Err(error) = crate::mailer::send_html(&to, &subject, body).await {
            tracing::warn!(%error, "captain verification email failed");
        }
    });
    Ok(format!(
        "A 6-digit code was emailed to {email}. It expires in {} minutes. Ask the customer to type the code here, then \
check it with the verify email code tool. If the code does not arrive, ask whether they want to talk to a support agent.",
        CODE_TTL / MINUTE
    ))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub(crate) async fn verify(db: &PgPool, conv: &Conversation, typed: &str) -> sqlx::Result<String> {
    let code_key = format!("code:{}", conv.id);
    let Some(stored) = state::get(db, &code_key).await? else {
        return Ok("There is no active code. It may have expired. Send a new code first.".into());
    };
    // Counted before the check, so parallel guesses cannot all pass under the cap
    let attempts = state::increment(db, &format!("attempts:{}", conv.id), CODE_TTL).await?;
    if attempts > MAX_ATTEMPTS {
        return Ok("Too many wrong codes were entered, so this code no longer works. Send a new code, or offer a support agent.".into());
    }
    let email = serde_json::from_str::<serde_json::Value>(&stored)
        .ok()
        .and_then(|v| v["email"].as_str().map(str::to_string))
        .unwrap_or_default();
    // Checks and consumes the code in one step
    if !state::delete_if_equals(db, &code_key, &stored_value(conv.id, &email, typed.trim())).await?
    {
        let left = MAX_ATTEMPTS - attempts;
        return Ok(if left == 0 {
            "That code is wrong, and no attempts are left. Send a new code, or ask whether the customer wants a support agent.".into()
        } else {
            format!(
                "That code is wrong. {left} attempts are left. Ask the customer to check the code and type it again."
            )
        });
    }
    let hours = if conv.email_channel { 3 } else { 1 };
    state::set(db, &format!("verified:{}", conv.id), &email, hours * HOUR).await?;
    Ok(format!(
        "Verified. The customer entered the code that was emailed to {email}, so they can read that mailbox. \
This stays valid for {hours} hour(s)."
    ))
}

#[cfg(test)]
mod tests {
    use super::valid_email;

    #[test]
    fn only_addresses_that_cannot_change_a_request_are_accepted() {
        assert!(valid_email("jane.doe+billing@example.co.uk"));
        for bad in [
            "jane",
            "@example.com",
            "jane@",
            "jane@localhost",
            "a\"b@example.com",
            "a@exa mple.com",
            "a@example.com\r\nbcc:x@y.z",
            "a'@example.com",
            "a@b@example.com",
        ] {
            assert!(!valid_email(bad), "{bad}");
        }
    }
}
