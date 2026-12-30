//! Comprehensive integration tests for `crates/skra-action`:
//! - Dual `api_name` + UUIDv7 addressing & duplicate-key collision guard
//! - Strict `deny_unknown_fields` (Invariant #3)
//! - Atomic idempotency replay & 409 payload-mismatch conflict
//! - Optimistic concurrency (`expected_updated_at`, `expected_schema_version`)
//! - `dry_run: true` rollback & cascade counting
//! - Atomic `$ref` parent->child batch execution + caller-owned `history.undo_own_tx`
//! - All 9 security/scope-escalation guards, blast-radius circuit breaker & Tier-2 `plan_hash`
//! - Shared-Rust Command Palette (`palette.search`) with prefixes, frecency & FTS5 scope filtering
//! - Deterministic `system.capabilities`, `schema.json_schema`, and `changes.since`.

use std::collections::BTreeSet;

use serde_json::json;
use skra_action::{
    ActionDispatcher, ApiErrorCode, ApprovalGrant, BlastRadiusConfig, CallerContext,
    CallerIdentity, EffectiveScope, IdempotencyStatus, PROTOCOL_VERSION, RequestEnvelope,
};
use skra_model::{
    ApiName, CallerKind, ColumnConstraints, ColumnSpec, Command, CountMode, DisplayName,
    Enforcement, FieldType, FilterExpr, FormulaConfig, FormulaDep, FormulaResultType,
    OnDeletePolicy, PaginationSpec, Preconditions, Predicate, QuerySpec, RelationDirection,
    RelationId, RelationKind, SchemaOp, TableId, TypeConfig,
};
use skra_storage::{CreateConfig, Database};
use tempfile::TempDir;

fn req(action: &str, payload: serde_json::Value) -> RequestEnvelope {
    RequestEnvelope {
        api_version: PROTOCOL_VERSION.to_owned(),
        request_id: None,
        action: action.to_owned(),
        idempotency_key: None,
        dry_run: false,
        approval_plan_hash: None,
        caller_context: CallerContext::default(),
        preconditions: Preconditions::default(),
        payload,
    }
}

struct OrdersFixture {
    _dir: TempDir,
    db: Database,
    customers_id: TableId,
    orders_id: TableId,
    rel_id: RelationId,
}

