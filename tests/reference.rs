use anyhow::{Result, anyhow};
use axum::http::{HeaderMap, HeaderValue};
use jsonwebtoken::{EncodingKey, Header, encode};
use sep_bot::{Error, api, auth::Jwt, broker, logs, webhook};
use serde_json::{Value, json};
use std::{
    net::{IpAddr, SocketAddr},
    time::Duration,
};

const OWNER: &str = "10000000-0000-4000-8000-000000000001";
const OTHER: &str = "20000000-0000-4000-8000-000000000002";
const KEY: &str = "chat-252-test-secret";
fn jwt() -> Jwt {
    Jwt::new(KEY, "chat-server".into(), "sep-bot".into()).unwrap()
}
fn claims() -> Value {
    json!({"id":OWNER,"type":"access","iss":"chat-server","aud":"sep-bot"})
}
fn headers(body: Option<Value>) -> HeaderMap {
    let mut h = HeaderMap::new();
    h.insert("x-owner-id", HeaderValue::from_static(OTHER));
    if let Some(payload) = body {
        let token = encode(
            &Header::default(),
            &payload,
            &EncodingKey::from_secret(KEY.as_bytes()),
        )
        .unwrap();
        h.insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
    }
    h
}
#[test]
fn jwt_missing_secret() {
    assert_eq!(
        Jwt::new("", "chat-server".into(), "sep-bot".into())
            .err()
            .unwrap()
            .to_string(),
        "JWT_SECRET is not defined in environment variables"
    );
}
#[test]
fn jwt_settings() {
    let config = jwt();
    assert_eq!(config.issuer(), "chat-server");
    assert_eq!(config.audience(), "sep-bot");
    let token = config.sign(json!({"id":OWNER,"type":"access"})).unwrap();
    let signed = config.verify(&token, true).unwrap();
    assert_eq!(signed["iss"], "chat-server");
    assert_eq!(signed["aud"], "sep-bot");
    assert_eq!(
        signed["exp"].as_i64().unwrap() - signed["iat"].as_i64().unwrap(),
        86_400
    );
}
#[test]
fn access_valid() {
    assert_eq!(
        jwt().owner(&headers(Some(claims()))).unwrap().to_string(),
        OWNER
    );
}
#[test]
fn access_missing() {
    assert!(jwt().owner(&headers(None)).is_err());
}
macro_rules! invalid_claim {
    ($test:ident,$field:literal,$value:literal) => {
        #[test]
        fn $test() {
            let mut payload = claims();
            payload[$field] = json!($value);
            assert!(jwt().owner(&headers(Some(payload))).is_err());
        }
    };
}
invalid_claim!(access_issuer, "iss", "foreign-service");
invalid_claim!(access_audience, "aud", "foreign-api");
invalid_claim!(access_refresh, "type", "refresh");
invalid_claim!(access_user_id, "id", "not-a-uuid");

macro_rules! address {
    ($test:ident,$address:literal,$blocked:literal) => {
        #[test]
        fn $test() {
            let ip: IpAddr = $address.parse().unwrap();
            assert_eq!(webhook::blocked(ip), $blocked);
        }
    };
}
address!(block_unspecified, "0.0.0.0", true);
address!(block_ten, "10.0.0.1", true);
address!(block_cgn, "100.64.0.1", true);
address!(block_loopback, "127.0.0.1", true);
address!(block_link, "169.254.169.254", true);
address!(block_sixteen, "172.16.0.1", true);
address!(block_home, "192.168.1.1", true);
address!(block_ipv6_loop, "::1", true);
address!(block_ipv6_unique, "fc00::1", true);
address!(block_ipv6_link, "fe80::1", true);
address!(block_ipv6_site, "fec0::1", true);
address!(block_mapped, "::ffff:127.0.0.1", true);
address!(public_dns, "8.8.8.8", false);
address!(public_web, "93.184.216.34", false);
address!(public_v6, "2001:4860:4860::8888", false);
#[test]
fn https_and_credentials() {
    assert!(
        webhook::checked_url("http://example.com")
            .unwrap_err()
            .to_string()
            .contains("Only HTTPS")
    );
    assert!(
        webhook::checked_url("https://user:pass@example.com")
            .unwrap_err()
            .to_string()
            .contains("Credentials")
    );
}
#[test]
fn mixed_dns() {
    let addresses = [
        "93.184.216.34:443".parse().unwrap(),
        "127.0.0.1:443".parse().unwrap(),
    ];
    assert!(
        webhook::select_public(&addresses)
            .unwrap_err()
            .to_string()
            .contains("blocked network address")
    );
}
#[test]
fn pinned_dns() {
    let addr: SocketAddr = "93.184.216.34:443".parse().unwrap();
    assert_eq!(webhook::select_public(&[addr]).unwrap(), addr);
}
#[test]
fn redirect() {
    assert!(
        webhook::check_response(302, 0, 1024)
            .unwrap_err()
            .to_string()
            .contains("redirects are not allowed")
    );
}
#[test]
fn response_size() {
    assert!(
        webhook::check_response(200, 5, 4)
            .unwrap_err()
            .to_string()
            .contains("response is too large")
    );
}
#[tokio::test]
async fn request_deadline() {
    let result = webhook::within_deadline(
        Duration::from_millis(5),
        std::future::pending::<Result<()>>(),
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("request timed out")
    );
}

