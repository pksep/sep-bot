use anyhow::{Result, ensure};
use sqlx::PgPool;

struct Migration {
    name: &'static str,
    up: &'static str,
    down: &'static str,
}
macro_rules! migration {
    ($name:literal) => {
        Migration {
            name: concat!($name, ".js"),
            up: include_str!(concat!("../migrations/", $name, ".up.sql")),
            down: include_str!(concat!("../migrations/", $name, ".down.sql")),
        }
    };
}
const STEPS: &[Migration] = &[
    migration!("2026.03.30T01-create-bots-table"),
    migration!("2026.03.30T02-create-updates-table"),
    migration!("2026.07.15T01-add-bot-commands-column"),
    migration!("2026.07.15T02-backfill-office-vpn-bot-commands"),
];

/// Legacy container initialization, explicitly enabled with RUN_DB_SETUP=true.
pub async fn recreate(raw: &str) -> Result<()> {
    use sqlx::{Connection, PgConnection};
    let mut url = url::Url::parse(raw)?;
    let name = url.path().trim_start_matches('/').to_owned();
    let mut chars = name.chars();
    ensure!(
        chars
            .next()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
            && name.len() <= 63
            && !matches!(name.as_str(), "postgres" | "template0" | "template1"),
        "Invalid database name for explicit initialization"
    );
    url.set_path("/postgres");
    let mut admin = PgConnection::connect(url.as_str()).await?;
    sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname=$1 AND pid<>pg_backend_pid()")
        .bind(&name).execute(&mut admin).await?;
    sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{name}""#))
        .execute(&mut admin)
        .await?;
    sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
        .execute(&mut admin)
        .await?;
    Ok(())
}

pub async fn run(db: &PgPool, direction: &str) -> Result<()> {
    ensure!(
        matches!(direction, "up" | "down" | "status"),
        "Expected up, down or status"
    );
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('sep-bot schema'))")
        .execute(&mut *tx)
        .await?;
    sqlx::query(r#"CREATE TABLE IF NOT EXISTS "SequelizeMeta" (name varchar(255) PRIMARY KEY)"#)
        .execute(&mut *tx)
        .await?;
    let executed: Vec<String> =
        sqlx::query_scalar(r#"SELECT name FROM "SequelizeMeta" ORDER BY name"#)
            .fetch_all(&mut *tx)
            .await?;
    match direction {
        "up" => {
            for step in STEPS
                .iter()
                .filter(|s| !executed.iter().any(|n| n == s.name))
            {
                sqlx::raw_sql(step.up).execute(&mut *tx).await?;
                sqlx::query(r#"INSERT INTO "SequelizeMeta" (name) VALUES ($1)"#)
                    .bind(step.name)
                    .execute(&mut *tx)
                    .await?;
            }
            sqlx::raw_sql(include_str!("../migrations/delivery.sql"))
                .execute(&mut *tx)
                .await?;
        }
        "down" => {
            if let Some(step) = STEPS
                .iter()
                .rev()
                .find(|s| executed.iter().any(|n| n == s.name))
            {
                if step.name.contains("create-updates-table") {
                    sqlx::query("DROP TABLE IF EXISTS sep_bot_outbox")
                        .execute(&mut *tx)
                        .await?;
                }
                if step.name.contains("create-bots-table") {
                    sqlx::query("DROP TABLE IF EXISTS sep_bot_receipts")
                        .execute(&mut *tx)
                        .await?;
                }
                sqlx::raw_sql(step.down).execute(&mut *tx).await?;
                sqlx::query(r#"DELETE FROM "SequelizeMeta" WHERE name=$1"#)
                    .bind(step.name)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        _ => {
            for step in STEPS {
                println!(
                    "{} {}",
                    if executed.iter().any(|n| n == step.name) {
                        "up"
                    } else {
                        "pending"
                    },
                    step.name
                );
            }
        }
    }
    tx.commit().await?;
    Ok(())
}
