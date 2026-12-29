//! Captain's use of the account's Stripe connection (Chatwoot #17126 and #17128): what an admin allows, saved on the
//! Stripe hook under `settings['captain']`, and the settings API. Everything is behind the `captain_stripe` feature.

mod client;
mod money;
mod prompts;
mod refund;
mod rules;
mod session;
mod state;
mod tools;
mod verification;

use crate::tenant::Db;
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Map, Value, json};
use sha2_compat::{Digest, Sha256};
use sqlx::Row;

use crate::common::{ApiError, AppState, CurrentUser, account_feature_enabled, require_account};

pub(crate) use client::api_base;
pub(crate) use prompts::{answer as prompt_answer, handle_tap};
pub(crate) use tools::{definitions, identity_prompt, run as run_tool};
pub(crate) use verification::verified_email;

const FEATURE: &str = "captain_stripe";
const KEY: &str = "captain";
const KEYS: [&str; 3] = ["enabled", "disabled_tools", "refund_limits"];
const READ_TOOLS: [&str; 4] = [
    "stripe_find_customer",
    "stripe_payment_list",
    "stripe_invoice_list",
    "stripe_subscription_list",
];
const REFUND_TOOL: &str = "stripe_refund_payment";
const TOOL_IDS: [&str; 5] = [
    "stripe_find_customer",
    "stripe_payment_list",
    "stripe_invoice_list",
    "stripe_subscription_list",
    REFUND_TOOL,
];
/// `tools.yml`: title and description for the dashboard's tool picker
pub(crate) const CATALOG: [(&str, &str, &str); 5] = [
    (
        "stripe_find_customer",
        "Find Stripe Customer",
        "Find the Stripe billing profile of the customer who verified their email",
    ),
    (
        "stripe_payment_list",
        "List Stripe Payments",
        "List the recent Stripe payments of the customer who verified their email",
    ),
    (
        "stripe_invoice_list",
        "List Stripe Invoices",
        "List the recent Stripe invoices of the customer who verified their email",
    ),
    (
        "stripe_subscription_list",
        "List Stripe Subscriptions",
        "List the Stripe subscriptions of the customer who verified their email",
    ),
    (
        REFUND_TOOL,
        "Refund Stripe Payment",
        "Refund one Stripe payment in full, within the refund limits set on the Stripe integration",
    ),
];

// ---------- messages Captain's code posts ----------

