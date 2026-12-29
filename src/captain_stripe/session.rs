//! One use of the account's Stripe connection for the customer who verified an email in a conversation. Everything
//! read or changed goes through the customers found here: no caller passes a customer ID or an email.

use crate::tenant::Db;
use serde_json::{Value, json};
use sqlx::Row;
use tokio::sync::OnceCell;

use super::{
    REFUND_TOOL, Settings,
    client::{self, Error, Result},
    money, rules, verification,
};
use crate::common::AppState;

const NOT_CONNECTED: &str = "Stripe is not available to you in this conversation. Do not call the Stripe tools again. \
Ask whether the customer wants to talk to a support agent.";
pub(crate) const NOT_OWNED: &str = "No payment with that ID belongs to the customer who verified their email. Use only a \
payment ID that the payment list returned in this conversation. Nothing was sent to Stripe.";
const TOO_MANY_PAYMENTS: &str = "This customer has too many payments to check the refund rules here. Nothing was sent \
to Stripe. Offer to connect the customer with a support agent.";

const RECENT_LIMIT: &str = "10";
const PAGE_SIZE: &str = "100";
/// The refund count reads every payment across matching customers. Past these caps it cannot be trusted.
const MAX_CUSTOMERS: usize = 20;
const MAX_PAYMENTS: usize = 1000;

/// The conversation as stored now.
pub(crate) struct Conv {
    pub id: i64,
    pub account_id: i64,
    pub display_id: i64,
    pub status: i32,
    pub assignee_id: Option<i64>,
    pub assistant_id: Option<i64>,
    pub channel_type: String,
    pub inbox_name: String,
    pub contact_inbox_id: Option<i64>,
    pub instagram_dm: bool,
    pub twilio_medium: Option<i32>,
}

impl Conv {
    pub(crate) async fn load(db: &Db, account_id: i64, id: i64) -> sqlx::Result<Self> {
        let r = sqlx::query(
            "SELECT c.id::bigint AS id, c.account_id::bigint AS account_id, c.display_id::bigint AS display_id,
                    c.status, c.assignee_id::bigint AS assignee_id,
                    c.contact_inbox_id::bigint AS contact_inbox_id,
                    COALESCE(c.additional_attributes ->> 'type', '') = 'instagram_direct_message' AS instagram_dm,
                    i.channel_type, i.name AS inbox_name, tw.medium AS twilio_medium,
                    (SELECT ci.captain_assistant_id::bigint FROM captain_inboxes ci
                       JOIN captain_assistants a ON a.id = ci.captain_assistant_id AND a.account_id = c.account_id
                      WHERE ci.inbox_id = c.inbox_id ORDER BY a.id LIMIT 1) AS assistant_id
             FROM conversations c
             JOIN inboxes i ON i.id = c.inbox_id
             LEFT JOIN channel_twilio_sms tw ON i.channel_type = 'Channel::TwilioSms' AND tw.id = i.channel_id
             WHERE c.id = $1 AND c.account_id = $2",
        )
        .bind(id)
        .bind(account_id)
        .fetch_one(db)
        .await?;
        Ok(Conv {
            id: r.try_get("id")?,
            account_id: r.try_get("account_id")?,
            display_id: r.try_get("display_id")?,
            status: r.try_get("status")?,
            assignee_id: r.try_get("assignee_id")?,
            assistant_id: r.try_get("assistant_id")?,
            channel_type: r.try_get("channel_type")?,
            inbox_name: r
                .try_get::<Option<String>, _>("inbox_name")?
                .unwrap_or_default(),
            contact_inbox_id: r.try_get("contact_inbox_id")?,
            instagram_dm: r.try_get("instagram_dm")?,
            twilio_medium: r.try_get("twilio_medium")?,
        })
    }

    pub(crate) fn widget(&self) -> bool {
        self.channel_type == "Channel::WebWidget"
    }

    pub(crate) fn verification(&self) -> verification::Conversation {
        verification::Conversation {
            id: self.id,
            contact_inbox_id: self.contact_inbox_id,
            email_channel: self.channel_type == "Channel::Email",
            inbox_name: self.inbox_name.clone(),
        }
    }
}

pub(crate) struct Session {
    pub st: AppState,
    pub conv: Conv,
    pub settings: Settings,
    token: String,
    customers: OnceCell<Vec<Value>>,
}

