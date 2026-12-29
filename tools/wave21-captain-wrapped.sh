#!/usr/bin/env bash
# Pass a debug Pulsar binary. Creates a fresh local fixture DB and leaves it intact.
set -euo pipefail
cd "$(dirname "$0")/.."
binary=${1:-target/debug/pulsar}
[[ -x "$binary" ]] || { echo "Build Pulsar in debug mode first" >&2; exit 1; }
work=$(mktemp -d "${JCODE_SCRATCH_DIR:-${TMPDIR:-/tmp}}/pulsar-plr121.XXXXXXXX")
db="pulsar_wt_plr121_${work##*.}"
createdb -h localhost -p 5432 "$db"
export DATABASE_URL="postgres://localhost:5432/$db" STORAGE_DIR="$work/storage"
for migration in migrations/*.sql; do
  psql -X "$DATABASE_URL" -v ON_ERROR_STOP=1 -q -f "$migration" >/dev/null
done
"$binary" seed wrapped@example.test 'FixturePass123!' 'Wrapped fixture' >/dev/null
psql -X "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO accounts (id, name, status, created_at, updated_at) VALUES (2,'Suspended',1,now(),now()), (3,'Active',0,now(),now());
INSERT INTO account_users (account_id,user_id,role,created_at,updated_at) VALUES (2,1,1,now(),now()),(3,1,0,now(),now());
INSERT INTO inbox_members (inbox_id,user_id,created_at,updated_at) VALUES (15,1,now(),now());
UPDATE users SET ui_settings = '{"unrelated":true}' WHERE id = 1;
INSERT INTO reporting_events (account_id,user_id,inbox_id,name,value,value_in_business_hours,created_at,updated_at) VALUES
 (1,1,15,'first_response',300,30,'2026-01-01',now()),
 (1,1,15,'first_response',910,91,'2026-12-31 23:59:59.900',now()),
 (1,1,15,'first_response',9999,9999,'2025-06-01',now()),
 (1,2,15,'first_response',9999,9999,'2026-06-01',now()),
 (3,1,15,'first_response',1000,120,'2026-06-01',now()),
 (3,1,16,'first_response',9000,9000,'2026-06-01',now());
INSERT INTO captain_assistants (id,account_id,name,created_at,updated_at) VALUES (4,1,'Captain',now(),now());
INSERT INTO captain_documents (id,assistant_id,account_id,external_link,created_at,updated_at)
VALUES (5,4,1,'https://example.test/a',now(),now()), (6,4,1,'https://example.test/b',now(),now());
INSERT INTO captain_assistant_responses (question,answer,assistant_id,account_id,documentable_id,documentable_type,created_at,updated_at) VALUES
 ('document','a',4,1,5,'Captain::Document',now(),now()), ('bulk','a',4,1,6,'Captain::Document',now(),now()),
 ('manual','a',4,1,5,'User',now(),now()), ('another tenant','a',4,2,5,'Captain::Document',now(),now());
SQL
"$binary" year-in-review build 2026 3
[[ $(psql -X "$DATABASE_URL" -Atc "SELECT ui_settings ? 'year_in_review_1_2026' FROM users WHERE id = 1") == f ]]
"$binary" year-in-review build 2026
"$binary" year-in-review stats 2026 > "$work/stats"
grep -F 'avg_first_response_seconds: count 2, low 61' "$work/stats"
port=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1])")
BIND="127.0.0.1:$port" "$binary" >"$work/pulsar.log" 2>&1 &
app_pid=$!
trap 'kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true' EXIT
for _ in $(seq 1 60); do curl -fs "http://127.0.0.1:$port/health" >/dev/null && break; sleep 0.25; done
python3 - "$port" <<'PY'
import json, sys, urllib.error, urllib.request
base = f'http://127.0.0.1:{sys.argv[1]}'
headers = {'Content-Type': 'application/json'}

def req(path, method='GET', payload=None, status=200):
    request = urllib.request.Request(base + path, json.dumps(payload).encode() if payload is not None else None, headers, method=method)
    try:
        response = urllib.request.urlopen(request, timeout=10)
    except urllib.error.HTTPError as error:
        response = error
    body = response.read()
    assert response.code == status, (path, response.code, status, body)
    return (json.loads(body) if body else None, response.headers)

_, auth = req('/auth/sign_in', 'POST', {'email': 'wrapped@example.test', 'password': 'FixturePass123!'})
headers.update({key: auth[key] for key in ('access-token', 'client', 'uid')})
assert req('/api/v2/accounts/1/year_in_review')[0]['avg_first_response_seconds'] == 61
assert req('/api/v2/accounts/3/year_in_review')[0]['avg_first_response_seconds'] == 120
req('/api/v2/accounts/1/year_in_review?year=2025', status=404)
profile = req('/api/v1/profile')[0]['ui_settings']
assert profile['unrelated'] is True and 'year_in_review_2_2026' not in profile and 'year_in_review_1_2025' not in profile
captain = '/api/v1/accounts/1/captain'
scenarios = f'{captain}/assistants/4/scenarios'
suggest = f'{scenarios}/tool_suggestions'
instruction = 'Ask for the order number. Then hand off to a human.'
suggestion, = req(suggest, 'POST', {'instruction': instruction})[0]['suggestions']
assert suggestion['tool_id'] == 'handoff'
linked = instruction.replace(suggestion['phrase'], suggestion['replacement'])
assert req(suggest, 'POST', {'instruction': linked + ' Then hand off to a human.'})[0]['suggestions'] == []
assert req(scenarios, 'POST', {'scenario': {'title': 'Handoff', 'instruction': linked}})[0]['instruction'] == linked
req(f'{captain}/documents/5', 'DELETE', status=204)
req(f'{captain}/documents/5', 'DELETE', status=404)
assert req(f'{captain}/bulk_actions', 'POST', {'type': 'AssistantDocument', 'ids': [6], 'fields': {'status': 'delete'}})[0]['count'] == 1
print('PASS: Captain and Wrapped HTTP characterization')
PY
[[ $(psql -X "$DATABASE_URL" -Atc 'SELECT string_agg(question, chr(44) ORDER BY question) FROM captain_assistant_responses') == 'another tenant,manual' ]]
printf 'Fixture: %s\n' "$db"
