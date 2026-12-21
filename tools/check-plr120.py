#!/usr/bin/env python3
"""HTTP characterization against a seeded, disposable local PLR-120 database."""
import hashlib
import json
import os
import subprocess
import urllib.error
import urllib.request
from urllib.parse import urlparse

base = os.environ['BASE'].rstrip('/')
db = os.environ['DATABASE_URL']
assert urlparse(base).hostname in ('localhost', '127.0.0.1')
assert urlparse(db).hostname in ('localhost', '127.0.0.1')
assert urlparse(db).path.startswith('/pulsar_wt_plr120_')
auth = {}


def call(method, path, body=None, status=200):
    headers = dict(auth)
    data = None if body is None else json.dumps(body).encode()
    if data is not None:
        headers['Content-Type'] = 'application/json'
    request = urllib.request.Request(base + path, data=data, headers=headers, method=method)
    try:
        response = urllib.request.urlopen(request, timeout=15)
    except urllib.error.HTTPError as error:
        response = error
    with response:
        raw = response.read()
        assert response.code == status, (method, path, response.code, raw)
        if path == '/auth/sign_in':
            auth.update({key: response.headers[key] for key in ('access-token', 'client', 'uid')})
        return json.loads(raw) if raw else None


def sql(query):
    return subprocess.check_output(['psql', db, '-XAtq', '-v', 'ON_ERROR_STOP=1', '-c', query], text=True).strip()


call('POST', '/auth/sign_in', {'email': 'admin@example.com', 'password': 'Password123!'})
account = '/api/v1/accounts/1'
contact = int(sql("INSERT INTO contacts (account_id,name,created_at,updated_at) VALUES (1,'PLR-120',now(),now()) RETURNING id"))
notes = f'{account}/contacts/{contact}/notes'
assert call('GET', notes)['meta'] == {'total_count': 0, 'page': 1, 'total_pages': 0}
first = call('POST', notes, {'content': 'oldest'})
sql('UPDATE account_users SET role = 0 WHERE account_id = 1 AND user_id = 1')
assert call('GET', notes) == {'meta': {'total_count': 1, 'page': 1, 'total_pages': 1}, 'payload': [first]}
sql(f"INSERT INTO notes (account_id,contact_id,user_id,content,created_at,updated_at) SELECT 1,{contact},1,'later',now(),now() FROM generate_series(1,20)")
page = call('GET', notes)
assert page['meta'] == {'total_count': 21, 'page': 1, 'total_pages': 2}
ids = [n['id'] for n in page['payload']]
assert len(ids) == 20 and ids == sorted(ids, reverse=True)
assert call('GET', notes + '?page=2') == {'meta': {'total_count': 21, 'page': 2, 'total_pages': 2}, 'payload': [first]}
assert call('GET', notes + '?page=3')['payload'] == []
sql('UPDATE account_users SET role = 1 WHERE account_id = 1 AND user_id = 1')
print('PASS: notes page size, agent access, metadata, tied timestamps, last and empty pages')

portals = account + '/portals'
call('POST', portals, {'portal': {'name': 'PLR-120', 'slug': 'plr120', 'config': {'allowed_locales': ['en']}}})
portal = portals + '/plr120'
categories = portal + '/categories'
category = {'name': 'Invoices', 'slug': 'invoices', 'locale': 'en'}
for field in ('parent_category_id', 'associated_category_id'):
    call('POST', categories, {'category': {**category, field: 999999}}, 422)
assert sql("SELECT count(*) FROM categories WHERE slug = 'invoices'") == '0'
parent = call('POST', categories, {'category': {**category, 'slug': 'parent'}})['payload']['id']
child = call('POST', categories, {'category': {**category, 'parent_category_id': parent, 'associated_category_id': parent}})['payload']['id']
call('POST', portal + '/articles', {'article': {'title': 'Article', 'author_id': 1, 'category_id': 999999}}, 422)
sql(f'DELETE FROM categories WHERE id={parent}')
result = call('PATCH', categories + f'/{child}', {'category': {'name': 'Still editable', 'parent_category_id': parent, 'associated_category_id': parent}})
assert result['payload']['name'] == 'Still editable'
print('PASS: missing category links rejected without a partial insert, stale links still editable')

assert sql("SELECT count(*) FROM schema_migrations WHERE version='20261215125127'") == '1'
inbox = call('POST', account + '/inboxes', {'name': 'PLR-120 API', 'channel': {'type': 'api'}})['id']
api_identifier = sql(f'SELECT a.identifier FROM channel_api a JOIN inboxes i ON i.channel_id=a.id WHERE i.id={inbox}')
digest = hashlib.sha256(b'customer-120').hexdigest()
marks = json.dumps({'identifier': {'digest': digest, 'source': 'jwt'}})
sql(f"UPDATE contacts SET identifier='customer-120', verified_attributes='{marks}' WHERE id={contact}")
mergee = int(sql("INSERT INTO contacts (account_id,name,created_at,updated_at) VALUES (1,'Mergee',now(),now()) RETURNING id"))
proof = sql(f"INSERT INTO contact_inboxes (contact_id,inbox_id,source_id,verified_identifier,hmac_verified,created_at,updated_at) VALUES ({contact},{inbox},'proof-120','customer-120',true,now(),now()) RETURNING id")
legacy = sql(f"INSERT INTO contact_inboxes (contact_id,inbox_id,source_id,hmac_verified,created_at,updated_at) VALUES ({mergee},{inbox},'legacy-120',true,now(),now()) RETURNING id")
call('POST', account + '/actions/contact_merge', {'base_contact_id': contact, 'mergee_contact_id': mergee})
assert sql(f'SELECT count(*) FROM contact_inboxes WHERE contact_id={contact} AND id IN ({proof},{legacy}) AND NOT hmac_verified') == '2'
public = f'/public/api/v1/inboxes/{api_identifier}/contacts'
conv = call('POST', public + '/proof-120/conversations', {})
shown = call('GET', f"{account}/conversations/{conv['id']}")
assert shown['meta']['hmac_verified'] is True
assert 'verified_identifier' not in shown['contact_inbox']
assert [c['uuid'] for c in call('GET', public + '/proof-120/conversations')] == [conv['uuid']]
assert call('GET', public + '/legacy-120/conversations') == []
sql(f"UPDATE contacts SET identifier='changed-120' WHERE id={contact}")
assert call('GET', f"{account}/conversations/{conv['id']}")['meta']['hmac_verified'] is False
print('PASS: migration version, same-inbox merge, HMAC clear, proof visibility and stale proof invalidation')
