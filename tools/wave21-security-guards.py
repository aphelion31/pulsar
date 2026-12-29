#!/usr/bin/env python3
"""Exercise PLR-119 against a running Pulsar and an empty localhost fixture DB."""
import json
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor

base, db = sys.argv[1:]
assert urllib.parse.urlparse(base).hostname in ("localhost", "127.0.0.1")
assert db.startswith("pulsar_wt_") and db.isidentifier()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def call(method, path, status, body=None, headers=None):
    headers = {"Accept": "application/json", **(headers or {})}
    data = None if body is None else json.dumps(body).encode()
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(base + path, data, headers, method=method)
    try:
        res = urllib.request.build_opener(NoRedirect).open(req, timeout=10)
    except urllib.error.HTTPError as err:
        res = err
    with res:
        raw = res.read()
        assert res.code == status, (method, path.split("?")[0], res.code, status, raw)
        return json.loads(raw) if res.headers.get_content_type() == "application/json" else None, res.headers


def sql(query):
    return subprocess.check_output(
        ["psql", "-X", "-h", "localhost", "-d", db, "-qAt", "-v", "ON_ERROR_STOP=1", "-c", query],
        text=True,
    ).strip()


def integer(query):
    return int(sql(query))


def token_headers(headers):
    return {k: headers[k] for k in ("access-token", "client", "uid")}


assert integer("SELECT count(*) FROM users") == 0, "Start with an empty fixture"
setup = "/installation/onboarding"
flag = "SELECT serialized_value->>'value' FROM installation_configs WHERE name = 'INSTALLATION_ONBOARDING'"
assert call("GET", setup, 200)[0]["onboarding_needed"]
sql("INSERT INTO installation_configs(name,serialized_value,created_at,updated_at) VALUES ('INSTALLATION_ONBOARDING','{\"value\":false}',now(),now()) ON CONFLICT (name) DO UPDATE SET serialized_value = EXCLUDED.serialized_value")
assert not call("GET", setup, 200)[0]["onboarding_needed"]
call("POST", setup, 303, {})
assert integer("SELECT count(*) FROM accounts") == 0
sql("UPDATE installation_configs SET serialized_value = '{\"value\":true}' WHERE name = 'INSTALLATION_ONBOARDING'")
sql("INSERT INTO users(name,email,uid,created_at,updated_at) VALUES ('Existing','existing@example.test','existing@example.test',now(),now())")
assert call("GET", setup, 200)[0]["onboarding_needed"]


def setup_admin(i):
    body = {"name": "Fixture Admin", "email": f"admin{i}@example.test", "password": "FixtureOnly123!", "company": "Fixture"}
    try:
        return call("POST", setup, 200, body)
    except AssertionError as err:
        assert err.args[0][2] == 303, err
        return None


with ThreadPoolExecutor(2) as pool:
    successes = [item for item in pool.map(setup_admin, (1, 2)) if item]
assert len(successes) == 1
created, headers = successes[0]
admin = token_headers(headers)
account = int(created["account"]["id"])
api = f"/api/v1/accounts/{account}"
assert integer("SELECT count(*) FROM accounts") == 1 and sql(flag) == "false"
for method in ("GET", "POST"):
    sql("UPDATE installation_configs SET serialized_value = '{\"value\":true}' WHERE name = 'INSTALLATION_ONBOARDING'")
    if method == "GET":
        assert not call(method, setup, 200)[0]["onboarding_needed"]
    else:
        call(method, setup, 303, {})
    assert sql(flag) == "false" and integer("SELECT count(*) FROM accounts") == 1
assert call("GET", "/super_admin/api/instance_status", 200, headers=admin)[0]["metrics"]["Secret key base"] == "placeholder"
print("PASS: onboarding flags, concurrent setup, super admin status")

for provider in ("google", "microsoft", "instagram", "tiktok", "notion"):
    def start():
        payload, headers = call("POST", f"{api}/{provider}/authorization", 200, {}, admin)
        cookie = headers["Set-Cookie"]
        assert f"Path=/{provider}/callback" in cookie and "HttpOnly; SameSite=Lax; Max-Age=900" in cookie
        state = urllib.parse.parse_qs(urllib.parse.urlparse(payload["url"]).query)["state"][0]
        return state, cookie.split(";", 1)[0]

    state, cookie = start()
    other, other_cookie = start()
    assert state != other and cookie != other_cookie
    callback = f"/{provider}/callback?"
    status = 400 if provider in ("instagram", "tiktok") else 307
    for browser in ({}, {"Cookie": other_cookie}):
        _, denied = call("GET", callback + urllib.parse.urlencode({"state": state}), status, headers=browser)
        assert "Set-Cookie" not in denied
        if status == 307:
            assert denied["Location"] == "/"
    _, accepted = call("GET", callback + urllib.parse.urlencode({"state": state}), 307, headers={"Cookie": cookie})
    assert "Max-Age=0" in accepted["Set-Cookie"] and f"/accounts/{account}/" in accepted["Location"]