pub(crate) enum Kind<'a> {
    Reply,
    Note,
    Prompt(&'a str),
    Buttons(&'a str, Vec<Value>),
}

pub(crate) async fn post(
    st: &AppState,
    conversation_id: i64,
    assistant_id: i64,
    content: &str,
    kind: Kind<'_>,
) -> anyhow::Result<i64> {
    let conv = crate::conversations::reload(&st.db, conversation_id)
        .await
        .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    let mut attributes = json!({ "is_captain": true });
    let marker = |kind: &str| json!({ "captain_stripe_refund_prompt": kind });
    let (private, content_type) = match kind {
        Kind::Reply => (false, 0),
        Kind::Note => (true, 0),
        Kind::Prompt(kind) => {
            attributes[crate::conversations::EXTRA_ADDITIONAL_ATTRS_KEY] = marker(kind);
            (false, 0)
        }
        Kind::Buttons(kind, items) => {
            attributes[crate::conversations::EXTRA_ADDITIONAL_ATTRS_KEY] = marker(kind);
            attributes["items"] = json!(items);
            (false, 4) // input_select
        }
    };
    let message = crate::conversations::insert_message(
        st,
        &conv,
        Some(("Captain::Assistant", assistant_id)),
        content,
        1,
        private,
        content_type,
        attributes,
        None,
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e:?}"))?;
    message["id"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("message without id"))
}

/// A connection Stripe no longer accepts is marked, so the admin is asked to connect again. No token is logged.
pub(crate) async fn stripe_failed(
    st: &AppState,
    account_id: i64,
    context: &str,
    error: &client::Error,
) {
    match error {
        client::Error::Reauthorize => {
            crate::integrations::stripe::mark_reauthorization_required(&st.db, account_id).await
        }
        client::Error::Stripe { status, code } => {
            tracing::error!(account_id, context, ?status, %code, "captain stripe request failed")
        }
        _ => {}
    }
}

// ---------- settings ----------

/// What an admin allows Captain to do with the account's Stripe connection.
pub(crate) struct Settings {
    hook_id: i64,
    reference_id: Option<String>,
    hook_settings: Value,
}

impl Settings {
    /// The settings of a connection Captain may use now: feature on, hook enabled, connection usable.
    pub(crate) async fn active(db: &Db, account_id: i64) -> sqlx::Result<Option<Self>> {
        if !available(db, account_id).await? {
            return Ok(None);
        }
        Ok(load(db, account_id).await?.filter(|s| {
            let mode_matches = crate::integrations::stripe::app_livemode()
                .is_none_or(|live| live == (s.mode() == "live"));
            s.hook_settings["reauthorization_required"] != true && mode_matches
        }))
    }

    fn stored(&self) -> &Value {
        &self.hook_settings[KEY]
    }

    pub(crate) fn enabled(&self) -> bool {
        self.stored()["enabled"] == true
    }

    fn disabled_tools(&self) -> Vec<String> {
        let mut tools: Vec<String> = Vec::new();
        for tool in self.stored()["disabled_tools"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(tool) = tool.as_str()
                && !tools.iter().any(|t| t == tool)
            {
                tools.push(tool.to_string());
            }
        }
        tools
    }

    /// None until an admin saves limits, which keeps refunds off. Limits that do not validate are ignored.
    pub(crate) fn refund_limits(&self) -> Option<&Value> {
        let limits = &self.stored()["refund_limits"];
        (limits.is_object() && limit_errors(limits).is_empty()).then_some(limits)
    }

    pub(crate) fn tool_enabled(&self, tool: &str) -> bool {
        if !self.enabled() {
            return false;
        }
        if tool == REFUND_TOOL {
            return self.refund_limits().is_some();
        }
        READ_TOOLS.contains(&tool) && !self.disabled_tools().iter().any(|t| t == tool)
    }

    pub(crate) fn enabled_tools(&self) -> Vec<&'static str> {
        TOOL_IDS
            .into_iter()
            .filter(|t| self.tool_enabled(t))
            .collect()
    }

    fn mode(&self) -> &'static str {
        if self.hook_settings["livemode"] == true {
            "live"
        } else {
            "sandbox"
        }
    }

    /// Which Stripe connection this is
    pub(crate) fn connection(&self) -> (i64, Option<String>, bool) {
        (
            self.hook_id,
            self.reference_id.clone(),
            self.mode() == "live",
        )
    }

    fn policy_revision(&self) -> String {
        let mut disabled = self.disabled_tools();
        disabled.sort();
        let state = json!([
            self.hook_id,
            self.reference_id,
            self.hook_settings["livemode"],
            self.enabled(),
            disabled,
            self.stored()["refund_limits"]
        ]);
        hex::encode(Sha256::digest(state.to_string()))[..16].to_string()
    }

    fn json(&self) -> Value {
        json!({
            "enabled": self.enabled(),
            "disabled_tools": self.disabled_tools(),
            "refund_limits": self.stored()["refund_limits"],
            "policy_revision": self.policy_revision(),
            "hook_id": self.hook_id,
            "stripe_account_id": self.reference_id,
            "mode": self.mode(),
        })
    }
}

/// Both features on and Stripe OAuth configured (Chatwoot `Integrations::App#stripe_enabled?`), so turning the
/// Stripe integration off also stops Captain's reads and refunds.
async fn available(db: &Db, account_id: i64) -> sqlx::Result<bool> {
    for feature in [FEATURE, "stripe_integration"] {
        let on = account_feature_enabled(db, account_id, feature)
            .await
            .map_err(|e| sqlx::Error::Protocol(e.1))?;
        if !on {
            return Ok(false);
        }
    }
    Ok(crate::integrations::stripe::oauth_configured())
}

const HOOK: &str = "SELECT id::bigint AS id, reference_id, COALESCE(settings, '{}'::jsonb) AS settings
    FROM integrations_hooks WHERE account_id = $1 AND app_id = 'stripe' AND status = 1 ORDER BY id LIMIT 1";

fn settings_from(row: &sqlx::postgres::PgRow) -> sqlx::Result<Settings> {
    Ok(Settings {
        hook_id: row.try_get("id")?,
        reference_id: row.try_get("reference_id")?,
        hook_settings: row.try_get("settings")?,
    })
}

async fn load(db: &Db, account_id: i64) -> sqlx::Result<Option<Settings>> {
    let row = sqlx::query(HOOK)
        .bind(account_id)
        .fetch_optional(db)
        .await?;
    row.map(|r| settings_from(&r)).transpose()
}

// ---------- validation ----------

