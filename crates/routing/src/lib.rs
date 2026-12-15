//! Routing: the rules classifier and its `Classifier` seam, typed ranking and `route`,
//! project selection and policy errors, the machine guard and capacity, tool needs, host
//! and driver exclusions, and the enforcement exclusion (`src/classify/*`,
//! `src/engine/{machine,slots}.ts`, `src/core/{routing,project-policy}.ts`).
//!
//! The decision library (model inventory, candidates, ladder, explanations) is
//! `pacer-dispatch`, a sibling in the same layer: neither depends on the other, and the
//! operation handlers (`pacer-dispatch-ops`, `pacer-task-ops`) use both.
//! Everything here is pure or read-only except the `ollama` and hosted classifier adapters
//! (`classifier`), which make blocking HTTP calls, and the decision log append in `classify`.
//! Admission, reservations and launches stay with the operation handlers.
pub mod capacity;
pub mod classifier;
pub mod classifier_config;
pub mod classify;
pub mod enforcement;
pub mod machine;
pub mod needs;
pub mod project;
pub mod route;
pub mod runner;
pub mod support;
