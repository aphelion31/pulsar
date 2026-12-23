//! The refund questions code writes: buttons in the website widget, and a numbered list plus a typed confirmation
//! elsewhere. Also the handling of a tap, which is the only thing that sends a refund from the widget.

use serde_json::{Value, json};
use sqlx::Row;

use super::{
    Kind,
    client::{Error, Result},
    money, post,
    refund::{self, Expected},
    rules,
    session::{Conv, Session},
    state::{self, MINUTE},
};
use crate::common::AppState;

/// messages.additional_attributes keys
const MARKER: &str = "captain_stripe_refund_prompt";
const ANSWERED: &str = "captain_stripe_refund_prompt_answered";
const CHOICE: &str = "captain_stripe_refund_prompt_choice";
const TTL: i64 = 15 * MINUTE;
const CLAIM_TTL: i64 = 2 * MINUTE;

const EXPIRED: &str =
    "That request has expired, so nothing was refunded. Ask again if you still want a refund.";
const REFUSED: &str = "I cannot make that refund here, so nothing was refunded. Tell me if you want to talk to a support agent.";
const VERIFICATION_EXPIRED: &str = "Your email verification has expired, so nothing was refunded. Ask again and I will send a new verification code.";
const AFFIRMATIVE_WORDS: [&str; 3] = ["yes", "yes please", "confirm"];

// ---------- labels ----------

fn paid_at(charge: &Value) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(charge["created"].as_i64().unwrap_or(0), 0).unwrap_or_default()
}

fn charge_amount(charge: &Value) -> String {
    money::format(
        rules::refundable_amount(charge),
        charge["currency"].as_str().unwrap_or(""),
    )
}

fn label(charge: &Value, time_format: Option<&str>) -> String {
    let at = paid_at(charge);
    let mut date = at.format("%B %d, %Y").to_string();
    if let Some(format) = time_format {
        date = format!("{date} at {} UTC", at.format(format));
    }
    let description = charge["description"].as_str().unwrap_or("");
    let mut description = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if description.chars().count() > 80 {
        description = description.chars().take(77).collect::<String>() + "...";
    }
    let base = format!("{}, paid on {date}", charge_amount(charge));
    if description.is_empty() {
        base
    } else {
        format!("{base}, {description}")
    }
}

/// Payments that would read the same also get the time of day, and then the seconds.
fn labels(charges: &[Value]) -> Vec<String> {
    let mut labels: Vec<String> = charges.iter().map(|c| label(c, None)).collect();
    for format in ["%H:%M", "%H:%M:%S"] {
        let repeated: Vec<bool> = labels
            .iter()
            .map(|l| labels.iter().filter(|o| *o == l).count() > 1)
            .collect();
        for (i, again) in repeated.into_iter().enumerate() {
            if again {
                labels[i] = label(&charges[i], Some(format));
            }
        }
    }
    labels
}

fn selection(charge: &Value) -> Value {
    json!({
        "payment_id": charge["id"],
        "amount": rules::refundable_amount(charge),
        "currency": charge["currency"].as_str().unwrap_or("").to_lowercase(),
    })
}

// ---------- widget buttons ----------

/// The last refund question's buttons. Each value is a random token; the payment behind it stays on the server.
async fn post_buttons(
    session: &Session,
    assistant_id: i64,
    kind: &str,
    content: &str,
    items: Vec<Value>,
    choices: serde_json::Map<String, Value>,
) -> Result<()> {
    let id = post(
        &session.st,
        session.conv.id,
        assistant_id,
        content,
        Kind::Buttons(kind, items),
    )
    .await?;
    // The status and the Stripe connection the question was asked under: a tap after a handoff, a resolve or a
    // switch to another Stripe account must not be acted on
    let stored = json!({ "kind": kind, "choices": choices, "status": session.conv.status,
        "connection": session.settings.connection() });
    state::set(
        &session.st.db,
        &format!("prompt:{id}"),
        &stored.to_string(),
        TTL,
    )
    .await?;
    Ok(())
}

