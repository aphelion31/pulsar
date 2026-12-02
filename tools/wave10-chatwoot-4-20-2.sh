#!/usr/bin/env bash
# Wave 10 Parity Integration Test: Chatwoot v4.20.2+ upstream sync
# Covers: APP_VERSION=4.20.2, #16887 message_type names & API-inbox guard,
# #16822 Facebook page access token ownership check, #16789 configurable CSAT window,
# #16842 Shopify GraphQL orders, #16804/#16818 Help Center layout/canonical/sitemap/noindex,
# and Google service account credential + Dialogflow region validation.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave10.XXXXXXXX)
chmod 700 "$work"
app_pid=
mock_pid=
cleanup() {
  rc=$?
  if [[ $rc -ne 0 && -f "$work/pulsar.log" ]]; then
    echo "=== pulsar.log ===" >&2
    tail -n 60 "$work/pulsar.log" >&2 || true
    echo "=== mock.log ===" >&2
    tail -n 40 "$work/mock.log" >&2 || true
  fi
  if [[ -n "$app_pid" ]]; then kill "$app_pid" 2>/dev/null || true; wait "$app_pid" 2>/dev/null || true; fi
  if [[ -n "$mock_pid" ]]; then kill "$mock_pid" 2>/dev/null || true; wait "$mock_pid" 2>/dev/null || true; fi
  pg_ctl -D "$work/db" -m fast stop >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

initdb -D "$work/db" -U fixture -A trust --locale=C --encoding=UTF8 >/dev/null
pg_ctl -D "$work/db" -l "$work/postgres.log" -o "-h '' -k $work -c timezone=UTC" start >/dev/null
for f in migrations/0001_schema.sql migrations/0002_pulsar_indexes.sql migrations/0003_pulsar_widget_token_floor.sql migrations/0004_pulsar_draft_messages.sql migrations/0005_pulsar_events.sql migrations/0006_data_exports.sql migrations/0007_parity_extras.sql migrations/0008_chatwoot_4_20.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"
cargo build --offline --locked --quiet

target/debug/pulsar seed admin@example.com 'Password123!' 'Wave10 Org' >/dev/null
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at)
VALUES ('User', 1, 'wave10-admin-token', now(), now());
INSERT INTO installation_configs (name, serialized_value, locked, created_at, updated_at)
VALUES ('ENABLE_SHOPIFY_INTEGRATION', '{"value": true}', false, now(), now())
ON CONFLICT DO NOTHING;
SQL

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
mock_port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')

python3 - "$mock_port" >"$work/mock.log" 2>&1 <<'PY' &
import http.server, json, sys, urllib.parse
mock_port = int(sys.argv[1])

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        p = urllib.parse.urlparse(self.path).path
        qs = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
        tok = qs.get("access_token", [""])[0]
        if p.endswith("/me"):
            if tok == "tok-500":
                self.send_response(500)
                self.end_headers()
                self.wfile.write(b"upstream down")
                return
            if tok == "tok-wrong":
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(json.dumps({"id": "other-page-999"}).encode())
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps({"id": "fb-page-10"}).encode())
            return
        self.send_response(404)
        self.end_headers()

    def do_POST(self):
        ln = int(self.headers.get("Content-Length", 0))
        raw = self.rfile.read(ln).decode()
        p = urllib.parse.urlparse(self.path).path
        if p.endswith("/graphql.json"):
            body = json.loads(raw or "{}")
            q = body.get("variables", {}).get("query", "")
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            if "err@example.com" in q:
                self.wfile.write(json.dumps({"errors": [{"message": "GraphQL failure"}]}).encode())
                return
            self.wfile.write(json.dumps({
                "data": {
                    "customers": {
                        "edges": [{
                            "node": {
                                "orders": {
                                    "edges": [{
                                        "node": {
                                            "legacyResourceId": "8801",
                                            "name": "#8801",
                                            "createdAt": "2026-11-28T00:00:00Z",
                                            "currencyCode": "USD",
                                            "displayFinancialStatus": "PAID",
                                            "displayFulfillmentStatus": "PARTIALLY_FULFILLED",
                                            "totalPriceSet": {"shopMoney": {"amount": "99.00", "currencyCode": "USD"}}
                                        }
                                    }]
                                }
                            }
                        }]
                    }
                }
            }).encode())
            return
        self.send_response(404)
        self.end_headers()

