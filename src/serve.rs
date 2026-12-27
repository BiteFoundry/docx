//! Loopback HTTP API and Streamable HTTP MCP transport.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use axum::{
    extract::{rejection::JsonRejection, Query, State},
    http::header::CONTENT_TYPE,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use bitefoundry_docx::{
    CommentItem, DocDefaults, DocDiff, DocOutline, DocStats, DocxError, MarkdownRevisionView,
    NoteItem, RevisionItem,
};
use bitefoundry_serve::{
    bind_and_serve, default_http_mcp_config, mcp_router, ApiError, ServeOptions,
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::Value;

use crate::{
    mcp::{DocxMcp, INSTRUCTIONS, SERVER_NAME},
    merge_cli::{MergeBatchResult, MergeParams},
    ops::{
        self, BatchParams, ChartsResult, ColumnsParams, CommentEditParams, CompareResult,
        DeleteBlockParams, EditResult, EquationEditParams, EquationsResult, ExportTextResult,
        FieldsResult, FillResult, Forced, HeaderFooterParams, ImportMdResult, InsertImageParams,
        InsertParagraphParams, NewResult, NoteEditParams, PageSetupParams, PathScope,
        ResizeImageParams, ResolveError, ReviewRevisionsParams, SanitizeParams, SanitizeResult,
        SdtInsertParams, SdtListResult, SdtSetParams, SetParagraphParams, TableEditParams,
        TextboxListResult, TextboxSetParams, TocInsertParams, WatermarkParams, WatermarkResult,
    },
    pdf::PdfExportOutcome,
    render_png::RenderPagesOutcome,
    toc_update::{TocInsertResult, TocUpdateResult},
};

#[derive(Clone)]
struct AppState {
    scope: Arc<PathScope>,
    read_only: bool,
}

#[derive(Deserialize)]
struct PathQuery {
    path: String,
    #[serde(default)]
    detail: bool,
}

#[derive(Deserialize)]
struct GetQuery {
    #[serde(default)]
    include_table_format: bool,
    path: String,
    target: Option<String>,
    format: Option<String>,
}

#[derive(Deserialize)]
struct DiffQuery {
    old: String,
    new: String,
}

#[derive(Deserialize)]
struct CompareBody {
    old_path: String,
    new_path: String,
    output_path: String,
    author: Option<String>,
    #[serde(default)]
    strip_signatures: bool,
    #[serde(default)]
    force_unprotect: bool,
}

#[derive(Deserialize)]
struct ReviewBody {
    path: String,
    output_path: Option<String>,
    #[serde(flatten)]
    params: ReviewRevisionsParams,
}

#[derive(Deserialize)]
struct CommentBody {
    path: String,
    output_path: Option<String>,
    #[serde(flatten)]
    params: CommentEditParams,
}

#[derive(Deserialize)]
struct FillBody {
    path: String,
    output_path: String,
    vars: BTreeMap<String, String>,
    #[serde(default)]
    force_unprotect: bool,
    #[serde(default)]
    strip_signatures: bool,
}

/// Without `from_template` a blank document; the two flags only apply to a template.
#[derive(Deserialize)]
struct NewBody {
    output_path: String,
    from_template: Option<String>,
    #[serde(default)]
    strip_signatures: bool,
    #[serde(default)]
    force_unprotect: bool,
}

#[derive(Deserialize)]
struct SanitizeBody {
    path: String,
    output_path: String,
    #[serde(flatten)]
    params: SanitizeParams,
}

#[derive(Deserialize)]
struct SetBody {
    path: String,
    output_path: Option<String>,
    #[serde(flatten)]
    params: SetParagraphParams,
}

#[derive(Deserialize)]
struct TableBody {
    path: String,
    output_path: Option<String>,
    #[serde(flatten)]
    params: TableEditParams,
}

/// Image insertion, inline insertion, replacement or resize. Parameters come from
/// [`InsertImageParams`] or [`ResizeImageParams`].
#[derive(Deserialize)]
struct ImageBody {
    path: String,
    action: Option<String>,
    image_path: Option<String>,
    output_path: Option<String>,
    #[serde(flatten)]
    params: Value,
}

/// A document edit whose other fields are the `P` of its operation.
#[derive(Deserialize)]
struct EditBody<P> {
    path: String,
    output_path: Option<String>,
    #[serde(flatten)]
    params: P,
}

#[derive(Deserialize)]
struct ExportBody {
    path: String,
    output_path: String,
    markup: Option<String>,
    /// PDF only: 1-based pages such as `1,3-5`.
    pages: Option<String>,
}

#[derive(Deserialize)]
struct RenderBody {
    path: String,
    out_dir: String,
    pages: Option<String>,
    markup: Option<String>,
}

#[derive(Deserialize)]
struct ExportMdQuery {
    path: String,
    #[serde(default)]
    revisions: MarkdownRevisionView,
}

#[derive(Deserialize)]
struct ExportMdBody {
    path: String,
    output_path: String,
    #[serde(default)]
    revisions: MarkdownRevisionView,
}

/// Exactly one of `markdown_path` and `markdown`.
#[derive(Deserialize)]
struct ImportMdBody {
    output_path: String,
    markdown_path: Option<String>,
    markdown: Option<String>,
}

/// Exactly one of `data_path` and `records`.
#[derive(Deserialize)]
struct MergeBody {
    path: String,
    data_path: Option<String>,
    records: Option<Value>,
    out_dir: String,
    #[serde(flatten)]
    params: MergeParams,
}

#[derive(Deserialize)]
struct TocUpdateBody {
    path: String,
    output_path: Option<String>,
    #[serde(default)]
    force_unprotect: bool,
    #[serde(default)]
    strip_signatures: bool,
}

/// `403` outside `--root` or through a refused link, `400` for anything else.
fn scope_error(err: &ResolveError) -> ApiError {
    match err {
        ResolveError::OutsideRoot(_) | ResolveError::Linked(_) => {
            ApiError::forbidden(err.to_string())
        }
        ResolveError::InvalidInput(_) | ResolveError::Io(..) => {
            ApiError::bad_request(err.to_string())
        }
    }
}

/// Resolves an input file path: `404` only when nothing is there.
fn existing(state: &AppState, raw: &str, what: &str) -> Result<PathBuf, ApiError> {
    let path = state.scope.resolve(raw).map_err(|e| scope_error(&e))?;
    is_file(path, raw, what)
}

fn is_file(path: PathBuf, raw: &str, what: &str) -> Result<PathBuf, ApiError> {
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(path),
        Ok(_) => Err(ApiError::bad_request(format!(
            "{raw:?} is not a {what} file"
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ApiError::not_found(format!("no {what} at {raw:?}")))
        }
        Err(e) => Err(ApiError::bad_request(format!(
            "cannot read {what} at {raw:?}: {}",
            e.kind()
        ))),
    }
}

fn document(state: &AppState, raw: &str) -> Result<PathBuf, ApiError> {
    existing(state, raw, "document")
}

fn write_path(state: &AppState, raw: &str) -> Result<PathBuf, ApiError> {
    state.scope.resolve_write(raw).map_err(|e| scope_error(&e))
}

fn output(state: &AppState, input: &str, raw: Option<&str>) -> Result<Option<PathBuf>, ApiError> {
    let dst = write_path(state, raw.unwrap_or(input))?;
    Ok(raw.map(|_| dst))
}

/// Runs a handler's document work on the blocking pool, off the async workers.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?
}

