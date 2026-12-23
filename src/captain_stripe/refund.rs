//! Refunds one payment of the verified customer, in full. The order matters: the marker is taken before the rules
//! are checked, the rules are checked in code against Stripe's own data, and only then is the refund sent, once.

use serde_json::{Value, json};
use sha2_compat::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    Settings,
    client::{Error, Result},
    money, rules,
    session::{Conv, Session},
    state::{self, HOUR, MINUTE},
};

pub(crate) const REFUNDS_OFF: &str = "Refunds are turned off here. Nothing was sent to Stripe. Tell the customer you \
cannot make refunds here, and offer to connect them with a support agent.";
pub(crate) const REQUEST_PENDING: &str = "A refund for this payment was already requested in this conversation, and its \
result is not known yet. It may not have completed. Do not tell the customer it was refunded, and do not call this tool \
again for it. Offer to connect the customer with a support agent.";
const REFUND_IN_PROGRESS: &str = "Another refund for this customer is being processed right now. Nothing was sent to \
Stripe for this payment. Offer to connect the customer with a support agent.";
pub(crate) const REJECTED: &str = "Stripe did not accept the refund, so nothing changed. Do not try this payment again. \
Offer to connect the customer with a support agent.";
const STALE_AUTHORIZATION: &str = "The conversation or Stripe refund settings changed before the refund was sent. \
Nothing was sent to Stripe. Offer to connect the customer with a support agent.";

/// Longer than the slowest run: paging the customer's payments, then the request.
const PENDING_TTL: i64 = 10 * MINUTE;
/// As long as Stripe keeps an idempotency key. A sent request stays marked this long unless Stripe answers that it
/// changed nothing, so an unknown outcome is never retried.
const SENT_TTL: i64 = 24 * HOUR;