/// Every value is checked for its exact type, so a string or a nested value is refused.
fn errors_for(value: &Value) -> Vec<String> {
    if value.is_null() {
        return Vec::new();
    }
    let Some(map) = value.as_object() else {
        return vec!["must be an object".into()];
    };
    let unknown: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|k| !KEYS.contains(k))
        .collect();
    if !unknown.is_empty() {
        return vec![format!("has unknown keys: {}", unknown.join(", "))];
    }
    let mut errors = Vec::new();
    let enabled = &value["enabled"];
    if !(enabled.is_boolean() || enabled.is_null()) {
        errors.push("enabled must be true or false".into());
    }
    let limits = &value["refund_limits"];
    if !limits.is_null() && *enabled != json!(true) {
        errors.push("refund_limits requires enabled to be true".into());
    }
    errors.extend(disabled_tool_errors(&value["disabled_tools"]));
    errors.extend(limit_errors(limits));
    errors
}

fn disabled_tool_errors(tools: &Value) -> Vec<String> {
    if tools.is_null() {
        return Vec::new();
    }
    let Some(tools) = tools.as_array().filter(|a| a.iter().all(Value::is_string)) else {
        return vec!["disabled_tools must be a list of Stripe tool IDs".into()];
    };
    let unknown: Vec<&str> = tools
        .iter()
        .filter_map(Value::as_str)
        .filter(|t| !READ_TOOLS.contains(t))
        .collect();
    if unknown.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "disabled_tools has unknown tools: {}",
            unknown.join(", ")
        )]
    }
}

fn whole_number_in(value: &Value, min: i64, max: i64) -> bool {
    value.as_i64().is_some_and(|n| (min..=max).contains(&n))
}

fn limit_errors(limits: &Value) -> Vec<String> {
    const LIMIT_KEYS: [&str; 4] = [
        "max_amounts",
        "max_payment_age_days",
        "max_refunds",
        "refund_period_days",
    ];
    if limits.is_null() {
        return Vec::new();
    }
    let Some(map) = limits.as_object() else {
        return vec!["refund_limits must be an object".into()];
    };
    if map.len() != LIMIT_KEYS.len() || !LIMIT_KEYS.iter().all(|k| map.contains_key(*k)) {
        return vec![format!(
            "refund_limits must have exactly these keys: {}",
            LIMIT_KEYS.join(", ")
        )];
    }
    let mut errors = amount_errors(&limits["max_amounts"]);
    if !whole_number_in(&limits["max_payment_age_days"], 1, 365) {
        errors.push("max_payment_age_days must be a whole number from 1 to 365".into());
    }
    if !whole_number_in(&limits["max_refunds"], 1, 100) {
        errors.push("max_refunds must be a whole number from 1 to 100".into());
    }
    if !whole_number_in(&limits["refund_period_days"], 1, 365) {
        errors.push("refund_period_days must be a whole number from 1 to 365".into());
    }
    errors
}

fn amount_errors(amounts: &Value) -> Vec<String> {
    let Some(map) = amounts.as_object().filter(|m| !m.is_empty()) else {
        return vec!["max_amounts must be an object with at least one currency".into()];
    };
    if map.len() > 30 {
        return vec!["max_amounts can hold at most 30 currencies".into()];
    }
    if !map
        .keys()
        .all(|c| c.len() == 3 && c.bytes().all(|b| b.is_ascii_lowercase()))
    {
        return vec!["max_amounts keys must be three-letter lowercase currency codes".into()];
    }
    if map.values().all(|v| whole_number_in(v, 1, 99_999_999)) {
        return Vec::new();
    }
    vec!["max_amounts values must be whole numbers from 1 to 99999999, in the smallest unit of the currency".into()]
}

// ---------- API ----------

pub fn account_routes() -> Router<AppState> {
    Router::new().route(
        "/captain/stripe_settings",
        get(show).patch(update).put(update),
    )
}

enum Failure {
    Api(ApiError),
    Response(Box<Response>),
}

impl<E: Into<ApiError>> From<E> for Failure {
    fn from(e: E) -> Self {
        Failure::Api(e.into())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self {
            Failure::Api(e) => e.into_response(),
            Failure::Response(r) => *r,
        }
    }
}

fn fail(status: StatusCode, body: Value) -> Failure {
    Failure::Response(Box::new((status, Json(body)).into_response()))
}

fn invalid(message: impl Into<String>) -> Failure {
    fail(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "error": message.into() }),
    )
}

