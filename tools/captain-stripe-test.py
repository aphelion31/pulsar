#!/usr/bin/env python3
"""End-to-end specs for Captain's Stripe tools against mock Stripe, LLM and SMTP servers.

Ported from Chatwoot's #17126/#17128 specs. Never talks to Stripe. Needs a THROWAWAY database:

    DATABASE_URL=postgres://... PSQL="docker exec -i <name> psql -U postgres -d pulsar" \
      tools/captain-stripe-test.py /path/to/pulsar
"""
import email, json, os, queue, re, socket, socketserver, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.parse, urllib.request
from concurrent.futures import ThreadPoolExecutor
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

TOKEN = "stripe-access-token-SECRET"
EMAIL = "jane@example.com"
NOW = int(time.time())
PSQL = os.environ["PSQL"].split()


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def check(cond, msg):
    if not cond:
        raise AssertionError(msg)
    print("  ok", msg)


# ---------- mocks ----------

class Stripe:
    def __init__(self):
        self.lock = threading.Lock()
        self.reset()

    def reset(self):
        self.charges, self.requests, self.refunds = {}, [], []
        self.mode, self.delay, self.on_charge_list = "ok", 0, None
        self.token_status = 200
        self.customers = [
            {"id": "cus_jane", "email": EMAIL, "name": "Jane", "created": NOW - 1000},
            {"id": "cus_evil", "email": "jane@example.com.evil.test", "name": "Evil", "created": NOW},
        ]

    def charge(self, cid, amount=1500, customer="cus_jane", **kw):
        self.charges[cid] = dict(
            id=cid, customer=customer, amount=amount, amount_captured=amount, amount_refunded=0,
            currency="usd", status="succeeded", paid=True, captured=True, refunded=False,
            disputed=False, created=NOW - 3600, description="Pro plan", failure_message=None,
            refunds={"data": [], "has_more": False}) | kw


STRIPE = Stripe()


class Quiet(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def reply(self, status, body):
        raw = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)


class StripeHandler(Quiet):
    def do_GET(self):
        u = urllib.parse.urlparse(self.path)
        q = dict(urllib.parse.parse_qsl(u.query))
        STRIPE.requests.append(("GET", u.path, q))
        if self.headers.get("authorization") != "Bearer " + TOKEN:
            return self.reply(401, {"error": {"type": "invalid_request_error"}})
        if u.path == "/v1/customers":
            return self.reply(200, {"data": [c for c in STRIPE.customers if c["email"] == q["email"]], "has_more": False})
        if u.path == "/v1/customers/search":
            return self.reply(200, {"data": STRIPE.customers, "has_more": False})
        if u.path == "/v1/charges":
            if STRIPE.on_charge_list and "expand[]" in q:  # the refund count, read just before sending
                STRIPE.on_charge_list()
            data = [c for c in STRIPE.charges.values() if c["customer"] == q["customer"]]
            return self.reply(200, {"data": data, "has_more": False})
        if u.path.startswith("/v1/charges/"):
            c = STRIPE.charges.get(u.path.rsplit("/", 1)[1])
            return self.reply(200, c) if c else self.reply(404, {"error": {"type": "invalid_request_error", "code": "resource_missing"}})
        if u.path in ("/v1/invoices", "/v1/subscriptions", "/v1/products"):
            return self.reply(200, {"data": [], "has_more": False})
        self.reply(404, {"error": {"type": "invalid_request_error"}})

    def do_POST(self):
        body = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["content-length"])).decode()))
        STRIPE.requests.append(("POST", self.path, body))
        if self.path == "/v1/oauth/token":
            if STRIPE.token_status != 200:
                return self.reply(STRIPE.token_status, {"error": "invalid_grant"})
            return self.reply(200, {"access_token": TOKEN, "refresh_token": "rt_NEXT_SECRET"})
        if self.path != "/v1/refunds":
            return self.reply(404, {})
        with STRIPE.lock:
            STRIPE.refunds.append(body | {"key": self.headers.get("idempotency-key")})
        time.sleep(STRIPE.delay)
        if STRIPE.mode == "drop":  # connection lost after the request arrived: outcome unknown
            self.close_connection = True
            return
        if STRIPE.mode == "500":
            return self.reply(500, {"error": {"type": "api_error"}})
        if STRIPE.mode == "reject":
            return self.reply(400, {"error": {"type": "invalid_request_error", "code": "charge_already_refunded"}})
        c = STRIPE.charges[body["charge"]]
        c["amount_refunded"] += int(body["amount"])
        c["refunded"] = c["amount_refunded"] >= c["amount"]
        refund = {"id": f"re_{len(STRIPE.refunds)}", "charge": c["id"], "amount": int(body["amount"]),
                  "currency": c["currency"], "status": "pending" if STRIPE.mode == "pending" else "succeeded", "created": NOW}
        c["refunds"]["data"].append(refund)
        self.reply(200, refund)


LLM_SCRIPT, LLM_SEEN = queue.Queue(), []


