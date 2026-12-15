#!/usr/bin/env bash
# Wave 18 Parity Integration Test: Article versions (#17015/#17076, migration 0012 / 20261208064609),
# Slack OAuth state (#17023), email inbox pre-save check (#16913), and 2026 Wrapped (#17075/#17077).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave18.XXXXXXXX)
chmod 700 "$work"
app_pid=
cleanup() {
  rc=$?
  if [[ $rc -ne 0 && -f "$work/pulsar.log" ]]; then
    echo "=== pulsar.log ===" >&2
    tail -n 80 "$work/pulsar.log" >&2 || true
  fi
  if [[ -n "$app_pid" ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; fi
  pg_ctl -D "$work/db" -m fast stop >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

initdb -D "$work/db" -U fixture -A trust --locale=C --encoding=UTF8 >/dev/null
pg_ctl -D "$work/db" -l "$work/postgres.log" -o "-h '' -k $work -c timezone=UTC" start >/dev/null
for f in migrations/0001_schema.sql migrations/0002_pulsar_indexes.sql migrations/0003_pulsar_widget_token_floor.sql migrations/0004_pulsar_draft_messages.sql migrations/0005_pulsar_events.sql migrations/0006_data_exports.sql migrations/0007_parity_extras.sql migrations/0008_chatwoot_4_20.sql migrations/0009_chatwoot_4_20_3.sql migrations/0010_chatwoot_exports_shopify.sql migrations/0011_canned_response_visibility.sql migrations/0012_article_versions.sql migrations/0012_article_versions.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"
mkdir -p "$STORAGE_DIR"

cargo build --offline --locked --quiet
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave18 Org' >/dev/null

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO portals (id, account_id, name, slug, config, created_at, updated_at)
VALUES (10, 1, 'Help', 'help', '{"allowed_locales":["en"],"default_locale":"en"}', now(), now());
INSERT INTO channel_email (id, account_id, email, forward_to_email, imap_enabled, smtp_enabled, smtp_address, smtp_port, created_at, updated_at)
VALUES (10, 1, 'support@example.com', 'fwd@example.com', false, false, '127.0.0.1', 587, now(), now());
INSERT INTO inboxes (id, channel_id, account_id, name, channel_type, created_at, updated_at)
VALUES (10, 10, 1, 'Original Mail', 'Channel::Email', now(), now());
SELECT setval('portals_id_seq', 20);
SELECT setval('channel_email_id_seq', 20);
SELECT setval('inboxes_id_seq', 20);
SQL

port=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
export BIND="127.0.0.1:$port"
export FRONTEND_URL="http://127.0.0.1:$port"
export SLACK_CLIENT_ID="test-slack-client"
export SLACK_CLIENT_SECRET="test-slack-secret"
target/debug/pulsar >"$work/pulsar.log" 2>&1 &
app_pid=$!

for _ in $(seq 1 60); do
  if curl -sf "http://127.0.0.1:$port/api" >/dev/null 2>&1; then break; fi
  sleep 0.25
done

python3 - "$port" "$DATABASE_URL" <<'PY'
import json, subprocess, sys, urllib.error, urllib.parse, urllib.request

PORT, db_url = sys.argv[1], sys.argv[2]
BASE = f"http://127.0.0.1:{PORT}"

def sign_in(email, password):
    req = urllib.request.Request(
        f"{BASE}/auth/sign_in",
        data=json.dumps({"email": email, "password": password}).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req) as resp:
        return {
            "access-token": resp.headers["access-token"],
            "client": resp.headers["client"],
            "uid": resp.headers["uid"],
        }

def req(path, method="GET", body=None, hdrs=None, expect=200):
    h = {"Content-Type": "application/json"}
    if hdrs:
        h.update(hdrs)
    r = urllib.request.Request(f"{BASE}{path}", data=(json.dumps(body).encode() if body is not None else None), headers=h, method=method)
    try:
        with urllib.request.urlopen(r) as resp:
            raw = resp.read().decode()
            return (json.loads(raw) if raw else {}), resp.status
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        assert e.code == expect, f"{method} {path} -> HTTP {e.code} (expected {expect}): {raw}"
        return (json.loads(raw) if raw else {}), e.code

ADMIN = sign_in("admin@example.com", "Password123!")

# 1. Migration check
mig = subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT version FROM schema_migrations WHERE version='20261208064609';"], text=True).strip()
assert mig == "20261208064609", f"missing schema migration: {mig}"

# 2. Article version history (#17015 / #17076)
created, _ = req("/api/v1/accounts/1/portals/help/articles", "POST", {
    "article": {"title": "Return Policy", "slug": "return-policy", "content": "Returns within 30 days", "status": 1, "locale": "en", "author_id": 1}
}, ADMIN, expect=200)
art_id = created["payload"]["id"]

req(f"/api/v1/accounts/1/portals/help/articles/{art_id}", "PATCH", {
    "article": {"title": "Return Policy v2", "content": "Returns within 14 days"}
}, ADMIN, expect=200)

# Disabled feature flag returns 403, even though versions were recorded
req(f"/api/v1/accounts/1/portals/help/articles/{art_id}/versions", "GET", None, ADMIN, expect=403)

# Enable article_version_history bit in feature_flags_ext_1
ext_bit = int(subprocess.check_output(["python3", "-c", "import json; fs=json.load(open('features.json')); ext=[f['name'] for f in fs if f['column']=='feature_flags_ext_1']; print(1<<ext.index('article_version_history'))"], text=True).strip())
subprocess.run(["psql", db_url, "-v", "ON_ERROR_STOP=1", "-q", "-c", f"UPDATE accounts SET feature_flags_ext_1 = COALESCE(feature_flags_ext_1, 0) | {ext_bit} WHERE id = 1;"], check=True)

versions, _ = req(f"/api/v1/accounts/1/portals/help/articles/{art_id}/versions", "GET", None, ADMIN, expect=200)
assert len(versions["payload"]) == 2, f"expected 2 versions, got {versions}"
older_id = versions["payload"][1]["id"]
older_detail, _ = req(f"/api/v1/accounts/1/portals/help/articles/{art_id}/versions/{older_id}", "GET", None, ADMIN, expect=200)
assert older_detail["payload"]["content"] == "Returns within 30 days"

# Restore older version on published article writes draft_title/draft_content without touching live title/content
restored, _ = req(f"/api/v1/accounts/1/portals/help/articles/{art_id}/versions/{older_id}/restore", "POST", {}, ADMIN, expect=200)
assert restored["payload"]["title"] == "Return Policy v2"
assert restored["payload"]["draft_title"] == "Return Policy"
assert restored["payload"]["draft_content"] == "Returns within 30 days"

# 3. Slack OAuth state (#17023)
slack_app, _ = req("/api/v1/accounts/1/integrations/apps/slack", "GET", None, ADMIN, expect=200)
assert slack_app["action"] is None, f"expected action=None, got {slack_app['action']}"
req("/api/v1/accounts/1/integrations/slack", "POST", {"code": "abc", "state": "invalid"}, ADMIN, expect=422)
auth_res, _ = req("/api/v1/accounts/1/integrations/slack/auth", "POST", {}, ADMIN, expect=200)
qs = urllib.parse.parse_qs(urllib.parse.urlparse(auth_res["url"]).query)
state = qs["state"][0]
assert len(state) == 64, f"expected 64-hex state, got {state}"

# 4. Email inbox pre-save validation (#16913)
unused_port = int(subprocess.check_output(["python3", "-c", "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()"], text=True).strip())
req("/api/v1/accounts/1/inboxes/10", "PATCH", {
    "inbox": {"name": "Should Not Save"},
    "channel": {
        "email": "support@example.com",
        "smtp_enabled": True,
        "smtp_address": "127.0.0.1",
        "smtp_port": unused_port,
        "smtp_enable_ssl_tls": False,
        "smtp_enable_starttls_auto": False,
    },
}, ADMIN, expect=422)
saved_name = subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT name FROM inboxes WHERE id = 10;"], text=True).strip()
assert saved_name == "Original Mail", f"inbox name mutated on failed check: {saved_name}"

# 5. Year in Review / 2026 Wrapped (#17075 / #17077)
wrapped, _ = req("/api/v2/accounts/1/year_in_review?year=2026", "GET", None, ADMIN, expect=200)
for key in ("year", "total_conversations", "replies_sent", "private_notes_sent", "resolved_conversations", "busiest_day", "busiest_hour", "avg_first_response_seconds", "csat"):
    assert key in wrapped, f"missing 2026 Wrapped key {key}: {wrapped}"
assert wrapped["year"] == 2026
req("/api/v2/accounts/1/year_in_review/build", "POST", {"year": 2026}, ADMIN, expect=202)

print("PASS: Wave 18 article versions, Slack OAuth state, email check, and 2026 Wrapped assertions succeeded")
PY