/// Asks which payment, also when only one can be refunded: the customer may mean a payment the rules left out.
pub(crate) async fn ask(session: &Session, assistant_id: i64, charges: &[Value]) -> Result<()> {
    let mut items = Vec::new();
    let mut choices = serde_json::Map::new();
    for (charge, label) in charges.iter().zip(labels(charges)) {
        let token = crate::auth::random_token(16);
        items.push(json!({ "title": label, "value": token }));
        choices.insert(token, json!({ "payment_id": charge["id"] }));
    }
    let none = crate::auth::random_token(16);
    items.push(json!({ "title": "None of these", "value": none }));
    choices.insert(none, Value::Null);
    let content = match charges.len() {
        1 => "I found 1 payment I can refund. Is this the one you mean?".to_string(),
        n => format!("I found {n} payments I can refund. Which one do you mean?"),
    };
    post_buttons(session, assistant_id, "pick", &content, items, choices).await
}

pub(crate) async fn confirm_buttons(
    session: &Session,
    assistant_id: i64,
    charge: &Value,
    shown: Option<&str>,
    changed: bool,
) -> Result<()> {
    let amount = charge_amount(charge);
    let (accept, decline) = (crate::auth::random_token(16), crate::auth::random_token(16));
    let items = vec![
        json!({ "title": format!("Yes, refund {amount}"), "value": accept }),
        json!({ "title": "No, pick another payment", "value": decline }),
    ];
    let payment = match shown {
        Some(shown) if !changed && shown.starts_with(&amount) => shown.to_string(),
        _ => labels(std::slice::from_ref(charge)).remove(0),
    };
    let content = if changed {
        format!(
            "The refundable amount for this payment changed to {payment}. Confirm if you still want to refund it. A refund cannot be undone."
        )
    } else {
        format!(
            "Refund {payment}? The full amount goes back to the payment method you used. A refund cannot be undone."
        )
    };
    let choices = serde_json::Map::from_iter([(accept, selection(charge)), (decline, Value::Null)]);
    post_buttons(session, assistant_id, "confirm", &content, items, choices).await
}

/// The title of the tapped button, from the prompt's own buttons and never from what was submitted.
pub(crate) fn answer(content_attributes: &Value) -> Option<String> {
    let value = content_attributes["submitted_values"][0]["value"].as_str()?;
    content_attributes["items"]
        .as_array()?
        .iter()
        .find(|item| item["value"] == value)?["title"]
        .as_str()
        .map(str::to_string)
}

struct Tapped {
    content_attributes: Value,
    additional_attributes: Value,
    conversation_id: i64,
}

async fn tapped(
    db: &sqlx::PgPool,
    account_id: i64,
    message_id: i64,
) -> sqlx::Result<Option<Tapped>> {
    let row = sqlx::query(
        "SELECT conversation_id::bigint AS conversation_id, COALESCE(content_attributes::jsonb, '{}') AS content,
                COALESCE(additional_attributes, '{}') AS additional
         FROM messages WHERE id = $1 AND account_id = $2 AND message_type = 1 AND NOT private",
    )
    .bind(message_id)
    .bind(account_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| {
        Ok(Tapped {
            conversation_id: r.try_get("conversation_id")?,
            content_attributes: r.try_get("content")?,
            additional_attributes: r.try_get("additional")?,
        })
    })
    .transpose()
}

