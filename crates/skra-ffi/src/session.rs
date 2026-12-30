//! Coarse-grained UniFFI session object (`SkraSession`) and cooperative cancellation token
//! (`FfiCancelToken`) exposing lifecycle, catalog, query, command, Render-IR, and blob APIs.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use skra_model::{
    AggregateSpec, BlobHash, Command, DashboardId, FindFormRequest, IsoDate, QueryContext,
    QuerySpec, SchemaOp, TableId, ViewportClass,
};
use skra_query::{
    QueryCancelToken, QueryEngine, QueryOptions, parse_quick_filter, parse_smart_date,
};
use skra_render::{
    ChartScene, DashboardInteractionState, RenderEngine, compile_find_form_with_catalog,
    preview_widget_move, preview_widget_resize, reflow_for_viewport, render_chart_to_svg,
};
use skra_script::generate_typescript_defs;
use skra_storage::{CreateConfig, Database, OpenWarning, StoragePolicy};

use crate::dto::{
    FfiChartTheme, FfiCommandBatchResult, FfiLocale, FfiQueryContext, FfiViewportClass,
};
use crate::error::{FfiError, FfiErrorCode, FfiErrorParam};
use crate::fs_guard::verify_regular_file_size;

/// Maximum single attachment blob size accepted through [`SkraSession::put_blob_from_path`] (`64 MiB`).
pub(crate) const MAX_FFI_BLOB_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum commands permitted in a single [`SkraSession::execute_commands_batch_json`] call.
const MAX_COMMAND_BATCH_LEN: usize = 500;

/// Minimum allowed UTC timezone offset in minutes (`UTC-14:00`).
const MIN_UTC_OFFSET_MINUTES: i32 = -840;

/// Maximum allowed UTC timezone offset in minutes (`UTC+14:00`).
const MAX_UTC_OFFSET_MINUTES: i32 = 840;

/// Thread-safe cooperative cancellation token shared between native UI coroutines and SQLite queries.
#[derive(Debug, Default, uniffi::Object)]
pub struct FfiCancelToken {
    inner: QueryCancelToken,
}

#[uniffi::export]
impl FfiCancelToken {
    /// Creates a new uncancelled [`FfiCancelToken`].
    #[uniffi::constructor]
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: QueryCancelToken::new(),
        })
    }

    /// Signals any in-flight query observing this token to abort cooperatively.
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// Returns `true` if [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.is_cancelled()
    }
}

impl FfiCancelToken {
    pub(crate) fn to_query_token(&self) -> QueryCancelToken {
        self.inner.clone()
    }
}

/// Coarse-grained UniFFI facade wrapping an open [`Database`] bundle and pooled [`QueryEngine`].
#[derive(uniffi::Object)]
pub struct SkraSession {
    pub(crate) db: Arc<Database>,
    pub(crate) query: QueryEngine<'static>,
    pub(crate) sync_lock: Mutex<()>,
    warnings: Vec<OpenWarning>,
}

impl SkraSession {
    pub(crate) fn from_database(db: Database, warnings: Vec<OpenWarning>) -> Arc<Self> {
        let db = Arc::new(db);
        let query = QueryEngine::from_arc(Arc::clone(&db));
        Arc::new(Self {
            db,
            query,
            sync_lock: Mutex::new(()),
            warnings,
        })
    }
}

#[derive(Serialize)]
struct SmartDateResult {
    matched: bool,
    start_iso: Option<String>,
    end_iso: Option<String>,
    is_range: bool,
}

