#!/usr/bin/env bash
# Wave 14 Parity Integration Test: Chatwoot post-4.20.3 upstream sync (c9204f1e84..ca93631bf9)
# Covers:
# - #16930 Conversation & Contact Data Exports (preview, options/filters, CSV + ZIP transcripts,
#          admission limit 409, retry, contacts-only rerun, /contacts/export, expiring download)
# - #16881 Shopify expiring offline access tokens (expiring:1 exchange, 60s refresh, invalid_grant)
# - #16952 Billing Help super_admin internal config validation + admin-gated /legal_compliance
# - #16923 Help Center cross-account Host/X-Forwarded-Host isolation regression
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave14.XXXXXXXX)
chmod 700 "$work"
app_pid=
mock_shopify_pid=
cleanup() {
  rc=$?
  if [[ $rc -ne 0 && -f "$work/pulsar.log" ]]; then
    echo "=== pulsar.log ===" >&2
    tail -n 80 "$work/pulsar.log" >&2 || true
  fi
  if [[ -n "$app_pid" ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; fi
  if [[ -n "$mock_shopify_pid" ]]; then kill "$mock_shopify_pid" 2>/dev/null || true; wait "$mock_shopify_pid" 2>/dev/null || true; fi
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
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave14 Org' >/dev/null

# Start a mock Shopify server that tests expiring: 1 OAuth exchange, grant_type=refresh_token, and GraphQL orders.
shopify_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
cat > "$work/mock_shopify.py" <<'PY'
import json, sys
from http.server import BaseHTTPRequestHandler, HTTPServer

STATE = {"mode": "normal", "exchanged": [], "refreshed": 0}

class H(BaseHTTPRequestHandler):
    def log_message(self, *args): pass
    def do_POST(self):
        ln = int(self.headers.get("Content-Length", "0"))
        body = json.loads(self.rfile.read(ln) or b"{}")
        if self.path == "/admin/oauth/access_token":
            if body.get("grant_type") == "refresh_token":
                if STATE["mode"] == "invalid_grant":
                    self.send_response(401)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(json.dumps({"error": "invalid_grant"}).encode())
                    return
                STATE["refreshed"] += 1
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps({
                    "access_token": f"shpat_rotated_{STATE['refreshed']}",
                    "refresh_token": f"shprt_rotated_{STATE['refreshed']}",
                    "scope": "read_customers,read_orders,read_fulfillments",
                    "expires_in": 3600,
                    "refresh_token_expires_in": 86400,
                }).encode())
                return
            assert body.get("expiring") == 1, f"expected expiring:1, got {body}"
            STATE["exchanged"].append(body)
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({
                "access_token": "shpat_initial_1",
                "refresh_token": "shprt_initial_1",
                "scope": "read_customers,read_orders,read_fulfillments",
                "expires_in": 30,
                "refresh_token_expires_in": 86400,
            }).encode())
            return
        if "/graphql.json" in self.path:
            tok = self.headers.get("X-Shopify-Access-Token", "")
            if tok == "shpat_stale":
                self.send_response(401)
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({
                "data": {
                    "customers": {
                        "edges": [{
                            "node": {
                                "orders": {
                                    "edges": [{
                                        "node": {
                                            "legacyResourceId": "777",
                                            "name": "#777",
                                            "createdAt": "2026-12-01T00:00:00Z",
                                            "currencyCode": "USD",
                                            "displayFinancialStatus": "PAID",
                                            "displayFulfillmentStatus": "FULFILLED",
                                            "totalPriceSet": {"shopMoney": {"amount": "19.00", "currencyCode": "USD"}}
                                        }
                                    }]
                                }
                            }
                        }]
                    }
                }
            }).encode())
            return
        if self.path == "/__mode/invalid_grant":
            STATE["mode"] = "invalid_grant"
            self.send_response(200); self.end_headers(); return
        self.send_response(404); self.end_headers()