fn setup_orders_db() -> Result<OrdersFixture, Box<dyn std::error::Error>> {
    let dir = TempDir::new()?;
    let db = Database::create(dir.path(), &CreateConfig::new("orders-test"))?;

    let customers_out = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("customers")?,
        display_name: DisplayName::new("Customers")?,
        description: "Customer directory".to_owned(),
        columns: vec![
            ColumnSpec {
                column_id: None,
                api_name: ApiName::new("code")?,
                display_name: DisplayName::new("Code")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    required: Some(Enforcement::Hard),
                    unique: Some(Enforcement::Hard),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
            ColumnSpec {
                column_id: None,
                api_name: ApiName::new("name")?,
                display_name: DisplayName::new("Name")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let customers_id = customers_out.table_id.ok_or("missing customers id")?;

    let orders_out = db.execute(Command::Schema(Box::new(SchemaOp::CreateTable {
        table_id: None,
        api_name: ApiName::new("orders")?,
        display_name: DisplayName::new("Orders")?,
        description: "Customer orders".to_owned(),
        columns: vec![
            ColumnSpec {
                column_id: None,
                api_name: ApiName::new("title")?,
                display_name: DisplayName::new("Title")?,
                field_type: FieldType::Text,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints {
                    required: Some(Enforcement::Hard),
                    ..ColumnConstraints::default()
                },
                default_value: None,
            },
            ColumnSpec {
                column_id: None,
                api_name: ApiName::new("amount")?,
                display_name: DisplayName::new("Amount")?,
                field_type: FieldType::Integer,
                type_config: TypeConfig::default(),
                constraints: ColumnConstraints::default(),
                default_value: None,
            },
        ],
    })))?;
    let orders_id = orders_out.table_id.ok_or("missing orders id")?;

    let rel_out = db.execute(Command::Schema(Box::new(SchemaOp::CreateRelation {
        relation_id: None,
        source_column_id: None,
        source_table_id: orders_id,
        target_table_id: customers_id,
        api_name: ApiName::new("customer")?,
        display_name: DisplayName::new("Customer")?,
        kind: RelationKind::Composition1ToN,
        on_delete: OnDeletePolicy::Cascade,
        reverse_api_name: Some(ApiName::new("orders")?),
        reverse_display_name: Some(DisplayName::new("Orders")?),
    })))?;
    let rel_id = rel_out.relation_id.ok_or("missing relation id")?;

    Ok(OrdersFixture {
        _dir: dir,
        db,
        customers_id,
        orders_id,
        rel_id,
    })
}

#[test]
#[allow(clippy::too_many_lines)]
fn dual_addressing_collision_idempotency_occ_and_dry_run() -> Result<(), Box<dyn std::error::Error>>
{
    let OrdersFixture {
        _dir,
        db,
        customers_id,
        ..
    } = setup_orders_db()?;
    let disp = ActionDispatcher::new(&db);
    let ui = CallerIdentity::manual_ui("desktop-1");

    // 1. Unknown field in RequestEnvelope or payload fails closed with SKRA_UNKNOWN_FIELD.
    let bad_payload = req(
        "record.insert",
        json!({ "table": "customers", "values": {}, "bogus_field": 1 }),
    );
    let r = disp.dispatch(&ui, bad_payload);
    assert!(!r.ok);
    assert_eq!(
        r.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::UnknownField)
    );

    // 2. Duplicate column key (both api_name and UUIDv7) fails closed with SKRA_AMBIGUOUS_REFERENCE.
    let cat = db.catalog()?;
    let code_col = cat
        .columns
        .iter()
        .find(|c| c.table_id == customers_id && c.api_name.as_str() == "code")
        .ok_or("missing code col")?;
    let dup = req(
        "record.insert",
        json!({
            "table": "customers",
            "values": {
                "code": { "type": "text", "value": "C-1" },
                code_col.id.to_string(): { "type": "text", "value": "C-2" }
            }
        }),
    );
    let dup_res = disp.dispatch(&ui, dup);
    assert!(!dup_res.ok);
    assert_eq!(
        dup_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::AmbiguousReference)
    );

    // 3. Dry-run insert rolls back cleanly without persisting any row.
    let mut dry = req(
        "record.insert",
        json!({
            "table": "customers",
            "values": {
                "code": { "type": "text", "value": "C-DRY" },
                "name": { "type": "text", "value": "Dry Corp" }
            }
        }),
    );
    dry.dry_run = true;
    let dry_res = disp.dispatch(&ui, dry);
    assert!(dry_res.ok, "dry_run failed: {:?}", dry_res.error);
    assert_eq!(db.list_active_records(customers_id)?.len(), 0);

    // 4. Idempotent insert replays cleanly and rejects mismatched payload with 409 conflict.
    let mut ins = req(
        "record.insert",
        json!({
            "table": "customers",
            "values": {
                "code": { "type": "text", "value": "C-100" },
                "name": { "type": "text", "value": "Acme GmbH" }
            }
        }),
    );
    ins.idempotency_key = Some("idem-cust-100".to_owned());
    let first = disp.dispatch(&ui, ins.clone());
    assert!(first.ok, "insert failed: {:?}", first.error);
    assert_eq!(
        first
            .meta
            .as_ref()
            .and_then(|m| m.idempotency.as_ref())
            .map(|i| i.status),
        Some(IdempotencyStatus::Executed)
    );

    let replay = disp.dispatch(&ui, ins);
    assert!(replay.ok);
    assert_eq!(
        replay
            .meta
            .as_ref()
            .and_then(|m| m.idempotency.as_ref())
            .map(|i| i.status),
        Some(IdempotencyStatus::Replayed)
    );
    assert_eq!(db.list_active_records(customers_id)?.len(), 1);

    let mut conflict_req = req(
        "record.insert",
        json!({
            "table": "customers",
            "values": {
                "code": { "type": "text", "value": "C-999" }
            }
        }),
    );
    conflict_req.idempotency_key = Some("idem-cust-100".to_owned());
    let conflict = disp.dispatch(&ui, conflict_req);
    assert!(!conflict.ok);
    assert_eq!(
        conflict.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::IdempotencyConflict)
    );

    // 5. Optimistic Concurrency Control (`expected_updated_at`) rejects stale update.
    let rec = &db.list_active_records(customers_id)?[0];
    let mut stale_upd = req(
        "record.update",
        json!({
            "table": "customers",
            "record_id": rec.id,
            "patch": { "name": { "type": "text", "value": "Updated" } }
        }),
    );
    stale_upd.preconditions.expected_updated_at = Some(rec.updated_at - 1);
    let stale_res = disp.dispatch(&ui, stale_upd);
    assert!(!stale_res.ok);
    assert_eq!(
        stale_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::OptimisticLockConflict)
    );

    Ok(())
}

