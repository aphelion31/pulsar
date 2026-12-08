-- Chatwoot post-4.20.3 schema delta: Shopify refresh token (20261130091705)
-- and conversation exports / batches (20261202172411, 20261202172547).
-- Idempotent for fresh installs, upgrades, and existing Chatwoot databases.

ALTER TABLE integrations_hooks ADD COLUMN IF NOT EXISTS shopify_refresh_token text;

CREATE INDEX IF NOT EXISTS index_active_data_exports_on_account_and_id
  ON data_exports (account_id, id) WHERE (status IN (0, 1));
CREATE INDEX IF NOT EXISTS index_data_exports_on_unexpired_completion
  ON data_exports (completed_at) WHERE (artifacts_expired_at IS NULL);
CREATE INDEX IF NOT EXISTS index_data_exports_on_initiated_by_id
  ON data_exports (initiated_by_id);

CREATE TABLE IF NOT EXISTS data_export_batches (
  id bigserial PRIMARY KEY,
  data_export_id bigint NOT NULL REFERENCES data_exports(id) ON DELETE CASCADE,
  run_id varchar NOT NULL,
  group_position integer NOT NULL,
  page_position integer NOT NULL,
  conversation_ids bigint[],
  start_cursor jsonb,
  storage_prefix varchar,
  completed_at timestamp,
  created_at timestamp NOT NULL,
  updated_at timestamp NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS index_data_export_batches_on_run_and_position
  ON data_export_batches (data_export_id, run_id, group_position, page_position);

INSERT INTO schema_migrations (version) VALUES
  ('20261130091705'),
  ('20261202172411'),
  ('20261202172547')
ON CONFLICT DO NOTHING;
