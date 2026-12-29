//! Stage-2 transactional action script and trigger runner bridged safely via `std::thread::scope`
//! so host SQLite transactions stay on the caller thread with `#![forbid(unsafe_code)]`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use rquickjs::{Ctx, Exception, Function, Object, Value};
use serde_json::{Map as JsonMap, Value as JsonValue};
use skra_model::{QueryContext, RecordId, ScriptDef, ScriptTrust};

use crate::bridge::{SandboxIntrinsics, build_query_ctx_js};
use crate::error::{
    MAX_JS_JSON_BYTES, MAX_SCRIPT_OPS_PER_RUN, MAX_SCRIPT_SOURCE_BYTES, MAX_TRIGGER_DEPTH,
    ScriptCancelToken, ScriptError, ScriptLimits,
};
use crate::sandbox::{
    HardenedSlot, clear_interrupt_handler, install_interrupt_handler_with_deadline_and_abort,
    map_qjs_error,
};

/// Default cumulative trigger invocation budget for a single transaction.
pub const DEFAULT_MAX_TRIGGERS_PER_TX: usize = MAX_TRIGGER_DEPTH * 8;

#[derive(Debug)]
struct ScriptExecutionBudgetInner {
    ops_used: AtomicUsize,
    trigger_invocations: AtomicUsize,
    deadline: Instant,
    has_timeout: bool,
    timeout_ms: u64,
    max_total_ops: usize,
    max_total_triggers: usize,
    cancel_token: Option<ScriptCancelToken>,
}

/// Shared cumulative execution budget across an action script and all triggers it transitively
/// invokes within a single transaction.
///
/// Cloning this handle shares the same underlying atomic counters, deadline, and cancel token.
#[derive(Clone, Debug)]
pub struct ScriptExecutionBudget {
    inner: Arc<ScriptExecutionBudgetInner>,
}

impl ScriptExecutionBudget {
    /// Creates a new shared budget capped by `limits.timeout_ms`, `max_ops`, `max_triggers`,
    /// and an optional cooperative `cancel_token`.
    #[must_use]
    pub fn new(
        limits: ScriptLimits,
        max_ops: usize,
        max_triggers: usize,
        cancel_token: Option<ScriptCancelToken>,
    ) -> Self {
        let has_timeout = limits.timeout_ms > 0;
        let deadline = if has_timeout {
            Instant::now()
                .checked_add(Duration::from_millis(limits.timeout_ms))
                .unwrap_or_else(Instant::now)
        } else {
            Instant::now()
        };
        Self {
            inner: Arc::new(ScriptExecutionBudgetInner {
                ops_used: AtomicUsize::new(0),
                trigger_invocations: AtomicUsize::new(0),
                deadline,
                has_timeout,
                timeout_ms: limits.timeout_ms,
                max_total_ops: max_ops,
                max_total_triggers: max_triggers,
                cancel_token,
            }),
        }
    }

    /// Consumes one database host operation from the shared transaction budget.
    ///
    /// # Errors
    /// Returns [`ScriptError::Cancelled`], [`ScriptError::Timeout`], or
    /// [`ScriptError::OperationLimitExceeded`] if the budget is exhausted.
    pub fn try_consume_op(&self) -> Result<(), ScriptError> {
        if self
            .inner
            .cancel_token
            .as_ref()
            .is_some_and(ScriptCancelToken::is_cancelled)
        {
            return Err(ScriptError::Cancelled);
        }
        if self.is_expired() {
            return Err(ScriptError::Timeout {
                timeout_ms: self.inner.timeout_ms,
            });
        }
        let prev = self.inner.ops_used.fetch_add(1, Ordering::AcqRel);
        if prev >= self.inner.max_total_ops {
            return Err(ScriptError::OperationLimitExceeded {
                max_ops: self.inner.max_total_ops,
            });
        }
        Ok(())
    }