print("PASS: five OAuth providers reject missing/mismatched cookies and consume matching cookies")

other_account = integer("INSERT INTO accounts(name,created_at,updated_at) VALUES ('Other',now(),now()) RETURNING id")
roles = [int(x) for x in sql(f"INSERT INTO custom_roles(account_id,name,created_at,updated_at) VALUES ({account},'Local',now(),now()),({other_account},'Foreign',now(),now()) RETURNING id").splitlines()]
local, foreign = roles
features = json.load(open("features.json"))
custom_roles = next(f for f in features if f["name"] == "custom_roles")
column = custom_roles["column"]
assert column in ("feature_flags", "feature_flags_ext_1")
bit = 1 << [f for f in features if f["column"] == column].index(custom_roles)
sql(f"UPDATE accounts SET {column} = {column} | {bit} WHERE id = {account}")
agent = f"{api}/agents"
agent_body = {"name": "Fixture Agent", "email": "agent@example.test", "role": "agent"}
for invalid in (foreign, 0):
    call("POST", agent, 404, {**agent_body, "custom_role_id": invalid}, admin)
assert integer("SELECT count(*) FROM users WHERE email = 'agent@example.test'") == 0
user = call("POST", agent, 200, {**agent_body, "custom_role_id": local}, admin)[0]
assert user["custom_role_id"] == local
uid = int(user["id"])
for invalid in (foreign, [local]):
    call("PUT", f"{agent}/{uid}", 404, {"name": "Changed", "custom_role_id": invalid}, admin)
assert sql(f"SELECT name FROM users WHERE id = {uid}") == "Fixture Agent"
assert call("PATCH", f"{agent}/{uid}", 200, {"custom_role_id": str(local)}, admin)[0]["custom_role_id"] == local
sql(f"UPDATE accounts SET {column} = {column} & ~{bit} WHERE id = {account}")
assert call("PUT", f"{agent}/{uid}", 200, {"custom_role_id": foreign}, admin)[0]["custom_role_id"] == local
assert call("PUT", f"{agent}/{uid}", 200, {"custom_role_id": None}, admin)[0]["custom_role_id"] is None
saved = integer("UPDATE users SET \"type\" = 'SuperAdmin' WHERE email = 'existing@example.test' RETURNING id")
sql(f"INSERT INTO account_users(account_id,user_id,created_at,updated_at) VALUES ({account},{saved},now(),now())")
call("DELETE", f"{agent}/{saved}", 200, headers=admin)
assert integer(f"SELECT count(*) FROM users WHERE id={saved} AND \"type\"='SuperAdmin'") == 1
assert integer(f"SELECT count(*) FROM account_users WHERE user_id={saved}") == 0
print("PASS: local/foreign/invalid/downgraded custom roles and retained super admin")

app = call("POST", "/super_admin/api/platform_apps", 200, {"name": "Fixture App"}, admin)[0]
app_id = int(app["id"])
plat = {"api_access_token": app["access_token"]}
plat_path = f"/platform/api/v1/accounts/{account}/account_users"
other_app = integer("INSERT INTO platform_apps(name,created_at,updated_at) VALUES ('Other App',now(),now()) RETURNING id")
sql(f"INSERT INTO platform_app_permissibles(platform_app_id,permissible_type,permissible_id,created_at,updated_at) VALUES ({app_id},'Account',{account},now(),now())")
call("POST", plat_path, 422, {"role": "administrator"}, plat)
call("POST", plat_path, 401, {"user_id": saved}, plat)
sql(f"INSERT INTO platform_app_permissibles(platform_app_id,permissible_type,permissible_id,created_at,updated_at) VALUES ({other_app},'User',{saved},now(),now())")
call("POST", plat_path, 401, {"user_id": saved}, plat)
assert integer(f"SELECT count(*) FROM account_users WHERE user_id={saved}") == 0
call("POST", plat_path, 200, {"user_id": uid, "role": "agent"}, plat)
sql(f"INSERT INTO platform_app_permissibles(platform_app_id,permissible_type,permissible_id,created_at,updated_at) VALUES ({app_id},'User',{saved},now(),now())")
assert call("POST", plat_path, 200, {"user_id": saved, "role": "administrator"}, plat)[0]["user_id"] == saved
print("PASS: platform membership create/update and app ownership checks")