/// The choice behind the tapped button, or None when the prompt expired or the value is not one of its buttons.
/// Reading it removes the prompt, so it is answered once, and keeps the choice on the message for a redelivery.
async fn take_choice(
    db: &sqlx::PgPool,
    account_id: i64,
    message_id: i64,
    value: Option<&str>,
) -> Result<Option<Value>> {
    let mut tx = db.begin().await?;
    let attributes: Value = sqlx::query_scalar(
        "SELECT COALESCE(additional_attributes, '{}') FROM messages WHERE id = $1 AND account_id = $2 FOR UPDATE",
    )
    .bind(message_id)
    .bind(account_id)
    .fetch_one(&mut *tx)
    .await?;
    if attributes[CHOICE].is_object() {
        return Ok(Some(attributes[CHOICE].clone()));
    }
    let stored: Option<String> = sqlx::query_scalar(
        "DELETE FROM pulsar_captain_state WHERE key = $1 AND expires_at > now() RETURNING value",
    )
    .bind(format!("prompt:{message_id}"))
    .fetch_optional(&mut *tx)
    .await?;
    let choice = stored.and_then(|stored| {
        let stored: Value = serde_json::from_str(&stored).ok()?;
        let selected = stored["choices"].get(value?)?;
        Some(json!({ "kind": stored["kind"], "status": stored["status"], "connection": stored["connection"], "selected": selected }))
    });
    if let Some(choice) = &choice {
        sqlx::query(
            "UPDATE messages SET additional_attributes = COALESCE(additional_attributes, '{}') || $3, updated_at = now()
             WHERE id = $1 AND account_id = $2",
        )
        .bind(message_id)
        .bind(account_id)
        .bind(json!({ CHOICE: choice }))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(choice)
}

/// Runs on `message.updated` of a refund prompt.
pub(crate) async fn handle_tap(st: &AppState, account_id: i64, message_id: i64) -> Result<()> {
    let db = &st.db;
    let Some(message) = tapped(db, account_id, message_id).await? else {
        return Ok(());
    };
    if message.additional_attributes[MARKER].is_null()
        || message.additional_attributes[ANSWERED] == true
        || !message.content_attributes["submitted_values"].is_array()
    {
        return Ok(());
    }
    let conv = Conv::load(db, account_id, message.conversation_id).await?;
    let Some(assistant_id) = conv.assistant_id.filter(|_| conv.widget()) else {
        return Ok(());
    };
    let claim_key = format!("claim:{message_id}");
    let claim = crate::auth::random_token(8);
    if !state::set_nx(db, &claim_key, &claim, CLAIM_TTL).await? {
        return Ok(());
    }
    let result = answer_claimed(st, &conv, assistant_id, message_id).await;
    state::delete_if_equals(db, &claim_key, &claim).await?;
    result
}

async fn answer_claimed(
    st: &AppState,
    conv: &Conv,
    assistant_id: i64,
    message_id: i64,
) -> Result<()> {
    let db = &st.db;
    // Read again under the claim: an earlier delivery may have just finished
    let Some(message) = tapped(db, conv.account_id, message_id).await? else {
        return Ok(());
    };
    if message.additional_attributes[ANSWERED] == true {
        return Ok(());
    }
    let value = message.content_attributes["submitted_values"][0]["value"].as_str();
    let choice = take_choice(db, conv.account_id, message_id, value).await?;
    // Captain stays out once someone else has the conversation
    let taken_over: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = $1 AND account_id = $2 AND id > $3
           AND message_type = 1 AND NOT private AND sender_type = 'User')",
    )
    .bind(conv.id)
    .bind(conv.account_id)
    .bind(message_id)
    .fetch_one(db)
    .await?;
    let handling = !taken_over
        && conv.assignee_id.is_none()
        && matches!(conv.status, 0 | 2)
        && choice.as_ref().is_none_or(|c| c["status"] == conv.status);
    if handling {
        match &choice {
            None => say(st, conv.id, assistant_id, EXPIRED).await?,
            Some(choice) => act_on(st, conv, assistant_id, &message, message_id, choice).await?,
        }
    }
    sqlx::query(
        "UPDATE messages SET additional_attributes = COALESCE(additional_attributes, '{}') || $3, updated_at = now()
         WHERE id = $1 AND account_id = $2",
    )
    .bind(message_id)
    .bind(conv.account_id)
    .bind(json!({ ANSWERED: true }))
    .execute(db)
    .await?;
    Ok(())
}

async fn say(st: &AppState, conversation_id: i64, assistant_id: i64, text: &str) -> Result<()> {
    post(st, conversation_id, assistant_id, text, Kind::Reply).await?;
    Ok(())
}

