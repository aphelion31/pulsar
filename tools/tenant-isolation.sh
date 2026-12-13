#!/usr/bin/env bash
# Cross-account isolation: a member of account B must not read or attach anything that belongs to account A.
# Covers GET /contacts/{id}/contact_inboxes, GET /contacts/{id}/labels and POST /conversations with a foreign team_id.
# Needs a running Pulsar on $BASE, psql to $DB and the pulsar binary ($BIN) to seed the two accounts.
set -euo pipefail
B=${BASE:-http://127.0.0.1:3000}; DB=${DB:-${DATABASE_URL:-postgres://localhost/pulsar}}; BIN=${BIN:-target/debug/pulsar}
q() { psql -qtAX "$DB" -c "$1"; }
py() { python3 -c "import sys,json;d=json.load(sys.stdin);$1"; }
login() { local h; h=$(mktemp); curl -s -D "$h" -o /dev/null -H 'content-type: application/json' -d "{\"email\":\"$1\",\"password\":\"$2\"}" "$B/auth/sign_in"
  AUTH=(-H "access-token: $(grep -i '^access-token:' "$h" | cut -d' ' -f2 | tr -d '\r')" -H "client: $(grep -i '^client:' "$h" | cut -d' ' -f2 | tr -d '\r')" -H "uid: $1" -H 'content-type: application/json'); }
fail=0
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1: got '$2', want '$3'"; fail=1; fi; }

R=$RANDOM$RANDOM; PW='Password123!'; EA="iso-a$R@example.com"; EB="iso-b$R@example.com"
DATABASE_URL=$DB "$BIN" seed "$EA" "$PW" "Iso A $R" >/dev/null
DATABASE_URL=$DB "$BIN" seed "$EB" "$PW" "Iso B $R" >/dev/null
AA=$(q "SELECT au.account_id FROM account_users au JOIN users u ON u.id=au.user_id WHERE u.email='$EA'")
AB=$(q "SELECT au.account_id FROM account_users au JOIN users u ON u.id=au.user_id WHERE u.email='$EB'")

login "$EA" "$PW"; ALICE=("${AUTH[@]}"); URL_A="$B/api/v1/accounts/$AA"
INBOX=$(curl -s "${ALICE[@]}" "$URL_A/inboxes" | py 'print(d["payload"][0]["id"])')
CONTACT=$(curl -s "${ALICE[@]}" -X POST "$URL_A/contacts" -d "{\"name\":\"iso $R\"}" | py 'print(d["payload"]["contact"]["id"])')
curl -s "${ALICE[@]}" -X POST "$URL_A/contacts/$CONTACT/contact_inboxes" -d "{\"inbox_id\":$INBOX,\"source_id\":\"src-$R\"}" >/dev/null
curl -s "${ALICE[@]}" -X POST "$URL_A/labels" -d "{\"title\":\"iso$R\"}" >/dev/null
curl -s "${ALICE[@]}" -X POST "$URL_A/contacts/$CONTACT/labels" -d "{\"labels\":[\"iso$R\"]}" >/dev/null
TEAM=$(q "INSERT INTO teams (account_id, name, description, allow_auto_assign, created_at, updated_at) VALUES ($AA, 'iso-team-$R', 'iso-desc-$R', true, now(), now()) RETURNING id")

body=$(curl -s "${ALICE[@]}" "$URL_A/contacts/$CONTACT/contact_inboxes")
[[ $body == *"src-$R"* ]] && echo "PASS owner sees own contact_inboxes" || { echo "FAIL owner contact_inboxes: $body"; fail=1; }
body=$(curl -s "${ALICE[@]}" "$URL_A/contacts/$CONTACT/labels")
[[ $body == *"iso$R"* ]] && echo "PASS owner sees own labels" || { echo "FAIL owner labels: $body"; fail=1; }
body=$(curl -s "${ALICE[@]}" -X POST "$URL_A/conversations" -d "{\"inbox_id\":$INBOX,\"contact_id\":$CONTACT,\"team_id\":$TEAM,\"message\":{\"content\":\"x\"}}")
[[ $body == *"iso-team-$R"* ]] && echo "PASS owner creates conversation with own team" || { echo "FAIL owner create with team: $body"; fail=1; }

login "$EB" "$PW"; BOB=("${AUTH[@]}"); URL_B="$B/api/v1/accounts/$AB"
BINBOX=$(curl -s "${BOB[@]}" "$URL_B/inboxes" | py 'print(d["payload"][0]["id"])')
BCONTACT=$(curl -s "${BOB[@]}" -X POST "$URL_B/contacts" -d "{\"name\":\"bob $R\"}" | py 'print(d["payload"]["contact"]["id"])')

for ep in contact_inboxes labels; do
  out=$(mktemp); code=$(curl -s -o "$out" -w '%{http_code}' "${BOB[@]}" "$URL_B/contacts/$CONTACT/$ep")
  check "foreign contact $ep -> 404" "$code" 404
  if grep -q "src-$R\|iso$R\|alice\|iso-a" "$out"; then echo "FAIL foreign $ep leaked: $(cat "$out")"; fail=1; fi
done
before=$(q "SELECT count(*) FROM conversations WHERE account_id=$AB")
out=$(mktemp); code=$(curl -s -o "$out" -w '%{http_code}' "${BOB[@]}" -X POST "$URL_B/conversations" -d "{\"inbox_id\":$BINBOX,\"contact_id\":$BCONTACT,\"team_id\":$TEAM,\"message\":{\"content\":\"x\"}}")
check "foreign team_id on create -> 404" "$code" 404
if grep -q "iso-team-$R\|iso-desc-$R" "$out"; then echo "FAIL foreign team leaked: $(cat "$out")"; fail=1; fi
check "no conversation created in B" "$(q "SELECT count(*) FROM conversations WHERE account_id=$AB")" "$before"
check "no B conversation points at A's team" "$(q "SELECT count(*) FROM conversations WHERE account_id=$AB AND team_id=$TEAM")" 0

[ "$fail" = 0 ] && echo "TENANT ISOLATION OK" || { echo "TENANT ISOLATION FAILED"; exit 1; }