impl Session {
    /// Refuses unless the feature is on, the connection usable, Captain enabled and the named tool allowed.
    pub(crate) async fn open(
        st: &AppState,
        account_id: i64,
        conversation_id: i64,
        tool: Option<&str>,
    ) -> Result<Self> {
        let conv = Conv::load(&st.db, account_id, conversation_id).await?;
        let settings = Settings::active(&st.db, account_id)
            .await?
            .filter(Settings::enabled)
            .ok_or_else(|| Error::refused(NOT_CONNECTED))?;
        if let Some(tool) = tool
            && !settings.tool_enabled(tool)
        {
            return Err(Error::refused(if tool == REFUND_TOOL {
                super::refund::REFUNDS_OFF
            } else {
                super::tools::TOOL_DISABLED
            }));
        }
        let token = crate::integrations::stripe::api_token(&st.db, account_id)
            .await
            .map_err(|_| Error::Stripe {
                status: None,
                code: "token_refresh".into(),
            })?
            .ok_or(Error::Reauthorize)?;
        Ok(Session {
            st: st.clone(),
            conv,
            settings,
            token,
            customers: OnceCell::new(),
        })
    }

    /// Read from stored state, never from anything the model or the customer's text says.
    pub(crate) async fn verified_email(&self) -> Result<String> {
        verification::verified_email(&self.st.db, self.conv.id)
            .await?
            .ok_or(Error::Unverified)
    }

