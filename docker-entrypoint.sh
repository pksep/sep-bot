#!/bin/sh
set -e

VAULT_ENV_FILE="${VAULT_ENV_FILE:-/vault/secrets/runtime.env}"

if [ -f "$VAULT_ENV_FILE" ]; then
    echo "Loading runtime environment from Vault..."
    set -a
    . "$VAULT_ENV_FILE"
    set +a
fi

if [ "$RUN_DB_SETUP" = "true" ]; then
    echo "⚠️  RUN_DB_SETUP is true. Running database setup..."
    bun bin/deploy/delete-create-db.mjs
else
    echo "Skipping database setup (RUN_DB_SETUP is not true)."
fi
 
if [ "${RUN_MIGRATIONS_ON_STARTUP:-true}" = "true" ]; then
    echo "Running migrations..."
    bun run migrate:up
else
    echo "Skipping startup migrations."
fi

echo "Starting application..."
exec "$@"
