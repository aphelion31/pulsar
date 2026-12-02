#!/usr/bin/env bash
# Wave 11 Parity Integration Test: Chatwoot security fixes & Copilot settings (d96d81a0b8..1d5c836c8f)
# Covers: #16885 LeadSquared endpoint URL validation, #16892 browser push endpoint allowlist,
# #16891 inbox portal account scoping + slim widget portal payload, #16882 account-scoped blob reuse,
# #16880 SAML multi-account invitation check, #16895 notification conversation access gating,
# #15895 custom-role search + email subject / transcription match, #16816 copilot settings + assistant counts.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="${PG_BIN:-/opt/homebrew/opt/postgresql@18/bin}:$PATH"
export LC_ALL=C
unset PGHOST PGHOSTADDR PGPORT PGUSER PGPASSWORD PGSERVICE PGDATABASE PGOPTIONS

work=$(mktemp -d /tmp/pulsar-wave11.XXXXXXXX)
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
cargo build --offline --locked --quiet

target/debug/pulsar seed admin@example.com 'Password123!' 'Wave11 Org' >/dev/null
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at)
VALUES ('User', 1, 'wave11-admin-token', now(), now());
SQL

port=$(python3 -c 'import socket; s=socket.socket(); s.bind(("127.0.0.1",0)); print(s.getsockname()[1])')
export BIND="127.0.0.1:$port"
export FRONTEND_URL="http://127.0.0.1:$port"
target/debug/pulsar >"$work/pulsar.log" 2>&1 &
app_pid=$!

for _ in $(seq 1 40); do
  if curl -fsS "http://$BIND/api" >/dev/null 2>&1; then break; fi
  sleep 0.2
done

base="http://$BIND/api/v1/accounts/1"
hdr=(-H "api_access_token: wave11-admin-token" -H "Content-Type: application/json")

# 1. #16885 LeadSquared endpoint URL validation
bad_ls=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$base/integrations/hooks" "${hdr[@]}" \
  -d '{"hook":{"app_id":"leadsquared","settings":{"access_key":"k","secret_key":"s","endpoint_url":"https://169.254.169.254"}}}')
[[ "$bad_ls" == "400" || "$bad_ls" == "422" ]] || { echo "FAIL #16885 bad endpoint got $bad_ls"; exit 1; }
ok_ls=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$base/integrations/hooks" "${hdr[@]}" \
  -d '{"hook":{"app_id":"leadsquared","settings":{"access_key":"k","secret_key":"s","endpoint_url":"https://api-in21.leadsquared.com"}}}')
[[ "$ok_ls" == "200" ]] || { echo "FAIL #16885 valid endpoint got $ok_ls"; exit 1; }

# 2. #16892 Browser push endpoint allowlist
bad_push=$(curl -s -o /dev/null -w "%{http_code}" -X POST "http://$BIND/api/v1/notification_subscriptions" "${hdr[@]}" \
  -d '{"subscription_type":"browser_push","subscription_attributes":{"endpoint":"https://evil.example.com/push"}}')
[[ "$bad_push" == "400" || "$bad_push" == "422" ]] || { echo "FAIL #16892 bad push got $bad_push"; exit 1; }
ok_push=$(curl -s -o /dev/null -w "%{http_code}" -X POST "http://$BIND/api/v1/notification_subscriptions" "${hdr[@]}" \
  -d '{"subscription_type":"browser_push","subscription_attributes":{"endpoint":"https://fcm.googleapis.com/fcm/send/wave11"}}')
[[ "$ok_push" == "200" ]] || { echo "FAIL #16892 valid push got $ok_push"; exit 1; }

# Seed second account, portals, inboxes, users, blobs, notifications, and Captain assistant in DB
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<'SQL'
INSERT INTO accounts (id, name, created_at, updated_at) VALUES (2, 'Other Org', now(), now());
SELECT setval('accounts_id_seq', (SELECT MAX(id) FROM accounts));
INSERT INTO account_users (account_id, user_id, role, created_at, updated_at) VALUES (2, 1, 1, now(), now());

INSERT INTO portals (id, account_id, name, slug, config, created_at, updated_at)
VALUES
  (10, 1, 'Acct1 Help', 'acct1-help', '{"allowed_locales":["en","id"],"default_locale":"en"}'::jsonb, now(), now()),
  (20, 2, 'Acct2 Help', 'acct2-help', '{"allowed_locales":["fr"],"default_locale":"fr"}'::jsonb, now(), now());
