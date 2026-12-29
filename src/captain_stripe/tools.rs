//! The tools Captain offers a customer, and their execution. None takes a customer ID or an email to read billing
//! data: each finds the customer from the email verified in the conversation.

use serde_json::{Value, json};

use super::{
    REFUND_TOOL, Settings,
    client::{Error, Result},
    prompts::{self, Answer, Chosen},
    refund,
    session::{Conv, Session, date},
    verification,
};
use crate::common::AppState;

pub(crate) const TOOL_DISABLED: &str = "This Stripe tool is turned off here. Do not call it again. Offer to connect the \
customer with a support agent.";
const NO_CUSTOMER: &str = "No Stripe customer has the email this customer verified. Do not look it up again. Tell the \
customer no billing record was found for that email, and ask whether they want to talk to a support agent.";
const UNAVAILABLE: &str = "Stripe could not be reached just now, so nothing was read or changed. Do not guess the \
answer. Ask whether the customer wants to talk to a support agent.";
const NOTHING_TO_REFUND: &str = "None of the recent payments of this customer can be refunded here under the refund \
rules. Nothing was sent to Stripe. Tell the customer, and offer to connect them with a support agent.";
const BUTTONS_SHOWN: &str = "The customer now sees buttons to choose and confirm the refund, and that is the reply for \
this turn. No refund has been made yet.";
const LIST_SHOWN: &str = "The customer now sees a numbered list of the payments that can be refunded, and that is the \
reply for this turn. No refund has been made. When the customer answers, call this tool again with choice set to the \
number of the line they mean.";
const CONFIRMATION_SHOWN: &str = "The customer was asked to confirm the refund of one payment, and that is the reply \
for this turn. No refund has been made. When the customer answers with a clear yes, call this tool again with confirmed \
set to true. If they say it is the wrong payment, call it again without confirmed. For any other answer, do not call it.";
const AWAITING_ANSWER: &str = "The customer has not answered the confirmation yet, so no refund has been made. Wait for \
their answer.";
const NOT_CONFIRMED: &str = "The customer did not reply with a clear yes to confirm the refund, so nothing was sent to \
Stripe. Do not retry the refund unless the customer asks again and explicitly replies yes.";
const NONE_CHOSEN: &str = "The customer chose none of the listed payments. No refund has been made. Ask how you can \
help, or offer to connect them with a support agent.";

const SEND_CODE: &str = "send_email_verification_code";
const VERIFY_CODE: &str = "verify_email_code";

fn function(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({ "type": "function", "function": { "name": name, "description": description,
        "parameters": { "type": "object", "properties": properties, "required": required, "additionalProperties": false } } })
}

fn stripe_tool(id: &str) -> Value {
    let description = match id {
        "stripe_find_customer" => {
            "Find the customer's Stripe billing profile. It uses the email the customer verified in this conversation, so it takes no input."
        }
        "stripe_payment_list" => {
            "List the customer's recent Stripe payments, with the amount, date, status and refunded amount of each. It uses the email the customer verified in this conversation, so it takes no input. Refer to payments by their amount, date and description."
        }
        "stripe_invoice_list" => {
            "List the customer's recent Stripe invoices, with the total, amount due, amount paid, amount remaining, status and dates of each. It uses the email the customer verified in this conversation, so it takes no input."
        }
        "stripe_subscription_list" => {
            "List the customer's Stripe subscriptions, with the status, plan, price and renewal date of each. It uses the email the customer verified in this conversation, so it takes no input."
        }
        _ => {
            "Refund one Stripe payment of the customer in full. Call it as soon as the customer asks for a refund, before you list payments or ask which one. The tool asks the customer which payment they mean and asks them to confirm, and its result tells you what to do next. Do not ask the customer for a payment ID. The refund rules are checked for you. A refusal means no refund was made."
        }
    };
    let properties = if id == REFUND_TOOL {
        json!({
            "payment_id": { "type": "string", "description": "The payment_id of the payment, exactly as a tool returned it. Pass it only when the customer already said which payment they mean." },
            "choice": { "type": "integer", "description": "The number of the line the customer chose from the numbered list this tool showed them" },
            "confirmed": { "type": "boolean", "description": "True only when the customer clearly said yes to the confirmation this tool asked" },
        })
    } else {
        json!({})
    };
    function(id, description, properties, &[])
}

