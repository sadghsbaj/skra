//! Unified Action Bus dispatcher routing every Manual UI, AI/BYOK, CLI, Local IPC,
//! MCP `stdio`, opt-in HTTP, and Android Intent request through a single policy,
//! idempotency, dry-run, optimistic-concurrency, and audit pipeline.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde_json::{Value, json};
use skra_model::{AuditOutcome, Command, PaginationSpec, QueryContext, SchemaOp, TableId, TxId};
use skra_query::{QueryCancelToken, QueryEngine, QueryOptions};
use skra_render::RenderEngine;
use skra_script::{ScriptCancelToken, generate_typescript_defs};
use skra_storage::Database;
use skra_storage::schema_v6::DEFAULT_IDEMPOTENCY_TTL_MS;
use uuid::Uuid;

use crate::dispatcher_helpers::{
    audit_error_summary, elapsed_ms, parse_empty_or_payload, resolve_request_id,
    sanitize_audit_text, validate_optional_idempotency_key, wall_clock_now_ms,
};
pub(crate) use crate::dispatcher_helpers::{parse_payload, to_json_value};

use crate::envelope::{
    ApiWarning, CallerIdentity, IdempotencyMeta, IdempotencyStatus, PROTOCOL_VERSION,
    RequestEnvelope, ResponseEnvelope, ResponseMeta, SUPPORTED_PROTOCOL_VERSIONS,
};
use crate::error::{ApiError, ApiErrorCode};
use crate::manifest::{generate_actions_manifest, generate_table_json_schema};
use crate::palette::{PaletteQuery, search_palette_with_engine};
use crate::payloads::{
    BlobGcPayload, BlobMetaPayload, ChangesSincePayload, DashboardGetPayload,
    DashboardRenderPayload, EmptyPayload, LimitPayload, OptionalTablePayload,
    RecordAggregatePayload, RecordFindFormPayload, RecordGetPayload, RecordIdPayload,
    RecordInsertPayload, RecordQueryPayload, RecordSearchPayload, RecordUpdatePayload,
    RelationLinkPayload, RelationListLinksPayload, RelationUnlinkPayload, TableRefPayload,
    ViewGetPayload,
};
use crate::policy::{
    ApprovalGrant, BlastRadiusConfig, BlastRadiusTracker, canonical_json_hash, check_action_policy,
    check_aggregate_spec_scope, check_dashboard_scope, check_find_form_scope,
    check_query_spec_scope, check_relation_values_scope, check_schema_op_preview_scope,
    check_table_read, check_table_write, dashboard_readable_by_scope, filter_catalog_for_scope,
};
use crate::registry::{ActionId, RiskTier};
use crate::resolver::CatalogResolver;

/// Maximum composable steps allowed in a single `batch.execute` request.
pub const MAX_BATCH_STEPS: usize = 1_000;

/// Per-request cooperative cancellation options for [`ActionDispatcher::dispatch_with_options`].
#[derive(Clone, Debug, Default)]
pub struct DispatchOptions {
    /// Optional cooperative cancellation token forwarded to `skra-query` executions.
    pub query_cancel: Option<QueryCancelToken>,
    /// Optional cooperative cancellation token forwarded to `skra-script` action executions.
    pub script_cancel: Option<ScriptCancelToken>,
}

pub(crate) enum DbHandle<'a> {
    Borrowed(&'a Database),
    Shared(Arc<Database>),
}

impl DbHandle<'_> {
    pub(crate) fn as_ref(&self) -> &Database {
        match self {
            Self::Borrowed(db) => db,
            Self::Shared(db) => db.as_ref(),
        }
    }
}

impl Deref for DbHandle<'_> {
    type Target = Database;

    fn deref(&self) -> &Self::Target {
        self.as_ref()
    }
}

/// Single-source-of-truth dispatcher for every Skra Action Bus surface.
pub struct ActionDispatcher<'a> {
    pub(crate) db: DbHandle<'a>,
    query_engine: QueryEngine<'a>,
    pub(crate) tracker: BlastRadiusTracker,
    idempotency_lock: Mutex<()>,
}

pub(crate) struct ExecOutcome {
    pub(crate) data: Value,
    pub(crate) warnings: Vec<ApiWarning>,
    pub(crate) target_table: Option<TableId>,
    pub(crate) affected_rows: u64,
    pub(crate) tx_id: Option<TxId>,
    pub(crate) dry_run_executed: bool,
}

impl ExecOutcome {
    fn read(data: Value) -> Self {
        Self {
            data,
            warnings: Vec::new(),
            target_table: None,
            affected_rows: 0,
            tx_id: None,
            dry_run_executed: false,
        }
    }
}

