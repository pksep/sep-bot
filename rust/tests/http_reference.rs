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