/// `404` for a missing target, `400` for everything else the caller sent.
fn op_error(err: anyhow::Error) -> ApiError {
    if let Some(refused) = err.downcast_ref::<ResolveError>() {
        return scope_error(refused);
    }
    let message = ops::client_message(&err);
    match err.downcast_ref::<DocxError>() {
        Some(DocxError::TargetNotFound(_)) => ApiError::not_found(message),
        _ => ApiError::bad_request(message),
    }
}

/// Unhardened router; [`run`] serves it through `bind_and_serve` (Host, Origin and Bearer guards).
pub fn build_router(scope: PathScope, read_only: bool) -> Router {
    let mcp = mcp_router(
        default_http_mcp_config(SERVER_NAME, env!("CARGO_PKG_VERSION"))
            .with_read_only(read_only)
            .with_instructions(INSTRUCTIONS),
        Arc::new(DocxMcp::new(scope.clone())),
    );
    Router::new()
        .route("/api/search", get(http_search))
        .route("/api/outline", get(http_outline))
        .route("/api/stats", get(http_stats))
        .route("/api/get", get(http_get))
        .route("/api/diff", get(http_diff))
        .route("/api/revisions", get(http_revisions))
        .route("/api/comments", get(http_comments))
        .route("/api/fill", post(http_fill))
        .route("/api/new", post(http_new))
        .route("/api/set", post(http_set))
        .route("/api/insert", post(http_insert))
        .route("/api/delete", post(http_delete))
        .route("/api/batch", post(http_batch))
        .route("/api/table", post(http_table))
        .route("/api/image", post(http_image))
        .route("/api/compare", post(http_compare))
        .route("/api/revisions/review", post(http_review))
        .route("/api/comments/edit", post(http_comment))
        .route("/api/notes", get(http_notes))
        .route("/api/notes/edit", post(http_note))
        .route(
            "/api/page-setup",
            get(http_page_setup_get).post(http_page_setup),
        )
        .route("/api/bookmarks", get(http_bookmarks))
        .route(
            "/api/properties",
            get(http_properties).post(http_properties_set),
        )
        .route("/api/styles/upsert", post(http_style_upsert))
        .route("/api/styles/defaults", post(http_doc_defaults))
        .route("/api/track-revisions", post(http_track_revisions_set))
        .route("/api/protection", post(http_protection_set))
        .route("/api/bookmarks/edit", post(http_bookmark_edit))
        .route("/api/fields/insert", post(http_field_insert))
        .route("/api/fields/update", post(http_fields_update))
        .route("/api/charts/update", post(http_chart_update))
        .route("/api/charts/delete", post(http_chart_delete))
        .route("/api/header-footer", post(http_header_footer))
        .route("/api/export/pdf", post(http_export_pdf))
        .route("/api/render/png", post(http_render_png))
        .route("/api/styles", get(http_styles))
        .route("/api/sanitize", post(http_sanitize))
        .route("/api/import/md", post(http_import_md))
        .route(
            "/api/export/md",
            get(http_export_md).post(http_export_md_file),
        )
        .route(
            "/api/export/rtf",
            get(http_export_rtf).post(http_export_rtf_file),
        )
        .route("/api/fields", get(http_fields))
        .route("/api/merge", post(http_merge))
        .route("/api/toc/update", post(http_toc_update))
        .route("/api/toc/insert", post(http_toc_insert))
        .route("/api/sdt", get(http_sdts).post(http_sdt_set))
        .route("/api/sdt/insert", post(http_sdt_insert))
        .route(
            "/api/watermark",
            get(http_watermark).post(http_watermark_set),
        )
        .route("/api/columns", post(http_columns_set))
        .route("/api/textboxes", get(http_textboxes))
        .route("/api/textbox", post(http_textbox_set))
        .route("/api/equations", get(http_equations))
        .route("/api/equation", post(http_equation_edit))
        .route("/api/charts", get(http_charts))
        .with_state(AppState {
            scope: Arc::new(scope),
            read_only,
        })
        .merge(mcp)
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
    dir: Option<String>,
    limit: Option<usize>,
}

