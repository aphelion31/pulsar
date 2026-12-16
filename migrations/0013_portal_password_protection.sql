-- Chatwoot #16159 (20261214130124) & #17037 (20261210130727): portal password protection + schema_migrations parity.
ALTER TABLE public.portals ADD COLUMN IF NOT EXISTS password_digest VARCHAR;
INSERT INTO public.schema_migrations (version) VALUES ('20261210130727') ON CONFLICT DO NOTHING;
INSERT INTO public.schema_migrations (version) VALUES ('20261214130124') ON CONFLICT DO NOTHING;
