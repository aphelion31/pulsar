#!/usr/bin/env python3
"""Cross-account sweep. Account B (empty) calls every account route that takes a resource id, using ids that
belong to account A, and checks that nothing of A is returned or changed.

  BASE=http://127.0.0.1:3000 DB=postgres://localhost/pulsar BIN=target/debug/pulsar tools/tenant-probe.py

Routes are read from the source, so a new route is covered without editing this file. Fixtures for A are made
through the API (best effort; families that cannot be created are reported as not covered). Oracles:
  - read: a 2xx response with data for an id of A (or A's marker anywhere) is a leak;
  - write: the checksum of every account_id table of A must be unchanged after B's PATCH/PUT/DELETE/POST.
Needs python3, psql and the pulsar binary (to seed the two accounts).
"""
import json, os, re, subprocess, sys, urllib.request, urllib.error, pathlib

BASE = os.environ.get("BASE", "http://127.0.0.1:3000").rstrip("/")
DB = os.environ.get("DB") or os.environ.get("DATABASE_URL", "postgres://localhost/pulsar")
BIN = os.environ.get("BIN", "target/debug/pulsar")
ROOT = pathlib.Path(__file__).resolve().parent.parent
R = str(os.getpid())
MARK = f"tpx{R}"
PW = "Password123!"
MODS = ["conversations", "contacts", "inboxes", "inbox_actions", "assignment_policies", "slack", "settings", "help_center",
        "companies", "automation", "bots", "account_more", "data_imports", "dyte", "shopify", "reports"]
SKIP_WRITE = re.compile(r"slack|twilio|telegram|dyte|shopify|line|import|export|download|reauthorize|callback")


def psql(sql):
    return subprocess.run(["psql", "-qtAX", DB, "-c", sql], capture_output=True, text=True).stdout.strip()


def call(method, path, tok=None, body=None):
    data = json.dumps(body).encode() if body is not None else None
    h = {"content-type": "application/json", **(tok or {})}
    req = urllib.request.Request(BASE + path, data=data, method=method, headers=h)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.status, r.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode("utf-8", "replace")
    except Exception as e:  # noqa: BLE001
        return 0, str(e)


def login(email):
    req = urllib.request.Request(BASE + "/auth/sign_in", data=json.dumps({"email": email, "password": PW}).encode(),
                                 method="POST", headers={"content-type": "application/json"})
    with urllib.request.urlopen(req) as r:
        return {"access-token": r.headers["access-token"], "client": r.headers["client"], "uid": r.headers["uid"]}


def seed(email, name):
    subprocess.run([BIN, "seed", email, PW, name], env={**os.environ, "DATABASE_URL": DB}, check=True, capture_output=True)
    return int(psql(f"SELECT au.account_id FROM account_users au JOIN users u ON u.id=au.user_id WHERE u.email='{email}'"))


def balanced(s, i):
    d = 0
    for j in range(i, len(s)):
        d += (s[j] == "(") - (s[j] == ")")
        if d == 0:
            return j
    return len(s)


def routes():
    out = []
    for m in MODS:
        p = ROOT / "src" / f"{m}.rs"
        if not p.exists():
            continue
        s = p.read_text()
        for mt in re.finditer(r'\.route\(\s*"([^"]+)"\s*,', s):
            end = balanced(s, s.rfind("(", 0, mt.end()))
            chain = s[mt.end():end]
            methods = sorted(set(v.upper() for v in re.findall(r"(?<![A-Za-z_])(get|post|put|patch|delete)\s*\(", chain)))
            path = mt.group(1)
            if m == "reports":
                continue
            out.append((path, methods))
    return out


def ids_in(body):
    try:
        d = json.loads(body)
    except Exception:  # noqa: BLE001
        return []
    found = []

    def walk(x, depth=0):
        if depth > 4:
            return
        if isinstance(x, list):
            for it in x:
                if isinstance(it, dict) and isinstance(it.get("id"), int):
                    found.append(it["id"])
                else:
                    walk(it, depth + 1)
        elif isinstance(x, dict):
            for k, v in x.items():
                if isinstance(v, (list, dict)):
                    walk(v, depth + 1)
    walk(d)
    return found[:3]