#[test]
fn webhook_dto_protocol() {
    assert!(api::validate_webhook(&json!({"url":"http://127.0.0.1/webhook"})).is_err());
}
#[test]
fn webhook_dto_options() {
    assert!(
        api::validate_webhook(&json!({"url":"https://bot.example/webhook","secret":""})).is_err()
    );
    assert!(
        api::validate_webhook(
            &json!({"url":"https://bot.example/webhook","allowed_updates":"message"})
        )
        .is_err()
    );
}
#[tokio::test]
async fn webhook_validate_then_save() -> Result<()> {
    let saved = std::cell::Cell::new(false);
    let checked = std::cell::Cell::new(false);
    api::register_webhook(7,&json!({"url":"https://bot.example/webhook","secret":"secret","allowed_updates":["message"]}),|url|{assert_eq!(url,"https://bot.example/webhook");checked.set(true);async{Ok(())}},|id,hook|{assert!(checked.get());assert_eq!(id,7);assert_eq!(hook,json!({"url":"https://bot.example/webhook","secret":"secret","allowedUpdates":["message"]}));saved.set(true);async{Ok(())}}).await?;
    assert!(saved.get());
    Ok(())
}
#[tokio::test]
async fn webhook_invalid_dns_no_write() {
    let result = api::register_webhook(
        7,
        &json!({"url":"https://private.example/webhook"}),
        |_| async { Err(anyhow!("URL resolves to a blocked network address")) },
        |_, _| async { panic!("Unexpected database write") },
    )
    .await;
    assert!(result.is_err());
}
#[tokio::test]
async fn delivery_validated_every_time() -> Result<()> {
    let count = std::cell::Cell::new(0);
    for _ in 0..2 {
        let status = webhook::deliver_with(
            "https://bot.example/webhook",
            Some("secret"),
            &json!({"update_id":42}),
            |url, secret, body, timeout, max| {
                assert_eq!(url, "https://bot.example/webhook");
                assert_eq!(secret.as_deref(), Some("secret"));
                assert_eq!(
                    serde_json::from_slice::<Value>(&body).unwrap(),
                    json!({"update_id":42})
                );
                assert_eq!(timeout, Duration::from_secs(10));
                assert_eq!(max, 64 * 1024);
                count.set(count.get() + 1);
                async { Ok(204) }
            },
        )
        .await?;
        assert_eq!(status, 204);
    }
    assert_eq!(count.get(), 2);
    Ok(())
}
#[tokio::test]
async fn delivery_status() {
    let e = webhook::deliver_with(
        "https://bot.example/webhook",
        Some("secret"),
        &json!({"update_id":42}),
        |_, _, _, _, _| async { Ok(302) },
    )
    .await
    .unwrap_err();
    assert_eq!(e.to_string(), "Webhook returned HTTP 302");
}
#[tokio::test]
async fn delivery_body_limit() {
    let e = webhook::deliver_with(
        "https://bot.example/webhook",
        None,
        &json!({"data":"x".repeat(1024*1024)}),
        |_, _, _, _, _| async { panic!("Unexpected HTTP request") },
    )
    .await
    .unwrap_err();
    assert_eq!(e.to_string(), "Webhook payload is too large");
}

fn topic(key: &str) {
    let (routing, payload, timeout) = broker::topic_request(key, "topic-1", "bot-user-1");
    assert_eq!(routing, key);
    assert_eq!(
        payload,
        json!({"topicId":"topic-1","requesterUserId":"bot-user-1"})
    );
    assert_eq!(timeout, Duration::from_secs(10));
}
#[test]
fn topic_info_actor() {
    topic("bot.get_topic_info");
}
#[test]
fn topic_members_actor() {
    topic("bot.get_topic_members");
}
#[test]
fn denied_topic() {
    assert_eq!(
        broker::chat_result(&json!({"ok":false,"error":"Нет доступа к топику"}))
            .unwrap_err()
            .to_string(),
        "Нет доступа к топику"
    );
}

