//! Hardened QuickJS-ng sandbox runtime with memory/stack/interrupt enforcement,
//! deep primordial freezing, wrapper-injection-proof compilation, precompiled formula batch
//! execution, and poison-safe context management.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::{Context, Ctx, Error as QjsError, Function, Object, Persistent, Runtime, Value};
use skra_model::{CellValue, FormulaResultType, IsoDate, Locale, QueryContext};

use crate::ScriptRuntime;
use crate::bridge::{
    SANDBOX_BOOTSTRAP_JS, SandboxIntrinsics, build_query_ctx_js, cell_to_js, js_to_typed_cell,
    rust_date_bridge, rust_dec_bridge,
};
use crate::error::{MAX_SCRIPT_SOURCE_BYTES, ScriptCancelToken, ScriptError, ScriptLimits};
use crate::lexer::ensure_balanced_expression;

const VALIDATED_CACHE_CAPACITY: usize = 512;

const INTERRUPT_NONE: u8 = 0;
const INTERRUPT_TIMEOUT: u8 = 1;
const INTERRUPT_CANCELLED: u8 = 2;

/// Single projected `(api_name, value)` cell pair supplied to a formula `row`.
pub type FormulaField = (String, CellValue);

/// Projected related rows keyed by relation `api_name` supplied to a formula `rel`.
#[derive(Clone, Debug, Default)]
pub struct FormulaRelationInput {
    /// Relation `api_name` exposed as `rel.<api_name>` (or `row.<api_name>` for 1:N forward).
    pub api_name: String,
    /// `true` when this is a 1:N forward single-object relation (`row.<rel>` -> object or null).
    pub single: bool,
    /// Projected remote rows (at most 1 when `single == true`).
    pub rows: Vec<Vec<FormulaField>>,
}

/// Complete projected input for evaluating a formula on a single record.
#[derive(Clone, Debug, Default)]
pub struct FormulaRowInput {
    /// Projected local column values (strictly matching `FormulaConfig::dependencies`).
    pub fields: Vec<FormulaField>,
    /// Projected 1-hop related records (strictly matching `FormulaConfig::dependencies`).
    pub relations: Vec<FormulaRelationInput>,
}

/// Concrete QuickJS-ng implementation of [`ScriptRuntime`] plus typed formula evaluation.
pub struct QuickJsRuntime {
    validated_formulas: Mutex<HashSet<[u8; 32]>>,
}

impl Default for QuickJsRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl QuickJsRuntime {
    /// Creates a new QuickJS-ng runtime facade with an empty syntax-validation cache.
    #[must_use]
    pub fn new() -> Self {
        Self {
            validated_formulas: Mutex::new(HashSet::new()),
        }
    }

    /// Validates that `expr_source` is a balanced, strict-mode QuickJS-ng formula expression
    /// inside a hardened, interrupt-guarded sandbox (zero top-level execution at validate time).
    ///
    /// # Errors
    /// Returns [`ScriptError::SourceTooLarge`] or [`ScriptError::Evaluation`] on syntax errors.
    pub fn validate_formula_syntax(&self, expr_source: &str) -> Result<(), ScriptError> {
        if expr_source.len() > MAX_SCRIPT_SOURCE_BYTES {
            return Err(ScriptError::SourceTooLarge {
                max_bytes: MAX_SCRIPT_SOURCE_BYTES,
            });
        }
        ensure_balanced_expression(expr_source)
            .map_err(|e| ScriptError::Evaluation(e.to_string()))?;

        let hash = *blake3::hash(expr_source.as_bytes()).as_bytes();
        if let Ok(cache) = self.validated_formulas.lock()
            && cache.contains(&hash)
        {
            return Ok(());
        }

        let limits = ScriptLimits::formula_default();
        let qctx = epoch_query_context()?;
        let slot = HardenedSlot::new(limits, false, &qctx)?;
        let interrupt_reason = install_interrupt_handler(&slot.runtime, limits, None);
        let res = slot.context.with(|ctx| -> Result<(), ScriptError> {
            let _func = slot.compile_formula(&ctx, expr_source, limits, &interrupt_reason)?;
            Ok(())
        });
        clear_interrupt_handler(&slot.runtime);
        res?;

        if let Ok(mut cache) = self.validated_formulas.lock() {
            if cache.len() >= VALIDATED_CACHE_CAPACITY {
                cache.clear();
            }
            cache.insert(hash);
        }
        Ok(())
    }