#[uniffi::export]
#[allow(clippy::needless_pass_by_value)]
impl SkraSession {
    /// Creates a brand-new Skra database bundle in `path` and returns an active session.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the path already contains a database, `name` is empty, or I/O fails.
    #[uniffi::constructor]
    pub fn create_database(
        path: String,
        name: String,
        default_locale: FfiLocale,
    ) -> Result<Arc<Self>, FfiError> {
        if path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "path",
                "empty_path",
                "database directory path cannot be empty",
            ));
        }
        if name.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "name",
                "empty_name",
                "database name cannot be empty",
            ));
        }
        let mut cfg = CreateConfig::new(name);
        default_locale.as_tag().clone_into(&mut cfg.default_locale);
        let db = Database::create(&path, &cfg)?;
        Ok(Self::from_database(db, Vec::new()))
    }

    /// Opens an existing Skra database bundle in `path` with full safety checks enabled.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the bundle is missing, corrupted, or uses an unsupported newer format.
    #[uniffi::constructor]
    pub fn open_database(path: String) -> Result<Arc<Self>, FfiError> {
        if path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "path",
                "empty_path",
                "database directory path cannot be empty",
            ));
        }
        let outcome = Database::open(&path, StoragePolicy::default())?;
        Ok(Self::from_database(outcome.db, outcome.warnings))
    }

    /// Imports and verifies a portable `.skra` ZIP archive into `dest_dir` and returns an open session.
    ///
    /// # Errors
    /// Returns [`FfiError`] on archive security guard violations, corruption, or non-empty `dest_dir`.
    #[uniffi::constructor]
    pub fn import_skra_archive_to_dir(
        archive_path: String,
        dest_dir: String,
    ) -> Result<Arc<Self>, FfiError> {
        if archive_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "archive_path",
                "empty_path",
                "archive_path cannot be empty",
            ));
        }
        if dest_dir.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "dest_dir",
                "empty_path",
                "dest_dir cannot be empty",
            ));
        }
        let db = Database::import_skra_archive(&archive_path, &dest_dir)?;
        Ok(Self::from_database(db, Vec::new()))
    }

    /// Returns non-fatal warnings observed when opening this database as a JSON array.
    ///
    /// # Errors
    /// Returns [`FfiError`] if serialization fails.
    pub fn open_warnings_json(&self) -> Result<String, FfiError> {
        to_json_string(&self.warnings)
    }

    /// Runs full database verification (`integrity_check`, FKs, catalog, blobs, manifest, FTS5).
    ///
    /// # Errors
    /// Returns [`FfiError`] if verification queries or serialization fail.
    pub fn verify_database_json(&self) -> Result<String, FfiError> {
        let report = self.db.verify()?;
        to_json_string(&report)
    }

    /// Creates a consistent SQLite backup at `dest_path` using the SQLite Online Backup API.
    ///
    /// # Errors
    /// Returns [`FfiError`] on unsafe path, I/O, or SQLite backup failure.
    pub fn create_backup(&self, dest_path: String) -> Result<(), FfiError> {
        if dest_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "dest_path",
                "empty_path",
                "dest_path cannot be empty",
            ));
        }
        self.db.create_backup(&dest_path)?;
        Ok(())
    }

    /// Loads the complete logical [`skra_model::CatalogSnapshot`] as canonical JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if catalog loading fails.
    pub fn get_catalog_snapshot_json(&self) -> Result<String, FfiError> {
        let snapshot = self.query.catalog_snapshot()?;
        to_json_string(snapshot.as_ref())
    }

    /// Simulates a [`SchemaOp`] without modifying persistent database state and returns its
    /// [`skra_model::SchemaImpactReport`] as JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid JSON or missing schema entities.
    pub fn preview_schema_op_json(&self, schema_op_json: String) -> Result<String, FfiError> {
        let op: SchemaOp = serde_json::from_str(&schema_op_json)
            .map_err(|e| FfiError::invalid_json("schema_op_json", &e))?;
        let impact = self.db.preview_schema_op(&op)?;
        to_json_string(&impact)
    }

    /// Atomically applies a [`SchemaOp`] and returns the resulting [`CommandOutcome`] as JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid JSON, schema conflicts, formula cycles, or storage failures.
    pub fn apply_schema_op_json(&self, schema_op_json: String) -> Result<String, FfiError> {
        let op: SchemaOp = serde_json::from_str(&schema_op_json)
            .map_err(|e| FfiError::invalid_json("schema_op_json", &e))?;
        let outcome = self.db.execute(Command::Schema(Box::new(op)))?;
        to_json_string(&outcome)
    }

    /// Generates deterministic TypeScript `.d.ts` definitions for the current catalog schema.
    ///
    /// # Errors
    /// Returns [`FfiError`] if catalog loading fails.
    pub fn generate_schema_dts(&self) -> Result<String, FfiError> {
        let catalog = self.query.catalog_snapshot()?;
        Ok(generate_typescript_defs(&catalog))
    }

    /// Executes a keyset-paginated [`QuerySpec`] and returns [`skra_query::QueryPage`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid JSON, missing table/column, cancellation, or query error.
    pub fn execute_query_json(
        &self,
        query_spec_json: String,
        ctx: FfiQueryContext,
        cancel_token: Option<Arc<FfiCancelToken>>,
    ) -> Result<String, FfiError> {
        let spec: QuerySpec = serde_json::from_str(&query_spec_json)
            .map_err(|e| FfiError::invalid_json("query_spec_json", &e))?;
        let qctx = build_query_context(&ctx)?;
        let opts = build_query_options(cancel_token.as_deref());
        let page = self.query.query_page(&spec, &qctx, &opts)?;
        to_json_string(&page)
    }

    /// Executes a grouped [`AggregateSpec`] and returns [`skra_query::AggregateResult`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid JSON, cancellation, or query error.
    pub fn execute_aggregate_json(
        &self,
        agg_spec_json: String,
        ctx: FfiQueryContext,
        cancel_token: Option<Arc<FfiCancelToken>>,
    ) -> Result<String, FfiError> {
        let spec: AggregateSpec = serde_json::from_str(&agg_spec_json)
            .map_err(|e| FfiError::invalid_json("agg_spec_json", &e))?;
        let qctx = build_query_context(&ctx)?;
        let opts = build_query_options(cancel_token.as_deref());
        let result = self.query.query_aggregate(&spec, &qctx, &opts)?;
        to_json_string(&result)
    }

    /// Executes a unified BM25-ranked global FTS5 search across all active tables.
    ///
    /// # Errors
    /// Returns [`FfiError`] on cancellation, timeout, or query failure.
    pub fn global_search_json(
        &self,
        query_text: String,
        limit: u16,
        cancel_token: Option<Arc<FfiCancelToken>>,
    ) -> Result<String, FfiError> {
        let opts = build_query_options(cancel_token.as_deref());
        let hits = self.query.search_global(&query_text, limit, &opts)?;
        to_json_string(&hits)
    }

    /// Parses a locale-aware quick-filter string against `table_id` returning [`skra_query::ParsedQuery`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `table_id` or `ctx` is invalid or the table does not exist.
    pub fn parse_quick_filter_json(
        &self,
        table_id: String,
        input: String,
        ctx: FfiQueryContext,
    ) -> Result<String, FfiError> {
        let tid = parse_table_id(&table_id)?;
        let qctx = build_query_context(&ctx)?;
        let catalog = self.query.catalog_snapshot()?;
        if !catalog
            .tables
            .iter()
            .any(|t| t.id == tid && t.archived_at.is_none())
        {
            return Err(FfiError::coded(
                FfiErrorCode::TableNotFound,
                vec![FfiErrorParam::new("table_id", tid.to_string())],
                format!("table not found: {tid}"),
            ));
        }
        let parsed = parse_quick_filter(&catalog, tid, &input, &qctx);
        to_json_string(&parsed)
    }

    /// Parses a standalone EN/DE smart-date expression or range (`heute`, `diese woche`,
    /// `heute..+7d`, `30.12.2026`, etc.) into canonical ISO-8601 date bounds JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `ctx.today_iso` or `ctx.utc_offset_minutes` is invalid.
    pub fn parse_smart_date_json(
        &self,
        input: String,
        ctx: FfiQueryContext,
    ) -> Result<String, FfiError> {
        let qctx = build_query_context(&ctx)?;
        let result = match parse_smart_date(&input, &qctx) {
            Some((start, end)) => SmartDateResult {
                matched: true,
                start_iso: Some(start.to_string()),
                end_iso: Some(end.to_string()),
                is_range: start != end,
            },
            None => SmartDateResult {
                matched: false,
                start_iso: None,
                end_iso: None,
                is_range: false,
            },
        };
        to_json_string(&result)
    }

    /// Compiles a FileMaker-style [`FindFormRequest`] JSON into a [`skra_model::FilterExpr`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if JSON, context, table/column, or a find criterion is invalid.
    pub fn compile_find_form_json(
        &self,
        request_json: String,
        ctx: FfiQueryContext,
    ) -> Result<String, FfiError> {
        let req: FindFormRequest = serde_json::from_str(&request_json)
            .map_err(|e| FfiError::invalid_json("request_json", &e))?;
        let qctx = build_query_context(&ctx)?;
        let catalog = self.query.catalog_snapshot()?;
        let filter = compile_find_form_with_catalog(&req, &catalog, &qctx)?;
        to_json_string(&filter)
    }

    /// Executes a single typed mutation [`Command`] JSON atomically.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid JSON, validation failure, constraint violation, or I/O error.
    pub fn execute_command_json(&self, command_json: String) -> Result<String, FfiError> {
        let cmd: Command = serde_json::from_str(&command_json)
            .map_err(|e| FfiError::invalid_json("command_json", &e))?;
        let outcome = self.db.execute(cmd)?;
        to_json_string(&outcome)
    }

    /// Executes a bounded batch of [`Command`] JSON items atomically inside a single SQLite
    /// transaction with one unified `_skra_undo_log` entry and returns the outcomes plus updated
    /// logical `schema_version`.
    ///
    /// # Errors
    /// Returns [`FfiError`] if JSON is invalid, batch size exceeds the cap, or any command fails
    /// (rolling back the entire batch atomically).
    pub fn execute_commands_batch_json(
        &self,
        commands_json: String,
    ) -> Result<FfiCommandBatchResult, FfiError> {
        let commands: Vec<Command> = serde_json::from_str(&commands_json)
            .map_err(|e| FfiError::invalid_json("commands_json", &e))?;
        if commands.len() > MAX_COMMAND_BATCH_LEN {
            return Err(FfiError::invalid_input(
                "commands_json",
                "batch_too_large",
                format!(
                    "command batch length {} exceeds maximum {MAX_COMMAND_BATCH_LEN}",
                    commands.len()
                ),
            ));
        }
        let outcomes = self.db.execute_batch(&commands)?;
        let schema_version = self.query.catalog_snapshot()?.schema_version.0;
        let outcomes_json = to_json_string(&outcomes)?;
        Ok(FfiCommandBatchResult {
            outcomes_json,
            schema_version,
        })
    }

    /// Reverts the most recent undoable transaction and returns its [`CommandOutcome`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the undo stack is empty or rollback fails.
    pub fn undo_json(&self) -> Result<String, FfiError> {
        let outcome = self.db.execute(Command::Undo)?;
        to_json_string(&outcome)
    }

    /// Re-applies the most recently undone transaction and returns its [`CommandOutcome`] JSON.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the redo stack is empty or re-execution fails.
    pub fn redo_json(&self) -> Result<String, FfiError> {
        let outcome = self.db.execute(Command::Redo)?;
        to_json_string(&outcome)
    }

    /// Lists persisted table views (optionally filtered to `table_id`) as JSON from the cached catalog.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid `table_id` or catalog read failure.
    pub fn list_views_json(&self, table_id: Option<String>) -> Result<String, FfiError> {
        let tid = table_id.as_deref().map(parse_table_id).transpose()?;
        let catalog = self.query.catalog_snapshot()?;
        match tid {
            Some(tid) => {
                let filtered: Vec<&skra_model::ViewDef> =
                    catalog.views.iter().filter(|v| v.table_id == tid).collect();
                to_json_string(&filtered)
            }
            None => to_json_string(&catalog.views),
        }
    }

    /// Lists all persisted dashboards ordered by `(sort_order, created_at)` as JSON from the cached catalog.
    ///
    /// # Errors
    /// Returns [`FfiError`] on catalog read failure.
    pub fn list_dashboards_json(&self) -> Result<String, FfiError> {
        let catalog = self.query.catalog_snapshot()?;
        to_json_string(&catalog.dashboards)
    }

    /// Lists persisted import profiles (optionally filtered to `table_id`) as JSON from the cached catalog.
    ///
    /// # Errors
    /// Returns [`FfiError`] on invalid `table_id` or catalog read failure.
    pub fn list_import_profiles_json(&self, table_id: Option<String>) -> Result<String, FfiError> {
        let tid = table_id.as_deref().map(parse_table_id).transpose()?;
        let catalog = self.query.catalog_snapshot()?;
        match tid {
            Some(tid) => {
                let filtered: Vec<&skra_model::ImportProfileDef> = catalog
                    .import_profiles
                    .iter()
                    .filter(|p| p.table_id == tid)
                    .collect();
                to_json_string(&filtered)
            }
            None => to_json_string(&catalog.import_profiles),
        }
    }

    /// Evaluates a complete persisted dashboard into coarse-grained [`skra_render::DashboardRenderIr`]
    /// JSON with cooperative cancellation support.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `dashboard_id` is not found, cancelled, or JSON/context parsing fails.
    pub fn render_dashboard_json(
        &self,
        dashboard_id: String,
        interaction_state_json: String,
        viewport: FfiViewportClass,
        ctx: FfiQueryContext,
        cancel_token: Option<Arc<FfiCancelToken>>,
    ) -> Result<String, FfiError> {
        let did = parse_dashboard_id(&dashboard_id)?;
        let state: DashboardInteractionState = if interaction_state_json.trim().is_empty() {
            DashboardInteractionState::default()
        } else {
            serde_json::from_str(&interaction_state_json)
                .map_err(|e| FfiError::invalid_json("interaction_state_json", &e))?
        };
        let qctx = build_query_context(&ctx)?;
        let catalog = self.query.catalog_snapshot()?;
        let dashboard = catalog
            .dashboards
            .iter()
            .find(|d| d.id == did)
            .ok_or_else(|| {
                FfiError::coded(
                    FfiErrorCode::DashboardNotFound,
                    vec![FfiErrorParam::new("dashboard_id", did.to_string())],
                    format!("dashboard not found: {did}"),
                )
            })?;

        let opts = build_query_options(cancel_token.as_deref());
        let render = RenderEngine::new(&self.query);
        let ir = render.render_dashboard_with_options(
            dashboard,
            &state,
            viewport.into_model(),
            &qctx,
            &opts,
        )?;
        to_json_string(&ir)
    }

    /// Computes a live drag-and-drop move and/or resize layout preview without mutating persisted state.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the dashboard or widget does not exist or dimensions are invalid.
    #[allow(clippy::too_many_arguments)]
    pub fn preview_dashboard_layout_json(
        &self,
        dashboard_id: String,
        widget_id: String,
        target_x: u8,
        target_y: u32,
        new_w: Option<u8>,
        new_h: Option<u16>,
        viewport: FfiViewportClass,
    ) -> Result<String, FfiError> {
        let did = parse_dashboard_id(&dashboard_id)?;
        if let Some(w) = new_w
            && !(1..=skra_render::CANONICAL_GRID_COLUMNS).contains(&w)
        {
            return Err(FfiError::invalid_input(
                "new_w",
                "invalid_geometry",
                format!(
                    "widget width {w} must be within 1..={}",
                    skra_render::CANONICAL_GRID_COLUMNS
                ),
            ));
        }
        if new_h == Some(0) {
            return Err(FfiError::invalid_input(
                "new_h",
                "invalid_geometry",
                "widget height must be >= 1",
            ));
        }
        let catalog = self.query.catalog_snapshot()?;
        let dashboard = catalog
            .dashboards
            .iter()
            .find(|d| d.id == did)
            .ok_or_else(|| {
                FfiError::coded(
                    FfiErrorCode::DashboardNotFound,
                    vec![FfiErrorParam::new("dashboard_id", did.to_string())],
                    format!("dashboard not found: {did}"),
                )
            })?;

        let mut working_widgets = dashboard.config.widgets.clone();
        let canonical_result = match (new_w, new_h) {
            (Some(w), Some(h)) => {
                let resized = preview_widget_resize(&working_widgets, &widget_id, w, h)?;
                apply_placements(&mut working_widgets, &resized);
                preview_widget_move(&working_widgets, &widget_id, target_x, target_y)?
            }
            (Some(w), None) => {
                let orig_h = working_widgets
                    .iter()
                    .find(|item| item.id == widget_id)
                    .map(|item| item.rect.h)
                    .ok_or_else(|| {
                        FfiError::coded(
                            FfiErrorCode::NotFound,
                            vec![
                                FfiErrorParam::new("entity", "widget"),
                                FfiErrorParam::new("widget_id", widget_id.clone()),
                            ],
                            format!("widget not found: {widget_id}"),
                        )
                    })?;
                let resized = preview_widget_resize(&working_widgets, &widget_id, w, orig_h)?;
                apply_placements(&mut working_widgets, &resized);
                preview_widget_move(&working_widgets, &widget_id, target_x, target_y)?
            }
            (None, Some(h)) => {
                let orig_w = working_widgets
                    .iter()
                    .find(|item| item.id == widget_id)
                    .map(|item| item.rect.w)
                    .ok_or_else(|| {
                        FfiError::coded(
                            FfiErrorCode::NotFound,
                            vec![
                                FfiErrorParam::new("entity", "widget"),
                                FfiErrorParam::new("widget_id", widget_id.clone()),
                            ],
                            format!("widget not found: {widget_id}"),
                        )
                    })?;
                let resized = preview_widget_resize(&working_widgets, &widget_id, orig_w, h)?;
                apply_placements(&mut working_widgets, &resized);
                preview_widget_move(&working_widgets, &widget_id, target_x, target_y)?
            }
            (None, None) => preview_widget_move(&working_widgets, &widget_id, target_x, target_y)?,
        };

        let vp = viewport.into_model();
        let final_layout = if vp == ViewportClass::Expanded {
            canonical_result
        } else {
            apply_placements(&mut working_widgets, &canonical_result);
            reflow_for_viewport(&working_widgets, vp)
        };
        to_json_string(&final_layout)
    }

    /// Renders a serialized [`ChartScene`] deterministically into an XML-escaped SVG 1.1 document.
    ///
    /// # Errors
    /// Returns [`FfiError`] if `chart_scene_json` cannot be deserialized.
    pub fn render_chart_svg(
        &self,
        chart_scene_json: String,
        theme: FfiChartTheme,
    ) -> Result<String, FfiError> {
        let scene: ChartScene = serde_json::from_str(&chart_scene_json)
            .map_err(|e| FfiError::invalid_json("chart_scene_json", &e))?;
        Ok(render_chart_to_svg(&scene, &theme.into_palette()))
    }

    /// Streams a regular file at `file_path` in 64-KiB chunks into the content-addressed BLAKE3
    /// blob store, rejecting symlinks, directories, FIFOs, and payloads exceeding 64 MiB, and
    /// returns its 64-char hex hash.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the path is unsafe, exceeds the size cap, or storage fails.
    pub fn put_blob_from_path(
        &self,
        file_path: String,
        mime_type: String,
        original_name: Option<String>,
    ) -> Result<String, FfiError> {
        if file_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "file_path",
                "empty_path",
                "file_path cannot be empty",
            ));
        }
        if mime_type.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "mime_type",
                "empty_mime_type",
                "mime_type cannot be empty",
            ));
        }
        verify_regular_file_size(Path::new(&file_path), MAX_FFI_BLOB_BYTES)?;
        let meta = self
            .db
            .put_blob_from_file(&file_path, &mime_type, original_name.as_deref())?;
        Ok(meta.hash.to_hex())
    }

    /// Verifies and streams a stored blob identified by its 64-char BLAKE3 hex hash to
    /// `dest_path` in 64-KiB chunks with atomic rename.
    ///
    /// # Errors
    /// Returns [`FfiError`] if the hash is invalid/missing/corrupted or `dest_path` is unsafe.
    pub fn export_blob_to_path(&self, hash_hex: String, dest_path: String) -> Result<(), FfiError> {
        if dest_path.trim().is_empty() {
            return Err(FfiError::invalid_input(
                "dest_path",
                "empty_path",
                "dest_path cannot be empty",
            ));
        }
        let hash: BlobHash = hash_hex.trim().parse()?;
        let _meta = self.db.export_blob_to_file(hash, &dest_path)?;
        Ok(())
    }

    /// Runs mark-and-sweep garbage collection for unreferenced blobs and returns reclaimed bytes.
    ///
    /// # Errors
    /// Returns [`FfiError`] on SQLite or filesystem failure.
    pub fn gc_blobs(&self) -> Result<u64, FfiError> {
        let report = self.db.gc_blobs(0)?;
        Ok(report.reclaimed_bytes)
    }
}

