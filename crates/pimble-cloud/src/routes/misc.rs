//! `GET /health`, `GET /.well-known/jwks.json`, `GET /releases`, `GET /plugins`.

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::IntoResponse;
use axum::Json;
use serde_json::Value;

use crate::error::CloudResult;
use crate::releases::ReleaseInfo;
use crate::state::AppState;

/// `ok` while the database answers (`RhypeDb::check`), and 503 while it
/// does not (the reason goes to the log: the route is public), so the platform's health check
/// (`jkbase.toml`) sees an outage: on 2026-12-09 this answered "ok" for an
/// hour in which every route that reads the database answered 500.
pub async fn health(State(state): State<AppState>) -> axum::response::Response {
    match state.db.check().await {
        Ok(()) => "ok".into_response(),
        Err(why) => {
            tracing::warn!("health check failed: {why}");
            (axum::http::StatusCode::SERVICE_UNAVAILABLE, "the database does not answer").into_response()
        }
    }
}

pub async fn jwks(State(state): State<AppState>) -> CloudResult<Json<Value>> {
    Ok(Json(state.signer.jwks().await?))
}

pub async fn releases(State(state): State<AppState>) -> CloudResult<Json<ReleaseInfo>> {
    Ok(Json(state.releases.get().await?))
}

/// The plugin library's index (docs/SETTINGS_CONTRACT.md section 4). Public:
/// plugins are code, not anyone's data.
pub async fn plugins(State(state): State<AppState>) -> CloudResult<impl IntoResponse> {
    let index = state.releases.plugin_index().await?;
    Ok(([(header::CONTENT_TYPE, "application/json")], index))
}

/// One file the library's index names: a plugin, its signature, a screenshot.
pub async fn plugin_file(State(state): State<AppState>, Path(file): Path<String>) -> CloudResult<impl IntoResponse> {
    let bytes = state.releases.plugin_file(&file).await?;
    let kind = if file.ends_with(".wasm") {
        "application/wasm"
    } else if file.ends_with(".png") {
        "image/png"
    } else {
        "application/octet-stream"
    };
    Ok(([(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "public, max-age=86400")], bytes))
}