async fn act_on(
    st: &AppState,
    conv: &Conv,
    assistant_id: i64,
    message: &Tapped,
    message_id: i64,
    choice: &Value,
) -> Result<()> {
    let payment_id = choice["selected"]["payment_id"].as_str();
    let outcome = async {
        let session = Session::open(st, conv.account_id, conv.id, None).await?;
        if choice["connection"] != json!(session.settings.connection()) {
            return Err(Error::refused(
                "The Stripe connection changed after the question was asked.",
            ));
        }
        match payment_id {
            None => decline(&session, assistant_id, choice).await,
            Some(payment_id) if choice["kind"] == "confirm" => {
                tap_refund(
                    &session,
                    assistant_id,
                    payment_id,
                    &choice["selected"],
                    message_id,
                )
                .await
            }
            Some(payment_id) => {
                let limits = session
                    .settings
                    .refund_limits()
                    .ok_or_else(|| Error::refused(refund::REFUNDS_OFF))?;
                let charge = session.owned_payment(payment_id).await?;
                session.check_refund(limits, &charge).await?;
                let shown = answer(&message.content_attributes);
                confirm_buttons(&session, assistant_id, &charge, shown.as_deref(), false).await
            }
        }
    }
    .await;
    // The refusal comes from code and names no payment, so the customer is never told about a payment they did not tap
    let line = match outcome {
        Ok(()) => return Ok(()),
        Err(Error::Unverified) => VERIFICATION_EXPIRED,
        Err(Error::Refused(reason)) => {
            tracing::info!(conversation_id = conv.id, %reason, "captain stripe: refund prompt refused");
            REFUSED
        }
        Err(e @ (Error::Stripe { .. } | Error::Reauthorize)) => {
            super::stripe_failed(st, conv.account_id, "refund_prompt", &e).await;
            REFUSED
        }
        Err(e) => return Err(e),
    };
    match payment_id {
        Some(_) => say(st, conv.id, assistant_id, line).await,
        None => reply_with_captain(st, conv).await,
    }
}

/// After "no" the customer picks again. With nothing to pick from, or after "none of these", Captain replies.
async fn decline(session: &Session, assistant_id: i64, choice: &Value) -> Result<()> {
    let charges = match session.settings.refund_limits() {
        Some(limits) if choice["kind"] == "confirm" => session.refundable_payments(limits).await?,
        _ => Vec::new(),
    };
    if charges.len() > 1 {
        return ask(session, assistant_id, &charges).await;
    }
    reply_with_captain(&session.st, &session.conv).await
}

async fn tap_refund(
    session: &Session,
    assistant_id: i64,
    payment_id: &str,
    selected: &Value,
    message_id: i64,
) -> Result<()> {
    let expected = Expected {
        amount: selected["amount"].as_i64(),
        currency: selected["currency"].as_str().map(str::to_string),
        authorizing_message_id: Some(message_id),
    };
    let outcome = match refund::perform(session, assistant_id, payment_id, expected).await {
        Err(Error::AmountChanged(charge)) => {
            return confirm_buttons(session, assistant_id, &charge, None, true).await;
        }
        outcome => outcome?,
    };
    let text = match &outcome.refund {
        Some(refund) => {
            let amount = money::format(refund["amount"].as_i64().unwrap_or(0), refund["currency"].as_str().unwrap_or(""));
            match refund["status"].as_str() {
                Some("succeeded") => format!("Your refund of {amount} is on its way. It usually reaches you in 5 to 10 business days."),
                Some("pending") => format!("Your refund of {amount} has been submitted and is currently pending with Stripe. Once it is processed, it usually reaches you in 5 to 10 business days."),
                Some("requires_action") => format!("I started your refund of {amount}, but Stripe needs more information from you before it can send the money. Please check your email for instructions from Stripe, or tell me if you want to talk to a support agent."),
                _ => format!("I could not complete your refund of {amount} with Stripe. Tell me if you want to talk to a support agent."),
            }
        }
        None if outcome.message == refund::REJECTED => REFUSED.into(),
        None if outcome.message == refund::REQUEST_PENDING => {
            "I do not know yet whether this refund went through. A support agent can check it. Tell me if you want to talk to one.".into()
        }
        None => "This payment was already refunded in this conversation. A refund usually reaches you in 5 to 10 business days.".into(),
    };
    say(&session.st, session.conv.id, assistant_id, &text).await
}

/// The customer's choice is part of the history, so Captain answers it like a typed message.
async fn reply_with_captain(st: &AppState, conv: &Conv) -> Result<()> {
    let latest: Option<i64> = sqlx::query_scalar(
        "SELECT max(id)::bigint FROM messages WHERE conversation_id = $1 AND account_id = $2 AND message_type = 0",
    )
    .bind(conv.id)
    .bind(conv.account_id)
    .fetch_one(&st.db)
    .await?;
    if let Some(latest) = latest {
        crate::listeners::captain::reply_to(st, conv.account_id, latest).await?;
    }
    Ok(())
}

// ---------- typed list and confirmation ----------