    pub(crate) async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        client::get(&self.token, path, query).await
    }

    pub(crate) async fn post(&self, path: &str, form: &[(&str, &str)], key: &str) -> Result<Value> {
        client::post(&self.token, path, form, key).await
    }

    /// The Stripe customers whose email equals the verified one. The list endpoint matches exactly, Search also
    /// finds another case but is not offered everywhere, so it only adds to the list result.
    pub(crate) async fn customers(&self) -> Result<&Vec<Value>> {
        self.customers
            .get_or_try_init(|| async {
                let email = self.verified_email().await?;
                let mut found = data(self.get("/v1/customers", &[("email", &email), ("limit", PAGE_SIZE)]).await?);
                let escaped = email.replace('\\', "\\\\").replace('"', "\\\"");
                let query = format!("email:\"{escaped}\"");
                match self.get("/v1/customers/search", &[("query", &query), ("limit", PAGE_SIZE)]).await {
                    Ok(page) => found.extend(data(page)),
                    Err(Error::Stripe { status: Some(400 | 403 | 404), code }) => {
                        tracing::info!(%code, "captain stripe: customer search unavailable, using the list result only")
                    }
                    Err(e) => return Err(e),
                }
                let mut seen = std::collections::HashSet::new();
                found.retain(|c| {
                    c["email"].as_str().is_some_and(|e| e.to_lowercase() == email)
                        && c["id"].as_str().is_some_and(|id| seen.insert(id.to_string()))
                });
                Ok(found)
            })
            .await
    }

    async fn customer_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .customers()
            .await?
            .iter()
            .filter_map(|c| c["id"].as_str().map(str::to_string))
            .collect())
    }

    async fn per_customer(&self, path: &str) -> Result<Vec<Value>> {
        let mut records = Vec::new();
        for id in self.customer_ids().await? {
            records.extend(data(
                self.get(path, &[("customer", &id), ("limit", RECENT_LIMIT)])
                    .await?,
            ));
        }
        Ok(records)
    }

    pub(crate) async fn recent_charges(&self) -> Result<Vec<Value>> {
        let mut charges = self.per_customer("/v1/charges").await?;
        charges.sort_by_key(|c| std::cmp::Reverse(c["created"].as_i64()));
        Ok(charges)
    }

    /// Payments without their Stripe IDs: refund prompts resolve payments server side.
    pub(crate) async fn payments(&self) -> Result<Vec<Value>> {
        Ok(self
            .recent_charges()
            .await?
            .iter()
            .map(payment_details)
            .collect())
    }

    pub(crate) async fn invoices(&self) -> Result<Vec<Value>> {
        Ok(self
            .per_customer("/v1/invoices")
            .await?
            .iter()
            .map(invoice_details)
            .collect())
    }

    pub(crate) async fn subscriptions(&self) -> Result<Value> {
        let mut records = Vec::new();
        let mut has_more = false;
        for id in self.customer_ids().await? {
            let current = self
                .get(
                    "/v1/subscriptions",
                    &[("customer", &id), ("limit", RECENT_LIMIT)],
                )
                .await?;
            let all = self
                .get(
                    "/v1/subscriptions",
                    &[
                        ("customer", &id),
                        ("status", "all"),
                        ("limit", RECENT_LIMIT),
                    ],
                )
                .await?;
            has_more |= current["has_more"] == true || all["has_more"] == true;
            let mut seen = std::collections::HashSet::new();
            let mut combined: Vec<Value> = data(current).into_iter().chain(data(all)).collect();
            combined.retain(|s| seen.insert(s["id"].to_string()));
            has_more |= combined.len() > 10;
            combined.truncate(10);
            records.extend(combined);
        }
        let products = self.product_names(&records).await?;
        let truncated = records.iter().any(|s| s["items"]["has_more"] == true);
        let subscriptions: Vec<Value> = records
            .iter()
            .map(|s| subscription_details(s, &products))
            .collect();
        let mut out = json!({ "subscriptions": subscriptions, "has_more": has_more });
        if has_more || truncated {
            out["note"] = json!(
                "Only a subset of subscriptions or subscription items is shown. Do not claim no other subscriptions or items exist."
            );
        }
        Ok(out)
    }

    async fn product_names(
        &self,
        subscriptions: &[Value],
    ) -> Result<std::collections::HashMap<String, String>> {
        let mut ids: Vec<&str> = subscriptions
            .iter()
            .flat_map(|s| s["items"]["data"].as_array().into_iter().flatten())
            .filter_map(|item| item["price"]["product"].as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        let mut names = std::collections::HashMap::new();
        for chunk in ids.chunks(100) {
            let mut query: Vec<(&str, &str)> = chunk.iter().map(|id| ("ids[]", *id)).collect();
            query.push(("limit", PAGE_SIZE));
            match self.get("/v1/products", &query).await {
                Ok(page) => {
                    for p in data(page) {
                        if let (Some(id), Some(name)) = (p["id"].as_str(), p["name"].as_str()) {
                            names.insert(id.to_string(), name.to_string());
                        }
                    }
                }
                // Existing installations may not have granted product_read
                Err(Error::Stripe {
                    status: Some(403), ..
                }) => break,
                Err(e) => return Err(e),
            }
        }
        Ok(names)
    }

    /// The payment, only when Stripe says it belongs to one of the verified customers.
    pub(crate) async fn owned_payment(&self, payment_id: &str) -> Result<Value> {
        if !super::refund::valid_payment_id(payment_id) {
            return Err(Error::refused(NOT_OWNED));
        }
        let charge = match self.get(&format!("/v1/charges/{payment_id}"), &[]).await {
            Err(Error::Stripe { code, .. }) if code == "resource_missing" => {
                return Err(Error::refused(NOT_OWNED));
            }
            other => other?,
        };
        let customer = charge["customer"]
            .as_str()
            .or_else(|| charge["customer"]["id"].as_str());
        let owned = match customer {
            Some(customer) => self.customer_ids().await?.iter().any(|id| id == customer),
            None => false,
        };
        if !owned || charge["id"] != payment_id {
            return Err(Error::refused(NOT_OWNED));
        }
        Ok(charge)
    }

    /// Refunds made to the verified customer since the given time, counted by the date of the refund. A refund can
    /// be made on an old payment, so every payment is read.
    async fn refunds_since(&self, since: i64) -> Result<usize> {
        let ids = self.customer_ids().await?;
        if ids.len() > MAX_CUSTOMERS {
            return Err(Error::refused(TOO_MANY_PAYMENTS));
        }
        let (mut seen, mut count) = (0, 0);
        for id in ids {
            let query = [
                ("customer", id.as_str()),
                ("limit", PAGE_SIZE),
                ("expand[]", "data.refunds"),
            ];
            client::each_page(&self.token, "/v1/charges", &query, |charge| {
                seen += 1;
                if seen > MAX_PAYMENTS {
                    return Err(Error::refused(TOO_MANY_PAYMENTS));
                }
                if charge["amount_refunded"].as_i64() == Some(0) {
                    return Ok(());
                }
                // Stripe returns the first refunds of a payment. More than that counts as over any limit, and so
                // does a refunded payment whose refunds are missing.
                let refunds = &charge["refunds"];
                let Some(list) = refunds["data"]
                    .as_array()
                    .filter(|_| refunds["has_more"] != true)
                else {
                    return Err(Error::refused(TOO_MANY_PAYMENTS));
                };
                count += list
                    .iter()
                    .filter(|r| r["status"] != "failed" && r["status"] != "canceled")
                    .filter(|r| r["created"].as_i64().is_none_or(|created| created >= since))
                    .count();
                Ok(())
            })
            .await?;
        }
        Ok(count)
    }

    pub(crate) async fn check_count(&self, limits: &Value) -> Result<()> {
        let since = chrono::Utc::now().timestamp()
            - limits["refund_period_days"].as_i64().unwrap_or(365) * 86_400;
        if self.refunds_since(since).await? as i64 >= limits["max_refunds"].as_i64().unwrap_or(0) {
            return rules::count_reached();
        }
        Ok(())
    }

    /// Every refund rule. The count is read last, because it is the only one that needs more requests.
    pub(crate) async fn check_refund(&self, limits: &Value, charge: &Value) -> Result<i64> {
        rules::check_payment(limits, charge, chrono::Utc::now().timestamp())?;
        self.check_count(limits).await?;
        Ok(rules::refundable_amount(charge))
    }

    /// The recent payments Captain may refund. Refuses when the customer reached the refund count.
    pub(crate) async fn refundable_payments(&self, limits: &Value) -> Result<Vec<Value>> {
        self.check_count(limits).await?;
        let now = chrono::Utc::now().timestamp();
        let mut charges = self.recent_charges().await?;
        charges.retain(|c| rules::check_payment(limits, c, now).is_ok());
        Ok(charges)
    }
}