    /// Validates that `script_source` compiles cleanly as a strict-mode Stage-2 action/trigger
    /// `FunctionBody` inside a hardened, interrupt-guarded sandbox (zero execution at validate time).
    ///
    /// # Errors
    /// Returns [`ScriptError::SourceTooLarge`] or [`ScriptError::Evaluation`] on syntax errors.
    pub fn validate_script_syntax(&self, script_source: &str) -> Result<(), ScriptError> {
        if script_source.len() > MAX_SCRIPT_SOURCE_BYTES {
            return Err(ScriptError::SourceTooLarge {
                max_bytes: MAX_SCRIPT_SOURCE_BYTES,
            });
        }
        let limits = ScriptLimits::formula_default();
        let qctx = epoch_query_context()?;
        let slot = HardenedSlot::new(limits, false, &qctx)?;
        let interrupt_reason = install_interrupt_handler(&slot.runtime, limits, None);
        let res = slot.context.with(|ctx| -> Result<(), ScriptError> {
            let _func = slot.compile_action(&ctx, script_source, limits, &interrupt_reason)?;
            Ok(())
        });
        clear_interrupt_handler(&slot.runtime);
        res
    }

    /// Evaluates a formula expression against a projected [`FormulaRowInput`] and [`QueryContext`].
    ///
    /// # Errors
    /// Returns [`ScriptError`] on timeout, cancellation, memory limit, JS throw, or type mismatch.
    #[allow(clippy::too_many_arguments)]
    pub fn eval_formula(
        &self,
        expr_source: &str,
        input: &FormulaRowInput,
        result_type: FormulaResultType,
        decimal_scale: u8,
        qctx: &QueryContext,
        limits: ScriptLimits,
        cancel_token: Option<&ScriptCancelToken>,
    ) -> Result<CellValue, ScriptError> {
        self.eval_formula_batch(
            expr_source,
            std::slice::from_ref(input),
            result_type,
            decimal_scale,
            qctx,
            limits,
            cancel_token,
        )?
        .into_iter()
        .next()
        .unwrap_or(Ok(CellValue::Null))
    }

    /// Compiles `expr_source` once inside a hardened QuickJS-ng context (with deep-frozen
    /// `globalThis` + primordials) and evaluates it across an entire batch of rows without
    /// re-parsing JS per row.
    ///
    /// If any row triggers OOM, timeout, or cancellation, the runtime slot is immediately
    /// discarded (never reused) and a clean runtime is created for remaining rows (or returns
    /// immediately on cancellation).
    ///
    /// # Errors
    /// Returns [`ScriptError`] if compilation/initialization fails or cancellation is triggered.
    #[allow(clippy::too_many_arguments)]
    pub fn eval_formula_batch(
        &self,
        expr_source: &str,
        rows: &[FormulaRowInput],
        result_type: FormulaResultType,
        decimal_scale: u8,
        qctx: &QueryContext,
        limits: ScriptLimits,
        cancel_token: Option<&ScriptCancelToken>,
    ) -> Result<Vec<Result<CellValue, ScriptError>>, ScriptError> {
        self.eval_formula_batch_with_deadline(
            expr_source,
            rows,
            result_type,
            decimal_scale,
            qctx,
            limits,
            cancel_token,
            None,
        )
    }