async fn http_search(
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Vec<crate::index::SearchHit>>, ApiError> {
    blocking(move || {
        crate::index::search_default(
            &query.q,
            &state.scope,
            query.dir.as_deref(),
            query.limit.unwrap_or(20),
        )
        .map(Json)
        .map_err(op_error)
    })
    .await
}

async fn http_outline(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<DocOutline>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::outline(&path).map_err(op_error)?))
    })
    .await
}

async fn http_stats(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<DocStats>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::stats(&path).map_err(op_error)?))
    })
    .await
}

async fn http_get(
    State(state): State<AppState>,
    Query(q): Query<GetQuery>,
) -> Result<Response, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        let target = q.target.as_deref();
        match q.format.as_deref() {
            None | Some("json") if q.include_table_format => Ok(Json(
                ops::get_with_table_format(&path, target).map_err(op_error)?,
            )
            .into_response()),
            None | Some("json") => {
                Ok(Json(ops::get(&path, target).map_err(op_error)?).into_response())
            }
            Some("annotated_md") => {
                let markdown = ops::get_annotated_markdown(&path, target).map_err(op_error)?;
                Ok(([(CONTENT_TYPE, "text/markdown; charset=utf-8")], markdown).into_response())
            }
            Some(other) => Err(ApiError::bad_request(format!(
                "format {other:?} is not json or annotated_md"
            ))),
        }
    })
    .await
}

