-- Chatwoot 4.20.3 schema delta (20261123141421, 20261123141424, 20261124153923).
-- Safe on every start and on an existing Chatwoot database: DDL statements use IF NOT EXISTS
-- and data normalization runs once, guarded by the upstream version row in schema_migrations.

CREATE TABLE IF NOT EXISTS contact_identity_signing_keys (
  id bigserial PRIMARY KEY,
  account_id bigint NOT NULL,
  inbox_id bigint NOT NULL,
  secret varchar NOT NULL,
  created_at timestamp(6) NOT NULL,
  updated_at timestamp(6) NOT NULL
);

CREATE INDEX IF NOT EXISTS index_contact_identity_signing_keys_on_account_id
  ON contact_identity_signing_keys (account_id);
CREATE INDEX IF NOT EXISTS index_contact_identity_signing_keys_on_inbox_id
  ON contact_identity_signing_keys (inbox_id);

ALTER TABLE contacts ADD COLUMN IF NOT EXISTS verified_attributes jsonb NOT NULL DEFAULT '{}'::jsonb;

DO $$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20261124153923') THEN
    -- Normalize mixed-case company domains in ID order per (account_id, lower(domain)):
    -- existing lowercase company wins; otherwise lowest ID gets the lowercase spelling;
    -- other duplicate-case rows and their contact links remain untouched.
    WITH candidates AS (
      SELECT id, account_id, lower(domain) AS lower_domain,
             row_number() OVER (PARTITION BY account_id, lower(domain) ORDER BY id ASC) AS rn
      FROM companies
      WHERE domain IS NOT NULL AND domain <> lower(domain)
    )
    UPDATE companies c
    SET domain = cand.lower_domain
    FROM candidates cand
    WHERE c.id = cand.id
      AND cand.rn = 1
      AND NOT EXISTS (
        SELECT 1 FROM companies existing
        WHERE existing.account_id = cand.account_id
          AND existing.domain = cand.lower_domain
      );

    INSERT INTO schema_migrations (version) VALUES
      ('20261123141421'), ('20261123141424'), ('20261124153923')
    ON CONFLICT DO NOTHING;
  END IF;
END $$;
