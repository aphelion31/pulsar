//! Stripe sends an amount in the smallest unit of its currency. This writes it the way a person reads it.

use serde_json::Value;

const ZERO_DECIMAL: [&str; 15] = [
    "bif", "clp", "djf", "gnf", "jpy", "kmf", "krw", "mga", "pyg", "rwf", "vnd", "vuv", "xaf",
    "xof", "xpf",
];
const THREE_DECIMAL: [&str; 5] = ["bhd", "jod", "kwd", "omr", "tnd"];

pub(crate) fn format(amount: i64, currency: &str) -> String {
    format_decimal(&amount.to_string(), currency)
}

/// Also takes the decimal strings of `unit_amount_decimal`.
pub(crate) fn format_value(amount: &Value, currency: &str) -> Option<String> {
    match amount {
        Value::Number(n) => Some(format_decimal(&n.to_string(), currency)),
        Value::String(s) => Some(format_decimal(s, currency)),
        _ => None,
    }
}

fn format_decimal(amount: &str, currency: &str) -> String {
    let code = currency.to_lowercase();
    let digits = if ZERO_DECIMAL.contains(&code.as_str()) {
        0
    } else if THREE_DECIMAL.contains(&code.as_str()) {
        3
    } else {
        2
    };
    let (sign, amount) = amount.strip_prefix('-').map_or(("", amount), |a| ("-", a));
    let (whole, fraction) = amount.split_once('.').unwrap_or((amount, ""));
    let whole = format!("{whole:0>width$}", width = digits + 1);
    let (int, minor) = whole.split_at(whole.len() - digits);
    let decimals = format!("{minor}{}", fraction.trim_end_matches('0'));
    let dot = if decimals.is_empty() { "" } else { "." };
    format!("{sign}{int}{dot}{decimals} {}", code.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::format;

    #[test]
    fn amounts_follow_the_decimals_of_their_currency() {
        assert_eq!(format(1500, "usd"), "15.00 USD");
        assert_eq!(format(5, "usd"), "0.05 USD");
        assert_eq!(format(5000, "jpy"), "5000 JPY");
        assert_eq!(format(1500, "kwd"), "1.500 KWD");
        assert_eq!(super::format_decimal("1234.50", "usd"), "12.345 USD");
    }
}