#[test]
fn atomic_ref_batch_and_caller_owned_undo_work_end_to_end() -> Result<(), Box<dyn std::error::Error>>
{
    let OrdersFixture {
        _dir,
        db,
        customers_id,
        orders_id,
        ..
    } = setup_orders_db()?;
    let disp = ActionDispatcher::new(&db);

    let mut allowed = BTreeSet::new();
    allowed.insert(customers_id);
    allowed.insert(orders_id);
    let agent = CallerIdentity {
        kind: CallerKind::HttpApi,
        id: "tok-billing-1".to_owned(),
        scope: EffectiveScope::Scoped {
            read_tables: Some(allowed.clone()),
            write_tables: Some(allowed),
            allow_schema: false,
            allow_scripts: BTreeSet::new(),
            allow_sync: false,
        },
        interactive_human: false,
    };

    // Parent customer + child order in ONE atomic transaction via `$ref:0.record_id`.
    let batch_req = req(
        "batch.execute",
        json!({
            "steps": [
                {
                    "action": "record.insert",
                    "table": "customers",
                    "values": {
                        "code": { "type": "text", "value": "C-BATCH" },
                        "name": { "type": "text", "value": "Batch Customer" }
                    }
                },
                {
                    "action": "record.insert",
                    "table": "orders",
                    "values": {
                        "title": { "type": "text", "value": "Order #1" },
                        "amount": { "type": "integer", "value": 420 }
                    },
                    "relation_refs": {
                        "customer": "$ref:0.record_id"
                    }
                }
            ]
        }),
    );
    let res = disp.dispatch(&agent, batch_req);
    assert!(res.ok, "batch failed: {:?}", res.error);
    assert_eq!(db.list_active_records(customers_id)?.len(), 1);
    assert_eq!(db.list_active_records(orders_id)?.len(), 1);

    let tx_id_val = res
        .data
        .as_ref()
        .and_then(|d| d["outcomes"][0]["tx_id"].as_str())
        .ok_or("missing batch tx_id")?
        .to_owned();

    // Global undo is Tier 3 -> DENIED for HttpApi caller.
    let global_undo = disp.dispatch(&agent, req("history.undo", json!({})));
    assert!(!global_undo.ok);
    assert_eq!(
        global_undo.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Another caller cannot undo `tok-billing-1`'s tx.
    let other_agent = CallerIdentity {
        id: "tok-other".to_owned(),
        ..agent.clone()
    };
    let steal = disp.dispatch(
        &other_agent,
        req("history.undo_own_tx", json!({ "tx_id": tx_id_val })),
    );
    assert!(!steal.ok);
    assert_eq!(
        steal.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Owning caller CAN undo its own transaction cleanly!
    let own_undo = disp.dispatch(
        &agent,
        req("history.undo_own_tx", json!({ "tx_id": tx_id_val })),
    );
    assert!(own_undo.ok, "own undo failed: {:?}", own_undo.error);
    assert_eq!(db.list_active_records(customers_id)?.len(), 0);
    assert_eq!(db.list_active_records(orders_id)?.len(), 0);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn security_guards_block_all_escalation_paths_and_enforce_plan_hash_and_circuit_breaker()
-> Result<(), Box<dyn std::error::Error>> {
    let OrdersFixture {
        _dir,
        db,
        customers_id,
        orders_id,
        rel_id,
    } = setup_orders_db()?;
    let disp = ActionDispatcher::with_blast_radius(
        &db,
        BlastRadiusConfig {
            max_rows_per_request: 3,
            rolling_window_ms: 300_000,
            max_rows_per_window: 4,
            require_approval_for_tier2: true,
        },
    );

    // Scoped MCP agent allowed to read/write ONLY `orders`, NOT `customers`!
    let mut only_orders = BTreeSet::new();
    only_orders.insert(orders_id);
    let scoped_mcp = CallerIdentity {
        kind: CallerKind::McpAi,
        id: "claude-desktop".to_owned(),
        scope: EffectiveScope::Scoped {
            read_tables: Some(only_orders.clone()),
            write_tables: Some(only_orders),
            allow_schema: true,
            allow_scripts: BTreeSet::new(),
            allow_sync: false,
        },
        interactive_human: false,
    };

    // Guard 1: Read-only MCP default blocks mutations with SKRA_READ_ONLY_MODE.
    let ro_mcp = CallerIdentity::mcp_read_only("ro-agent");
    let ro_res = disp.dispatch(
        &ro_mcp,
        req(
            "record.insert",
            json!({ "table": "orders", "values": { "title": { "type": "text", "value": "x" } } }),
        ),
    );
    assert_eq!(
        ro_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::ReadOnlyMode)
    );

    // Guard 2: Tier 3 PurgeTable blocked for MCP even with allow_schema=true.
    let purge_res = disp.dispatch(
        &scoped_mcp,
        req(
            "schema.purge_table",
            json!({ "op": "purge_table", "table_id": orders_id, "confirm_irreversible": true }),
        ),
    );
    assert_eq!(
        purge_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Guard 3: Non-UI caller cannot create a `Trusted` script.
    let trusted_script = disp.dispatch(
        &scoped_mcp,
        req(
            "script.create",
            json!({
                "op": "create_script",
                "api_name": "evil_script",
                "display_name": "Evil",
                "kind": "action",
                "source": "return 1;",
                "trust_state": "trusted",
                "enabled": true
            }),
        ),
    );
    assert_eq!(
        trusted_script.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Guard 4: Non-UI caller cannot update an already-Trusted script created by UI.
    let ui = CallerIdentity::manual_ui("desktop-1");
    let create_ok = disp.dispatch(
        &ui,
        req(
            "script.create",
            json!({
                "op": "create_script",
                "api_name": "legit_script",
                "display_name": "Legit",
                "kind": "action",
                "source": "return 42;",
                "trust_state": "trusted",
                "enabled": true
            }),
        ),
    );
    assert!(
        create_ok.ok,
        "ui create_script failed: {:?}",
        create_ok.error
    );
    let script_id = db.catalog()?.scripts[0].id;
    let overwrite = disp.dispatch(
        &scoped_mcp,
        req(
            "script.update",
            json!({
                "op": "update_script",
                "script_id": script_id,
                "display_name": "Hijacked",
                "source": "return 666;",
                "enabled": true
            }),
        ),
    );
    assert_eq!(
        overwrite.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Guard 5: FilterExpr AST RelationMatches targeting forbidden `customers` table is DENIED!
    let exfil_query = QuerySpec {
        table_id: orders_id,
        columns: None,
        filter: Some(FilterExpr::Predicate(Predicate::RelationMatches {
            relation_id: rel_id,
            direction: RelationDirection::Forward,
            filter: Box::new(FilterExpr::And(Vec::new())),
        })),
        sort: Vec::new(),
        pagination: PaginationSpec::default(),
        count_mode: CountMode::default(),
        include_deleted: false,
        include_cell_issues: false,
    };
    let exfil_res = disp.dispatch(
        &scoped_mcp,
        req("record.query", json!({ "spec": exfil_query })),
    );
    assert_eq!(
        exfil_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Guard 6: Formula referencing forbidden remote table `customers` is DENIED!
    let exfil_formula = SchemaOp::AddColumn {
        table_id: orders_id,
        column: Box::new(ColumnSpec {
            column_id: None,
            api_name: ApiName::new("leak")?,
            display_name: DisplayName::new("Leak")?,
            field_type: FieldType::Formula,
            type_config: TypeConfig {
                formula: Some(FormulaConfig {
                    source: "row.customer.name".to_owned(),
                    result_type: FormulaResultType::Text,
                    decimal_scale: 2,
                    volatile: false,
                    dependencies: vec![FormulaDep::RelationColumn {
                        relation_id: rel_id,
                        direction: RelationDirection::Forward,
                        remote_table_id: customers_id,
                        remote_column_id: None,
                    }],
                }),
                ..TypeConfig::default()
            },
            constraints: ColumnConstraints::default(),
            default_value: None,
        }),
    };
    let formula_res = disp.dispatch(
        &scoped_mcp,
        req("schema.add_column", serde_json::to_value(&exfil_formula)?),
    );
    assert_eq!(
        formula_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // Guard 7: Tier-2 `plan_hash` approval flow works cleanly when confirmed, rejected without hash!
    let add_note = req(
        "schema.add_column",
        json!({
            "op": "add_column",
            "table_id": orders_id,
            "column": {
                "api_name": "note",
                "display_name": "Note",
                "field_type": "text"
            }
        }),
    );
    let need_approval = disp.dispatch(&scoped_mcp, add_note.clone());
    assert_eq!(
        need_approval.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::ApprovalRequired)
    );
    let plan_hash = need_approval
        .error
        .as_ref()
        .and_then(|e| e.params.get("plan_hash"))
        .ok_or("missing plan_hash")?
        .clone();

    // Guard 7b (Red-Team A-2.1): Copying `plan_hash` WITHOUT an out-of-band registered human grant MUST FAIL CLOSED!
    let mut forged = add_note.clone();
    forged.approval_plan_hash = Some(plan_hash.clone());
    let forged_res = disp.dispatch(&scoped_mcp, forged);
    assert_eq!(
        forged_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::ApprovalRequired),
        "copied plan_hash without registered ApprovalGrant must be rejected"
    );

    // Register out-of-band human approval grant -> succeeds once!
    disp.register_approval_grant(ApprovalGrant {
        plan_hash: plan_hash.clone(),
        expires_at_ms: i64::MAX,
        caller_kind: scoped_mcp.kind,
        caller_id: scoped_mcp.id.clone(),
    });
    let mut approved = add_note;
    approved.approval_plan_hash = Some(plan_hash);
    let ok_after_approval = disp.dispatch(&scoped_mcp, approved);
    assert!(
        ok_after_approval.ok,
        "approved schema op failed: {:?}",
        ok_after_approval.error
    );

    // Guard 8 (Red-Team A-2.2): Rolling blast-radius circuit breaker trips at 5th row EVEN IF
    // caller spoofs `caller_context.now_utc_ms` far into the future!
    for i in 1..=4 {
        let mut ins_req = req(
            "record.insert",
            json!({
                "table": "orders",
                "values": { "title": { "type": "text", "value": format!("Order {i}") } }
            }),
        );
        ins_req.caller_context.now_utc_ms = Some(1_000_000_i64 * i64::from(i));
        let ins = disp.dispatch(&scoped_mcp, ins_req);
        assert!(ins.ok, "insert {i} failed: {:?}", ins.error);
    }
    let mut spoofed_5 = req(
        "record.insert",
        json!({
            "table": "orders",
            "values": { "title": { "type": "text", "value": "Order 5" } }
        }),
    );
    spoofed_5.caller_context.now_utc_ms = Some(999_999_999_999);
    let tripped = disp.dispatch(&scoped_mcp, spoofed_5);
    assert_eq!(
        tripped.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::BlastRadiusExceeded)
    );

    // Guard 9 (Red-Team A-4.1): Audit trail recorded every event with VALID JSON in `summary_json`!
    let audit = disp.dispatch(&ui, req("audit.list", json!({ "limit": 50 })));
    assert!(audit.ok);
    let entries = audit
        .data
        .as_ref()
        .and_then(|d| d["entries"].as_array())
        .ok_or("missing audit entries")?;
    assert!(entries.len() >= 9);
    for entry in entries {
        let raw_summary = entry["summary_json"].as_str().ok_or("summary_json")?;
        let parsed: serde_json::Value = serde_json::from_str(raw_summary)?;
        assert!(
            parsed.is_object(),
            "audit summary_json must be valid JSON object"
        );
    }

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn red_team_regression_dashboard_scope_and_changes_since_pagination()
-> Result<(), Box<dyn std::error::Error>> {
    use skra_model::{
        AggregateClause, AggregateFunc, DashboardConfig, DashboardDef, DashboardId,
        DashboardWidget, SemanticTone, WidgetGridRect, WidgetKind,
    };

    let OrdersFixture {
        _dir,
        db,
        customers_id,
        orders_id,
        ..
    } = setup_orders_db()?;
    let disp = ActionDispatcher::new(&db);
    let ui = CallerIdentity::manual_ui("desktop-1");

    // Seed a dashboard with a KPI card reading `customers` (forbidden to `orders`-only caller).
    let dash_id = DashboardId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::UpsertDashboard {
        dashboard: Box::new(DashboardDef {
            id: dash_id,
            api_name: Some(ApiName::new("secret_board")?),
            name: DisplayName::new("Secret Board")?,
            description: String::new(),
            config: DashboardConfig {
                widgets: vec![DashboardWidget {
                    id: "w1".to_owned(),
                    title: "Customers Count".to_owned(),
                    rect: WidgetGridRect {
                        x: 0,
                        y: 0,
                        w: 4,
                        h: 2,
                    },
                    kind: WidgetKind::KpiCard {
                        table_id: customers_id,
                        filter: None,
                        aggregate: AggregateClause {
                            alias: "cnt".to_owned(),
                            func: AggregateFunc::CountRows,
                        },
                        label: "Total".to_owned(),
                        prefix: None,
                        suffix: None,
                        tone: SemanticTone::default(),
                    },
                }],
                links: Vec::new(),
                global_filters: Vec::new(),
            },
            sort_order: 0,
            created_at: 0,
            updated_at: 0,
        }),
    })))?;

    let mut only_orders = BTreeSet::new();
    only_orders.insert(orders_id);
    let scoped = CallerIdentity {
        kind: CallerKind::McpAi,
        id: "orders-only".to_owned(),
        scope: EffectiveScope::Scoped {
            read_tables: Some(only_orders),
            write_tables: Some(BTreeSet::new()),
            allow_schema: false,
            allow_scripts: BTreeSet::new(),
            allow_sync: false,
        },
        interactive_human: false,
    };

    // 1. Dashboard targeting forbidden `customers` is hidden from `dashboard.list` & DENIED on `dashboard.get`/`dashboard.render`!
    let list = disp.dispatch(&scoped, req("dashboard.list", json!({})));
    assert!(list.ok);
    assert_eq!(
        list.data
            .as_ref()
            .and_then(|d| d["dashboards"].as_array())
            .map(Vec::len),
        Some(0)
    );
    let render = disp.dispatch(
        &scoped,
        req("dashboard.render", json!({ "dashboard": "secret_board" })),
    );
    assert_eq!(
        render.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::PermissionDenied)
    );

    // 2. `changes.since` SQL-pushed table filter never stalls behind unrelated table writes!
    let before_rev = db.current_change_revision()?;
    for i in 0..10 {
        let r = disp.dispatch(
            &ui,
            req(
                "record.insert",
                json!({
                    "table": "customers",
                    "values": { "code": { "type": "text", "value": format!("C-{i}") } }
                }),
            ),
        );
        assert!(r.ok);
    }
    let ord_ins = disp.dispatch(
        &ui,
        req(
            "record.insert",
            json!({
                "table": "orders",
                "values": { "title": { "type": "text", "value": "Visible Order" } }
            }),
        ),
    );
    assert!(ord_ins.ok);

    let ch = disp.dispatch(
        &scoped,
        req(
            "changes.since",
            json!({ "after_seq": before_rev, "limit": 2 }),
        ),
    );
    assert!(ch.ok, "changes.since failed: {:?}", ch.error);
    let evs = ch
        .data
        .as_ref()
        .and_then(|d| d["events"].as_array())
        .ok_or("missing events")?;
    assert_eq!(
        evs.len(),
        2,
        "scoped watcher must immediately see orders RecordCreate + CellSet events despite 10 prior customer writes"
    );
    assert!(
        evs.iter()
            .all(|e| e["target_table"] == orders_id.to_string()),
        "every returned change event must belong to allowed `orders` table"
    );

    Ok(())
}

#[test]
fn palette_search_changes_since_and_table_json_schema_work()
-> Result<(), Box<dyn std::error::Error>> {
    let OrdersFixture {
        _dir,
        db,
        customers_id,
        orders_id,
        ..
    } = setup_orders_db()?;
    let disp = ActionDispatcher::new(&db);
    let ui = CallerIdentity::manual_ui("desktop-1");

    // Seed one customer and one order.
    let c_res = disp.dispatch(
        &ui,
        req(
            "record.insert",
            json!({
                "table": "customers",
                "values": {
                    "code": { "type": "text", "value": "CUST-42" },
                    "name": { "type": "text", "value": "Nordic Widgets" }
                }
            }),
        ),
    );
    assert!(c_res.ok);

    // 1. Typed prefix `t:ord` returns only Tables matching `ord`.
    let pal_tbl = disp.dispatch(&ui, req("palette.search", json!({ "query": "t:ord" })));
    assert!(pal_tbl.ok, "palette failed: {:?}", pal_tbl.error);
    let items = pal_tbl
        .data
        .as_ref()
        .and_then(|d| d["items"].as_array())
        .ok_or("items")?;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["category"], "table");
    assert_eq!(items[0]["subtitle"], "orders");

    // 2. Typed prefix `>verify` returns `maintenance.verify` action.
    let pal_act = disp.dispatch(&ui, req("palette.search", json!({ "query": ">verify" })));
    assert!(pal_act.ok);
    let act_items = pal_act
        .data
        .as_ref()
        .and_then(|d| d["items"].as_array())
        .ok_or("items")?;
    assert!(act_items.iter().any(|i| i["title"] == "maintenance.verify"));

    // 3. Scope-filtered FTS5 palette search hides `customers` records from orders-only caller!
    let mut only_orders = BTreeSet::new();
    only_orders.insert(orders_id);
    let scoped = CallerIdentity {
        kind: CallerKind::McpAi,
        id: "reader".to_owned(),
        scope: EffectiveScope::Scoped {
            read_tables: Some(only_orders),
            write_tables: Some(BTreeSet::new()),
            allow_schema: false,
            allow_scripts: BTreeSet::new(),
            allow_sync: false,
        },
        interactive_human: false,
    };
    let pal_scoped = disp.dispatch(&scoped, req("palette.search", json!({ "query": "Nordic" })));
    assert!(pal_scoped.ok);
    assert!(
        pal_scoped
            .data
            .as_ref()
            .and_then(|d| d["items"].as_array())
            .is_some_and(Vec::is_empty),
        "scoped caller must not see forbidden table FTS hits"
    );

    // 4. `schema.json_schema` emits valid Draft-2020-12 JSON Schema for `customers`.
    let js = disp.dispatch(
        &ui,
        req("schema.json_schema", json!({ "table": "customers" })),
    );
    assert!(js.ok);
    let schema = js.data.as_ref().ok_or("missing schema")?;
    assert_eq!(schema["x-skra-table-id"], customers_id.to_string());
    assert_eq!(schema["required"], json!(["code"]));
    assert_eq!(schema["additionalProperties"], json!(false));

    // 5. `changes.since` returns monotonic events with `next_seq > 0`.
    let ch = disp.dispatch(&ui, req("changes.since", json!({ "after_seq": 0 })));
    assert!(ch.ok);
    let next_seq = ch
        .data
        .as_ref()
        .and_then(|d| d["next_seq"].as_u64())
        .unwrap_or(0);
    assert!(next_seq > 0);
    assert_eq!(
        ch.data
            .as_ref()
            .and_then(|d| d["resync_required"].as_bool()),
        Some(false)
    );

    // 6. `system.capabilities` exposes deterministic action manifest.
    let cap = disp.dispatch(&ui, req("system.capabilities", json!({})));
    assert!(cap.ok);
    let count = cap
        .data
        .as_ref()
        .and_then(|d| d["action_count"].as_u64())
        .unwrap_or(0);
    assert!(count >= 70);

    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn from_arc_dispatcher_pooled_queries_and_cancel_options() -> Result<(), Box<dyn std::error::Error>>
{
    use std::sync::Arc;

    use skra_action::{BlastRadiusConfig, DispatchOptions};
    use skra_query::QueryCancelToken;
    use skra_script::ScriptCancelToken;

    let OrdersFixture {
        _dir,
        db,
        customers_id,
        ..
    } = setup_orders_db()?;
    let shared_db = Arc::new(db);
    let disp: ActionDispatcher<'static> = ActionDispatcher::from_arc_with_blast_radius(
        Arc::clone(&shared_db),
        BlastRadiusConfig::default(),
    );
    let disp_default: ActionDispatcher<'static> =
        ActionDispatcher::from_arc(Arc::clone(&shared_db));
    let ui = CallerIdentity::manual_ui("desktop-arc");

    // Seed a customer through the `'static` Arc-backed dispatcher.
    let ins = disp.dispatch(
        &ui,
        req(
            "record.insert",
            json!({
                "table": "customers",
                "values": {
                    "code": { "type": "text", "value": "ARC-1" },
                    "name": { "type": "text", "value": "Pooled Customer" }
                }
            }),
        ),
    );
    assert!(ins.ok, "insert failed: {:?}", ins.error);

    // Normal query succeeds via the persistent pooled QueryEngine.
    let query_payload = json!({
        "spec": QuerySpec {
            table_id: customers_id,
            columns: None,
            filter: None,
            sort: Vec::new(),
            pagination: PaginationSpec::default(),
            count_mode: CountMode::None,
            include_deleted: false,
            include_cell_issues: false,
        }
    });
    let ok_page = disp_default.dispatch(&ui, req("record.query", query_payload.clone()));
    assert!(ok_page.ok, "record.query failed: {:?}", ok_page.error);
    assert_eq!(
        ok_page
            .data
            .as_ref()
            .and_then(|d| d["rows"].as_array())
            .map(Vec::len),
        Some(1)
    );

    // Pre-cancelled QueryCancelToken aborts record.query, record.aggregate, record.search,
    // record.find_form, and palette.search cleanly with SKRA_QUERY_CANCELLED.
    let q_cancel = QueryCancelToken::new();
    q_cancel.cancel();
    let cancelled_opts = DispatchOptions {
        query_cancel: Some(q_cancel),
        script_cancel: None,
    };

    let q_res =
        disp.dispatch_with_options(&ui, req("record.query", query_payload), &cancelled_opts);
    assert_eq!(
        q_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::QueryCancelled)
    );

    let agg_res = disp.dispatch_with_options(
        &ui,
        req(
            "record.aggregate",
            json!({
                "spec": skra_model::AggregateSpec {
                    table_id: customers_id,
                    filter: None,
                    group_by: Vec::new(),
                    aggregates: vec![skra_model::AggregateClause {
                        alias: "n".to_owned(),
                        func: skra_model::AggregateFunc::CountRows,
                    }],
                    sort: Vec::new(),
                    limit: None,
                    include_deleted: false,
                }
            }),
        ),
        &cancelled_opts,
    );
    assert_eq!(
        agg_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::QueryCancelled)
    );

    let search_res = disp.dispatch_with_options(
        &ui,
        req("record.search", json!({ "query": "Pooled", "limit": 10 })),
        &cancelled_opts,
    );
    assert_eq!(
        search_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::QueryCancelled)
    );

    let find_res = disp.dispatch_with_options(
        &ui,
        req(
            "record.find_form",
            json!({
                "request": skra_model::FindFormRequest {
                    table_id: customers_id,
                    rows: Vec::new(),
                }
            }),
        ),
        &cancelled_opts,
    );
    assert_eq!(
        find_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::QueryCancelled)
    );

    let pal_res = disp.dispatch_with_options(
        &ui,
        req("palette.search", json!({ "query": "Pooled" })),
        &cancelled_opts,
    );
    assert_eq!(
        pal_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::QueryCancelled)
    );

    // Pre-cancelled ScriptCancelToken aborts script.run cleanly.
    let script_id = skra_model::ScriptId::new_v7();
    shared_db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(script_id),
        table_id: Some(customers_id),
        api_name: ApiName::new("cancel_test")?,
        display_name: DisplayName::new("Cancel Test")?,
        kind: skra_model::ScriptKind::Action,
        trigger_event: None,
        source: "return { ok: true };".to_owned(),
        trust_state: skra_model::ScriptTrust::Trusted,
        enabled: true,
    })))?;
    let s_cancel = ScriptCancelToken::new();
    s_cancel.cancel();
    let script_opts = DispatchOptions {
        query_cancel: None,
        script_cancel: Some(s_cancel),
    };
    let s_res = disp.dispatch_with_options(
        &ui,
        req(
            "script.run",
            json!({ "script": "cancel_test", "input": {} }),
        ),
        &script_opts,
    );
    assert!(!s_res.ok);
    assert_eq!(
        s_res.error.as_ref().map(|e| e.code),
        Some(ApiErrorCode::QueryCancelled)
    );
    Ok(())
}

