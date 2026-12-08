use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

static BOT_PATH: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(/bot)[^/?#\s]+?(?::|%3a)[^/?#\s]+").expect("valid bot path pattern")
});

pub fn redact_url(value: &str) -> String {
    BOT_PATH.replace_all(value, "${1}[REDACTED]").into_owned()
}

pub fn redact(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(redact_url(s)),
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        Value::Object(o) => Value::Object(o.iter().map(|(k, v)| (k.clone(), redact(v))).collect()),
        other => other.clone(),
    }
}

pub fn event(level: &str, context: &str, message: Value) {
    eprintln!("{}", record(level, context, message));
}

pub fn record(level: &str, context: &str, msg: Value) -> Value {
    let safe = redact(&msg);
    let detail = safe
        .get("message")
        .and_then(Value::as_str)
        .filter(|_| safe.get("stack").is_some());
    let text = detail
        .or_else(|| safe.as_str())
        .map(str::to_owned)
        .unwrap_or_else(|| safe.to_string());
    let mut out = json!({"level":level,"context":redact_url(context),"msg":text});
    if level == "error" {
        let key = if detail.is_some() { "err" } else { "error" };
        out[key] = safe;
    }
    out
}

pub fn request(method: &str, uri: &str, id: &str, status: u16, elapsed: std::time::Duration) {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        matches!(
            std::env::var("PINO_LOG_LEVEL").as_deref(),
            Ok("info" | "debug" | "trace")
        )
    });
    if !*ENABLED
        || ["/api/health", "/health", "/metrics", "/favicon.ico"]
            .iter()
            .any(|path| uri.starts_with(path))
    {
        return;
    }
    let record = json!({
        "time": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "level": "info", "context": "HTTP", "msg": "request completed",
        "req": {"id": id, "method": method, "url": redact_url(uri)},
        "res": {"statusCode": status}, "responseTime": elapsed.as_millis()
    });
    eprintln!("{record}");
}