http.server.HTTPServer(("127.0.0.1", mock_port), H).serve_forever()
PY
mock_pid=$!

export BIND="127.0.0.1:$port"
export FRONTEND_URL="http://127.0.0.1:$port"
export META_GRAPH_API_URL="http://127.0.0.1:$mock_port"
export SHOPIFY_API_URL="http://127.0.0.1:$mock_port"
export ACTIVE_RECORD_ENCRYPTION_PRIMARY_KEY="wave10primary"
export ACTIVE_RECORD_ENCRYPTION_DETERMINISTIC_KEY="wave10deterministic"
export ACTIVE_RECORD_ENCRYPTION_KEY_DERIVATION_SALT="wave10salt"

target/debug/pulsar >"$work/pulsar.log" 2>&1 &
app_pid=$!

for _ in $(seq 1 40); do
  if curl -sf "http://127.0.0.1:$port/health" >/dev/null 2>&1; then break; fi
  sleep 0.25
done

python3 - "$port" "$DATABASE_URL" <<'PY'
import json, subprocess, sys, urllib.error, urllib.request

port = sys.argv[1]
db_url = sys.argv[2]
BASE = f"http://127.0.0.1:{port}"
H_ADMIN = {"api_access_token": "wave10-admin-token"}

def req(path, method="GET", body=None, headers=None, expect=None):
    hdrs = dict(headers or {})
    data = None
    if body is not None:
        data = json.dumps(body).encode()
        hdrs.setdefault("Content-Type", "application/json")
    r = urllib.request.Request(BASE + path, data=data, method=method, headers=hdrs)
    try:
        with urllib.request.urlopen(r, timeout=10) as resp:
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

# 1. /api health/metadata
api_info, _, _ = req("/api", expect=200)
assert api_info["app"] == "pulsar", api_info

# 2. #16887: message_type names only + incoming only allowed in Channel::Api
web_inbox, _, _ = req("/api/v1/accounts/1/inboxes", "POST", {
    "name": "Web Inbox",
    "channel": {"type": "web_widget", "website_url": "https://example.com"}
}, H_ADMIN, expect=200)
api_inbox, _, _ = req("/api/v1/accounts/1/inboxes", "POST", {
    "name": "API Inbox",
    "channel": {"type": "api"}
}, H_ADMIN, expect=200)

ct1, _, _ = req("/api/v1/accounts/1/contacts", "POST", {"name": "Msg Contact", "email": "ok@example.com"}, H_ADMIN, expect=200)
ct1_id = ct1["payload"]["contact"]["id"]
web_conv, _, _ = req("/api/v1/accounts/1/conversations", "POST", {"inbox_id": web_inbox["id"], "contact_id": ct1_id}, H_ADMIN, expect=200)
api_conv, _, _ = req("/api/v1/accounts/1/conversations", "POST", {"inbox_id": api_inbox["id"], "contact_id": ct1_id}, H_ADMIN, expect=200)

req(f"/api/v1/accounts/1/conversations/{api_conv['id']}/messages", "POST", {"content": "num", "message_type": 1}, H_ADMIN, expect=422)
req(f"/api/v1/accounts/1/conversations/{web_conv['id']}/messages", "POST", {"content": "in-web", "message_type": "incoming"}, H_ADMIN, expect=422)
m_api, _, _ = req(f"/api/v1/accounts/1/conversations/{api_conv['id']}/messages", "POST", {"content": "in-api", "message_type": "incoming"}, H_ADMIN, expect=200)
assert m_api["message_type"] == 0

