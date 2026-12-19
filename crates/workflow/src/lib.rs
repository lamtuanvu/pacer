//! Workflow format, validation and the definitions store (S6.W1): the six step types and
//! edges, a strict parse of YAML and JSON, `validate` (every error at once with a path), the
//! condition language and prompt templates, `workflow.validate`, `workflow.add` and
//! `workflow.list`, and the five `pacer-dev` workflows compiled in as data.
//!
//! Validation accepts and rejects exactly what `src/workflow/{schema,validate,parse}.ts` do,
//! with the same error text; `tests/corpus.rs` replays a corpus the TypeScript validator
//! answered.
#![allow(clippy::result_large_err)]
pub mod bundled;
pub mod condition;
pub mod defs;
pub mod generate;
mod js;
mod ops;
pub mod parse;
pub mod plugin_store;
pub mod plugins;
pub mod question_link;
pub mod replan;
pub mod schema;
mod shape;
pub mod template;
pub mod validate;

pub use js::stringify as definition_json;
pub use ops::{ops, workflow_defs_stay_forwarded};
pub use shape::WorkflowError;
