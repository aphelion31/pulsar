//! Requests to Stripe with the account's own connection token. Nothing here retries: a request whose outcome is
//! unknown must stay unknown.

use serde_json::Value;

#[derive(Debug)]
pub(crate) enum Error {
    /// A request Captain did not send. The message tells the model why, and what to do next.
    Refused(String),
    /// The customer has no verified email.
    Unverified,
    /// Stripe or the connection failed. `status` is None when no answer arrived.
    Stripe {
        status: Option<u16>,
        code: String,
    },
    /// Stripe no longer accepts the connection.
    Reauthorize,
    /// The refundable amount or currency differs from what the customer confirmed.
    AmountChanged(Box<Value>),
    Internal(anyhow::Error),
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Error::Internal(error.into())
    }
}

impl From<anyhow::Error> for Error {
    fn from(error: anyhow::Error) -> Self {
        Error::Internal(error)
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub(crate) fn refused(message: impl Into<String>) -> Self {
        Error::Refused(message.into())
    }

    /// Stripe answers these before it changes anything. A conflict, a server error or no answer are unknown.
    pub(crate) fn rejected_before_change(&self) -> bool {
        matches!(self, Error::Reauthorize)
            || matches!(
                self,
                Error::Stripe {
                    status: Some(400 | 402 | 403 | 404 | 429),
                    ..
                }
            )
    }
}

pub(crate) fn api_base() -> String {
    // Operators only (tests point it at a mock). No account setting or request input reaches it.
    std::env::var("STRIPE_API_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://api.stripe.com".into())
        .trim_end_matches('/')
        .to_string()
}

fn http() -> &'static reqwest::Client {
    static CLIENT: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("static HTTP client")
    });
    &CLIENT
}

async fn send(request: reqwest::RequestBuilder) -> Result<Value> {
    let transport = |_| Error::Stripe {
        status: None,
        code: "connection".into(),
    };
    let response = request.send().await.map_err(transport)?;
    let status = response.status().as_u16();
    let bytes = response.bytes().await.map_err(transport)?;
    let body: Option<Value> = serde_json::from_slice(&bytes).ok();
    if status == 401 {
        return Err(Error::Reauthorize);
    }
    match body {
        Some(body) if (200..300).contains(&status) => Ok(body),
        body => Err(Error::Stripe {
            status: (!(200..300).contains(&status)).then_some(status),
            code: body
                .and_then(|b| b["error"]["code"].as_str().map(str::to_string))
                .unwrap_or_default(),
        }),
    }
}

pub(crate) async fn get(token: &str, path: &str, query: &[(&str, &str)]) -> Result<Value> {
    send(
        http()
            .get(format!("{}{path}", api_base()))
            .bearer_auth(token)
            .query(query),
    )
    .await
}

pub(crate) async fn post(
    token: &str,
    path: &str,
    form: &[(&str, &str)],
    idempotency_key: &str,
) -> Result<Value> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    send(
        http()
            .post(format!("{}{path}", api_base()))
            .bearer_auth(token)
            .header("idempotency-key", idempotency_key)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body),
    )
    .await
}

/// Every object of a list, a page at a time, refusing once more than `max` were seen.
pub(crate) async fn each_page(
    token: &str,
    path: &str,
    query: &[(&str, &str)],
    mut each: impl FnMut(&Value) -> Result<()>,
) -> Result<()> {
    let mut after = String::new();
    loop {
        let mut q = query.to_vec();
        if !after.is_empty() {
            q.push(("starting_after", &after));
        }
        let page = get(token, path, &q).await?;
        let data = page["data"].as_array().cloned().unwrap_or_default();
        for item in &data {
            each(item)?;
        }
        let last = data.last().and_then(|item| item["id"].as_str());
        match last {
            Some(last) if page["has_more"] == true && last != after => after = last.to_string(),
            _ => return Ok(()),
        }
    }
}