    /// Consumes one trigger invocation from the shared transaction budget.
    ///
    /// # Errors
    /// Returns [`ScriptError::Cancelled`], [`ScriptError::Timeout`], or
    /// [`ScriptError::TriggerReentrancyExceeded`] if the trigger fan-out limit is exceeded.
    pub fn try_enter_trigger(&self) -> Result<(), ScriptError> {
        if self
            .inner
            .cancel_token
            .as_ref()
            .is_some_and(ScriptCancelToken::is_cancelled)
        {
            return Err(ScriptError::Cancelled);
        }
        if self.is_expired() {
            return Err(ScriptError::Timeout {
                timeout_ms: self.inner.timeout_ms,
            });
        }
        let prev = self
            .inner
            .trigger_invocations
            .fetch_add(1, Ordering::AcqRel);
        if prev >= self.inner.max_total_triggers {
            return Err(ScriptError::TriggerReentrancyExceeded {
                max_depth: self.inner.max_total_triggers,
            });
        }
        Ok(())
    }

    /// Returns `true` if this budget's wall-clock deadline has elapsed.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        self.inner.has_timeout && Instant::now() >= self.inner.deadline
    }

    /// Returns remaining wall-clock milliseconds (`0` when expired, `u64::MAX` if unbounded).
    #[must_use]
    pub fn remaining_ms(&self) -> u64 {
        if !self.inner.has_timeout {
            return u64::MAX;
        }
        let now = Instant::now();
        if now >= self.inner.deadline {
            return 0;
        }
        u64::try_from(
            self.inner
                .deadline
                .saturating_duration_since(now)
                .as_millis(),
        )
        .unwrap_or(u64::MAX)
        .max(1)
    }

    /// Returns the optional cooperative cancellation token attached to this budget.
    #[must_use]
    pub fn cancel_token(&self) -> Option<&ScriptCancelToken> {
        self.inner.cancel_token.as_ref()
    }

    /// Returns the cumulative number of host operations consumed so far.
    #[must_use]
    pub fn ops_used(&self) -> usize {
        self.inner.ops_used.load(Ordering::Acquire)
    }

    /// Returns the cumulative number of trigger invocations consumed so far.
    #[must_use]
    pub fn trigger_invocations(&self) -> usize {
        self.inner.trigger_invocations.load(Ordering::Acquire)
    }

    fn effective_deadline(&self) -> Option<Instant> {
        self.inner.has_timeout.then_some(self.inner.deadline)
    }
}

/// Host database operations exposed to Stage-2 trusted action scripts and triggers (`db.*`).
///
/// Implemented by `skra-storage` inside an active SQLite transaction so any script throw,
/// timeout, OOM, or hard validation failure rolls back atomically.
pub trait ScriptDbHost {
    /// Reads a single active record from `table_api` as a JSON object keyed by column `api_name`.
    ///
    /// # Errors
    /// Returns [`ScriptError::HostError`] if the table does not exist or reading fails.
    fn get_record(
        &mut self,
        table_api: &str,
        record_id: RecordId,
    ) -> Result<Option<JsonValue>, ScriptError>;

    /// Inserts a new record into `table_api` using column `api_name` -> JSON values.
    ///
    /// # Errors
    /// Returns [`ScriptError::HostError`] on validation or storage errors.
    fn insert_record(
        &mut self,
        table_api: &str,
        values: JsonMap<String, JsonValue>,
    ) -> Result<RecordId, ScriptError>;

    /// Patches an existing active record in `table_api`.
    ///
    /// # Errors
    /// Returns [`ScriptError::HostError`] on validation or storage errors.
    fn update_record(
        &mut self,
        table_api: &str,
        record_id: RecordId,
        patch: JsonMap<String, JsonValue>,
    ) -> Result<(), ScriptError>;

    /// Soft-deletes an active record in `table_api`.
    ///
    /// # Errors
    /// Returns [`ScriptError::HostError`] on referential integrity or storage errors.
    fn soft_delete_record(
        &mut self,
        table_api: &str,
        record_id: RecordId,
    ) -> Result<(), ScriptError>;
}