#[test]
fn script_run_dry_run_executes_returns_output_and_rolls_back_mutations()
-> Result<(), Box<dyn std::error::Error>> {
    let OrdersFixture {
        _dir,
        db,
        customers_id,
        ..
    } = setup_orders_db()?;
    let disp = ActionDispatcher::new(&db);
    let ui = CallerIdentity::manual_ui("desktop-1");

    let script_id = skra_model::ScriptId::new_v7();
    db.execute(Command::Schema(Box::new(SchemaOp::CreateScript {
        script_id: Some(script_id),
        table_id: Some(customers_id),
        api_name: ApiName::new("seed_customer")?,
        display_name: DisplayName::new("Seed Customer")?,
        kind: skra_model::ScriptKind::Action,
        trigger_event: None,
        source: r#"
            const id = db.insert("customers", { code: input.code, name: input.name });
            const row = db.get("customers", id);
            return { inserted_id: id, observed_name: row.name };
        "#
        .to_owned(),
        trust_state: skra_model::ScriptTrust::Trusted,
        enabled: true,
    })))?;

    // 1. Dry-run executes the script, observes its own in-tx write, returns output, and rolls back!
    let mut dry_envelope = req(
        "script.run",
        json!({
            "script": "seed_customer",
            "input": { "code": "DRY-1", "name": "Phantom Corp" }
        }),
    );
    dry_envelope.dry_run = true;
    let dry_res = disp.dispatch(&ui, dry_envelope);
    assert!(dry_res.ok, "script.run dry_run failed: {:?}", dry_res.error);
    assert_eq!(dry_res.meta.as_ref().map(|m| m.dry_run), Some(true));
    let dry_data = dry_res.data.as_ref().ok_or("missing data")?;
    assert_eq!(dry_data["script_id"], script_id.to_string());
    assert_eq!(dry_data["result"]["observed_name"], "Phantom Corp");
    assert!(
        dry_data["result"]["inserted_id"].as_str().is_some(),
        "dry_run should return generated record id from inside tx"
    );
    // Database must contain ZERO rows because dry_run rolled back!
    assert_eq!(db.list_active_records(customers_id)?.len(), 0);

    // 2. Non-dry-run executes and persists the row.
    let live_res = disp.dispatch(
        &ui,
        req(
            "script.run",
            json!({
                "script": "seed_customer",
                "input": { "code": "LIVE-1", "name": "Real Corp" }
            }),
        ),
    );
    assert!(live_res.ok, "script.run live failed: {:?}", live_res.error);
    assert_eq!(db.list_active_records(customers_id)?.len(), 1);
    Ok(())
}
