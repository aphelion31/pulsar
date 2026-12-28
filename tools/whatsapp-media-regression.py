#!/usr/bin/env python3
"""Synthetic WhatsApp media regression. Leaves fixtures intact; never cleans the database.

Start Pulsar separately with WHATSAPP_CLOUD_BASE_URL=http://127.0.0.1:35130,
BIND=127.0.0.1:35129, a disposable database (account 1), and isolated storage.
Set PGHOST to the temporary Unix socket directory, PGPORT to its port and
MEDIA_TEST_API_TOKEN to a synthetic administrator token from that database.
"""
import hashlib
import hmac
import json
import os
import subprocess
import threading
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

if not os.path.isabs(os.environ["PGHOST"]) or not os.environ["PGPORT"].isdigit():
    raise SystemExit("Use a disposable local Unix socket")
BASE = "http://127.0.0.1:35129"
API_TOKEN = os.environ["MEDIA_TEST_API_TOKEN"]
APP_SECRET = "synthetic-whatsapp-media-secret"
TOKEN = "synthetic-whatsapp-media-token"
KINDS = {
    "image": ("image/jpeg", 0),
    "audio": ("audio/ogg", 1),
    "voice": ("audio/ogg", 1),
    "video": ("video/mp4", 2),
    "document": ("application/pdf", 3),
    "sticker": ("image/webp", 0),
}


def sql(query):
    return subprocess.check_output(["psql", "-X", "-qAt", "-v", "ON_ERROR_STOP=1", "-d", "postgres", "-c", query], text=True).strip()


def request(url, data=None, headers=None):
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with opener.open(urllib.request.Request(url, data=data, headers=headers or {}), timeout=20) as response:
        return response.status, response.headers, response.read()


def media(kind):
    return ('synthetic-' + kind).encode()


class Graph(BaseHTTPRequestHandler):
    fail = True
    def do_GET(self):
        if self.headers.get("Authorization") != "Bearer " + TOKEN:
            self.send_error(401)
            return
        if Graph.fail:
            Graph.fail = False
            self.send_error(503)
            return
        path = self.path.split("?")[0]
        if path.startswith("/v13.0/") and path[7:] in KINDS:
            body = json.dumps({"url": "http://127.0.0.1:35130/file/" + path[7:]}).encode()
        elif path.startswith("/file/") and path[6:] in KINDS:
            body = media(path[6:])
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


def main():
    run = uuid.uuid4().hex
    phone = "1555" + str(int(run[:12], 16))
    sender = "1999" + str(int(run[12:24], 16))
    config = json.dumps({"api_key": TOKEN, "app_secret": APP_SECRET, "phone_number_id": "123", "business_account_id": "456"})
    inbox = int(sql(f"WITH channel AS (INSERT INTO channel_whatsapp (account_id, phone_number, provider, provider_config, created_at, updated_at) VALUES (1, '{phone}', 'whatsapp_cloud', '{config}'::jsonb, now(), now()) RETURNING id) INSERT INTO inboxes (channel_id, account_id, name, channel_type, created_at, updated_at) SELECT id, 1, 'synthetic WhatsApp media {run}', 'Channel::Whatsapp', now(), now() FROM channel RETURNING id"))
    server = ThreadingHTTPServer(("127.0.0.1", 35130), Graph)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for kind, (mime, file_type) in KINDS.items():
            source = f"synthetic-{run}-{kind}"
            message = {"id": source, "from": sender, "type": kind, kind: {"id": kind, "mime_type": mime, **({"filename":"Résumé 2026.pdf"} if kind=="document" else {}), **({"caption":"synthetic caption"} if kind in ("image","video") else {})}}
            payload = json.dumps({"object": "whatsapp_business_account", "entry": [{"changes": [{"field": "messages", "value": {"metadata": {"phone_number_id": "123"}, "contacts": [{"wa_id": sender, "profile": {"name": "Synthetic"}}], "messages": [message]}}]}]}, separators=(",", ":")).encode()
            signature = hmac.new(APP_SECRET.encode(), payload, hashlib.sha256).hexdigest()
            if kind == 'image':
                try:
                    status,_,_=request(f"{BASE}/webhooks/whatsapp/{phone}", payload, {"content-type":"application/json", "x-hub-signature-256":"sha256="+signature})
                except urllib.error.HTTPError as e: status=e.code
                assert status == 503, ('transient Graph failure must be retriable',status)
            for _ in range(2):
                status, _, _ = request(f"{BASE}/webhooks/whatsapp/{phone}", payload, {"content-type": "application/json", "x-hub-signature-256": "sha256=" + signature})
                assert status == 200, (kind, status)
            rows = sql(f"SELECT concat_ws('|', m.id, a.file_type, b.id, b.content_type, b.filename) FROM messages m LEFT JOIN attachments a ON a.message_id=m.id LEFT JOIN active_storage_attachments sa ON sa.record_type='Attachment' AND sa.record_id=a.id LEFT JOIN active_storage_blobs b ON b.id=sa.blob_id WHERE m.inbox_id={inbox} AND m.source_id='{source}' ORDER BY m.id")
            lines = rows.splitlines()
            assert len(lines) == 1, (kind, "dedup", lines)
            fields = lines[0].split("|")
            assert len(fields) == 5, (kind, "missing attachment", fields)
            _, actual_type, _, actual_mime, filename = fields
            if kind == "document":
                assert filename == "Résumé 2026.pdf"
            assert int(actual_type) == file_type and actual_mime == mime, (kind, fields)
            display = int(sql(f"SELECT display_id FROM conversations WHERE inbox_id={inbox}"))
            _, _, data = request(f"{BASE}/api/v1/accounts/1/conversations/{display}/messages", headers={"api_access_token": API_TOKEN})
            message = next(m for m in json.loads(data)["payload"] if str(m["id"]) == fields[0])
            url = message["attachments"][0]["data_url"]
            assert url.startswith("/rails/active_storage/")
            status, headers, content = request(BASE + url)
            assert status == 200 and content == media(kind), (kind, status, content)
            assert headers.get("Content-Type") == mime, (kind, headers.get("Content-Type"))
            print(f"{kind}: webhook, dedup, signed bytes, MIME passed", flush=True)
    finally:
        server.shutdown()
    print(f"Synthetic inbox {inbox} retained")


if __name__ == "__main__":
    main()