async fn http_diff(
    State(state): State<AppState>,
    Query(q): Query<DiffQuery>,
) -> Result<Json<DocDiff>, ApiError> {
    blocking(move || {
        let old = document(&state, &q.old)?;
        let new = document(&state, &q.new)?;
        Ok(Json(ops::diff(&old, &new).map_err(op_error)?))
    })
    .await
}

async fn http_revisions(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Vec<RevisionItem>>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::revisions(&path).map_err(op_error)?))
    })
    .await
}

async fn http_comments(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Vec<CommentItem>>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::comments(&path).map_err(op_error)?))
    })
    .await
}

async fn http_fill(
    State(state): State<AppState>,
    body: Result<Json<FillBody>, JsonRejection>,
) -> Result<Json<FillResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let path = document(&state, &body.path)?;
        let output = write_path(&state, &body.output_path)?;
        let (force, strip) = (body.force_unprotect, body.strip_signatures);
        Ok(Json(
            ops::fill_with_options(&path, &output, &body.vars, force, strip).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_new(
    State(state): State<AppState>,
    body: Result<Json<NewBody>, JsonRejection>,
) -> Result<Json<NewResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let output = write_path(&state, &body.output_path)?;
        let result = match &body.from_template {
            Some(raw) => ops::create_from_template(
                &existing(&state, raw, "template")?,
                &output,
                body.strip_signatures,
                body.force_unprotect,
            ),
            None => ops::create_new(&output),
        };
        Ok(Json(result.map_err(op_error)?))
    })
    .await
}

async fn http_set(
    State(state): State<AppState>,
    body: Result<Json<SetBody>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        Ok(Json(
            ops::set_paragraph(&path, output.as_deref(), body.params).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_insert(
    State(state): State<AppState>,
    body: Result<Json<EditBody<InsertParagraphParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::insert_paragraph)).await
}

async fn http_delete(
    State(state): State<AppState>,
    body: Result<Json<EditBody<DeleteBlockParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::delete_block)).await
}

async fn http_batch(
    State(state): State<AppState>,
    body: Result<Json<EditBody<BatchParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        http_edit(&state, body, |p, o, b| {
            ops::batch_scoped(p, o, b, &state.scope)
        })
    })
    .await
}

