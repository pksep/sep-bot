use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;

const OWNER: &str = "10000000-0000-4000-8000-000000000001";

fn fixture() -> (reqwest::Client, String) {
    let raw = std::env::var("SEP_BOT_RUST_TEST_URL")
        .expect("Set SEP_BOT_RUST_TEST_URL to the isolated fixture gateway");
    let url = reqwest::Url::parse(&raw).unwrap();
    assert!(matches!(
        url.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    (
        reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap(),
        raw.trim_end_matches('/').to_owned(),
    )
}
#[tokio::test]
async fn application_starts() {
    let (c, url) = fixture();
    let r = c.get(format!("{url}/api/health")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["service"], "sep-bot");
    assert_eq!(body["status"], "ok");
}
#[tokio::test]
async fn management_requires_guard() {
    let (c, url) = fixture();
    let r = c.get(format!("{url}/api/bots")).send().await.unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn owner_must_have_access_token() {
    let (c, url) = fixture();
    let r = c
        .get(format!("{url}/api/bots"))
        .header("x-owner-id", OWNER)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
}
#[tokio::test]
async fn owner_comes_from_access_token() {
    let (c, url) = fixture();
    let secret = std::env::var("SEP_BOT_TEST_JWT_SECRET").expect("Set the isolated fixture secret");
    let db_url =
        std::env::var("SEP_BOT_RUST_TEST_DB").expect("Set the isolated Rust PostgreSQL URL");
    let url_parts = reqwest::Url::parse(&db_url).unwrap();
    assert!(matches!(
        url_parts.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    assert!(url_parts.path().contains("sep_bot") && url_parts.path() != "/sep_bot");
    let db = sqlx::PgPool::connect(&db_url).await.unwrap();
    let owner = uuid::Uuid::new_v4();
    let foreign = uuid::Uuid::new_v4();
    let mut ids = Vec::new();
    for id in [owner, foreign] {
        let user = uuid::Uuid::new_v4();
        let tag = user.simple().to_string();
        let bot: i32 = sqlx::query_scalar(
            "INSERT INTO bots(chat_user_id,owner_user_id,username,display_name,api_token,api_token_hash) VALUES ($1,$2,$3,'test',$3,$4) RETURNING id"
        ).bind(user).bind(id).bind(&tag).bind(sep_bot::tokens::hash(&tag)).fetch_one(&db).await.unwrap();
        ids.push(bot);
    }
    let payload = json!({"id":owner,"type":"access","iss":"chat-server","aud":"sep-bot"});
    let token = encode(
        &Header::default(),
        &payload,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap();
    let r = c
        .get(format!("{url}/api/bots"))
        .bearer_auth(token)
        .header("x-owner-id", foreign.to_string())
        .send()
        .await
        .unwrap();
    let status = r.status();
    let result: Value = r.json().await.unwrap();
    sqlx::query("DELETE FROM bots WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&db)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::OK);
    let visible = result["result"].as_array().unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["id"], ids[0]);
}

#[tokio::test]
async fn serves_documentation_dashboard_and_bot_tester() {
    let (client, base) = fixture();
    let scripts = regex::Regex::new(r#"src="(static/js/[^"]+)""#).unwrap();
    for (path, marker) in [
        ("/api/docs", "swagger-ui"),
        ("/api/docs-json", "openapi"),
        ("/api/docs-yaml", "openapi"),
        ("/api/docs/swagger-ui.css", ".swagger-ui"),
        ("/api/docs/swagger-ui-bundle.js", "SwaggerUIBundle"),
        ("/api/queues", "Bull Dashboard"),
        ("/api/queues/api/queues", r#"{"queues":[]}"#),
        ("/api/queues/api/redis/stats", "{}"),
        ("/bot-tester.html", "pksep-bot-api.mjs"),
        ("/vendor/pksep-bot-api.mjs", "getUpdates"),
    ] {
        let response = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{path}");
        let body = response.text().await.unwrap();
        assert!(body.contains(marker), "{path} lacks {marker}");
        if path == "/api/queues" {
            assert!(scripts.is_match(&body));
            for script in scripts.captures_iter(&body) {
                let bundle = client
                    .get(format!("{base}/api/queues/{}", &script[1]))
                    .send()
                    .await
                    .unwrap();
                assert_eq!(bundle.status(), StatusCode::OK, "{}", &script[1]);
                assert!(!bundle.bytes().await.unwrap().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn uploaded_object_retains_its_bytes_type_and_hash() {
    let (client, base) = fixture();
    let bucket = reqwest::Url::parse(&std::env::var("SEP_BOT_TEST_BUCKET_URL").unwrap()).unwrap();
    assert!(matches!(
        bucket.host_str(),
        Some("127.0.0.1" | "localhost" | "[::1]")
    ));
    let bytes = [0_u8, 219, 255, 1, 11, 0];
    let mut body = b"--fixture\r\nContent-Disposition: form-data; name=\"document\"; filename=\"sample.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
    body.extend(bytes);
    body.extend(b"\r\n--fixture--\r\n");
    let upload = client
        .post(format!("{base}/api/s3/upload"))
        .header("content-type", "multipart/form-data; boundary=fixture")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(upload.status(), StatusCode::CREATED);
    let result: Value = upload.json().await.unwrap();
    let id = result["id"].as_str().unwrap();
    uuid::Uuid::parse_str(id.strip_suffix(".bin").unwrap()).unwrap();
    let object = client.get(bucket.join(id).unwrap()).send().await.unwrap();
    assert_eq!(object.status(), StatusCode::OK);
    assert_eq!(object.headers()["content-type"], "application/octet-stream");
    assert_eq!(
        object.headers()["x-amz-meta-hash"],
        hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes))
    );
    assert_eq!(object.bytes().await.unwrap().as_ref(), bytes.as_slice());
}

#[tokio::test]
async fn setting_commands_only_writes_a_changed_normalized_list() -> anyhow::Result<()> {
    let (client, base) = fixture();
    let raw = std::env::var("SEP_BOT_RUST_TEST_DB")?;
    let url = reqwest::Url::parse(&raw)?;
    anyhow::ensure!(
        matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
            && url.path() == "/sep_bot_test"
    );
    let db = sqlx::PgPool::connect(&raw).await?;
    let user = uuid::Uuid::new_v4();
    let token = user.simple().to_string();
    let bot: i32 = sqlx::query_scalar(
        "INSERT INTO bots(chat_user_id,owner_user_id,username,display_name,api_token,api_token_hash) VALUES ($1,$1,$2,'commands',$2,$3) RETURNING id"
    ).bind(user).bind(&token).bind(sep_bot::tokens::hash(&token)).fetch_one(&db).await?;
    let api = format!("{base}/api/bot{token}");
    let set = |commands: Value| {
        let request = client
            .post(format!("{api}/setMyCommands"))
            .json(&json!({"commands":commands}));
        async move {
            let response = request.send().await?;
            anyhow::ensure!(response.status() == StatusCode::CREATED);
            anyhow::ensure!(response.json::<Value>().await? == json!({"ok":true,"result":true}));
            Ok::<_, anyhow::Error>(())
        }
    };
    let state = || {
        sqlx::query_as::<_, (String, Value)>("SELECT xmin::text,commands FROM bots WHERE id=$1")
            .bind(bot)
            .fetch_one(&db)
    };

    let canonical = json!([{"command":"/help","description":"Help"}]);
    set(json!([{"command":"help","description":" Help "}])).await?;
    let saved = state().await?;
    assert_eq!(saved.1, canonical);
    set(canonical).await?;
    assert_eq!(state().await?, saved);

    // Another writer clears the list after our request reads the previous version.
    let mut writer = db.begin().await?;
    let (writer_pid, version): (i32, String) = sqlx::query_as(
        r#"UPDATE bots SET commands='[]',"updatedAt"=now() WHERE id=$1 RETURNING pg_backend_pid(),xmin::text"#
    ).bind(bot).fetch_one(&mut *writer).await?;
    let finish_writer = async {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let blocked: bool = sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1=ANY(pg_blocking_pids(pid)))")
                    .bind(writer_pid).fetch_one(&db).await?;
                if blocked { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Ok::<_, sqlx::Error>(())
        }).await??;
        writer.commit().await?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(set(json!([])), finish_writer)?;
    assert_eq!(state().await?, (version, json!([])));
    let read = client
        .post(format!("{api}/getMyCommands"))
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(read, json!({"ok":true,"result":[]}));
    sqlx::query("DELETE FROM bots WHERE id=$1")
        .bind(bot)
        .execute(&db)
        .await?;
    Ok(())
}
