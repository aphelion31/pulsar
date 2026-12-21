#!/usr/bin/env bash
# Wave 20 Parity Integration Test:
# - #16653 Slack webhook fail-closed when SLACK_SIGNING_SECRET missing
# - #17079 Public CSAT survey returns only {rating, feedback_message}
# - #17095 Invalid message_type error lists value & allowed names; API-inbox guard
# - #17093 Skip thumbnail URLs for TIFF/BMP/ICO/PSD attachments
# - #16835 Same-portal validation for Help Center categories & articles (422)
# - #16159 Help Center portal password protection, unlock rate limit, cookie rotation, inbox/widget guard
# - #16780 / #17002 / #17003 Verified contact attribute merge precedence & session clearing
# - #16801 / #16802 Captain agent_reply_draft feature flag & 202 async reply suggestion
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d "${TMPDIR:-/tmp}/pulsar-wave20.XXXXXXXX")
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
for f in migrations/*.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"
mkdir -p "$STORAGE_DIR"

cargo build --offline --locked --quiet
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave20 Org' >/dev/null

port=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
export BIND="127.0.0.1:$port"
export FRONTEND_URL="http://127.0.0.1:$port"
target/debug/pulsar >"$work/pulsar.log" 2>&1 &
app_pid=$!

for _ in $(seq 1 60); do
  if curl -sf "http://127.0.0.1:$port/api" >/dev/null 2>&1; then break; fi
  sleep 0.25
done

python3 - "$port" "$DATABASE_URL" <<'PY'
import hashlib, json, subprocess, sys, urllib.error, urllib.parse, urllib.request

PORT, db_url = sys.argv[1], sys.argv[2]
BASE = f"http://127.0.0.1:{PORT}"


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


opener = urllib.request.build_opener(NoRedirect)


def call(method, path, body=None, headers=None, raw_bytes=None, content_type="application/json"):
    h = dict(headers or {})
    data = raw_bytes
    if body is not None:
        h.setdefault("Content-Type", content_type)
        data = json.dumps(body).encode()
    elif raw_bytes is not None:
        h.setdefault("Content-Type", content_type)
    req = urllib.request.Request(f"{BASE}{path}", data=data, headers=h, method=method)
    try:
        with opener.open(req) as r:
            return r.status, r.headers, r.read()
    except urllib.error.HTTPError as e:
        return e.code, e.headers, e.read()


def sql(query):
    out = subprocess.run(
        ["psql", db_url, "-tAc", query], check=True, capture_output=True, text=True
    )
    return out.stdout.strip()


def check(cond, label):
    if not cond:
        raise AssertionError(f"FAIL: {label}")
    print(f"PASS: {label}")


# 1. Sign in as admin
st, hdrs, raw = call("POST", "/auth/sign_in", {"email": "admin@example.com", "password": "Password123!"})
check(st == 200, f"admin sign_in ({st})")
auth = {
    "access-token": hdrs["access-token"],
    "client": hdrs["client"],
    "uid": hdrs["uid"],
}

# 2. #16653 Slack webhook fail-closed when SLACK_SIGNING_SECRET is empty
st, _, _ = call("POST", "/api/v1/integrations/webhooks", {"type": "url_verification", "challenge": "abc"})
check(st == 401, f"#16653 slack webhook rejected without SLACK_SIGNING_SECRET ({st})")

# 3. #17095 Invalid message_type error message & API inbox guard
st, _, raw = call("POST", "/api/v1/accounts/1/inboxes", {"name": "Web1", "channel": {"type": "web_widget", "website_url": "https://example.com"}}, auth)
check(st == 200, f"create web inbox ({st})")
web_inbox_id = json.loads(raw)["id"]

sql("""
INSERT INTO contacts (account_id, name, created_at, updated_at) VALUES (1, 'Visitor', now(), now());
INSERT INTO contact_inboxes (contact_id, inbox_id, source_id, hmac_verified, created_at, updated_at)
VALUES ((SELECT max(id) FROM contacts), %s, 'src-msg-type', true, now(), now());
INSERT INTO conversations (account_id, inbox_id, contact_id, contact_inbox_id, display_id, status, created_at, updated_at)
VALUES (1, %s, (SELECT max(id) FROM contacts), (SELECT max(id) FROM contact_inboxes), 1, 0, now(), now());
""" % (web_inbox_id, web_inbox_id))

st, _, raw = call("POST", "/api/v1/accounts/1/conversations/1/messages", {"content": "hi", "message_type": 0}, auth)
check(st == 422, f"#17095 numeric message_type=0 returns 422 ({st})")
err = json.loads(raw).get("error") or json.loads(raw).get("message") or raw.decode()
check('Invalid message_type "0". Use one of: outgoing, incoming.' in err, f"#17095 error message ({err})")

st, _, raw = call("POST", "/api/v1/accounts/1/conversations/1/messages", {"content": "hi", "message_type": "incoming"}, auth)
check(st == 422, f"#17095 incoming on non-API inbox returns 422 ({st})")
err = json.loads(raw).get("error") or json.loads(raw).get("message") or raw.decode()
check('message_type "incoming" is only allowed in API inboxes.' in err, f"#17095 incoming API-only msg ({err})")

# 4. #17079 Public CSAT survey returns only {rating, feedback_message}
conv_uuid = sql("SELECT uuid FROM conversations WHERE display_id = 1;")
sql("""
INSERT INTO messages (content, account_id, inbox_id, conversation_id, message_type, content_type, created_at, updated_at)
VALUES ('Rate us', 1, %s, (SELECT id FROM conversations WHERE display_id = 1), 3, 9, now(), now());
INSERT INTO csat_survey_responses (account_id, conversation_id, message_id, rating, feedback_message, contact_id, assigned_agent_id, created_at, updated_at)
VALUES (1, (SELECT id FROM conversations WHERE display_id = 1), (SELECT max(id) FROM messages), 5, 'Great!', (SELECT max(id) FROM contacts), 1, now(), now());
""" % web_inbox_id)
st, _, raw = call("GET", f"/public/api/v1/csat_survey/{conv_uuid}")
check(st == 200, f"#17079 GET public CSAT survey ({st})")
csat = json.loads(raw).get("csat_survey_response") or {}
check(set(csat.keys()) == {"rating", "feedback_message"}, f"#17079 minimal CSAT keys ({csat})")

# 4b. #17093 TIFF attachment skips thumb_url while staying downloadable via data_url
sql("""
INSERT INTO active_storage_blobs (key, filename, content_type, metadata, service_name, byte_size, checksum, created_at)
VALUES ('tiff-key-wave20', 'scan.tiff', 'image/tiff', '{}', 'local', 12, 'abc=', now());
INSERT INTO attachments (file_type, account_id, message_id, created_at, updated_at)
VALUES (0, 1, (SELECT max(id) FROM messages), now(), now());
INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at)
VALUES ('file', 'Attachment', (SELECT max(id) FROM attachments), (SELECT max(id) FROM active_storage_blobs), now());
""")
st, _, raw = call("GET", "/api/v1/accounts/1/conversations/1/messages", headers=auth)
check(st == 200, f"#17093 GET messages for attachment check ({st})")
atts = [a for m in json.loads(raw).get("payload", []) for a in (m.get("attachments") or []) if a.get("file_type") == "image"]
check(len(atts) == 1 and atts[0]["thumb_url"] == "" and bool(atts[0]["data_url"]), f"#17093 TIFF attachment omits thumb_url ({atts})")

# 5. #16835 Same-portal category/article validation + #16159 Password-protected portal
st, _, _ = call("POST", "/api/v1/accounts/1/portals", {"portal": {"name": "Portal A", "slug": "portal-a", "config": {"allowed_locales": ["en"]}}}, auth)
check(st == 200, "create portal-a")
st, _, _ = call("POST", "/api/v1/accounts/1/portals", {"portal": {"name": "Portal B", "slug": "portal-b", "config": {"allowed_locales": ["en"]}}}, auth)
check(st == 200, "create portal-b")

st, _, raw = call("POST", "/api/v1/accounts/1/portals/portal-a/categories", {"category": {"name": "Cat A", "slug": "cat-a", "locale": "en"}}, auth)
check(st == 200, "create cat-a")
cat_a_id = json.loads(raw)["payload"]["id"]

st, _, raw = call("POST", "/api/v1/accounts/1/portals/portal-b/articles", {"article": {"title": "Cross", "content": "Body", "author_id": 1, "category_id": cat_a_id, "status": "published"}}, auth)
check(st == 422, f"#16835 cross-portal category_id on article rejected 422 ({st})")

# Link portal-a to inbox -> password protection must fail with 422
portal_a_id = int(sql("SELECT id FROM portals WHERE slug = 'portal-a';"))
st, _, _ = call("PATCH", f"/api/v1/accounts/1/inboxes/{web_inbox_id}", {"portal_id": portal_a_id}, auth)
check(st == 200, f"link portal-a to inbox ({st})")

st, _, raw = call("PATCH", "/api/v1/accounts/1/portals/portal-a", {"portal": {"password": "secret", "config": {"visibility": "private_with_password"}}}, auth)
check(st == 422 and "inboxes" in raw.decode().lower(), f"#16159 password protect linked portal rejected 422 ({st})")

# Try password protecting unlinked portal-b without password -> 422
st, _, _ = call("PATCH", "/api/v1/accounts/1/portals/portal-b", {"portal": {"config": {"visibility": "private_with_password"}}}, auth)
check(st == 422, f"#16159 missing initial password rejected 422 ({st})")

# Set password on portal-b -> 200, create an article inside it
st, _, raw = call("PATCH", "/api/v1/accounts/1/portals/portal-b", {"portal": {"password": "open-sesame", "config": {"visibility": "private_with_password"}}}, auth)
check(st == 200 and json.loads(raw)["config"]["visibility"] == "private_with_password", f"#16159 set password on portal-b ({st})")

# Linking inbox to password-protected portal-b -> 422
portal_b_id = int(sql("SELECT id FROM portals WHERE slug = 'portal-b';"))
st, _, _ = call("PATCH", f"/api/v1/accounts/1/inboxes/{web_inbox_id}", {"portal_id": portal_b_id}, auth)
check(st == 422, f"#16159 linking inbox to password-protected portal rejected 422 ({st})")

# Unauthenticated GET /hc/portal-b/en -> 401 + noindex
st, hdrs, _ = call("GET", "/hc/portal-b/en", headers={"Accept": "application/json"})
check(st == 401 and "noindex" in (hdrs.get("x-robots-tag") or ""), f"#16159 locked portal returns 401 + noindex ({st})")

# Wrong password -> 422
body = urllib.parse.urlencode({"password": "wrong", "return_to": "/hc/portal-b/en"}).encode()
st, _, _ = call("POST", "/hc/portal-b/unlock", raw_bytes=body, content_type="application/x-www-form-urlencoded", headers={"Accept": "application/json"})
check(st == 422, f"#16159 wrong password returns 422 ({st})")

# Right password -> 302/200 + Set-Cookie, unlocks /hc/portal-b/en
body = urllib.parse.urlencode({"password": "open-sesame", "return_to": "/hc/portal-b/en"}).encode()
st, hdrs, _ = call("POST", "/hc/portal-b/unlock", raw_bytes=body, content_type="application/x-www-form-urlencoded", headers={"Accept": "application/json"})
check(st == 200, f"#16159 correct password unlocks ({st})")
cookie_hdr = hdrs.get("set-cookie") or ""
cookie_kv = cookie_hdr.split(";", 1)[0]
check(cookie_kv.startswith(f"portal_access_{portal_b_id}="), f"#16159 sets portal_access cookie ({cookie_kv[:24]}...)")

st, _, _ = call("GET", "/hc/portal-b/en", headers={"Cookie": cookie_kv, "Accept": "application/json"})
check(st == 200, f"#16159 unlocked portal serves content with valid cookie ({st})")

# Rotate password -> old cookie must become invalid (401)
st, _, _ = call("PATCH", "/api/v1/accounts/1/portals/portal-b", {"portal": {"password": "new-password", "config": {"visibility": "private_with_password"}}}, auth)
check(st == 200, "rotate portal password")
st, _, _ = call("GET", "/hc/portal-b/en", headers={"Cookie": cookie_kv, "Accept": "application/json"})
check(st == 401, f"#16159 password rotation invalidates existing cookie ({st})")

# 6. #16780 / #17002 Verified contact merge & session clearing
digest = hashlib.sha256(b"jwt-id-1").hexdigest()
marks_json = json.dumps({"identifier": {"source": "jwt", "digest": digest}})
sql("""
INSERT INTO contacts (account_id, name, email, identifier, verified_attributes, created_at, updated_at)
VALUES
  (1, 'Base JWT', 'base@example.com', 'jwt-id-1', '%s'::jsonb, now(), now()),
  (1, 'Mergee', 'mergee@example.com', 'other-id', '{}'::jsonb, now(), now());
INSERT INTO contact_inboxes (contact_id, inbox_id, source_id, hmac_verified, created_at, updated_at)
VALUES
  ((SELECT id FROM contacts WHERE identifier = 'jwt-id-1'), %s, 'ci-base', true, now(), now()),
  ((SELECT id FROM contacts WHERE identifier = 'other-id'), %s, 'ci-mergee', true, now(), now());
""" % (marks_json, web_inbox_id, web_inbox_id))
# Give the base session a token proof, and put the legacy session in a different inbox.
sql("UPDATE contact_inboxes SET verified_identifier = 'jwt-id-1' WHERE source_id = 'ci-base';")
st, _, raw = call("POST", "/api/v1/accounts/1/inboxes", {"name": "API2", "channel": {"type": "api"}}, auth)
check(st == 200, "create second inbox for merge session test")
api2_id = json.loads(raw)["id"]
sql(f"UPDATE contact_inboxes SET inbox_id = {api2_id} WHERE source_id = 'ci-mergee';")

base_cid = int(sql("SELECT id FROM contacts WHERE identifier = 'jwt-id-1';"))
mergee_cid = int(sql("SELECT id FROM contacts WHERE identifier = 'other-id';"))
st, _, _ = call("POST", "/api/v1/accounts/1/actions/contact_merge", {"base_contact_id": base_cid, "mergee_contact_id": mergee_cid}, auth)
check(st == 200, f"#17002 contact merge ({st})")
base_verified = sql("SELECT pulsar_session_verified(ci.verified_identifier, ci.hmac_verified, c.identifier, c.verified_attributes) FROM contact_inboxes ci JOIN contacts c ON c.id = ci.contact_id WHERE ci.source_id = 'ci-base';")
mergee_verified = sql("SELECT hmac_verified FROM contact_inboxes WHERE source_id = 'ci-mergee';")
check(base_verified == "t" and mergee_verified == "f", f"#17002 base CI stays verified and mergee CI cleared (base={base_verified}, mergee={mergee_verified})")

# 7. #16801 / #16802 Captain agent_reply_draft feature flag & 202 async
sql("INSERT INTO account_users (account_id, user_id, role, created_at, updated_at) VALUES (1, 1, 1, now(), now()) ON CONFLICT DO NOTHING;")
import pathlib
features = json.loads(pathlib.Path("features.json").read_text())
ext_idx = [f["name"] for f in features if f.get("column") == "feature_flags_ext_1"].index("captain_agent_reply_draft")
sql(f"UPDATE accounts SET feature_flags_ext_1 = COALESCE(feature_flags_ext_1, 0) | (1::bigint << {ext_idx}) WHERE id = 1;")

st, _, raw = call("POST", "/api/v1/accounts/1/captain/tasks/reply_suggestion", {"conversation_display_id": 1, "async": True}, auth)
check(st == 202 and "request_id" in json.loads(raw), f"#16802 async reply_suggestion returns 202 + request_id ({st})")

print("ALL WAVE 20 CHECKS PASSED")
PY