async fn http_table(
    State(state): State<AppState>,
    body: Result<Json<TableBody>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        Ok(Json(
            ops::table_edit(&path, output.as_deref(), body.params).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_image(
    State(state): State<AppState>,
    body: Result<Json<ImageBody>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        let output = output.as_deref();
        fn params<P: DeserializeOwned>(raw: Value) -> Result<P, ApiError> {
            serde_json::from_value(raw).map_err(|e| ApiError::bad_request(e.to_string()))
        }
        let result = match body.action.as_deref() {
            Some("resize") => {
                ops::resize_image(&path, output, params::<ResizeImageParams>(body.params)?)
            }
            Some("delete") => ops::delete_image(&path, output, params(body.params)?),
            None | Some("insert" | "inline" | "replace") => {
                let Some(image) = &body.image_path else {
                    return Err(ApiError::bad_request("missing field `image_path`"));
                };
                let resolved = state
                    .scope
                    .resolve_embed(image)
                    .map_err(|e| scope_error(&e))?;
                let image = is_file(resolved, image, "image")?;
                let mut params = params::<InsertImageParams>(body.params)?;
                params.action = match body.action.as_deref() {
                    Some("inline") => ops::ImageAction::Inline,
                    Some("replace") => ops::ImageAction::Replace,
                    _ => ops::ImageAction::Insert,
                };
                ops::insert_image(&path, &image, output, params)
            }
            Some(other) => Err(anyhow::anyhow!(
                "action {other:?} is not insert, inline, replace, resize or delete"
            )),
        };
        Ok(Json(result.map_err(op_error)?))
    })
    .await
}

async fn http_compare(
    State(state): State<AppState>,
    body: Result<Json<CompareBody>, JsonRejection>,
) -> Result<Json<CompareResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let old = document(&state, &body.old_path)?;
        let new = document(&state, &body.new_path)?;
        let output = write_path(&state, &body.output_path)?;
        let (strip, force) = (body.strip_signatures, body.force_unprotect);
        Ok(Json(
            ops::compare(&old, &new, &output, body.author, strip, force).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_review(
    State(state): State<AppState>,
    body: Result<Json<ReviewBody>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        Ok(Json(
            ops::review_revisions(&path, output.as_deref(), body.params).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_comment(
    State(state): State<AppState>,
    body: Result<Json<CommentBody>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        if state.read_only {
            return Err(ApiError::forbidden("server is running with --read-only"));
        }
        let Json(body) = body.map_err(|e| ApiError::bad_request(e.body_text()))?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        Ok(Json(
            ops::edit_comments(&path, output.as_deref(), body.params).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_notes(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Vec<NoteItem>>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::notes_list(&path).map_err(op_error)?))
    })
    .await
}

/// The body of a POST route: `403` with `--read-only`, `400` when it is not what the route takes.
fn writable<T>(state: &AppState, body: Result<Json<T>, JsonRejection>) -> Result<T, ApiError> {
    if state.read_only {
        return Err(ApiError::forbidden("server is running with --read-only"));
    }
    Ok(body.map_err(|e| ApiError::bad_request(e.body_text()))?.0)
}

fn http_edit<P, T>(
    state: &AppState,
    body: Result<Json<EditBody<P>>, JsonRejection>,
    edit: impl FnOnce(&Path, Option<&Path>, P) -> Result<T>,
) -> Result<Json<T>, ApiError> {
    let body = writable(state, body)?;
    let path = document(state, &body.path)?;
    let output = output(state, &body.path, body.output_path.as_deref())?;
    Ok(Json(
        edit(&path, output.as_deref(), body.params).map_err(op_error)?,
    ))
}

async fn http_style_upsert(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::StyleParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::style_upsert)).await
}

async fn http_doc_defaults(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<DocDefaults>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::doc_defaults)).await
}

async fn http_properties_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::PropertiesParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::properties_set)).await
}

async fn http_track_revisions_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::TrackParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::track_revisions_set)).await
}

async fn http_protection_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::ProtectionParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::protection_set)).await
}

async fn http_bookmark_edit(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::BookmarkParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::bookmark_edit)).await
}

async fn http_field_insert(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::FieldParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::field_insert)).await
}

