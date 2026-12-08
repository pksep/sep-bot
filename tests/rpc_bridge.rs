use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use lapin::{
    BasicProperties, Connection, ConnectionProperties,
    options::{BasicConsumeOptions, QueueDeclareOptions},
    types::FieldTable,
};
use sep_bot::tokens;
use serde_json::{Value, json};
use std::{collections::HashSet, time::Duration};
use uuid::Uuid;

fn fixture_url(name: &str) -> Result<url::Url> {
    let url = url::Url::parse(&std::env::var(name)?)?;
    ensure!(
        matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
        "Use a local fixture for {name}"
    );
    Ok(url)
}

#[tokio::test]
async fn send_message_forwards_mentions_and_matches_concurrent_replies() -> Result<()> {
    let amqp = fixture_url("SEP_BOT_TEST_AMQP_URL")?;
    let base = fixture_url("SEP_BOT_RUST_TEST_URL")?;
    let db_url = fixture_url("SEP_BOT_RUST_TEST_DB")?;
    ensure!(db_url.path() == "/sep_bot_test");
    let conn = Connection::connect(amqp.as_str(), ConnectionProperties::default()).await?;
    let channel = conn.create_channel().await?;
    let queue = channel
        .queue_declare(
            "",
            QueueDeclareOptions {
                exclusive: true,
                ..Default::default()
            },
            FieldTable::default(),
        )
        .await?;
    channel
        .queue_bind(
            queue.name().as_str(),
            "bot.commands",
            "bot.send_message",
            Default::default(),
            FieldTable::default(),
        )
        .await?;
    let mut commands = channel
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

    let db = sqlx::PgPool::connect(db_url.as_str()).await?;
    let sender = Uuid::new_v4();
    let token = Uuid::new_v4().simple().to_string();
    let bot: i32 = sqlx::query_scalar("INSERT INTO bots(chat_user_id,owner_user_id,username,display_name,api_token,api_token_hash) VALUES($1,$2,$3,'RPC fixture',$3,$4) RETURNING id")
        .bind(sender).bind(Uuid::new_v4()).bind(&token).bind(tokens::hash(&token)).fetch_one(&db).await?;
    let topic = Uuid::new_v4();
    let mentions = json!(["abcdef01-2000-4000-9000-000000000001", Uuid::new_v4()]);
    let url = base.join(&format!("/api/bot{token}/sendMessage"))?;
    let client = reqwest::Client::new();

    let http = async {
        let invalid = client
            .post(url.clone())
            .json(&json!({"chat_id":topic,"text":"invalid","tagged_user_ids":null}))
            .send()
            .await?;
        ensure!(invalid.status() == reqwest::StatusCode::CREATED);
        let invalid: Value = invalid.json().await?;
        ensure!(
            invalid["ok"] == false
                && invalid["description"] == "tagged_user_ids must contain at most 100 user UUIDs"
        );
        let requests = ["tagged", "plain", "denied"].map(|text| {
            let mut body = json!({"chat_id":topic,"text":text});
            if text == "tagged" {
                body["tagged_user_ids"] = json!([
                    mentions[0].as_str().unwrap().to_uppercase(),
                    mentions[1],
                    mentions[0]
                ]);
            }
            let request = client.post(url.clone()).json(&body);
            async move {
                let response = request.send().await?;
                ensure!(response.status() == reqwest::StatusCode::CREATED);
                let body: Value = response.json().await?;
                if text == "denied" {
                    ensure!(body["ok"] == false && body["description"] == "fixture rejection");
                } else {
                    ensure!(
                        body["ok"] == true
                            && body["result"]["message_id"] == text
                            && body["result"]["text"] == text
                    );
                }
                Ok::<_, anyhow::Error>(())
            }
        });
        futures_util::future::try_join_all(requests).await
    };
    let chat = async {
        let mut replies = Vec::new();
        let mut ids = HashSet::new();
        for _ in 0..3 {
            let msg = commands.next().await.context("Command consumer closed")??;
            let payload: Value = serde_json::from_slice(&msg.data)?;
            ensure!(payload["topicId"] == json!(topic) && payload["senderUserId"] == json!(sender));
            if payload["text"] == "tagged" {
                ensure!(payload["taggedUserIds"] == mentions);
            } else {
                ensure!(payload.get("taggedUserIds").is_none());
            }
            let id = msg
                .properties
                .correlation_id()
                .clone()
                .context("Missing correlation_id")?;
            ensure!(ids.insert(id.to_string()));
            let reply_to = msg
                .properties
                .reply_to()
                .clone()
                .context("Missing reply_to")?;
            let reply = if payload["text"] == "denied" {
                json!({"ok":false,"error":"fixture rejection"})
            } else {
                json!({"ok":true,"result":{"id":payload["text"],"text":payload["text"],"topicId":topic,"senderUserId":sender}})
            };
            replies.push((reply_to, id, reply));
        }
        ensure!(
            replies.iter().all(|(queue, _, _)| queue == &replies[0].0),
            "Each gateway connection should use one reply queue"
        );
        for (queue, id, reply) in replies.into_iter().rev() {
            channel
                .basic_publish(
                    "",
                    queue.as_str(),
                    Default::default(),
                    &serde_json::to_vec(&reply)?,
                    BasicProperties::default().with_correlation_id(id),
                )
                .await?
                .await?;
        }
        Ok::<_, anyhow::Error>(())
    };

    let outcome = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::try_join!(http, chat)
    })
    .await;
    sqlx::query("DELETE FROM bots WHERE id=$1")
        .bind(bot)
        .execute(&db)
        .await?;
    conn.close(200, "Fixture complete").await?;
    outcome??;
    Ok(())
}
