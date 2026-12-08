use anyhow::{Context, Result};
use sep_bot::{App, auth::Jwt, broker::Broker, events, logs, migrations, queue, storage, tokens};
use serde_json::json;
use sqlx::postgres::PgPoolOptions;
use std::{
    env,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio::sync::watch;

#[tokio::main]
async fn main() -> Result<()> {
    if let Ok(stage) = env::var("SEP_BOT_ENV") {
        let config = PathBuf::from("env").join(format!(".{stage}.env"));
        if config.is_file() {
            dotenvy::from_path(config)?;
        }
    }
    let command = env::args().nth(1).unwrap_or_else(|| "serve".into());
    let database_url = env::var("DATABASE_URL").context("DATABASE_URL is required")?;
    if command == "serve" && env::var("RUN_DB_SETUP").as_deref() == Ok("true") {
        migrations::recreate(&database_url).await?;
    }
    let db = PgPoolOptions::new()
        .max_connections(50)
        .connect(&database_url)
        .await?;
    if command == "migrate" {
        return migrations::run(&db, &env::args().nth(2).unwrap_or_else(|| "up".into())).await;
    }
    anyhow::ensure!(command == "serve", "Expected serve or migrate");
    let jwt = Jwt::new(
        &env::var("JWT_SECRET").unwrap_or_default(),
        env::var("JWT_ISSUER").unwrap_or_else(|_| "chat-server".into()),
        env::var("JWT_AUDIENCE").unwrap_or_else(|_| "sep-bot".into()),
    )?;
    migrations::run(&db, "up").await?;
    let encryption = tokens::encryption_key(env::var("BOT_TOKEN_ENCRYPTION_KEY").ok().as_deref())?;
    let bucket = storage::configure().await?;
    let redis = redis::Client::open(env::var("REDIS_URL")?)?;
    let (broker, connections) = Broker::new();
    let (stop, stopping) = watch::channel(false);
    let broker_task = tokio::spawn(events::supervise(
        env::var("RABBITMQ_URL").unwrap_or_else(|_| "amqp://localhost:5672".into()),
        broker.clone(),
        connections,
        db.clone(),
        stopping.clone(),
    ));
    let worker = tokio::spawn(queue::worker(redis.clone(), stopping.clone()));
    let publisher = tokio::spawn({
        let db = db.clone();
        let redis = redis.clone();
        let mut stopping = stopping.clone();
        async move {
            while !*stopping.borrow() {
                match events::publish_next(&db, &redis).await {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(e) => logs::event("error", "webhook outbox", json!(e.to_string())),
                }
                tokio::select! {_=stopping.changed()=>break,_=tokio::time::sleep(Duration::from_millis(250))=>{}}
            }
        }
    });
    let origins = env::var("ALLOWED_ORIGIN")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter_map(|s| {
            if s == "*" {
                return Some(s.into());
            }
            url::Url::parse(s)
                .or_else(|_| url::Url::parse(&format!("http://{s}")))
                .ok()
                .map(|u| u.origin().ascii_serialization())
        })
        .collect();
    let app = App {
        started: Instant::now(),
        db: db.clone(),
        broker,
        redis,
        jwt,
        bucket,
        encryption,
        origins,
        testing: env::var("APPLICATION_TYPE").as_deref() == Ok("test"),
    };
    let dir = PathBuf::from(env::var("STATIC_DIR").unwrap_or_else(|_| "static".into()));
    let port = env::var("PORT").unwrap_or_else(|_| "3001".into());
    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}")).await?;
    axum::serve(listener, sep_bot::router(app, &dir))
        .with_graceful_shutdown(shutdown())
        .await?;
    stop.send_replace(true);
    let _ = tokio::join!(broker_task, worker, publisher);
    db.close().await;
    Ok(())
}
async fn shutdown() {
    #[cfg(unix)]
    {
        let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM");
        tokio::select! {_=tokio::signal::ctrl_c()=>{},_=signal.recv()=>{}}
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
