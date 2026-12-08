use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use lapin::{
    BasicProperties, Channel, Connection, ConnectionProperties, Consumer, ExchangeKind,
    options::*,
    types::{FieldTable, ShortString},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{oneshot, watch};

#[derive(Clone)]
pub struct Broker {
    session: watch::Receiver<Option<Arc<RpcSession>>>,
}

pub struct RpcSession {
    channel: Channel,
    reply_to: ShortString,
    pending: Mutex<HashMap<String, oneshot::Sender<Vec<u8>>>>,
}

// Dropping the HTTP future, timing out and failing to publish all release the waiter.
struct PendingReply<'a> {
    session: &'a RpcSession,
    id: String,
}

impl Drop for PendingReply<'_> {
    fn drop(&mut self) {
        self.session.pending.lock().unwrap().remove(&self.id);
    }
}

impl RpcSession {
    pub(crate) async fn open(conn: &Connection) -> Result<(Arc<Self>, Consumer)> {
        let channel = conn.create_channel().await?;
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
        let consumer = channel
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
        Ok((
            Arc::new(Self {
                channel,
                reply_to: queue.name().clone(),
                pending: Mutex::new(HashMap::new()),
            }),
            consumer,
        ))
    }

    pub(crate) async fn dispatch(&self, mut consumer: Consumer) -> Result<()> {
        let channel_id = self.channel.id();
        while let Some(reply) = consumer.next().await {
            let reply = reply.with_context(|| format!("RPC reply channel {channel_id}"))?;
            if let Some(id) = reply.properties.correlation_id()
                && let Some(sender) = self.pending.lock().unwrap().remove(id.as_str())
            {
                let _ = sender.send(reply.data);
            }
        }
        bail!("RPC reply consumer on channel {channel_id} closed")
    }

    async fn request(&self, key: &str, payload: Value, timeout: Duration) -> Result<Value> {
        let waiter = PendingReply {
            session: self,
            id: uuid::Uuid::new_v4().to_string(),
        };
        let (send, receive) = oneshot::channel();
        self.pending.lock().unwrap().insert(waiter.id.clone(), send);
        let props = BasicProperties::default()
            .with_reply_to(self.reply_to.clone())
            .with_correlation_id(waiter.id.clone().into())
            .with_expiration(timeout.as_millis().to_string().into())
            .with_content_type("application/json".into());
        self.channel
            .basic_publish(
                "bot.commands",
                key,
                BasicPublishOptions::default(),
                &serde_json::to_vec(&payload)?,
                props,
            )
            .await?
            .await?;
        let bytes = receive.await.context("Chat reply consumer closed")?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

impl Broker {
    pub fn new() -> (Self, watch::Sender<Option<Arc<RpcSession>>>) {
        let (tx, session) = watch::channel(None);
        (Self { session }, tx)
    }

    pub fn connected(&self) -> bool {
        self.session
            .borrow()
            .as_ref()
            .is_some_and(|s| s.channel.status().connected())
    }

    pub async fn call(&self, key: &str, payload: Value, timeout: Duration) -> Result<Value> {
        let mut sessions = self.session.clone();
        let session = sessions
            .borrow_and_update()
            .clone()
            .context("RabbitMQ is unavailable")?;
        tokio::select! {
            reply = tokio::time::timeout(timeout, session.request(key, payload, timeout)) => {
                reply.context("Chat request timed out")?
            }
            _ = sessions.changed() => bail!("Chat reply consumer closed"),
        }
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

pub async fn connect(url: &str) -> Result<Connection> {
    let conn = Connection::connect(url, ConnectionProperties::default()).await?;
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