async fn http_fields_update(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::RefreshParams>>>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || http_edit(&state, body, ops::fields_update)).await
}

async fn http_chart_update(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::ChartParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        http_edit(&state, body, |p, o, b| {
            ops::chart_update(p, o, b, &state.scope)
        })
    })
    .await
}

async fn http_chart_delete(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ops::Write<ops::TargetParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::chart_delete)).await
}

async fn http_page_setup_get(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        Ok(Json(
            ops::page_setup_get(&document(&state, &q.path)?).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_bookmarks(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Vec<bitefoundry_docx::BookmarkItem>>, ApiError> {
    blocking(move || {
        Ok(Json(
            ops::bookmarks(&document(&state, &q.path)?).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_properties(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        Ok(Json(
            ops::properties(&document(&state, &q.path)?).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_note(
    State(state): State<AppState>,
    body: Result<Json<EditBody<Forced<NoteEditParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        http_edit(&state, body, |path, output, forced| {
            ops::notes_edit_scoped(path, output, forced, &state.scope)
        })
    })
    .await
}

async fn http_page_setup(
    State(state): State<AppState>,
    body: Result<Json<EditBody<PageSetupParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::page_setup)).await
}

async fn http_header_footer(
    State(state): State<AppState>,
    body: Result<Json<EditBody<Forced<HeaderFooterParams>>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || {
        http_edit(&state, body, |path, output, forced| {
            ops::header_footer_scoped(path, output, forced, &state.scope)
        })
    })
    .await
}

async fn http_export_pdf(
    State(state): State<AppState>,
    body: Result<Json<ExportBody>, JsonRejection>,
) -> Result<Json<PdfExportOutcome>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let output = write_path(&state, &body.output_path)?;
        let markup = ops::markup_view(body.markup.as_deref()).map_err(op_error)?;
        Ok(Json(
            ops::export_pdf_as(&path, &output, markup, body.pages.as_deref()).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_render_png(
    State(state): State<AppState>,
    body: Result<Json<RenderBody>, JsonRejection>,
) -> Result<Json<RenderPagesOutcome>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let out_dir = state
            .scope
            .resolve_write_dir(&body.out_dir)
            .map_err(|e| scope_error(&e))?;
        let markup = ops::markup_view(body.markup.as_deref()).map_err(op_error)?;
        let pages = body.pages.as_deref();
        Ok(Json(
            ops::render_pages(&path, &out_dir, pages, markup).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_styles(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Response, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        if q.detail {
            return Ok(Json(ops::styles_detail(&path).map_err(op_error)?).into_response());
        }
        Ok(Json(ops::styles_list(&path).map_err(op_error)?).into_response())
    })
    .await
}

async fn http_sanitize(
    State(state): State<AppState>,
    body: Result<Json<SanitizeBody>, JsonRejection>,
) -> Result<Json<SanitizeResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let output = write_path(&state, &body.output_path)?;
        Ok(Json(
            ops::sanitize(&path, &output, body.params).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_import_md(
    State(state): State<AppState>,
    body: Result<Json<ImportMdBody>, JsonRejection>,
) -> Result<Json<ImportMdResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let output = write_path(&state, &body.output_path)?;
        let source = match &body.markdown_path {
            Some(raw) => Some(existing(&state, raw, "Markdown file")?),
            None => None,
        };
        Ok(Json(
            ops::import_md_from(source.as_deref(), body.markdown.as_deref(), &output)
                .map_err(op_error)?,
        ))
    })
    .await
}

async fn http_export_md(
    State(state): State<AppState>,
    Query(q): Query<ExportMdQuery>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        let result = ops::export_md(&path, q.revisions, None).map_err(op_error)?;
        Ok(Json(result.keyed("markdown")))
    })
    .await
}

async fn http_export_md_file(
    State(state): State<AppState>,
    body: Result<Json<ExportMdBody>, JsonRejection>,
) -> Result<Json<ExportTextResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let output = write_path(&state, &body.output_path)?;
        Ok(Json(
            ops::export_md(&path, body.revisions, Some(&output)).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_export_rtf(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<Value>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        let result = ops::export_rtf(&path, None).map_err(op_error)?;
        Ok(Json(result.keyed("rtf")))
    })
    .await
}

async fn http_export_rtf_file(
    State(state): State<AppState>,
    body: Result<Json<ExportBody>, JsonRejection>,
) -> Result<Json<ExportTextResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let output = write_path(&state, &body.output_path)?;
        Ok(Json(
            ops::export_rtf(&path, Some(&output)).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_fields(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<FieldsResult>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::fields(&path).map_err(op_error)?))
    })
    .await
}

async fn http_merge(
    State(state): State<AppState>,
    body: Result<Json<MergeBody>, JsonRejection>,
) -> Result<Json<MergeBatchResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = existing(&state, &body.path, "template")?;
        let out_dir = state
            .scope
            .resolve_write_dir(&body.out_dir)
            .map_err(|e| scope_error(&e))?;
        let data = match &body.data_path {
            Some(raw) => Some(existing(&state, raw, "data file")?),
            None => None,
        };
        let records = body.records.as_ref().filter(|v| !v.is_null());
        Ok(Json(
            ops::merge(&path, data.as_deref(), records, &out_dir, &body.params)
                .map_err(op_error)?,
        ))
    })
    .await
}

async fn http_toc_update(
    State(state): State<AppState>,
    body: Result<Json<TocUpdateBody>, JsonRejection>,
) -> Result<Json<TocUpdateResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        let (force, strip) = (body.force_unprotect, body.strip_signatures);
        Ok(Json(
            ops::toc_update(&path, output.as_deref(), force, strip).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_toc_insert(
    State(state): State<AppState>,
    body: Result<Json<EditBody<TocInsertParams>>, JsonRejection>,
) -> Result<Json<TocInsertResult>, ApiError> {
    blocking(move || {
        let body = writable(&state, body)?;
        let path = document(&state, &body.path)?;
        let output = output(&state, &body.path, body.output_path.as_deref())?;
        Ok(Json(
            ops::toc_insert(&path, output.as_deref(), body.params).map_err(op_error)?,
        ))
    })
    .await
}

async fn http_sdts(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<SdtListResult>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::sdts(&path).map_err(op_error)?))
    })
    .await
}