impl<'a> ActionDispatcher<'a> {
    /// Creates a new [`ActionDispatcher`] attached to `db` with default blast-radius budgets.
    #[must_use]
    pub fn new(db: &'a Database) -> Self {
        Self {
            db: DbHandle::Borrowed(db),
            query_engine: QueryEngine::new(db),
            tracker: BlastRadiusTracker::default(),
            idempotency_lock: Mutex::new(()),
        }
    }

    /// Creates a new [`ActionDispatcher`] with custom [`BlastRadiusConfig`].
    #[must_use]
    pub fn with_blast_radius(db: &'a Database, config: BlastRadiusConfig) -> Self {
        Self {
            db: DbHandle::Borrowed(db),
            query_engine: QueryEngine::new(db),
            tracker: BlastRadiusTracker::new(config),
            idempotency_lock: Mutex::new(()),
        }
    }

    /// Creates a `'static` [`ActionDispatcher`] sharing an [`Arc<Database>`] handle with
    /// default blast-radius budgets and a persistent pooled [`QueryEngine`].
    #[must_use]
    pub fn from_arc(db: Arc<Database>) -> ActionDispatcher<'static> {
        let query_engine = QueryEngine::from_arc(Arc::clone(&db));
        ActionDispatcher {
            db: DbHandle::Shared(db),
            query_engine,
            tracker: BlastRadiusTracker::default(),
            idempotency_lock: Mutex::new(()),
        }
    }

    /// Creates a `'static` [`ActionDispatcher`] sharing an [`Arc<Database>`] handle with
    /// custom [`BlastRadiusConfig`] and a persistent pooled [`QueryEngine`].
    #[must_use]
    pub fn from_arc_with_blast_radius(
        db: Arc<Database>,
        config: BlastRadiusConfig,
    ) -> ActionDispatcher<'static> {
        let query_engine = QueryEngine::from_arc(Arc::clone(&db));
        ActionDispatcher {
            db: DbHandle::Shared(db),
            query_engine,
            tracker: BlastRadiusTracker::new(config),
            idempotency_lock: Mutex::new(()),
        }
    }

    /// Registers a single-use human Tier-2 [`ApprovalGrant`] for a specific `plan_hash`.
    pub fn register_approval_grant(&self, grant: ApprovalGrant) {
        self.tracker.register_grant(grant);
    }

    /// Dispatches a [`RequestEnvelope`] under trusted transport `identity` and returns a
    /// canonical [`ResponseEnvelope`].
    pub fn dispatch(
        &self,
        identity: &CallerIdentity,
        request: RequestEnvelope,
    ) -> ResponseEnvelope {
        self.dispatch_with_options(identity, request, &DispatchOptions::default())
    }

    /// Dispatches a [`RequestEnvelope`] under trusted transport `identity` with explicit
    /// cooperative cancellation [`DispatchOptions`].
    #[allow(clippy::too_many_lines)]
    pub fn dispatch_with_options(
        &self,
        identity: &CallerIdentity,
        request: RequestEnvelope,
        options: &DispatchOptions,
    ) -> ResponseEnvelope {
        let start = Instant::now();
        let request_id = match resolve_request_id(request.request_id.as_deref()) {
            Ok(id) => id,
            Err(err) => {
                return self.error_response(Uuid::now_v7().to_string(), err, false, None, start);
            }
        };

        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&request.api_version.as_str()) {
            let err = ApiError::new(
                ApiErrorCode::UnsupportedProtocol,
                format!("unsupported api_version `{}`", request.api_version),
            )
            .with_param("api_version", request.api_version);
            return self.error_response(request_id, err, request.dry_run, None, start);
        }

        let Some(action) = ActionId::from_id(&request.action) else {
            let err = ApiError::new(
                ApiErrorCode::UnknownAction,
                format!("unknown action `{}`", request.action),
            )
            .with_param("action", request.action);
            return self.error_response(request_id, err, request.dry_run, None, start);
        };

        let meta = action.meta();
        if request.dry_run && !meta.supports_dry_run {
            let err = ApiError::new(
                ApiErrorCode::InvalidInput,
                format!("action `{}` does not support `dry_run: true`", meta.id),
            )
            .with_param("action", meta.id);
            return self.error_response(request_id, err, true, None, start);
        }

        let idempotency_key =
            match validate_optional_idempotency_key(request.idempotency_key.as_deref()) {
                Ok(k) => k,
                Err(err) => {
                    return self.error_response(request_id, err, request.dry_run, None, start);
                }
            };

        // Enforce baseline action tier & scope policy before reading or mutating.
        if let Err(err) = check_action_policy(identity, action) {
            let err_summary = audit_error_summary(&err);
            self.record_audit(
                identity,
                meta.id,
                None,
                0,
                None,
                AuditOutcome::Denied,
                &err_summary,
            );
            return self.error_response(request_id, err, request.dry_run, None, start);
        }

        let is_mutating = meta.risk != RiskTier::Read;
        let scope_key = format!("{}:{}", identity.kind.as_tag(), identity.id);
        let request_hash = if is_mutating && !request.dry_run && idempotency_key.is_some() {
            let hash_doc = json!({
                "api_version": &request.api_version,
                "action": meta.id,
                "preconditions": &request.preconditions,
                "payload": &request.payload,
            });
            Some(canonical_json_hash(&hash_doc))
        } else {
            None
        };

        // Serialize in-flight idempotent mutations on this dispatcher to eliminate lookup/store TOCTOU.
        let _idem_guard = if request_hash.is_some() {
            if let Ok(g) = self.idempotency_lock.lock() {
                Some(g)
            } else {
                let err = ApiError::new(
                    ApiErrorCode::LockedRetryable,
                    "idempotency serializer unavailable",
                );
                return self.error_response(request_id, err, false, None, start);
            }
        } else {
            None
        };

        // Check idempotency cache for retry-safe mutations.
        if let (Some(key), Some(hash)) = (idempotency_key, request_hash.as_ref()) {
            match self.db.lookup_idempotency(&scope_key, key, hash) {
                Ok(Some(cached_json)) => {
                    if let Ok(mut replayed) = serde_json::from_str::<ResponseEnvelope>(&cached_json)
                    {
                        replayed.request_id = request_id;
                        if let Some(ref mut rm) = replayed.meta {
                            rm.idempotency = Some(IdempotencyMeta {
                                key: key.to_owned(),
                                status: IdempotencyStatus::Replayed,
                            });
                            rm.duration_ms = elapsed_ms(start);
                        }
                        return replayed;
                    }
                    let err = ApiError::new(
                        ApiErrorCode::CorruptedDatabase,
                        "cached idempotency response JSON is corrupted",
                    );
                    return self.error_response(request_id, err, false, None, start);
                }
                Ok(None) => {}
                Err(storage_err) => {
                    let err = ApiError::from(storage_err);
                    return self.error_response(request_id, err, false, None, start);
                }
            }
        }

        // Security policy clocks ALWAYS use trusted server wall-clock time (never caller-supplied timestamps!).
        let server_now_ms = wall_clock_now_ms();
        let query_now_ms = request.caller_context.now_utc_ms.unwrap_or(server_now_ms);
        let qctx = request
            .caller_context
            .to_query_context(&self.db.manifest().default_locale, query_now_ms);

        let result = self.execute_action(identity, action, &request, &qctx, server_now_ms, options);

        match result {
            Ok(exec) => {
                if is_mutating {
                    let outcome = if exec.dry_run_executed {
                        AuditOutcome::RolledBack
                    } else {
                        AuditOutcome::Ok
                    };
                    let safe_reason = request
                        .caller_context
                        .reason
                        .as_deref()
                        .map(sanitize_audit_text);
                    let summary = json!({
                        "action": meta.id,
                        "dry_run": exec.dry_run_executed,
                        "affected_rows": exec.affected_rows,
                        "reason": safe_reason,
                    })
                    .to_string();
                    self.record_audit(
                        identity,
                        meta.id,
                        exec.target_table,
                        exec.affected_rows,
                        exec.tx_id,
                        outcome,
                        &summary,
                    );
                    if !exec.dry_run_executed {
                        self.tracker
                            .record_committed(identity, exec.affected_rows, server_now_ms);
                    }
                }

                let idem_meta = idempotency_key.map(|k| IdempotencyMeta {
                    key: k.to_owned(),
                    status: if is_mutating && !request.dry_run {
                        IdempotencyStatus::Executed
                    } else {
                        IdempotencyStatus::NotApplicable
                    },
                });
                let mut warnings = exec.warnings;
                let mut response = ResponseEnvelope {
                    api_version: PROTOCOL_VERSION.to_owned(),
                    request_id,
                    ok: true,
                    data: Some(exec.data),
                    error: None,
                    warnings: Vec::new(),
                    meta: Some(self.build_meta(request.dry_run, idem_meta, start)),
                };

                if let (Some(key), Some(hash)) = (idempotency_key, request_hash.as_ref())
                    && let Ok(serialized) = serde_json::to_string(&response)
                    && let Err(e) = self.db.store_idempotency(
                        &scope_key,
                        key,
                        meta.id,
                        hash,
                        &serialized,
                        DEFAULT_IDEMPOTENCY_TTL_MS,
                    )
                {
                    warnings.push(ApiWarning {
                        code: "SKRA_IDEMPOTENCY_PERSIST_WARNING".to_owned(),
                        message: format!("failed caching idempotency record: {e}"),
                        params: BTreeMap::new(),
                    });
                }
                response.warnings = warnings;

                response
            }
            Err(err) => {
                if is_mutating
                    || matches!(
                        err.code,
                        ApiErrorCode::PermissionDenied
                            | ApiErrorCode::ReadOnlyMode
                            | ApiErrorCode::ApprovalRequired
                            | ApiErrorCode::BlastRadiusExceeded
                    )
                {
                    let audit_outcome = match err.code {
                        ApiErrorCode::ApprovalRequired => AuditOutcome::ApprovalRequired,
                        ApiErrorCode::BlastRadiusExceeded => AuditOutcome::CircuitTripped,
                        ApiErrorCode::PermissionDenied
                        | ApiErrorCode::ReadOnlyMode
                        | ApiErrorCode::UntrustedScript => AuditOutcome::Denied,
                        _ => AuditOutcome::RolledBack,
                    };
                    let err_summary = audit_error_summary(&err);
                    self.record_audit(
                        identity,
                        meta.id,
                        None,
                        0,
                        None,
                        audit_outcome,
                        &err_summary,
                    );
                }
                self.error_response(request_id, err, request.dry_run, None, start)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn execute_action(
        &self,
        identity: &CallerIdentity,
        action: ActionId,
        request: &RequestEnvelope,
        qctx: &QueryContext,
        now_ms: i64,
        options: &DispatchOptions,
    ) -> Result<ExecOutcome, ApiError> {
        match action {
            ActionId::SystemCapabilities => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let mut manifest = generate_actions_manifest();
                if let Value::Object(ref mut map) = manifest {
                    map.insert("max_batch_steps".to_owned(), json!(MAX_BATCH_STEPS));
                    map.insert("max_page_size".to_owned(), json!(skra_model::MAX_PAGE_SIZE));
                }
                Ok(ExecOutcome::read(manifest))
            }
            ActionId::DbInfo => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                Ok(ExecOutcome::read(json!({
                    "manifest": self.db.manifest(),
                    "engine_format_version": skra_storage::CATALOG_SCHEMA_VERSION.0,
                })))
            }
            ActionId::DbStats => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let stats = self.db.stats()?;
                Ok(ExecOutcome::read(to_json_value(&stats)?))
            }
            ActionId::DbMigrations => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let migrations = self.db.list_migrations()?;
                Ok(ExecOutcome::read(json!({ "migrations": migrations })))
            }
            ActionId::SchemaCatalog => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let filtered = filter_catalog_for_scope(identity, &catalog);
                Ok(ExecOutcome::read(to_json_value(&filtered)?))
            }
            ActionId::SchemaDts => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let filtered = filter_catalog_for_scope(identity, &catalog);
                let dts = generate_typescript_defs(&filtered);
                Ok(ExecOutcome::read(json!({ "dts": dts })))
            }
            ActionId::SchemaDump => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                if !matches!(
                    identity.scope,
                    crate::envelope::EffectiveScope::Full
                        | crate::envelope::EffectiveScope::ReadOnlyAll
                ) {
                    return Err(ApiError::new(
                        ApiErrorCode::PermissionDenied,
                        "schema.dump requires full read scope",
                    ));
                }
                let dump = self.db.export_schema_dump()?;
                Ok(ExecOutcome::read(to_json_value(&dump)?))
            }
            ActionId::SchemaJsonSchema => {
                let p: TableRefPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let table = CatalogResolver::new(&catalog).resolve_table(&p.table)?;
                check_table_read(identity, table.id)?;
                let schema = generate_table_json_schema(&catalog, table.id)?;
                Ok(ExecOutcome::read(schema))
            }
            ActionId::SchemaPreview => {
                let op: SchemaOp = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                check_schema_op_preview_scope(identity, &catalog, &op)?;
                let impact = self.db.preview_schema_op(&op)?;
                Ok(ExecOutcome::read(to_json_value(&impact)?))
            }
            // All 29 SchemaOp mutations route through one unified, policy-checked path.
            ActionId::SchemaCreateTable
            | ActionId::SchemaRenameTableDisplay
            | ActionId::SchemaRenameTableApi
            | ActionId::SchemaArchiveTable
            | ActionId::SchemaRestoreTable
            | ActionId::SchemaPurgeTable
            | ActionId::SchemaAddColumn
            | ActionId::SchemaRenameColumnDisplay
            | ActionId::SchemaRenameColumnApi
            | ActionId::SchemaUpdateColumnConfig
            | ActionId::SchemaUpdateColumnConstraints
            | ActionId::SchemaChangeColumnType
            | ActionId::SchemaReorderColumns
            | ActionId::SchemaArchiveColumn
            | ActionId::SchemaRestoreColumn
            | ActionId::SchemaPurgeColumn
            | ActionId::SchemaCreateRelation
            | ActionId::SchemaUpdateRelationOnDelete
            | ActionId::SchemaArchiveRelation
            | ActionId::ViewUpsert
            | ActionId::ViewDelete
            | ActionId::DashboardUpsert
            | ActionId::DashboardDelete
            | ActionId::ScriptCreate
            | ActionId::ScriptUpdate
            | ActionId::ScriptSetTrust
            | ActionId::ScriptArchive
            | ActionId::ImportProfileUpsert
            | ActionId::ImportProfileDelete => {
                self.dispatch_schema_op(identity, action, request, now_ms)
            }

            ActionId::RecordGet => {
                let p: RecordGetPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let table = CatalogResolver::new(&catalog).resolve_table(&p.table)?;
                check_table_read(identity, table.id)?;
                let rec = self
                    .db
                    .get_record(table.id, p.record_id, p.include_deleted)?
                    .ok_or_else(|| {
                        ApiError::new(
                            ApiErrorCode::RecordNotFound,
                            format!(
                                "record {} not found in table `{}`",
                                p.record_id,
                                table.api_name.as_str()
                            ),
                        )
                    })?;
                Ok(ExecOutcome::read(json!({ "record": rec })))
            }
            ActionId::RecordQuery => {
                let p: RecordQueryPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                check_query_spec_scope(identity, &catalog, &p.spec)?;
                let opts = QueryOptions {
                    timeout_ms: p.timeout_ms.unwrap_or(2_000),
                    cancel_token: options.query_cancel.clone(),
                };
                let page = self.query_engine.query_page(&p.spec, qctx, &opts)?;
                Ok(ExecOutcome::read(to_json_value(&page)?))
            }
            ActionId::RecordAggregate => {
                let p: RecordAggregatePayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                check_aggregate_spec_scope(identity, &catalog, &p.spec)?;
                let opts = QueryOptions {
                    timeout_ms: p.timeout_ms.unwrap_or(2_000),
                    cancel_token: options.query_cancel.clone(),
                };
                let agg = self.query_engine.query_aggregate(&p.spec, qctx, &opts)?;
                Ok(ExecOutcome::read(to_json_value(&agg)?))
            }
            ActionId::RecordSearch => {
                let p: RecordSearchPayload = parse_payload(&request.payload)?;
                let lim = u16::try_from(p.limit.clamp(1, 200)).unwrap_or(25);
                let opts = QueryOptions {
                    cancel_token: options.query_cancel.clone(),
                    ..QueryOptions::default()
                };
                let hits = self.query_engine.search_global(&p.query, lim, &opts)?;
                let filtered: Vec<_> = hits
                    .into_iter()
                    .filter(|h| identity.scope.can_read_table(h.table_id))
                    .collect();
                Ok(ExecOutcome::read(json!({ "hits": filtered })))
            }
            ActionId::RecordFindForm => {
                let p: RecordFindFormPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                check_find_form_scope(identity, &catalog, &p.request)?;
                let opts = QueryOptions {
                    cancel_token: options.query_cancel.clone(),
                    ..QueryOptions::default()
                };
                let page = self.query_engine.execute_find_form(
                    &p.request,
                    Vec::new(),
                    PaginationSpec::default(),
                    qctx,
                    &opts,
                )?;
                Ok(ExecOutcome::read(to_json_value(&page)?))
            }
            ActionId::RecordInsert => {
                let p: RecordInsertPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let resolver = CatalogResolver::new(&catalog);
                let table = resolver.resolve_table(&p.table)?;
                check_table_write(identity, table.id)?;
                let values = resolver.resolve_record_values(table.id, &p.values)?;
                check_relation_values_scope(identity, &catalog, table.id, &values)?;
                let cmd = Command::InsertRecord {
                    table_id: table.id,
                    record_id: p.record_id,
                    values,
                };
                self.dispatch_record_command(
                    identity, action, request, &catalog, table.id, cmd, now_ms,
                )
            }
            ActionId::RecordUpdate => {
                let p: RecordUpdatePayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let resolver = CatalogResolver::new(&catalog);
                let table = resolver.resolve_table(&p.table)?;
                check_table_write(identity, table.id)?;
                let patch = resolver.resolve_record_values(table.id, &p.patch)?;
                check_relation_values_scope(identity, &catalog, table.id, &patch)?;
                let cmd = Command::UpdateRecord {
                    table_id: table.id,
                    record_id: p.record_id,
                    patch,
                };
                self.dispatch_record_command(
                    identity, action, request, &catalog, table.id, cmd, now_ms,
                )
            }
            ActionId::RecordUpsert => self.dispatch_record_upsert(identity, request, now_ms),
            ActionId::RecordSoftDelete => {
                let p: RecordIdPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let table = CatalogResolver::new(&catalog).resolve_table(&p.table)?;
                check_table_write(identity, table.id)?;
                let cmd = Command::SoftDeleteRecord {
                    table_id: table.id,
                    record_id: p.record_id,
                };
                self.dispatch_record_command(
                    identity, action, request, &catalog, table.id, cmd, now_ms,
                )
            }
            ActionId::RecordRestore => {
                let p: RecordIdPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let table = CatalogResolver::new(&catalog).resolve_table(&p.table)?;
                check_table_write(identity, table.id)?;
                let cmd = Command::RestoreRecord {
                    table_id: table.id,
                    record_id: p.record_id,
                };
                self.dispatch_record_command(
                    identity, action, request, &catalog, table.id, cmd, now_ms,
                )
            }
            ActionId::RelationLink => {
                let p: RelationLinkPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let resolver = CatalogResolver::new(&catalog);
                let src_tbl = p
                    .source_table
                    .as_ref()
                    .map(|t| resolver.resolve_table(t).map(|d| d.id))
                    .transpose()?;
                let rel = resolver.resolve_relation(src_tbl, &p.relation)?;
                check_table_write(identity, rel.source_table_id)?;
                check_table_read(identity, rel.target_table_id)?;
                let cmd = Command::LinkRecords {
                    relation_id: rel.id,
                    source_id: p.source_id,
                    target_id: p.target_id,
                    sort_order: p.sort_order,
                };
                self.dispatch_record_command(
                    identity,
                    action,
                    request,
                    &catalog,
                    rel.source_table_id,
                    cmd,
                    now_ms,
                )
            }
            ActionId::RelationUnlink => {
                let p: RelationUnlinkPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let resolver = CatalogResolver::new(&catalog);
                let src_tbl = p
                    .source_table
                    .as_ref()
                    .map(|t| resolver.resolve_table(t).map(|d| d.id))
                    .transpose()?;
                let rel = resolver.resolve_relation(src_tbl, &p.relation)?;
                check_table_write(identity, rel.source_table_id)?;
                check_table_read(identity, rel.target_table_id)?;
                let cmd = Command::UnlinkRecords {
                    relation_id: rel.id,
                    source_id: p.source_id,
                    target_id: p.target_id,
                };
                self.dispatch_record_command(
                    identity,
                    action,
                    request,
                    &catalog,
                    rel.source_table_id,
                    cmd,
                    now_ms,
                )
            }
            ActionId::RelationListLinks => {
                let p: RelationListLinksPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let resolver = CatalogResolver::new(&catalog);
                let src_tbl = p
                    .source_table
                    .as_ref()
                    .map(|t| resolver.resolve_table(t).map(|d| d.id))
                    .transpose()?;
                let rel = resolver.resolve_relation(src_tbl, &p.relation)?;
                check_table_read(identity, rel.source_table_id)?;
                check_table_read(identity, rel.target_table_id)?;
                let targets = self.db.list_linked_targets(rel.id, p.source_id)?;
                Ok(ExecOutcome::read(json!({ "target_ids": targets })))
            }
            ActionId::BatchExecute => self.dispatch_batch(identity, action, request, now_ms),
            ActionId::IssuesList => {
                let p: OptionalTablePayload = parse_empty_or_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let tid = p
                    .table
                    .as_ref()
                    .map(|t| {
                        CatalogResolver::new(&catalog)
                            .resolve_table(t)
                            .map(|d| d.id)
                    })
                    .transpose()?;
                if let Some(t) = tid {
                    check_table_read(identity, t)?;
                }
                let issues: Vec<_> = self
                    .db
                    .list_cell_issues(tid)?
                    .into_iter()
                    .filter(|i| identity.scope.can_read_table(i.table_id))
                    .collect();
                Ok(ExecOutcome::read(json!({ "issues": issues })))
            }
            ActionId::ViewList => {
                let p: OptionalTablePayload = parse_empty_or_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let tid = p
                    .table
                    .as_ref()
                    .map(|t| {
                        CatalogResolver::new(&catalog)
                            .resolve_table(t)
                            .map(|d| d.id)
                    })
                    .transpose()?;
                if let Some(t) = tid {
                    check_table_read(identity, t)?;
                }
                let views: Vec<_> = self
                    .db
                    .list_views(tid)?
                    .into_iter()
                    .filter(|v| identity.scope.can_read_table(v.table_id))
                    .collect();
                Ok(ExecOutcome::read(json!({ "views": views })))
            }
            ActionId::ViewGet => {
                let p: ViewGetPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let scoped_cat = filter_catalog_for_scope(identity, &catalog);
                let resolver = CatalogResolver::new(&scoped_cat);
                let tid = p
                    .table
                    .as_ref()
                    .map(|t| resolver.resolve_table(t).map(|d| d.id))
                    .transpose()?;
                let view = resolver.resolve_view(tid, &p.view)?;
                check_table_read(identity, view.table_id)?;
                Ok(ExecOutcome::read(json!({ "view": view })))
            }
            ActionId::DashboardList => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let dashboards: Vec<_> = catalog
                    .dashboards
                    .iter()
                    .filter(|d| dashboard_readable_by_scope(identity, &catalog, d))
                    .cloned()
                    .collect();
                Ok(ExecOutcome::read(json!({ "dashboards": dashboards })))
            }
            ActionId::DashboardGet => {
                let p: DashboardGetPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let dash = CatalogResolver::new(&catalog).resolve_dashboard(&p.dashboard)?;
                check_dashboard_scope(identity, &catalog, dash)?;
                Ok(ExecOutcome::read(json!({ "dashboard": dash })))
            }
            ActionId::DashboardRender => {
                let p: DashboardRenderPayload = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let dash = CatalogResolver::new(&catalog).resolve_dashboard(&p.dashboard)?;
                check_dashboard_scope(identity, &catalog, dash)?;
                let opts = QueryOptions {
                    cancel_token: options.query_cancel.clone(),
                    ..QueryOptions::default()
                };
                let re = RenderEngine::new(&self.query_engine);
                let ir = re
                    .render_dashboard_with_options(dash, &p.state, p.viewport, qctx, &opts)
                    .map_err(ApiError::from)?;
                Ok(ExecOutcome::read(to_json_value(&ir)?))
            }
            ActionId::ScriptRun => self.dispatch_script_run(
                identity,
                action,
                request,
                qctx,
                now_ms,
                options.script_cancel.as_ref(),
            ),
            ActionId::BlobMeta => {
                if !matches!(
                    identity.scope,
                    crate::envelope::EffectiveScope::Full
                        | crate::envelope::EffectiveScope::ReadOnlyAll
                ) {
                    return Err(ApiError::new(
                        ApiErrorCode::PermissionDenied,
                        "blob.meta requires full read scope",
                    ));
                }
                let p: BlobMetaPayload = parse_payload(&request.payload)?;
                let meta = self.db.get_blob_meta(p.hash)?.ok_or_else(|| {
                    ApiError::new(
                        ApiErrorCode::BlobNotFound,
                        format!("blob not found: {}", p.hash),
                    )
                })?;
                Ok(ExecOutcome::read(to_json_value(&meta)?))
            }
            ActionId::BlobGc => {
                let p: BlobGcPayload = parse_empty_or_payload(&request.payload)?;
                let report = self.db.gc_blobs(p.grace_period_ms)?;
                Ok(ExecOutcome {
                    data: to_json_value(&report)?,
                    warnings: Vec::new(),
                    target_table: None,
                    affected_rows: report.removed_catalog_entries,
                    tx_id: None,
                    dry_run_executed: false,
                })
            }
            ActionId::HistoryStatus => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let status = self.db.undo_status()?;
                Ok(ExecOutcome::read(to_json_value(&status)?))
            }
            ActionId::HistoryList => {
                let p: LimitPayload = parse_empty_or_payload(&request.payload)?;
                let mut entries = self.db.list_undo_entries(p.limit)?;
                if matches!(
                    identity.scope,
                    crate::envelope::EffectiveScope::Scoped { .. }
                ) {
                    entries
                        .retain(|e| e.caller_kind == identity.kind && e.caller_id == identity.id);
                }
                Ok(ExecOutcome::read(json!({ "entries": entries })))
            }
            ActionId::HistoryUndo => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let outcome = self.db.execute(Command::Undo)?;
                Ok(ExecOutcome {
                    data: json!({ "outcome": outcome }),
                    warnings: Vec::new(),
                    target_table: outcome.table_id,
                    affected_rows: 1,
                    tx_id: outcome.tx_id,
                    dry_run_executed: false,
                })
            }
            ActionId::HistoryRedo => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let outcome = self.db.execute(Command::Redo)?;
                Ok(ExecOutcome {
                    data: json!({ "outcome": outcome }),
                    warnings: Vec::new(),
                    target_table: outcome.table_id,
                    affected_rows: 1,
                    tx_id: outcome.tx_id,
                    dry_run_executed: false,
                })
            }
            ActionId::HistoryUndoOwnTx => self.dispatch_undo_own_tx(identity, request, now_ms),
            ActionId::AuditList => {
                let p: LimitPayload = parse_empty_or_payload(&request.payload)?;
                let mut entries = self.db.list_audit_log(p.limit)?;
                if matches!(
                    identity.scope,
                    crate::envelope::EffectiveScope::Scoped { .. }
                ) {
                    entries.retain(|e| {
                        e.caller_kind == identity.kind
                            && e.caller_id == identity.id
                            && e.target_table
                                .is_none_or(|t| identity.scope.can_read_table(t))
                    });
                }
                Ok(ExecOutcome::read(json!({ "entries": entries })))
            }
            ActionId::MaintenanceVerify => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let report = self.db.verify()?;
                Ok(ExecOutcome::read(to_json_value(&report)?))
            }
            ActionId::MaintenanceWalCheckpoint => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                let (busy, log_frames, checkpointed_frames) = self.db.wal_checkpoint_truncate()?;
                Ok(ExecOutcome {
                    data: json!({
                        "busy": busy,
                        "log_frames": log_frames,
                        "checkpointed_frames": checkpointed_frames,
                    }),
                    warnings: Vec::new(),
                    target_table: None,
                    affected_rows: 0,
                    tx_id: None,
                    dry_run_executed: false,
                })
            }
            ActionId::ChangesSince => {
                let p: ChangesSincePayload = parse_empty_or_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let resolver = CatalogResolver::new(&catalog);
                let (filter_ids, include_global): (Option<Vec<TableId>>, bool) =
                    if let Some(refs) = p.tables.as_ref() {
                        let ids = refs
                            .iter()
                            .map(|r| {
                                let t = resolver.resolve_table(r)?;
                                check_table_read(identity, t.id)?;
                                Ok(t.id)
                            })
                            .collect::<Result<Vec<_>, ApiError>>()?;
                        (Some(ids), false)
                    } else {
                        match &identity.scope {
                            crate::envelope::EffectiveScope::Full
                            | crate::envelope::EffectiveScope::ReadOnlyAll => (None, true),
                            crate::envelope::EffectiveScope::Scoped { read_tables, .. } => {
                                let ids = read_tables
                                    .as_ref()
                                    .map(|set| set.iter().copied().collect::<Vec<_>>());
                                (ids, false)
                            }
                        }
                    };
                let (events, next_seq, resync_required) = self.db.list_changes_since(
                    p.after_seq,
                    filter_ids.as_deref(),
                    include_global,
                    p.limit,
                )?;
                Ok(ExecOutcome::read(json!({
                    "events": events,
                    "next_seq": next_seq,
                    "resync_required": resync_required,
                })))
            }
            ActionId::PaletteSearch => {
                let p: PaletteQuery = parse_payload(&request.payload)?;
                let catalog = self.db.catalog()?;
                let opts = QueryOptions {
                    cancel_token: options.query_cancel.clone(),
                    ..QueryOptions::default()
                };
                let res =
                    search_palette_with_engine(&self.query_engine, &catalog, identity, &p, &opts)?;
                Ok(ExecOutcome::read(to_json_value(&res)?))
            }
            ActionId::ReportList => {
                let _: EmptyPayload = parse_empty_or_payload(&request.payload)?;
                Ok(ExecOutcome {
                    data: json!({ "templates": [] }),
                    warnings: vec![ApiWarning {
                        code: "SKRA_RESERVED".to_owned(),
                        message: "report.list is a reserved M8 namespace".to_owned(),
                        params: BTreeMap::new(),
                    }],
                    target_table: None,
                    affected_rows: 0,
                    tx_id: None,
                    dry_run_executed: false,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_audit(
        &self,
        identity: &CallerIdentity,
        action_kind: &str,
        target_table: Option<TableId>,
        affected_rows: u64,
        tx_id: Option<TxId>,
        outcome: AuditOutcome,
        summary_json: &str,
    ) {
        let _ = self.db.append_audit_entry(
            identity.kind,
            &identity.id,
            action_kind,
            target_table,
            affected_rows,
            tx_id,
            outcome,
            summary_json,
        );
    }

    fn build_meta(
        &self,
        dry_run: bool,
        idempotency: Option<IdempotencyMeta>,
        start: Instant,
    ) -> ResponseMeta {
        let schema_version = self
            .db
            .catalog()
            .map_or(skra_model::SchemaVersion(0), |c| c.schema_version);
        let revision = self.db.current_change_revision().unwrap_or(0);
        let hlc = self.db.read_hlc_watermark().ok();
        ResponseMeta {
            db_id: self.db.manifest().db_id,
            schema_version,
            revision,
            hlc,
            dry_run,
            idempotency,
            duration_ms: elapsed_ms(start),
        }
    }

    fn error_response(
        &self,
        request_id: String,
        error: ApiError,
        dry_run: bool,
        idempotency: Option<IdempotencyMeta>,
        start: Instant,
    ) -> ResponseEnvelope {
        ResponseEnvelope {
            api_version: PROTOCOL_VERSION.to_owned(),
            request_id,
            ok: false,
            data: None,
            error: Some(error),
            warnings: Vec::new(),
            meta: Some(self.build_meta(dry_run, idempotency, start)),
        }
    }
}
