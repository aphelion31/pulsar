#!/usr/bin/env bash
# Wave 17 Parity Integration Test: Personal canned responses (#16985, migration 0011 / 20261207084607)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave17.XXXXXXXX)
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
for f in migrations/0001_schema.sql migrations/0002_pulsar_indexes.sql migrations/0003_pulsar_widget_token_floor.sql migrations/0004_pulsar_draft_messages.sql migrations/0005_pulsar_events.sql migrations/0006_data_exports.sql migrations/0007_parity_extras.sql migrations/0008_chatwoot_4_20.sql migrations/0009_chatwoot_4_20_3.sql migrations/0010_chatwoot_exports_shopify.sql migrations/0011_canned_response_visibility.sql migrations/0011_canned_response_visibility.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"
mkdir -p "$STORAGE_DIR"

cargo build --offline --locked --quiet
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave17 Org' >/dev/null

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO users (id, provider, uid, encrypted_password, name, email, confirmed_at, pubsub_token, created_at, updated_at, tokens)
VALUES
  (20, 'email', 'agent-a@example.com', (SELECT encrypted_password FROM users WHERE id = 1), 'Agent A', 'agent-a@example.com', now(), 'ps-20', now(), now(), '{}'),
  (21, 'email', 'agent-b@example.com', (SELECT encrypted_password FROM users WHERE id = 1), 'Agent B', 'agent-b@example.com', now(), 'ps-21', now(), now(), '{}');
SELECT setval('users_id_seq', 30);

INSERT INTO account_users (account_id, user_id, role, created_at, updated_at) VALUES
  (1, 20, 0, now(), now()),
  (1, 21, 0, now(), now());

INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at) VALUES
  ('User', 1, 'wave17-admin', now(), now()),
  ('User', 20, 'wave17-agent-a', now(), now()),
  ('User', 21, 'wave17-agent-b', now(), now());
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
import json, subprocess, sys, urllib.error, urllib.request

port, db_url = sys.argv[1], sys.argv[2]
BASE = f"http://127.0.0.1:{port}"
ADMIN = {"api_access_token": "wave17-admin"}
AGENT_A = {"api_access_token": "wave17-agent-a"}
AGENT_B = {"api_access_token": "wave17-agent-b"}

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
            return parsed, resp.status
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        parsed = json.loads(raw) if raw.lstrip().startswith(("{", "[")) else raw
        if expect is not None:
            assert e.code == expect, f"{method} {path}: expected {expect}, got {e.code}: {raw}"
        return parsed, e.code

# 1. Agent A creates shared (default), personal, and invalid visibility
shared, _ = req("/api/v1/accounts/1/canned_responses", "POST", {"short_code": "greet-shared", "content": "Hello all"}, AGENT_A, expect=200)
assert shared["visibility"] == "shared", shared
shared_id = shared["id"]

personal_a, _ = req("/api/v1/accounts/1/canned_responses", "POST", {"short_code": "greet-a", "content": "Private A", "visibility": "personal"}, AGENT_A, expect=200)
assert personal_a["visibility"] == "personal", personal_a
personal_a_id = personal_a["id"]

req("/api/v1/accounts/1/canned_responses", "POST", {"short_code": "bad-vis", "content": "Nope", "visibility": "team"}, AGENT_A, expect=422)

# 2. Agent B creates own personal & lists/searches
personal_b, _ = req("/api/v1/accounts/1/canned_responses", "POST", {"short_code": "greet-b", "content": "Private B", "visibility": "personal"}, AGENT_B, expect=200)
b_list, _ = req("/api/v1/accounts/1/canned_responses?search=greet", "GET", None, AGENT_B, expect=200)
b_codes = [x["short_code"] for x in b_list]
assert "greet-b" in b_codes and "greet-shared" in b_codes and "greet-a" not in b_codes, f"unexpected Agent B list: {b_codes}"

# 3. Agent B cannot update or delete Agent A's personal response (404)
req(f"/api/v1/accounts/1/canned_responses/{personal_a_id}", "PATCH", {"short_code": "hijack"}, AGENT_B, expect=404)
req(f"/api/v1/accounts/1/canned_responses/{personal_a_id}", "DELETE", None, AGENT_B, expect=404)

# 4. Agent B changes shared -> personal (claims created_by), then shares back
claimed, _ = req(f"/api/v1/accounts/1/canned_responses/{shared_id}", "PATCH", {"visibility": "personal"}, AGENT_B, expect=200)
assert claimed["visibility"] == "personal"
a_after_claim, _ = req("/api/v1/accounts/1/canned_responses", "GET", None, AGENT_A, expect=200)
assert all(x["id"] != shared_id for x in a_after_claim), f"Agent A still saw claimed personal response: {a_after_claim}"
req(f"/api/v1/accounts/1/canned_responses/{shared_id}", "PATCH", {"visibility": "shared"}, AGENT_B, expect=200)
a_after_share, _ = req("/api/v1/accounts/1/canned_responses", "GET", None, AGENT_A, expect=200)
assert any(x["id"] == shared_id for x in a_after_share), "Agent A should see re-shared response"

# 5. Agent A personal attachment + agent removal cleanup removes personal response & attachment, keeps shared
subprocess.run(
    ["psql", db_url, "-v", "ON_ERROR_STOP=1", "-q", "-c",
     f"INSERT INTO active_storage_blobs (id, key, filename, content_type, service_name, byte_size, checksum, created_at) VALUES (901, 'wave17-k', 'note.txt', 'text/plain', 'local', 5, 'abc', now()); "
     f"INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at) VALUES ('files', 'CannedResponse', {personal_a_id}, 901, now());"],
    check=True,
)
req("/api/v1/accounts/1/agents/20", "DELETE", None, ADMIN, expect=200)
left = subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT short_code FROM canned_responses WHERE account_id = 1 ORDER BY id;"], text=True).strip().splitlines()
assert "greet-a" not in left and "greet-shared" in left and "greet-b" in left, f"unexpected canned_responses after agent delete: {left}"
att_left = int(subprocess.check_output(["psql", db_url, "-t", "-A", "-c", f"SELECT COUNT(*) FROM active_storage_attachments WHERE record_type='CannedResponse' AND record_id={personal_a_id};"], text=True).strip())
assert att_left == 0, f"expected 0 leftover attachments, got {att_left}"

print("PASS: Wave 17 personal canned responses parity integration assertions succeeded")
PY