#!/usr/bin/env bash
# Wave 15 Parity Integration Test: Chatwoot post-4.20.3 upstream sync (ca93631bf9..829c3ab282)
# Covers:
# - #16976 Preloaded meta.participant_ids across conversation list, show, and contact conversations
# - #16982 Skip Google Translate language detection when Captain auto-translate is active
# - #16902 Advisory lock serializing concurrent inbox creation against account limits.inboxes
# - #16820 / #16889 / #16890 Auth & MFA throttles: remote_ip proxy parsing, query>body precedence,
#          shared non-string email key, and per-user MFA throttling across rotating IPs
# - #16886 Signed webhook handlers read raw request body instead of conflicting query params
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave15.XXXXXXXX)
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
for f in migrations/0001_schema.sql migrations/0002_pulsar_indexes.sql migrations/0003_pulsar_widget_token_floor.sql migrations/0004_pulsar_draft_messages.sql migrations/0005_pulsar_events.sql migrations/0006_data_exports.sql migrations/0007_parity_extras.sql migrations/0008_chatwoot_4_20.sql migrations/0009_chatwoot_4_20_3.sql migrations/0010_chatwoot_exports_shopify.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"
mkdir -p "$STORAGE_DIR"

cargo build --offline --locked --quiet
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave15 Org' >/dev/null

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
UPDATE accounts
   SET settings = '{"auto_translate":true,"translation_provider":"captain"}'::jsonb,
       limits = '{"inboxes": 2}'::jsonb
 WHERE id = 1;

INSERT INTO users (id, provider, uid, encrypted_password, name, email, confirmed_at, pubsub_token, created_at, updated_at, tokens, otp_secret, otp_required_for_login)
VALUES
  (20, 'email', 'participant@example.com', (SELECT encrypted_password FROM users WHERE id = 1), 'Participating Agent', 'participant@example.com', now(), 'ps-20', now(), now(), '{}', NULL, false),
  (21, 'email', 'mfa@example.com', (SELECT encrypted_password FROM users WHERE id = 1), 'MFA User', 'mfa@example.com', now(), 'ps-21', now(), now(), '{}', 'JBSWY3DPEHPK3PXP', true);
SELECT setval('users_id_seq', 30);

INSERT INTO account_users (account_id, user_id, role, created_at, updated_at) VALUES
  (1, 20, 0, now(), now()),
  (1, 21, 0, now(), now());

INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at)
VALUES ('User', 1, 'wave15-admin-1', now(), now());

INSERT INTO inbox_members (inbox_id, user_id, created_at, updated_at)
VALUES (1, 20, now(), now());

INSERT INTO contacts (id, account_id, name, email, created_at, updated_at)
VALUES (100, 1, 'Priya', 'priya@example.com', now(), now());
SELECT setval('contacts_id_seq', 200);

INSERT INTO contact_inboxes (id, contact_id, inbox_id, source_id, created_at, updated_at)
VALUES (100, 100, 1, 'src-100', now(), now());
SELECT setval('contact_inboxes_id_seq', 200);

INSERT INTO conversations (id, account_id, inbox_id, status, assignee_id, display_id, contact_id, contact_inbox_id, uuid, last_activity_at, created_at, updated_at)
VALUES (501, 1, 1, 0, 1, 501, 100, 100, gen_random_uuid(), now(), now(), now());
SELECT setval('conversations_id_seq', 600);

INSERT INTO messages (id, content, account_id, inbox_id, conversation_id, message_type, sender_type, sender_id, created_at, updated_at)
VALUES (701, 'enable tiktok', 1, 1, 501, 0, 'Contact', 100, now(), now());
SELECT setval('messages_id_seq', 800);

INSERT INTO conversation_participants (account_id, conversation_id, user_id, created_at, updated_at)
VALUES (1, 501, 20, now(), now());

INSERT INTO installation_configs (name, serialized_value, locked, created_at, updated_at)
VALUES ('SLACK_SIGNING_SECRET', '{"value":"wave15-slack-secret"}'::json, true, now(), now())
ON CONFLICT DO NOTHING;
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
import concurrent.futures, hashlib, hmac, json, subprocess, sys, time, urllib.error, urllib.request

port = sys.argv[1]
db_url = sys.argv[2]
BASE = f"http://127.0.0.1:{port}"
ADMIN = {"api_access_token": "wave15-admin-1"}

def req(path, method="GET", body=None, headers=None, expect=None, raw_bytes=None):
    hdrs = dict(headers or {})
    data = raw_bytes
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

# 1. #16976 meta.participant_ids across list, show, and contact conversations
convs, _, _ = req("/api/v1/accounts/1/conversations?status=open&assignee_type=all", headers=ADMIN, expect=200)
c1 = next((c for c in convs["data"]["payload"] if c["id"] == 1), None)
assert c1 is not None and c1["meta"]["participant_ids"] == [20], f"bad list participant_ids: {c1}"

show_1, _, _ = req("/api/v1/accounts/1/conversations/1", headers=ADMIN, expect=200)
assert show_1["meta"]["participant_ids"] == [20], f"bad show participant_ids: {show_1}"

contact_convs, _, _ = req("/api/v1/accounts/1/contacts/100/conversations", headers=ADMIN, expect=200)
assert contact_convs["payload"][0]["meta"]["participant_ids"] == [20], f"bad contact conv participant_ids: {contact_convs}"

