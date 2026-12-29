-- Row-level security by account.
--
-- The policies read the transaction-local setting `app.account_id`, which Pulsar sets (set_config(..., true))
-- for every statement an account route runs when it starts with TENANT_RLS=1. With the setting present a
-- statement only sees, and can only write, rows of that account. With it absent (Rails, webhooks, the widget,
-- the platform API, background tasks) the policies allow everything, so applying this migration changes
-- nothing for them.
--
-- Re-run `SELECT pulsar_apply_rls();` after adding a table with an account_id column.

-- Session-level on purpose: this file usually runs outside a transaction (psql -f).
SET client_min_messages = warning;

CREATE OR REPLACE FUNCTION app_account_id() RETURNS bigint
LANGUAGE sql STABLE AS
$$ SELECT NULLIF(current_setting('app.account_id', true), '')::bigint $$;

CREATE OR REPLACE FUNCTION pulsar_apply_rls() RETURNS integer
LANGUAGE plpgsql AS
$$
DECLARE
  r record;
  n integer := 0;
BEGIN
  FOR r IN
    SELECT c.table_name
    FROM information_schema.columns c
    JOIN information_schema.tables t
      ON t.table_schema = c.table_schema AND t.table_name = c.table_name AND t.table_type = 'BASE TABLE'
    WHERE c.table_schema = 'public'
      AND c.column_name = 'account_id'
      AND c.data_type IN ('integer', 'bigint')
      AND c.table_name <> 'pulsar_events'
  LOOP
    EXECUTE format('ALTER TABLE %I ENABLE ROW LEVEL SECURITY', r.table_name);
    EXECUTE format('ALTER TABLE %I FORCE ROW LEVEL SECURITY', r.table_name);
    EXECUTE format('DROP POLICY IF EXISTS pulsar_tenant ON %I', r.table_name);
    EXECUTE format(
      'CREATE POLICY pulsar_tenant ON %I USING (app_account_id() IS NULL OR account_id = app_account_id()) WITH CHECK (app_account_id() IS NULL OR account_id = app_account_id())',
      r.table_name);
    n := n + 1;
  END LOOP;
  RETURN n;
END
$$;

-- Tables without an account_id column, and cross-references, follow the rows they point to. The sub-selects run
-- under the policies of the referenced tables, so a visible row is one of the current account.
CREATE OR REPLACE FUNCTION pulsar_apply_rls_refs() RETURNS void
LANGUAGE plpgsql AS
$$
BEGIN
  ALTER TABLE contact_inboxes ENABLE ROW LEVEL SECURITY;
  ALTER TABLE contact_inboxes FORCE ROW LEVEL SECURITY;
  DROP POLICY IF EXISTS pulsar_tenant ON contact_inboxes;
  CREATE POLICY pulsar_tenant ON contact_inboxes
    USING (app_account_id() IS NULL OR EXISTS (SELECT 1 FROM inboxes i WHERE i.id = contact_inboxes.inbox_id))
    WITH CHECK (app_account_id() IS NULL OR EXISTS (SELECT 1 FROM inboxes i WHERE i.id = contact_inboxes.inbox_id));

  ALTER TABLE taggings ENABLE ROW LEVEL SECURITY;
  ALTER TABLE taggings FORCE ROW LEVEL SECURITY;
  DROP POLICY IF EXISTS pulsar_tenant ON taggings;
  CREATE POLICY pulsar_tenant ON taggings
    USING (app_account_id() IS NULL
      OR taggable_type NOT IN ('Contact', 'Conversation')
      OR (taggable_type = 'Contact' AND EXISTS (SELECT 1 FROM contacts c WHERE c.id = taggings.taggable_id))
      OR (taggable_type = 'Conversation' AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = taggings.taggable_id)))
    WITH CHECK (app_account_id() IS NULL
      OR taggable_type NOT IN ('Contact', 'Conversation')
      OR (taggable_type = 'Contact' AND EXISTS (SELECT 1 FROM contacts c WHERE c.id = taggings.taggable_id))
      OR (taggable_type = 'Conversation' AND EXISTS (SELECT 1 FROM conversations c WHERE c.id = taggings.taggable_id)));

  DROP POLICY IF EXISTS pulsar_tenant_refs ON conversations;
  CREATE POLICY pulsar_tenant_refs ON conversations AS RESTRICTIVE
    USING (true)
    WITH CHECK (app_account_id() IS NULL OR (
      EXISTS (SELECT 1 FROM inboxes i WHERE i.id = conversations.inbox_id)
      AND (conversations.contact_id IS NULL OR EXISTS (SELECT 1 FROM contacts c WHERE c.id = conversations.contact_id))
      AND (conversations.team_id IS NULL OR EXISTS (SELECT 1 FROM teams t WHERE t.id = conversations.team_id))));
END
$$;

SELECT pulsar_apply_rls();
SELECT pulsar_apply_rls_refs();
