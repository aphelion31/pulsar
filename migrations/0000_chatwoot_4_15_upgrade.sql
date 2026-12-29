-- Chatwoot 4.15.1 (schema 20260611184600) upgrade to 4.20 (20261103142055); 0008..0014 carry it the rest of the way.
-- Named 0000 so it sorts before the deltas. A no-op on an empty, fresh Pulsar or already upgraded database;
-- raises on a database older than 4.15.1. Runs as one transaction: it all applies or nothing does.
-- Indexes are not built CONCURRENTLY, so stop Chatwoot first. See docs/architectures/03.CHATWOOT-COMPAT.md.
DO $upgrade$
BEGIN
  IF to_regclass('schema_migrations') IS NULL THEN
    RETURN;
  END IF;
  -- Serialise concurrent starts before looking at the version rows.
  PERFORM pg_advisory_xact_lock(hashtext('pulsar_chatwoot_upgrade'));
  IF (SELECT max(version) FROM schema_migrations) < '20260611184600' THEN
    RAISE EXCEPTION 'database schema % is older than Chatwoot 4.15.1 (20260611184600); upgrade it with Chatwoot to 4.15.1 or later first',
      (SELECT max(version) FROM schema_migrations);
  END IF;
  -- A fresh Pulsar install records only its schema version; an upgraded database already has 20261103142055.
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260611184600')
     OR EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20261103142055') THEN
    RETURN;
  END IF;

  -- New tables (shapes from 0001_schema.sql).
  CREATE TABLE IF NOT EXISTS "agent_sessions" (
    "id" bigserial PRIMARY KEY,
    "session_type" integer NOT NULL,
    "subject_type" varchar NOT NULL,
    "subject_id" bigint NOT NULL,
    "result_type" varchar,
    "result_id" bigint,
    "account_id" bigint NOT NULL,
    "assistant_id" bigint NOT NULL,
    "user_id" bigint,
    "llm_model" varchar,
    "credits_consumed" double precision,
    "faq_ids" jsonb DEFAULT '[]',
    "document_ids" jsonb DEFAULT '[]',
    "scenario_ids" jsonb DEFAULT '[]',
    "run_context" jsonb DEFAULT '{}',
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL,
    "cited_document_ids" jsonb DEFAULT '[]' NOT NULL,
    "used_faq_ids" jsonb DEFAULT '[]' NOT NULL
  );
  ALTER TABLE agent_sessions ADD COLUMN IF NOT EXISTS "used_faq_ids" jsonb DEFAULT '[]' NOT NULL;
  ALTER TABLE agent_sessions ADD COLUMN IF NOT EXISTS "cited_document_ids" jsonb DEFAULT '[]' NOT NULL;
  CREATE INDEX IF NOT EXISTS "idx_on_account_id_result_type_result_id_ca66c00cd7" ON "agent_sessions" ("account_id", "result_type", "result_id");
  CREATE INDEX IF NOT EXISTS "idx_on_account_id_session_type_created_at_c20a14bd4e" ON "agent_sessions" ("account_id", "session_type", "created_at");
  CREATE INDEX IF NOT EXISTS "idx_on_account_id_subject_type_subject_id_6d60963b3d" ON "agent_sessions" ("account_id", "subject_type", "subject_id");
  CREATE INDEX IF NOT EXISTS "index_agent_sessions_on_account_id" ON "agent_sessions" ("account_id");
  CREATE INDEX IF NOT EXISTS "index_agent_sessions_on_assistant_id" ON "agent_sessions" ("assistant_id");
  CREATE INDEX IF NOT EXISTS "index_agent_sessions_on_cited_document_ids" ON "agent_sessions" USING gin ("cited_document_ids");
  CREATE INDEX IF NOT EXISTS "index_agent_sessions_on_document_ids" ON "agent_sessions" USING gin ("document_ids");
  CREATE INDEX IF NOT EXISTS "index_agent_sessions_on_used_faq_ids" ON "agent_sessions" USING gin ("used_faq_ids");
  CREATE INDEX IF NOT EXISTS "index_agent_sessions_on_user_id" ON "agent_sessions" ("user_id");
  CREATE TABLE IF NOT EXISTS "article_versions" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "article_id" bigint NOT NULL,
    "user_id" bigint,
    "title" varchar,
    "content" text,
    "created_at" timestamp NOT NULL DEFAULT now(),
    "updated_at" timestamp NOT NULL DEFAULT now()
  );
  CREATE INDEX IF NOT EXISTS "index_article_versions_on_account_id" ON "article_versions" ("account_id");
  CREATE INDEX IF NOT EXISTS "index_article_versions_on_article_id_and_created_at" ON "article_versions" ("article_id", "created_at");
  CREATE TABLE IF NOT EXISTS "automation_rule_pending_executions" (
    "id" bigserial PRIMARY KEY,
    "automation_rule_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "account_id" bigint NOT NULL,
    "message_id" bigint,
    "due_at" timestamp NOT NULL,
    "episode_key" varchar NOT NULL,
    "status" integer DEFAULT 0 NOT NULL,
    "skip_reason" varchar,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_automation_rule_pending_executions_on_account_id" ON "automation_rule_pending_executions" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "uniq_automation_pending_execution_episode" ON "automation_rule_pending_executions" ("automation_rule_id", "conversation_id", "episode_key");
  CREATE INDEX IF NOT EXISTS "index_automation_rule_pending_executions_on_automation_rule_id" ON "automation_rule_pending_executions" ("automation_rule_id");
  CREATE INDEX IF NOT EXISTS "index_automation_rule_pending_executions_on_conversation_id" ON "automation_rule_pending_executions" ("conversation_id");
  CREATE INDEX IF NOT EXISTS "index_automation_rule_pending_executions_on_status_and_due_at" ON "automation_rule_pending_executions" ("status", "due_at");
  CREATE INDEX IF NOT EXISTS "index_automation_pending_executions_on_status_and_updated_at" ON "automation_rule_pending_executions" ("status", "updated_at");
  CREATE TABLE IF NOT EXISTS "campaign_recipients" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "campaign_id" bigint NOT NULL,
    "contact_id" bigint NOT NULL,
    "inbox_id" bigint NOT NULL,
    "source_id" varchar,
    "status" integer DEFAULT 0 NOT NULL,
    "error_code" varchar,
    "error_title" varchar,
    "error_message" text,
    "message_content" text,
    "sent_at" timestamp,
    "delivered_at" timestamp,
    "read_at" timestamp,
    "failed_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL,
    "contact_inbox_id" bigint,
    "send_attempted_at" timestamp
  );
  ALTER TABLE campaign_recipients ADD COLUMN IF NOT EXISTS "send_attempted_at" timestamp;
  ALTER TABLE campaign_recipients ADD COLUMN IF NOT EXISTS "contact_inbox_id" bigint;
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_account_id_and_campaign_id" ON "campaign_recipients" ("account_id", "campaign_id");
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_account_id" ON "campaign_recipients" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_campaign_recipients_on_campaign_id_and_contact_id" ON "campaign_recipients" ("campaign_id", "contact_id");
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_campaign_id_and_status" ON "campaign_recipients" ("campaign_id", "status");
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_campaign_id" ON "campaign_recipients" ("campaign_id");
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_contact_id" ON "campaign_recipients" ("contact_id");
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_contact_inbox_id" ON "campaign_recipients" ("contact_inbox_id");
  CREATE INDEX IF NOT EXISTS "index_campaign_recipients_on_inbox_id" ON "campaign_recipients" ("inbox_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_campaign_recipients_on_source_id" ON "campaign_recipients" ("source_id") WHERE (source_id IS NOT NULL);
  CREATE TABLE IF NOT EXISTS "captain_faq_observations" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "faq_suggestion_id" bigint,
    "generated_question" varchar NOT NULL,
    "generated_answer" text NOT NULL,
    "language" varchar DEFAULT 'en' NOT NULL,
    "status" integer DEFAULT 0 NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_captain_faq_observations_on_account_id" ON "captain_faq_observations" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "idx_captain_faq_observations_on_conversation_and_suggestion" ON "captain_faq_observations" ("conversation_id", "faq_suggestion_id") WHERE (faq_suggestion_id IS NOT NULL);
  CREATE INDEX IF NOT EXISTS "index_captain_faq_observations_on_conversation_id" ON "captain_faq_observations" ("conversation_id");
  CREATE INDEX IF NOT EXISTS "index_captain_faq_observations_on_faq_suggestion_id" ON "captain_faq_observations" ("faq_suggestion_id");
  CREATE TABLE IF NOT EXISTS "captain_faq_suggestions" (
    "id" bigserial PRIMARY KEY,
    "question" varchar NOT NULL,
    "answer" text NOT NULL,
    "embedding" vector(1536),
    "assistant_id" bigint NOT NULL,
    "account_id" bigint NOT NULL,
    "language" varchar DEFAULT 'en' NOT NULL,
    "source_count" integer DEFAULT 0 NOT NULL,
    "status" integer DEFAULT 0 NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_captain_faq_suggestions_on_account_id" ON "captain_faq_suggestions" ("account_id");
  CREATE INDEX IF NOT EXISTS "idx_cap_faq_suggestions_on_account_assistant_status_language" ON "captain_faq_suggestions" ("account_id", "assistant_id", "status", "language");
  CREATE INDEX IF NOT EXISTS "index_captain_faq_suggestions_on_assistant_id" ON "captain_faq_suggestions" ("assistant_id");
  CREATE INDEX IF NOT EXISTS "vector_idx_captain_faq_suggestions_embedding" ON "captain_faq_suggestions" USING ivfflat ("embedding" vector_cosine_ops);
  CREATE TABLE IF NOT EXISTS "captain_mcp_servers" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "assistant_id" bigint NOT NULL,
    "url" text NOT NULL,
    "name" varchar NOT NULL,
    "auth_type" varchar DEFAULT 'none' NOT NULL,
    "auth_header" varchar,
    "auth_config" jsonb DEFAULT '{}',
    "oauth_credentials" jsonb DEFAULT '{}',
    "status" varchar DEFAULT 'active' NOT NULL,
    "last_error" text,
    "tools_changed_at" timestamp,
    "enabled" boolean DEFAULT true NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_captain_mcp_servers_on_account_id" ON "captain_mcp_servers" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_captain_mcp_servers_on_assistant_id_and_url" ON "captain_mcp_servers" ("assistant_id", "url");
  CREATE TABLE IF NOT EXISTS "captain_mcp_tools" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "mcp_server_id" bigint NOT NULL,
    "name" varchar NOT NULL,
    "captain_name" varchar NOT NULL,
    "approved_definition" jsonb DEFAULT '{}' NOT NULL,
    "approved_digest" varchar NOT NULL,
    "param_sources" jsonb DEFAULT '{}' NOT NULL,
    "settings" jsonb DEFAULT '{}' NOT NULL,
    "enabled" boolean DEFAULT true NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_captain_mcp_tools_on_account_id" ON "captain_mcp_tools" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_captain_mcp_tools_on_captain_name" ON "captain_mcp_tools" ("captain_name");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_captain_mcp_tools_on_mcp_server_id_and_name" ON "captain_mcp_tools" ("mcp_server_id", "name");
  CREATE TABLE IF NOT EXISTS "captain_message_reports" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "message_id" bigint NOT NULL,
    "user_id" bigint NOT NULL,
    "report_reason" varchar NOT NULL,
    "description" text,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_captain_message_reports_on_account_id" ON "captain_message_reports" ("account_id");
  CREATE INDEX IF NOT EXISTS "index_captain_message_reports_on_conversation_id" ON "captain_message_reports" ("conversation_id");
  CREATE INDEX IF NOT EXISTS "index_captain_message_reports_on_message_id" ON "captain_message_reports" ("message_id");
  CREATE INDEX IF NOT EXISTS "index_captain_message_reports_on_user_id" ON "captain_message_reports" ("user_id");
  CREATE TABLE IF NOT EXISTS "conversation_monitor_automation_deliveries" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "monitor_id" bigint NOT NULL,
    "automation_rule_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "status" varchar DEFAULT 'pending' NOT NULL,
    "skip_reason" varchar,
    "claimed_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_conversation_monitor_automation_deliveries_on_account_id" ON "conversation_monitor_automation_deliveries" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_monitor_automation_deliveries_unique" ON "conversation_monitor_automation_deliveries" ("automation_rule_id", "monitor_id", "conversation_id");
  CREATE INDEX IF NOT EXISTS "idx_on_automation_rule_id_c6ed670e50" ON "conversation_monitor_automation_deliveries" ("automation_rule_id");
  CREATE INDEX IF NOT EXISTS "idx_on_conversation_id_ea2ef1d691" ON "conversation_monitor_automation_deliveries" ("conversation_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_monitor_automation_deliveries_on_monitor_id" ON "conversation_monitor_automation_deliveries" ("monitor_id");
  CREATE INDEX IF NOT EXISTS "index_monitor_automation_deliveries_sweep" ON "conversation_monitor_automation_deliveries" ("status", "updated_at");
  CREATE TABLE IF NOT EXISTS "conversation_monitor_daily_usages" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "usage_date" date NOT NULL,
    "calls_count" integer DEFAULT 0 NOT NULL,
    "limit_reached_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL,
    CONSTRAINT "monitor_daily_usage_nonnegative" CHECK (calls_count >= 0)
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "index_monitor_daily_usage_unique" ON "conversation_monitor_daily_usages" ("account_id", "usage_date");
  CREATE TABLE IF NOT EXISTS "conversation_monitor_evaluations" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "monitor_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "status" varchar DEFAULT 'pending' NOT NULL,
    "input_revision" bigint DEFAULT 0 NOT NULL,
    "generation" bigint DEFAULT 0 NOT NULL,
    "requested_version" bigint,
    "score" double precision,
    "model" varchar,
    "error_code" varchar,
    "matched_at" timestamp,
    "evaluated_at" timestamp,
    "first_matched_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  ALTER TABLE conversation_monitor_evaluations ADD COLUMN IF NOT EXISTS "first_matched_at" timestamp;
  CREATE INDEX IF NOT EXISTS "index_conversation_monitor_evaluations_on_account_id" ON "conversation_monitor_evaluations" ("account_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_monitor_evaluations_on_conversation_id" ON "conversation_monitor_evaluations" ("conversation_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_monitor_evaluations_unique" ON "conversation_monitor_evaluations" ("monitor_id", "conversation_id");
  CREATE INDEX IF NOT EXISTS "index_monitor_evaluations_status" ON "conversation_monitor_evaluations" ("monitor_id", "status", "conversation_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_monitor_evaluations_on_monitor_id" ON "conversation_monitor_evaluations" ("monitor_id");
  CREATE TABLE IF NOT EXISTS "conversation_monitor_scans" (
    "id" bigserial PRIMARY KEY,
    "monitor_id" bigint NOT NULL,
    "kind" varchar NOT NULL,
    "collection_version" bigint NOT NULL,
    "started_at" timestamp NOT NULL,
    "ended_at" timestamp NOT NULL,
    "cursor" bigint DEFAULT 0 NOT NULL,
    "enumerated_at" timestamp,
    "cancelled_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "index_monitor_scans_version_kind" ON "conversation_monitor_scans" ("monitor_id", "collection_version", "kind");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_monitor_scans_initial" ON "conversation_monitor_scans" ("monitor_id") WHERE ((kind)::text = 'initial'::text);
  CREATE TABLE IF NOT EXISTS "conversation_monitor_work_items" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "revision" bigint DEFAULT 0 NOT NULL,
    "processed_revision" bigint DEFAULT 0 NOT NULL,
    "full_history_revision" bigint DEFAULT 0 NOT NULL,
    "generation" bigint DEFAULT 0 NOT NULL,
    "due_at" timestamp,
    "lease_token" varchar,
    "lease_expires_at" timestamp,
    "attempts" integer DEFAULT 0 NOT NULL,
    "error_code" varchar,
    "requested_at" timestamp,
    "activity_at" timestamp,
    "live_activity_revision" bigint DEFAULT 0 NOT NULL,
    "live_activity_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  ALTER TABLE conversation_monitor_work_items ADD COLUMN IF NOT EXISTS "live_activity_at" timestamp;
  ALTER TABLE conversation_monitor_work_items ADD COLUMN IF NOT EXISTS "live_activity_revision" bigint DEFAULT 0 NOT NULL;
  CREATE INDEX IF NOT EXISTS "index_conversation_monitor_work_items_on_account_id" ON "conversation_monitor_work_items" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_conversation_monitor_work_items_on_conversation_id" ON "conversation_monitor_work_items" ("conversation_id");
  CREATE INDEX IF NOT EXISTS "index_monitor_work_due" ON "conversation_monitor_work_items" ("due_at") WHERE (due_at IS NOT NULL);
  CREATE TABLE IF NOT EXISTS "conversation_monitors" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "user_id" bigint,
    "name" varchar NOT NULL,
    "condition" text NOT NULL,
    "model" varchar NOT NULL,
    "threshold" double precision NOT NULL,
    "history_since" timestamp NOT NULL,
    "paused_at" timestamp,
    "resumed_at" timestamp,
    "deleted_at" timestamp,
    "data_revision" bigint DEFAULT 0 NOT NULL,
    "collection_version" bigint DEFAULT 0 NOT NULL,
    "recheck_requested_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL,
    "icon" varchar DEFAULT 'chat-3-line' NOT NULL,
    "icon_color" varchar DEFAULT '#3B82F6' NOT NULL,
    "slack_channel_id" varchar
  );
  ALTER TABLE conversation_monitors ADD COLUMN IF NOT EXISTS "slack_channel_id" varchar;
  ALTER TABLE conversation_monitors ADD COLUMN IF NOT EXISTS "icon_color" varchar DEFAULT '#3B82F6' NOT NULL;
  ALTER TABLE conversation_monitors ADD COLUMN IF NOT EXISTS "icon" varchar DEFAULT 'chat-3-line' NOT NULL;
  CREATE INDEX IF NOT EXISTS "index_conversation_monitors_on_account_id" ON "conversation_monitors" ("account_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_monitors_on_user_id" ON "conversation_monitors" ("user_id");
  CREATE TABLE IF NOT EXISTS "conversation_outcomes" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "assistant_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "inbox_id" bigint NOT NULL,
    "first_captain_reply_at" timestamp,
    "last_captain_reply_at" timestamp,
    "captain_reply_count" integer DEFAULT 0 NOT NULL,
    "first_human_reply_at" timestamp,
    "handoff_at" timestamp,
    "handoff_reason_category" varchar,
    "resolved_at" timestamp,
    "csat_rating" integer,
    "csat_received_at" timestamp,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL,
    "episode_trigger" varchar DEFAULT 'initial' NOT NULL,
    "started_at" timestamp NOT NULL,
    "ended_at" timestamp
  );
  ALTER TABLE conversation_outcomes ADD COLUMN IF NOT EXISTS "ended_at" timestamp;
  ALTER TABLE conversation_outcomes ADD COLUMN IF NOT EXISTS "started_at" timestamp NOT NULL;
  ALTER TABLE conversation_outcomes ADD COLUMN IF NOT EXISTS "episode_trigger" varchar DEFAULT 'initial' NOT NULL;
  CREATE INDEX IF NOT EXISTS "idx_conversation_outcomes_on_assistant_handoff_at" ON "conversation_outcomes" ("account_id", "assistant_id", "handoff_at");
  CREATE INDEX IF NOT EXISTS "idx_conversation_outcomes_on_assistant_resolved_at" ON "conversation_outcomes" ("account_id", "assistant_id", "resolved_at");
  CREATE INDEX IF NOT EXISTS "idx_conversation_outcomes_on_assistant_started_at" ON "conversation_outcomes" ("account_id", "assistant_id", "started_at");
  CREATE UNIQUE INDEX IF NOT EXISTS "idx_conversation_outcomes_unique_boundary" ON "conversation_outcomes" ("account_id", "conversation_id", "started_at");
  CREATE UNIQUE INDEX IF NOT EXISTS "idx_conversation_outcomes_initial_episode" ON "conversation_outcomes" ("account_id", "conversation_id") WHERE ((episode_trigger)::text = 'initial'::text);
  CREATE UNIQUE INDEX IF NOT EXISTS "idx_conversation_outcomes_open_episode" ON "conversation_outcomes" ("account_id", "conversation_id") WHERE (ended_at IS NULL);
  CREATE INDEX IF NOT EXISTS "index_conversation_outcomes_on_account_id" ON "conversation_outcomes" ("account_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_outcomes_on_assistant_id" ON "conversation_outcomes" ("assistant_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_outcomes_on_conversation_id" ON "conversation_outcomes" ("conversation_id");
  CREATE INDEX IF NOT EXISTS "index_conversation_outcomes_on_inbox_id" ON "conversation_outcomes" ("inbox_id");
  CREATE TABLE IF NOT EXISTS "copilot_action_items" (
    "id" bigserial PRIMARY KEY,
    "copilot_run_id" bigint NOT NULL,
    "record_id" bigint NOT NULL,
    "status" varchar NOT NULL,
    "error" varchar,
    "attempts" integer DEFAULT 0 NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "index_copilot_action_items_on_copilot_run_id_and_record_id" ON "copilot_action_items" ("copilot_run_id", "record_id");
  CREATE TABLE IF NOT EXISTS "copilot_review_findings" (
    "id" bigserial PRIMARY KEY,
    "copilot_run_id" bigint NOT NULL,
    "conversation_id" bigint NOT NULL,
    "status" varchar NOT NULL,
    "matched" boolean DEFAULT false NOT NULL,
    "category" varchar,
    "reason" text,
    "screening_score" double precision,
    "evidence_message_ids" jsonb DEFAULT '[]' NOT NULL,
    "reviewed_message_ids" jsonb DEFAULT '[]' NOT NULL,
    "history_truncated" boolean DEFAULT false NOT NULL,
    "attempts" integer DEFAULT 0 NOT NULL,
    "error" varchar,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "index_copilot_findings_on_run_and_conversation" ON "copilot_review_findings" ("copilot_run_id", "conversation_id");
  CREATE TABLE IF NOT EXISTS "copilot_runs" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "user_id" bigint NOT NULL,
    "copilot_thread_id" bigint NOT NULL,
    "copilot_message_id" bigint,
    "copilot_tool_call_id" bigint,
    "source_run_id" bigint,
    "type" varchar NOT NULL,
    "status" varchar DEFAULT 'queued' NOT NULL,
    "context" jsonb DEFAULT '{}' NOT NULL,
    "transcript" jsonb DEFAULT '{}' NOT NULL,
    "total_cost_usd" numeric(16,10) DEFAULT '0.0' NOT NULL,
    "cost_complete" boolean DEFAULT true NOT NULL,
    "lease_until" timestamp,
    "lease_token" varchar,
    "attempts" integer DEFAULT 0 NOT NULL,
    "error" varchar,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_copilot_runs_on_account_id" ON "copilot_runs" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_copilot_runs_on_copilot_message_id" ON "copilot_runs" ("copilot_message_id");
  CREATE INDEX IF NOT EXISTS "index_copilot_runs_on_copilot_thread_id" ON "copilot_runs" ("copilot_thread_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_copilot_runs_on_copilot_tool_call_id" ON "copilot_runs" ("copilot_tool_call_id");
  CREATE INDEX IF NOT EXISTS "index_copilot_runs_on_source_run_id" ON "copilot_runs" ("source_run_id");
  CREATE INDEX IF NOT EXISTS "index_copilot_runs_awaiting_approval" ON "copilot_runs" ("status") WHERE ((status)::text = 'awaiting_approval'::text);
  CREATE INDEX IF NOT EXISTS "index_copilot_runs_claimable" ON "copilot_runs" ("status") WHERE ((status)::text = ANY ((ARRAY['queued'::character varying, 'running'::character varying])::text[]));
  CREATE INDEX IF NOT EXISTS "index_copilot_runs_on_user_id" ON "copilot_runs" ("user_id");
  CREATE TABLE IF NOT EXISTS "copilot_tool_calls" (
    "id" bigserial PRIMARY KEY,
    "copilot_run_id" bigint NOT NULL,
    "call_id" varchar NOT NULL,
    "name" varchar NOT NULL,
    "status" varchar DEFAULT 'queued' NOT NULL,
    "arguments" jsonb DEFAULT '{}' NOT NULL,
    "result" jsonb,
    "attempts" integer DEFAULT 0 NOT NULL,
    "error" varchar,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "index_copilot_tool_calls_on_copilot_run_id_and_call_id" ON "copilot_tool_calls" ("copilot_run_id", "call_id");
  CREATE INDEX IF NOT EXISTS "index_copilot_tool_calls_running" ON "copilot_tool_calls" ("status") WHERE ((status)::text = 'running'::text);
  CREATE TABLE IF NOT EXISTS "data_import_errors" (
    "id" bigserial PRIMARY KEY,
    "data_import_id" bigint NOT NULL,
    "data_import_item_id" bigint,
    "source_object_type" varchar,
    "source_object_id" varchar,
    "error_code" varchar NOT NULL,
    "message" text,
    "details" jsonb DEFAULT '{}' NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "index_data_import_errors_on_data_import_id" ON "data_import_errors" ("data_import_id");
  CREATE INDEX IF NOT EXISTS "index_data_import_errors_on_data_import_item_id" ON "data_import_errors" ("data_import_item_id");
  CREATE INDEX IF NOT EXISTS "idx_data_import_errors_on_source" ON "data_import_errors" ("source_object_type", "source_object_id");
  CREATE TABLE IF NOT EXISTS "data_import_items" (
    "id" bigserial PRIMARY KEY,
    "data_import_id" bigint NOT NULL,
    "source_provider" varchar NOT NULL,
    "source_object_type" varchar NOT NULL,
    "source_object_id" varchar NOT NULL,
    "status" integer DEFAULT 0 NOT NULL,
    "chatwoot_record_type" varchar,
    "chatwoot_record_id" bigint,
    "attempt_count" integer DEFAULT 0 NOT NULL,
    "last_error_code" varchar,
    "last_error_message" text,
    "metadata" jsonb DEFAULT '{}' NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE INDEX IF NOT EXISTS "idx_data_import_items_on_record" ON "data_import_items" ("chatwoot_record_type", "chatwoot_record_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "idx_data_import_items_on_import_and_source" ON "data_import_items" ("data_import_id", "source_object_type", "source_object_id");
  CREATE INDEX IF NOT EXISTS "index_data_import_items_on_data_import_id" ON "data_import_items" ("data_import_id");
  CREATE INDEX IF NOT EXISTS "idx_data_import_items_on_source" ON "data_import_items" ("source_provider", "source_object_type", "source_object_id");
  CREATE TABLE IF NOT EXISTS "data_import_mappings" (
    "id" bigserial PRIMARY KEY,
    "account_id" integer NOT NULL,
    "data_import_id" bigint NOT NULL,
    "source_provider" varchar NOT NULL,
    "source_object_type" varchar NOT NULL,
    "source_object_id" varchar NOT NULL,
    "chatwoot_record_type" varchar NOT NULL,
    "chatwoot_record_id" bigint NOT NULL,
    "metadata" jsonb DEFAULT '{}' NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "idx_data_import_mappings_on_account_and_source" ON "data_import_mappings" ("account_id", "source_provider", "source_object_type", "source_object_id");
  CREATE INDEX IF NOT EXISTS "idx_data_import_mappings_on_record" ON "data_import_mappings" ("chatwoot_record_type", "chatwoot_record_id");
  CREATE INDEX IF NOT EXISTS "index_data_import_mappings_on_data_import_id" ON "data_import_mappings" ("data_import_id");
  CREATE TABLE IF NOT EXISTS "shopify_custom_apps" (
    "id" bigserial PRIMARY KEY,
    "account_id" bigint NOT NULL,
    "shop_domain" varchar NOT NULL,
    "client_id" varchar NOT NULL,
    "client_secret" text NOT NULL,
    "install_url" text NOT NULL,
    "enabled" boolean DEFAULT true NOT NULL,
    "installation_generation" integer DEFAULT 0 NOT NULL,
    "created_at" timestamp NOT NULL,
    "updated_at" timestamp NOT NULL
  );
  CREATE UNIQUE INDEX IF NOT EXISTS "index_shopify_custom_apps_on_account_id" ON "shopify_custom_apps" ("account_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_shopify_custom_apps_on_client_id" ON "shopify_custom_apps" ("client_id");
  CREATE UNIQUE INDEX IF NOT EXISTS "index_shopify_custom_apps_on_shop_domain" ON "shopify_custom_apps" ("shop_domain");

  -- New columns on existing tables.
  ALTER TABLE account_saml_settings ADD COLUMN IF NOT EXISTS "metadata_refreshed_at" timestamp;
  ALTER TABLE account_saml_settings ADD COLUMN IF NOT EXISTS "metadata_url" varchar;
  ALTER TABLE account_users ADD COLUMN IF NOT EXISTS "accepts_calls" boolean DEFAULT true NOT NULL;
  ALTER TABLE account_users ADD COLUMN IF NOT EXISTS "accepts_conversations" boolean DEFAULT true NOT NULL;
  ALTER TABLE accounts ADD COLUMN IF NOT EXISTS "feature_flags_ext_1" bigint DEFAULT 0 NOT NULL;
  ALTER TABLE applied_slas ADD COLUMN IF NOT EXISTS "completed_at" timestamp;
  ALTER TABLE articles ADD COLUMN IF NOT EXISTS "draft_content" text;
  ALTER TABLE articles ADD COLUMN IF NOT EXISTS "draft_title" varchar;
  ALTER TABLE assignment_policies ADD COLUMN IF NOT EXISTS "exclude_older_than_hours" integer DEFAULT 168;
  ALTER TABLE audits ADD COLUMN IF NOT EXISTS "city" varchar;
  ALTER TABLE audits ADD COLUMN IF NOT EXISTS "country" varchar;
  ALTER TABLE audits ADD COLUMN IF NOT EXISTS "country_code" varchar;
  ALTER TABLE automation_rules ADD COLUMN IF NOT EXISTS "execution_delay" integer;
  ALTER TABLE automation_rules ADD COLUMN IF NOT EXISTS "monitor_event_activated_at" timestamp;
  ALTER TABLE automation_rules ADD COLUMN IF NOT EXISTS "monitor_id" bigint;
  ALTER TABLE calls ADD COLUMN IF NOT EXISTS "ring_state" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE campaigns ADD COLUMN IF NOT EXISTS "completed_at" timestamp;
  ALTER TABLE campaigns ADD COLUMN IF NOT EXISTS "started_at" timestamp;
  ALTER TABLE campaigns ADD COLUMN IF NOT EXISTS "whatsapp_cursor" bigint;
  ALTER TABLE canned_responses ADD COLUMN IF NOT EXISTS "created_by_id" bigint;
  ALTER TABLE canned_responses ADD COLUMN IF NOT EXISTS "visibility" integer DEFAULT 0 NOT NULL;
  ALTER TABLE captain_custom_tools ADD COLUMN IF NOT EXISTS "assistant_id" bigint;
  ALTER TABLE captain_custom_tools ADD COLUMN IF NOT EXISTS "headers" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE captain_custom_tools ADD COLUMN IF NOT EXISTS "settings" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE captain_custom_tools ADD COLUMN IF NOT EXISTS "source_metadata" jsonb;
  ALTER TABLE channel_facebook_pages ADD COLUMN IF NOT EXISTS "provider_name" varchar;
  ALTER TABLE channel_instagram ADD COLUMN IF NOT EXISTS "provider_name" varchar;
  ALTER TABLE channel_tiktok ADD COLUMN IF NOT EXISTS "provider_name" varchar;
  ALTER TABLE channel_whatsapp ADD COLUMN IF NOT EXISTS "business_management_token" text;
  ALTER TABLE channel_whatsapp ADD COLUMN IF NOT EXISTS "phone_number_health" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE channel_whatsapp ADD COLUMN IF NOT EXISTS "phone_number_health_checked_at" timestamp;
  ALTER TABLE channel_whatsapp ADD COLUMN IF NOT EXISTS "phone_number_health_error" varchar(500);
  ALTER TABLE conversations ADD COLUMN IF NOT EXISTS "ai_assignee_type" varchar;
  ALTER TABLE conversations ADD COLUMN IF NOT EXISTS "status_changed_at" timestamp;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "abandoned_at" timestamp;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "access_token" text;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "completed_at" timestamp;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "cursor" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "import_types" jsonb DEFAULT '[]' NOT NULL;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "initiated_by_id" integer;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "last_error_at" timestamp;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "name" varchar;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "source_metadata" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "source_provider" varchar;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "source_type" varchar;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "started_at" timestamp;
  ALTER TABLE data_imports ADD COLUMN IF NOT EXISTS "stats" jsonb DEFAULT '{}' NOT NULL;
  ALTER TABLE email_templates ADD COLUMN IF NOT EXISTS "inbox_id" integer;
  ALTER TABLE integrations_hooks ADD COLUMN IF NOT EXISTS "shopify_refresh_token" text;
  ALTER TABLE platform_banners ADD COLUMN IF NOT EXISTS "title" varchar;
  ALTER TABLE platform_banners ADD COLUMN IF NOT EXISTS "video_url" varchar;
  ALTER TABLE portals ADD COLUMN IF NOT EXISTS "password_digest" varchar;
  ALTER TABLE teams ADD COLUMN IF NOT EXISTS "icon" varchar DEFAULT '';
  ALTER TABLE teams ADD COLUMN IF NOT EXISTS "icon_color" varchar DEFAULT '';
  ALTER TABLE users ADD COLUMN IF NOT EXISTS "device_trust_version" integer DEFAULT 0 NOT NULL;
  ALTER TABLE captain_assistants ALTER COLUMN description TYPE text;
  -- Upstream: existing SMS channels keep unauthenticated callbacks, only new ones enforce auth.
  -- (0008 adds the secret backfill; without this it would add the column as true for existing rows.)
  ALTER TABLE channel_sms ADD COLUMN IF NOT EXISTS secret varchar;
  ALTER TABLE channel_sms ADD COLUMN IF NOT EXISTS callback_auth_enforced boolean NOT NULL DEFAULT false;
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20261104104833') THEN
    ALTER TABLE channel_sms ALTER COLUMN callback_auth_enforced SET DEFAULT true;
  END IF;

  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'campaign_recipients'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'campaign_recipients'::regclass AND attname = 'account_id')]) THEN
    ALTER TABLE "campaign_recipients" ADD FOREIGN KEY ("account_id") REFERENCES "accounts"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'campaign_recipients'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'campaign_recipients'::regclass AND attname = 'campaign_id')]) THEN
    ALTER TABLE "campaign_recipients" ADD FOREIGN KEY ("campaign_id") REFERENCES "campaigns"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'campaign_recipients'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'campaign_recipients'::regclass AND attname = 'contact_id')]) THEN
    ALTER TABLE "campaign_recipients" ADD FOREIGN KEY ("contact_id") REFERENCES "contacts"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'campaign_recipients'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'campaign_recipients'::regclass AND attname = 'inbox_id')]) THEN
    ALTER TABLE "campaign_recipients" ADD FOREIGN KEY ("inbox_id") REFERENCES "inboxes"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_daily_usages'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_daily_usages'::regclass AND attname = 'account_id')]) THEN
    ALTER TABLE "conversation_monitor_daily_usages" ADD FOREIGN KEY ("account_id") REFERENCES "accounts"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_evaluations'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_evaluations'::regclass AND attname = 'account_id')]) THEN
    ALTER TABLE "conversation_monitor_evaluations" ADD FOREIGN KEY ("account_id") REFERENCES "accounts"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_evaluations'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_evaluations'::regclass AND attname = 'monitor_id')]) THEN
    ALTER TABLE "conversation_monitor_evaluations" ADD FOREIGN KEY ("monitor_id") REFERENCES "conversation_monitors"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_evaluations'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_evaluations'::regclass AND attname = 'conversation_id')]) THEN
    ALTER TABLE "conversation_monitor_evaluations" ADD FOREIGN KEY ("conversation_id") REFERENCES "conversations"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_scans'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_scans'::regclass AND attname = 'monitor_id')]) THEN
    ALTER TABLE "conversation_monitor_scans" ADD FOREIGN KEY ("monitor_id") REFERENCES "conversation_monitors"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_work_items'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_work_items'::regclass AND attname = 'account_id')]) THEN
    ALTER TABLE "conversation_monitor_work_items" ADD FOREIGN KEY ("account_id") REFERENCES "accounts"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitor_work_items'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitor_work_items'::regclass AND attname = 'conversation_id')]) THEN
    ALTER TABLE "conversation_monitor_work_items" ADD FOREIGN KEY ("conversation_id") REFERENCES "conversations"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitors'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitors'::regclass AND attname = 'account_id')]) THEN
    ALTER TABLE "conversation_monitors" ADD FOREIGN KEY ("account_id") REFERENCES "accounts"(id) ON DELETE CASCADE;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'conversation_monitors'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'conversation_monitors'::regclass AND attname = 'user_id')]) THEN
    ALTER TABLE "conversation_monitors" ADD FOREIGN KEY ("user_id") REFERENCES "users"(id) ON DELETE SET NULL;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM pg_constraint WHERE conrelid = 'shopify_custom_apps'::regclass AND contype = 'f'
      AND conkey = ARRAY[(SELECT attnum FROM pg_attribute WHERE attrelid = 'shopify_custom_apps'::regclass AND attname = 'account_id')]) THEN
    ALTER TABLE "shopify_custom_apps" ADD FOREIGN KEY ("account_id") REFERENCES "accounts"(id);
  END IF;

  -- Indexes on existing tables.
  CREATE INDEX IF NOT EXISTS index_calls_on_account_id_and_created_at ON calls (account_id, created_at);
  CREATE INDEX IF NOT EXISTS index_calls_ringing_on_provider_and_created_at ON calls (provider, created_at) WHERE status = 'ringing';
  CREATE INDEX IF NOT EXISTS index_messages_on_sender_and_created ON messages (sender_type, sender_id, created_at);
  CREATE INDEX IF NOT EXISTS index_data_imports_on_initiated_by_id ON data_imports (initiated_by_id);
  CREATE INDEX IF NOT EXISTS index_data_imports_on_source_provider ON data_imports (source_provider);
  CREATE INDEX IF NOT EXISTS index_channel_whatsapp_on_phone_number_health_checked_at ON channel_whatsapp (phone_number_health_checked_at);
  CREATE INDEX IF NOT EXISTS index_conversations_on_created_at ON conversations (created_at);
  CREATE INDEX IF NOT EXISTS index_conversations_on_account_id_status_created_at ON conversations (account_id, status, created_at);
  CREATE INDEX IF NOT EXISTS index_audits_on_associated_and_created_at ON audits (associated_type, associated_id, created_at);
  CREATE INDEX IF NOT EXISTS index_automation_rules_on_monitor_id ON automation_rules (monitor_id);
  CREATE INDEX IF NOT EXISTS index_articles_on_category_id ON articles (category_id);
  -- Pulsar's own indexes (0002), which an existing Chatwoot database does not have.
  CREATE INDEX IF NOT EXISTS index_conversations_on_account_id_and_last_activity_at
    ON conversations (account_id, last_activity_at DESC NULLS LAST, id DESC);
  CREATE INDEX IF NOT EXISTS index_messages_on_conversation_id_and_echo_id
    ON messages (conversation_id, (additional_attributes ->> 'echo_id')) WHERE additional_attributes ? 'echo_id';

  -- Email templates gain an inbox scope (20260706000000). Upstream replaces the unique index; no rows change.
  IF EXISTS (SELECT 1 FROM email_templates WHERE account_id IS NULL AND inbox_id IS NULL
             GROUP BY name, template_type, locale HAVING count(*) > 1) THEN
    RAISE EXCEPTION 'duplicate installation email_templates (name, template_type, locale) must be resolved before upgrading';
  END IF;
  CREATE INDEX IF NOT EXISTS index_email_templates_on_inbox_id ON email_templates (inbox_id);
  CREATE UNIQUE INDEX IF NOT EXISTS index_email_templates_on_installation_scope
    ON email_templates (name, template_type, locale) WHERE account_id IS NULL AND inbox_id IS NULL;
  CREATE UNIQUE INDEX IF NOT EXISTS index_email_templates_on_account_scope
    ON email_templates (account_id, name, template_type, locale) WHERE account_id IS NOT NULL AND inbox_id IS NULL;
  CREATE UNIQUE INDEX IF NOT EXISTS index_email_templates_on_inbox_scope
    ON email_templates (inbox_id, name, template_type, locale) WHERE inbox_id IS NOT NULL;
  DROP INDEX IF EXISTS index_email_templates_on_name_and_account_id;

  -- Custom tools move from account scope to assistant scope (20260907092035 + 092039):
  -- the first assistant keeps the row, every further assistant of the account gets a copy.
  DROP INDEX IF EXISTS index_captain_custom_tools_on_account_id_and_slug;
  CREATE UNIQUE INDEX IF NOT EXISTS index_captain_custom_tools_on_assistant_id_and_slug ON captain_custom_tools (assistant_id, slug);
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260907092039') THEN
    DECLARE
      cols text;
    BEGIN
      SELECT string_agg(quote_ident(attname), ', ') INTO cols FROM pg_attribute
       WHERE attrelid = 'captain_custom_tools'::regclass AND attnum > 0 AND NOT attisdropped
         AND attname NOT IN ('id', 'assistant_id');
      EXECUTE format(
        'INSERT INTO captain_custom_tools (assistant_id, %1$s)
         SELECT a.id, %2$s FROM captain_custom_tools t
           JOIN captain_assistants a ON a.account_id = t.account_id
          WHERE t.assistant_id IS NULL
            AND a.id <> (SELECT min(id) FROM captain_assistants f WHERE f.account_id = t.account_id)',
        cols, 't.' || replace(cols, ', ', ', t.'));
      UPDATE captain_custom_tools t
         SET assistant_id = (SELECT min(id) FROM captain_assistants f WHERE f.account_id = t.account_id)
       WHERE t.assistant_id IS NULL;
    END;
  END IF;

  -- Data steps, each skipped if Rails already ran it.
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260618000000') THEN
    UPDATE calls SET status = 'rejected' WHERE status = 'failed' AND end_reason = 'agent_rejected';
  END IF;
  -- Two feature_flags bits were repurposed and must start off: unread_count_for_filters (57), branded_email_templates (31).
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260629000000') THEN
    UPDATE accounts SET feature_flags = feature_flags & ~(1::bigint << 56) WHERE feature_flags & (1::bigint << 56) <> 0;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260706000001') THEN
    UPDATE accounts SET feature_flags = feature_flags & ~(1::bigint << 30) WHERE feature_flags & (1::bigint << 30) <> 0;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260803000000') THEN
    -- Same precedence as Chatwoot's Account#captain_auto_resolve_mode (captain_tasks is feature_flags bit 61).
    UPDATE captain_assistants c SET config = c.config || jsonb_build_object('auto_resolve_mode',
        CASE WHEN a.settings ->> 'captain_auto_resolve_mode' IN ('evaluated', 'legacy', 'disabled')
               THEN a.settings ->> 'captain_auto_resolve_mode'
             WHEN a.settings -> 'captain_disable_auto_resolve' = 'true'::jsonb THEN 'disabled'
             WHEN a.feature_flags & (1::bigint << 60) <> 0 THEN 'evaluated'
             ELSE 'legacy' END)
      FROM accounts a WHERE a.id = c.account_id AND NOT c.config ? 'auto_resolve_mode';
  END IF;
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260811000001') THEN
    UPDATE conversations SET ai_assignee_type = 'AgentBot' WHERE ai_assignee_type IS NULL AND assignee_agent_bot_id IS NOT NULL;
    UPDATE conversations SET ai_assignee_type = NULL WHERE ai_assignee_type = 'AgentBot' AND assignee_agent_bot_id IS NULL;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20260925000000') THEN
    UPDATE conversation_monitor_evaluations SET first_matched_at = matched_at
     WHERE status = 'matched' AND matched_at IS NOT NULL AND first_matched_at IS NULL;
  END IF;
  -- feature_flags_ext_1: mobile_voice_push is bit 13, data_import bit 2.
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20261014152259') THEN
    UPDATE accounts SET feature_flags_ext_1 = feature_flags_ext_1 | 4096;
  END IF;
  IF NOT EXISTS (SELECT 1 FROM schema_migrations WHERE version = '20261017230231') THEN
    UPDATE accounts a SET settings = coalesce(a.settings, '{}'::jsonb) || '{"translation_provider": "google_translate"}'
     WHERE coalesce(a.settings ->> 'translation_provider', '') = ''
       AND EXISTS (SELECT 1 FROM integrations_hooks h WHERE h.account_id = a.id AND h.app_id = 'google_translate');
  END IF;
  UPDATE accounts SET feature_flags_ext_1 = feature_flags_ext_1 | 2;

  -- Upstream versions handled above (later ones are recorded by 0008..0014). Deliberately not recorded,
  -- because their data steps were not run: 20260714123000, 20261006233107, 20261008090132, 20261015063804.
  INSERT INTO schema_migrations (version) VALUES
    ('20260616120000'), ('20260617000000'), ('20260618000000'), ('20260620000000'), ('20260622000000'),
    ('20260623000000'), ('20260629000000'), ('20260630000000'), ('20260702000000'), ('20260702000001'),
    ('20260702000002'), ('20260702000003'), ('20260706000000'), ('20260706000001'), ('20260706215758'),
    ('20260709060000'), ('20260709060100'), ('20260709060200'), ('20260709091147'), ('20260710000000'),
    ('20260713184351'), ('20260715000000'), ('20260718000000'), ('20260724000100'), ('20260728000001'),
    ('20260729051500'), ('20260731140853'), ('20260803000000'), ('20260803130000'), ('20260804000000'),
    ('20260804000001'), ('20260804000002'), ('20260804000003'), ('20260806000000'), ('20260807101420'),
    ('20260807133000'), ('20260811000000'), ('20260811000001'), ('20260813000000'), ('20260814000000'),
    ('20260831000000'), ('20260907092035'), ('20260907092039'), ('20260917000000'), ('20260922000000'),
    ('20260922090000'), ('20260924000000'), ('20260924100000'), ('20260924120000'), ('20260925000000'),
    ('20260925000001'), ('20260929100000'), ('20261006212107'), ('20261008055516'), ('20261008061547'),
    ('20261009081158'), ('20261009094528'), ('20261009170254'), ('20261013072916'), ('20261014152259'),
    ('20261016080629'), ('20261017230231'), ('20261019130258'), ('20261019143116'), ('20261021105045'),
    ('20261026062035'), ('20261027115208'), ('20261103142055')
  ON CONFLICT DO NOTHING;
END
$upgrade$;