# 3. #16822: Facebook page token ownership check
req("/api/v1/accounts/1/callbacks/register_facebook_page", "POST", {
    "page_id": "fb-page-10", "user_access_token": "u1", "page_access_token": "tok-wrong"
}, H_ADMIN, expect=422)
req("/api/v1/accounts/1/callbacks/register_facebook_page", "POST", {
    "page_id": "fb-page-10", "user_access_token": "u1", "page_access_token": "tok-500"
}, H_ADMIN, expect=503)
fb_ok, _, _ = req("/api/v1/accounts/1/callbacks/register_facebook_page", "POST", {
    "page_id": "fb-page-10", "user_access_token": "u1", "page_access_token": "tok-good", "inbox_name": "FB OK"
}, H_ADMIN, expect=200)
assert fb_ok["name"] == "FB OK"

# 4. #16789: Configurable CSAT response window
req(f"/api/v1/accounts/1/inboxes/{web_inbox['id']}", "PATCH", {"csat_config": {"response_window_days": 0}}, H_ADMIN, expect=422)
req(f"/api/v1/accounts/1/inboxes/{web_inbox['id']}", "PATCH", {"csat_config": {"response_window_days": 1.5}}, H_ADMIN, expect=422)
req(f"/api/v1/accounts/1/inboxes/{web_inbox['id']}", "PATCH", {"csat_config": {"response_window_days": "7"}}, H_ADMIN, expect=422)
upd_inb, _, _ = req(f"/api/v1/accounts/1/inboxes/{web_inbox['id']}", "PATCH", {"csat_config": {"response_window_days": 1}}, H_ADMIN, expect=200)
assert upd_inb["csat_config"]["response_window_days"] == 1

# Insert an aged CSAT message (> 1 day old) and test public_api csat_survey expiry
subprocess.run([
    "psql", db_url, "-v", "ON_ERROR_STOP=1", "-q", "-c",
    f"INSERT INTO messages (content, account_id, inbox_id, conversation_id, message_type, private, status, content_type, created_at, updated_at) "
    f"VALUES ('Rate us', 1, {web_inbox['id']}, (SELECT id FROM conversations WHERE display_id = {web_conv['id']}), 3, false, 0, 9, now() - interval '2 days', now() - interval '2 days');"
], check=True)
conv_uuid = subprocess.check_output([
    "psql", db_url, "-qtAX", "-c",
    f"SELECT uuid FROM conversations WHERE display_id = {web_conv['id']}"
]).decode().strip()
csat_err, _, _ = req(f"/public/api/v1/csat_survey/{conv_uuid}", "PATCH", {
    "message": {"submitted_values": {"csat_survey_response": {"rating": 5}}}
}, expect=422)
assert csat_err["error_code"] == "csat_survey_expired", csat_err

# 5. #16842: Shopify GraphQL orders + GraphQL error -> 422
subprocess.run([
    "psql", db_url, "-v", "ON_ERROR_STOP=1", "-q", "-c",
    "INSERT INTO integrations_hooks (account_id, app_id, status, hook_type, reference_id, access_token, settings, created_at, updated_at) "
    "VALUES (1, 'shopify', 1, 0, 'demo.myshopify.com', 'shpat_wave10', '{\"shop_domain\":\"demo.myshopify.com\"}', now(), now());"
], check=True)
orders_ok, _, _ = req(f"/api/v1/accounts/1/integrations/shopify/orders?contact_id={ct1_id}", "GET", None, H_ADMIN, expect=200)
assert len(orders_ok["orders"]) == 1
assert orders_ok["orders"][0]["id"] == 8801
assert orders_ok["orders"][0]["fulfillment_status"] == "partial"

ct_err, _, _ = req("/api/v1/accounts/1/contacts", "POST", {"name": "Err Contact", "email": "err@example.com"}, H_ADMIN, expect=200)
ct_err_id = ct_err["payload"]["contact"]["id"]
req(f"/api/v1/accounts/1/integrations/shopify/orders?contact_id={ct_err_id}", "GET", None, H_ADMIN, expect=422)

# 6. #16804 / #16818: Help Center default layout = documentation, canonical_url, Link header, X-Robots-Tag: noindex, sitemap filter
portal, _, _ = req("/api/v1/accounts/1/portals", "POST", {
    "portal": {"name": "Docs", "slug": "docs-w10", "config": {"allowed_locales": ["en", "es"], "draft_locales": ["es"]}}
}, H_ADMIN, expect=200)
assert portal["config"]["layout"] == "documentation", portal