fn message_limit(conv: &Conv) -> usize {
    if conv.instagram_dm {
        return 1_000;
    }
    match conv.channel_type.as_str() {
        "Channel::FacebookPage" => 2_000,
        "Channel::Instagram" => 1_000,
        "Channel::Line" => 5_000,
        "Channel::Sms" => 320,
        "Channel::Telegram" | "Channel::Whatsapp" => 4_096,
        "Channel::Tiktok" => 6_000,
        "Channel::TwilioSms" if conv.twilio_medium == Some(1) => 1_600,
        "Channel::TwilioSms" => 320,
        _ => 10_000,
    }
}

fn list_text(labels: &[String]) -> String {
    let head = match labels.len() {
        1 => "I found 1 payment I can refund. Reply with its number if it is the one you mean."
            .to_string(),
        n => {
            format!("I found {n} payments I can refund. Reply with the number of the one you mean.")
        }
    };
    let lines = labels
        .iter()
        .map(String::as_str)
        .chain(["None of these"])
        .enumerate()
        .map(|(i, label)| format!("\n{}. {label}", i + 1));
    head + &lines.collect::<String>()
}

fn list_key(conversation_id: i64) -> String {
    format!("list:{conversation_id}")
}

fn confirmation_key(conversation_id: i64) -> String {
    format!("confirmation:{conversation_id}")
}

async fn read(db: &sqlx::PgPool, key: &str) -> Result<Option<Value>> {
    Ok(state::get(db, key)
        .await?
        .and_then(|s| serde_json::from_str(&s).ok()))
}

pub(crate) async fn cancel_confirmation(session: &Session) -> Result<()> {
    Ok(state::delete(&session.st.db, &confirmation_key(session.conv.id)).await?)
}

/// A new list ends the earlier confirmation, so a yes to the list cannot count as a yes to an earlier payment.
pub(crate) async fn list(session: &Session, assistant_id: i64, charges: &[Value]) -> Result<()> {
    cancel_confirmation(session).await?;
    let mut shown = labels(charges);
    let limit = message_limit(&session.conv);
    while shown.len() > 1 && list_text(&shown).chars().count() > limit {
        shown.pop();
    }
    if list_text(&shown).chars().count() > limit {
        let available = limit
            .saturating_sub(list_text(&[String::new()]).chars().count())
            .max(4);
        shown[0] = shown[0].chars().take(available - 3).collect::<String>() + "...";
    }
    post(
        &session.st,
        session.conv.id,
        assistant_id,
        &list_text(&shown),
        Kind::Prompt("list"),
    )
    .await?;
    let mut choices = serde_json::Map::new();
    let mut by_payment = serde_json::Map::new();
    for (i, (charge, label)) in charges.iter().zip(&shown).enumerate() {
        choices.insert((i + 1).to_string(), charge["id"].clone());
        by_payment.insert(
            charge["id"].as_str().unwrap_or("").to_string(),
            json!(label),
        );
    }
    choices.insert((shown.len() + 1).to_string(), Value::Null);
    let stored = json!({ "choices": choices, "labels": by_payment });
    state::set(
        &session.st.db,
        &list_key(session.conv.id),
        &stored.to_string(),
        TTL,
    )
    .await?;
    Ok(())
}

pub(crate) enum Chosen {
    Payment(String),
    NoneOfThese,
    Unknown,
}

pub(crate) async fn chosen(session: &Session, number: Option<i64>) -> Result<Chosen> {
    let stored = read(&session.st.db, &list_key(session.conv.id)).await?;
    Ok(
        match stored
            .zip(number)
            .and_then(|(s, n)| s["choices"].get(n.to_string()).cloned())
        {
            Some(Value::String(payment)) => Chosen::Payment(payment),
            Some(_) => Chosen::NoneOfThese,
            None => Chosen::Unknown,
        },
    )
}

struct PromptMessage {
    id: i64,
    source_id: Option<String>,
}

/// The confirmation question, unless it failed to send or was deleted.
async fn prompt_message(session: &Session, id: i64) -> Result<Option<PromptMessage>> {
    let row: Option<(Option<String>,)> = sqlx::query_as(
        "SELECT source_id FROM messages WHERE id = $1 AND conversation_id = $2 AND account_id = $3
           AND status IS DISTINCT FROM 3 AND COALESCE(content_attributes ->> 'deleted', '') <> 'true'",
    )
    .bind(id)
    .bind(session.conv.id)
    .bind(session.conv.account_id)
    .fetch_optional(&session.st.db)
    .await?;
    Ok(row.map(|(source_id,)| PromptMessage { id, source_id }))
}

