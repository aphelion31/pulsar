#!/usr/bin/env python3
"""End-to-end check of sign-in codes for new devices and of failed email replies, with a mock SMTP server.

Needs a THROWAWAY database with migrations/0001_schema.sql and later loaded:

    DATABASE_URL=postgres://... PSQL="docker exec -i <name> psql -U postgres -d pulsar" \
      tools/device-verification-test.py /path/to/pulsar
"""
import email, json, os, re, socket, socketserver, subprocess, sys, tempfile, threading, time
import urllib.error, urllib.request

PSQL = os.environ["PSQL"].split()
ADMIN, PASSWORD = f"device-{int(time.time())}@example.com", "Password123!"
MAILS = []


class Smtp(socketserver.StreamRequestHandler):
    def handle(self):
        say = lambda line: self.wfile.write((line + "\r\n").encode())
        say("220 mock")
        while line := self.rfile.readline().decode(errors="replace"):
            cmd = line[:4].upper()
            if cmd == "DATA":
                say("354 go")
                body = b""
                while (row := self.rfile.readline()) != b".\r\n":
                    body += row
                MAILS.append(email.message_from_bytes(body))
            elif cmd == "QUIT":
                return say("221 bye")
            say("250 ok")


def check(cond, msg):
    if not cond:
        raise AssertionError(msg)
    print("  ok", msg)


def sql(q):
    return subprocess.run(PSQL + ["-qAt", "-v", "ON_ERROR_STOP=1", "-c", q], check=True, capture_output=True, text=True).stdout.strip()


def wait_for(test, what):
    for _ in range(60):
        if value := test():
            return value
        time.sleep(0.25)
    raise AssertionError(f"timed out: {what}")


def config(name, value):
    row = json.dumps({"value": value}).replace("'", "''")
    sql(f"INSERT INTO installation_configs (name, serialized_value, created_at, updated_at) VALUES ('{name}', '{row}', now(), now())"
        " ON CONFLICT (name) DO UPDATE SET serialized_value = EXCLUDED.serialized_value")


