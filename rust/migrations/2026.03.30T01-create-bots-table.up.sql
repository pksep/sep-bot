CREATE TABLE bots (
  id serial PRIMARY KEY,
  chat_user_id uuid NOT NULL UNIQUE,
  owner_user_id uuid NOT NULL,
  username varchar(255) NOT NULL UNIQUE,
  display_name varchar(255) NOT NULL,
  description text,
  api_token text NOT NULL,
  api_token_hash varchar(255) NOT NULL UNIQUE,
  is_active boolean NOT NULL DEFAULT TRUE,
  webhook_config jsonb,
  "createdAt" timestamptz NOT NULL DEFAULT NOW(),
  "updatedAt" timestamptz NOT NULL DEFAULT NOW()
);
CREATE UNIQUE INDEX idx_bots_api_token_hash ON bots(api_token_hash);
CREATE INDEX idx_bots_owner_user_id ON bots(owner_user_id);
