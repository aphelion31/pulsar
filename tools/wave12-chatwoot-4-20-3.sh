#!/usr/bin/env bash
# Wave 12 Parity Integration Test: Chatwoot v4.20.3 upstream sync (1d5c836c8f..12923dfe7b)
# Covers:
# - Idempotent 0009_chatwoot_4_20_3.sql migration (contact_identity_signing_keys,
#   contacts.verified_attributes, mixed-case companies.domain normalization)
# - #16747 CSV company linking (domain URL extraction, derived name, reassignment counts,
#   blank link preservation, invalid company domain -> rejected_rows CSV download)
# - #16851 Keep in_reply_to_external_id on incoming replies across conversations
# - #16914 / #16915 Deterministic created_at+id ordering & pagination on messages endpoints
# - #16918 Help Center custom footer (footer_text, footer_columns validation + API exposure)
# - #16840 Canned responses file attachments (up to 15, account-scoped reuse, message reuse)
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave12.XXXXXXXX)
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
for f in migrations/0001_schema.sql migrations/0002_pulsar_indexes.sql migrations/0003_pulsar_widget_token_floor.sql migrations/0004_pulsar_draft_messages.sql migrations/0005_pulsar_events.sql migrations/0006_data_exports.sql migrations/0007_parity_extras.sql migrations/0008_chatwoot_4_20.sql; do
  psql -h "$work" -U fixture -d postgres -v ON_ERROR_STOP=1 -q -f "$f" >/dev/null
done

export DATABASE_URL="postgres://fixture@localhost/postgres?host=$work"
export STORAGE_DIR="$work/storage"

# Pre-seed mixed-case company domains BEFORE running 0009_chatwoot_4_20_3.sql
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO accounts (id, name, created_at, updated_at) VALUES
  (1, 'Norm A', now(), now()),
  (2, 'Norm B', now(), now());
SELECT setval('accounts_id_seq', 10);

INSERT INTO companies (id, account_id, name, domain, created_at, updated_at) VALUES
  (10, 1, 'UpperFirst', 'MixedCase.Example', now(), now()),
  (11, 1, 'UpperSecond', 'MIXEDCASE.EXAMPLE', now(), now()),
  (20, 2, 'LowerWins', 'already.example', now(), now()),
  (21, 2, 'UpperStays', 'ALREADY.EXAMPLE', now(), now());
SELECT setval('companies_id_seq', 30);
SQL

# Run 0009 TWICE to verify idempotency and one-time domain normalization
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q -f migrations/0009_chatwoot_4_20_3.sql >/dev/null
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q -f migrations/0009_chatwoot_4_20_3.sql >/dev/null

# Reset seeded accounts cleanly so `seed` creates account 1 normally while preserving normalization verification
norm_check=$(psql "$DATABASE_URL" -t -A -c "SELECT id || ':' || domain FROM companies ORDER BY id;" | tr '\n' ',')
[[ "$norm_check" == "10:mixedcase.example,11:MIXEDCASE.EXAMPLE,20:already.example,21:ALREADY.EXAMPLE," ]] || {
  echo "FAIL mixed-case normalization mismatch: $norm_check"; exit 1;
}

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
DELETE FROM companies;
DELETE FROM accounts;
SELECT setval('accounts_id_seq', 1, false);
SELECT setval('companies_id_seq', 1, false);
SQL

cargo build --offline --locked --quiet
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave12 Org' >/dev/null

psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO accounts (id, name, created_at, updated_at) VALUES (2, 'Second Org', now(), now());
SELECT setval('accounts_id_seq', (SELECT MAX(id) FROM accounts));
INSERT INTO users (id, provider, uid, encrypted_password, name, email, confirmed_at, pubsub_token, created_at, updated_at, tokens)
VALUES (2, 'email', 'other@example.com', 'x', 'Other Admin', 'other@example.com', now(), 'tok-other', now(), now(), '{}');
SELECT setval('users_id_seq', 10);
INSERT INTO account_users (account_id, user_id, role, created_at, updated_at) VALUES (2, 2, 1, now(), now());
INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at) VALUES
  ('User', 1, 'wave12-admin-1', now(), now()),
  ('User', 2, 'wave12-admin-2', now(), now());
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