sql(f"INSERT INTO access_tokens(owner_type,owner_id,token,created_at,updated_at) VALUES ('User',{uid},'fixture-agent',now(),now())")
agent_headers = {"api_access_token": "fixture-agent"}
wa = integer(f"INSERT INTO channel_whatsapp(account_id,phone_number,provider,created_at,updated_at) VALUES ({account},'+15555550100','whatsapp_cloud',now(),now()) RETURNING id")
wa_inbox = integer(f"INSERT INTO inboxes(account_id,channel_id,channel_type,name,csat_config,created_at,updated_at) VALUES ({account},{wa},'Channel::Whatsapp','Fixture WhatsApp','{{\"template\":{{\"name\":\"existing\"}}}}',now(),now()) RETURNING id")
csat = f"{api}/inboxes/{wa_inbox}/csat_template"
call("GET", csat, 403, headers=agent_headers)
sql(f"INSERT INTO inbox_members(inbox_id,user_id,created_at,updated_at) VALUES ({wa_inbox},{uid},now(),now())")
assert call("GET", csat, 200, headers=agent_headers)[0]["template_name"] == "existing"
for endpoint in (csat, csat + "/analyze"):
    call("POST", endpoint, 401, {"template": {"message": "Survey", "language": "en"}}, agent_headers)
    call("POST", endpoint, 422, {}, admin)
assert sql(f"SELECT csat_config->'template'->>'name' FROM inboxes WHERE id={wa_inbox}") == "existing"
print("PASS: WhatsApp CSAT reads respect membership and writes require admin")

web_channel = integer(f"INSERT INTO channel_web_widgets(account_id,website_token,created_at,updated_at) VALUES ({account},'fixture-widget',now(),now()) RETURNING id")
web_inbox = integer(f"INSERT INTO inboxes(account_id,channel_type,channel_id,name,created_at,updated_at) VALUES ({account},'Channel::WebWidget',{web_channel},'Widget',now(),now()) RETURNING id")
web_q = "?website_token=fixture-widget"
config = call("POST", "/api/v1/widget/config" + web_q, 200)[0]
web_headers = {"X-Auth-Token": config["website_channel_config"]["auth_token"]}
call("POST", "/api/v1/widget/messages" + web_q, 200, {"message": {"content": "Hello"}}, web_headers)
web_conv = integer(f"SELECT id FROM conversations WHERE inbox_id={web_inbox}")
api_channel = integer(f"INSERT INTO channel_api(account_id,identifier,created_at,updated_at) VALUES ({account},'fixture-api',now(),now()) RETURNING id")
api_inbox = integer(f"INSERT INTO inboxes(account_id,channel_type,channel_id,name,created_at,updated_at) VALUES ({account},'Channel::Api',{api_channel},'Public',now(),now()) RETURNING id")
contact = integer(f"SELECT contact_id FROM conversations WHERE id={web_conv}")
ci = integer(f"INSERT INTO contact_inboxes(contact_id,inbox_id,source_id,created_at,updated_at) VALUES ({contact},{api_inbox},'fixture-contact',now(),now()) RETURNING id")
api_conv, display = map(int, sql(f"INSERT INTO conversations(account_id,inbox_id,display_id,contact_id,contact_inbox_id,created_at,updated_at) VALUES ({account},{api_inbox},999,{contact},{ci},now(),now()) RETURNING id,display_id").split("|"))
public = f"/public/api/v1/inboxes/fixture-api/contacts/fixture-contact/conversations/{display}/messages"
values = {"submitted_values": [{"title": "Sales", "value": "sales"}]}
for channel, conv, inbox in (("public", api_conv, api_inbox), ("widget", web_conv, web_inbox)):
    for kind, content_type, private, status in [(1, 0, False, 404), (1, 0, True, 404), (1, 4, True, 404), (2, 4, False, 404), (0, 4, False, 404), (1, 4, False, 200), (3, 9, False, 200)]:
        mid = integer(f"INSERT INTO messages(account_id,inbox_id,conversation_id,message_type,content_type,private,content,created_at,updated_at) VALUES ({account},{inbox},{conv},{kind},{content_type},{private},'internal fixture text',now(),now()) RETURNING id")
        if channel == "public":
            response, _ = call("PATCH", f"{public}/{mid}", status, values)
        else:
            response, _ = call("PUT", f"/api/v1/widget/messages/{mid}{web_q}", status, {"message": values}, web_headers)
        assert sql(f"SELECT coalesce(content_attributes->'submitted_values'->0->>'value','') FROM messages WHERE id={mid}") == ("sales" if status == 200 else "")
        if status == 404:
            assert "internal fixture text" not in json.dumps(response)
print("PASS: widget and public message updates accept selected options and CSAT only on eligible messages")
