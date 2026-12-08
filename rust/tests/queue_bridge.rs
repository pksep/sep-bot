use anyhow::{Context, Result, ensure};
use sep_bot::queue;
use serde_json::json;
use std::{path::Path, process::Command, time::Duration};

fn legacy(action: &str, id: &str, url: &str) -> Result<()> {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/queue-client.cjs");
    let result = Command::new("node")
        .arg(script)
        .args([action, id, url])
        .status()?;
    ensure!(result.success(), "BullMQ fixture failed during {action}");
    Ok(())
}

#[tokio::test]
async fn old_and_new_workers_share_jobs_and_retries() -> Result<()> {
    let url = std::env::var("SEP_BOT_QUEUE_TEST_URL")
        .context("Set SEP_BOT_QUEUE_TEST_URL to a separate, empty Redis database")?;
    let parsed = url::Url::parse(&url)?;
    ensure!(
        matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
            && parsed.path() != "/"
            && parsed.path() != "/0",
        "Use an isolated local database"
    );
    let mut db = redis::Client::open(url.as_str())?
        .get_multiplexed_async_connection()
        .await?;
    let id = chrono::Utc::now().timestamp_micros();
    let job = json!({"updateId":id.to_string(),"botId":7,"payload":{"update_id":id.to_string()},"webhookUrl":"http://fixture.invalid","attempt":1});
    queue::enqueue(&mut db, id, job.clone()).await?;
    queue::enqueue(&mut db, id, job).await?;
    legacy("consume", &id.to_string(), &url)?;
    legacy("produce", &id.to_string(), &url)?;
    let key = format!("bull:webhook-delivery:legacy-{id}");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        queue::process_one(&mut db).await?;
        let completed: Option<i64> = redis::cmd("HGET")
            .arg(&key)
            .arg("finishedOn")
            .query_async(&mut db)
            .await?;
        if completed.is_some() {
            break;
        }
        ensure!(
            tokio::time::Instant::now() < deadline,
            "Rust did not finish the job"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    legacy("verify", &id.to_string(), &url)
}