SELECT setval('portals_id_seq', 30);

INSERT INTO users (id, provider, uid, encrypted_password, name, email, confirmed_at, pubsub_token, created_at, updated_at, tokens)
VALUES
  (2, 'email', 'agent2@example.com', 'x', 'Restricted Agent', 'agent2@example.com', now(), 'tok-agent2', now(), now(), '{}'),
  (3, 'saml', 'saml@example.com', 'x', 'SAML Agent', 'saml@example.com', now(), 'tok-saml', now(), now(), '{}'),
  (4, 'email', 'otheradmin@example.com', 'x', 'Other Admin', 'otheradmin@example.com', now(), 'tok-oa', now(), now(), '{}');
SELECT setval('users_id_seq', 10);

INSERT INTO custom_roles (id, account_id, name, permissions, created_at, updated_at)
VALUES (10, 1, 'Unassigned+Participating', ARRAY['conversation_unassigned_manage', 'conversation_participating_manage'], now(), now());
INSERT INTO account_users (account_id, user_id, role, custom_role_id, created_at, updated_at)
VALUES
  (1, 2, 0, 10, now(), now()),
  (2, 3, 0, NULL, now(), now()),
  (1, 4, 1, NULL, now(), now());
INSERT INTO access_tokens (owner_type, owner_id, token, created_at, updated_at)
VALUES ('User', 2, 'wave11-agent-token', now(), now());

INSERT INTO contacts (id, name, email, account_id, created_at, updated_at)
VALUES (10, 'EmptyContact Match', 'empty@example.com', 1, now(), now());
INSERT INTO channel_api (id, account_id, identifier, hmac_token, secret, created_at, updated_at)
VALUES (10, 1, 'w11-api', 'h1', 's1', now(), now());
INSERT INTO inboxes (id, channel_id, account_id, name, channel_type, created_at, updated_at)
VALUES (10, 10, 1, 'API 10', 'Channel::Api', now(), now()),
       (11, 10, 1, 'Removed Inbox 11', 'Channel::Api', now(), now());
SELECT setval('inboxes_id_seq', 20);
INSERT INTO inbox_members (user_id, inbox_id, created_at, updated_at) VALUES (2, 10, now(), now());
INSERT INTO contact_inboxes (id, contact_id, inbox_id, source_id, created_at, updated_at)
VALUES (10, 10, 10, 'src10', now(), now());

INSERT INTO conversations (id, account_id, inbox_id, status, assignee_id, contact_id, contact_inbox_id, display_id, uuid, last_activity_at, additional_attributes, created_at, updated_at)
VALUES
  (100, 1, 10, 0, NULL, 10, 10, 100, gen_random_uuid(), now(), '{"mail_subject":"Quarterly Invoice"}'::jsonb, now(), now()),
  (101, 1, 10, 0, 1, 10, 10, 101, gen_random_uuid(), now(), '{}'::jsonb, now(), now()),
  (102, 1, 11, 0, 2, 10, 10, 102, gen_random_uuid(), now(), '{}'::jsonb, now(), now()),
  (103, 1, 10, 0, NULL, 10, 10, 103, gen_random_uuid(), now(), '{}'::jsonb, now(), now());
UPDATE conversations SET display_id = id WHERE id IN (100, 101, 102, 103);
SELECT setval('conversations_id_seq', 200);

INSERT INTO messages (id, content, account_id, inbox_id, conversation_id, message_type, content_type, content_attributes, created_at, updated_at)
VALUES
  (100, 'audio note', 1, 10, 100, 0, 0, '{"email":{"subject":"Secret Invoice Subject"}}'::json, now(), now()),
  (101, 'Secret Invoice AdminOnly', 1, 10, 101, 0, 0, '{}'::json, now(), now());
INSERT INTO attachments (id, file_type, message_id, account_id, meta, created_at, updated_at)
VALUES (100, 1, 100, 1, '{"transcribed_text":"Whisper transcript token99"}'::jsonb, now(), now());
SELECT setval('messages_id_seq', 200);