# 1. Schema checks after startup (migration runs again automatically in main.rs)
schema_ok=$(psql "$DATABASE_URL" -t -A -c "SELECT count(*) FROM schema_migrations WHERE version IN ('20261123141421','20261123141424','20261124153923');")
[[ "$schema_ok" == "3" ]] || { echo "FAIL schema_migrations count: $schema_ok"; exit 1; }
col_ok=$(psql "$DATABASE_URL" -t -A -c "SELECT pg_typeof(verified_attributes)::text FROM contacts WHERE false;" || true)
has_col=$(psql "$DATABASE_URL" -t -A -c "SELECT count(*) FROM information_schema.columns WHERE table_name='contacts' AND column_name='verified_attributes';")
[[ "$has_col" == "1" ]] || { echo "FAIL contacts.verified_attributes missing"; exit 1; }
has_tbl=$(psql "$DATABASE_URL" -t -A -c "SELECT count(*) FROM information_schema.tables WHERE table_name='contact_identity_signing_keys';")
[[ "$has_tbl" == "1" ]] || { echo "FAIL contact_identity_signing_keys missing"; exit 1; }

python3 - "$port" "$DATABASE_URL" <<'PY'
import io, json, subprocess, sys, time, urllib.error, urllib.request, uuid

port = sys.argv[1]
db_url = sys.argv[2]
BASE = f"http://127.0.0.1:{port}"
H1 = {"api_access_token": "wave12-admin-1"}
H2 = {"api_access_token": "wave12-admin-2"}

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

def multipart(path, fields, files, headers=None, expect=200):
    boundary = "----PulsarWave12" + uuid.uuid4().hex
    buf = io.BytesIO()
    for k, v in fields:
        buf.write(f"--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n".encode())
    for k, fname, ct, content in files:
        buf.write(
            f"--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"; filename=\"{fname}\"\r\nContent-Type: {ct}\r\n\r\n".encode()
        )
        buf.write(content)
        buf.write(b"\r\n")
    buf.write(f"--{boundary}--\r\n".encode())
    hdrs = dict(headers or {})
    hdrs["Content-Type"] = f"multipart/form-data; boundary={boundary}"
    r = urllib.request.Request(BASE + path, data=buf.getvalue(), method="POST", headers=hdrs)
    try:
        with urllib.request.urlopen(r, timeout=15) as resp:
            raw = resp.read().decode()
            assert resp.status == expect, f"POST {path}: {resp.status} {raw}"
            return json.loads(raw) if raw.lstrip().startswith(("{", "[")) else raw
    except urllib.error.HTTPError as e:
        raw = e.read().decode()
        assert e.code == expect, f"POST {path}: {e.code} {raw}"
        return json.loads(raw) if raw.lstrip().startswith(("{", "[")) else raw

def psql_scalar(sql):
    return subprocess.check_output(["psql", db_url, "-t", "-A", "-c", sql], text=True).strip()

# 2. #16747: CSV company linking + URL extraction + derived name + reassignment + rejected_rows
old_comp, _, _ = req("/api/v1/accounts/1/companies", "POST", {
    "company": {"name": "Old Co", "domain": "old-co.example"}
}, H1, expect=200)
old_comp_id = old_comp["payload"]["id"]

# Invalid company domain should return 400/422 on company create
_, st_bad_dom, _ = req("/api/v1/accounts/1/companies", "POST", {
    "company": {"name": "Bad", "domain": "not a domain"}
}, H1)
assert st_bad_dom in (400, 422), st_bad_dom

# Create existing contact assigned to Old Co first
c_move, _, _ = req("/api/v1/accounts/1/contacts", "POST", {
    "name": "Mover", "email": "mover@example.com"
}, H1, expect=200)
c_move_id = c_move["payload"]["contact"]["id"]
req(f"/api/v1/accounts/1/companies/{old_comp_id}/contacts", "POST", {"contact_id": c_move_id}, H1, expect=200)

c_keep, _, _ = req("/api/v1/accounts/1/contacts", "POST", {
    "name": "Keeper", "email": "keeper@example.com"
}, H1, expect=200)
c_keep_id = c_keep["payload"]["contact"]["id"]
req(f"/api/v1/accounts/1/companies/{old_comp_id}/contacts", "POST", {"contact_id": c_keep_id}, H1, expect=200)