fn data(mut page: Value) -> Vec<Value> {
    match page["data"].take() {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

pub(crate) fn date(timestamp: &Value) -> Option<String> {
    chrono::DateTime::from_timestamp(timestamp.as_i64()?, 0)
        .map(|t| t.format("%Y-%m-%d").to_string())
}

fn amount_of(record: &Value, key: &str) -> Option<String> {
    money::format_value(&record[key], record["currency"].as_str().unwrap_or(""))
}

fn compact(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    value
}

fn payment_details(c: &Value) -> Value {
    compact(json!({
        "status": c["status"], "amount": amount_of(c, "amount"), "captured_amount": amount_of(c, "amount_captured"),
        "captured": c["captured"], "refunded_amount": amount_of(c, "amount_refunded"), "fully_refunded": c["refunded"],
        "disputed": c["disputed"], "created_on": date(&c["created"]), "description": c["description"],
        "failure_message": c["failure_message"],
    }))
}

fn invoice_details(i: &Value) -> Value {
    compact(json!({
        "number": i["number"], "status": i["status"], "total": amount_of(i, "total"),
        "amount_due": amount_of(i, "amount_due"), "amount_paid": amount_of(i, "amount_paid"),
        "amount_remaining": amount_of(i, "amount_remaining"), "created_on": date(&i["created"]),
        "due_on": date(&i["due_date"]),
    }))
}

fn subscription_details(s: &Value, products: &std::collections::HashMap<String, String>) -> Value {
    let items: Vec<Value> = s["items"]["data"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let price = &item["price"];
            let unit = if price["unit_amount_decimal"].is_null() { &price["unit_amount"] } else { &price["unit_amount_decimal"] };
            let period_end = if item["current_period_end"].is_null() { &s["current_period_end"] } else { &item["current_period_end"] };
            let plan = price["product"].as_str().and_then(|id| products.get(id)).map(|n| json!(n));
            let recurring = &price["recurring"];
            compact(json!({
                "plan": plan.unwrap_or_else(|| price["nickname"].clone()),
                "quantity": item["quantity"],
                "unit_price": money::format_value(unit, price["currency"].as_str().unwrap_or("")),
                "billed_every": recurring["interval"].as_str().map(|i| format!("{} {i}", recurring["interval_count"])),
                "current_period_ends_on": date(period_end),
            }))
        })
        .collect();
    compact(json!({
        "status": s["status"], "cancel_at_period_end": s["cancel_at_period_end"], "cancels_on": date(&s["cancel_at"]),
        "canceled_on": date(&s["canceled_at"]), "trial_ends_on": date(&s["trial_end"]), "items": items,
        "items_truncated": (s["items"]["has_more"] == true).then_some(true),
    }))
}
