CREATE TABLE updates (
  id bigserial PRIMARY KEY,
  bot_id integer NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
  type varchar(255) NOT NULL,
  payload jsonb NOT NULL,
  "createdAt" timestamptz NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_updates_bot_id_id ON updates(bot_id, id);