HTTPServer(("127.0.0.1", int(sys.argv[1])), H).serve_forever()
PY
python3 "$work/mock_shopify.py" "$shopify_port" &
mock_shopify_pid=$!

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
-- Admin user (id=1), custom-role contact_manage non-admin (id=2), plain agent (id=3)
INSERT INTO users (id, email, name, uid, provider, encrypted_password, type, custom_attributes, ui_settings, created_at, updated_at)
VALUES
  (2, 'cmanager@example.com', 'Contact Manager', 'cmanager@example.com', 'email', 'x', 'User', '{}', '{"locale":"id"}', now(), now()),
  (3, 'agent@example.com', 'Plain Agent', 'agent@example.com', 'email', 'x', 'User', '{}', '{"locale":"en"}', now(), now())
ON CONFLICT DO NOTHING;

UPDATE users SET type = 'SuperAdmin', ui_settings = '{"locale":"fr"}' WHERE id = 1;

INSERT INTO custom_roles (id, account_id, name, permissions, created_at, updated_at)
VALUES (10, 1, 'Contact Exporter', ARRAY['contact_manage']::varchar[], now(), now());

INSERT INTO account_users (account_id, user_id, role, custom_role_id, created_at, updated_at)
VALUES
  (1, 2, 0, 10, now(), now()),
  (1, 3, 0, NULL, now(), now())
ON CONFLICT DO NOTHING;

INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at) VALUES
  ('User', 1, 'w14-admin', now(), now()),
  ('User', 2, 'w14-cmanager', now(), now()),
  ('User', 3, 'w14-agent', now(), now());

