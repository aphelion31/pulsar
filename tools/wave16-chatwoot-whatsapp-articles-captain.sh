#!/usr/bin/env bash
# Wave 16 Parity Integration Test: Chatwoot post-4.20.3 upstream sync (829c3ab282..f2f360b049)
# Covers:
# - #16767 Automation send_whatsapp_template validation & execution (matching inbox, non-matching skip, blank drop skip)
# - #16814 / #16871 WhatsApp webhook messaging_account_id confirmation, outbound messaging_account_id, and 2388339 WABA switch
# - #16703 Help Center select_all bulk actions (202 Accepted) & unpublished draft edit safety
# - #16926 / #16984 / #16963 Captain channel formatting, verbatim entity translation, and feature_document_auto_sync
# - #17025 Non-string sign-in email returns 401 (never 500 or header fallback)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave16.XXXXXXXX)
chmod 700 "$work"
app_pid=
mock_pid=
cleanup() {
  rc=$?
  if [[ $rc -ne 0 && -f "$work/pulsar.log" ]]; then
    echo "=== pulsar.log ===" >&2
    tail -n 80 "$work/pulsar.log" >&2 || true
  fi
  if [[ -n "$app_pid" ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; fi
  if [[ -n "$mock_pid" ]]; then kill "$mock_pid" 2>/dev/null || true; wait "$mock_pid" 2>/dev/null || true; fi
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
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave16 Org' >/dev/null

mock_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
export WHATSAPP_CLOUD_BASE_URL="http://127.0.0.1:$mock_port"
export CAPTAIN_LLM_API_URL="http://127.0.0.1:$mock_port/v1"
export CAPTAIN_LLM_API_KEY="wave16-mock-key"
export WHATSAPP_APP_ID="app-123"
export WHATSAPP_APP_SECRET="app-sec"

python3 - "$mock_port" "$work/mock_calls.jsonl" <<'PY' &
import http.server, json, sys, urllib.parse

port = int(sys.argv[1])
log_path = sys.argv[2]

class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def _send(self, code, payload):
        raw = json.dumps(payload).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)
    def _record(self, method, path, body):
        with open(log_path, "a") as f:
            f.write(json.dumps({"method": method, "path": path, "body": body}) + "\n")
    def do_GET(self):
        parsed = urllib.parse.urlparse(self.path)
        self._record("GET", self.path, None)
        if parsed.path.endswith("/debug_token"):
            return self._send(200, {"data": {"granular_scopes": [{"scope": "whatsapp_business_messaging", "target_ids": ["waba-old", "waba-new"]}]}})
        if "/waba-old/message_templates" in parsed.path:
            return self._send(400, {"error": {"code": 100, "error_subcode": 2388339, "message": "Invalid WhatsApp account usage"}})
        if "/waba-new/phone_numbers" in parsed.path:
            qs = urllib.parse.parse_qs(parsed.query)
            if "after" not in qs:
                return self._send(200, {"data": [{"id": "other-pid"}], "paging": {"cursors": {"after": "page2"}}})
            return self._send(200, {"data": [{"id": "pid-switch"}]})
        if "/waba-new/message_templates" in parsed.path:
            return self._send(200, {"data": [{"name": "switched_tpl", "status": "APPROVED", "language": "en", "components": [{"type": "BODY", "text": "Switched!"}]}]})
        self._send(200, {})
    def do_POST(self):
        n = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(n).decode() if n else "{}"
        body = json.loads(raw)
        self._record("POST", self.path, body)
        if self.path == "/v1/chat/completions":
            sys_msg = body["messages"][0]["content"]
            if "identify the language" in sys_msg:
                user_txt = body["messages"][1]["content"]
                if "12345" in user_txt:
                    return self._send(200, {"choices": [{"message": {"content": json.dumps({"verbatim_entities": ["12345"], "translatable_text": "", "language": "und"})}}]})
                return self._send(200, {"choices": [{"message": {"content": json.dumps({"verbatim_entities": [], "translatable_text": "Hola", "language": "es"})}}]})
            return self._send(200, {"choices": [{"message": {"content": sys_msg}}]})
        if self.path.endswith("/messages"):
            return self._send(200, {"messages": [{"id": "wamid.mock.1"}]})
        self._send(200, {"ok": True})

http.server.HTTPServer(("127.0.0.1", port), Handler).serve_forever()
PY
mock_pid=$!

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
UPDATE accounts
   SET settings = '{"auto_translate":true,"translation_provider":"captain"}'::jsonb
 WHERE id = 1;

INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at)
VALUES ('User', 1, 'wave16-admin-1', now(), now());

INSERT INTO channel_whatsapp (id, account_id, phone_number, provider, provider_config, message_templates, created_at, updated_at)
VALUES
  (10, 1, '+15550001010', 'whatsapp_cloud', '{"api_key":"wa-key-1","app_secret":"wa-sec-1","phone_number_id":"pid-main","business_account_id":"waba-old","source":"embedded_signup"}'::jsonb,
   '[{"name":"order_ready","status":"APPROVED","language":"en","category":"UTILITY","components":[{"type":"BODY","text":"Hi {{1}}, order {{2}} ready"}]}]'::jsonb,
   now(), now()),
  (11, 1, '+15550002020', 'whatsapp_cloud', '{"api_key":"wa-key-2","app_secret":"wa-sec-2","phone_number_id":"pid-switch","business_account_id":"waba-old","source":"embedded_signup"}'::jsonb,
   '[{"name":"stale_tpl","status":"APPROVED","language":"en","components":[{"type":"BODY","text":"Old"}]}]'::jsonb,
   now(), now());
SELECT setval('channel_whatsapp_id_seq', 20);

INSERT INTO channel_twilio_sms (id, account_id, medium, phone_number, account_sid, auth_token, created_at, updated_at)
VALUES (12, 1, 0, '+15550003030', 'AC123', 'tok123', now(), now());
SELECT setval('channel_twilio_sms_id_seq', 20);

INSERT INTO inboxes (id, channel_id, account_id, name, channel_type, created_at, updated_at)
VALUES
  (10, 10, 1, 'WA Main', 'Channel::Whatsapp', now(), now()),
  (11, 11, 1, 'WA Switch', 'Channel::Whatsapp', now(), now()),
  (12, 12, 1, 'Twilio SMS', 'Channel::TwilioSms', now(), now());
SELECT setval('inboxes_id_seq', 20);

INSERT INTO inbox_members (inbox_id, user_id, created_at, updated_at) VALUES (10, 1, now(), now()), (11, 1, now(), now()), (12, 1, now(), now());

INSERT INTO contacts (id, account_id, name, phone_number, email, created_at, updated_at)
VALUES
  (100, 1, 'Priya', '+15551112222', 'priya@example.com', now(), now()),
  (101, 1, 'NoEmail', '+15551113333', NULL, now(), now());
SELECT setval('contacts_id_seq', 200);

INSERT INTO contact_inboxes (id, contact_id, inbox_id, source_id, created_at, updated_at)
VALUES
  (100, 100, 10, '15551112222', now(), now()),
  (101, 101, 10, '15551113333', now(), now()),
  (102, 100, 12, '+15551112222', now(), now());
SELECT setval('contact_inboxes_id_seq', 200);

INSERT INTO conversations (id, account_id, inbox_id, status, assignee_id, display_id, contact_id, contact_inbox_id, uuid, last_activity_at, created_at, updated_at)
VALUES
  (501, 1, 10, 0, 1, 501, 100, 100, gen_random_uuid(), now(), now(), now()),
  (502, 1, 10, 0, 1, 502, 101, 101, gen_random_uuid(), now(), now(), now()),
  (503, 1, 12, 0, 1, 503, 100, 102, gen_random_uuid(), now(), now(), now());
SELECT setval('conversations_id_seq', 600);

INSERT INTO messages (id, content, account_id, inbox_id, conversation_id, message_type, sender_type, sender_id, created_at, updated_at)
VALUES (701, '12345', 1, 10, 501, 0, 'Contact', 100, now(), now());
SELECT setval('messages_id_seq', 800);

INSERT INTO portals (id, account_id, name, slug, config, created_at, updated_at)
VALUES (10, 1, 'Wave16 Docs', 'wave16-docs', '{"allowed_locales":["en"],"default_locale":"en"}'::jsonb, now(), now());
SELECT setval('portals_id_seq', 20);

INSERT INTO categories (id, account_id, portal_id, name, slug, locale, created_at, updated_at)
VALUES (10, 1, 10, 'Guides', 'guides', 'en', now(), now());
SELECT setval('categories_id_seq', 20);

INSERT INTO articles (id, account_id, portal_id, author_id, title, slug, content, draft_title, status, locale, created_at, updated_at)
VALUES
  (10, 1, 10, 1, 'Clean Published', 'clean-pub', 'Clean body', NULL, 1, 'en', now(), now()),
  (11, 1, 10, 1, 'Published With Draft', 'pub-draft', 'Old live body', 'New draft title', 1, 'en', now(), now()),
  (12, 1, 10, 1, 'Draft To Delete', 'draft-del', 'Delete me', NULL, 0, 'en', now(), now());
SELECT setval('articles_id_seq', 20);

INSERT INTO captain_assistants (id, account_id, name, description, config, created_at, updated_at)
VALUES (10, 1, 'Wave16 Bot', 'Helper', '{}'::jsonb, now(), now());
SELECT setval('captain_assistants_id_seq', 20);

INSERT INTO captain_documents (id, account_id, assistant_id, name, external_link, status, sync_status, created_at, updated_at)
VALUES (10, 1, 10, 'Doc 1', 'https://example.com/doc1', 1, 1, now(), now());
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

python3 - "$port" "$DATABASE_URL" "$work/mock_calls.jsonl" <<'PY'
import hashlib, hmac, json, subprocess, sys, time, urllib.error, urllib.request

port, db_url, mock_log = sys.argv[1], sys.argv[2], sys.argv[3]
BASE = f"http://127.0.0.1:{port}"
ADMIN = {"api_access_token": "wave16-admin-1"}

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
            return parsed, resp.status
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        parsed = json.loads(raw) if raw.lstrip().startswith(("{", "[")) else raw
        if expect is not None:
            assert e.code == expect, f"{method} {path}: expected {expect}, got {e.code}: {raw}"
        return parsed, e.code

# 1. #16814 & #16871 WhatsApp webhook confirmation & 2388339 WABA switch
def send_wa_webhook(phone, secret, entry_id, pid):
    payload = json.dumps({
        "object": "whatsapp_business_account",
        "entry": [{"id": entry_id, "changes": [{"field": "messages", "value": {"metadata": {"phone_number_id": pid}}}]}]
    }).encode()
    sig = "sha256=" + hmac.new(secret.encode(), payload, hashlib.sha256).hexdigest()
    req(f"/webhooks/whatsapp/{phone}", method="POST", headers={"Content-Type": "application/json", "X-Hub-Signature-256": sig}, raw_bytes=payload, expect=200)

send_wa_webhook("+15550001010", "wa-sec-1", "waba-old", "pid-main")
confirmed = subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT provider_config->>'messaging_account_id' FROM channel_whatsapp WHERE id = 10;"], text=True).strip()
assert confirmed == "waba-old", f"expected messaging_account_id=waba-old, got {confirmed}"

send_wa_webhook("+15550002020", "wa-sec-2", "waba-new", "pid-switch")
req("/api/v1/accounts/1/inboxes/11/sync_templates", method="POST", headers=ADMIN, expect=200)
switched_waba = subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT provider_config->>'business_account_id' FROM channel_whatsapp WHERE id = 11;"], text=True).strip()
assert switched_waba == "waba-new", f"expected switched business_account_id=waba-new, got {switched_waba}"

# 2. #16767 Automation send_whatsapp_template validation + execution + blank drop skip
req("/api/v1/accounts/1/automation_rules", method="POST", headers=ADMIN, body={
    "name": "Bad WA Rule",
    "event_name": "conversation_updated",
    "conditions": [{"attribute_key": "status", "filter_operator": "equal_to", "values": ["open"]}],
    "actions": [{"action_name": "send_whatsapp_template", "action_params": [{"inbox_id": 10, "content": "Hi", "template_params": {"name": "order_ready", "language": "en", "processed_params": {"body": {"1": "Priya"}}}}]}]
}, expect=422)

req("/api/v1/accounts/1/automation_rules", method="POST", headers=ADMIN, body={
    "name": "Good WA Rule",
    "event_name": "conversation_updated",
    "conditions": [{"attribute_key": "status", "filter_operator": "equal_to", "values": ["snoozed"]}],
    "actions": [{"action_name": "send_whatsapp_template", "action_params": [{"inbox_id": 10, "content": "Hi {{contact.name}}, order {{contact.email}}", "template_params": {"name": "order_ready", "language": "en", "processed_params": {"body": {"1": "{{contact.name}}", "2": "{{contact.email}}"}}}}]}]
}, expect=200)

# Trigger conversation 1 (WA Main, has email) -> sends outbound with messaging_account_id
req("/api/v1/accounts/1/conversations/1/toggle_status", method="POST", headers=ADMIN, body={"status": "snoozed"}, expect=200)
# Trigger conversation 2 (WA Main, NoEmail) -> blank {{contact.email}} skipped
req("/api/v1/accounts/1/conversations/2/toggle_status", method="POST", headers=ADMIN, body={"status": "snoozed"}, expect=200)
# Trigger conversation 3 (Twilio SMS) -> inbox_id != 10 skipped
req("/api/v1/accounts/1/conversations/3/toggle_status", method="POST", headers=ADMIN, body={"status": "snoozed"}, expect=200)

time.sleep(0.4)
with open(mock_log) as f:
    calls = [json.loads(line) for line in f]
wa_posts = [c for c in calls if c["method"] == "POST" and c["path"].endswith("/pid-main/messages")]
assert len(wa_posts) == 1, f"expected 1 WA outbound send, got {wa_posts}"
assert wa_posts[0]["body"].get("messaging_account_id") == "waba-old", f"missing messaging_account_id: {wa_posts[0]}"
assert wa_posts[0]["body"]["template"]["components"][0]["parameters"][0]["text"] == "Priya"

# 3. #16703 Help Center select_all bulk actions & unpublished draft safety
req("/api/v1/accounts/1/portals/wave16-docs/articles/bulk_actions/update_status", method="PATCH", headers=ADMIN, body={"select_all": True, "filters": {"locale": "en"}, "status": "archived"}, expect=202)
time.sleep(0.3)
statuses = subprocess.check_output(["psql", db_url, "-t", "-A", "-c", "SELECT id || ':' || status FROM articles WHERE portal_id = 10 ORDER BY id;"], text=True).strip().splitlines()
assert statuses == ["10:2", "11:1", "12:2"], f"expected article 11 with unpublished draft skipped (stay 1), got {statuses}"

req("/api/v1/accounts/1/portals/wave16-docs/articles/bulk_actions/update_category", method="PATCH", headers=ADMIN, body={"select_all": True, "filters": {"locale": "en", "status": "published"}, "category_id": 10}, expect=202)
req("/api/v1/accounts/1/portals/wave16-docs/articles/bulk_actions/delete_articles", method="DELETE", headers=ADMIN, body={"ids": [12]}, expect=200)

# 4. #16926 / #16984 / #16963 Captain channel formatting, verbatim translation, and auto-sync flag
rw_sms, _ = req("/api/v1/accounts/1/captain/tasks/rewrite", method="POST", headers=ADMIN, body={"content": "hello", "operation": "improve", "conversation_display_id": 3, "private_note": False}, expect=200)
assert "plain text" in rw_sms["message"], f"expected plain text rule for SMS: {rw_sms}"

rw_note, _ = req("/api/v1/accounts/1/captain/tasks/rewrite", method="POST", headers=ADMIN, body={"content": "hello", "operation": "improve", "conversation_display_id": 3, "private_note": True}, expect=200)
assert "links" in rw_note["message"], f"expected rich formatting rule for private note: {rw_note}"

tr_verb, _ = req("/api/v1/accounts/1/conversations/1/messages/701/translate", method="POST", headers=ADMIN, body={"target_language": "fr"}, expect=200)
assert tr_verb["content"] == "12345", f"expected verbatim entity unchanged, got {tr_verb}"

a_show, _ = req("/api/v1/accounts/1/captain/assistants/10", headers=ADMIN, expect=200)
assert a_show["config"]["feature_document_auto_sync"] is True
req("/api/v1/accounts/1/captain/assistants/10", method="PATCH", headers=ADMIN, body={"assistant": {"config": {"feature_document_auto_sync": False}}}, expect=200)
docs_res, _ = req("/api/v1/accounts/1/captain/documents?assistant_id=10", headers=ADMIN, expect=200)
assert docs_res["meta"]["auto_sync_enabled"] is False
req("/api/v1/accounts/1/captain/documents/10/sync", method="POST", headers=ADMIN, expect=202)

# 5. #17025 Non-string sign-in email returns 401 (never 500 or header fallback)
for bad_email in [["a@b.com"], {"a": 1}, None]:
    req("/auth/sign_in", method="POST", headers={"email": "admin@example.com", "password": "Password123!"}, body={"email": bad_email, "password": "Password123!"}, expect=401)

print("PASS: Wave 16 WhatsApp, article bulk, Captain, and auth integration assertions succeeded")
PY