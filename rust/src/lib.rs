pub mod api;
pub mod auth;
pub mod broker;
pub mod events;
pub mod logs;
pub mod management;
pub mod migrations;
pub mod queue;
pub mod storage;
pub mod store;
pub mod tokens;
mod ui;
pub mod webhook;

use axum::{
    Json, Router,
    body::Body,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tower_http::services::ServeDir;

#[derive(Clone)]
pub struct App {
    pub db: PgPool,
    pub jwt: auth::Jwt,
    pub encryption: [u8; 32],
    pub broker: broker::Broker,
    pub redis: redis::Client,
    pub bucket: Option<Arc<s3::Bucket>>,
    pub started: Instant,
    pub origins: Vec<String>,
    pub testing: bool,
}
tokio::task_local! {static REQUEST:(String,String,String);}

#[derive(Debug)]
pub struct Error {
    code: StatusCode,
    message: Value,
    cause: Option<String>,
}
impl Error {
    pub fn new(code: u16, message: Value) -> Self {
        Self {
            code: StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            message,
            cause: None,
        }
    }
    pub fn http(code: u16, msg: &str) -> Self {
        Self::new(
            code,
            json!({"statusCode":code,"message":msg,"error":StatusCode::from_u16(code).ok().and_then(|s|s.canonical_reason()).unwrap_or("Error")}),
        )
    }
    pub fn not_found() -> Self {
        Self::http(404, "Not Found")
    }
    pub fn internal() -> Self {
        Self::failure(None)
    }
    pub fn failure(cause: Option<String>) -> Self {
        let mut err = Self::new(500, json!("Internal server error"));
        err.cause = Some(cause.unwrap_or_else(|| "Unknown error".into()));
        err
    }
    pub fn report(&self, method: &str, path: &str, id: &str) -> (Value, Value) {
        let context = format!("HTTP {method} {path} reqId={id}");
        let log = self
            .cause
            .as_deref()
            .or_else(|| self.message["message"].as_str())
            .unwrap_or("HTTP exception");
        (
            logs::record("error", &context, json!(log)),
            json!({"statusCode":self.code.as_u16(),"message":self.message,"reqId":id}),
        )
    }
    pub fn validation(errors: Vec<String>) -> Self {
        Self::new(
            400,
            json!({"statusCode":400,"message":errors,"error":"Bad Request"}),
        )
    }
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        logs::event("error", "PostgreSQL", json!(e.to_string()));
        Self::internal()
    }
}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        logs::event("error", "sep-bot", json!(e.to_string()));
        Self::internal()
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        let (method, path, id) = REQUEST
            .try_with(Clone::clone)
            .unwrap_or_else(|_| ("HTTP".into(), "/".into(), "unknown".into()));
        let (log, body) = self.report(&method, &path, &id);
        eprintln!("{log}");
        (self.code, Json(body)).into_response()
    }
}

async fn boundary(State(app): State<App>, req: Request<Body>, next: Next) -> Response {
    let h = req.headers();
    let origin = h.get(header::ORIGIN).cloned();
    let supplied = origin
        .as_ref()
        .or(h.get(header::REFERER))
        .and_then(|x| x.to_str().ok());
    let permitted = app.origins.iter().any(|o| {
        o == "*"
            || supplied
                .and_then(|v| url::Url::parse(v).ok())
                .is_some_and(|u| u.origin().ascii_serialization() == *o)
    });
    let path = req.uri().path();
    let probe = path == "/api/health" || path.starts_with("/api/health/");
    if !app.testing && !probe && !permitted {
        return (StatusCode::FORBIDDEN, Json(json!({"message":"Forbidden"}))).into_response();
    }
    let id = h
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let mut response = if req.method() == axum::http::Method::OPTIONS && origin.is_some() {
        let mut r = StatusCode::NO_CONTENT.into_response();
        if let Some(v) = h.get("access-control-request-headers") {
            r.headers_mut()
                .insert(header::ACCESS_CONTROL_ALLOW_HEADERS, v.clone());
        }
        r.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            "GET,HEAD,PUT,PATCH,POST,DELETE".parse().unwrap(),
        );
        r
    } else {
        let ctx = (req.method().to_string(), req.uri().to_string(), id);
        let start = Instant::now();
        REQUEST
            .scope(ctx, async move {
                let response = next.run(req).await;
                REQUEST.with(|(method, uri, req_id)| {
                    logs::request(
                        method,
                        uri,
                        req_id,
                        response.status().as_u16(),
                        start.elapsed(),
                    );
                });
                response
            })
            .await
    };
    if let Some(origin) = origin.filter(|_| permitted) {
        response
            .headers_mut()
            .insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        response
            .headers_mut()
            .append(header::VARY, "Origin".parse().unwrap());
        response.headers_mut().insert(
            header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
            "true".parse().unwrap(),
        );
        response.headers_mut().insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            "Content-Encoding".parse().unwrap(),
        );
    }
    response
}

