//! Tenant scope for the database.
//!
//! Requests under `/api/v{1,2}/accounts/{id}` run inside a task-local account scope (see `scope_account`).
//! When `TENANT_RLS=1`, every statement a handler runs through `Db` while that scope is set executes inside its own
//! transaction that first runs `set_config('app.account_id', <id>, true)`. The row-level security policies from
//! `migrations/optional/tenant_rls.sql` read that setting, so a query that forgets its `account_id` filter still only sees (and can only
//! write) rows of the account in the URL.
//!
//! The setting is transaction-local, so it is safe behind PgBouncer in transaction mode. Code that runs without a
//! scope (webhooks, widget, platform API, background tasks, `tokio::spawn`) is not restricted: the policies allow
//! everything when the setting is absent.

use std::future::Future;

use futures::{StreamExt, TryStreamExt, future::BoxFuture, stream::BoxStream};
use sqlx::{
    Either, Execute, Executor, PgPool, Postgres, Transaction,
    postgres::{PgConnection, PgQueryResult, PgRow},
};

tokio::task_local! {
    static ACCOUNT: i64;
}

/// Runs `fut` with `account_id` as the tenant scope of every `Db` statement it awaits.
pub fn with_scope<F: Future>(account_id: i64, fut: F) -> impl Future<Output = F::Output> {
    ACCOUNT.scope(account_id, fut)
}

/// Account id from `/api/v1/accounts/{id}/...` or `/api/v2/accounts/{id}/...`.
pub fn account_from_path(path: &str) -> Option<i64> {
    let rest = path
        .strip_prefix("/api/v1/accounts/")
        .or_else(|| path.strip_prefix("/api/v2/accounts/"))?;
    rest.split('/')
        .next()?
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
}

pub async fn scope_account(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    match account_from_path(req.uri().path()) {
        Some(id) => with_scope(id, next.run(req)).await,
        None => next.run(req).await,
    }
}

#[derive(Clone, Debug)]
pub struct Db {
    pool: PgPool,
    enforce: bool,
}

impl Db {
    pub fn new(pool: PgPool, enforce: bool) -> Self {
        Self { pool, enforce }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub fn enforcing(&self) -> bool {
        self.enforce
    }

    fn scope(&self) -> Option<i64> {
        if self.enforce {
            ACCOUNT.try_with(|a| *a).ok()
        } else {
            None
        }
    }

    /// Starts a transaction that carries the current tenant scope, if any.
    pub async fn begin(&self) -> Result<Transaction<'static, Postgres>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        if let Some(account_id) = self.scope() {
            set_scope(&mut tx, account_id).await?;
        }
        Ok(tx)
    }

    pub async fn acquire(&self) -> Result<sqlx::pool::PoolConnection<Postgres>, sqlx::Error> {
        self.pool.acquire().await
    }
}

async fn set_scope(conn: &mut PgConnection, account_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config('app.account_id', $1, true)")
        .bind(account_id.to_string())
        .execute(conn)
        .await
        .map(|_| ())
}

impl<'c> Executor<'c> for &'c Db {
    type Database = Postgres;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxStream<'e, Result<Either<PgQueryResult, PgRow>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        let Some(account_id) = self.scope() else {
            return (&self.pool).fetch_many(query);
        };
        let pool = self.pool.clone();
        futures::stream::once(async move {
            let mut tx = pool.begin().await?;
            set_scope(&mut tx, account_id).await?;
            let items: Vec<Either<PgQueryResult, PgRow>> =
                (&mut *tx).fetch_many(query).try_collect().await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(items)
        })
        .map_ok(|items| futures::stream::iter(items.into_iter().map(Ok::<_, sqlx::Error>)))
        .try_flatten()
        .boxed()
    }

    fn fetch_optional<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxFuture<'e, Result<Option<PgRow>, sqlx::Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        let Some(account_id) = self.scope() else {
            return (&self.pool).fetch_optional(query);
        };
        let pool = self.pool.clone();
        Box::pin(async move {
            let mut tx = pool.begin().await?;
            set_scope(&mut tx, account_id).await?;
            let row = (&mut *tx).fetch_optional(query).await?;
            tx.commit().await?;
            Ok(row)
        })
    }

    fn prepare_with<'e, 'q: 'e>(
        self,
        sql: &'q str,
        parameters: &'e [<Postgres as sqlx::Database>::TypeInfo],
    ) -> BoxFuture<'e, Result<<Postgres as sqlx::Database>::Statement<'q>, sqlx::Error>>
    where
        'c: 'e,
    {
        (&self.pool).prepare_with(sql, parameters)
    }

    fn describe<'e, 'q: 'e>(
        self,
        sql: &'q str,
    ) -> BoxFuture<'e, Result<sqlx::Describe<Postgres>, sqlx::Error>>
    where
        'c: 'e,
    {
        (&self.pool).describe(sql)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_from_path_reads_v1_and_v2() {
        assert_eq!(account_from_path("/api/v1/accounts/7/contacts"), Some(7));
        assert_eq!(account_from_path("/api/v2/accounts/12/reports"), Some(12));
        assert_eq!(account_from_path("/api/v1/accounts/7"), Some(7));
    }

    #[test]
    fn account_from_path_ignores_other_routes() {
        assert_eq!(account_from_path("/platform/api/v1/accounts/7"), None);
        assert_eq!(account_from_path("/api/v1/accounts/abc/x"), None);
        assert_eq!(account_from_path("/api/v1/accounts/0/x"), None);
        assert_eq!(account_from_path("/api/v1/profile"), None);
        assert_eq!(account_from_path("/public/api/v1/inboxes/x"), None);
    }
}