INSERT INTO notifications (id, account_id, user_id, notification_type, primary_actor_type, primary_actor_id, created_at, updated_at, last_activity_at)
VALUES
  (100, 1, 2, 1, 'Conversation', 100, now(), now(), now()),
  (102, 1, 2, 1, 'Conversation', 102, now(), now(), now());
SELECT setval('notifications_id_seq', 200);

INSERT INTO captain_assistants (id, name, account_id, description, config, created_at, updated_at)
VALUES (10, 'Copilot One', 1, 'Helper', '{}'::jsonb, now(), now());
INSERT INTO captain_inboxes (captain_assistant_id, inbox_id, created_at, updated_at)
VALUES (10, 10, now(), now());
INSERT INTO captain_assistant_responses (id, question, answer, assistant_id, account_id, status, created_at, updated_at)
VALUES (10, 'Q?', 'A.', 10, 1, 1, now(), now());
SELECT setval('captain_assistants_id_seq', 20);
SQL

# 3. #16891 Inbox portal scoping & slim widget portal
cross_portal=$(curl -s -o /dev/null -w "%{http_code}" -X PATCH "$base/inboxes/10" "${hdr[@]}" -d '{"portal_id":20}')
[[ "$cross_portal" == "422" ]] || { echo "FAIL #16891 cross-account portal_id got $cross_portal"; exit 1; }
ww_resp=$(curl -fsS -X POST "$base/inboxes" "${hdr[@]}" \
  -d '{"name":"WW11","portal_id":10,"channel":{"type":"web_widget","website_url":"https://example.com"}}')
w_tok=$(python3 -c 'import json,sys; d=json.loads(sys.stdin.read()); assert d.get("portal_id")==10; print(d["website_token"])' <<<"$ww_resp")
cfg=$(curl -fsS -X POST "http://$BIND/api/v1/widget/config?website_token=$w_tok")
python3 - "$cfg" <<'PY'
import json, sys
p = json.loads(sys.argv[1])["website_channel_config"]["portal"]
assert p["slug"] == "acct1-help", p
assert p["config"]["allowed_locales"] == ["en", "id"], p
assert "name" not in p and "custom_domain" not in p, p
PY

# 4. #16882 Account-scoped blob reuse
printf 'hello' > "$work/test.txt"
up2=$(curl -fsS -X POST "http://$BIND/api/v1/accounts/2/upload" -H "api_access_token: wave11-admin-token" -F "attachment=@$work/test.txt")
blob2=$(python3 -c 'import json,sys; print(json.loads(sys.stdin.read())["blob_id"])' <<<"$up2")
psql "$DATABASE_URL" -v ON_ERROR_STOP=1 -q <<SQL
INSERT INTO contact_inboxes (id, contact_id, inbox_id, source_id, created_at, updated_at)
SELECT 20, id, 10, 'c2', now(), now() FROM contacts LIMIT 1;
INSERT INTO conversations (id, account_id, inbox_id, status, contact_id, contact_inbox_id, display_id, uuid, last_activity_at, created_at, updated_at)
VALUES (201, 2, 10, 0, 10, 10, 201, gen_random_uuid(), now(), now(), now());
INSERT INTO messages (id, content, account_id, inbox_id, conversation_id, message_type, content_type, created_at, updated_at)
VALUES (201, 'acct2 msg', 2, 10, 201, 1, 0, now(), now());
INSERT INTO attachments (id, file_type, message_id, account_id, created_at, updated_at)
VALUES (201, 3, 201, 2, now(), now());
INSERT INTO active_storage_attachments (name, record_type, record_id, blob_id, created_at)
VALUES ('file', 'Attachment', 201, ${blob2%%--*}, now());
SQL
cross_blob_msg=$(curl -s -o "$work/cb.body" -w "%{http_code}" -X POST "$base/conversations/100/messages" "${hdr[@]}" \
  -d "{\"content\":\"\",\"attachments\":[\"$blob2\"]}")
[[ "$cross_blob_msg" == "422" ]] || { echo "FAIL #16882 cross-account blob in message got $cross_blob_msg body=$(cat "$work/cb.body")"; exit 1; }

# 5. #16880 SAML user invitation into non-SAML account rejected with 422
saml_code=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$base/agents" "${hdr[@]}" \
  -d '{"email":"saml@example.com","role":"agent"}')
[[ "$saml_code" == "422" ]] || { echo "FAIL #16880 SAML user invited to non-SAML account got $saml_code"; exit 1; }