async fn live(State(a): State<App>) -> Json<Value> {
    Json(
        json!({"status":"ok","service":"sep-bot","uptime":a.started.elapsed().as_secs_f64().round() as u64,"timestamp":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)}),
    )
}
async fn ready(State(a): State<App>) -> Response {
    let deadline = Duration::from_secs(3);
    let pg = tokio::time::timeout(deadline, sqlx::query("SELECT 1").execute(&a.db));
    let redis = tokio::time::timeout(deadline, async {
        let mut c = a.redis.get_multiplexed_async_connection().await?;
        redis::cmd("PING").query_async::<String>(&mut c).await
    });
    let rabbit=a.broker.call("bot.health_check",json!({"service":"sep-bot","timestamp":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)}),deadline);
    let (pg, redis, rabbit) = tokio::join!(pg, redis, rabbit);
    let rabbit_ok = rabbit.is_ok_and(|r| r["ok"] == true);
    let mut info = json!({});
    let mut error = json!({});
    let mut details = json!({});
    for (name, up) in [
        ("postgres", matches!(pg, Ok(Ok(_)))),
        ("rabbitmq", rabbit_ok),
        ("redis", matches!(redis,Ok(Ok(ref s)) if s=="PONG")),
    ] {
        let mut v = json!({"status": if up{"up"}else{"down"}});
        if name == "rabbitmq" {
            v["connected"] = json!(a.broker.connected());
            v["chatServerReady"] = json!(up);
        }
        details[name] = v.clone();
        if up { info[name] = v } else { error[name] = v }
    }
    let ok = error.as_object().unwrap().is_empty();
    (
        if ok {
            StatusCode::OK
        } else {
            StatusCode::SERVICE_UNAVAILABLE
        },
        Json(
            json!({"status":if ok{"ok"}else{"error"},"info":info,"error":error,"details":details}),
        ),
    )
        .into_response()
}

pub struct Input(pub Value);

impl axum::extract::FromRequest<App> for Input {
    type Rejection = Error;

    async fn from_request(request: Request, state: &App) -> Result<Self, Self::Rejection> {
        let mime = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let form = mime.eq_ignore_ascii_case("application/x-www-form-urlencoded");
        if !form && !mime.eq_ignore_ascii_case("application/json") {
            return Ok(Self(json!({})));
        }
        let bytes = axum::body::Bytes::from_request(request, state)
            .await
            .map_err(|_| Error::http(413, "request entity too large"))?;
        if bytes.is_empty() {
            return Ok(Self(json!({})));
        }
        if form {
            let fields = url::form_urlencoded::parse(&bytes)
                .map(|(name, value)| (name.into_owned(), Value::String(value.into_owned())))
                .collect();
            return Ok(Self(Value::Object(fields)));
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|e| Error::http(400, &e.to_string()))?;
        if !value.is_array() && !value.is_object() {
            return Err(Error::http(400, "Invalid JSON body"));
        }
        Ok(Self(value))
    }
}

async fn auth_check(State(a): State<App>, Input(b): Input) -> Result<Response, Error> {
    let user = a
        .jwt
        .verify(b["token"].as_str().unwrap_or_default(), false)
        .map_err(|_| Error::http(401, "Invalid or expired token"))?;
    Ok((StatusCode::CREATED, Json(json!({"ok":true,"user":user}))).into_response())
}
pub fn router(app: App, static_dir: &std::path::Path) -> Router {
    let management = Router::new()
        .route("/api/bots", get(management::list).post(management::create))
        .route(
            "/api/bots/chat-users/commands",
            get(management::commands_empty),
        )
        .route(
            "/api/bots/chat-users/{user}/commands",
            get(management::commands),
        )
        .route("/api/bots/{id}", patch(management::update))
        .route("/api/bots/{id}/{action}", post(management::action))
        .route_layer(middleware::from_fn_with_state(
            app.clone(),
            management::authorize,
        ));
    Router::new()
        .route("/api/health", get(live))
        .route("/api/health/ready", get(ready))
        .route("/api/auth/check", post(auth_check))
        .merge(management)
        .merge(ui::routes(std::path::Path::new("rust/assets")))
        .route(
            "/api/s3/upload",
            post(storage::upload).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .route("/api/{bot}/{method}", post(api::handle))
        .fallback_service(ServeDir::new(static_dir))
        .layer(axum::extract::DefaultBodyLimit::max(100 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), boundary))
        .with_state(app)
}
