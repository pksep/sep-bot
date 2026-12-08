use anyhow::{Context, Result, ensure};
use redis::AsyncCommands;
use sep_bot::queue;
use serde_json::{Value, json};
use std::time::Duration;

#[tokio::test]
async fn duplicate_delivery_is_queued_once_and_retried_three_times() -> Result<()> {
    let url = std::env::var("SEP_BOT_QUEUE_TEST_URL")
        .context("Set SEP_BOT_QUEUE_TEST_URL to an isolated Redis database")?;
    let parsed = url::Url::parse(&url)?;
    ensure!(
        matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            && parsed.path().trim_start_matches('/').parse::<u32>()? > 0,
        "Use a separate local Redis database"
    );
    let mut db = redis::Client::open(url)?
        .get_multiplexed_async_connection()
        .await?;
    let id = chrono::Utc::now().timestamp_micros();
    let job_id = format!("update-{id}");
    let prefix = "bull:webhook-delivery";
    let key = format!("{prefix}:{job_id}");
    let job = json!({"updateId":id.to_string(),"botId":7,"payload":{"update_id":id.to_string()},
                     "webhookUrl":"http://fixture.invalid","attempt":1});
    queue::enqueue(&mut db, id, job.clone()).await?;
    queue::enqueue(&mut db, id, job.clone()).await?;
    let waiting: Vec<String> = db.lrange(format!("{prefix}:wait"), 0, -1).await?;
    assert_eq!(waiting.iter().filter(|value| **value == job_id).count(), 1);
    let (name, data, opts): (String, String, String) = redis::cmd("HMGET")
        .arg(&key)
        .arg("name")
        .arg("data")
        .arg("opts")
        .query_async(&mut db)
        .await?;
    assert_eq!(name, "deliver");
    assert_eq!(serde_json::from_str::<Value>(&data)?, job);
    let options: Value = serde_json::from_str(&opts)?;
    assert_eq!(options["attempts"], 3);
    assert_eq!(
        options["backoff"],
        json!({"delay":5000,"type":"exponential"})
    );

    let deadline = tokio::time::Instant::now() + Duration::from_secs(45);
    loop {
        queue::process_one(&mut db).await?;
        let failed: Option<f64> = db.zscore(format!("{prefix}:failed"), &job_id).await?;
        if failed.is_some() {
            break;
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "delivery never finished"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let (attempts, reason): (u32, String) = redis::cmd("HMGET")
        .arg(&key)
        .arg("atm")
        .arg("failedReason")
        .query_async(&mut db)
        .await?;
    assert_eq!(attempts, 3);
    assert!(reason.contains("HTTPS"));
    Ok(())
}