const RAW: &str = "/api/bot42:fake-secret/getMe";
const SAFE: &str = "/api/bot[REDACTED]/getMe";
#[test]
fn relative_absolute() {
    for s in [
        format!("{RAW}?verbose=true"),
        format!("request failed: https://bot.test{RAW}?verbose=true"),
    ] {
        assert_eq!(logs::redact_url(&s), s.replace(RAW, SAFE));
    }
}
#[test]
fn encoded_token() {
    assert_eq!(logs::redact_url("/api/bot42%3Afake-secret/getMe"), SAFE);
}
#[test]
fn management_url() {
    assert_eq!(logs::redact_url("/api/bots/42"), "/api/bots/42");
}
#[test]
fn nested_immutable() {
    let value = json!({"request":{"url":RAW},"attempts":[format!("POST {RAW}")]});
    assert_eq!(
        logs::redact(&value),
        json!({"request":{"url":SAFE},"attempts":[format!("POST {SAFE}")]})
    );
    assert_eq!(value["request"]["url"], RAW);
}
#[test]
fn error_stack() {
    let err = json!({"message":format!("Request failed: {RAW}"),"stack":format!("Error: Request failed: {RAW}")});
    let clean = logs::redact(&err);
    assert_eq!(clean["message"], format!("Request failed: {SAFE}"));
    assert_eq!(clean["stack"], format!("Error: Request failed: {SAFE}"));
    assert!(err.to_string().contains("42:fake-secret"));
}
#[test]
fn automatic_logs() {
    let req = logs::redact(&json!({"id":"req-1","method":"GET","url":RAW}));
    let err = logs::redact(&json!({"message":format!("Request failed: {RAW}")}));
    assert_eq!(req["url"], SAFE);
    assert_eq!(err["message"], format!("Request failed: {SAFE}"));
    assert!(!json!([req, err]).to_string().contains("42:fake-secret"));
}
#[test]
fn log_strings() {
    let r = logs::record(
        "info",
        &format!("HTTP GET {RAW}"),
        json!(format!("GET {RAW}")),
    );
    assert_eq!(r["msg"], format!("GET {SAFE}"));
    assert_eq!(r["context"], format!("HTTP GET {SAFE}"));
}
#[test]
fn log_object() {
    let r = logs::record("warn", "Proxy", json!({"request":{"url":RAW}}));
    assert_eq!(r["msg"], json!({"request":{"url":SAFE}}).to_string());
    assert_eq!(r["context"], "Proxy");
}
#[test]
fn log_error() {
    let r = logs::record(
        "error",
        &format!("HTTP GET {RAW}"),
        json!({"message":format!("Request failed: {RAW}"),"stack":RAW}),
    );
    assert_eq!(r["msg"], format!("Request failed: {SAFE}"));
    assert_eq!(r["err"]["message"], r["msg"]);
    assert_eq!(r["context"], format!("HTTP GET {SAFE}"));
    assert!(!r.to_string().contains("42:fake-secret"));
}
#[test]
fn log_structured_failure() {
    let r = logs::record("error", "APM", json!({"requestUrl":RAW}));
    assert_eq!(r["error"], json!({"requestUrl":SAFE}));
    assert_eq!(r["msg"], r["error"].to_string());
}

fn exception(err: Error, path: &str, code: u16, message: Value, reason: &str) {
    let (record, body) = err.report("GET", path, "sample-req-123");
    assert_eq!(record["msg"], reason);
    assert_eq!(
        record["context"],
        format!("HTTP GET {} reqId=sample-req-123", logs::redact_url(path))
    );
    assert_eq!(
        body,
        json!({"statusCode":code,"message":message,"reqId":"sample-req-123"})
    );
}
#[test]
fn http_exception() {
    exception(
        Error::new(400, json!({"message":"Bad request"})),
        "/api/test-endpoint",
        400,
        json!({"message":"Bad request"}),
        "Bad request",
    );
}
#[test]
fn generic_exception() {
    exception(
        Error::failure(Some("Something went wrong".into())),
        "/api/test-endpoint",
        500,
        json!("Internal server error"),
        "Something went wrong",
    );
}
#[test]
fn unknown_exception() {
    exception(
        Error::failure(None),
        "/api/test-endpoint",
        500,
        json!("Internal server error"),
        "Unknown error",
    );
}
#[test]
fn exception_context() {
    exception(
        Error::failure(Some("Invalid request".into())),
        &format!("{RAW}?verbose=true"),
        500,
        json!("Internal server error"),
        "Invalid request",
    );
}
