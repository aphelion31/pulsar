# Tenant isolation

Isolation between accounts lives in the handlers: every account-scoped handler calls `require_account` and
filters each query by `account_id` (see AGENTS.md). Three checks keep that from regressing.

| Check | What it catches | Run |
| ----- | --------------- | --- |
| `cargo test --test tenant_scope` | SQL literals that touch a table with `account_id` and never mention it. Reviewed exceptions live in `tests/tenant_scope_baseline.txt` | no server needed |
| `tools/tenant-isolation.sh` | Targeted cases: `contact_inboxes`, `labels` and `team_id` on create, with positive controls for the owning account | server + psql |
| `tools/tenant-probe.py` | Reads the route table from `src/`, creates data in account A, then calls every id route as account B. Fails on any 2xx with A's data or if a checksum of A's tables changes | server + psql |

## Adding a query

Add `AND account_id = $n`. If the table has no `account_id` (for example `contact_inboxes`), join to a table that
does, or check ownership first (`ensure_contact_in_account` in `src/contacts.rs`). Only add to the baseline when
every id reaching the statement comes from an earlier account-scoped lookup, and say so in the commit.

## Known limits

- The guard test only reads string literals. SQL assembled with `format!` is checked per literal fragment.
- What is left in the baseline falls in four groups:
  - help center articles and categories, scoped through `portal_id` (the portal lookup ties it to the account);
  - channel webhooks and inbound email (Twilio, Telegram, LINE, email), scoped through `inbox_id`, which the
    verified channel supplies;
  - system jobs that work across accounts by design (`scheduler.rs`, the event outbox, `platform.rs`);
  - reads and workers that receive an id an account-scoped handler already resolved (`data_imports.rs`,
    `dyte.rs`, `shopify.rs`, child deletes when a conversation is destroyed, label helpers).
- The baseline is debt: statements that are safe only because a previous query scoped the id. The help center
  queries are scoped through `portal_id`, which the portal lookup ties to the account.
- The probe covers routes whose id source it can create through the API. It prints how many routes had none.

## Row-level security (opt-in)

The optional migration `migrations/optional/tenant_rls.sql` adds a policy `pulsar_tenant` to every public table with an `account_id` column
(`ENABLE` + `FORCE ROW LEVEL SECURITY`), plus rules for `contact_inboxes`, `taggings` and cross-references on
`conversations`. The policies read `app.account_id`, which `tenant::Db` sets with `set_config(..., true)`
(transaction-local, safe behind PgBouncer in transaction mode) for requests under `/api/v{1,2}/accounts/{id}`.

- Enable with `TENANT_RLS=1`. Default is off. When on, each scoped statement runs in its own transaction, so it
  costs about 3 to 4 round trips instead of 1.
- The database role must not be a superuser or have `BYPASSRLS`, or the policies are ignored.
- Run the numbered migrations, then `migrations/optional/tenant_rls.sql`, as the role that owns the tables. Then run Pulsar as a separate
  least-privilege role with `SELECT, INSERT, UPDATE, DELETE` on the tables `USAGE` on the
  sequences and `USAGE, CREATE` on the schema (a trigger creates one conversation sequence per new account).
  On boot Pulsar re-applies the numbered migrations; Postgres only lets the owner run that DDL, so with a non-owner
  role those steps log a warning and are skipped. If the app role owns the tables instead, the
  policies still apply because the migration sets `FORCE ROW LEVEL SECURITY`.
- Without a scope (webhooks, widget, platform API, scheduler, `tokio::spawn`) the policies allow everything.
- A violation (SQLSTATE 42501) is returned as 404.
- Tables created later need `SELECT pulsar_apply_rls();`. Tables without `account_id` (such as `tags`) are not covered.
- Check with `DB=... BIN=... tools/tenant-rls.sh` (SQL level) and by running `tools/tenant-probe.py` against a
  server started with `TENANT_RLS=1`.
