-- Chatwoot #17121, 20261215125127: nullable identifier proved by a JWT session.
ALTER TABLE public.contact_inboxes ADD COLUMN IF NOT EXISTS verified_identifier VARCHAR;
INSERT INTO public.schema_migrations (version) VALUES ('20261215125127') ON CONFLICT DO NOTHING;

-- Shared effective verification predicate: legacy HMAC only on non-token contacts.
CREATE OR REPLACE FUNCTION public.pulsar_session_verified(proof text, hmac boolean, identifier text, marks jsonb)
RETURNS boolean LANGUAGE SQL IMMUTABLE AS $$
    SELECT CASE
        WHEN identifier IS NOT NULL AND identifier <> '' AND
             marks->'identifier'->>'digest' = encode(sha256(convert_to(identifier, 'UTF8')), 'hex')
        THEN coalesce(proof = identifier, false)
        ELSE coalesce(hmac, false)
    END
$$;
