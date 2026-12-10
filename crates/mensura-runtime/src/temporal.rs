//! Temporal rules as the runtime uses them.
//!
//! The text grammar of `date` and `instant` is part of the scalar grammar
//! and lives in `mensura_syntax::temporal` (ADR 0057 decision 4); the
//! whole-millisecond predicate lives in `mensura_types::temporal`.  This
//! module gathers both under the path the evaluator and the backends use.

pub use mensura_syntax::temporal::{
    instant_to_ms, ms_to_instant, normalize_instant, validate_date,
};
/// The whole-millisecond predicate of ADR 0036 decision 6, shared with the
/// resolver's compile-time `lateness` check (ADR 0037): one implementation,
/// so the two sides of the boundary agree on the tolerance to the digit.
pub use mensura_types::temporal::whole_milliseconds;
