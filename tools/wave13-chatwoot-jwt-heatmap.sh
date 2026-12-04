#!/usr/bin/env bash
# Wave 13 Parity Integration Test: Chatwoot post-4.20.3 upstream sync (12923dfe7b..c9204f1e84)
# Covers:
# - #16953 Hourly conversations_count + resolutions_count with timezone_offset=5.5 & half-open drilldown
# - #16779 ContactIdentity JWT signing keys remain isolated behind HMAC default in widget set_user
# - #16956 Captain document API exposes error_code from metadata alongside sync_status
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave13.XXXXXXXX)
chmod 700 "$work"
app_pid=
cleanup() {
  rc=$?
  if [[ $rc -ne 0 && -f "$work/pulsar.log" ]]; then
    echo "=== pulsar.log ===" >&2
    tail -n 60 "$work/pulsar.log" >&2 || true
  fi
  if [[ -n "$app_pid" ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; fi
  pg_ctl -D "$work/db" -m fast stop >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

initdb -D "$work/db" -U fixture -A trust --locale=C --encoding=UTF8 >/dev/null
pg_ctl -D "$work/db" -l "$work/postgres.log" -o "-h '' -k $work -c timezone=UTC" start >/dev/null
for f in migrations/0001_schema.sql migrations/0002_pulsar_indexes.sql migrations/0003_pulsar_widget_token_floor.sql migrations/0004_pulsar_draft_messages.sql migrations/0005_pulsar_events.sql migrations/0006_data_exports.sql migrations/0007_parity_extras.sql migrations/0008_chatwoot_4_20.sql migrations/0009_chatwoot_4_20_3.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"

cargo build --offline --locked --quiet
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave13 Org' >/dev/null

# Ensure admin access token + two inboxes (API + WebWidget), contacts, conversations,
# hourly reporting events, a signing key, and a failed Captain document.
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at)
VALUES ('User', 1, 'wave13-admin-1', now(), now())
ON CONFLICT DO NOTHING;

INSERT INTO channel_api (id, account_id, hmac_token, hmac_mandatory, created_at, updated_at) VALUES
  (100, 1, 'api-hmac-secret', false, now(), now()),
  (101, 1, 'api-hmac-secret-2', false, now(), now());
INSERT INTO channel_web_widgets (id, account_id, website_url, website_token, widget_color, welcome_title, hmac_token, hmac_mandatory, created_at, updated_at)
VALUES (102, 1, 'https://example.com', 'wave13-widget-tok', '#1f93ff', 'Hi', 'widget-hmac-secret', false, now(), now());

INSERT INTO inboxes (id, channel_id, account_id, name, channel_type, created_at, updated_at) VALUES
  (100, 100, 1, 'Traffic Inbox 1', 'Channel::Api', now(), now()),
  (101, 101, 1, 'Traffic Inbox 2', 'Channel::Api', now(), now()),
  (102, 102, 1, 'Widget Inbox', 'Channel::WebWidget', now(), now());
SELECT setval('inboxes_id_seq', 200);

INSERT INTO contacts (id, account_id, name, email, created_at, updated_at)
VALUES (100, 1, 'Priya', 'priya@example.com', now(), now());
SELECT setval('contacts_id_seq', 200);

INSERT INTO contact_inboxes (id, contact_id, inbox_id, source_id, created_at, updated_at) VALUES
  (100, 100, 100, 'src-100', now(), now()),
  (101, 100, 101, 'src-101', now(), now());
SELECT setval('contact_inboxes_id_seq', 200);

-- bucket_start = 2026-05-20 04:30:00 UTC (unix 1779251400), +05:30 => 10:00 IST
INSERT INTO conversations (id, account_id, inbox_id, status, assignee_id, display_id, contact_id, contact_inbox_id, uuid, last_activity_at, created_at, updated_at) VALUES
  (501, 1, 100, 0, 1, 501, 100, 100, gen_random_uuid(), '2026-05-20 04:30:00', '2026-05-20 04:30:00', '2026-05-20 04:30:00'),
  (502, 1, 100, 0, 1, 502, 100, 100, gen_random_uuid(), '2026-05-20 05:30:00', '2026-05-20 05:30:00', '2026-05-20 05:30:00'),
  (503, 1, 101, 0, 1, 503, 100, 101, gen_random_uuid(), '2026-05-20 04:30:00', '2026-05-20 04:30:00', '2026-05-20 04:30:00'),
  -- Created 1 day earlier, resolved during bucket_start in inbox 100
  (504, 1, 100, 1, 1, 504, 100, 100, gen_random_uuid(), '2026-05-20 04:30:00', '2026-05-19 04:30:00', '2026-05-20 04:30:00');
SELECT setval('conversations_id_seq', 600);

INSERT INTO reporting_events (id, name, value, account_id, inbox_id, user_id, conversation_id, created_at, updated_at) VALUES
  (601, 'conversation_resolved', 86400, 1, 100, 1, 504, '2026-05-20 04:30:00', '2026-05-20 04:30:00'),
  (602, 'conversation_resolved', 100,   1, 100, 1, 502, '2026-05-20 05:30:00', '2026-05-20 05:30:00'),
  (603, 'conversation_resolved', 100,   1, 101, 1, 503, '2026-05-20 04:30:00', '2026-05-20 04:30:00');
SELECT setval('reporting_events_id_seq', 700);

INSERT INTO contact_identity_signing_keys (id, account_id, inbox_id, secret, created_at, updated_at)
VALUES (1, 1, 102, 'wave13-plain-signing-secret', now(), now());
SELECT setval('contact_identity_signing_keys_id_seq', 10);

INSERT INTO captain_assistants (id, account_id, name, config, created_at, updated_at)
VALUES (10, 1, 'Wave13 Assistant', '{}'::jsonb, now(), now());
SELECT setval('captain_assistants_id_seq', 20);

INSERT INTO captain_documents (id, account_id, assistant_id, name, external_link, status, sync_status, metadata, created_at, updated_at)
VALUES (10, 1, 10, 'Missing Page', 'https://example.com/missing', 1, 2, '{"error_code":"not_found"}'::jsonb, now(), now());
SELECT setval('captain_documents_id_seq', 20);
SQL

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
export BIND="127.0.0.1:$port"
export FRONTEND_URL="http://127.0.0.1:$port"
target/debug/pulsar >"$work/pulsar.log" 2>&1 &
app_pid=$!

for _ in $(seq 1 40); do
  if curl -fsS "http://$BIND/api" >/dev/null 2>&1; then break; fi
  sleep 0.25
done

python3 - "$port" "$DATABASE_URL" <<'PY'
import base64, hashlib, hmac, json, subprocess, sys, urllib.error, urllib.parse, urllib.request

port = sys.argv[1]
db_url = sys.argv[2]
BASE = f"http://127.0.0.1:{port}"
ADMIN = {"api_access_token": "wave13-admin-1"}

def req(path, method="GET", body=None, headers=None, expect=None):
    hdrs = dict(headers or {})
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        hdrs.setdefault("Content-Type", "application/json")
    r = urllib.request.Request(BASE + path, data=data, method=method, headers=hdrs)
    try:
        with urllib.request.urlopen(r, timeout=15) as resp:
            raw = resp.read().decode()
            parsed = json.loads(raw) if raw.lstrip().startswith(("{", "[")) else raw
            if expect is not None:
                assert resp.status == expect, f"{method} {path}: expected {expect}, got {resp.status}: {raw}"
            return parsed, resp.status, dict(resp.headers)
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        parsed = json.loads(raw) if raw.lstrip().startswith(("{", "[")) else raw
        if expect is not None:
            assert e.code == expect, f"{method} {path}: expected {expect}, got {e.code}: {raw}"
        return parsed, e.code, dict(e.headers)

def b64u(obj):
    raw = json.dumps(obj, separators=(",", ":")).encode()
    return base64.urlsafe_b64encode(raw).rstrip(b"=").decode()

def sign_jwt(claims, secret):
    signing_input = f"{b64u({'alg': 'HS256', 'typ': 'JWT'})}.{b64u(claims)}"
    sig = base64.urlsafe_b64encode(hmac.new(secret.encode(), signing_input.encode(), hashlib.sha256).digest()).rstrip(b"=").decode()
    return f"{signing_input}.{sig}"

# 1. #16953 Hourly conversations_count + timezone_offset=5.5 + half-open drilldown
bucket_start = 1779251400  # 2026-05-20 04:30:00 UTC
common_qs = {
    "type": "inbox",
    "id": "100",
    "group_by": "hour",
    "timezone_offset": "5.5",
    "business_hours": "false",
    "since": str(bucket_start - 3600),
    "until": str(bucket_start + 7200),
}

conv_series, _, _ = req(
    f"/api/v2/accounts/1/reports?{urllib.parse.urlencode({**common_qs, 'metric': 'conversations_count'})}",
    headers=ADMIN,
    expect=200,
)
conv_bucket = next((p for p in conv_series if p["timestamp"] == bucket_start), None)
assert conv_bucket is not None and conv_bucket["value"] == 1, f"bad conv_bucket: {conv_series}"

conv_drill, _, _ = req(
    f"/api/v2/accounts/1/reports/drilldown?{urllib.parse.urlencode({**common_qs, 'metric': 'conversations_count', 'bucket_timestamp': str(bucket_start)})}",
    headers=ADMIN,
    expect=200,
)
assert conv_drill["meta"]["total_count"] == 1, f"expected total_count=1, got {conv_drill}"
assert [r["conversation"]["id"] for r in conv_drill["payload"]] == [501], f"unexpected drilldown convs: {conv_drill}"

# 2. #16953 Hourly resolutions_count on reporting_events includes earlier-created conversation & excludes +1h
res_series, _, _ = req(
    f"/api/v2/accounts/1/reports?{urllib.parse.urlencode({**common_qs, 'metric': 'resolutions_count'})}",
    headers=ADMIN,
    expect=200,
)
res_bucket = next((p for p in res_series if p["timestamp"] == bucket_start), None)
assert res_bucket is not None and res_bucket["value"] == 1, f"bad res_bucket: {res_series}"

res_drill, _, _ = req(
    f"/api/v2/accounts/1/reports/drilldown?{urllib.parse.urlencode({**common_qs, 'metric': 'resolutions_count', 'bucket_timestamp': str(bucket_start)})}",
    headers=ADMIN,
    expect=200,
)
assert res_drill["meta"]["total_count"] == 1, f"expected resolution total_count=1, got {res_drill}"
assert [r["conversation"]["id"] for r in res_drill["payload"]] == [504], f"unexpected resolution drilldown: {res_drill}"

# 3. #16779 Widget set_user keeps JWT strategy isolated until callers opt in
cfg, _, _ = req("/api/v1/widget/config?website_token=wave13-widget-tok", method="POST", expect=200)
visitor_token = cfg["website_channel_config"]["auth_token"]
widget_headers = {"X-Auth-Token": visitor_token}
identity_jwt = sign_jwt({"identifier": "jwt-user-1", "name": "Priya"}, "wave13-plain-signing-secret")

resp_opt, _, _ = req(
    "/api/v1/widget/contact/set_user?website_token=wave13-widget-tok",
    method="PATCH",
    headers=widget_headers,
    body={"identity_token": identity_jwt},
    expect=200,
)
ci_hmac = subprocess.check_output(
    ["psql", db_url, "-t", "-A", "-c", f"SELECT hmac_verified || ':' || COALESCE(c.identifier, '') FROM contact_inboxes ci JOIN contacts c ON c.id = ci.contact_id WHERE ci.contact_id = {int(resp_opt['id'])};"],
    text=True,
).strip()
assert ci_hmac == "false:", f"expected unverified contact_inbox without identifier, got: {ci_hmac!r}"

subprocess.run(
    ["psql", db_url, "-v", "ON_ERROR_STOP=1", "-q", "-c", "UPDATE channel_web_widgets SET hmac_mandatory = true WHERE id = 102;"],
    check=True,
)
req(
    "/api/v1/widget/contact/set_user?website_token=wave13-widget-tok",
    method="PATCH",
    headers={"X-Auth-Token": resp_opt["widget_auth_token"]},
    body={"identity_token": identity_jwt},
    expect=401,
)

# 4. #16956 Captain document list + show expose error_code alongside sync_status
docs_list, _, _ = req("/api/v1/accounts/1/captain/documents", headers=ADMIN, expect=200)
doc_item = next((d for d in docs_list["payload"] if d["id"] == 10), None)
assert doc_item is not None and doc_item["sync_status"] == "failed" and doc_item["error_code"] == "not_found", f"bad list doc: {doc_item}"

doc_show, _, _ = req("/api/v1/accounts/1/captain/documents/10", headers=ADMIN, expect=200)
assert doc_show["sync_status"] == "failed" and doc_show["error_code"] == "not_found", f"bad show doc: {doc_show}"

print("PASS: Wave 13 upstream sync integration assertions succeeded")
PY
