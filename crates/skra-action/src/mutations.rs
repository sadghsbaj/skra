//! Mutation execution helpers for [`crate::ActionDispatcher`]: schema ops, record commands,
//! atomic `$ref` batches, dry-run blast-radius measurement, TOCTOU precondition pinning, and
//! fail-closed Tier-2 `plan_hash` approval enforcement.

use serde_json::json;
use skra_model::{
    CallerKind, CatalogSnapshot, Command, CommandOutcome, DryRunReport, Preconditions,
    QueryContext, SchemaOp, TableId,
};
use skra_script::ScriptCancelToken;

use crate::batch::resolve_batch_steps;
use crate::dispatcher::{
    ActionDispatcher, ExecOutcome, MAX_BATCH_STEPS, parse_payload, to_json_value,
};
use crate::envelope::{CallerIdentity, RequestEnvelope};
use crate::error::{ApiError, ApiErrorCode};
use crate::payloads::{
    BatchExecutePayload, RecordUpsertPayload, ScriptRunPayload, UndoOwnTxPayload,
};
use crate::policy::{
    check_relation_values_scope, check_schema_op_escalation, check_script_exec, check_table_read,
    check_table_write, compute_plan_hash,
};
use crate::registry::{ActionId, RiskTier, schema_op_action_id};
use crate::resolver::CatalogResolver;

fn pin_preconditions(
    caller: Preconditions,
    observed_sv: skra_model::SchemaVersion,
    observed_rev: u64,
) -> Result<Preconditions, ApiError> {
    if let Some(exp_sv) = caller.expected_schema_version
        && exp_sv != observed_sv
    {
        return Err(ApiError::new(
            ApiErrorCode::SchemaVersionConflict,
            format!(
                "schema version conflict: expected v{}, found v{}",
                exp_sv.0, observed_sv.0
            ),
        ));
    }
    if let Some(exp_rev) = caller.expected_revision
        && exp_rev != observed_rev
    {
        return Err(ApiError::new(
            ApiErrorCode::Conflict,
            format!("revision conflict: expected {exp_rev}, found {observed_rev}"),
        ));
    }
    Ok(Preconditions {
        expected_schema_version: Some(observed_sv),
        expected_updated_at: caller.expected_updated_at,
        expected_revision: Some(observed_rev),
    })
}

