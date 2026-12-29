//! Expiring key/value state in Postgres, standing in for the Redis keys Chatwoot's Captain Stripe code uses.
//! Every operation is one statement, so `set_nx`, `take` and `delete_if_equals` stay atomic across requests.

pub(crate) const MINUTE: i64 = 60;
pub(crate) const HOUR: i64 = 60 * MINUTE;

pub(crate) async fn set(
    db: &crate::tenant::Db,
    key: &str,
    value: &str,
    ttl: i64,
) -> sqlx::Result<()> {
    purge(db).await?;
    sqlx::query(
        "INSERT INTO pulsar_captain_state (key, value, expires_at) VALUES ($1, $2, now() + make_interval(secs => $3))
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = EXCLUDED.expires_at",
    )
    .bind(key)
    .bind(value)
    .bind(ttl as f64)
    .execute(db)
    .await?;
    Ok(())
}

/// Sets the key only when it is absent or expired. True when this call set it.
pub(crate) async fn set_nx(
    db: &crate::tenant::Db,
    key: &str,
    value: &str,
    ttl: i64,
) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "INSERT INTO pulsar_captain_state AS s (key, value, expires_at) VALUES ($1, $2, now() + make_interval(secs => $3))
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, expires_at = EXCLUDED.expires_at
         WHERE s.expires_at <= now()",
    )
    .bind(key)
    .bind(value)
    .bind(ttl as f64)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub(crate) async fn get(db: &crate::tenant::Db, key: &str) -> sqlx::Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT value FROM pulsar_captain_state WHERE key = $1 AND expires_at > now()",
    )
    .bind(key)
    .fetch_optional(db)
    .await
}

pub(crate) async fn delete(db: &crate::tenant::Db, key: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM pulsar_captain_state WHERE key = $1")
        .bind(key)
        .execute(db)
        .await?;
    Ok(())
}

/// True when this call removed exactly this value.
pub(crate) async fn delete_if_equals(
    db: &crate::tenant::Db,
    key: &str,
    value: &str,
) -> sqlx::Result<bool> {
    let done = sqlx::query(
        "DELETE FROM pulsar_captain_state WHERE key = $1 AND value = $2 AND expires_at > now()",
    )
    .bind(key)
    .bind(value)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// Counter with a fixed window starting at its first increment.
pub(crate) async fn increment(db: &crate::tenant::Db, key: &str, ttl: i64) -> sqlx::Result<i64> {
    let value: String = sqlx::query_scalar(
        "INSERT INTO pulsar_captain_state AS s (key, value, expires_at) VALUES ($1, '1', now() + make_interval(secs => $2))
         ON CONFLICT (key) DO UPDATE SET
           value = CASE WHEN s.expires_at <= now() THEN '1' ELSE (s.value::bigint + 1)::text END,
           expires_at = CASE WHEN s.expires_at <= now() THEN EXCLUDED.expires_at ELSE s.expires_at END
         RETURNING value",
    )
    .bind(key)
    .bind(ttl as f64)
    .fetch_one(db)
    .await?;
    Ok(value.parse().unwrap_or(i64::MAX))
}

async fn purge(db: &crate::tenant::Db) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM pulsar_captain_state WHERE expires_at <= now()")
        .execute(db)
        .await?;
    Ok(())
}
