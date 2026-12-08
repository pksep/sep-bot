use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use lapin::{
    BasicProperties, Channel, Connection, ConnectionProperties, ExchangeKind, options::*,
    types::FieldTable,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

#[derive(Clone)]
pub struct Broker {
    connection: watch::Receiver<Option<Arc<Connection>>>,
}

impl Broker {
    pub fn new() -> (Self, watch::Sender<Option<Arc<Connection>>>) {
        let (tx, connection) = watch::channel(None);
        (Self { connection }, tx)
    }

    pub fn connected(&self) -> bool {
        self.connection
            .borrow()
            .as_ref()
            .is_some_and(|c| c.status().connected())
    }

    pub async fn call(&self, key: &str, payload: Value, timeout: Duration) -> Result<Value> {
        let conn = self
            .connection
            .borrow()
            .clone()
            .context("RabbitMQ is unavailable")?;
        let channel = tokio::time::timeout(timeout, conn.create_channel()).await??;
        let reply = tokio::time::timeout(timeout, Self::rpc(&channel, key, payload, timeout)).await;
        let _ = tokio::time::timeout(
            Duration::from_secs(1),
            channel.close(200, "Request complete"),
        )
        .await;
        reply.context("Chat request timed out")?
    }

    async fn rpc(channel: &Channel, key: &str, payload: Value, timeout: Duration) -> Result<Value> {
        let queue = channel
            .queue_declare(
                "",
                QueueDeclareOptions {
                    exclusive: true,
                    auto_delete: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await?;
        let mut receiver = channel
            .basic_consume(
                queue.name().as_str(),
                "",
                BasicConsumeOptions {
                    no_ack: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await?;
        let id = uuid::Uuid::new_v4().to_string();
        let props = BasicProperties::default()
            .with_reply_to(queue.name().clone())
            .with_correlation_id(id.clone().into())
            .with_expiration(timeout.as_millis().to_string().into())
            .with_content_type("application/json".into());
        channel
            .basic_publish(
                "bot.commands",
                key,
                BasicPublishOptions::default(),
                &serde_json::to_vec(&payload)?,
                props,
            )
            .await?
            .await?;
        while let Some(reply) = receiver.next().await {
            let reply = reply?;
            if reply
                .properties
                .correlation_id()
                .as_ref()
                .is_some_and(|v| v.as_str() == id)
            {
                return Ok(serde_json::from_slice(&reply.data)?);
            }
        }
        bail!("Chat reply consumer closed")
    }

    pub async fn result(&self, key: &str, payload: Value) -> Result<Value> {
        let reply = self.call(key, payload, Duration::from_secs(10)).await?;
        chat_result(&reply)
    }

    pub async fn topic(&self, key: &str, topic: &str, requester: &str) -> Result<Value> {
        let req = topic_request(key, topic, requester);
        chat_result(&self.call(req.0, req.1, req.2).await?)
    }
}

pub fn topic_request<'a>(key: &'a str, topic: &str, requester: &str) -> (&'a str, Value, Duration) {
    (
        key,
        json!({"topicId":topic,"requesterUserId":requester}),
        Duration::from_secs(10),
    )
}
pub fn chat_result(reply: &Value) -> Result<Value> {
    if reply["ok"] != true {
        bail!(
            "{}",
            reply["error"]
                .as_str()
                .or(reply["description"].as_str())
                .unwrap_or("Chat operation failed")
        )
    }
    Ok(reply["result"].clone())
}

pub async fn connect(url: &str) -> Result<Arc<Connection>> {
    let conn = Arc::new(Connection::connect(url, ConnectionProperties::default()).await?);
    let channel = conn.create_channel().await?;
    for exchange in ["bot.commands", "chat.events"] {
        channel
            .exchange_declare(
                exchange,
                ExchangeKind::Topic,
                ExchangeDeclareOptions {
                    durable: true,
                    ..Default::default()
                },
                FieldTable::default(),
            )
            .await?;
    }
    Ok(conn)
}