    /// Compiles `expr_source` once inside a hardened QuickJS-ng context and evaluates it across
    /// `rows`, enforcing an optional cumulative `batch_deadline`.
    ///
    /// Each row's QuickJS interrupt deadline is capped at `min(now + limits.timeout_ms, batch_deadline)`.
    /// Once `batch_deadline` expires, all remaining rows immediately return
    /// [`ScriptError::Timeout`].
    ///
    /// # Errors
    /// Returns [`ScriptError`] if compilation/initialization fails or cancellation is triggered.
    #[allow(clippy::too_many_arguments)]
    pub fn eval_formula_batch_with_deadline(
        &self,
        expr_source: &str,
        rows: &[FormulaRowInput],
        result_type: FormulaResultType,
        decimal_scale: u8,
        qctx: &QueryContext,
        limits: ScriptLimits,
        cancel_token: Option<&ScriptCancelToken>,
        batch_deadline: Option<Instant>,
    ) -> Result<Vec<Result<CellValue, ScriptError>>, ScriptError> {
        if expr_source.len() > MAX_SCRIPT_SOURCE_BYTES {
            return Err(ScriptError::SourceTooLarge {
                max_bytes: MAX_SCRIPT_SOURCE_BYTES,
            });
        }
        ensure_balanced_expression(expr_source)
            .map_err(|e| ScriptError::Evaluation(e.to_string()))?;
        if cancel_token.is_some_and(ScriptCancelToken::is_cancelled) {
            return Err(ScriptError::Cancelled);
        }
        if rows.is_empty() {
            self.validate_formula_syntax(expr_source)?;
            return Ok(Vec::new());
        }

        let mut results = Vec::with_capacity(rows.len());
        let mut slot: Option<CompiledFormulaSlot> = None;

        for input in rows {
            if cancel_token.is_some_and(ScriptCancelToken::is_cancelled) {
                return Err(ScriptError::Cancelled);
            }
            if let Some(bdl) = batch_deadline
                && Instant::now() >= bdl
            {
                results.push(Err(ScriptError::Timeout {
                    timeout_ms: limits.timeout_ms,
                }));
                continue;
            }
            if slot.is_none() {
                slot = Some(CompiledFormulaSlot::new(
                    expr_source,
                    limits,
                    qctx,
                    cancel_token,
                    batch_deadline,
                )?);
            }
            let Some(active) = slot.as_ref() else {
                return Err(ScriptError::Evaluation(
                    "failed to initialize formula sandbox slot".to_owned(),
                ));
            };

            let row_res = active.call_row(
                input,
                result_type,
                decimal_scale,
                limits,
                cancel_token,
                batch_deadline,
            );

            // Discard poisoned runtimes immediately on OOM, timeout, or cancellation.
            let poisoned = matches!(
                row_res,
                Err(ScriptError::Timeout { .. }
                    | ScriptError::MemoryLimitExceeded { .. }
                    | ScriptError::Cancelled)
            );
            if poisoned {
                slot = None;
            }
            if matches!(row_res, Err(ScriptError::Cancelled)) {
                return Err(ScriptError::Cancelled);
            }
            results.push(row_res);
        }
        Ok(results)
    }

    /// Evaluates a raw JS expression string returning its string representation under `limits`
    /// and an optional cooperative `cancel_token`.
    ///
    /// # Errors
    /// Returns [`ScriptError`] on timeout, cancellation, memory exhaustion, or JS exception.
    pub fn eval_expression_with_cancel(
        &self,
        source: &str,
        limits: ScriptLimits,
        cancel_token: Option<&ScriptCancelToken>,
    ) -> Result<String, ScriptError> {
        if source.len() > MAX_SCRIPT_SOURCE_BYTES {
            return Err(ScriptError::SourceTooLarge {
                max_bytes: MAX_SCRIPT_SOURCE_BYTES,
            });
        }
        ensure_balanced_expression(source).map_err(|e| ScriptError::Evaluation(e.to_string()))?;
        if cancel_token.is_some_and(ScriptCancelToken::is_cancelled) {
            return Err(ScriptError::Cancelled);
        }
        let default_ctx = epoch_query_context()?;
        let slot = HardenedSlot::new(limits, true, &default_ctx)?;
        slot.eval_raw_expression(source, limits, cancel_token)
    }
}

impl ScriptRuntime for QuickJsRuntime {
    fn eval_expression(&self, source: &str, limits: ScriptLimits) -> Result<String, ScriptError> {
        self.eval_expression_with_cancel(source, limits, None)
    }
}

fn epoch_query_context() -> Result<QueryContext, ScriptError> {
    let epoch_date =
        IsoDate::from_days_since_epoch(0).map_err(|e| ScriptError::Evaluation(e.to_string()))?;
    Ok(QueryContext::new(0, epoch_date, 0, Locale::En))
}

/// Owned, hardened QuickJS-ng `Runtime` + `Context` pair with captured intrinsics and
/// deep-frozen `globalThis` + primordials.
///
/// Field declaration order is load-bearing: `intrinsics` (`Persistent` handles) MUST drop
/// before `context`, which MUST drop before `runtime` so QuickJS frees all GC objects
/// cleanly before `JS_FreeRuntime`.
pub(crate) struct HardenedSlot {
    pub(crate) intrinsics: SandboxIntrinsics,
    pub(crate) context: Context,
    pub(crate) runtime: Runtime,
}

