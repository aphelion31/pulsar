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
- What is left in the baseline (118 statements) falls in four groups:
  - help center articles and categories, scoped through `portal_id` (the portal lookup ties it to the account);
  - channel webhooks and inbound email (Twilio, Telegram, LINE, email), scoped through `inbox_id`, which the
    verified channel supplies;
  - system jobs that work across accounts by design (`scheduler.rs`, the event outbox, `platform.rs`);
  - reads and workers that receive an id an account-scoped handler already resolved (`data_imports.rs`,
    `dyte.rs`, `shopify.rs`, child deletes when a conversation is destroyed, label helpers).
- The baseline is debt: statements that are safe only because a previous query scoped the id. The help center
  queries are scoped through `portal_id`, which the portal lookup ties to the account.
- The probe covers routes whose id source it can create through the API. It prints how many routes had none.
- Row-level security is not enabled. With PgBouncer in transaction mode it would need `SET LOCAL app.account_id`
  inside a transaction opened per request, which means replacing `&st.db` in the handlers with a tenant-scoped
  transaction. A session-level `SET` is unsafe there.
