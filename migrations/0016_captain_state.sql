-- Short-lived Captain state that Chatwoot keeps in Redis: email verification codes, refund prompts and
-- confirmations, refund request markers and locks. Rows expire and are purged when new ones are written.
CREATE TABLE IF NOT EXISTS public.pulsar_captain_state (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);
