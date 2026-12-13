#!/usr/bin/env bash
# Row-level security, checked in SQL and independent of the handlers: a statement that runs with
# app.account_id = A must not see, change or reference rows of account B, and statements without the setting
# are unrestricted. Needs psql to $DB, the pulsar binary to seed, and a DB role that is neither superuser nor
# BYPASSRLS (superusers ignore RLS).
set -euo pipefail
DB=${DB:-${DATABASE_URL:-postgres://localhost/pulsar}}; BIN=${BIN:-target/debug/pulsar}
q() { psql -qtAX "$DB" -c "$1"; }
fail=0
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: got '$2', want '$3'"; fail=1; fi; }
if [ "$(q "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user")" = t ]; then
  echo "FAIL: the DB role is superuser or BYPASSRLS, so RLS is not applied to it"; exit 1
fi
R=$RANDOM$RANDOM; PW='Password123!'
DATABASE_URL=$DB "$BIN" seed "rls-a$R@example.com" "$PW" "Rls A $R" >/dev/null
DATABASE_URL=$DB "$BIN" seed "rls-b$R@example.com" "$PW" "Rls B $R" >/dev/null
acct() { q "SELECT au.account_id FROM account_users au JOIN users u ON u.id=au.user_id WHERE u.email='rls-$1$R@example.com'"; }
A=$(acct a); B=$(acct b)
CA=$(q "INSERT INTO contacts (account_id, name, created_at, updated_at) VALUES ($A, 'rls-a-$R', now(), now()) RETURNING id")
CB=$(q "INSERT INTO contacts (account_id, name, created_at, updated_at) VALUES ($B, 'rls-b-$R', now(), now()) RETURNING id")
TA=$(q "INSERT INTO teams (account_id, name, created_at, updated_at) VALUES ($A, 'rls-team-$R', now(), now()) RETURNING id")
IB=$(q "SELECT id FROM inboxes WHERE account_id=$B ORDER BY id LIMIT 1")
CIB=$(q "INSERT INTO contact_inboxes (contact_id, inbox_id, source_id, created_at, updated_at) VALUES ($CB, $IB, 'rls-src-$R', now(), now()) RETURNING id")
TAG=$(q "INSERT INTO tags (name) VALUES ('rls-tag-$R') RETURNING id")
q "INSERT INTO taggings (tag_id, taggable_type, taggable_id, context, created_at) VALUES ($TAG, 'Contact', $CB, 'labels', now())" >/dev/null

scoped() { psql -qtAX "$DB" -v ON_ERROR_STOP=1 -c "BEGIN" -c "SELECT set_config('app.account_id','$1',true)" -c "$2" 2>&1 | tail -1; }
scoped_try() { psql -qtAX "$DB" -c "BEGIN; SELECT set_config('app.account_id','$1',true); $2; ROLLBACK" 2>&1 | grep -Ev '^$|^[0-9]+$|^BEGIN|^ROLLBACK' | head -1 || true; }

check "unscoped sees both accounts' contacts" "$(q "SELECT count(*) FROM contacts WHERE id IN ($CA,$CB)")" 2
check "scoped to A sees A's contact" "$(scoped "$A" "SELECT count(*) FROM contacts WHERE id=$CA")" 1
check "scoped to A cannot see B's contact" "$(scoped "$A" "SELECT count(*) FROM contacts WHERE id=$CB")" 0
check "scoped to A cannot see B's inbox" "$(scoped "$A" "SELECT count(*) FROM inboxes WHERE account_id=$B")" 0
check "scoped to A cannot see B's contact_inboxes" "$(scoped "$A" "SELECT count(*) FROM contact_inboxes WHERE id=$CIB")" 0
check "scoped to A cannot see B's contact labels" "$(scoped "$A" "SELECT count(*) FROM taggings WHERE taggable_type='Contact' AND taggable_id=$CB")" 0
check "scoped to B sees its labels" "$(scoped "$B" "SELECT count(*) FROM taggings WHERE taggable_type='Contact' AND taggable_id=$CB")" 1
check "scoped UPDATE of B's contact from A touches nothing" "$(scoped "$A" "WITH u AS (UPDATE contacts SET name='x' WHERE id=$CB RETURNING 1) SELECT count(*) FROM u")" 0
check "scoped DELETE of B's contact from A touches nothing" "$(scoped "$A" "WITH d AS (DELETE FROM contacts WHERE id=$CB RETURNING 1) SELECT count(*) FROM d")" 0
out=$(scoped_try "$A" "INSERT INTO contacts (account_id, name, created_at, updated_at) VALUES ($B, 'x', now(), now())")
[[ $out == *"row-level security"* ]] && echo "PASS scoped INSERT into another account is rejected" || { echo "FAIL insert into other account: $out"; fail=1; }
IA=$(q "SELECT id FROM inboxes WHERE account_id=$A ORDER BY id LIMIT 1")
out=$(scoped_try "$B" "INSERT INTO conversations (account_id, inbox_id, status, contact_id, team_id, created_at, updated_at, last_activity_at) VALUES ($B, $IB, 0, $CB, $TA, now(), now(), now())")
[[ $out == *"row-level security"* ]] && echo "PASS conversation pointing at another account's team is rejected" || { echo "FAIL foreign team reference: $out"; fail=1; }
check "B's contact survived" "$(q "SELECT count(*) FROM contacts WHERE id=$CB AND name='rls-b-$R'")" 1
[ "$fail" = 0 ] && echo "TENANT RLS OK" || { echo "TENANT RLS FAILED"; exit 1; }
