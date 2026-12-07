use crate::App;
use axum::{
    Json, Router,
    http::StatusCode,
    routing::{any, get, put},
};
use serde_json::json;
use std::path::{Path, PathBuf};
use tower_http::services::{ServeDir, ServeFile};

fn package_asset(installed: PathBuf, local: &str) -> PathBuf {
    if installed.is_dir() {
        installed
    } else {
        PathBuf::from(local)
    }
}

pub fn routes(assets: &Path) -> Router<App> {
    let swagger = package_asset(assets.join("swagger"), "node_modules/swagger-ui-dist");
    let board = package_asset(
        assets.join("board/dist/static"),
        "node_modules/@bull-board/ui/dist/static",
    );
    let docs = ServeFile::new(assets.join("docs.html"));
    let board_index = ServeFile::new(assets.join("queues.html"));

    let mut router = Router::new();
    for file in [
        "swagger-ui.css",
        "swagger-ui-bundle.js",
        "swagger-ui-standalone-preset.js",
        "oauth2-redirect.html",
        "favicon-16x16.png",
        "favicon-32x32.png",
    ] {
        for prefix in ["/api/docs", "/api/docs/docs"] {
            router = router.route_service(
                &format!("{prefix}/{file}"),
                ServeFile::new(swagger.join(file)),
            );
        }
    }

    router
        .route_service("/api/docs", docs.clone())
        .route_service("/api/docs/", docs)
        .route_service(
            "/api/docs-json",
            ServeFile::new(assets.join("openapi.json")),
        )
        .route_service(
            "/api/docs-yaml",
            ServeFile::new(assets.join("openapi.yaml")),
        )
        .route_service(
            "/api/docs/swagger-ui-init.js",
            ServeFile::new(assets.join("swagger-ui-init.js")),
        )
        .route_service("/api/queues", board_index.clone())
        .route_service("/api/queues/", board_index.clone())
        .route_service("/api/queues/queue/{queue}", board_index.clone())
        .route_service("/api/queues/queue/{queue}/{job}", board_index)
        .route_service(
            "/api/docs/docs/swagger-ui-init.js",
            ServeFile::new(assets.join("swagger-ui-init.js")),
        )
        .nest_service("/api/queues/static", ServeDir::new(board))
        // The Node gateway initializes Bull Board without registering any queue adapters.
        .route(
            "/api/queues/api/redis/stats",
            get(|| async { Json(json!({})) }),
        )
        .route(
            "/api/queues/api/queues",
            get(|| async { Json(json!({"queues":[]})) }),
        )
        .route(
            "/api/queues/api/queues/pause",
            put(|| async { Json(json!({"message":"All queues paused"})) }),
        )
        .route(
            "/api/queues/api/queues/resume",
            put(|| async { Json(json!({"message":"All queues resumed"})) }),
        )
        .route(
            "/api/queues/api/queues/{*rest}",
            any(|| async {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"error":"Queue not found"})),
                )
            }),
        )
}
