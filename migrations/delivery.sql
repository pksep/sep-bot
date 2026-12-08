CREATE TABLE IF NOT EXISTS sep_bot_receipts (
    event_key text NOT NULL,
    bot_id integer NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    PRIMARY KEY(event_key,bot_id)
);
CREATE TABLE IF NOT EXISTS sep_bot_outbox (
    update_id bigint PRIMARY KEY REFERENCES updates(id) ON DELETE CASCADE,
    job jsonb NOT NULL
);