enum HostRequest {
    Get {
        table_api: String,
        record_id: RecordId,
        reply: mpsc::SyncSender<Result<Option<JsonValue>, ScriptError>>,
    },
    Insert {
        table_api: String,
        values: JsonMap<String, JsonValue>,
        reply: mpsc::SyncSender<Result<RecordId, ScriptError>>,
    },
    Update {
        table_api: String,
        record_id: RecordId,
        patch: JsonMap<String, JsonValue>,
        reply: mpsc::SyncSender<Result<(), ScriptError>>,
    },
    SoftDelete {
        table_api: String,
        record_id: RecordId,
        reply: mpsc::SyncSender<Result<(), ScriptError>>,
    },
}

const fn is_fatal_host_error(err: &ScriptError) -> bool {
    matches!(
        err,
        ScriptError::Timeout { .. }
            | ScriptError::Cancelled
            | ScriptError::MemoryLimitExceeded { .. }
            | ScriptError::TriggerReentrancyExceeded { .. }
            | ScriptError::OperationLimitExceeded { .. }
            | ScriptError::UntrustedScript
    )
}

/// Executes a trusted, enabled, non-archived Stage-2 action or trigger script in a fresh isolated
/// QuickJS-ng context using a fresh default [`ScriptExecutionBudget`].
///
/// Enforces:
/// - `script.trust_state == ScriptTrust::Trusted`, `script.enabled`, `script.archived_at.is_none()`
/// - `limits` (memory, stack, wall-clock timeout, cooperative cancel)
/// - `MAX_SCRIPT_OPS_PER_RUN` total `db.*` operations per invocation
/// - Immediate un-catchable abort on any fatal error (timeout, OOM, cancel, op limit, re-entrancy)
/// - Complete isolation (fresh context per run; `eval`/`Function` disabled)
///
/// # Errors
/// Returns [`ScriptError`] on untrusted/disabled script, limit violation, host error, or JS throw.
pub fn run_action_script(
    script: &ScriptDef,
    input: &JsonValue,
    qctx: &QueryContext,
    limits: ScriptLimits,
    cancel_token: Option<&ScriptCancelToken>,
    host: &mut dyn ScriptDbHost,
) -> Result<JsonValue, ScriptError> {
    let budget = ScriptExecutionBudget::new(
        limits,
        MAX_SCRIPT_OPS_PER_RUN,
        DEFAULT_MAX_TRIGGERS_PER_TX,
        cancel_token.cloned(),
    );
    run_action_script_with_budget(script, input, qctx, limits, &budget, host)
}

