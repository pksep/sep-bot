use crate::{
    broker::{self, Broker, RpcSession},
    queue,
    store::formatted_message,
};
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use lapin::{Connection, options::*, types::FieldTable};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

const EVENTS: [(&str, &str, &str); 3] = [
    ("message.new", "message_new", "message"),
    ("message.edit", "message_edit", "edited_message"),
    ("message.delete", "message_delete", "deleted_message"),
];

pub async fn supervise(
    url: String,
    broker: Broker,
    tx: watch::Sender<Option<Arc<RpcSession>>>,
    db: PgPool,
    mut stop: watch::Receiver<bool>,
) {
    while !*stop.borrow() {
        let connected = async {
            let conn = broker::connect(&url).await?;
            let (session, replies) = RpcSession::open(&conn).await?;
            tx.send_replace(Some(session.clone()));
            let subs = EVENTS.into_iter().map(|(key, suffix, kind)| {
                supervise_subscription(&conn, key, suffix, kind, &db, &broker)
            });
            tokio::try_join!(
                session.dispatch(replies),
                futures_util::future::try_join_all(subs)
            )?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            res = connected => {
                if let Err(e) = res {
                    crate::logs::event("error", "ChatBridge", json!(format!("{e:#}")));
                }
            }
            _ = stop.changed() => break,
        }
        tx.send_replace(None);
        tokio::select! {_=tokio::time::sleep(Duration::from_secs(2))=>{},_=stop.changed()=>break}
    }
    tx.send_replace(None);
}