fn apply_placements(
    widgets: &mut [skra_model::DashboardWidget],
    layout: &skra_render::GridLayoutResult,
) {
    for placed in &layout.placements {
        if let Some(widget) = widgets.iter_mut().find(|w| w.id == placed.widget_id) {
            widget.rect = placed.rect;
        }
    }
}

pub(crate) fn to_json_string<T: Serialize + ?Sized>(val: &T) -> Result<String, FfiError> {
    serde_json::to_string(val).map_err(FfiError::from)
}

pub(crate) fn parse_table_id(raw: &str) -> Result<TableId, FfiError> {
    raw.trim().parse::<TableId>().map_err(FfiError::from)
}

fn parse_dashboard_id(raw: &str) -> Result<DashboardId, FfiError> {
    raw.trim().parse::<DashboardId>().map_err(FfiError::from)
}

pub(crate) fn current_utc_ms() -> i64 {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

pub(crate) fn build_query_context(ctx: &FfiQueryContext) -> Result<QueryContext, FfiError> {
    let today: IsoDate = ctx.today_iso.trim().parse()?;
    if !(MIN_UTC_OFFSET_MINUTES..=MAX_UTC_OFFSET_MINUTES).contains(&ctx.utc_offset_minutes) {
        return Err(FfiError::invalid_input(
            "utc_offset_minutes",
            "utc_offset_out_of_range",
            format!(
                "utc_offset_minutes {} must be within {MIN_UTC_OFFSET_MINUTES}..={MAX_UTC_OFFSET_MINUTES}",
                ctx.utc_offset_minutes
            ),
        ));
    }
    let offset_i16 = i16::try_from(ctx.utc_offset_minutes).map_err(|_| {
        FfiError::invalid_input(
            "utc_offset_minutes",
            "utc_offset_out_of_range",
            format!(
                "utc_offset_minutes {} out of i16 range",
                ctx.utc_offset_minutes
            ),
        )
    })?;
    let now_ms = ctx.now_utc_ms.unwrap_or_else(current_utc_ms);
    Ok(QueryContext::new(
        now_ms,
        today,
        offset_i16,
        ctx.locale.into_model(),
    ))
}

fn build_query_options(cancel_token: Option<&FfiCancelToken>) -> QueryOptions {
    QueryOptions {
        cancel_token: cancel_token.map(FfiCancelToken::to_query_token),
        ..QueryOptions::default()
    }
}
