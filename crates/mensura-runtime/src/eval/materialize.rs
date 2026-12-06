//! Orchestration: materializing every view of a program into the backend,
//! in dependency order.

use std::collections::BTreeMap;

use mensura_types::ResolvedProgram;

use crate::backend::{StorageBackend, StorageError};

use super::{Contracts, EvalError, SourceTable, align, eval_view_table};

/// A `mensura run` failure past the frontend: storage or evaluation.
#[derive(Debug)]
pub enum RunError {
    Storage(StorageError),
    Eval(EvalError),
    /// A failure while evaluating or writing one view, named so that a
    /// server can report which view is stale (ADR 0045 decision 5).
    View {
        name: String,
        error: Box<RunError>,
    },
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Storage(e) => write!(f, "{e}"),
            RunError::Eval(e) => write!(f, "{e}"),
            RunError::View { name, error } => write!(f, "view `{name}`: {error}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<StorageError> for RunError {
    fn from(e: StorageError) -> Self {
        RunError::Storage(e)
    }
}

impl From<EvalError> for RunError {
    fn from(e: EvalError) -> Self {
        RunError::Eval(e)
    }
}

/// What [`materialize_views`] produced: the log position every view now
/// reflects (ADR 0045 decision 5), and each view's name and row count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Materialized {
    pub position: u64,
    pub views: Vec<(String, usize)>,
}

/// Materialize every view of a resolved program over `backend`, in the
/// dependency order the checker fixed (ADR 0042,
/// `docs/toolkit/04-processing-layer.md`): gather the sources, evaluate the
/// body, replace the view table's contents.
///
/// The log position is read first, and every source and watermark is read
/// after it in the same snapshot, so each view is recorded at a position
/// it exactly reflects: this is prefix consistency (ADR 0045 decision 5),
/// and it is what makes a served view equal to what this function computes
/// over the database after writes `1..N`.
pub fn materialize_views<B: StorageBackend>(
    backend: &mut B,
    program: &ResolvedProgram,
) -> Result<Materialized, RunError> {
    let position = backend.position()?;

    // The intake contracts and their watermarks, read once per run *before*
    // any evaluation (ADR 0037 decision 4).  Reading them here rather than
    // mid-pipeline is what keeps `eval_view` a pure function of its inputs,
    // so two runs over one database agree.  Every contract is read, not only
    // those of the stores a view names: a view reading another view reaches
    // the upstream store's contract through the table's origin.
    let mut contracts = Contracts::new();
    for schema in &program.schemas {
        if schema.lateness.is_empty() {
            continue;
        }
        let shape = schema.shape();
        let mut per_store = Vec::new();
        for contract in &schema.lateness {
            let marks = backend.watermarks(&shape, contract)?;
            per_store.push((contract.clone(), marks));
        }
        contracts.insert(schema.store.clone(), per_store);
    }

    // Each view's evaluated table, for the views that read it.  Handed over
    // in memory rather than rescanned, since the materialized rows lose the
    // runtime's mirror of the window and reduction facts (ADR 0042
    // decision 3).
    let mut evaluated: BTreeMap<String, SourceTable> = BTreeMap::new();
    let mut out = Vec::new();
    let definitions = crate::fingerprint::view_definitions(program);
    for plan in &program.views {
        let mut sources = BTreeMap::new();
        for name in &plan.sources {
            let table = if let Some(view) = evaluated.get(name) {
                view.clone()
            } else if let Some(schema) = program.schemas.iter().find(|s| &s.store == name) {
                SourceTable::from_store(schema, backend.scan(&schema.shape())?)
            } else {
                return Err(EvalError {
                    message: format!(
                        "internal: view `{}` reads unknown source `{name}`",
                        plan.name
                    ),
                }
                .into());
            };
            sources.insert(name.clone(), table);
        }
        let in_view = |error: RunError| RunError::View {
            name: plan.name.clone(),
            error: Box::new(error),
        };
        let table = eval_view_table(plan, &sources, &contracts).map_err(|e| in_view(e.into()))?;
        let rows = align(plan, table.clone()).map_err(|e| in_view(e.into()))?;
        backend
            .materialize_view(&plan.shape(), &definitions[&plan.name], &rows, position)
            .map_err(|e| in_view(e.into()))?;
        out.push((plan.name.clone(), rows.len()));
        evaluated.insert(plan.name.clone(), table);
    }
    Ok(Materialized {
        position,
        views: out,
    })
}