art_pub, _, _ = req("/api/v1/accounts/1/portals/docs-w10/articles", "POST", {
    "article": {"title": "Public Guide", "slug": "public-guide", "content": "hello", "locale": "en", "status": 1, "author_id": 1}
}, H_ADMIN, expect=200)
art_noindex, _, _ = req("/api/v1/accounts/1/portals/docs-w10/articles", "POST", {
    "article": {"title": "Hidden Guide", "slug": "hidden-guide", "content": "secret", "locale": "en", "status": 1, "author_id": 1, "meta": {"noindex": True}}
}, H_ADMIN, expect=200)
art_draft_loc, _, _ = req("/api/v1/accounts/1/portals/docs-w10/articles", "POST", {
    "article": {"title": "Spanish Draft", "slug": "spanish-draft", "content": "hola", "locale": "es", "status": 1, "author_id": 1}
}, H_ADMIN, expect=200)

p_pub, _, p_hdrs = req("/hc/docs-w10/en.json", expect=200)
assert p_pub["canonical_url"] == f"{BASE}/hc/docs-w10/en"
assert "rel=\"canonical\"" in p_hdrs.get("Link", p_hdrs.get("link", ""))

a_pub, _, a_hdrs = req("/hc/docs-w10/articles/public-guide.json", expect=200)
assert a_pub["canonical_url"] == f"{BASE}/hc/docs-w10/articles/public-guide"
assert "rel=\"canonical\"" in a_hdrs.get("Link", a_hdrs.get("link", ""))

a_ni, _, a_ni_hdrs = req("/hc/docs-w10/articles/hidden-guide.json", expect=200)
assert a_ni["canonical_url"] is None
assert a_ni_hdrs.get("x-robots-tag", a_ni_hdrs.get("X-Robots-Tag")) == "noindex"

_, _, s_hdrs = req("/hc/docs-w10/en/search?query=Public", expect=200)
assert s_hdrs.get("x-robots-tag", s_hdrs.get("X-Robots-Tag")) == "noindex"

sitemap_xml, _, _ = req("/hc/docs-w10/sitemap.xml", expect=200)
assert "public-guide" in sitemap_xml
assert "hidden-guide" not in sitemap_xml
assert "spanish-draft" not in sitemap_xml

# 7. Google service account validation + Dialogflow regional endpoint
req("/api/v1/accounts/1/integrations/hooks", "POST", {
    "hook": {"app_id": "google_translate", "settings": {
        "project_id": "p1",
        "credentials": {
            "type": "service_account", "project_id": "p1", "client_email": "b@p1.iam.gserviceaccount.com",
            "private_key": "k", "token_uri": "http://169.254.169.254/latest"
        }
    }}
}, H_ADMIN, expect=422)

req("/api/v1/accounts/1/integrations/hooks", "POST", {
    "hook": {"app_id": "dialogflow", "inbox_id": web_inbox["id"], "settings": {"project_id": "df1", "region": "us-bad-1"}}
}, H_ADMIN, expect=422)

req("/api/v1/accounts/1/integrations/hooks", "POST", {
    "hook": {"app_id": "dialogflow", "inbox_id": web_inbox["id"], "settings": {
        "project_id": "df1", "region": "europe-west1",
        "credentials": {
            "type": "service_account", "project_id": "df1", "client_email": "df@df1.iam.gserviceaccount.com",
            "private_key": "k", "token_uri": "https://oauth2.googleapis.com/token"
        }
    }}
}, H_ADMIN, expect=200)

# 8. #16825: One-pass conversation message summary loader across all 5 list endpoints
ct_sum, _, _ = req("/api/v1/accounts/1/contacts", "POST", {"name": "Summary Contact", "email": "summary@example.com"}, H_ADMIN, expect=200)
ct_sum_id = ct_sum["payload"]["contact"]["id"]
comp_res, _, _ = req("/api/v1/accounts/1/companies", "POST", {"company": {"name": "Summary Corp", "domain": "summary.test"}}, H_ADMIN, expect=200)
comp_id = comp_res.get("payload", comp_res)["id"]
req(f"/api/v1/accounts/1/companies/{comp_id}/contacts", "POST", {"contact_id": ct_sum_id}, H_ADMIN, expect=200)