/// Whether the customer wrote, and whether Captain or an agent sent anything, after a message.
async fn after(session: &Session, message_id: i64) -> Result<(bool, bool)> {
    Ok(sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE conversation_id = $1 AND account_id = $2 AND id > $3 AND message_type = 0),
                EXISTS(SELECT 1 FROM messages WHERE conversation_id = $1 AND account_id = $2 AND id > $3 AND message_type = 1 AND NOT private)",
    )
    .bind(session.conv.id)
    .bind(session.conv.account_id)
    .bind(message_id)
    .fetch_one(&session.st.db)
    .await?)
}

pub(crate) async fn confirm_text(
    session: &Session,
    assistant_id: i64,
    charge: &Value,
    changed: bool,
) -> Result<()> {
    let db = &session.st.db;
    let previous = read(db, &confirmation_key(session.conv.id)).await?;
    // Two questions waiting for one answer: a bare yes could mean either
    let ambiguous = match previous {
        Some(p) if p["payment_id"] != charge["id"] => {
            !after(session, p["message_id"].as_i64().unwrap_or(0))
                .await?
                .0
        }
        _ => false,
    };
    let saved = read(db, &list_key(session.conv.id)).await?.and_then(|l| {
        l["labels"][charge["id"].as_str().unwrap_or("")]
            .as_str()
            .map(str::to_string)
    });
    let payment = match saved {
        Some(saved) if !changed && saved.starts_with(&charge_amount(charge)) => saved,
        _ => labels(std::slice::from_ref(charge)).remove(0),
    };
    let content = if changed {
        format!(
            "The refundable amount for this payment changed to {payment}. A refund cannot be undone. Reply yes to confirm."
        )
    } else {
        format!(
            "One last check before I refund. Do you mean this payment: {payment}? The full amount goes back to the payment method you used, and a refund cannot be undone. Reply yes to confirm."
        )
    };
    let id = post(
        &session.st,
        session.conv.id,
        assistant_id,
        &content,
        Kind::Prompt("text_confirm"),
    )
    .await?;
    let mut stored = selection(charge);
    stored["message_id"] = json!(id);
    stored["ambiguous"] = json!(ambiguous);
    stored["status"] = json!(session.conv.status);
    stored["connection"] = json!(session.settings.connection());
    state::set(
        db,
        &confirmation_key(session.conv.id),
        &stored.to_string(),
        TTL,
    )
    .await?;
    Ok(())
}

pub(crate) async fn pending_payment_id(session: &Session) -> Result<Option<String>> {
    let Some(stored) = read(&session.st.db, &confirmation_key(session.conv.id)).await? else {
        return Ok(None);
    };
    if prompt_message(session, stored["message_id"].as_i64().unwrap_or(0))
        .await?
        .is_none()
    {
        cancel_confirmation(session).await?;
        return Ok(None);
    }
    Ok(stored["payment_id"].as_str().map(str::to_string))
}

pub(crate) enum Answer {
    Confirmed(Expected),
    /// The customer has not written since the question
    Waiting,
    NotConfirmed,
    /// Nothing was asked for this payment, it expired, or Captain already replied to the answer
    NotAsked,
}

