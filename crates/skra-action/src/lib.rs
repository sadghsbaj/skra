//! Unified Action Bus, scope & risk policy engine, dual `api_name`/UUIDv7 addressing,
//! shared Command Palette ranking, and deterministic protocol schema generation for Skra.
//!
//! Every surface (Desktop GPUI, Android Compose, `skra` CLI, Local IPC, MCP `stdio`,
//! opt-in Local HTTP, and AI/BYOK) routes through [`ActionDispatcher`] so validation,
//! optimistic concurrency, idempotency, dry-run simulation, security scopes, and audit
//! logging have a single source of truth.

#![forbid(unsafe_code)]

mod batch;
pub mod dispatcher;
mod dispatcher_helpers;
pub mod envelope;
pub mod error;
pub mod manifest;
mod mutations;
pub mod palette;
pub mod payloads;
pub mod policy;
pub mod registry;
mod registry_meta;
pub mod resolver;
mod scope_guards;

pub use dispatcher::{ActionDispatcher, DispatchOptions};
pub use envelope::{
    ApiWarning, CallerContext, CallerIdentity, EffectiveScope, IdempotencyMeta, IdempotencyStatus,
    PROTOCOL_VERSION, RequestEnvelope, ResponseEnvelope, ResponseMeta, SUPPORTED_PROTOCOL_VERSIONS,
};
pub use error::{ApiError, ApiErrorCode, ErrorCategory, FieldErrorDetail};
pub use manifest::{
    generate_actions_manifest, generate_envelope_schema, generate_errors_schema,
    generate_table_json_schema,
};
pub use palette::{PaletteCategory, PaletteItem, PaletteQuery, PaletteResult};
pub use policy::{ApprovalGrant, BlastRadiusConfig, BlastRadiusTracker, compute_plan_hash};
pub use registry::{
    ActionId, ActionMeta, IdempotencyPolicy, IntentExposure, McpExposure, RiskTier, Scope,
    Stability, command_action_id, schema_op_action_id,
};
pub use resolver::{CatalogResolver, EntityRef};