def main(binary):
    smtp = socketserver.ThreadingTCPServer(("127.0.0.1", 0), Smtp)
    smtp.daemon_threads = True
    threading.Thread(target=smtp.serve_forever, daemon=True).start()
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    base = f"http://127.0.0.1:{port}"
    env = os.environ | {
        "BIND": f"127.0.0.1:{port}", "FRONTEND_URL": base, "SECRET_KEY_BASE": "device-test-secret-0123456789abcdef",
        "SMTP_ADDRESS": "127.0.0.1", "SMTP_PORT": str(smtp.server_address[1]), "SMTP_ENABLE_STARTTLS_AUTO": "false",
    }
    log = tempfile.NamedTemporaryFile("w+", delete=False)
    server = subprocess.Popen([binary], env=env, stdout=log, stderr=subprocess.STDOUT)

    def call(method, path, body=None, headers=None):
        req = urllib.request.Request(base + path, method=method, data=json.dumps(body or {}).encode(),
                                     headers={"content-type": "application/json", "user-agent": "Mozilla/5.0 (Windows NT 10.0) Chrome/140.0 Safari/537.36"} | (headers or {}))
        try:
            with urllib.request.urlopen(req, timeout=20) as r:
                return r.status, json.loads(r.read() or b"{}"), r.headers
        except urllib.error.HTTPError as e:
            raw = e.read()
            return e.code, json.loads(raw) if raw[:1] in (b"{", b"[") else raw.decode(), e.headers

    def sign_in(cookie=None):
        return call("POST", "/auth/sign_in", {"email": ADMIN, "password": PASSWORD}, {"cookie": cookie} if cookie else None)

    def redeem(token, code, **extra):
        return call("POST", "/auth/sign_in", {"mfa_token": token, "otp_code": code, **extra})

    def code_from(mail):
        return re.search(r"<strong>(\d{6})</strong>", mail.get_payload(decode=True).decode()).group(1)

    try:
        def up():
            assert server.poll() is None, open(log.name).read()[-3000:]
            try:
                return urllib.request.urlopen(base + "/health", timeout=2).status == 200
            except OSError:
                return False
        wait_for(up, "server start")
        subprocess.run([binary, "seed", ADMIN, PASSWORD, "DeviceCo"], env=env, check=True, capture_output=True)

        sql("DELETE FROM installation_configs WHERE name LIKE 'DEVICE_VERIFICATION_%'")
        check(sign_in()[0] == 200 and not MAILS, "off by default: the password is enough")
        config("DEVICE_VERIFICATION_ENABLED", True)

        status, body, _ = sign_in()
        check(status == 206 and body["verification_channel"] == "email" and "data" not in body, "a new device gets a challenge, not a session")
        code = code_from(MAILS[-1])
        check(MAILS[-1]["To"] == ADMIN and code not in json.dumps(body), "the code is only in the email")
        token, wrong = body["mfa_token"], f"{(int(code) + 1) % 10**6:06d}"
        check(redeem(token, wrong)[0] == 400, "a wrong code is refused")
        status, _, headers = redeem(token, code)
        cookie = (headers["set-cookie"] or "").split(";")[0]
        check(status == 200 and headers["access-token"] and cookie.startswith("pulsar_device_"), "the right code signs in and trusts the device")
        check(redeem(token, code)[0] == 400, "a code works once")
        wait_for(lambda: any("new device" in m["Subject"] for m in MAILS), "new device mail")
        check(True, "the user is told about the new device")

        status, _, session = sign_in(cookie)
        check(status == 200, "a trusted device needs no code")
        auth = {k: session[k] for k in ("access-token", "client", "uid", "token-type")}
        check(call("DELETE", "/api/v1/profile/trusted_devices", headers=auth)[0] == 200 and sign_in(cookie)[0] == 206, "clearing trusted devices asks for a code again")

        _, body, _ = sign_in()
        code = code_from(MAILS[-1])
        for _ in range(5):
            redeem(body["mfa_token"], f"{(int(code) + 1) % 10**6:06d}")
        check(redeem(body["mfa_token"], code)[0] == 400, "five wrong codes lock the challenge")
        _, body, _ = sign_in()
        time.sleep(61)  # the per-user limit of the second sign-in step
        status, _, headers = redeem(body["mfa_token"], code_from(MAILS[-1]), remember_device=False)
        check(status == 200 and not headers["set-cookie"], "an unticked box leaves the device untrusted")

        config("DEVICE_VERIFICATION_EXEMPT_EMAILS", f"x@example.com\n{ADMIN}")
        check(sign_in()[0] == 200, "exempt emails skip the code")

        account = sql(f"SELECT au.account_id FROM account_users au JOIN users u ON u.id = au.user_id WHERE u.email = '{ADMIN}' LIMIT 1")
        channel = sql(f"INSERT INTO channel_email (account_id, email, forward_to_email, created_at, updated_at) VALUES ({account}, 'help-{port}@example.com', 'fwd-{port}@example.com', now(), now()) RETURNING id")
        inbox = sql(f"INSERT INTO inboxes (channel_id, account_id, name, channel_type, created_at, updated_at) VALUES ({channel}, {account}, 'Mail', 'Channel::Email', now(), now()) RETURNING id")

        def reply(contact_email):
            value = f"'{contact_email}'" if contact_email else "NULL"
            contact = sql(f"INSERT INTO contacts (name, email, account_id, created_at, updated_at) VALUES ('C', {value}, {account}, now(), now()) RETURNING id")
            ci = sql(f"INSERT INTO contact_inboxes (contact_id, inbox_id, source_id, created_at, updated_at) VALUES ({contact}, {inbox}, 'c{contact}', now(), now()) RETURNING id")
            display = sql(f"INSERT INTO conversations (account_id, inbox_id, status, contact_id, contact_inbox_id, last_activity_at, created_at, updated_at) VALUES ({account}, {inbox}, 0, {contact}, {ci}, now(), now(), now()) RETURNING display_id")
            status, body, _ = call("POST", f"/api/v1/accounts/{account}/conversations/{display}/messages", {"content": "Hello", "message_type": 1}, auth)
            assert status == 200, body
            return body["id"]

        good, bad = reply("cust@example.com"), reply(None)
        wait_for(lambda: sql(f"SELECT source_id FROM messages WHERE id = {good}"), "email reply sent")
        check(any(m["To"] == "cust@example.com" for m in MAILS), "an email reply is sent, with a numeric message_type")
        wait_for(lambda: sql(f"SELECT status FROM messages WHERE id = {bad}") == "3", "email reply failed")
        check("no email" in sql(f"SELECT content_attributes->>'external_error' FROM messages WHERE id = {bad}"), "a failed email reply shows its reason")
        print("PASS")
    except BaseException:
        print(open(log.name).read()[-3000:], file=sys.stderr)
        raise
    finally:
        server.kill()


if __name__ == "__main__":
    main(sys.argv[1])