c_old, _, _ = req("/api/v1/accounts/1/conversations", "POST", {"inbox_id": api_inbox["id"], "contact_id": ct_sum_id}, H_ADMIN, expect=200)
c_mid, _, _ = req("/api/v1/accounts/1/conversations", "POST", {"inbox_id": api_inbox["id"], "contact_id": ct_sum_id}, H_ADMIN, expect=200)
c_new, _, _ = req("/api/v1/accounts/1/conversations", "POST", {"inbox_id": api_inbox["id"], "contact_id": ct_sum_id}, H_ADMIN, expect=200)

# Populate c_mid with 12 incoming messages (>10 cap -> unread_count == 10) + outgoing + trailing activity
for i in range(12):
    req(f"/api/v1/accounts/1/conversations/{c_mid['id']}/messages", "POST", {"content": f"in-{i}", "message_type": "incoming"}, H_ADMIN, expect=200)
req(f"/api/v1/accounts/1/conversations/{c_mid['id']}/messages", "POST", {"content": "sum_needle_reply", "message_type": "outgoing"}, H_ADMIN, expect=200)
req(f"/api/v1/accounts/1/conversations/{c_mid['id']}/messages", "POST", {"content": "Status updated by system", "message_type": "activity"}, H_ADMIN, expect=200)

# Populate c_new with outgoing message only (last_message == last_non_activity_message, agent_last_seen_at IS NULL -> 0 unread)
req(f"/api/v1/accounts/1/conversations/{c_new['id']}/messages", "POST", {"content": "sum_needle_only", "message_type": "outgoing"}, H_ADMIN, expect=200)

def check_summary(conv):
    cid = conv["id"]
    if cid == c_mid["id"]:
        assert conv["unread_count"] == 10, conv
        assert conv["messages"][0]["content"] == "Status updated by system", conv["messages"]
        assert conv["last_non_activity_message"]["content"] == "sum_needle_reply", conv["last_non_activity_message"]
    elif cid == c_new["id"]:
        assert conv["unread_count"] == 0, conv
        assert conv["messages"][0]["content"] == "sum_needle_only", conv["messages"]
        assert conv["last_non_activity_message"]["id"] == conv["messages"][0]["id"], conv

idx_res, _, _ = req("/api/v1/accounts/1/conversations?status=all&assignee_type=all", "GET", None, H_ADMIN, expect=200)
for conv in idx_res["data"]["payload"]:
    check_summary(conv)

srch_res, _, _ = req("/api/v1/accounts/1/conversations/search?q=sum_needle", "GET", None, H_ADMIN, expect=200)
assert len(srch_res["payload"]) >= 2, srch_res
for conv in srch_res["payload"]:
    check_summary(conv)

flt_res, _, _ = req("/api/v1/accounts/1/conversations/filter", "POST", {
    "payload": [{"attribute_key": "inbox_id", "filter_operator": "equal_to", "values": [api_inbox["id"]], "query_operator": None}]
}, H_ADMIN, expect=200)
for conv in flt_res["payload"]:
    check_summary(conv)

ct_convs, _, _ = req(f"/api/v1/accounts/1/contacts/{ct_sum_id}/conversations", "GET", None, H_ADMIN, expect=200)
assert len(ct_convs["payload"]) == 3, ct_convs
for conv in ct_convs["payload"]:
    check_summary(conv)

ct_neigh, _, _ = req(f"/api/v1/accounts/1/contacts/{ct_sum_id}/conversations?conversation_id={c_mid['id']}", "GET", None, H_ADMIN, expect=200)
assert [x["id"] for x in ct_neigh["payload"]] == [c_old["id"], c_mid["id"], c_new["id"]], ct_neigh

comp_convs, _, _ = req(f"/api/v1/accounts/1/companies/{comp_id}/conversations", "GET", None, H_ADMIN, expect=200)
assert len(comp_convs["payload"]) == 3, comp_convs
for conv in comp_convs["payload"]:
    check_summary(conv)

print("WAVE 10 CHATWOOT 4.20.2 PARITY CHECKS PASSED")
PY
