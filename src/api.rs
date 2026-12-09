use crate::{
    App, Error, Input,
    store::{self, Bot},
};
use anyhow::{Context, Result};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub async fn handle(
    State(app): State<App>,
    Path((segment, method)): Path<(String, String)>,
    Input(data): Input,
) -> Result<Response, Error> {
    let raw = segment
        .strip_prefix("bot")
        .filter(|s| !s.is_empty())
        .ok_or_else(Error::not_found)?;
    if !METHODS.contains(&method.as_str()) {
        return Err(Error::not_found());
    }
    let bot = store::token_bot(&app.db, raw).await?.ok_or_else(|| {
        Error::new(
            401,
            json!({"ok":false,"error_code":401,"description":"Unauthorized: invalid bot token"}),
        )
    })?;
    match method.as_str() {
        "setMyCommands" => validate_commands(&data)?,
        "setWebhook" => validate_webhook(&data)?,
        _ => {}
    }
    let response = match operation(&app, &bot, &method, &data).await {
        Ok(result) => json!({"ok":true,"result":result}),
        Err(err) => json!({"ok":false,"error_code":400,"description":err.to_string()}),
    };
    Ok((StatusCode::CREATED, Json(response)).into_response())
}
const METHODS: &[&str] = &[
    "getMe",
    "setMyCommands",
    "getMyCommands",
    "sendMessage",
    "editMessageText",
    "deleteMessage",
    "getUploadUrl",
    "sendDocument",
    "sendPhoto",
    "getUpdates",
    "setWebhook",
    "deleteWebhook",
    "getWebhookInfo",
    "getChat",
    "getChatMembersCount",
];

pub fn valid_keys(input: &Value, allowed: &[&str]) -> Vec<String> {
    input
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| !allowed.contains(&k.as_str()))
        .map(|(k, _)| format!("property {k} should not exist"))
        .collect()
}
fn validation(errors: Vec<String>) -> Result<(), Error> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(Error::validation(errors))
    }
}

pub(crate) fn string_length(
    errors: &mut Vec<String>,
    value: &Value,
    key: &str,
    min: usize,
    max: usize,
) {
    let length = value.as_str().map(|text| text.chars().count());
    if length.is_none_or(|n| n > max) {
        errors.push(format!(
            "{key} must be shorter than or equal to {max} characters"
        ));
    }
    if length.is_none_or(|n| n < min) {
        errors.push(format!(
            "{key} must be longer than or equal to {min} characters"
        ));
    }
    if length.is_none() {
        errors.push(format!("{key} must be a string"));
    }
}

pub fn validate_webhook(input: &Value) -> Result<(), Error> {
    let mut errors = valid_keys(input, &["url", "secret", "allowed_updates"]);
    if input["url"].as_str().is_none_or(|s| {
        url::Url::parse(s).map_or(true, |u| u.scheme() != "https" || u.host_str().is_none())
    }) {
        errors.push("url must be a URL address".into());
    }
    if !input["url"].is_string() {
        errors.push("url must be a string".into());
    }
    if !input["secret"].is_null() {
        string_length(&mut errors, &input["secret"], "secret", 1, 256);
    }
    if !input["allowed_updates"].is_null() {
        let items = input["allowed_updates"].as_array();
        if !items.map_or_else(
            || input["allowed_updates"].is_string(),
            |a| a.iter().all(Value::is_string),
        ) {
            errors.push("each value in allowed_updates must be a string".into());
        }
        if items.is_none_or(|a| a.len() > 100) {
            errors.push("allowed_updates must contain no more than 100 elements".into());
        }
        if items.is_none() {
            errors.push("allowed_updates must be an array".into());
        }
    }
    validation(errors)
}

fn validate_commands(input: &Value) -> Result<(), Error> {
    let mut errors = valid_keys(input, &["commands"]);
    let Some(items) = input["commands"].as_array() else {
        if !input["commands"].is_null() && !input["commands"].is_object() {
            errors.push(
                "each value in nested property commands must be either object or array".into(),
            );
        }
        errors.push("commands must contain no more than 50 elements".into());
        errors.push("commands must be an array".into());
        return Err(Error::validation(errors));
    };
    if items.len() > 50 {
        errors.push("commands must contain no more than 50 elements".into());
    }
    for (i, c) in items.iter().enumerate() {
        if !c.is_object() {
            errors.push(format!(
                "commands.{i}.each value in nested property commands must be either object or array"
            ));
            continue;
        }
        let mut nested = valid_keys(c, &["command", "description"]);
        let name = c["command"].as_str().unwrap_or("");
        let bare = name.strip_prefix('/').unwrap_or(name);
        if bare.is_empty()
            || !bare
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            nested
                .push("Command can contain only a-z, A-Z, 0-9, _, - and optional leading /".into());
        }
        string_length(&mut nested, &c["command"], "command", 1, 64);
        string_length(&mut nested, &c["description"], "description", 1, 256);
        errors.extend(nested.into_iter().map(|msg| format!("commands.{i}.{msg}")));
    }
    validation(errors)
}