csv1 = "\n".join([
    "name,email,company_name,company_domain",
    "Alice,alice@example.com,North Star,https://North-Star.Example/about",
    "Bob,bob@example.com,,acme-tools.io",
    "Mover,mover@example.com,North Star,north-star.example",
    "Keeper,keeper@example.com,,",
    "BadRow,bad@example.com,Broken Co,invalid domain",
])
imp = multipart(
    "/api/v1/accounts/1/data_imports",
    [("data_type", "contacts"), ("name", "Company Sync")],
    [("import_file", "contacts.csv", "text/csv", csv1.encode())],
    headers=H1,
)
imp_id = imp["id"]
for _ in range(40):
    detail, _, _ = req(f"/api/v1/accounts/1/data_imports/{imp_id}", "GET", None, H1, expect=200)
    if detail["status"] in ("completed", "completed_with_errors", "failed"):
        break
    time.sleep(0.15)
assert detail["status"] == "completed_with_errors", detail
assert detail["stats"]["contacts"]["imported"] == 4, detail
assert detail["stats"]["errors"]["count"] == 1, detail

rej_meta, _, _ = req(f"/api/v1/accounts/1/data_imports/{imp_id}/rejected_rows", "GET", None, H1, expect=200)
rej_path = "/" + rej_meta["download_url"].split("/", 3)[3]
rej_csv, _, _ = req(rej_path, "GET", None, H1, expect=200)
assert "BadRow" in rej_csv and "invalid domain" in rej_csv, rej_csv

assert psql_scalar("SELECT domain FROM companies WHERE name = 'North Star' AND account_id = 1;") == "north-star.example"
assert psql_scalar("SELECT contacts_count FROM companies WHERE name = 'North Star' AND account_id = 1;") == "2"
assert psql_scalar("SELECT name FROM companies WHERE domain = 'acme-tools.io' AND account_id = 1;") == "Acme Tools"
assert psql_scalar(f"SELECT contacts_count FROM companies WHERE id = {old_comp_id};") == "1"
assert psql_scalar(f"SELECT company_id FROM contacts WHERE id = {c_keep_id};") == str(old_comp_id)

# Re-import clean CSV: counts stay stable
csv2 = "\n".join([
    "name,email,company_name,company_domain",
    "Alice,alice@example.com,North Star,north-star.example",
    "Bob,bob@example.com,,acme-tools.io",
])
imp2 = multipart(
    "/api/v1/accounts/1/data_imports",
    [("data_type", "contacts")],
    [("import_file", "contacts2.csv", "text/csv", csv2.encode())],
    headers=H1,
)
for _ in range(40):
    d2, _, _ = req(f"/api/v1/accounts/1/data_imports/{imp2['id']}", "GET", None, H1, expect=200)
    if d2["status"] == "completed":
        break
    time.sleep(0.15)
assert d2["status"] == "completed", d2
assert psql_scalar("SELECT contacts_count FROM companies WHERE name = 'North Star' AND account_id = 1;") == "2"
assert psql_scalar("SELECT contacts_count FROM companies WHERE domain = 'acme-tools.io' AND account_id = 1;") == "1"

# 3. #16851: keep incoming in_reply_to_external_id across conversations; clear outgoing stale ids
api_inbox, _, _ = req("/api/v1/accounts/1/inboxes", "POST", {
    "name": "Wave12 API", "channel": {"type": "api"}
}, H1, expect=200)
conv_a, _, _ = req("/api/v1/accounts/1/conversations", "POST", {
    "inbox_id": api_inbox["id"], "contact_id": c_keep_id
}, H1, expect=200)
conv_b, _, _ = req("/api/v1/accounts/1/conversations", "POST", {
    "inbox_id": api_inbox["id"], "contact_id": c_keep_id
}, H1, expect=200)

req(f"/api/v1/accounts/1/conversations/{conv_a['id']}/messages", "POST", {
    "content": "earlier msg", "message_type": "outgoing", "source_id": "wamid.OLD_1"
}, H1, expect=200)
m_same, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_b['id']}/messages", "POST", {
    "content": "same conv msg", "message_type": "outgoing", "source_id": "wamid.SAME_1"
}, H1, expect=200)

