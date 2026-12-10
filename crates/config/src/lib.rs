//! Byte-preserving strategy YAML edits. No public operation is registered here.

pub mod config_writes;
pub mod doc;
pub mod evidence;
pub mod execution;
pub mod executor_settings;
pub mod host;
mod js_semantics;
pub mod model;
mod notification_json;
pub mod notifications;
pub mod project_messaging;
mod sections;
pub mod ssh_config;
pub mod strategy;
pub mod strategy_write;
mod temp_file;
pub mod usage_refresh;
pub mod write;

pub use js_semantics::normalize_json;
pub use model::Strategy;
pub mod settings;

mod strategy_validation;
pub mod yaml_value;