pub fn copy_keys(input: &Value, output: &mut Value, keys: &[(&str, &str)]) {
    for (src, dst) in keys {
        if let Some(v) = input.get(src) {
            output[dst] = v.clone()
        }
    }
}

pub async fn register_webhook<F, V, S, W>(
    id: i32,
    input: &Value,
    validate: F,
    save: S,
) -> Result<()>
where
    F: FnOnce(String) -> V,
    V: Future<Output = Result<()>>,
    S: FnOnce(i32, Value) -> W,
    W: Future<Output = Result<()>>,
{
    let url = input["url"].as_str().context("URL is invalid")?;
    validate(url.to_owned()).await?;
    let mut config = json!({"url":url});
    copy_keys(
        input,
        &mut config,
        &[("secret", "secret"), ("allowed_updates", "allowedUpdates")],
    );
    save(id, config).await
}

fn tagged_users(value: &Value) -> Result<Vec<Uuid>> {
    const INVALID: &str = "tagged_user_ids must contain at most 100 user UUIDs";
    let items = value
        .as_array()
        .filter(|items| items.len() <= 100)
        .context(INVALID)?;
    let mut unique = HashSet::new();
    let mut users = Vec::new();
    for item in items {
        let text = item.as_str().filter(|s| s.len() == 36).context(INVALID)?;
        let id = Uuid::try_parse(text).ok().context(INVALID)?;
        if unique.insert(id) {
            users.push(id);
        }
    }
    Ok(users)
}