m_cross_in, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_b['id']}/messages", "POST", {
    "content": "quote old",
    "message_type": "incoming",
    "content_attributes": {"in_reply_to_external_id": "wamid.OLD_1"},
}, H1, expect=200)
assert m_cross_in["content_attributes"].get("in_reply_to") is None, m_cross_in
assert m_cross_in["content_attributes"].get("in_reply_to_external_id") == "wamid.OLD_1", m_cross_in

m_cross_out, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_b['id']}/messages", "POST", {
    "content": "out stale quote",
    "message_type": "outgoing",
    "content_attributes": {"in_reply_to_external_id": "wamid.OLD_1"},
}, H1, expect=200)
assert m_cross_out["content_attributes"].get("in_reply_to") is None, m_cross_out
assert m_cross_out["content_attributes"].get("in_reply_to_external_id") is None, m_cross_out

m_same_in, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_b['id']}/messages", "POST", {
    "content": "quote same",
    "message_type": "incoming",
    "content_attributes": {"in_reply_to_external_id": "wamid.SAME_1"},
}, H1, expect=200)
assert m_same_in["content_attributes"].get("in_reply_to") == m_same["id"], m_same_in
assert m_same_in["content_attributes"].get("in_reply_to_external_id") == "wamid.SAME_1", m_same_in

# 4. #16914 / #16915: deterministic same-second ordering & before pagination + oversized before fallback
conv_p, _, _ = req("/api/v1/accounts/1/conversations", "POST", {
    "inbox_id": api_inbox["id"], "contact_id": c_keep_id
}, H1, expect=200)
created_ids = []
for i in range(5):
    m, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_p['id']}/messages", "POST", {
        "content": f"tie-{i}", "message_type": "outgoing"
    }, H1, expect=200)
    created_ids.append(m["id"])

psql_scalar(
    f"UPDATE messages SET created_at = '2026-12-04 00:00:00'::timestamp WHERE id IN ({','.join(str(x) for x in created_ids)});"
)
page_all, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_p['id']}/messages", "GET", None, H1, expect=200)
assert [m["id"] for m in page_all["payload"]] == created_ids, page_all
assert page_all["meta"]["contact"]["id"] == c_keep_id, page_all["meta"]

page_before, _, _ = req(
    f"/api/v1/accounts/1/conversations/{conv_p['id']}/messages?before={created_ids[3]}",
    "GET", None, H1, expect=200
)
assert [m["id"] for m in page_before["payload"]] == created_ids[:3], page_before

page_oversized, _, _ = req(
    f"/api/v1/accounts/1/conversations/{conv_p['id']}/messages?before=999999999999",
    "GET", None, H1, expect=200
)
assert [m["id"] for m in page_oversized["payload"]] == created_ids, page_oversized

# 5. #16918: Help Center custom footer validation & API exposure
portal, _, _ = req("/api/v1/accounts/1/portals", "POST", {
    "portal": {
        "name": "Footer Docs",
        "slug": "footer-docs",
        "config": {
            "allowed_locales": ["en"],
            "default_locale": "en",
            "footer_text": "Copyright Acme",
            "footer_columns": [
                {"name": "Docs", "links": [{"label": "Guide", "url": "https://docs.example.com"}]}
            ],
        },
    }
}, H1, expect=200)
assert portal["config"]["footer_text"] == "Copyright Acme", portal
assert portal["config"]["footer_columns"][0]["links"][0]["label"] == "Guide", portal

pub_portal, _, _ = req("/hc/footer-docs/en.json", "GET", None, None, expect=200)
assert pub_portal["config"]["footer_text"] == "Copyright Acme", pub_portal
assert pub_portal["config"]["footer_columns"][0]["name"] == "Docs", pub_portal

_, st_xss, _ = req("/api/v1/accounts/1/portals/footer-docs", "PATCH", {
    "portal": {"config": {"footer_columns": [{"links": [{"label": "X", "url": "javascript:alert(1)"}]}]}}
}, H1)
assert st_xss in (400, 422), st_xss

_, st_cols, _ = req("/api/v1/accounts/1/portals/footer-docs", "PATCH", {
    "portal": {"config": {"footer_columns": [{"links": []}, {"links": []}, {"links": []}, {"links": []}, {"links": []}]}}
}, H1)
assert st_cols in (400, 422), st_cols

