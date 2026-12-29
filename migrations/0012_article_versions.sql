-- Chatwoot #17015 (20261208064609): Help Center article version history.
CREATE TABLE IF NOT EXISTS public.article_versions (
  id BIGSERIAL PRIMARY KEY,
  account_id BIGINT NOT NULL,
  article_id BIGINT NOT NULL,
  user_id BIGINT,
  title VARCHAR,
  content TEXT,
  created_at TIMESTAMP(6) WITHOUT TIME ZONE NOT NULL DEFAULT now(),
  updated_at TIMESTAMP(6) WITHOUT TIME ZONE NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS index_article_versions_on_account_id ON public.article_versions (account_id);
CREATE INDEX IF NOT EXISTS index_article_versions_on_article_id_and_created_at ON public.article_versions (article_id, created_at);
INSERT INTO public.schema_migrations (version) VALUES ('20261208064609') ON CONFLICT DO NOTHING;