/// Executes a trusted, enabled, non-archived Stage-2 action or trigger script in a fresh isolated
/// QuickJS-ng context while enforcing a shared [`ScriptExecutionBudget`] across nested triggers.
///
/// # Errors
/// Returns [`ScriptError`] on untrusted/disabled script, budget/limit exhaustion, host error,
/// or JS exception.
#[allow(clippy::too_many_lines)]
pub fn run_action_script_with_budget(
    script: &ScriptDef,
    input: &JsonValue,
    qctx: &QueryContext,
    limits: ScriptLimits,
    budget: &ScriptExecutionBudget,
    host: &mut dyn ScriptDbHost,
) -> Result<JsonValue, ScriptError> {
    if script.trust_state != ScriptTrust::Trusted {
        return Err(ScriptError::UntrustedScript);
    }
    if !script.enabled || script.archived_at.is_some() {
        return Err(ScriptError::Evaluation(
            "script is disabled or archived".to_owned(),
        ));
    }
    if script.source.len() > MAX_SCRIPT_SOURCE_BYTES {
        return Err(ScriptError::SourceTooLarge {
            max_bytes: MAX_SCRIPT_SOURCE_BYTES,
        });
    }
    if budget
        .cancel_token()
        .is_some_and(ScriptCancelToken::is_cancelled)
    {
        return Err(ScriptError::Cancelled);
    }
    if budget.is_expired() || budget.remaining_ms() == 0 {
        return Err(ScriptError::Timeout {
            timeout_ms: limits.timeout_ms,
        });
    }

    let source = script.source.clone();
    let input_json = serde_json::to_string(input)
        .map_err(|e| ScriptError::Evaluation(format!("input encode failed: {e}")))?;
    let qctx_owned = *qctx;
    let cancel_owned = budget.cancel_token().cloned();
    let budget_deadline = budget.effective_deadline();
    let abort_flag = Arc::new(AtomicBool::new(false));
    let worker_abort = Arc::clone(&abort_flag);

    let (req_tx, req_rx) = mpsc::channel::<HostRequest>();

    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            execute_action_worker(
                &source,
                &input_json,
                &qctx_owned,
                limits,
                cancel_owned.as_ref(),
                budget_deadline,
                worker_abort,
                &req_tx,
            )
        });

        let mut fatal_error: Option<ScriptError> = None;

        while let Ok(req) = req_rx.recv() {
            // Once a fatal error has occurred, immediately reject ALL further host requests
            // without touching `host` and force the worker to interrupt.
            if let Some(ref fatal) = fatal_error {
                abort_flag.store(true, Ordering::Release);
                reject_host_request(req, fatal);
                continue;
            }

            if let Err(err) = budget.try_consume_op() {
                fatal_error = Some(err.clone());
                abort_flag.store(true, Ordering::Release);
                reject_host_request(req, &err);
                continue;
            }

            match req {
                HostRequest::Get {
                    table_api,
                    record_id,
                    reply,
                } => {
                    let res = host.get_record(&table_api, record_id);
                    if let Err(ref err) = res
                        && is_fatal_host_error(err)
                    {
                        fatal_error = Some(err.clone());
                        abort_flag.store(true, Ordering::Release);
                    }
                    let _ = reply.send(res);
                }
                HostRequest::Insert {
                    table_api,
                    values,
                    reply,
                } => {
                    let res = host.insert_record(&table_api, values);
                    if let Err(ref err) = res
                        && is_fatal_host_error(err)
                    {
                        fatal_error = Some(err.clone());
                        abort_flag.store(true, Ordering::Release);
                    }
                    let _ = reply.send(res);
                }
                HostRequest::Update {
                    table_api,
                    record_id,
                    patch,
                    reply,
                } => {
                    let res = host.update_record(&table_api, record_id, patch);
                    if let Err(ref err) = res
                        && is_fatal_host_error(err)
                    {
                        fatal_error = Some(err.clone());
                        abort_flag.store(true, Ordering::Release);
                    }
                    let _ = reply.send(res);
                }
                HostRequest::SoftDelete {
                    table_api,
                    record_id,
                    reply,
                } => {
                    let res = host.soft_delete_record(&table_api, record_id);
                    if let Err(ref err) = res
                        && is_fatal_host_error(err)
                    {
                        fatal_error = Some(err.clone());
                        abort_flag.store(true, Ordering::Release);
                    }
                    let _ = reply.send(res);
                }
            }
        }

        let worker_res = worker
            .join()
            .unwrap_or_else(|_| Err(ScriptError::Evaluation("script worker panicked".to_owned())));
        if let Some(fatal) = fatal_error {
            return Err(fatal);
        }
        worker_res
    })
}