/// Admins only, and 404 while the feature is off.
async fn authorize(st: &AppState, user: &CurrentUser, account_id: i64) -> Result<(), Failure> {
    let au = require_account(&st.db, user, account_id).await?;
    if au.require_admin().is_err() {
        return Err(fail(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "You are not authorized to do this action" }),
        ));
    }
    if !available(&st.db, account_id).await? {
        return Err(Failure::Response(Box::new(
            StatusCode::NOT_FOUND.into_response(),
        )));
    }
    Ok(())
}

async fn show(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
) -> Result<Json<Value>, Failure> {
    authorize(&st, &user, account_id).await?;
    let settings = load(&st.db, account_id)
        .await?
        .ok_or_else(ApiError::not_found)?;
    Ok(Json(settings.json()))
}

/// Request keys beyond the settings themselves: the tool switch and the optimistic concurrency checks.
const CONTROL_KEYS: [&str; 6] = [
    "tool",
    "refund_limits_action",
    "expected_revision",
    "expected_hook_id",
    "expected_stripe_account_id",
    "expected_mode",
];

fn request_error(updates: &Map<String, Value>) -> Option<String> {
    let unknown: Vec<&str> = updates
        .keys()
        .map(String::as_str)
        .filter(|k| !KEYS.contains(k) && !CONTROL_KEYS.contains(k))
        .collect();
    if !unknown.is_empty() {
        return Some(format!(
            "Captain Stripe settings has unknown keys: {}",
            unknown.join(", ")
        ));
    }
    let has = |key| updates.get(key);
    if has("expected_revision").is_some_and(|v| !v.is_string()) {
        return Some("expected_revision must be a string".into());
    }
    if has("expected_hook_id").is_some_and(|v| v.as_i64().is_none()) {
        return Some("expected_hook_id must be an integer".into());
    }
    if has("expected_stripe_account_id").is_some_and(|v| !v.is_string()) {
        return Some("expected_stripe_account_id must be a string".into());
    }
    if has("expected_mode").is_some_and(|v| v != "live" && v != "sandbox") {
        return Some("expected_mode must be live or sandbox".into());
    }
    if has("refund_limits_action").is_some_and(|v| v != "edit" && v != "enable") {
        return Some("refund_limits_action must be edit or enable".into());
    }
    let tool = has("tool")?;
    if updates.contains_key("disabled_tools") {
        return Some("tool cannot be combined with disabled_tools".into());
    }
    if !tool
        .as_object()
        .is_some_and(|t| t.len() == 2 && t.contains_key("id") && t.contains_key("enabled"))
    {
        return Some("tool must be an object with id and enabled".into());
    }
    if !tool["id"]
        .as_str()
        .is_some_and(|id| READ_TOOLS.contains(&id))
    {
        return Some("tool.id must be a known Stripe read tool".into());
    }
    if !tool["enabled"].is_boolean() {
        return Some("tool.enabled must be true or false".into());
    }
    None
}

fn conflict(updates: &Map<String, Value>, current: &Settings) -> Option<&'static str> {
    let differs = |key: &str, value: Value| updates.get(key).is_some_and(|v| *v != value);
    if differs("expected_hook_id", json!(current.hook_id))
        || differs("expected_stripe_account_id", json!(current.reference_id))
        || differs("expected_mode", json!(current.mode()))
    {
        return Some(
            "Stripe connection changed in another session. Review the connected Stripe account and try again.",
        );
    }
    if differs("expected_revision", json!(current.policy_revision())) {
        return Some(
            "Captain Stripe settings changed in another session. Review the latest settings and try again.",
        );
    }
    if updates
        .get("refund_limits_action")
        .is_some_and(|a| a == "edit")
        && current.stored()["refund_limits"].is_null()
    {
        return Some(
            "Refunds were disabled in another session. Enable refunds again to set limits.",
        );
    }
    None
}

fn merged(updates: &Map<String, Value>, current: &Settings) -> Value {
    let mut merged = current.stored().as_object().cloned().unwrap_or_default();
    for (key, value) in updates {
        if KEYS.contains(&key.as_str()) {
            merged.insert(key.clone(), value.clone());
        }
    }
    if let Some(tool) = updates.get("tool") {
        let id = tool["id"].as_str().unwrap_or("");
        let mut disabled = current.disabled_tools();
        disabled.retain(|t| t != id);
        if tool["enabled"] == false {
            disabled.push(id.to_string());
        }
        merged.insert("disabled_tools".into(), json!(disabled));
    }
    if updates.get("enabled").is_some_and(|e| *e == json!(false))
        && !updates.contains_key("refund_limits")
    {
        merged.insert("refund_limits".into(), Value::Null);
    }
    Value::Object(merged)
}