impl HardenedSlot {
    pub(crate) fn new(
        limits: ScriptLimits,
        freeze_primordials: bool,
        qctx: &QueryContext,
    ) -> Result<Self, ScriptError> {
        let runtime = Runtime::new().map_err(|e| ScriptError::Evaluation(e.to_string()))?;
        runtime.set_memory_limit(limits.max_memory_bytes);
        runtime.set_max_stack_size(limits.max_stack_bytes);
        let context =
            Context::full(&runtime).map_err(|e| ScriptError::Evaluation(e.to_string()))?;

        let today_str = qctx.local_today.to_string();
        let now_ms = qctx.now_utc_ms;

        let intrinsics = context.with(|ctx| -> Result<SandboxIntrinsics, ScriptError> {
            let dec_fn = Function::new(
                ctx.clone(),
                |c: Ctx<'_>, op: String, a: String, b: String, scale: i32| {
                    rust_dec_bridge(&c, &op, &a, &b, scale)
                },
            )
            .map_err(|e| ScriptError::Evaluation(e.to_string()))?;

            let date_fn = Function::new(
                ctx.clone(),
                |c: Ctx<'_>, op: String, a: String, b: String, delta: i32| {
                    rust_date_bridge(&c, &op, &a, &b, delta)
                },
            )
            .map_err(|e| ScriptError::Evaluation(e.to_string()))?;

            let today_fn = Function::new(ctx.clone(), move || today_str.clone())
                .map_err(|e| ScriptError::Evaluation(e.to_string()))?;
            #[allow(clippy::cast_precision_loss)]
            let now_f64 = now_ms as f64;
            let now_fn = Function::new(ctx.clone(), move || now_f64)
                .map_err(|e| ScriptError::Evaluation(e.to_string()))?;

            let bootstrap: Function<'_> = ctx
                .eval(SANDBOX_BOOTSTRAP_JS)
                .map_err(|e| map_qjs_error(&ctx, &e, limits, INTERRUPT_NONE))?;
            let handle: Object<'_> = bootstrap
                .call((dec_fn, date_fn, today_fn, now_fn, freeze_primordials))
                .map_err(|e| map_qjs_error(&ctx, &e, limits, INTERRUPT_NONE))?;
            SandboxIntrinsics::from_handle_obj(&ctx, &handle)
        })?;

        Ok(Self {
            intrinsics,
            context,
            runtime,
        })
    }

    pub(crate) fn compile_formula<'js>(
        &self,
        ctx: &Ctx<'js>,
        expr_source: &str,
        limits: ScriptLimits,
        interrupt_reason: &AtomicU8,
    ) -> Result<Function<'js>, ScriptError> {
        let compiler = self
            .intrinsics
            .compile_formula
            .clone()
            .restore(ctx)
            .map_err(|e| {
                map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })?;
        compiler
            .call((expr_source,))
            .map_err(|e| map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire)))
    }

    pub(crate) fn compile_action<'js>(
        &self,
        ctx: &Ctx<'js>,
        body_source: &str,
        limits: ScriptLimits,
        interrupt_reason: &AtomicU8,
    ) -> Result<Function<'js>, ScriptError> {
        let compiler = self
            .intrinsics
            .compile_action
            .clone()
            .restore(ctx)
            .map_err(|e| {
                map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })?;
        compiler
            .call((body_source,))
            .map_err(|e| map_qjs_error(ctx, &e, limits, interrupt_reason.load(Ordering::Acquire)))
    }

    fn eval_raw_expression(
        &self,
        source: &str,
        limits: ScriptLimits,
        cancel_token: Option<&ScriptCancelToken>,
    ) -> Result<String, ScriptError> {
        let interrupt_reason = install_interrupt_handler(&self.runtime, limits, cancel_token);
        let res = self.context.with(|ctx| -> Result<String, ScriptError> {
            let compiler = self
                .intrinsics
                .compile_raw_expr
                .clone()
                .restore(&ctx)
                .map_err(|e| {
                    map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?;
            let func: Function<'_> = compiler.call((source,)).map_err(|e| {
                map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })?;
            let val: Value<'_> = func.call(()).map_err(|e| {
                map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
            })?;
            if val.is_null() {
                return Ok("null".to_owned());
            }
            if val.is_undefined() {
                return Ok("undefined".to_owned());
            }
            let cell = js_to_typed_cell(
                &ctx,
                &self.intrinsics,
                val,
                FormulaResultType::Text,
                0,
                limits,
                &interrupt_reason,
            )?;
            match cell {
                CellValue::Text(s) => Ok(s),
                CellValue::Null => Ok("null".to_owned()),
                other => Ok(format!("{other:?}")),
            }
        });
        clear_interrupt_handler(&self.runtime);
        res
    }
}

