//! Name resolution and the resolved schema model for Mensura.
//!
//! Consumes the AST from `mensura-syntax` and produces [`Schema`]s, the
//! boundary IR the runtime materializes.  See `docs/language/02-stores.md`
//! for what a store is and `docs/toolkit/03-storage-backend.md` for how a
//! `Schema` becomes a table.

mod adapt;
mod blocks;
pub mod calendar;
mod consts;
pub mod expr_check;
pub mod facts;
mod lower;
pub mod math;
pub mod model;
mod modules;
pub mod pipe_check;
pub mod reach;
pub mod record;
pub mod refs;
pub mod resolve;
mod suggest;
pub mod table;
pub mod temporal;
pub mod text;
pub mod units;
pub mod zones;

pub use consts::{Scope, non_finite_reason, undefined_reason};
pub use expr_check::{Context, Note, Optionality, Ty, TypeError, type_expr};
pub use mensura_syntax::StoreKind;
pub use model::{
    Column, ColumnRole, ColumnType, Lateness, ResolvedProgram, Schema, TableShape, ViewPlan,
};
pub use pipe_check::{PipeTy, Sources, type_pipeline, type_view, type_view_body};
pub use reach::{Group, Reach, SplitReach, Touched};
pub use resolve::{ResolveError, resolve, resolve_with_facts};
pub use table::{
    Branch, Cardinality, Completeness, Content, Exhaustive, Lineage, Qualifiers, Side, SplitId,
    TableType, Totality,
};
pub use units::Dimension;