fn reject_host_request(req: HostRequest, fatal: &ScriptError) {
    match req {
        HostRequest::Get { reply, .. } => {
            let _ = reply.send(Err(fatal.clone()));
        }
        HostRequest::Insert { reply, .. } => {
            let _ = reply.send(Err(fatal.clone()));
        }
        HostRequest::Update { reply, .. } | HostRequest::SoftDelete { reply, .. } => {
            let _ = reply.send(Err(fatal.clone()));
        }
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn execute_action_worker(
    source: &str,
    input_json: &str,
    qctx: &QueryContext,
    limits: ScriptLimits,
    cancel_token: Option<&ScriptCancelToken>,
    cap_deadline: Option<Instant>,
    abort_flag: Arc<AtomicBool>,
    req_tx: &mpsc::Sender<HostRequest>,
) -> Result<JsonValue, ScriptError> {
    // Fresh context per action run -> 100% isolated even without cross-run reuse.
    let slot = HardenedSlot::new(limits, false, qctx)?;
    let interrupt_reason = install_interrupt_handler_with_deadline_and_abort(
        &slot.runtime,
        limits,
        cancel_token,
        cap_deadline,
        Some(abort_flag),
    );

    let res = slot.context.with(|ctx| -> Result<JsonValue, ScriptError> {
        let db_obj = build_db_host_object(&ctx, &slot.intrinsics, req_tx).map_err(|e| {
            map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
        })?;
        let input_val: Value<'_> = slot.intrinsics.json_parse(&ctx, input_json).map_err(|e| {
            map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
        })?;
        let qctx_obj = build_query_ctx_js(&ctx, qctx)
            .and_then(|o| slot.intrinsics.freeze_value(&ctx, o.into_value()))
            .map_err(|e| {
                map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })?;

        let func = slot.compile_action(&ctx, source, limits, &interrupt_reason)?;
        let ret: Value<'_> = func.call((db_obj, input_val, qctx_obj)).map_err(|e| {
            map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
        })?;

        if ret.is_null() || ret.is_undefined() {
            return Ok(JsonValue::Null);
        }
        let Some(s) = slot.intrinsics.json_stringify(&ctx, ret).map_err(|e| {
            map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
        })?
        else {
            return Ok(JsonValue::Null);
        };
        if s.len() > MAX_JS_JSON_BYTES {
            return Err(ScriptError::ResultTypeMismatch(format!(
                "action return JSON exceeds {MAX_JS_JSON_BYTES} bytes"
            )));
        }
        serde_json::from_str(&s).map_err(|e| ScriptError::Evaluation(e.to_string()))
    });

    clear_interrupt_handler(&slot.runtime);
    res
}