/// Hardened slot holding a single precompiled QuickJS formula function and pre-built frozen
/// `qctx` object (`Persistent`) for zero-reparse batch evaluation across many rows.
///
/// Field declaration order is load-bearing: `func` and `qctx_obj` MUST drop before `slot`
/// (`intrinsics`, `context`, then `runtime`).
struct CompiledFormulaSlot {
    func: Persistent<Function<'static>>,
    qctx_obj: Persistent<Value<'static>>,
    slot: HardenedSlot,
}

impl CompiledFormulaSlot {
    fn new(
        expr_source: &str,
        limits: ScriptLimits,
        qctx: &QueryContext,
        cancel_token: Option<&ScriptCancelToken>,
        cap_deadline: Option<Instant>,
    ) -> Result<Self, ScriptError> {
        let slot = HardenedSlot::new(limits, true, qctx)?;
        let interrupt_reason = install_interrupt_handler_with_deadline_and_abort(
            &slot.runtime,
            limits,
            cancel_token,
            cap_deadline,
            None,
        );
        let built = slot.context.with(
            |ctx| -> Result<
                (Persistent<Function<'static>>, Persistent<Value<'static>>),
                ScriptError,
            > {
                let compiled =
                    slot.compile_formula(&ctx, expr_source, limits, &interrupt_reason)?;
                let qctx_val = build_query_ctx_js(&ctx, qctx)
                    .and_then(|o| slot.intrinsics.freeze_value(&ctx, o.into_value()))
                    .map_err(|e| {
                        map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                    })?;
                Ok((
                    Persistent::save(&ctx, compiled),
                    Persistent::save(&ctx, qctx_val),
                ))
            },
        );
        clear_interrupt_handler(&slot.runtime);
        let (func, qctx_obj) = built?;
        Ok(Self {
            func,
            qctx_obj,
            slot,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn call_row(
        &self,
        input: &FormulaRowInput,
        result_type: FormulaResultType,
        decimal_scale: u8,
        limits: ScriptLimits,
        cancel_token: Option<&ScriptCancelToken>,
        cap_deadline: Option<Instant>,
    ) -> Result<CellValue, ScriptError> {
        let interrupt_reason = install_interrupt_handler_with_deadline_and_abort(
            &self.slot.runtime,
            limits,
            cancel_token,
            cap_deadline,
            None,
        );
        let res = self
            .slot
            .context
            .with(|ctx| -> Result<CellValue, ScriptError> {
                let func = self.func.clone().restore(&ctx).map_err(|e| {
                    map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?;

                let row_obj = build_frozen_row_with_forward_rels(
                    &ctx,
                    &self.slot.intrinsics,
                    &input.fields,
                    &input.relations,
                )
                .map_err(|e| {
                    map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?;
                let rel_obj =
                    build_frozen_rel_object(&ctx, &self.slot.intrinsics, &input.relations)
                        .map_err(|e| {
                            map_qjs_error(
                                &ctx,
                                &e,
                                limits,
                                interrupt_reason.load(Ordering::Acquire),
                            )
                        })?;
                let qctx_obj = self.qctx_obj.clone().restore(&ctx).map_err(|e| {
                    map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?;

                let out: Value<'_> = func.call((row_obj, rel_obj, qctx_obj)).map_err(|e| {
                    map_qjs_error(&ctx, &e, limits, interrupt_reason.load(Ordering::Acquire))
                })?;
                js_to_typed_cell(
                    &ctx,
                    &self.slot.intrinsics,
                    out,
                    result_type,
                    decimal_scale,
                    limits,
                    &interrupt_reason,
                )
            });
        clear_interrupt_handler(&self.slot.runtime);
        res
    }
}

pub(crate) fn install_interrupt_handler(
    runtime: &Runtime,
    limits: ScriptLimits,
    cancel_token: Option<&ScriptCancelToken>,
) -> Arc<AtomicU8> {
    install_interrupt_handler_with_deadline_and_abort(runtime, limits, cancel_token, None, None)
}

pub(crate) fn install_interrupt_handler_with_deadline_and_abort(
    runtime: &Runtime,
    limits: ScriptLimits,
    cancel_token: Option<&ScriptCancelToken>,
    cap_deadline: Option<Instant>,
    extra_abort: Option<Arc<AtomicBool>>,
) -> Arc<AtomicU8> {
    let reason = Arc::new(AtomicU8::new(INTERRUPT_NONE));
    let reason_cb = Arc::clone(&reason);
    let row_deadline = if limits.timeout_ms > 0 {
        Instant::now().checked_add(Duration::from_millis(limits.timeout_ms))
    } else {
        None
    };
    let deadline = match (row_deadline, cap_deadline) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let cancel_flag: Option<Arc<AtomicBool>> = cancel_token.map(ScriptCancelToken::raw_flag);

    runtime.set_interrupt_handler(Some(Box::new(move || {
        if let Some(ref flag) = extra_abort
            && flag.load(Ordering::Acquire)
        {
            reason_cb.store(INTERRUPT_CANCELLED, Ordering::Release);
            return true;
        }
        if let Some(ref flag) = cancel_flag
            && flag.load(Ordering::Acquire)
        {
            reason_cb.store(INTERRUPT_CANCELLED, Ordering::Release);
            return true;
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            reason_cb.store(INTERRUPT_TIMEOUT, Ordering::Release);
            return true;
        }
        false
    })));
    reason
}

pub(crate) fn clear_interrupt_handler(runtime: &Runtime) {
    runtime.set_interrupt_handler(None);
}

pub(crate) fn map_qjs_error(
    ctx: &Ctx<'_>,
    err: &QjsError,
    limits: ScriptLimits,
    interrupt_reason: u8,
) -> ScriptError {
    if interrupt_reason == INTERRUPT_CANCELLED {
        let _ = ctx.catch();
        return ScriptError::Cancelled;
    }
    if interrupt_reason == INTERRUPT_TIMEOUT {
        let _ = ctx.catch();
        return ScriptError::Timeout {
            timeout_ms: limits.timeout_ms,
        };
    }
    if matches!(err, QjsError::Exception) {
        let caught = ctx.catch();
        if let Some(exc) = caught.as_exception() {
            let msg = exc.message().unwrap_or_default();
            if msg == "out of memory" {
                return ScriptError::MemoryLimitExceeded {
                    max_bytes: limits.max_memory_bytes,
                };
            }
            if let Some(stack) = exc.stack()
                && !stack.is_empty()
            {
                return ScriptError::Evaluation(format!("{msg} ({stack})"));
            }
            return ScriptError::Evaluation(msg);
        }
        if let Some(s) = caught.as_string()
            && let Ok(text) = s.to_string()
        {
            return ScriptError::Evaluation(text);
        }
    }
    let msg = err.to_string();
    if msg.to_lowercase().contains("out of memory") {
        return ScriptError::MemoryLimitExceeded {
            max_bytes: limits.max_memory_bytes,
        };
    }
    ScriptError::Evaluation(msg)
}

fn build_frozen_row_object<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    fields: &[FormulaField],
) -> rquickjs::Result<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    for (name, val) in fields {
        let js_val = cell_to_js(ctx, intrinsics, val)?;
        obj.set(name.as_str(), js_val)?;
    }
    intrinsics.freeze_value(ctx, obj.into_value())
}

fn build_frozen_row_with_forward_rels<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    fields: &[FormulaField],
    relations: &[FormulaRelationInput],
) -> rquickjs::Result<Value<'js>> {
    let obj = Object::new(ctx.clone())?;
    for (name, val) in fields {
        let js_val = cell_to_js(ctx, intrinsics, val)?;
        obj.set(name.as_str(), js_val)?;
    }
    for rel in relations.iter().filter(|r| r.single) {
        let val = if let Some(first) = rel.rows.first() {
            build_frozen_row_object(ctx, intrinsics, first)?
        } else {
            Value::new_null(ctx.clone())
        };
        obj.set(rel.api_name.as_str(), val)?;
    }
    intrinsics.freeze_value(ctx, obj.into_value())
}

fn build_frozen_rel_object<'js>(
    ctx: &Ctx<'js>,
    intrinsics: &SandboxIntrinsics,
    relations: &[FormulaRelationInput],
) -> rquickjs::Result<Value<'js>> {
    let rel_obj = Object::new(ctx.clone())?;
    for rel in relations {
        let arr = rquickjs::Array::new(ctx.clone())?;
        for (idx, fields) in rel.rows.iter().enumerate() {
            let row_val = build_frozen_row_object(ctx, intrinsics, fields)?;
            arr.set(idx, row_val)?;
        }
        let frozen_arr = intrinsics.freeze_value(ctx, arr.into_value())?;
        rel_obj.set(rel.api_name.as_str(), frozen_arr)?;
    }
    intrinsics.freeze_value(ctx, rel_obj.into_value())
}