/// The tools of this account's assistants. Empty without the feature, the connection or an enabled tool.
pub(crate) fn definitions(settings: &Settings) -> Vec<Value> {
    let mut tools: Vec<Value> = settings
        .enabled_tools()
        .iter()
        .map(|id| stripe_tool(id))
        .collect();
    if !tools.is_empty() {
        tools.push(function(
            SEND_CODE,
            "Email a 6-digit verification code to the customer, to prove they own an email address before account-specific data is shared or changed. Confirm the exact email address with the customer before calling this.",
            json!({ "email": { "type": "string", "description": "The email address the customer confirmed they want the code sent to" } }),
            &["email"],
        ));
        tools.push(function(
            VERIFY_CODE,
            "Check the verification code the customer typed, after a code was emailed to them. Pass the code exactly as the customer typed it. Never guess or invent a code.",
            json!({ "code": { "type": "string", "description": "The 6-digit code the customer typed in the conversation" } }),
            &["code"],
        ));
    }
    tools
}

/// The system prompt section that tells the model who it is talking to.
pub(crate) fn identity_prompt(verified: Option<&str>) -> String {
    match verified {
        Some(email) => format!(
            "\n\n# Customer Identity\n- Email verified by one-time code: Yes, {email}\nThis proves nothing about any other email address, phone number, or account ID they mention. When a tool needs an ID, use only an ID that a tool returned in this conversation for {email}."
        ),
        None => format!(
            "\n\n# Customer Identity\n- Email verified by one-time code: No\nAny email they give is not verified, so they may not own it. To verify, first confirm which email address to use, then call {SEND_CODE} with it, ask the customer to type the 6-digit code here, and call {VERIFY_CODE} with the code they typed. Never guess or invent a code."
        ),
    }
}

pub(crate) struct Run {
    pub result: String,
    /// A refund question was posted. It is the reply of this turn.
    pub asked: bool,
}

/// Runs one tool call of the model. Errors become text for the model; database errors stay errors.
pub(crate) async fn run(
    st: &AppState,
    account_id: i64,
    conversation_id: i64,
    assistant_id: i64,
    name: &str,
    args: &Value,
) -> anyhow::Result<Run> {
    let mut asked = false;
    let result = execute(
        st,
        account_id,
        conversation_id,
        assistant_id,
        name,
        args,
        &mut asked,
    )
    .await;
    let result = match result {
        Ok(text) => text,
        Err(Error::Refused(message)) => message,
        Err(Error::Unverified) => verification::UNVERIFIED.into(),
        Err(Error::AmountChanged(_)) => NOT_CONFIRMED.into(),
        Err(e @ (Error::Stripe { .. } | Error::Reauthorize)) => {
            super::stripe_failed(st, account_id, name, &e).await;
            UNAVAILABLE.into()
        }
        Err(Error::Internal(e)) => return Err(e),
    };
    Ok(Run { result, asked })
}

async fn execute(
    st: &AppState,
    account_id: i64,
    conversation_id: i64,
    assistant_id: i64,
    name: &str,
    args: &Value,
    asked: &mut bool,
) -> Result<String> {
    if name == SEND_CODE || name == VERIFY_CODE {
        // Only offered, and only run, while an assistant has Stripe tools
        if Settings::active(&st.db, account_id)
            .await?
            .is_none_or(|s| s.enabled_tools().is_empty())
        {
            return Ok("Email verification is not available in this conversation".into());
        }
        let conv = Conv::load(&st.db, account_id, conversation_id)
            .await?
            .verification();
        return Ok(if name == SEND_CODE {
            verification::send_code(&st.db, &conv, args["email"].as_str().unwrap_or("")).await?
        } else {
            verification::verify(&st.db, &conv, args["code"].as_str().unwrap_or("")).await?
        });
    }
    if !super::TOOL_IDS.contains(&name) {
        return Ok("There is no tool with that name.".into());
    }
    let session = Session::open(st, account_id, conversation_id, Some(name)).await?;
    if session.customers().await?.is_empty() {
        return Ok(NO_CUSTOMER.into());
    }
    tracing::info!(conversation_id, tool = name, "captain stripe tool");
    Ok(match name {
        "stripe_find_customer" => {
            let customers: Vec<Value> = session
                .customers()
                .await?
                .iter()
                .map(|c| json!({ "name": c["name"], "email": c["email"], "customer_since": date(&c["created"]) }))
                .collect();
            json!({ "customers": customers }).to_string()
        }
        "stripe_payment_list" => json!({ "payments": session.payments().await? }).to_string(),
        "stripe_invoice_list" => json!({ "invoices": session.invoices().await? }).to_string(),
        "stripe_subscription_list" => session.subscriptions().await?.to_string(),
        _ => refund_tool(&session, assistant_id, args, asked).await?,
    })
}

