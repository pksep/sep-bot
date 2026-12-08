use crate::tokens;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

#[derive(Clone)]
pub struct Bot {
    pub id: i32,
    pub user: Uuid,
    pub username: String,
    pub display: String,
    pub description: Option<String>,
    pub commands: Value,
    pub hook: Option<Value>,
    pub active: bool,
}
impl Bot {
    pub fn from_row(r: PgRow) -> Result<Self> {
        Ok(Self {
            id: r.try_get("id")?,
            user: r.try_get("chat_user_id")?,
            username: r.try_get("username")?,
            display: r.try_get("display_name")?,
            description: r.try_get("description")?,
            commands: r.try_get("commands")?,
            hook: r.try_get("webhook_config")?,
            active: r.try_get("is_active")?,
        })
    }
    pub fn public(&self) -> Value {
        json!({"id":self.id,"chat_user_id":self.user,"username":self.username,"display_name":self.display,"description":self.description,"commands":self.commands,"is_active":self.active,"webhook":self.hook.as_ref().map(|w|json!({"url":w["url"]}))})
    }
}
pub async fn token_bot(db: &PgPool, raw: &str) -> Result<Option<Bot>> {
    sqlx::query("SELECT * FROM bots WHERE is_active AND api_token_hash=$1")
        .bind(tokens::hash(raw))
        .fetch_optional(db)
        .await?
        .map(Bot::from_row)
        .transpose()
}
pub async fn owned(db: &PgPool, id: i32, owner: Uuid) -> Result<Option<Bot>> {
    sqlx::query("SELECT * FROM bots WHERE id=$1 AND owner_user_id=$2")
        .bind(id)
        .bind(owner)
        .fetch_optional(db)
        .await?
        .map(Bot::from_row)
        .transpose()
}
pub async fn by_user(db: &PgPool, user: Uuid) -> Result<Option<Bot>> {
    sqlx::query("SELECT * FROM bots WHERE is_active AND chat_user_id=$1")
        .bind(user)
        .fetch_optional(db)
        .await?
        .map(Bot::from_row)
        .transpose()
}
pub fn commands(items: &Value) -> Result<Value> {
    let mut names = std::collections::HashSet::new();
    let mut out = Vec::new();
    for c in items
        .as_array()
        .filter(|a| a.len() <= 50)
        .context("Invalid bot commands")?
    {
        let name = c["command"]
            .as_str()
            .context("Invalid bot command")?
            .trim_start_matches('/');
        let desc = c["description"]
            .as_str()
            .context("Invalid bot command")?
            .trim();
        anyhow::ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && !desc.is_empty(),
            "Invalid bot command"
        );
        anyhow::ensure!(
            names.insert(name.to_ascii_lowercase()),
            "Duplicate bot command: /{name}"
        );
        out.push(json!({"command":format!("/{name}"),"description":desc}));
    }
    Ok(Value::Array(out))
}
pub fn formatted_message(msg: &Value, event_topic: Option<&str>) -> Value {
    if msg.is_null() {
        return Value::Null;
    }
    let date = msg["createdAt"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|dt| dt.timestamp());
    let mut out = json!({"message_id":msg["id"],"from":{"id":msg["senderUserId"],"is_bot":msg["senderUser"]["isBot"].as_bool().unwrap_or(event_topic.is_none())},"chat":{"id":msg["topicId"]},"date":date,"text":msg["text"].as_str().unwrap_or("")});
    if let Some(topic) = event_topic {
        out["chat"] = json!({"id":topic,"type":"unknown"});
        out["from"]["first_name"] = json!(msg["senderUser"]["initials"].as_str().unwrap_or(""));
        out["from"]["username"] = json!(msg["senderUser"]["nickname"].as_str().unwrap_or(""));
    } else if let Some(media) = msg["media"].as_array().filter(|v| !v.is_empty()) {
        out["media"] = Value::Array(
            media
                .iter()
                .map(|m| {
                    let mut x = json!({});
                    for (src, dst) in [
                        ("path", "path"),
                        ("thumbnailPath", "thumbnail_path"),
                        ("originName", "origin_name"),
                        ("type", "type"),
                    ] {
                        if let Some(v) = m.get(src) {
                            x[dst] = v.clone();
                        }
                    }
                    x["size"] = m["size"]
                        .as_i64()
                        .or_else(|| m["size"].as_str()?.parse().ok())
                        .into();
                    x
                })
                .collect(),
        );
    }
    if let Some(s) = msg["replyMessageId"].as_str().filter(|s| !s.is_empty()) {
        out["reply_to_message"] = json!({"message_id":s});
    }
    out
}
