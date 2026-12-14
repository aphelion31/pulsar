-- Chatwoot post-4.20.3 schema delta: Personal canned responses (20261207084607).
-- Idempotent for fresh installs, upgrades, and existing Chatwoot databases.

ALTER TABLE canned_responses ADD COLUMN IF NOT EXISTS visibility integer DEFAULT 0 NOT NULL;
ALTER TABLE canned_responses ADD COLUMN IF NOT EXISTS created_by_id bigint;

INSERT INTO schema_migrations (version) VALUES
  ('20261207084607')
ON CONFLICT DO NOTHING;