#[allow(clippy::too_many_lines)]
fn build_db_host_object<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    req_tx: &mpsc::Sender<HostRequest>,
) -> rquickjs::Result<Value<'js>> {
    let db = Object::new(ctx.clone())?;

    let tx_get = req_tx.clone();
    let parse_handle = intrinsics.json_parse.clone();
    let get_fn = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>, table_api: String, id_str: String| -> rquickjs::Result<Value<'js>> {
            let record_id: RecordId = id_str
                .parse()
                .map_err(|e| Exception::throw_type(&c, &format!("invalid RecordId: {e}")))?;
            let (rtx, rrx) = mpsc::sync_channel(1);
            tx_get
                .send(HostRequest::Get {
                    table_api,
                    record_id,
                    reply: rtx,
                })
                .map_err(|_| Exception::throw_internal(&c, "host channel closed"))?;
            let reply = rrx
                .recv()
                .map_err(|_| Exception::throw_internal(&c, "host reply dropped"))?;
            match reply {
                Ok(None) => Ok(Value::new_null(c)),
                Ok(Some(json_val)) => {
                    let s = serde_json::to_string(&json_val)
                        .map_err(|e| Exception::throw_internal(&c, &e.to_string()))?;
                    let parse_fn = parse_handle.clone().restore(&c)?;
                    parse_fn.call((s,))
                }
                Err(err) => Err(Exception::throw_message(&c, &err.to_string())),
            }
        },
    )?;

    let tx_ins = req_tx.clone();
    let stringify_ins = intrinsics.json_stringify.clone();
    let insert_fn = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>, table_api: String, values: Value<'js>| -> rquickjs::Result<String> {
            let map = js_value_to_json_object(&c, &stringify_ins, values)?;
            let (rtx, rrx) = mpsc::sync_channel(1);
            tx_ins
                .send(HostRequest::Insert {
                    table_api,
                    values: map,
                    reply: rtx,
                })
                .map_err(|_| Exception::throw_internal(&c, "host channel closed"))?;
            let reply = rrx
                .recv()
                .map_err(|_| Exception::throw_internal(&c, "host reply dropped"))?;
            match reply {
                Ok(rid) => Ok(rid.to_string()),
                Err(err) => Err(Exception::throw_message(&c, &err.to_string())),
            }
        },
    )?;

    let tx_upd = req_tx.clone();
    let stringify_upd = intrinsics.json_stringify.clone();
    let update_fn = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>,
              table_api: String,
              id_str: String,
              patch: Value<'js>|
              -> rquickjs::Result<()> {
            let record_id: RecordId = id_str
                .parse()
                .map_err(|e| Exception::throw_type(&c, &format!("invalid RecordId: {e}")))?;
            let map = js_value_to_json_object(&c, &stringify_upd, patch)?;
            let (rtx, rrx) = mpsc::sync_channel(1);
            tx_upd
                .send(HostRequest::Update {
                    table_api,
                    record_id,
                    patch: map,
                    reply: rtx,
                })
                .map_err(|_| Exception::throw_internal(&c, "host channel closed"))?;
            let reply = rrx
                .recv()
                .map_err(|_| Exception::throw_internal(&c, "host reply dropped"))?;
            match reply {
                Ok(()) => Ok(()),
                Err(err) => Err(Exception::throw_message(&c, &err.to_string())),
            }
        },
    )?;

    let tx_del = req_tx.clone();
    let del_fn = Function::new(
        ctx.clone(),
        move |c: Ctx<'js>, table_api: String, id_str: String| -> rquickjs::Result<()> {
            let record_id: RecordId = id_str
                .parse()
                .map_err(|e| Exception::throw_type(&c, &format!("invalid RecordId: {e}")))?;
            let (rtx, rrx) = mpsc::sync_channel(1);
            tx_del
                .send(HostRequest::SoftDelete {
                    table_api,
                    record_id,
                    reply: rtx,
                })
                .map_err(|_| Exception::throw_internal(&c, "host channel closed"))?;
            let reply = rrx
                .recv()
                .map_err(|_| Exception::throw_internal(&c, "host reply dropped"))?;
            match reply {
                Ok(()) => Ok(()),
                Err(err) => Err(Exception::throw_message(&c, &err.to_string())),
            }
        },
    )?;

    db.set("get", get_fn)?;
    db.set("insert", insert_fn)?;
    db.set("update", update_fn)?;
    db.set("softDelete", del_fn)?;
    intrinsics.freeze_value(ctx, db.into_value())
}

fn js_value_to_json_object<'js>(
    ctx: &Ctx<'js>,
    stringify_handle: &rquickjs::Persistent<Function<'static>>,
    val: Value<'js>,
) -> rquickjs::Result<JsonMap<String, JsonValue>> {
    let stringify_fn = stringify_handle.clone().restore(ctx)?;
    let out: Value<'js> = stringify_fn.call((val,))?;
    let Some(s_val) = out.as_string() else {
        return Err(Exception::throw_type(ctx, "expected JSON object"));
    };
    let s = s_val.to_string()?;
    if s.len() > MAX_JS_JSON_BYTES {
        return Err(Exception::throw_range(
            ctx,
            &format!("object payload exceeds {MAX_JS_JSON_BYTES} bytes"),
        ));
    }
    let parsed: JsonValue = serde_json::from_str(&s)
        .map_err(|e| Exception::throw_type(ctx, &format!("invalid JSON object: {e}")))?;
    match parsed {
        JsonValue::Object(map) => Ok(map),
        _ => Err(Exception::throw_type(ctx, "expected JSON object")),
    }
}