async fn http_sdt_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<SdtSetParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::set_sdt)).await
}

async fn http_sdt_insert(
    State(state): State<AppState>,
    body: Result<Json<EditBody<SdtInsertParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::sdt_insert)).await
}

async fn http_watermark(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<WatermarkResult>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::watermark(&path).map_err(op_error)?))
    })
    .await
}

async fn http_watermark_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<WatermarkParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::set_watermark)).await
}

async fn http_columns_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<ColumnsParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::set_columns)).await
}

async fn http_textboxes(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<TextboxListResult>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::textboxes(&path).map_err(op_error)?))
    })
    .await
}

async fn http_textbox_set(
    State(state): State<AppState>,
    body: Result<Json<EditBody<TextboxSetParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::set_textbox)).await
}

async fn http_equations(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<EquationsResult>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::equations(&path).map_err(op_error)?))
    })
    .await
}

async fn http_charts(
    State(state): State<AppState>,
    Query(q): Query<PathQuery>,
) -> Result<Json<ChartsResult>, ApiError> {
    blocking(move || {
        let path = document(&state, &q.path)?;
        Ok(Json(ops::charts(&path).map_err(op_error)?))
    })
    .await
}

async fn http_equation_edit(
    State(state): State<AppState>,
    body: Result<Json<EditBody<EquationEditParams>>, JsonRejection>,
) -> Result<Json<EditResult>, ApiError> {
    blocking(move || http_edit(&state, body, ops::edit_equation)).await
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