pub(crate) fn valid_payment_id(id: &str) -> bool {
    id.strip_prefix("ch_")
        .or_else(|| id.strip_prefix("py_"))
        .is_some_and(|rest| {
            (1..=250).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// Remembers the one refund request of a conversation and payment: pending while it may be running, then its result.
pub(crate) struct Marker {
    key: String,
    pending: String,
}

impl Marker {
    pub(crate) fn new(conversation_id: i64, payment_id: &str) -> Self {
        Marker {
            key: format!("request:{conversation_id}:refund:{payment_id}"),
            pending: json!({ "state": "pending", "token": crate::auth::random_token(8) })
                .to_string(),
        }
    }

    async fn take(&self, db: &sqlx::PgPool) -> Result<bool> {
        Ok(state::set_nx(db, &self.key, &self.pending, PENDING_TTL).await?)
    }

    /// The result of an earlier request, or REQUEST_PENDING while unknown. None when there was none.
    pub(crate) async fn earlier(&self, db: &sqlx::PgPool) -> Result<Option<String>> {
        Ok(state::get(db, &self.key).await?.map(|stored| {
            serde_json::from_str::<Value>(&stored)
                .ok()
                .and_then(|v| v["result"].as_str().map(str::to_string))
                .unwrap_or_else(|| REQUEST_PENDING.into())
        }))
    }

    async fn release(&self, db: &sqlx::PgPool) -> Result<()> {
        state::delete_if_equals(db, &self.key, &self.pending).await?;
        Ok(())
    }
}

pub(crate) struct Outcome {
    /// Written for the model
    pub message: String,
    /// Set only when this call sent a refund to Stripe
    pub refund: Option<Value>,
}

impl Outcome {
    fn told(message: impl Into<String>) -> Self {
        Outcome {
            message: message.into(),
            refund: None,
        }
    }
}

#[derive(Default)]
pub(crate) struct Expected {
    pub amount: Option<i64>,
    pub currency: Option<String>,
    pub authorizing_message_id: Option<i64>,
}

/// What must still hold right before the request is sent.
struct Snapshot {
    status: i32,
    assignee_id: Option<i64>,
    assistant_id: Option<i64>,
    connection: (i64, Option<String>, bool),
}

impl Snapshot {
    fn take(session: &Session) -> Self {
        Snapshot {
            status: session.conv.status,
            assignee_id: session.conv.assignee_id,
            assistant_id: session.conv.assistant_id,
            connection: session.settings.connection(),
        }
    }

    async fn recheck(
        &self,
        session: &Session,
        charge: &Value,
        authorizing: Option<i64>,
    ) -> Result<()> {
        let db = &session.st.db;
        let stale = || Error::refused(STALE_AUTHORIZATION);
        let conv = Conv::load(db, session.conv.account_id, session.conv.id).await?;
        if conv.status != self.status
            || (conv.assignee_id.is_some() && conv.assignee_id != self.assignee_id)
            || (self.assistant_id.is_some() && conv.assistant_id != self.assistant_id)
        {
            return Err(stale());
        }
        if let Some(message_id) = authorizing {
            let newer: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = $1 AND account_id = $2
                   AND message_type = 0 AND id > $3)",
            )
            .bind(conv.id)
            .bind(conv.account_id)
            .bind(message_id)
            .fetch_one(db)
            .await?;
            if newer {
                return Err(stale());
            }
        }
        let fresh = Settings::active(db, conv.account_id)
            .await?
            .filter(|s| s.enabled() && s.connection() == self.connection)
            .ok_or_else(stale)?;
        let limits = fresh.refund_limits().ok_or_else(stale)?;
        rules::check_payment(limits, charge, chrono::Utc::now().timestamp())
    }
}

pub(crate) async fn perform(
    session: &Session,
    assistant_id: i64,
    payment_id: &str,
    expected: Expected,
) -> Result<Outcome> {
    let Some(limits) = session.settings.refund_limits() else {
        return Err(Error::refused(REFUNDS_OFF));
    };
    if !valid_payment_id(payment_id) {
        return Err(Error::refused(super::session::NOT_OWNED));
    }
    let db = &session.st.db;
    let marker = Marker::new(session.conv.id, payment_id);
    if !marker.take(db).await? {
        return Ok(Outcome::told(
            marker
                .earlier(db)
                .await?
                .unwrap_or_else(|| REQUEST_PENDING.into()),
        ));
    }
    let snapshot = Snapshot::take(session);

    let sent = AtomicBool::new(false);
    let result = locked(session, || async {
        let charge = session.owned_payment(payment_id).await?;
        let amount = session.check_refund(limits, &charge).await?;
        let currency = charge["currency"].as_str().unwrap_or("").to_lowercase();
        if expected.amount.is_some_and(|expected_amount| {
            expected_amount != amount
                || expected.currency.as_deref().map(str::to_lowercase) != Some(currency.clone())
        }) {
            return Err(Error::AmountChanged(Box::new(charge)));
        }
        snapshot
            .recheck(session, &charge, expected.authorizing_message_id)
            .await?;
        // Kept from here on unless Stripe says nothing changed, also across a crash
        state::set(db, &marker.key, &marker.pending, SENT_TTL).await?;
        sent.store(true, Ordering::Relaxed);
        tracing::info!(
            conversation_id = session.conv.id,
            payment_id,
            "captain stripe: refund rules passed, sending the refund"
        );
        let amount = amount.to_string();
        let account = session.conv.account_id.to_string();
        let display = session.conv.display_id.to_string();
        session
            .post(
                "/v1/refunds",
                &[
                    ("charge", payment_id),
                    ("amount", &amount),
                    ("reason", "requested_by_customer"),
                    ("metadata[chatwoot_account_id]", &account),
                    ("metadata[chatwoot_conversation_id]", &display),
                ],
                &idempotency_key(session.conv.id, &charge),
            )
            .await
    })
    .await;

    let sent = sent.load(Ordering::Relaxed);
    match result {
        // An answer without a refund in it says nothing about what happened
        Ok(refund) if refund["id"].is_string() && refund["amount"].is_i64() => Ok(Outcome {
            message: record(session, assistant_id, &marker, &refund).await,
            refund: Some(refund),
        }),
        Ok(_) => Ok(Outcome::told(REQUEST_PENDING)),
        Err(e) if sent && !e.rejected_before_change() => {
            tracing::error!(
                conversation_id = session.conv.id,
                "captain stripe: refund outcome unknown"
            );
            Ok(Outcome::told(REQUEST_PENDING))
        }
        Err(e) => {
            marker.release(db).await?;
            match e {
                Error::Stripe { status, code } if sent => {
                    tracing::error!(conversation_id = session.conv.id, ?status, %code, "captain stripe: refund rejected");
                    Ok(Outcome::told(REJECTED))
                }
                e => Err(e),
            }
        }
    }
}

/// Two conversations of one customer could both pass the refund count before either refund exists in Stripe.
async fn locked<T>(session: &Session, work: impl AsyncFnOnce() -> Result<T>) -> Result<T> {
    let email = session.verified_email().await?;
    let key = format!(
        "lock:{}:{}",
        session.conv.account_id,
        hex::encode(Sha256::digest(email.trim().to_lowercase()))
    );
    let token = crate::auth::random_token(8);
    let db = &session.st.db;
    if !state::set_nx(db, &key, &token, PENDING_TTL).await? {
        return Err(Error::refused(REFUND_IN_PROGRESS));
    }
    let result = work().await;
    if let Err(error) = state::delete_if_equals(db, &key, &token).await {
        tracing::warn!(%error, "captain stripe: refund lock release failed, it expires on its own");
    }
    result
}

/// The same conversation asking again for the same payment in the same state gets Stripe's first answer back.
fn idempotency_key(conversation_id: i64, charge: &Value) -> String {
    hex::encode(Sha256::digest(format!(
        "chatwoot-captain-refund:{conversation_id}:{}:{}",
        charge["id"].as_str().unwrap_or(""),
        charge["amount_refunded"]
    )))
}

/// Stripe already made the refund, so a failure here is logged and the caller still gets the result.
async fn record(session: &Session, assistant_id: i64, marker: &Marker, refund: &Value) -> String {
    let amount = money::format(
        refund["amount"].as_i64().unwrap_or(0),
        refund["currency"].as_str().unwrap_or(""),
    );
    let id = refund["id"].as_str().unwrap_or("");
    let payment = refund["charge"].as_str().unwrap_or("");
    let status = refund["status"].as_str().unwrap_or("unknown");
    let message = match status {
        "succeeded" => format!(
            "Refunded {amount} for payment {payment}. Stripe refund ID: {id}, status: succeeded. The money usually \
reaches the customer in 5 to 10 business days."
        ),
        "pending" => format!(
            "Refund of {amount} for payment {payment} was submitted to Stripe and is currently pending (Stripe refund \
ID: {id}, status: pending). Tell the customer the refund was submitted and is pending processing; do not say it has \
already completed."
        ),
        "requires_action" => {
            let email = refund["next_action"]["display_details"]["email_sent"]["email_sent_to"]
                .as_str()
                .map(|email| format!(" Stripe emailed instructions to {email}."))
                .unwrap_or_default();
            format!(
                "Refund of {amount} for payment {payment} requires customer action before Stripe can send the money \
(Stripe refund ID: {id}, status: requires_action).{email} Do not tell the customer the money is on its way. Tell them \
Stripe needs additional details from them (check their email from Stripe) or offer to connect them with a support agent."
            )
        }
        other => format!(
            "Stripe did not complete the refund of {amount} for payment {payment} (Stripe refund ID: {id}, status: \
{other}). Do not tell the customer it was refunded. Offer to connect the customer with a support agent."
        ),
    };
    let done = json!({ "state": "done", "result": message }).to_string();
    if let Err(error) = state::set(&session.st.db, &marker.key, &done, SENT_TTL).await {
        tracing::error!(%error, conversation_id = session.conv.id, "captain stripe: refund marker update failed");
    }
    // Agents see the refund even when Captain's reply is discarded or an agent took the conversation
    let note = if status == "succeeded" {
        format!(
            "Captain refunded {amount} in Stripe for payment {payment}. Refund ID: {id}. Status: {status}."
        )
    } else {
        format!(
            "Captain requested a refund of {amount} in Stripe for payment {payment}. Refund ID: {id}. Status: {status}."
        )
    };
    if let Err(error) = super::post(
        &session.st,
        session.conv.id,
        assistant_id,
        &note,
        super::Kind::Note,
    )
    .await
    {
        tracing::error!(
            ?error,
            conversation_id = session.conv.id,
            "captain stripe: refund note failed"
        );
    }
    message
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_stripe_payment_ids_are_accepted() {
        assert!(super::valid_payment_id("ch_1aB") && super::valid_payment_id("py_1"));
        for bad in [
            "",
            "ch_",
            "cus_1",
            "ch_1/../x",
            "ch_1?expand=x",
            " ch_1",
            "ch_1\n",
        ] {
            assert!(!super::valid_payment_id(bad), "{bad:?}");
        }
    }
}