-- Second account with custom domain portal for HC isolation regression (#16923)
INSERT INTO accounts (id, name, locale, feature_flags, feature_flags_ext_1, custom_attributes, created_at, updated_at)
VALUES (2, 'Foreign Account', 0, 0, 0, '{}', now(), now());
INSERT INTO portals (id, account_id, name, slug, custom_domain, created_at, updated_at)
VALUES
  (1, 1, 'Org HC', 'org-hc', NULL, now(), now()),
  (2, 2, 'Foreign HC', 'foreign-hc', 'evil-foreign.example.com', now(), now());
INSERT INTO articles (id, account_id, portal_id, author_id, title, slug, content, status, views, created_at, updated_at)
VALUES (201, 2, 2, 1, 'Foreign Secret', 'foreign-secret', 'top secret', 1, 0, now(), now());

-- Enable reports (bit 12 -> 4096) and sla (bit 51 -> 1<<51) on account 1, plus billing_help_enabled
UPDATE accounts SET
  feature_flags = feature_flags | (1::bigint << 12) | (1::bigint << 51),
  custom_attributes = '{"billing_help_enabled": true}'::jsonb
WHERE id = 1;

-- Channel + Inboxes + Team + Labels + Contacts + Conversations + Messages + ReportingEvents
INSERT INTO channel_web_widgets (id, account_id, website_url, website_token, widget_color, created_at, updated_at)
VALUES (50, 1, 'https://example.com', 'w14-widget-tok', '#1f93ff', now(), now());
INSERT INTO inboxes (id, account_id, name, channel_type, channel_id, created_at, updated_at)
VALUES (50, 1, 'Support Web', 'Channel::WebWidget', 50, now(), now());
INSERT INTO teams (id, account_id, name, created_at, updated_at)
VALUES (50, 1, 'Tier 2', now(), now());
INSERT INTO labels (id, account_id, title, color, created_at, updated_at)
VALUES (50, 1, 'vip', '#ff0000', now(), now());
INSERT INTO agent_bots (id, account_id, name, created_at, updated_at)
VALUES (50, 1, 'Triage Bot', now(), now());
INSERT INTO sla_policies (id, account_id, name, created_at, updated_at)
VALUES (50, 1, 'Gold SLA', now(), now());

INSERT INTO contacts (id, account_id, name, email, phone_number, additional_attributes, created_at, updated_at)
VALUES
  (50, 1, '=EvilContact', 'alice@example.com', '+15550001', '{"country":"ID"}', now(), now()),
  (51, 1, 'Bob NoEmail', NULL, '+15550002', '{}', now(), now());

INSERT INTO conversations (id, account_id, display_id, inbox_id, team_id, assignee_id, assignee_agent_bot_id, ai_assignee_type, contact_id, status, priority, cached_label_list, first_reply_created_at, created_at, last_activity_at, updated_at)
VALUES
  (50, 1, 500, 50, 50, 1, NULL, NULL, 50, 0, 3, 'vip, priority', '2026-12-01T00:05:00', '2026-12-01T00:00:00', '2026-12-01T00:10:00', now()),
  (51, 1, 501, 50, NULL, NULL, 50, 'AgentBot', 51, 1, NULL, '', NULL, '2026-12-02T00:00:00', '2026-12-02T00:05:00', now());

INSERT INTO applied_slas (id, account_id, sla_policy_id, conversation_id, sla_status, created_at, updated_at)
VALUES (50, 1, 50, 50, 1, now(), now());

INSERT INTO reporting_events (id, account_id, inbox_id, conversation_id, name, value, event_end_time, created_at, updated_at)
VALUES
  (50, 1, 50, 50, 'first_response', 120.5, NULL, '2026-12-01T00:05:00', now()),
  (51, 1, 50, 51, 'conversation_resolved', 300.0, '2026-12-02T00:05:00', '2026-12-02T00:05:00', now());

INSERT INTO messages (id, account_id, inbox_id, conversation_id, message_type, private, content_type, content, content_attributes, sender_type, sender_id, created_at, updated_at)
VALUES
  (500, 1, 50, 50, 0, false, 0, 'Hello support', '{"storage_key":"secret-internal-only"}', 'Contact', 50, '2026-12-01T00:01:00', now()),
  (501, 1, 50, 50, 1, true, 0, 'Secret deleted note', '{"deleted":true,"secret":"leak"}', 'User', 1, '2026-12-01T00:02:00', now()),
  (502, 1, 50, 50, 0, false, 8, 'Email body', '{"email":{"subject":"Help","text_content":{"full":"<img src=\"/rails/active_storage/blobs/1/a.png\">","reply":"Clean reply"},"html_content":{"full":"<div>skip</div>","reply":"<p>Clean reply</p>"}}}', 'Contact', 50, '2026-12-01T00:03:00', now());

INSERT INTO installation_configs (name, serialized_value, locked, created_at, updated_at)
VALUES
  ('ENABLE_SHOPIFY_INTEGRATION', '{"value": true}', false, now(), now()),
  ('SHOPIFY_CLIENT_ID', '{"value": "shopify-client-id"}', false, now(), now()),
  ('SHOPIFY_CLIENT_SECRET', '{"value": "shopify-client-secret"}', false, now(), now())
ON CONFLICT (name) DO UPDATE SET serialized_value = EXCLUDED.serialized_value;
SQL

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
export FRONTEND_URL="http://127.0.0.1:$port"
export SHOPIFY_API_URL="http://127.0.0.1:$shopify_port"
BIND="127.0.0.1:$port" target/debug/pulsar >"$work/pulsar.log" 2>&1 &
app_pid=$!

for _ in $(seq 1 40); do
  if curl -fsS "http://127.0.0.1:$port/health" >/dev/null 2>&1; then break; fi
  sleep 0.25
done
curl -fsS "http://127.0.0.1:$port/health" >/dev/null

python3 - "http://127.0.0.1:$port" "http://127.0.0.1:$shopify_port" "$DATABASE_URL" "$work" <<'PY'
import hashlib, hmac, io, json, subprocess, sys, time, urllib.error, urllib.parse, urllib.request, zipfile

BASE, SHOPIFY_MOCK, DB_URL, WORK = sys.argv[1:5]
H_ADMIN = {"api_access_token": "w14-admin"}
H_CM = {"api_access_token": "w14-cmanager"}
H_AGENT = {"api_access_token": "w14-agent"}

def req(method, path, body=None, headers=None):
    hdrs = dict(headers or {})
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        hdrs["Content-Type"] = "application/json"
    r = urllib.request.Request(BASE + path, data=data, headers=hdrs, method=method)
    try:
        with urllib.request.urlopen(r) as resp:
            raw = resp.read()
            return resp.status, (json.loads(raw) if raw else None), dict(resp.headers)
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            parsed = json.loads(raw) if raw else None
        except Exception:
            parsed = raw.decode(errors="replace")
        return e.code, parsed, dict(e.headers)

# 1. Billing Help Super Admin validation + /legal_compliance (#16952)
st_sa, sa_data, sa_hdr_raw = req("POST", "/super_admin/sign_in", {"email": "admin@example.com", "password": "Password123!"})
assert st_sa == 200 and sa_data["data"]["type"] == "SuperAdmin", (st_sa, sa_data)
H_SA = {
    "access-token": sa_hdr_raw["access-token"],
    "client": sa_hdr_raw["client"],
    "uid": sa_hdr_raw["uid"],
}

st, cfg, _ = req("GET", "/super_admin/api/app_config?config=internal", headers=H_SA)
assert st == 200 and "BILLING_HELP" in cfg["keys"], (st, cfg)

st, bad_cfg, _ = req("POST", "/super_admin/api/app_config?config=internal", {"app_config": {"BILLING_HELP": ["not-object"]}}, H_SA)
assert st == 422, (st, bad_cfg)

st, ok_cfg, _ = req("POST", "/super_admin/api/app_config?config=internal", {
    "app_config": {
        "BILLING_HELP": json.dumps({"en": "English Billing Support", "id": "Dukungan Penagihan"}),
        "CHATWOOT_DPA_SIGNING_URL": "https://dpa.example.com"
    }
}, H_SA)
assert st == 200, (st, ok_cfg)

st, _, _ = req("GET", "/enterprise/api/v1/accounts/1/legal_compliance", headers=H_AGENT)
assert st == 401, f"expected 401 for non-admin legal_compliance, got {st}"

st, leg, _ = req("GET", "/enterprise/api/v1/accounts/1/legal_compliance", headers=H_ADMIN)
assert st == 200 and leg["dpa_signing_url"] == "https://dpa.example.com" and leg["billing_help"] == "English Billing Support", (st, leg)

# 2. Preview & validation (#16930)
st, _, _ = req("POST", "/api/v1/accounts/1/data_exports/preview", {"data_type": "conversations", "columns": ["conversation_id"]}, H_ADMIN)
assert st == 422, f"conversation_id must be rejected, got {st}"

st, _, _ = req("POST", "/api/v1/accounts/1/data_exports/preview", {"data_type": "conversations", "filters": {"created_at": {"gte": "2026-02-30T00:00:00Z"}}}, H_ADMIN)
assert st == 422, f"impossible date must be 422, got {st}"

st, prev, _ = req("POST", "/api/v1/accounts/1/data_exports/preview", {
    "data_type": "conversations",
    "columns": ["conversation_display_id", "status", "assignee_name", "sla_policy_name", "first_response_time_seconds", "priorities" if False else "priority"],
    "filters": {"assignee_ids": ["none"]}
}, H_ADMIN)
assert st == 200 and prev["file_format"] == "csv", (st, prev)
# Conversation 501 has assignee_agent_bot_id=50 -> assignee_ids:["none"] must exclude both 50 and 501!
assert len(prev["rows"]) == 0, f"unassigned filter must exclude bot-assigned convs: {prev}"

st, prev2, _ = req("POST", "/api/v1/accounts/1/data_exports/preview", {
    "data_type": "conversations",
    "columns": ["conversation_display_id", "status", "assignee_name", "sla_policy_name", "first_response_time_seconds", "labels"],
    "include_message_history": True,
    "filters": {"priorities": ["urgent"]}
}, H_ADMIN)
assert st == 200 and prev2["file_format"] == "zip" and len(prev2["rows"]) == 1, (st, prev2)
assert prev2["rows"][0]["conversation_display_id"] == 1, prev2
assert prev2["rows"][0]["sla_policy_name"] == "Gold SLA", prev2
assert prev2["rows"][0]["first_response_time_seconds"] == 120.5, prev2
assert prev2["rows"][0]["labels"] == ["vip", "priority"], prev2

# 3. Conversation ZIP export execution, policy scoping, download URL & transcript check (#16930)
st, ex, _ = req("POST", "/api/v1/accounts/1/data_exports", {
    "data_type": "conversations",
    "columns": ["conversation_display_id", "contact_name", "labels", "status"],
    "include_message_history": True,
    "filters": {"priorities": ["urgent", "none"]}
}, H_ADMIN)
assert st == 200 and "schema_version" not in ex["export_options"], (st, ex)
assert ex["export_options"]["filters"]["priorities"] == ["urgent", "none"]
assert "file_url" not in ex and "active_run_id" not in ex
eid = ex["id"]

for _ in range(40):
    st, cur, _ = req("GET", f"/api/v1/accounts/1/data_exports/{eid}", headers=H_ADMIN)
    if cur["status"] == "completed":
        break
    time.sleep(0.1)
assert cur["status"] == "completed" and cur["downloadable"] is True and cur["file_format"] == "zip" and cur["can_rerun"] is False, cur

st, retry_done, _ = req("POST", f"/api/v1/accounts/1/data_exports/{eid}/retry", {}, H_ADMIN)
assert st == 409 and retry_done["code"] == "export_retry_unavailable", (st, retry_done)

st, rerun_conv, _ = req("POST", f"/api/v1/accounts/1/data_exports/{eid}/rerun", {}, H_ADMIN)
assert st == 401, f"conversation rerun must be 401, got {st}"

st, dl, _ = req("GET", f"/api/v1/accounts/1/data_exports/{eid}/download", headers=H_ADMIN)
assert st == 200 and "exp=" in dl["download_url"] and "disp=attachment" in dl["download_url"], (st, dl)

with urllib.request.urlopen(BASE + dl["download_url"]) as r:
    assert "attachment" in r.headers.get("Content-Disposition", "")
    zip_bytes = r.read()

zf = zipfile.ZipFile(io.BytesIO(zip_bytes))
assert set(zf.namelist()) == {"conversations.csv", "messages.jsonl", "manifest.json"}, zf.namelist()
csv_text = zf.read("conversations.csv").decode("utf-8")
assert csv_text.startswith("\ufeffconversation.display_id,contact.name,conversation.labels,conversation.status\n"), csv_text[:120]
assert "'=EvilContact" in csv_text, csv_text
assert '"[""vip"",""priority""]"' in csv_text, csv_text

msg_lines = [json.loads(line) for line in zf.read("messages.jsonl").decode("utf-8").splitlines() if line.strip()]
assert len(msg_lines) == 3, msg_lines
assert msg_lines[0]["details"] == {}, "storage_key must be stripped"
assert msg_lines[1]["deleted"] is True and msg_lines[1]["content"] is None and msg_lines[1]["details"] == {} and msg_lines[1]["attachments"] == []
assert msg_lines[2]["details"]["email"]["text_content"]["full"] == "Clean reply"
assert "full" not in msg_lines[2]["details"]["email"]["html_content"]

manifest = json.loads(zf.read("manifest.json"))
assert manifest["counts"] == {"conversations": 2, "messages": 3}, manifest

# Tampered download URL returns 404
tampered = dl["download_url"] + "x"
st_bad, _, _ = req("GET", tampered)
assert st_bad == 404, f"tampered signed download must return 404, got {st_bad}"

# 4. Policy isolation + Admission capacity 409 conflict
# Seed 2 active exports directly (1 conversation + 1 contact) to verify capacity & scope deterministically
subprocess.run(["psql", DB_URL, "-c", """
INSERT INTO data_exports (account_id, initiated_by_id, name, data_type, status, export_options, active_run_id, processed_records, created_at, updated_at)
VALUES
  (1, 1, 'Conv Active', 'conversations', 1, '{}', 'run-a', 0, now(), now()),
  (1, 2, 'Contact Active', 'contacts', 0, '{}', 'run-b', 0, now(), now());
"""], check=True)

st, act, _ = req("GET", "/api/v1/accounts/1/data_exports?status=active", headers=H_CM)
assert st == 200 and act["capacity"] == {"limit": 2, "in_use": 2}, (st, act)
assert all(e["data_type"] == "contacts" for e in act["payload"]), act

st, conf, _ = req("POST", "/api/v1/accounts/1/contacts/export", {}, H_CM)
assert st == 409 and conf["code"] == "export_limit_reached" and conf["capacity"] == {"limit": 2, "in_use": 2}, (st, conf)

# Mark inactive -> POST /contacts/export succeeds with 200 empty body, and failed contact export can be retried in-place
subprocess.run(["psql", DB_URL, "-c", "UPDATE data_exports SET status = 3, error_message = 'boom', updated_at = now() WHERE active_run_id IN ('run-a','run-b');"], check=True)
failed_contact_id = int(subprocess.check_output(["psql", DB_URL, "-Atc", "SELECT id FROM data_exports WHERE active_run_id = 'run-b';"]).decode().strip())
st, retried, _ = req("POST", f"/api/v1/accounts/1/data_exports/{failed_contact_id}/retry", {}, H_CM)
assert st == 200 and retried["id"] == failed_contact_id, (st, retried)
for _ in range(40):
    st, rcur, _ = req("GET", f"/api/v1/accounts/1/data_exports/{failed_contact_id}", headers=H_CM)
    if rcur["status"] == "completed":
        break
    time.sleep(0.1)
assert rcur["status"] == "completed", rcur

st, ce_body, _ = req("POST", "/api/v1/accounts/1/contacts/export", {"column_names": ["id", "name", "email"]}, H_CM)
assert st == 200 and ce_body is None, (st, ce_body)

# 5. Shopify expiring offline token OAuth + automatic refresh (#16881)
st, auth_res, _ = req("POST", "/api/v1/accounts/1/integrations/shopify/auth", {"shop_domain": "demo.myshopify.com"}, H_ADMIN)
assert st == 200 and "redirect_url" in auth_res, (st, auth_res)
state_val = urllib.parse.parse_qs(urllib.parse.urlparse(auth_res["redirect_url"]).query)["state"][0]
cb_params = {"code": "auth-code-1", "shop": "demo.myshopify.com", "state": state_val, "timestamp": "1700000000"}
msg = "&".join(f"{k}={v}" for k, v in sorted(cb_params.items()))
sig = hmac.new(b"shopify-client-secret", msg.encode(), hashlib.sha256).hexdigest()
cb_params["hmac"] = sig
qs = urllib.parse.urlencode(cb_params)
try:
    urllib.request.urlopen(urllib.request.Request(BASE + "/shopify/callback?" + qs))
except urllib.error.HTTPError:
    pass

hook_ok = subprocess.check_output([
    "psql", DB_URL, "-Atc",
    "SELECT (shopify_refresh_token IS NOT NULL AND NOT (settings ? 'refresh_token') AND (settings ? 'access_token_expires_at')) FROM integrations_hooks WHERE app_id = 'shopify';"
]).decode().strip()
assert hook_ok == "t", f"expected encrypted shopify_refresh_token and expiry metadata, got {hook_ok!r}"

# Because expires_in == 30 (<= 60s window), calling /orders immediately triggers refresh_token exchange!
st, orders_res, _ = req("GET", "/api/v1/accounts/1/integrations/shopify/orders?contact_id=50", headers=H_ADMIN)
assert st == 200 and len(orders_res["orders"]) == 1 and orders_res["orders"][0]["id"] == 777, (st, orders_res)

# Force refresh window again and switch mock to invalid_grant -> 422 reauth error
subprocess.run(["psql", DB_URL, "-c", "UPDATE integrations_hooks SET settings = jsonb_set(settings, '{access_token_expires_at}', to_jsonb(extract(epoch from now())::bigint + 10)) WHERE app_id = 'shopify';"], check=True)
urllib.request.urlopen(urllib.request.Request(SHOPIFY_MOCK + "/__mode/invalid_grant", method="POST", data=b""))
st, reauth, _ = req("GET", "/api/v1/accounts/1/integrations/shopify/orders?contact_id=50", headers=H_ADMIN)
assert st == 422 and reauth["error"] == "Reconnect your Shopify store to continue", (st, reauth)

# 6. Cross-account Help Center Host header isolation regression (#16923)
st, _, _ = req("GET", "/api/v1/accounts/1/portals/foreign-hc/articles", headers={**H_ADMIN, "Host": "evil-foreign.example.com", "X-Forwarded-Host": "evil-foreign.example.com"})
assert st == 404, f"foreign Host header leaked another account portal: {st}"

print("✔ wave14 chatwoot exports, shopify refresh, billing help & HC isolation passed")
PY