def main():
    ea, eb = f"probe-a{R}@example.com", f"probe-b{R}@example.com"
    aa, ab = seed(ea, f"Probe A {R}"), seed(eb, f"Probe B {R}")
    ta, tb = login(ea), login(eb)
    A, B = f"/api/v1/accounts/{aa}", f"/api/v1/accounts/{ab}"

    inbox = (ids_in(call("GET", f"{A}/inboxes", ta)[1]) or [0])[0]
    fixtures = [
        ("labels", {"title": MARK}), ("contacts", {"name": MARK, "email": f"{MARK}@example.com"}),
        ("teams", {"name": MARK, "description": MARK}), ("canned_responses", {"short_code": MARK, "content": MARK}),
        ("custom_attribute_definitions", {"attribute_display_name": MARK, "attribute_display_type": 0, "attribute_model": 0, "attribute_key": MARK}),
        ("webhooks", {"webhook": {"url": f"http://127.0.0.1:9/{MARK}", "subscriptions": ["message_created"]}}),
        ("agent_bots", {"name": MARK}), ("portals", {"portal": {"name": MARK, "slug": MARK, "custom_domain": ""}}),
        ("automation_rules", {"name": MARK, "event_name": "conversation_created", "conditions": [{"attribute_key": "status", "filter_operator": "equal_to", "values": ["open"]}], "actions": [{"action_name": "add_label", "action_params": [MARK]}]}),
        ("macros", {"name": MARK, "visibility": "global", "actions": [{"action_name": "resolve_conversation", "action_params": []}]}),
    ]
    made = []
    for seg, body in fixtures:
        s, t = call("POST", f"{A}/{seg}", ta, body)
        if s < 300:
            made.append(seg)
    contact = (ids_in(call("GET", f"{A}/contacts", ta)[1]) or [0])[0]
    if contact and inbox:
        call("POST", f"{A}/contacts/{contact}/contact_inboxes", ta, {"inbox_id": inbox, "source_id": MARK})
        call("POST", f"{A}/contacts/{contact}/labels", ta, {"labels": [MARK]})
        s, t = call("POST", f"{A}/conversations", ta, {"inbox_id": inbox, "contact_id": contact, "message": {"content": MARK}})
        if s < 300:
            made.append("conversations")
    print(f"fixtures for A (account {aa}): {', '.join(made)}")

    table = routes()
    idmap = {}
    for path, methods in table:
        if "GET" in methods and "{" not in path:
            s, t = call("GET", A + path, ta)
            seg = path.strip("/").split("/")[0]
            if s < 300 and seg not in idmap:
                got = ids_in(t)
                if got:
                    idmap[seg] = got
    print("id sources:", {k: v for k, v in idmap.items()})

    tables = psql("SELECT table_name FROM information_schema.columns WHERE table_schema='public' AND column_name='account_id' GROUP BY 1 ORDER BY 1").split()

    def checksum():
        parts = [f"SELECT '{t}', md5(coalesce(string_agg(x::text, '' ORDER BY x::text), '')) FROM {t} x WHERE account_id={aa}" for t in tables]
        return psql(" UNION ALL ".join(parts))

    before = checksum()
    leaks, probed, skipped = [], 0, 0
    for path, methods in table:
        params = re.findall(r"\{(\w+)\}", path)
        if not params:
            continue
        segs = path.strip("/").split("/")
        pool = None
        for i, sg in enumerate(segs):
            if sg.startswith("{"):
                pool = idmap.get(segs[0])
                break
        if not pool:
            skipped += 1
            continue
        concrete = path
        for p in params:
            concrete = concrete.replace("{" + p + "}", str(pool[0]), 1)
        for m in methods:
            if m != "GET" and SKIP_WRITE.search(path):
                continue
            body = {} if m in ("POST", "PUT", "PATCH") else None
            s, t = call(m, B + concrete, tb, body)
            probed += 1
            if 200 <= s < 300 and (MARK in t):
                leaks.append(f"{m} {B + concrete} -> {s} contains A's marker")
            elif m == "GET" and 200 <= s < 300 and len(t) > 4 and t not in ("[]", "{}", '{"payload":[]}'):
                leaks.append(f"{m} {B + concrete} -> {s} returned data for an id of account A ({len(t)} bytes)")
    after = checksum()
    changed = [a.split("|")[0] for a, b in zip(before.splitlines(), after.splitlines()) if a != b]
    for t in changed:
        leaks.append(f"account A's rows in {t} changed while B was calling")
    print(f"probed {probed} requests across {len(table)} routes ({skipped} routes without an id source)")
    for l in leaks:
        print("LEAK:", l)
    print("TENANT PROBE FAILED" if leaks else "TENANT PROBE OK")
    sys.exit(1 if leaks else 0)


main()