# 6. #16895 Notification access gating for restricted/removed agent (user 2 -> conv 102 is in inbox 11 which user 2 lacks)
ahdr=(-H "api_access_token: wave11-agent-token" -H "Content-Type: application/json")
nlist=$(curl -fsS "$base/notifications" "${ahdr[@]}")
python3 - "$nlist" <<'PY'
import json, sys
items = {n["id"]: n for n in json.loads(sys.argv[1])["data"]["payload"]}
assert items[100]["available"] is True and "primary_actor" in items[100], items[100]
assert items[102]["available"] is False and "primary_actor" not in items[102], items[102]
PY
for ep in "PATCH|$base/notifications/102" "POST|$base/notifications/102/unread" "POST|$base/notifications/102/snooze|{\"snoozed_until\":1800000000}" "POST|$base/notifications/read_all|{\"primary_actor_type\":\"Conversation\",\"primary_actor_id\":102}"; do
  IFS='|' read -r m url body <<<"$ep"
  if [[ -n "${body:-}" ]]; then
    code=$(curl -s -o /dev/null -w "%{http_code}" -X "$m" "$url" "${ahdr[@]}" -d "$body")
  else
    code=$(curl -s -o /dev/null -w "%{http_code}" -X "$m" "$url" "${ahdr[@]}")
  fi
  [[ "$code" == "404" ]] || { echo "FAIL #16895 $m $url got $code expected 404"; exit 1; }
done
empty_read_all=$(curl -s -o /dev/null -w "%{http_code}" -X POST "$base/notifications/read_all" -H "api_access_token: wave11-agent-token")
[[ "$empty_read_all" == "200" ]] || { echo "FAIL empty read_all got $empty_read_all"; exit 1; }
del_unavail=$(curl -s -o /dev/null -w "%{http_code}" -X DELETE "$base/notifications/102" "${ahdr[@]}")
[[ "$del_unavail" == "200" ]] || { echo "FAIL #16895 DELETE unavailable notif got $del_unavail"; exit 1; }

# 7. #15895 Search scoping + email subject + transcription + message-less conv
s1=$(curl -fsS "$base/search?q=Secret%20Invoice" "${ahdr[@]}")
s2=$(curl -fsS "$base/search?q=token99" "${ahdr[@]}")
s3=$(curl -fsS "$base/search?q=EmptyContact" "${ahdr[@]}")
python3 - "$s1" "$s2" "$s3" <<'PY'
import json, sys
p1 = json.loads(sys.argv[1])["payload"]
assert [c["id"] for c in p1["conversations"]] == [100], p1["conversations"]
assert [m["id"] for m in p1["messages"]] == [100], p1["messages"]
p2 = json.loads(sys.argv[2])["payload"]
assert [m["id"] for m in p2["messages"]] == [100], p2["messages"]
p3 = json.loads(sys.argv[3])["payload"]
cids = sorted(c["id"] for c in p3["conversations"])
assert 103 in cids and 101 not in cids, cids
PY

# 8. #16816 Copilot settings merge & assistants enrichment
assts=$(curl -fsS "$base/captain/assistants" "${hdr[@]}")
python3 - "$assts" <<'PY'
import json, sys
row = json.loads(sys.argv[1])["payload"][0]
assert row["approved_responses_count"] == 1, row
assert row["inbox_ids"] == [10], row
PY
curl -fsS -X PATCH "$base" "${hdr[@]}" -d '{"settings":{"copilot":{"show_on_home":true,"assistant_id":10}}}' >/dev/null
merged=$(curl -fsS -X PATCH "$base" "${hdr[@]}" -d '{"settings":{"copilot":{"show_on_home":false}}}')
python3 - "$merged" <<'PY'
import json, sys
c = json.loads(sys.argv[1])["settings"]["copilot"]
assert c == {"show_on_home": False, "assistant_id": 10}, c
PY
bad_cp=$(curl -s -o /dev/null -w "%{http_code}" -X PATCH "$base" "${hdr[@]}" -d '{"settings":{"copilot":{"bogus":1}}}')
[[ "$bad_cp" == "422" ]] || { echo "FAIL #16816 invalid copilot key got $bad_cp"; exit 1; }

echo "PASS wave11 chatwoot security & copilot parity"
