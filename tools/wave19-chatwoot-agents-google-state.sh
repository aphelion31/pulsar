#!/usr/bin/env bash
# Wave 19 Parity Integration Test: agent name kept across accounts on update (Chatwoot #16927 / 69a4c3ad06)
# and Google sign in state bound to the browser that started it (Chatwoot #16878 / 2f3b619555).
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d "${TMPDIR:-/tmp}/pulsar-wave19.XXXXXXXX")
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
target/debug/pulsar seed admin@example.com 'Password123!' 'Wave19 Org' >/dev/null

# A second account, so one agent can belong to two accounts.
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q -c "INSERT INTO accounts (id, name, created_at, updated_at) VALUES (2, 'Wave19 Second', now(), now());"

port=$(python3 -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()")
export BIND="127.0.0.1:$port"
export FRONTEND_URL="http://127.0.0.1:$port"
export GOOGLE_OAUTH_CLIENT_ID="test-google-client"
export GOOGLE_OAUTH_CLIENT_SECRET="test-google-secret"
# Unreachable token endpoints: a callback that passes the state check fails at the token exchange.
export GOOGLE_OAUTH_TOKEN_URL="http://127.0.0.1:9/token"
export GOOGLE_OAUTH_USERINFO_URL="http://127.0.0.1:9/userinfo"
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


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


opener = urllib.request.build_opener(NoRedirect)


def call(method, path, body=None, headers=None):
    h = {"Content-Type": "application/json", **(headers or {})}
    data = json.dumps(body).encode() if body is not None else None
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
    print(("PASS " if cond else "FAIL ") + label)
    if not cond:
        raise SystemExit(1)


# --- agent name rule -------------------------------------------------------
status, hdrs, body = call("POST", "/auth/sign_in", {"email": "admin@example.com", "password": "Password123!"})
check(status == 200, "admin signs in")
auth = {
    "access-token": hdrs["access-token"],
    "client": hdrs["client"],
    "uid": hdrs["uid"],
}

status, _, body = call(
    "POST", "/api/v1/accounts/1/agents",
    {"agent": {"name": "Ana", "email": "ana@example.com", "role": "agent"}}, auth,
)
check(status == 200, "create agent Ana in account 1")
ana = json.loads(body)["id"]

sql(f"INSERT INTO account_users (account_id, user_id, role, created_at, updated_at) VALUES (2, {ana}, 0, now(), now())")

status, _, body = call(
    "PUT", f"/api/v1/accounts/1/agents/{ana}",
    {"name": "Bima", "role": "administrator", "availability": "busy"}, auth,
)
check(status == 422, "renaming a shared agent is rejected with 422")
check(
    json.loads(body)["error"]
    == "This agent belongs to multiple accounts. Their name can only be changed from their profile.",
    "rejection carries the upstream message",
)
state = sql(
    f"SELECT u.name || '|' || au.role || '|' || au.availability FROM users u "
    f"JOIN account_users au ON au.user_id = u.id AND au.account_id = 1 WHERE u.id = {ana}"
)
check(state == "Ana|0|0", "rejected rename applies nothing (name, role and availability unchanged)")

status, _, body = call(
    "PUT", f"/api/v1/accounts/1/agents/{ana}",
    {"name": "Ana", "role": "administrator", "availability": "busy"}, auth,
)
check(status == 200, "unchanged name still updates role and availability")
check(sql(f"SELECT availability FROM account_users WHERE account_id = 1 AND user_id = {ana}") == "2", "stored availability updated to busy")

status, _, body = call(
    "POST", "/api/v1/accounts/1/agents",
    {"agent": {"name": "Solo", "email": "solo@example.com", "role": "agent"}}, auth,
)
solo = json.loads(body)["id"]
status, _, _ = call("PUT", f"/api/v1/accounts/1/agents/{solo}", {"name": "Solo Renamed"}, auth)
check(status == 200, "single-account agent can still be renamed")

# --- Google sign in state binding -------------------------------------------
status, hdrs, _ = call("GET", "/omniauth/google_oauth2")
check(status == 303, "Google sign in start redirects to Google")
set_cookie = hdrs.get("set-cookie", "")
check("HttpOnly" in set_cookie and "Path=/omniauth/google_oauth2" in set_cookie, "start sets an HttpOnly, path-scoped state cookie")
cookie_value = set_cookie.split(";")[0].split("=", 1)[1]
location = urllib.parse.urlparse(hdrs["location"])
state = urllib.parse.parse_qs(location.query)["state"][0]
check(cookie_value == state, "cookie holds the same state Google receives")

def callback(extra_cookie=None):
    h = {"Cookie": extra_cookie} if extra_cookie else {}
    status, hdrs, _ = call("GET", f"/omniauth/google_oauth2/callback?code=abc&state={urllib.parse.quote(state)}", headers=h)
    loc = urllib.parse.urlparse(hdrs.get("location", "")).query
    return status, urllib.parse.parse_qs(loc).get("error", [""])[0], hdrs.get("set-cookie", "")

_, err, _ = callback()
check(err == "omniauth_invalid_state", "callback without the browser cookie is rejected")

_, err, _ = callback(f"pulsar_google_oauth_state=1.2.bogus")
check(err == "omniauth_invalid_state", "callback with another state cookie is rejected")

_, err, set_cookie = callback(f"pulsar_google_oauth_state={cookie_value}")
check(err == "omniauth_token_exchange_failed", "callback from the starting browser passes the state check")
check("Max-Age=0" in set_cookie, "callback clears the state cookie")

print("ALL PASS wave19")
PY