async fn operation(app: &App, bot: &Bot, method: &str, b: &Value) -> Result<Value> {
    let chat = b["chat_id"].as_str().unwrap_or_default();
    let user = bot.user.to_string();
    match method {
        "getMe" => {
            Ok(json!({"id":bot.id,"is_bot":true,"first_name":bot.display,"username":bot.username}))
        }
        "setMyCommands" => {
            let normalized = store::commands(&b["commands"])?;
            if normalized != bot.commands {
                sqlx::query(
                    r#"UPDATE bots SET commands=$2,"updatedAt"=now()
                       WHERE id=$1 AND commands IS DISTINCT FROM $2"#,
                )
                .bind(bot.id)
                .bind(normalized)
                .execute(&app.db)
                .await?;
            }
            Ok(json!(true))
        }
        "getMyCommands" => Ok(bot.commands.clone()),
        "sendMessage" | "sendDocument" | "sendPhoto" => {
            let mut payload = json!({"senderUserId":user});
            copy_keys(
                b,
                &mut payload,
                &[
                    ("chat_id", "topicId"),
                    ("reply_to_message_id", "replyMessageId"),
                ],
            );
            if method == "sendMessage" {
                copy_keys(b, &mut payload, &[("text", "text")]);
                if let Some(ids) = b.get("tagged_user_ids") {
                    payload["taggedUserIds"] = json!(tagged_users(ids)?);
                }
                if let Some(m) = b.get("reply_markup").filter(|m| !m.is_null()) {
                    payload["ex"] = json!({"reply_markup":m});
                }
            } else {
                payload["text"] = json!(b["caption"].as_str().unwrap_or(""));
                let mime = b["mime_type"].as_str().unwrap_or_default();
                let ty = if method == "sendPhoto" {
                    "IMAGE"
                } else {
                    b["type"].as_str().unwrap_or(if mime.starts_with("image/") {
                        "IMAGE"
                    } else if mime.starts_with("video/") {
                        "VIDEO"
                    } else {
                        "FILE"
                    })
                };
                let mut media = json!({"type":ty});
                copy_keys(
                    b,
                    &mut media,
                    &[
                        ("file_id", "path"),
                        ("file_id", "thumbnailPath"),
                        ("file_name", "originName"),
                        ("file_size", "size"),
                    ],
                );
                if !b["thumbnail_path"].is_null() {
                    media["thumbnailPath"] = b["thumbnail_path"].clone();
                }
                payload["medias"] = json!([media]);
            }
            let reply = app
                .broker
                .call("bot.send_message", payload, Duration::from_secs(10))
                .await?;
            if reply["ok"] != true {
                anyhow::bail!(
                    "{}",
                    reply["error"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Failed to send message")
                );
            }
            Ok(store::formatted_message(&reply["result"], None))
        }
        "editMessageText" | "deleteMessage" => {
            let edit = method == "editMessageText";
            let mut payload = json!({"senderUserId":user});
            copy_keys(b, &mut payload, &[("message_id", "messageId")]);
            if edit {
                copy_keys(b, &mut payload, &[("text", "text")]);
            } else {
                copy_keys(b, &mut payload, &[("chat_id", "topicId")]);
            }
            let reply = app
                .broker
                .call(
                    if edit {
                        "bot.edit_message"
                    } else {
                        "bot.delete_message"
                    },
                    payload,
                    Duration::from_secs(10),
                )
                .await?;
            Ok(if edit {
                store::formatted_message(&reply["result"], None)
            } else {
                json!(true)
            })
        }
        "getUploadUrl" => {
            let mut payload = json!({});
            copy_keys(
                b,
                &mut payload,
                &[("file_name", "filename"), ("mime_type", "mimeType")],
            );
            let r = app.broker.result("bot.get_upload_url", payload).await?;
            let mut info = json!({});
            copy_keys(
                &r,
                &mut info,
                &[
                    ("objectName", "file_id"),
                    ("uploadUrl", "upload_url"),
                    ("publicUrl", "public_url"),
                ],
            );
            Ok(info)
        }
        "getUpdates" => {
            let integer = |v: &Value| v.as_i64().or_else(|| v.as_str()?.parse().ok());
            let offset = integer(&b["offset"]).unwrap_or(0);
            let limit = integer(&b["limit"]).unwrap_or(100).min(100);
            let deadline = Instant::now()
                + Duration::from_secs(integer(&b["timeout"]).unwrap_or(30).clamp(0, 60) as u64);
            loop {
                let rows=sqlx::query("SELECT id,payload FROM updates WHERE bot_id=$1 AND id>=$2 ORDER BY id LIMIT $3").bind(bot.id).bind(offset).bind(limit).fetch_all(&app.db).await?;
                if !rows.is_empty() || Instant::now() >= deadline {
                    return Ok(Value::Array(
                        rows.into_iter()
                            .map(|r| {
                                let mut p: Value = r.get("payload");
                                p["update_id"] = json!(r.get::<i64, _>("id").to_string());
                                p
                            })
                            .collect(),
                    ));
                }
                tokio::time::sleep_until(
                    deadline.min(Instant::now() + Duration::from_secs(1)).into(),
                )
                .await;
            }
        }
        "setWebhook" => {
            register_webhook(
                bot.id,
                b,
                |url| async move {
                    tokio::time::timeout(crate::webhook::TIMEOUT, crate::webhook::resolve(&url))
                        .await??;
                    Ok(())
                },
                |id, hook| async move {
                    sqlx::query(
                        r#"UPDATE bots SET webhook_config=$2,"updatedAt"=now() WHERE id=$1"#,
                    )
                    .bind(id)
                    .bind(hook)
                    .execute(&app.db)
                    .await?;
                    Ok(())
                },
            )
            .await?;
            Ok(json!(true))
        }
        "deleteWebhook" => {
            sqlx::query(r#"UPDATE bots SET webhook_config=NULL,"updatedAt"=now() WHERE id=$1"#)
                .bind(bot.id)
                .execute(&app.db)
                .await?;
            Ok(json!(true))
        }
        "getWebhookInfo" => Ok(bot.hook.clone().unwrap_or_else(|| json!({"url":""}))),
        "getChat" => {
            let r = app.broker.topic("bot.get_topic_info", chat, &user).await?;
            Ok(json!({"id":r["id"],"type":if r["type"]=="DM"{"private"}else{"group"}}))
        }
        "getChatMembersCount" => {
            let r = app
                .broker
                .topic("bot.get_topic_members", chat, &user)
                .await?;
            Ok(json!(r.as_array().map_or(0, Vec::len)))
        }
        _ => anyhow::bail!("Unknown method"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_accept_up_to_100_entries_before_deduplication() {
        let id = Uuid::new_v4();
        assert_eq!(tagged_users(&json!(vec![id; 100])).unwrap(), vec![id]);
        assert!(tagged_users(&json!([])).unwrap().is_empty());
        for invalid in [
            Value::Null,
            json!("text"),
            json!([13]),
            json!([id.simple().to_string()]),
            json!([id.braced().to_string()]),
            json!(vec![id; 101]),
        ] {
            assert_eq!(
                tagged_users(&invalid).unwrap_err().to_string(),
                "tagged_user_ids must contain at most 100 user UUIDs"
            );
        }
    }
}