async fn update(
    State(st): State<AppState>,
    user: CurrentUser,
    Path(account_id): Path<i64>,
    body: Bytes,
) -> Result<Json<Value>, Failure> {
    authorize(&st, &user, account_id).await?;
    let updates: Value = if body.is_empty() {
        json!({})
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| invalid("Captain Stripe settings must be valid JSON"))?
    };
    let Some(updates) = updates.as_object() else {
        return Err(invalid("Captain Stripe settings must be an object"));
    };
    if let Some(error) = request_error(updates) {
        return Err(invalid(error));
    }

    let mut tx = st.db.begin().await?;
    let row = sqlx::query(&format!("{HOOK} FOR UPDATE"))
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(ApiError::not_found)?;
    let mut settings = settings_from(&row)?;
    if let Some(error) = conflict(updates, &settings) {
        return Err(fail(
            StatusCode::CONFLICT,
            json!({ "error": error, "settings": settings.json() }),
        ));
    }
    let before = settings.stored().clone();
    let after = merged(updates, &settings);
    let errors = errors_for(&after);
    if !errors.is_empty() {
        let errors: Vec<String> = errors
            .iter()
            .map(|e| format!("Settings captain {e}"))
            .collect();
        return Err(invalid(errors.join(", ")));
    }
    sqlx::query(
        "UPDATE integrations_hooks SET settings = COALESCE(settings, '{}'::jsonb) || $3, updated_at = now()
         WHERE id = $1 AND account_id = $2",
    )
    .bind(settings.hook_id)
    .bind(account_id)
    .bind(json!({ KEY: after }))
    .execute(&mut *tx)
    .await?;
    // These settings decide whether Captain can refund money, so every change is kept in the audit log
    if before != after {
        sqlx::query(
            "INSERT INTO audits (auditable_id, auditable_type, associated_id, associated_type, user_id, user_type,
                username, action, audited_changes, version, request_uuid, created_at)
             VALUES ($1, 'Integrations::Hook', $2, 'Account', $3, 'User', $4, 'update', $5,
                (SELECT COALESCE(max(version), 0) + 1 FROM audits WHERE auditable_id = $1 AND auditable_type = 'Integrations::Hook'),
                $6, now())",
        )
        .bind(settings.hook_id)
        .bind(account_id)
        .bind(user.id)
        .bind(&user.email)
        .bind(json!({ "captain_stripe_settings": [before, after] }))
        .bind(uuid::Uuid::new_v4().to_string())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    settings.hook_settings[KEY] = after;
    Ok(Json(settings.json()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Value {
        json!({ "max_amounts": { "usd": 5000 }, "max_payment_age_days": 30, "max_refunds": 2, "refund_period_days": 30 })
    }

    #[test]
    fn settings_accept_only_exact_types() {
        assert!(errors_for(&json!({ "enabled": true, "disabled_tools": ["stripe_invoice_list"], "refund_limits": limits() })).is_empty());
        for bad in [
            json!([1]),
            json!("x"),
            json!({ "other": 1 }),
            json!({ "enabled": "true" }),
            json!({ "enabled": true, "disabled_tools": [1] }),
            json!({ "enabled": true, "disabled_tools": [REFUND_TOOL] }),
            json!({ "refund_limits": limits() }),
            json!({ "enabled": true, "refund_limits": { "max_refunds": 1 } }),
        ] {
            assert!(!errors_for(&bad).is_empty(), "{bad}");
        }
        for (key, value) in [
            ("max_refunds", json!(0)),
            ("max_refunds", json!("2")),
            ("max_payment_age_days", json!(1.5)),
            ("refund_period_days", json!(366)),
            ("max_amounts", json!({})),
            ("max_amounts", json!({ "US": 1 })),
            ("max_amounts", json!({ "usd": 100_000_000 })),
        ] {
            let mut bad = limits();
            bad[key] = value;
            assert!(!limit_errors(&bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn refunds_need_enabled_captain_and_saved_limits() {
        let settings = |captain: Value| Settings {
            hook_id: 1,
            reference_id: None,
            hook_settings: json!({ "captain": captain }),
        };
        assert!(settings(json!(null)).enabled_tools().is_empty());
        assert_eq!(
            settings(json!({ "enabled": true })).enabled_tools(),
            READ_TOOLS
        );
        assert!(
            !settings(json!({ "enabled": false, "refund_limits": limits() }))
                .tool_enabled(REFUND_TOOL)
        );
        assert!(
            settings(json!({ "enabled": true, "refund_limits": limits() }))
                .tool_enabled(REFUND_TOOL)
        );
    }
}