# 2. #16982 Skip Google detection when Captain auto-translate is active
tr_skip, _, _ = req(
    "/api/v1/accounts/1/conversations/1/messages/auto_translate",
    method="POST",
    headers=ADMIN,
    body={"message_ids": [701], "target_language": "en", "detect_language": True},
    expect=202,
)
assert tr_skip.get("skipped") is True, f"expected Captain auto-translate skip: {tr_skip}"

subprocess.run(
    ["psql", db_url, "-v", "ON_ERROR_STOP=1", "-q", "-c", "UPDATE conversations SET additional_attributes = '{\"auto_translate_disabled\":true}'::jsonb WHERE id = 501;"],
    check=True,
)
tr_unskipped, status_unskipped, _ = req(
    "/api/v1/accounts/1/conversations/1/messages/auto_translate",
    method="POST",
    headers=ADMIN,
    body={"message_ids": [701], "target_language": "en", "detect_language": True},
    expect=422,
)
assert "not configured" in str(tr_unskipped), f"expected Google fallback when disabled: {status_unskipped} {tr_unskipped}"

# 3. #16902 Serialize concurrent inbox creation under limits.inboxes = 2
def create_inbox(idx):
    return req(
        "/api/v1/accounts/1/inboxes",
        method="POST",
        headers=ADMIN,
        body={"name": f"Race Inbox {idx}", "channel": {"type": "api"}},
    )

with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
    results = list(pool.map(create_inbox, range(6)))
statuses = sorted(r[1] for r in results)
assert statuses.count(200) == 1 and statuses.count(422) == 5, f"inbox race check failed: {statuses} {results}"
inbox_count = int(subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT COUNT(*) FROM inboxes WHERE account_id = 1;"], text=True).strip())
assert inbox_count == 2, f"expected 2 inboxes after lock, got {inbox_count}"

# 4. #16886 Signed webhook reads raw body instead of conflicting query params
slack_body = json.dumps({"type": "url_verification", "challenge": "real-body-challenge"}).encode()
ts = str(int(time.time()))
sig_base = f"v0:{ts}:".encode() + slack_body
slack_sig = "v0=" + hmac.new(b"wave15-slack-secret", sig_base, hashlib.sha256).hexdigest()
slack_res, _, _ = req(
    "/api/v1/integrations/webhooks?type=url_verification&challenge=spoofed-query",
    method="POST",
    headers={"Content-Type": "application/json", "X-Slack-Request-Timestamp": ts, "X-Slack-Signature": slack_sig},
    raw_bytes=slack_body,
    expect=200,
)
assert slack_res.get("challenge") == "real-body-challenge", f"slack used query over signed body: {slack_res}"

# 5. #16890 / #16889 / #16820 Auth throttles: non-string email key, query>body, remote_ip proxy hop, per-user MFA throttle
for i in range(10):
    _, st_code, _ = req(
        "/auth/sign_in",
        method="POST",
        headers={"X-Forwarded-For": f"10.10.0.{i + 1}, 203.0.113.10"},
        body={"email": ["not", "a", "string"], "password": "x"},
    )
    assert st_code == 401, f"expected 401 on non-string email attempt {i}, got {st_code}"

req(
    "/auth/sign_in",
    method="POST",
    headers={"X-Forwarded-For": "10.10.0.99, 203.0.113.10"},
    body={"email": {"nested": "still-non-string"}, "password": "x"},
    expect=429,
)

# Spoofed leftmost X-Forwarded-For cannot bypass per-IP login throttle for shared rightmost IP 203.0.113.77
for i in range(20):
    _, st_code, _ = req(
        f"/auth/sign_in?email=qonly-{i}@example.com",
        method="POST",
        headers={"X-Forwarded-For": f"198.51.100.{i + 1}, 203.0.113.77"},
        body={"email": "admin@example.com", "password": "wrong"},
    )
    assert st_code == 401, f"expected 401 before IP cap at {i}, got {st_code}"

req(
    "/auth/sign_in?email=qonly-cap@example.com",
    method="POST",
    headers={"X-Forwarded-For": "198.51.100.250, 203.0.113.77"},
    body={"email": "admin@example.com", "password": "wrong"},
    expect=429,
)

# MFA per-user throttle: rotate external IP on every attempt; 11th attempt must hit 429 on mfa_login:user:21
mfa_step1, _, _ = req(
    "/auth/sign_in",
    method="POST",
    headers={"X-Forwarded-For": "203.0.113.88"},
    body={"email": "mfa@example.com", "password": "Password123!"},
    expect=206,
)
mfa_tok = mfa_step1["mfa_token"]
for i in range(10):
    req(
        "/auth/sign_in",
        method="POST",
        headers={"X-Forwarded-For": f"198.51.101.{i + 1}"},
        body={"mfa_token": mfa_tok, "otp_code": "000000"},
        expect=422,
    )
req(
    "/auth/sign_in",
    method="POST",
    headers={"X-Forwarded-For": "198.51.101.200"},
    body={"mfa_token": mfa_tok, "otp_code": "000000"},
    expect=429,
)

print("PASS: Wave 15 security & unverified parity integration assertions succeeded")
PY
