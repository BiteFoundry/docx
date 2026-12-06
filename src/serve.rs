//! Hardened loopback HTTP API (`/api/outline`, `/api/get`, `/api/revisions`, `/api/comments`,
//! `/api/fill`) plus Streamable HTTP `/mcp`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use axum::{
    extract::{rejection::JsonRejection, Query, State},
    routing::{get, post},
    Json, Router,
};
use bitefoundry_docx::{CommentItem, DocOutline, DocxError, GetContent, RevisionItem};
use bitefoundry_serve::{
    bind_and_serve, default_http_mcp_config, mcp_router, ApiError, ServeOptions,
};
use serde::Deserialize;

use crate::{
    mcp::{DocxMcp, SERVER_NAME},
    ops::{self, FillResult, OutsideRoot, PathScope},
};

#[derive(Clone)]
struct AppState {
    scope: Arc<PathScope>,
    read_only: bool,
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
}

#[derive(Deserialize)]
struct GetQuery {
    path: String,
    target: Option<String>,
}

#[derive(Deserialize)]
struct FillBody {
    path: String,
    output_path: String,
    vars: BTreeMap<String, String>,
}

fn forbidden(err: OutsideRoot) -> ApiError {
    ApiError::forbidden(err.to_string())
}

/// Resolves a document path: `403` outside `--root`, `404` when there is no file.
fn document(state: &AppState, raw: &str) -> Result<PathBuf, ApiError> {
    let path = state.scope.resolve(raw).map_err(forbidden)?;
    if !path.is_file() {
        return Err(ApiError::not_found(format!("no document at {raw:?}")));
    }
    Ok(path)
}

/// `404` for a missing target, `400` for everything else the caller sent.
fn op_error(err: anyhow::Error) -> ApiError {
    let message = format!("{err:#}");
    match err.downcast_ref::<DocxError>() {
        Some(DocxError::TargetNotFound(_)) => ApiError::not_found(message),
        _ => ApiError::bad_request(message),
    }
}

/// Unhardened router; [`run`] serves it through `bind_and_serve` (Host, Origin and Bearer guards).
pub fn build_router(scope: PathScope, read_only: bool) -> Router {
    let mcp = mcp_router(
        default_http_mcp_config(SERVER_NAME, env!("CARGO_PKG_VERSION")).with_read_only(read_only),
        Arc::new(DocxMcp::new(scope.clone())),
    );
    Router::new()
        .route("/api/outline", get(http_outline))
        .route("/api/get", get(http_get))
        .route("/api/revisions", get(http_revisions))
        .route("/api/comments", get(http_comments))
        .route("/api/fill", post(http_fill))
        .with_state(AppState {
            scope: Arc::new(scope),
            read_only,
        })
        .merge(mcp)
}

async fn http_outline(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<DocOutline>, ApiError> {
    let path = document(&state, &q.path)?;
    Ok(Json(ops::outline(&path).map_err(op_error)?))
}

async fn http_get(
    State(state): State<AppState>,
    Query(q): Query<GetQuery>,
) -> Result<Json<GetContent>, ApiError> {
    let path = document(&state, &q.path)?;
    Ok(Json(
        ops::get(&path, q.target.as_deref()).map_err(op_error)?,
    ))
}

async fn http_revisions(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Vec<RevisionItem>>, ApiError> {
    let path = document(&state, &q.path)?;
    Ok(Json(ops::revisions(&path).map_err(op_error)?))
}

async fn http_comments(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Vec<CommentItem>>, ApiError> {
    let path = document(&state, &q.path)?;
    Ok(Json(ops::comments(&path).map_err(op_error)?))
}

async fn http_fill(
    State(state): State<AppState>,
    body: Result<Json<FillBody>, JsonRejection>,
) -> Result<Json<FillResult>, ApiError> {
    if state.read_only {
        return Err(ApiError::forbidden("server is running with --read-only"));
    }
    let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
    let path = document(&state, &body.path)?;
    let output = state.scope.resolve(&body.output_path).map_err(forbidden)?;
    Ok(Json(
        ops::fill(&path, &output, &body.vars).map_err(op_error)?,
    ))
}

pub async fn run(host: String, port: u16, read_only: bool, root: Option<&Path>) -> Result<()> {
    let opts = ServeOptions {
        bind: host,
        port,
        ..ServeOptions::default()
    };
    let bound = bind_and_serve(build_router(PathScope::new(root)?, read_only), &opts).await?;
    eprintln!("docx listening on http://{}", bound.local_addr());
    if let Some(token) = bound.auth().token() {
        eprintln!("bearer token: {token}");
    }
    Ok(bound.serve().await?)
}