_, st_links, _ = req("/api/v1/accounts/1/portals/footer-docs", "PATCH", {
    "portal": {"config": {"footer_columns": [{"links": [{"label": f"L{i}", "url": "https://example.com"} for i in range(9)]}]}}
}, H1)
assert st_links in (400, 422), st_links

# 6. #16840: Canned response file attachments API + cross-account guard + message attachment reuse
up1 = multipart("/api/v1/accounts/1/upload", [], [("attachment", "guide.txt", "text/plain", b"hello guide")], headers=H1)
up2 = multipart("/api/v1/accounts/2/upload", [], [("attachment", "other.txt", "text/plain", b"secret")], headers=H2)
sig1 = up1["blob_id"]
sig2 = up2["blob_id"]

canned, _, _ = req("/api/v1/accounts/1/canned_responses", "POST", {
    "short_code": "welcome-guide",
    "content": "See attached guide",
    "files": [sig1],
}, H1, expect=200)
assert len(canned["files"]) == 1, canned
assert canned["files"][0]["signed_id"] == sig1, canned
assert canned["files"][0]["filename"] == "guide.txt", canned
canned_id = canned["id"]

canned_list, _, _ = req("/api/v1/accounts/1/canned_responses", "GET", None, H1, expect=200)
assert canned_list[0]["files"][0]["signed_id"] == sig1, canned_list

# PATCH without `files` preserves existing attachments
canned_kept, _, _ = req(f"/api/v1/accounts/1/canned_responses/{canned_id}", "PATCH", {
    "short_code": "welcome-guide",
    "content": "Updated text",
}, H1, expect=200)
assert len(canned_kept["files"]) == 1, canned_kept

# Attach sig2 to an account 2 canned response, then verify account 1 cannot attach it
req("/api/v1/accounts/2/canned_responses", "POST", {
    "short_code": "acct2-owned", "content": "acct2", "files": [sig2]
}, H2, expect=200)
_, st_cross, _ = req("/api/v1/accounts/1/canned_responses", "POST", {
    "short_code": "bad-cross", "content": "nope", "files": [sig2]
}, H1)
assert st_cross in (400, 422), st_cross

# >15 files must be rejected
many_sigs = [
    multipart("/api/v1/accounts/1/upload", [], [("attachment", f"f{i}.txt", "text/plain", b"x")], headers=H1)["blob_id"]
    for i in range(16)
]
_, st_many, _ = req("/api/v1/accounts/1/canned_responses", "POST", {
    "short_code": "too-many", "content": "nope", "files": many_sigs
}, H1)
assert st_many in (400, 422), st_many

# Reuse sig1 (now attached to CannedResponse in account 1) when sending a message in account 1 -> OK
msg_att, _, _ = req(f"/api/v1/accounts/1/conversations/{conv_b['id']}/messages", "POST", {
    "content": "Using canned",
    "message_type": "outgoing",
    "attachments": [sig1],
}, H1, expect=200)
assert len(msg_att.get("attachments", [])) == 1, msg_att

# Account 2 cannot reuse account 1's CannedResponse blob -> 422
acct2_inbox, _, _ = req("/api/v1/accounts/2/inboxes", "POST", {"name": "A2", "channel": {"type": "api"}}, H2, expect=200)
acct2_ct, _, _ = req("/api/v1/accounts/2/contacts", "POST", {"name": "C2", "email": "c2@example.com"}, H2, expect=200)
acct2_conv, _, _ = req("/api/v1/accounts/2/conversations", "POST", {
    "inbox_id": acct2_inbox["id"], "contact_id": acct2_ct["payload"]["contact"]["id"]
}, H2, expect=200)
req(f"/api/v1/accounts/2/conversations/{acct2_conv['id']}/messages", "POST", {
    "content": "Steal blob", "message_type": "outgoing", "attachments": [sig1]
}, H2, expect=422)

# PATCH with files: [] clears attachments
canned_cleared, _, _ = req(f"/api/v1/accounts/1/canned_responses/{canned_id}", "PATCH", {
    "files": [],
}, H1, expect=200)
assert canned_cleared["files"] == [], canned_cleared

print("WAVE 12 CHATWOOT 4.20.3 PARITY CHECKS PASSED")
PY
