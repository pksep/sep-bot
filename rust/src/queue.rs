use anyhow::{Context, Result, ensure};
use chrono::Utc;
use redis::{Script, Value as Reply, aio::MultiplexedConnection};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};

const PREFIX: &str = "bull:webhook-delivery:";
const ADD: &str = include_str!("../vendor/bullmq/addStandardJob.lua");
const TAKE: &str = include_str!("../vendor/bullmq/moveToActive.lua");
const RETRY: &str = include_str!("../vendor/bullmq/moveToDelayed.lua");
const FINISH: &str = include_str!("../vendor/bullmq/moveToFinished.lua");
const STALLED: &str = include_str!("../vendor/bullmq/moveStalledJobsToWait.lua");
const ACTIVE_KEYS: &[&str] = &[
    "wait",
    "active",
    "prioritized",
    "events",
    "stalled",
    "limiter",
    "delayed",
    "paused",
    "meta",
    "pc",
];

async fn script(
    conn: &mut MultiplexedConnection,
    src: &str,
    keys: &[&str],
    args: Vec<Vec<u8>>,
) -> Result<Reply> {
    let script = Script::new(src);
    let mut call = script.prepare_invoke();
    for key in keys {
        call.key(format!("{PREFIX}{key}"));
    }
    for arg in args {
        call.arg(arg);
    }
    let reply = call.invoke_async(conn).await?;
    if let Reply::Int(code) = reply {
        ensure!(code >= 0, "Queue operation failed ({code})");
    }
    Ok(reply)
}
fn bytes(value: impl ToString) -> Vec<u8> {
    value.to_string().into_bytes()
}
fn pack(value: Value) -> Result<Vec<u8>> {
    Ok(rmp_serde::to_vec_named(&value)?)
}

pub async fn enqueue(conn: &mut MultiplexedConnection, id: i64, payload: Value) -> Result<()> {
    script(conn,ADD,&["wait","paused","meta","id","completed","delayed","active","events","marker"],vec![
        pack(json!([PREFIX,format!("update-{id}"),"deliver",Utc::now().timestamp_millis(),null,null,null,null,null]))?,
        serde_json::to_vec(&payload)?,pack(json!({"attempts":3,"backoff":{"type":"exponential","delay":5000},"removeOnComplete":100,"removeOnFail":1000}))?
    ]).await?;
    Ok(())
}
pub async fn recover(conn: &mut MultiplexedConnection) -> Result<()> {
    script(
        conn,
        STALLED,
        &[
            "stalled",
            "wait",
            "active",
            "stalled-check",
            "meta",
            "paused",
            "marker",
            "events",
        ],
        vec![
            bytes(1),
            bytes(PREFIX),
            bytes(Utc::now().timestamp_millis()),
            bytes(30000),
        ],
    )
    .await?;
    Ok(())
}

pub async fn process_one(conn: &mut MultiplexedConnection) -> Result<bool> {
    let token = uuid::Uuid::new_v4().to_string();
    let mut keys = ACTIVE_KEYS.to_vec();
    keys.push("marker");
    let answer = script(
        conn,
        TAKE,
        &keys,
        vec![
            bytes(PREFIX),
            bytes(Utc::now().timestamp_millis()),
            pack(json!({"token":token,"lockDuration":30000}))?,
        ],
    )
    .await?;
    let Reply::Array(parts) = answer else {
        anyhow::bail!("Unexpected queue reply")
    };
    let Some(Reply::BulkString(id)) = parts.get(1) else {
        return Ok(false);
    };
    let id = std::str::from_utf8(id)?;
    let fields: HashMap<String, String> =
        redis::from_redis_value(parts.first().context("Missing job data")?.clone())?;
    let attempts = fields
        .get("atm")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);
    let options: Value =
        serde_json::from_str(fields.get("opts").map(String::as_str).unwrap_or("{}"))?;
    let limit = options["attempts"].as_u64().unwrap_or(1);
    let result = async {
        if let Some(failure) = fields.get("defa") {
            anyhow::bail!("{failure}");
        }
        let data: Value = serde_json::from_str(fields.get("data").context("Missing webhook job")?)?;
        let status = crate::webhook::deliver(
            data["webhookUrl"].as_str().context("Missing webhook URL")?,
            data["webhookSecret"].as_str(),
            &data["payload"],
        )
        .await?;
        crate::logs::event(
            "info",
            "WebhookProcessor",
            json!(format!(
                "Webhook delivered: bot={} update={} status={status}",
                data["botId"], data["updateId"]
            )),
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    let err = result
        .err()
        .map(|e| crate::logs::redact_url(&e.to_string()));
    let now = Utc::now().timestamp_millis();
    if let Some(reason) = err
        .as_ref()
        .filter(|_| u64::from(attempts) + 1 < limit && !fields.contains_key("defa"))
    {
        let delay = options["backoff"]["delay"]
            .as_u64()
            .unwrap_or(5000)
            .saturating_mul(1u64 << attempts.min(20));
        script(
            conn,
            RETRY,
            &[
                "marker",
                "active",
                "prioritized",
                "delayed",
                id,
                "events",
                "meta",
                "stalled",
            ],
            vec![
                bytes(PREFIX),
                bytes(now),
                bytes(id),
                bytes(token),
                bytes(delay),
                bytes(0),
                pack(json!(["failedReason", reason]))?,
            ],
        )
        .await?;
    } else {
        let (target, prop, value, keep) = match err {
            Some(reason) => (
                "failed",
                "failedReason",
                reason,
                options["removeOnFail"].as_u64().unwrap_or(1000),
            ),
            None => (
                "completed",
                "returnvalue",
                "null".into(),
                options["removeOnComplete"].as_u64().unwrap_or(100),
            ),
        };
        let metrics = format!("metrics:{target}");
        let mut keys = ACTIVE_KEYS.to_vec();
        keys.extend([target, id, &metrics, "marker"]);
        script(conn,FINISH,&keys,vec![bytes(id),bytes(now),bytes(prop),bytes(value),bytes(target),bytes(0),bytes(PREFIX),pack(json!({"token":token,"keepJobs":{"count":keep},"attempts":limit,"maxMetricsSize":"","lockDuration":30000}))?]).await?;
    }
    Ok(true)
}

pub async fn worker(client: redis::Client, mut stop: tokio::sync::watch::Receiver<bool>) {
    while !*stop.borrow() {
        let serving = async {
            let mut conn = client.get_multiplexed_async_connection().await?;
            let mut next_recovery = tokio::time::Instant::now();
            while !*stop.borrow() {
                if tokio::time::Instant::now() >= next_recovery {
                    recover(&mut conn).await?;
                    next_recovery = tokio::time::Instant::now() + Duration::from_secs(30);
                }
                if !process_one(&mut conn).await? {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_millis(250)) => {},
                        _ = stop.changed() => break,
                    }
                }
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = serving {
            crate::logs::event("error", "WebhookProcessor", json!(error.to_string()));
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
                _ = stop.changed() => return,
            }
        }
    }
}