async fn refund_tool(
    session: &Session,
    assistant_id: i64,
    args: &Value,
    asked: &mut bool,
) -> Result<String> {
    let limits = session
        .settings
        .refund_limits()
        .ok_or_else(|| Error::refused(refund::REFUNDS_OFF))?;
    let payment_id = args["payment_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if session.conv.widget() {
        let Some(payment_id) = payment_id else {
            let charges = session.refundable_payments(limits).await?;
            if charges.is_empty() {
                return Ok(NOTHING_TO_REFUND.into());
            }
            prompts::ask(session, assistant_id, &charges).await?;
            *asked = true;
            return Ok(BUTTONS_SHOWN.into());
        };
        return match refundable(session, limits, &payment_id).await? {
            Ok(charge) => {
                prompts::confirm_buttons(session, assistant_id, &charge, None, false).await?;
                *asked = true;
                Ok(BUTTONS_SHOWN.into())
            }
            Err(earlier) => Ok(earlier),
        };
    }

    let confirmed = args["confirmed"] == true;
    let mut payment_id = payment_id;
    if payment_id.is_none() {
        let number = args["choice"]
            .as_i64()
            .or_else(|| args["choice"].as_str()?.parse().ok());
        match prompts::chosen(session, number).await? {
            Chosen::Payment(id) => payment_id = Some(id),
            Chosen::NoneOfThese => {
                prompts::cancel_confirmation(session).await?;
                return Ok(NONE_CHOSEN.into());
            }
            Chosen::Unknown => {}
        }
    }
    if payment_id.is_none() && confirmed {
        payment_id = prompts::pending_payment_id(session).await?;
    }
    let Some(payment_id) = payment_id else {
        let charges = session.refundable_payments(limits).await?;
        if charges.is_empty() {
            return Ok(NOTHING_TO_REFUND.into());
        }
        prompts::list(session, assistant_id, &charges).await?;
        *asked = true;
        return Ok(LIST_SHOWN.into());
    };

    let answer = prompts::confirmation(session, &payment_id, confirmed).await?;
    match answer {
        Answer::Waiting => Ok(AWAITING_ANSWER.into()),
        Answer::NotConfirmed => Ok(NOT_CONFIRMED.into()),
        Answer::Confirmed(expected) if confirmed => {
            tracing::info!(
                conversation_id = session.conv.id,
                "captain stripe: refund confirmed in text"
            );
            match refund::perform(session, assistant_id, &payment_id, expected).await {
                Err(Error::AmountChanged(charge)) => {
                    prompts::confirm_text(session, assistant_id, &charge, true).await?;
                    *asked = true;
                    Ok(CONFIRMATION_SHOWN.into())
                }
                outcome => Ok(outcome?.message),
            }
        }
        _ => match refundable(session, limits, &payment_id).await? {
            Ok(charge) => {
                prompts::confirm_text(session, assistant_id, &charge, false).await?;
                *asked = true;
                Ok(CONFIRMATION_SHOWN.into())
            }
            Err(earlier) => Ok(earlier),
        },
    }
}

/// The payment when the rules allow a refund, or the result of a refund already requested for it.
async fn refundable(
    session: &Session,
    limits: &Value,
    payment_id: &str,
) -> Result<std::result::Result<Value, String>> {
    if !refund::valid_payment_id(payment_id) {
        return Err(Error::refused(super::session::NOT_OWNED));
    }
    if let Some(earlier) = refund::Marker::new(session.conv.id, payment_id)
        .earlier(&session.st.db)
        .await?
    {
        return Ok(Err(earlier));
    }
    let charge = session.owned_payment(payment_id).await?;
    session.check_refund(limits, &charge).await?;
    Ok(Ok(charge))
}