async fn supervise_subscription(
    conn: &Connection,
    key: &str,
    suffix: &str,
    kind: &str,
    db: &PgPool,
    broker: &Broker,
) -> Result<()> {
    loop {
        let result = consume(conn, key, suffix, kind, db, broker)
            .await
            .with_context(|| format!("Chat event subscription {key}"));
        if !conn.status().connected() {
            return result;
        }
        if let Err(e) = result {
            crate::logs::event("error", "ChatBridge", json!(format!("{e:#}")));
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn consume(
    conn: &Connection,
    key: &str,
    suffix: &str,
    kind: &str,
    db: &PgPool,
    broker: &Broker,
) -> Result<()> {
    let chan = conn.create_channel().await?;
    chan.basic_qos(1, Default::default()).await?;
    let queue = format!("bot-gateway.chat-events.{suffix}");
    chan.queue_declare(
        &queue,
        QueueDeclareOptions {
            durable: true,
            ..Default::default()
        },
        FieldTable::default(),
    )
    .await?;
    chan.queue_bind(
        &queue,
        "chat.events",
        key,
        Default::default(),
        FieldTable::default(),
    )
    .await?;
    let mut stream = chan
        .basic_consume(&queue, "", Default::default(), FieldTable::default())
        .await?;
    while let Some(message) = stream.next().await {
        let delivery =
            message.with_context(|| format!("Reading {key} on channel {}", chan.id()))?;
        let bytes = &delivery.data;
        let parsed = serde_json::from_slice::<Value>(bytes);
        let event = match parsed {
            Ok(v) if v["topicId"].is_string() && v["message"]["id"].is_string() => v,
            _ => {
                crate::logs::event("warn", "ChatBridge", json!("Invalid chat event"));
                delivery
                    .reject(BasicRejectOptions { requeue: false })
                    .await?;
                continue;
            }
        };
        let metadata = delivery
            .properties
            .message_id()
            .as_ref()
            .map(|s| s.as_str().to_owned());
        match record(db, broker, kind, &event, metadata.as_deref()).await {
            Ok(()) => {
                delivery.ack(Default::default()).await?;
            }
            Err(e) => {
                crate::logs::event("error", "ChatBridge", json!(e.to_string()));
                tokio::time::sleep(Duration::from_secs(1)).await;
                delivery
                    .nack(BasicNackOptions {
                        multiple: false,
                        requeue: true,
                    })
                    .await?;
            }
        }
    }
    anyhow::bail!("Chat subscription on channel {} closed", chan.id())
}

async fn record(
    db: &PgPool,
    broker: &Broker,
    kind: &str,
    event: &Value,
    delivery_id: Option<&str>,
) -> Result<()> {
    let topic = event["topicId"].as_str().context("Missing topic")?;
    let msg = &event["message"];
    if kind != "deleted_message" && msg["isSystem"] == true {
        return Ok(());
    }
    let rows = sqlx::query("SELECT id,chat_user_id::text AS user FROM bots WHERE is_active")
        .fetch_all(db)
        .await?;
    if rows.is_empty() {
        return Ok(());
    }
    let sender = msg["senderUserId"]
        .as_str()
        .or(msg["senderUser"]["id"].as_str());
    if kind != "deleted_message"
        && rows
            .iter()
            .any(|r| Some(r.get::<String, _>("user").as_str()) == sender)
    {
        return Ok(());
    }
    let members = broker
        .result("bot.get_topic_members", json!({"topicId":topic}))
        .await?;
    let members = members.as_array().context("Invalid chat membership")?;
    let payload = if kind == "deleted_message" {
        json!({"deleted_message":{"message_id":msg["id"],"chat":{"id":topic}}})
    } else {
        json!({(kind):formatted_message(msg,Some(topic))})
    };
    let canonical = serde_json::to_string(event)?;
    let event_key = crate::tokens::hash(&format!("{kind}:{}", delivery_id.unwrap_or(&canonical)));
    let mut tx = db.begin().await?;
    for row in rows {
        let user: String = row.get("user");
        if !members
            .iter()
            .any(|member| member.as_str() == Some(user.as_str()))
        {
            continue;
        }
        let bot: i32 = row.get("id");
        let created = sqlx::query(
            "INSERT INTO sep_bot_receipts(event_key,bot_id) VALUES($1,$2) ON CONFLICT DO NOTHING",
        )
        .bind(&event_key)
        .bind(bot)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if created == 0 {
            continue;
        }
        let id: i64 = sqlx::query_scalar(
            r#"INSERT INTO updates(bot_id,type,payload) VALUES($1,$2,$3) RETURNING id"#,
        )
        .bind(bot)
        .bind(kind)
        .bind(&payload)
        .fetch_one(&mut *tx)
        .await?;
        let hook: Option<Value> = sqlx::query_scalar("SELECT webhook_config FROM bots WHERE id=$1")
            .bind(bot)
            .fetch_one(&mut *tx)
            .await?;
        if let Some(w) = hook.filter(|w| w["url"].is_string()) {
            let mut data = payload.clone();
            data["update_id"] = json!(id.to_string());
            let mut job = json!({"botId":bot,"updateId":id.to_string(),"webhookUrl":w["url"],"payload":data,"attempt":1});
            if let Some(secret) = w.get("secret") {
                job["webhookSecret"] = secret.clone();
            }
            sqlx::query("INSERT INTO sep_bot_outbox(update_id,job) VALUES($1,$2)")
                .bind(id)
                .bind(job)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

pub async fn publish_next(db: &PgPool, redis: &redis::Client) -> Result<bool> {
    let mut tx = db.begin().await?;
    let row=sqlx::query("SELECT update_id,job FROM sep_bot_outbox ORDER BY update_id LIMIT 1 FOR UPDATE SKIP LOCKED").fetch_optional(&mut *tx).await?;
    let Some(row) = row else { return Ok(false) };
    let id: i64 = row.get("update_id");
    let mut conn = redis.get_multiplexed_async_connection().await?;
    queue::enqueue(&mut conn, id, row.get("job")).await?;
    let count = sqlx::query("DELETE FROM sep_bot_outbox WHERE update_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    ensure!(count == 1, "Missing pending delivery");
    tx.commit().await?;
    Ok(true)
}