impl ActionDispatcher<'_> {
    pub(crate) fn dispatch_schema_op(
        &self,
        identity: &CallerIdentity,
        action: ActionId,
        request: &RequestEnvelope,
        server_now_ms: i64,
    ) -> Result<ExecOutcome, ApiError> {
        let op: SchemaOp = parse_payload(&request.payload)?;
        let expected_action = schema_op_action_id(&op);
        if expected_action != action {
            return Err(ApiError::new(
                ApiErrorCode::InvalidInput,
                format!(
                    "payload op `{}` does not match action `{}`",
                    expected_action.meta().id,
                    action.meta().id
                ),
            ));
        }

        let catalog = self.db.catalog()?;
        let observed_rev = self.db.current_change_revision()?;
        check_schema_op_escalation(identity, &catalog, &op)?;
        let cmd = Command::Schema(Box::new(op));
        let dry_report = self.db.execute_dry_run(&cmd, request.preconditions)?;
        let total = dry_report
            .affected_rows
            .saturating_add(dry_report.cascade_rows);
        if request.dry_run {
            return Ok(ExecOutcome {
                data: to_json_value(&dry_report)?,
                warnings: Vec::new(),
                target_table: dry_report.outcome.table_id,
                affected_rows: total,
                tx_id: None,
                dry_run_executed: true,
            });
        }

        let is_non_interactive = !(identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli));
        let effective_pre = if is_non_interactive {
            self.tracker.check_budget(identity, total, server_now_ms)?;
            if self.requires_tier2_approval(identity, action, &dry_report) {
                let plan_hash = compute_plan_hash(
                    self.db.manifest().db_id,
                    catalog.schema_version,
                    action,
                    &request.payload,
                    total,
                );
                self.tracker.verify_approval(
                    identity,
                    &plan_hash,
                    request.approval_plan_hash.as_deref(),
                    server_now_ms,
                    dry_report.affected_rows,
                    dry_report.cascade_rows,
                )?;
            }
            pin_preconditions(request.preconditions, catalog.schema_version, observed_rev)?
        } else {
            request.preconditions
        };

        let outcome =
            self.db
                .execute_with_preconditions(cmd, effective_pre, identity.kind, &identity.id)?;
        Ok(ExecOutcome {
            data: json!({ "outcome": outcome }),
            warnings: Vec::new(),
            target_table: outcome.table_id,
            affected_rows: total,
            tx_id: outcome.tx_id,
            dry_run_executed: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dispatch_record_command(
        &self,
        identity: &CallerIdentity,
        action: ActionId,
        request: &RequestEnvelope,
        catalog: &CatalogSnapshot,
        table_id: TableId,
        cmd: Command,
        server_now_ms: i64,
    ) -> Result<ExecOutcome, ApiError> {
        let is_non_interactive = !(identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli));

        if request.dry_run {
            let report = self.db.execute_dry_run(&cmd, request.preconditions)?;
            return Ok(ExecOutcome {
                data: to_json_value(&report)?,
                warnings: Vec::new(),
                target_table: Some(table_id),
                affected_rows: report.affected_rows.saturating_add(report.cascade_rows),
                tx_id: None,
                dry_run_executed: true,
            });
        }

        let mut estimated_rows: u64 = 1;
        let effective_pre = if is_non_interactive {
            let observed_rev = self.db.current_change_revision()?;
            let dry_report = self.db.execute_dry_run(&cmd, request.preconditions)?;
            let total = dry_report
                .affected_rows
                .saturating_add(dry_report.cascade_rows);
            estimated_rows = total;
            self.tracker.check_budget(identity, total, server_now_ms)?;
            if self.requires_tier2_approval(identity, action, &dry_report) {
                let plan_hash = compute_plan_hash(
                    self.db.manifest().db_id,
                    catalog.schema_version,
                    action,
                    &request.payload,
                    total,
                );
                self.tracker.verify_approval(
                    identity,
                    &plan_hash,
                    request.approval_plan_hash.as_deref(),
                    server_now_ms,
                    dry_report.affected_rows,
                    dry_report.cascade_rows,
                )?;
            }
            pin_preconditions(request.preconditions, catalog.schema_version, observed_rev)?
        } else {
            request.preconditions
        };

        let outcome =
            self.db
                .execute_with_preconditions(cmd, effective_pre, identity.kind, &identity.id)?;
        Ok(ExecOutcome {
            data: json!({ "outcome": outcome }),
            warnings: Vec::new(),
            target_table: Some(table_id),
            affected_rows: estimated_rows,
            tx_id: outcome.tx_id,
            dry_run_executed: false,
        })
    }

    pub(crate) fn dispatch_batch(
        &self,
        identity: &CallerIdentity,
        action: ActionId,
        request: &RequestEnvelope,
        server_now_ms: i64,
    ) -> Result<ExecOutcome, ApiError> {
        let p: BatchExecutePayload = parse_payload(&request.payload)?;
        if p.steps.len() > MAX_BATCH_STEPS {
            return Err(ApiError::new(
                ApiErrorCode::LimitExceeded,
                format!("batch exceeds maximum of {MAX_BATCH_STEPS} steps"),
            )
            .with_param("max_batch_steps", MAX_BATCH_STEPS.to_string()));
        }

        let catalog = self.db.catalog()?;
        let observed_rev = self.db.current_change_revision()?;
        let resolved = resolve_batch_steps(identity, &catalog, &p.steps)?;
        let commands = resolved.commands;
        let first_table = resolved.first_table;
        let has_soft_delete = resolved.has_soft_delete;

        if request.dry_run {
            let report = self
                .db
                .execute_batch_dry_run(&commands, request.preconditions)?;
            return Ok(ExecOutcome {
                data: to_json_value(&report)?,
                warnings: Vec::new(),
                target_table: first_table,
                affected_rows: report.affected_rows.saturating_add(report.cascade_rows),
                tx_id: None,
                dry_run_executed: true,
            });
        }

        let is_non_interactive = !(identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli));
        let mut total_rows = u64::try_from(commands.len()).unwrap_or(0);
        let effective_pre = if is_non_interactive {
            let dry_report = self
                .db
                .execute_batch_dry_run(&commands, request.preconditions)?;
            total_rows = dry_report
                .affected_rows
                .saturating_add(dry_report.cascade_rows);
            self.tracker
                .check_budget(identity, total_rows, server_now_ms)?;
            if (has_soft_delete || dry_report.cascade_rows > 0 || total_rows > 25)
                && self.tracker.config().require_approval_for_tier2
            {
                let plan_hash = compute_plan_hash(
                    self.db.manifest().db_id,
                    catalog.schema_version,
                    action,
                    &request.payload,
                    total_rows,
                );
                self.tracker.verify_approval(
                    identity,
                    &plan_hash,
                    request.approval_plan_hash.as_deref(),
                    server_now_ms,
                    dry_report.affected_rows,
                    dry_report.cascade_rows,
                )?;
            }
            pin_preconditions(request.preconditions, catalog.schema_version, observed_rev)?
        } else {
            request.preconditions
        };

        let outcomes: Vec<CommandOutcome> = self.db.execute_batch_with_preconditions(
            &commands,
            effective_pre,
            identity.kind,
            &identity.id,
        )?;
        let tx_id = outcomes.first().and_then(|o| o.tx_id);
        Ok(ExecOutcome {
            data: json!({ "outcomes": outcomes }),
            warnings: Vec::new(),
            target_table: first_table,
            affected_rows: total_rows,
            tx_id,
            dry_run_executed: false,
        })
    }

    pub(crate) fn requires_tier2_approval(
        &self,
        identity: &CallerIdentity,
        action: ActionId,
        dry_report: &DryRunReport,
    ) -> bool {
        let is_non_interactive = !(identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli));
        if !is_non_interactive || !self.tracker.config().require_approval_for_tier2 {
            return false;
        }
        action.meta().risk == RiskTier::HighImpact || dry_report.cascade_rows > 0
    }

    pub(crate) fn dispatch_record_upsert(
        &self,
        identity: &CallerIdentity,
        request: &RequestEnvelope,
        server_now_ms: i64,
    ) -> Result<ExecOutcome, ApiError> {
        let p: RecordUpsertPayload = parse_payload(&request.payload)?;
        let catalog = self.db.catalog()?;
        let resolver = CatalogResolver::new(&catalog);
        let table = resolver.resolve_table(&p.table)?;
        check_table_read(identity, table.id)?;
        check_table_write(identity, table.id)?;
        let match_cols = resolver.resolve_column_list(table.id, &p.match_columns)?;
        let values = resolver.resolve_record_values(table.id, &p.values)?;
        check_relation_values_scope(identity, &catalog, table.id, &values)?;
        if request.dry_run {
            let (report, inserted) = self.db.upsert_record_dry_run(
                table.id,
                &match_cols,
                &values,
                request.preconditions,
            )?;
            return Ok(ExecOutcome {
                data: json!({ "report": report, "inserted": inserted }),
                warnings: Vec::new(),
                target_table: Some(table.id),
                affected_rows: report.affected_rows,
                tx_id: None,
                dry_run_executed: true,
            });
        }
        self.tracker.check_budget(identity, 1, server_now_ms)?;
        let (outcome, inserted) = self.db.upsert_record_with_preconditions(
            table.id,
            &match_cols,
            &values,
            request.preconditions,
            identity.kind,
            &identity.id,
        )?;
        Ok(ExecOutcome {
            data: json!({ "outcome": outcome, "inserted": inserted }),
            warnings: Vec::new(),
            target_table: Some(table.id),
            affected_rows: 1,
            tx_id: outcome.tx_id,
            dry_run_executed: false,
        })
    }

    pub(crate) fn dispatch_script_run(
        &self,
        identity: &CallerIdentity,
        action: ActionId,
        request: &RequestEnvelope,
        qctx: &QueryContext,
        server_now_ms: i64,
        script_cancel: Option<&ScriptCancelToken>,
    ) -> Result<ExecOutcome, ApiError> {
        let p: ScriptRunPayload = parse_payload(&request.payload)?;
        let catalog = self.db.catalog()?;
        let script = CatalogResolver::new(&catalog).resolve_script(&p.script)?;
        check_script_exec(identity, script.id)?;
        if let Some(tid) = script.table_id {
            check_table_write(identity, tid)?;
        }
        if let Some(exp_sv) = request.preconditions.expected_schema_version
            && catalog.schema_version != exp_sv
        {
            return Err(ApiError::new(
                ApiErrorCode::SchemaVersionConflict,
                format!(
                    "schema version conflict: expected v{}, found v{}",
                    exp_sv.0, catalog.schema_version.0
                ),
            ));
        }
        if let Some(exp_rev) = request.preconditions.expected_revision {
            let rev = self.db.current_change_revision()?;
            if rev != exp_rev {
                return Err(ApiError::new(
                    ApiErrorCode::Conflict,
                    format!("revision conflict: expected {exp_rev}, found {rev}"),
                ));
            }
        }
        if request.dry_run {
            let out = self
                .db
                .dry_run_action_script(script.id, &p.input, qctx, script_cancel)?;
            return Ok(ExecOutcome {
                data: json!({ "script_id": script.id, "result": out }),
                warnings: Vec::new(),
                target_table: script.table_id,
                affected_rows: 0,
                tx_id: None,
                dry_run_executed: true,
            });
        }
        self.tracker.check_budget(identity, 1, server_now_ms)?;
        let is_non_interactive = !(identity.interactive_human
            && matches!(identity.kind, CallerKind::ManualUi | CallerKind::Cli));
        if is_non_interactive && self.tracker.config().require_approval_for_tier2 {
            let plan_hash = compute_plan_hash(
                self.db.manifest().db_id,
                catalog.schema_version,
                action,
                &request.payload,
                1,
            );
            self.tracker.verify_approval(
                identity,
                &plan_hash,
                request.approval_plan_hash.as_deref(),
                server_now_ms,
                1,
                0,
            )?;
        }
        let out = self
            .db
            .run_action_script(script.id, &p.input, qctx, script_cancel)?;
        Ok(ExecOutcome {
            data: json!({ "script_id": script.id, "result": out }),
            warnings: Vec::new(),
            target_table: script.table_id,
            affected_rows: 1,
            tx_id: None,
            dry_run_executed: false,
        })
    }

    pub(crate) fn dispatch_undo_own_tx(
        &self,
        identity: &CallerIdentity,
        request: &RequestEnvelope,
        server_now_ms: i64,
    ) -> Result<ExecOutcome, ApiError> {
        let p: UndoOwnTxPayload = parse_payload(&request.payload)?;
        if let Some(exp_sv) = request.preconditions.expected_schema_version {
            let sv = self.db.catalog()?.schema_version;
            if sv != exp_sv {
                return Err(ApiError::new(
                    ApiErrorCode::SchemaVersionConflict,
                    format!(
                        "schema version conflict: expected v{}, found v{}",
                        exp_sv.0, sv.0
                    ),
                ));
            }
        }
        if let Some(exp_rev) = request.preconditions.expected_revision {
            let rev = self.db.current_change_revision()?;
            if rev != exp_rev {
                return Err(ApiError::new(
                    ApiErrorCode::Conflict,
                    format!("revision conflict: expected {exp_rev}, found {rev}"),
                ));
            }
        }
        self.tracker.check_budget(identity, 1, server_now_ms)?;
        let outcome = self.db.undo_own_tx(p.tx_id, identity.kind, &identity.id)?;
        Ok(ExecOutcome {
            data: json!({ "outcome": outcome }),
            warnings: Vec::new(),
            target_table: outcome.table_id,
            affected_rows: 1,
            tx_id: outcome.tx_id,
            dry_run_executed: false,
        })
    }
}