pub(crate) async fn confirmation(
    session: &Session,
    payment_id: &str,
    consume: bool,
) -> Result<Answer> {
    let key = confirmation_key(session.conv.id);
    let Some(raw) = state::get(&session.st.db, &key).await? else {
        return Ok(Answer::NotAsked);
    };
    let stored: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    if stored["payment_id"] != payment_id {
        return Ok(Answer::NotAsked);
    }
    let cancel = |answer| async move {
        cancel_confirmation(session).await?;
        Ok::<_, Error>(answer)
    };
    let Some(prompt) = prompt_message(session, stored["message_id"].as_i64().unwrap_or(0)).await?
    else {
        return cancel(Answer::NotAsked).await;
    };
    let (customer_wrote, replied) = after(session, prompt.id).await?;
    if !customer_wrote {
        return Ok(Answer::Waiting);
    }
    if replied
        || stored["status"] != session.conv.status
        || stored["connection"] != json!(session.settings.connection())
    {
        return cancel(Answer::NotAsked).await;
    }
    if !consume {
        return Ok(Answer::NotAsked);
    }
    let reply = sqlx::query(
        "SELECT id::bigint AS id, content, processed_message_content AS processed,
                COALESCE(content_attributes::jsonb, '{}') AS attrs
         FROM messages WHERE conversation_id = $1 AND account_id = $2 AND message_type = 0 AND id > $3
         ORDER BY id DESC LIMIT 1",
    )
    .bind(session.conv.id)
    .bind(session.conv.account_id)
    .bind(prompt.id)
    .fetch_one(&session.st.db)
    .await?;
    let attrs: Value = reply.try_get("attrs")?;
    let in_reply_to = attrs["in_reply_to"]
        .as_i64()
        .or_else(|| attrs["in_reply_to"].as_str()?.parse().ok());
    let external = attrs["in_reply_to_external_id"]
        .as_str()
        .filter(|s| !s.is_empty());
    let matches_external = external.is_some() && external == prompt.source_id.as_deref();
    let (to_this, explicit) = match (in_reply_to, external) {
        (Some(id), _) => (id == prompt.id, id == prompt.id),
        (None, Some(_)) => (matches_external, matches_external),
        (None, None) => (true, false),
    };
    if !to_this {
        return cancel(Answer::NotConfirmed).await;
    }
    if stored["ambiguous"] == true && !explicit {
        return cancel(Answer::NotAsked).await;
    }
    let email_channel = session.conv.channel_type == "Channel::Email";
    let text: Option<String> = if email_channel {
        if attrs["email"]["auto_reply"] == true {
            None
        } else {
            reply
                .try_get::<Option<String>, _>("processed")?
                .or(reply.try_get("content")?)
        }
    } else {
        reply.try_get("content")?
    };
    if !text.is_some_and(|t| affirmative(&t)) {
        return cancel(Answer::NotConfirmed).await;
    }
    // Only one caller can consume the confirmation
    if !state::delete_if_equals(&session.st.db, &key, &raw).await? {
        return Ok(Answer::NotAsked);
    }
    Ok(Answer::Confirmed(Expected {
        amount: stored["amount"].as_i64(),
        currency: stored["currency"].as_str().map(str::to_string),
        authorizing_message_id: Some(reply.try_get("id")?),
    }))
}

fn affirmative(content: &str) -> bool {
    let normalized = content.trim().to_lowercase();
    let normalized = normalized
        .trim_end_matches([',', '!', '.', '?'])
        .split([',', ' ', '\t', '\r', '\n'])
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    AFFIRMATIVE_WORDS.contains(&normalized.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_explicit_yes_confirms() {
        for yes in ["yes", " Yes! ", "YES, please.", "confirm"] {
            assert!(affirmative(yes), "{yes}");
        }
        for no in [
            "",
            "no",
            "yes but not that one",
            "yes?  no",
            "don't confirm",
            "> yes",
            "ok",
            "yes\n> quoted",
        ] {
            assert!(!affirmative(no), "{no}");
        }
    }

    #[test]
    fn payments_that_read_the_same_get_the_time() {
        let charge = |created| json!({ "amount": 100, "amount_refunded": 0, "currency": "usd", "created": created });
        let out = labels(&[charge(0), charge(60), charge(90_000)]);
        assert_eq!(out[0], "1.00 USD, paid on January 01, 1970 at 00:00 UTC");
        assert_eq!(out[1], "1.00 USD, paid on January 01, 1970 at 00:01 UTC");
        assert_eq!(out[2], "1.00 USD, paid on January 02, 1970");
    }

    #[test]
    fn a_tap_reads_only_the_titles_of_the_prompt() {
        let attrs = |value: Value| json!({ "items": [{ "title": "Yes", "value": "t" }], "submitted_values": [{ "title": "forged", "value": value }] });
        assert_eq!(answer(&attrs(json!("t"))).as_deref(), Some("Yes"));
        assert_eq!(answer(&attrs(json!("ch_1"))), None);
        assert_eq!(answer(&attrs(json!(["t"]))), None);
    }
}