class LlmHandler(Quiet):
    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["content-length"])))
        LLM_SEEN.append(body)
        try:
            step = LLM_SCRIPT.get_nowait()
        except queue.Empty:
            step = "script exhausted"
        if isinstance(step, str):
            msg = {"role": "assistant", "content": step}
        else:
            msg = {"role": "assistant", "content": None, "tool_calls": [
                {"id": f"call_{len(LLM_SEEN)}_{i}", "type": "function",
                 "function": {"name": n, "arguments": json.dumps(a)}} for i, (n, a) in enumerate(step)]}
        self.reply(200, {"choices": [{"message": msg}]})


MAIL = []


class Smtp(socketserver.StreamRequestHandler):
    def handle(self):
        def say(line):
            self.wfile.write((line + "\r\n").encode())
        say("220 mock")
        while line := self.rfile.readline().decode(errors="replace"):
            cmd = line[:4].upper()
            if cmd == "DATA":
                say("354 go")
                data = []
                while (row := self.rfile.readline().decode(errors="replace")) not in (".\r\n", ""):
                    data.append(row)
                MAIL.append("".join(data))
                say("250 ok")
            elif cmd == "QUIT":
                say("221 bye")
                return
            else:
                say("250 ok")


def serve(cls, handler):
    class Server(cls):
        daemon_threads = True
        allow_reuse_address = True
    port = free_port()
    s = Server(("127.0.0.1", port), handler)
    threading.Thread(target=s.serve_forever, daemon=True).start()
    return port


# ---------- client ----------

def sql(q):
    return subprocess.run(PSQL + ["-qAt", "-v", "ON_ERROR_STOP=1", "-c", q], check=True,
                          capture_output=True, text=True).stdout.strip()


class Api:
    def __init__(self, base):
        self.base, self.headers = base, {}

    def call(self, method, path, body=None, headers=None, raw=None):
        data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
        req = urllib.request.Request(self.base + path, data=data, method=method,
                                     headers={"content-type": "application/json"} | self.headers | (headers or {}))
        try:
            with urllib.request.urlopen(req, timeout=60) as r:
                status, out, hdrs = r.status, r.read(), r.headers
        except urllib.error.HTTPError as e:
            status, out, hdrs = e.code, e.read(), e.headers
        try:
            return status, json.loads(out) if out else None, hdrs
        except ValueError:
            return status, out.decode(), hdrs

    def sign_in(self, email, password):
        s, _, h = self.call("POST", "/auth/sign_in", {"email": email, "password": password})
        assert s == 200, s
        self.headers = {k: h[k] for k in ("access-token", "client", "uid")}


def wait(fn, what, timeout=20):
    end = time.time() + timeout
    while time.time() < end:
        if (v := fn()) not in (None, False, [], ""):
            return v
        time.sleep(0.1)
    raise AssertionError("timeout waiting for " + what)


def settle():
    """Waits until every dispatched event was processed."""
    time.sleep(0.4)
    wait(lambda: sql("SELECT count(*) FROM pulsar_events") == "0", "events")
    time.sleep(0.2)


def script(*steps):
    while not LLM_SCRIPT.empty():
        LLM_SCRIPT.get_nowait()
    LLM_SEEN.clear()
    for s in steps:
        LLM_SCRIPT.put(s)


def tool_results():
    """Every tool result the model was given in the last turn."""
    return [m["content"] for m in (LLM_SEEN[-1]["messages"] if LLM_SEEN else []) if m["role"] == "tool"]


def messages(conv_id):
    rows = sql(f"""SELECT coalesce(json_agg(json_build_object('id', id, 'content', content, 'type', message_type,
        'private', private, 'ct', content_type, 'attrs', content_attributes) ORDER BY id), '[]')
        FROM messages WHERE conversation_id = {int(conv_id)}""")
    return json.loads(rows)


# ---------- suite ----------

def main():
    binary = sys.argv[1]
    stripe_port = serve(ThreadingHTTPServer, StripeHandler)
    llm_port = serve(ThreadingHTTPServer, LlmHandler)
    smtp_port = serve(socketserver.ThreadingTCPServer, Smtp)
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    env = os.environ | {
        "BIND": f"127.0.0.1:{port}", "FRONTEND_URL": base,
        "SECRET_KEY_BASE": "captain-stripe-test-secret-0123456789abcdef",
        "STRIPE_API_URL": f"http://127.0.0.1:{stripe_port}",
        "CAPTAIN_LLM_API_URL": f"http://127.0.0.1:{llm_port}", "CAPTAIN_LLM_API_KEY": "mock",
        "STRIPE_APP_CLIENT_ID": "ca_test", "STRIPE_APP_SECRET_KEY": "sk_test_SECRET",
        "SMTP_ADDRESS": "127.0.0.1", "SMTP_PORT": str(smtp_port), "SMTP_ENABLE_STARTTLS_AUTO": "false",
    }
    for k in ("STRIPE_SECRET_KEY", "STRIPE_CLIENT_ID", "SMTP_USERNAME", "SMTP_TLS", "SMTP_SSL"):
        env.pop(k, None)
    log = tempfile.NamedTemporaryFile("w+", delete=False, dir=os.environ.get("JCODE_SCRATCH_DIR"))
    server = subprocess.Popen([binary], env=env, stdout=log, stderr=subprocess.STDOUT)
    try:
        def up():
            assert server.poll() is None, open(log.name).read()[-3000:]
            try:
                socket.create_connection(("127.0.0.1", port), 1).close()
                return True
            except OSError:
                return False
        wait(up, "server", 120)
        run(base, binary, env)
        server_log = open(log.name).read()
        check(TOKEN not in server_log and "SECRET" not in server_log.replace("SECRET_KEY_BASE", ""), "server log holds no Stripe token or key")
        print("ALL CAPTAIN STRIPE SPECS PASSED")
    except BaseException:
        print("--- server log tail ---\n" + "\n".join(open(log.name).read().splitlines()[-40:]))
        print("--- last tool results ---", tool_results())
        raise
    finally:
        server.terminate()


def run(base, binary, env):
    stamp = str(NOW)
    admin_email = f"admin{stamp}@example.com"
    subprocess.run([binary, "seed", admin_email, "Password123!", "StripeCo"], env=env, check=True, capture_output=True)
    subprocess.run([binary, "seed", "other" + admin_email, "Password123!", "OtherCo"], env=env, check=True, capture_output=True)
    api = Api(base)
    api.sign_in(admin_email, "Password123!")
    acct = int(sql(f"SELECT au.account_id FROM account_users au JOIN users u ON u.id = au.user_id WHERE u.email = '{admin_email}'"))
    other = Api(base)
    other.sign_in("other" + admin_email, "Password123!")
    A = f"/api/v1/accounts/{acct}"
    S = A + "/captain/stripe_settings"

    hook = int(sql(f"""INSERT INTO integrations_hooks (account_id, app_id, hook_type, status, reference_id, access_token, settings, created_at, updated_at)
        VALUES ({acct}, 'stripe', 0, 1, 'acct_1', '{TOKEN}', '{{"livemode": false, "refresh_token": "rt_SECRET"}}', now(), now()) RETURNING id"""))

    print("settings API")
    s, _, _ = api.call("GET", S)
    check(s == 404, f"404 while the feature is off ({s})")
    sql(f"UPDATE accounts SET feature_flags_ext_1 = (feature_flags_ext_1 | (1::bigint << 20)) & ~(1::bigint << 11) WHERE id = {acct}")
    s, _, _ = api.call("GET", S)
    check(s == 404, f"404 while the Stripe integration is off ({s})")
    sql(f"UPDATE accounts SET feature_flags_ext_1 = feature_flags_ext_1 | (1::bigint << 11) WHERE id = {acct}")
    s, body, _ = api.call("GET", S)
    check(s == 200 and body["enabled"] is False and body["disabled_tools"] == [] and body["refund_limits"] is None
          and body["hook_id"] == hook and body["stripe_account_id"] == "acct_1" and body["mode"] == "sandbox"
          and len(body["policy_revision"]) == 16, f"default settings shape ({s} {body})")
    check("SECRET" not in json.dumps(body), "settings hold no secret")
    s, body, _ = other.call("GET", S)
    check(s == 401, f"other account cannot read ({s})")

    agent_email = f"agent{stamp}@example.com"
    s, _, _ = api.call("POST", A + "/agents", {"name": "Agent", "email": agent_email, "role": "agent"})
    check(s == 200, f"agent created ({s})")
    sql(f"UPDATE users SET encrypted_password = (SELECT encrypted_password FROM users WHERE email = '{admin_email}'), confirmed_at = now() WHERE email = '{agent_email}'")
    agent = Api(base)
    agent.sign_in(agent_email, "Password123!")
    for method, b in (("GET", None), ("PATCH", {"enabled": True})):
        s, body, _ = agent.call(method, S, b)
        check(s == 401 and body == {"error": "You are not authorized to do this action"}, f"agent {method} refused ({s} {body})")

    limits = {"max_amounts": {"usd": 5000}, "max_payment_age_days": 30, "max_refunds": 2, "refund_period_days": 30}
    for bad in ([1], "x", 5, {"nope": 1}, {"enabled": "yes"}, {"enabled": {"a": 1}}, {"refund_limits": limits},
                {"enabled": True, "disabled_tools": "x"}, {"enabled": True, "disabled_tools": ["stripe_refund_payment"]},
                {"enabled": True, "refund_limits": limits | {"max_refunds": 1.5}},
                {"enabled": True, "refund_limits": limits | {"max_amounts": {"USD": 1}}},
                {"enabled": True, "refund_limits": limits | {"max_amounts": {"usd": "5"}}},
                {"enabled": True, "refund_limits": limits | {"max_payment_age_days": 366}},
                {"enabled": True, "refund_limits": {"max_refunds": 1}},
                {"expected_hook_id": "1"}, {"expected_mode": "x"}, {"refund_limits_action": "x"},
                {"tool": {"id": "stripe_refund_payment", "enabled": True}}, {"tool": {"id": "stripe_invoice_list", "enabled": True}, "disabled_tools": []}):
        s, body, _ = api.call("PATCH", S, bad)
        check(s == 422 and body.get("error"), f"rejects {json.dumps(bad)[:70]} ({s})")
    s, body, _ = api.call("PATCH", S, raw=b"{nope")
    check(s == 422 and body == {"error": "Captain Stripe settings must be valid JSON"}, f"rejects bad JSON ({s} {body})")
    check(sql(f"SELECT settings ? 'captain' FROM integrations_hooks WHERE id = {hook}") == "f", "nothing saved")

    s, body, _ = api.call("PATCH", S, {"enabled": True})
    check(s == 200 and body["enabled"] is True, "enable")
    rev = body["policy_revision"]
    for stale in ({"expected_revision": "old"}, {"expected_hook_id": hook + 1}, {"expected_stripe_account_id": "acct_2"},
                  {"expected_mode": "live"}, {"refund_limits_action": "edit"}):
        s, body, _ = api.call("PATCH", S, {"refund_limits": limits, "enabled": True} | stale)
        check(s == 409 and body["error"] and body["settings"]["refund_limits"] is None, f"conflict {stale} ({s} {body})")
    s, body, _ = api.call("PATCH", S, {"tool": {"id": "stripe_invoice_list", "enabled": False}, "expected_revision": rev})
    check(s == 200 and body["disabled_tools"] == ["stripe_invoice_list"], "tool delta off")
    s, body, _ = api.call("PATCH", S, {"tool": {"id": "stripe_invoice_list", "enabled": True}})
    check(s == 200 and body["disabled_tools"] == [], "tool delta on")
    s, body, _ = api.call("PATCH", S, {"enabled": True, "refund_limits": limits, "refund_limits_action": "enable"})
    check(s == 200 and body["refund_limits"] == limits, "save limits")
    s, body, _ = api.call("PATCH", S, {"enabled": False})
    check(s == 200 and body["refund_limits"] is None, "disabling clears limits")
    s, body, _ = api.call("PATCH", S, {"enabled": True, "refund_limits": limits})
    check(s == 200, "limits saved again")
    n = int(sql(f"SELECT count(*) FROM audits WHERE auditable_type = 'Integrations::Hook' AND auditable_id = {hook} AND associated_id = {acct} AND user_id IS NOT NULL AND audited_changes::jsonb ? 'captain_stripe_settings'"))
    check(n == 6, f"one audit row per change ({n})")
    api.call("PATCH", S, {"enabled": True, "refund_limits": limits})
    check(int(sql(f"SELECT count(*) FROM audits WHERE auditable_id = {hook} AND auditable_type = 'Integrations::Hook'")) == n, "no audit row without a change")
    s, body, _ = api.call("GET", A + "/integrations/apps/stripe")
    check(s == 200 and "rt_SECRET" not in json.dumps(body), f"app listing hides the refresh token ({s})")

    print("captain setup")
    s, assistant, _ = api.call("POST", A + "/captain/assistants", {"assistant": {"name": "Cap", "description": "Support"}})
    check(s in (200, 201), f"assistant ({s})")
    s, web, _ = api.call("POST", A + "/inboxes", {"name": "Web", "channel": {"type": "web_widget", "website_url": "https://example.com"}})
    check(s == 200, f"widget inbox ({s})")
    api_inbox = int(sql(f"SELECT id FROM inboxes WHERE account_id = {acct} AND channel_type = 'Channel::Api' LIMIT 1"))
    for inbox in (web["id"], api_inbox):
        s, _, _ = api.call("POST", f"{A}/captain/assistants/{assistant['id']}/inboxes", {"inbox": {"inbox_id": inbox}, "inbox_id": inbox})
        check(s == 200, f"link inbox {inbox} ({s})")

    Q = "?website_token=" + web["website_token"]

    class Visitor:
        def __init__(self):
            s, body, _ = api.call("POST", "/api/v1/widget/config" + Q, {})
            assert s == 200, (s, body)
            self.h = {"X-Auth-Token": body["website_channel_config"]["auth_token"]}
            self.conv = None

        def say(self, text, *steps):
            script(*steps)
            if self.conv is None:
                s, body, _ = api.call("POST", "/api/v1/widget/conversations" + Q, {"message": {"content": text}, "contact": {}}, self.h)
                assert s == 200, (s, body)
                self.conv = int(sql(f"SELECT id FROM conversations WHERE account_id = {acct} AND display_id = {body['id']}"))
            else:
                s, body, _ = api.call("POST", "/api/v1/widget/messages" + Q, {"message": {"content": text}}, self.h)
                assert s == 200, (s, body)
            settle()

        def tap(self, message_id, value, *steps, wait_for=True):
            script(*steps)
            s, body, _ = api.call("PATCH", f"/api/v1/widget/messages/{message_id}" + Q,
                                  {"message": {"submitted_values": [{"title": "forged", "value": value}]}}, self.h)
            assert s == 200, (s, body)
            if wait_for:
                settle()

        def verify(self, address=EMAIL):
            MAIL.clear()
            # Codes are rate limited per address; every visitor here shares one
            sql("DELETE FROM pulsar_captain_state WHERE key LIKE 'sends:%'")
            self.say(f"my email is {address}", [("send_email_verification_code", {"email": address})], "sent a code")
            mail = wait(lambda: [m for m in MAIL if "verification" in m], "code mail")[-1]
            body = email.message_from_string(mail).get_payload(decode=True).decode()
            code = re.search(r"\b\d{6}\b", body).group(0)
            self.say(code, [("verify_email_code", {"code": code})], "verified")
            assert any("Verified" in r for r in tool_results()), tool_results()

        def last(self):
            return messages(self.conv)[-1]

        def public(self):
            return [m for m in messages(self.conv) if m["type"] == 1 and not m["private"]]

        def prompt(self):
            m = self.public()[-1]
            assert m["attrs"].get("items"), m
            return m

    def fresh(amount=1500, **kw):
        STRIPE.reset()
        STRIPE.charge("ch_1", amount, **kw)

    print("identity and reads")
    sql("DELETE FROM pulsar_captain_state")
    fresh()
    STRIPE.charge("ch_evil", customer="cus_evil")
    v = Visitor()
    v.say("what did I pay?", [("stripe_payment_list", {"customer_id": "cus_evil", "email": "evil@x.test"})], "please verify")
    check(not STRIPE.requests and any("verif" in r.lower() for r in tool_results()), "unverified visitor reaches no billing data")
    names = [t["function"]["name"] for t in LLM_SEEN[0]["tools"]]
    check({"stripe_find_customer", "stripe_payment_list", "stripe_invoice_list", "stripe_subscription_list",
           "stripe_refund_payment", "send_email_verification_code", "verify_email_code"} <= set(names), "tools offered")
    MAIL.clear()
    v.say("send it", [("send_email_verification_code", {"email": EMAIL})], "sent")
    code = re.search(r"\b\d{6}\b", wait(lambda: [m for m in MAIL if "verification" in m], "code mail")[-1].split("\r\n\r\n", 1)[1]).group(0)
    wrong = f"{(int(code) + 1) % 1000000:06d}"
    v.say(wrong, [("verify_email_code", {"code": wrong})], "no")
    check(any("wrong" in r for r in tool_results()), "wrong code refused")
    v.say(code, [("verify_email_code", {"code": code})], "ok")
    check(any("Verified" in r for r in tool_results()), "right code verifies")
    v.say("payments?", [("stripe_payment_list", {"customer_id": "cus_evil"})], "here they are")
    result = tool_results()[0]
    check("15.00 USD" in result and "ch_" not in result and "evil" not in result, "payments of the verified customer only, without IDs")
    check({q.get("customer") for m, p, q in STRIPE.requests if p == "/v1/charges"} == {"cus_jane"}, "model-supplied customer ignored")
    check(v.public()[-1]["content"] == "here they are", "reply posted")
    check(TOKEN not in json.dumps(LLM_SEEN), "LLM never sees the token")
    api.call("PATCH", S, {"tool": {"id": "stripe_invoice_list", "enabled": False}})
    v.say("invoices?", [("stripe_invoice_list", {})], "cannot")
    check("stripe_invoice_list" not in [t["function"]["name"] for t in LLM_SEEN[0]["tools"]]
          and not any(p == "/v1/invoices" for _, p, _ in STRIPE.requests), "disabled tool is not offered and reads nothing")
    api.call("PATCH", S, {"tool": {"id": "stripe_invoice_list", "enabled": True}})

    limited = Visitor()
    limited.say("hi", "x")
    sql("DELETE FROM pulsar_captain_state WHERE key LIKE 'sends:%'")
    MAIL.clear()
    for _ in range(6):
        limited.say("send", [("send_email_verification_code", {"email": EMAIL})], "x")
    check(any("Too many codes" in r for r in tool_results()) and len([m for m in MAIL if "verification" in m]) == 5, "code sends are rate limited")

    expired = json.dumps({"access_token": "old_SECRET", "refresh_token": "rt_SECRET", "expires_at": 0})
    sql(f"UPDATE integrations_hooks SET access_token = '{expired}' WHERE id = {hook}")
    v.say("payments?", [("stripe_payment_list", {})], "ok")
    check("15.00 USD" in tool_results()[0] and "rt_NEXT" in sql(f"SELECT access_token FROM integrations_hooks WHERE id = {hook}"),
          "an expired Stripe App token is refreshed and stored")
    sql(f"UPDATE integrations_hooks SET access_token = '{TOKEN}' WHERE id = {hook}")

    print("widget refund")

    def ask(visitor, text="refund please"):
        visitor.say(text, [("stripe_refund_payment", {})], "MODEL TEXT AFTER PROMPT")
        return visitor.prompt()

    def pick(visitor, prompt, index=0):
        visitor.tap(prompt["id"], prompt["attrs"]["items"][index]["value"])
        return visitor.prompt()

    fresh()
    v = Visitor()
    v.verify()
    p = ask(v)
    check(not STRIPE.refunds and "ch_1" not in json.dumps(p) and "MODEL TEXT" not in json.dumps(v.public()), "first call never refunds and posts only buttons")
    p2 = pick(v, p)
    check(not STRIPE.refunds and p2["attrs"]["items"][0]["title"] == "Yes, refund 15.00 USD", "picking only asks to confirm")
    v.tap(p["id"], p["attrs"]["items"][0]["value"])
    check(v.prompt()["id"] == p2["id"], "a prompt is answered once")
    v.tap(p2["id"], "ch_1")
    check(not STRIPE.refunds and "expired" in v.public()[-1]["content"], "a payment ID sent as a value is ignored")

    fresh()
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    STRIPE.delay = 1
    token = p2["attrs"]["items"][0]["value"]
    script()
    with ThreadPoolExecutor(8) as pool:
        list(pool.map(lambda _: v.tap(p2["id"], token, wait_for=False), range(8)))
    time.sleep(1.5)
    settle()
    check(len(STRIPE.refunds) == 1, f"concurrent confirm taps refund once ({len(STRIPE.refunds)})")
    r = STRIPE.refunds[0]
    check(r["charge"] == "ch_1" and r["amount"] == "1500" and len(r["key"] or "") == 64 and r["reason"] == "requested_by_customer", "refund request with idempotency key")
    check("on its way" in v.public()[-1]["content"], "customer told")
    notes = [m for m in messages(v.conv) if m["private"]]
    check(len(notes) == 1 and "re_1" in notes[0]["content"], "private note with refund ID")
    posted = len(v.public())
    for retry in (token, p2["attrs"]["items"][1]["value"]):  # the widget resends after a lost response
        v.tap(p2["id"], retry)
    stored = next(m for m in messages(v.conv) if m["id"] == p2["id"])["attrs"]["submitted_values"][0]["value"]
    check(len(STRIPE.refunds) == 1 and stored == token and len(v.public()) == posted,
          "a repeated or changed PATCH neither refunds again nor replaces the accepted answer")
    v.say("refund again", [("stripe_refund_payment", {"payment_id": "ch_1", "confirmed": True})], "done")
    check(len(STRIPE.refunds) == 1 and any("Refunded 15.00 USD" in r for r in tool_results()), "same payment again returns the earlier result")

    v = Visitor()  # a new conversation: no earlier result for ch_1
    v.verify()
    for name, kw, amount in (("over limit", {}, 6000), ("too old", {"created": NOW - 40 * 86400}, 1500),
                             ("disputed", {"disputed": True}, 1500), ("other currency", {"currency": "eur"}, 1500),
                             ("uncaptured", {"captured": False}, 1500)):
        fresh(amount, **kw)
        v.say("refund ch_1", [("stripe_refund_payment", {"payment_id": "ch_1", "confirmed": True})], "cannot")
        check(not STRIPE.refunds and any("not sent to Stripe" in r for r in tool_results()), f"refused: {name}")
    fresh()
    STRIPE.charge("ch_2", refunds={"data": [{"status": "succeeded", "created": NOW}] * 2, "has_more": False}, amount_refunded=200)
    v.say("refund", [("stripe_refund_payment", {})], "cannot")
    check(not STRIPE.refunds and any("number of refunds" in r for r in tool_results()), "refused: refund count")
    fresh()
    STRIPE.charge("ch_evil", customer="cus_evil")
    for bad in ("ch_evil", "ch_missing", "../customers", "cus_jane"):
        v.say("refund it", [("stripe_refund_payment", {"payment_id": bad})], "no")
        check(not STRIPE.refunds and any("No payment with that ID" in r for r in tool_results()), f"not owned: {bad}")

    fresh()
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    STRIPE.charges["ch_1"]["amount_refunded"] = 500
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    check(not STRIPE.refunds and "changed to 10.00 USD" in v.prompt()["content"], "changed amount asks again")

    fresh()
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    api.call("PATCH", S, {"enabled": False})
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    check(not STRIPE.refunds and "nothing was refunded" in v.public()[-1]["content"], "tap after refunds were turned off refunds nothing")
    api.call("PATCH", S, {"enabled": True, "refund_limits": limits})

    fresh()
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    sql(f"UPDATE conversations SET assignee_id = (SELECT user_id FROM account_users WHERE account_id = {acct} LIMIT 1) WHERE id = {v.conv}")
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    check(not STRIPE.refunds, "tap after an agent took over refunds nothing")

    fresh()
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    api.call("PATCH", S, {"enabled": True, "refund_limits": limits | {"max_amounts": {"usd": 1000}}})
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    check(not STRIPE.refunds and "nothing was refunded" in v.public()[-1]["content"], "limits lowered between prompt and confirmation")
    api.call("PATCH", S, {"enabled": True, "refund_limits": limits})

    fresh()
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    s, _, _ = api.call("PATCH", f"/api/v1/widget/messages/{p2['id']}" + Q,
                       {"message": {"submitted_values": [{"value": p2["attrs"]["items"][0]["value"]}]}}, Visitor().h)
    settle()
    check(s == 404 and not STRIPE.refunds, "another visitor cannot tap the prompt")
    stranger = Visitor()
    stranger.say("payments?", [("stripe_payment_list", {})], "verify first")
    check(any("verif" in r.lower() for r in tool_results()), "verification does not carry to another contact")
    sql(f"UPDATE integrations_hooks SET reference_id = 'acct_other' WHERE id = {hook}")
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    sql(f"UPDATE integrations_hooks SET reference_id = 'acct_1' WHERE id = {hook}")
    check(not STRIPE.refunds and "nothing was refunded" in v.public()[-1]["content"], "Stripe account switched between prompt and confirmation")

    off = f"UPDATE accounts SET feature_flags_ext_1 = feature_flags_ext_1 & ~(1::bigint << 11) WHERE id = {acct}"
    on = f"UPDATE accounts SET feature_flags_ext_1 = feature_flags_ext_1 | (1::bigint << 11) WHERE id = {acct}"
    for when in ("while waiting for confirmation", "right before the request"):
        fresh()
        v = Visitor()
        v.verify()
        p2 = pick(v, ask(v))
        if when.startswith("while"):
            sql(off)
        else:
            STRIPE.on_charge_list = lambda: sql(off)
        v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
        sql(on)
        check(not STRIPE.refunds and "nothing was refunded" in v.public()[-1]["content"], f"Stripe integration turned off {when}")

    for mode in ("drop", "500"):
        fresh()
        STRIPE.mode = mode
        v = Visitor()
        v.verify()
        p2 = pick(v, ask(v))
        v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
        last = v.public()[-1]["content"]
        check(len(STRIPE.refunds) == 1 and "do not know yet" in last and "on its way" not in last, f"{mode}: unknown outcome is not success")
        STRIPE.mode = "ok"
        v.say("refund again", [("stripe_refund_payment", {"payment_id": "ch_1"})], "unknown")
        check(len(STRIPE.refunds) == 1 and any("not known yet" in r for r in tool_results()), f"{mode}: never blindly retried")
        # Even after the marker is gone, a new confirmation by the customer reuses the idempotency key
        sql(f"DELETE FROM pulsar_captain_state WHERE key = 'request:{v.conv}:refund:ch_1'")
        v.say("refund again", [("stripe_refund_payment", {"payment_id": "ch_1"})], "x")
        p3 = v.prompt()
        check(len(STRIPE.refunds) == 1, f"{mode}: asking again only asks")
        v.tap(p3["id"], p3["attrs"]["items"][0]["value"])
        check(len(STRIPE.refunds) == 2 and STRIPE.refunds[1]["key"] == STRIPE.refunds[0]["key"], f"{mode}: same idempotency key after a day")

    fresh()
    STRIPE.mode = "reject"
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    check(len(STRIPE.refunds) == 1 and "nothing was refunded" in v.public()[-1]["content"], "rejection reported")

    api.call("PATCH", S, {"enabled": True, "refund_limits": limits | {"max_refunds": 1}})
    fresh()
    STRIPE.charge("ch_2", 900)
    pair = []
    for index in (0, 1):  # two conversations of one customer, each confirming another payment
        v = Visitor()
        v.verify()
        prompt = pick(v, ask(v), index)
        pair.append((v, prompt))
    STRIPE.delay = 1
    script()
    with ThreadPoolExecutor(2) as pool:
        list(pool.map(lambda x: x[0].tap(x[1]["id"], x[1]["attrs"]["items"][0]["value"], wait_for=False), pair))
    time.sleep(1.5)
    settle()
    check(len(STRIPE.refunds) == 1, f"two conversations cannot pass the refund count together ({len(STRIPE.refunds)})")
    api.call("PATCH", S, {"enabled": True, "refund_limits": limits})

    fresh()
    STRIPE.mode = "pending"
    v = Visitor()
    v.verify()
    p2 = pick(v, ask(v))
    v.tap(p2["id"], p2["attrs"]["items"][0]["value"])
    check("currently pending" in v.public()[-1]["content"], "a pending refund is not reported as done")

    print("typed confirmation")

    class ApiConversation(Visitor):
        def __init__(self):
            s, c, _ = api.call("POST", A + "/contacts", {"name": "Typed", "inbox_id": api_inbox})
            assert s == 200, (s, c)
            contact = c["payload"]["contact"]["id"]
            s, c, _ = api.call("POST", A + "/conversations", {"inbox_id": api_inbox, "contact_id": contact})
            assert s == 200, (s, c)
            self.display = c["id"]
            self.conv = int(sql(f"SELECT id FROM conversations WHERE account_id = {acct} AND display_id = {c['id']}"))
            sql(f"UPDATE conversations SET status = 2, assignee_id = NULL WHERE id = {self.conv}")

        def say(self, text, *steps):
            script(*steps)
            s, body, _ = api.call("POST", f"{A}/conversations/{self.display}/messages", {"content": text, "message_type": "incoming"})
            assert s == 200, (s, body)
            settle()

    refund_call = lambda **a: [("stripe_refund_payment", a)]
    fresh()
    t = ApiConversation()
    t.verify()
    t.say("refund, confirmed", refund_call(payment_id="ch_1", confirmed=True), "x")
    check(not STRIPE.refunds and "Reply yes to confirm" in t.last()["content"], "a confirmed flag alone never refunds")
    t.say("what about invoices?", "no invoices")
    t.say("yes", refund_call(confirmed=True), "x")
    check(not STRIPE.refunds, "a yes after Captain replied to something else does not refund")

    t = ApiConversation()
    t.verify()
    t.say("refund", refund_call(), "x")
    check("1. 15.00 USD" in t.last()["content"] and "None of these" in t.last()["content"], "numbered list")
    t.say("1", refund_call(choice=1), "x")
    check(not STRIPE.refunds and "Reply yes to confirm" in t.last()["content"], "choice asks to confirm")
    t.say("hmm, not sure", refund_call(confirmed=True), "ok")
    check(not STRIPE.refunds and any("clear yes" in r for r in tool_results()), "anything but yes refunds nothing")
    t.say("refund", refund_call(payment_id="ch_1"), "x")
    t.say("Yes, please!", refund_call(confirmed=True), "refunded")
    check(len(STRIPE.refunds) == 1 and any("Refunded 15.00 USD" in r for r in tool_results()), "explicit yes refunds once")
    t.say("yes", refund_call(payment_id="ch_1", confirmed=True), "already")
    check(len(STRIPE.refunds) == 1, "repeating yes does not refund twice")

    fresh()
    STRIPE.delay = 1
    t = ApiConversation()
    t.verify()
    t.say("refund", refund_call(payment_id="ch_1"), "x")
    script(*[refund_call(payment_id="ch_1", confirmed=True)] * 4, "a", "b", "c", "d")
    with ThreadPoolExecutor(4) as pool:
        list(pool.map(lambda _: api.call("POST", f"{A}/conversations/{t.display}/messages", {"content": "yes", "message_type": "incoming"}), range(4)))
    time.sleep(2)
    settle()
    check(len(STRIPE.refunds) == 1, f"concurrent yes messages refund once ({len(STRIPE.refunds)})")

    if os.environ.get("PLAYWRIGHT"):
        print("widget buttons in a browser")
        fresh()
        v = Visitor()
        v.verify()
        v.say("refund please", refund_call(), "x")
        out = subprocess.run(["node", os.path.join(os.path.dirname(os.path.abspath(__file__)), "e2e-widget-refund.js")],
                             env=os.environ | {"BASE": base, "WEBSITE_TOKEN": web["website_token"], "AUTH_TOKEN": v.h["X-Auth-Token"]},
                             capture_output=True, text=True)
        check(out.returncode == 0 and len(STRIPE.refunds) == 1, f"tapping the buttons refunds once ({out.stdout}{out.stderr[-600:]})")

    print("token refresh")
    fresh()
    t = ApiConversation()
    t.verify()
    expired = json.dumps({"access_token": "old", "refresh_token": "rt_SECRET", "expires_at": NOW - 10})
    sql(f"UPDATE integrations_hooks SET access_token = '{expired}' WHERE id = {hook}")
    needs_reauth = lambda: sql(f"SELECT COALESCE(settings ->> 'reauthorization_required', 'false') FROM integrations_hooks WHERE id = {hook}") == "true"
    STRIPE.token_status = 503
    t.say("payments?", [("stripe_payment_list", {})], "later")
    check(any("could not be reached" in r for r in tool_results()) and not needs_reauth(), "an outage while refreshing keeps the connection")
    STRIPE.token_status = 200
    t.say("payments?", [("stripe_payment_list", {})], "listed")
    check(any("15.00 USD" in r for r in tool_results()), "the next call refreshes the token")
    sql(f"UPDATE integrations_hooks SET access_token = '{expired}' WHERE id = {hook}")
    STRIPE.token_status = 400
    t.say("payments?", [("stripe_payment_list", {})], "later")
    check(needs_reauth(), "a refused refresh token asks the admin to reconnect")

    print("no tools without the feature")
    sql(f"UPDATE accounts SET feature_flags_ext_1 = feature_flags_ext_1 & ~(1::bigint << 20) WHERE id = {acct}")
    plain = Visitor()
    plain.say("hello", "hi there")
    check("tools" not in LLM_SEEN[0] and len(LLM_SEEN[0]["messages"]) == 2 and plain.public()[-1]["content"] == "hi there", "plain reply is unchanged")


if __name__ == "__main__":
    main()
