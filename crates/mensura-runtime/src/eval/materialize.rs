//! Orchestration: materializing every view of a program into the backend,
//! in dependency order.

use std::collections::{BTreeMap, BTreeSet};

use mensura_types::ResolvedProgram;

use crate::backend::{StorageBackend, StorageError};
use crate::value::Value;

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
/// reflects (ADR 0045 decision 5), each view's name and row count, the
/// outputs dropped as unrepresentable or by an unmatched `lookup_total`
/// row, and the views those drops degrade (ADR 0060 decision 3, ADR 0065).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Materialized {
    pub position: u64,
    pub views: Vec<(String, usize)>,
    pub dropped: Vec<DroppedOutput>,
    /// The views with drops of their own or reading a degraded view.
    pub degraded: BTreeSet<String>,
}

/// One output a view could not compute (ADR 0060 decision 3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedOutput {
    pub view: String,
    /// The dropped key, each column with its value's text; `None` when no
    /// single key could carry the failure, so the whole output was dropped.
    pub key: Option<Vec<(String, String)>>,
    pub reason: String,
}

impl std::fmt::Display for DroppedOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.key {
            Some(key) => {
                let key: Vec<String> = key.iter().map(|(c, v)| format!("{c} = {v}")).collect();
                write!(
                    f,
                    "view `{}`: dropped ({}): {}",
                    self.view,
                    key.join(", "),
                    self.reason
                )
            }
            None => write!(
                f,
                "view `{}`: dropped every output: {}",
                self.view, self.reason
            ),
        }
    }
}

/// Split a view's evaluated table into the rows to store and the outputs to
/// drop: a key with an unrepresentable value in any of its rows is dropped
/// whole, so a key never keeps part of its rows (ADR 0060 decision 3).
fn drop_unrepresentable(view: &str, table: &SourceTable) -> (SourceTable, Vec<DroppedOutput>) {
    let nkeys = table.key_len();
    let mut failed: BTreeMap<Vec<String>, String> = BTreeMap::new();
    for row in &table.rows {
        let reason = row.iter().enumerate().find_map(|(i, v)| match v {
            Value::Unrepresentable(reason) => Some(format!("`{}`: {reason}", table.column_name(i))),
            _ => None,
        });
        if let Some(reason) = reason {
            let key: Vec<String> = row[..nkeys].iter().map(Value::grain_key).collect();
            failed.entry(key).or_insert(reason);
        }
    }
    let mut kept = table.clone();
    if failed.is_empty() {
        return (kept, Vec::new());
    }
    kept.rows.retain(|row| {
        let key: Vec<String> = row[..nkeys].iter().map(Value::grain_key).collect();
        !failed.contains_key(&key)
    });
    let names: Vec<String> = (0..nkeys).map(|i| table.column_name(i)).collect();
    let dropped = failed
        .into_iter()
        .map(|(key, reason)| DroppedOutput {
            view: view.to_string(),
            key: Some(names.iter().cloned().zip(key).collect()),
            reason,
        })
        .collect();
    (kept, dropped)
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
    let mut dropped = Vec::new();
    let mut degraded = BTreeSet::new();
    // The views whose whole output was dropped: a view reading one has no
    // input to evaluate, so its whole output is dropped too.
    let mut wholly_dropped = BTreeSet::new();
    let definitions = crate::fingerprint::view_definitions(program);
    for plan in &program.views {
        let in_view = |error: RunError| RunError::View {
            name: plan.name.clone(),
            error: Box::new(error),
        };
        let mut drop_all = plan
            .sources
            .iter()
            .find(|name| wholly_dropped.contains(*name))
            .map(|name| format!("it reads `{name}`, whose every output was dropped"));
        let mut sources = BTreeMap::new();
        if drop_all.is_none() {
            for name in &plan.sources {
                // A view's table is handed over with its unrepresentable
                // values still in it, so a view reading it drops exactly the
                // outputs that depend on them rather than computing over the
                // rows that survived (ADR 0060 decision 3).
                let table = if let Some(view) = evaluated.get(name) {
                    view.clone()
                } else if let Some(schema) = program.schemas.iter().find(|s| &s.store == name) {
                    SourceTable::from_store(schema, backend.scan(&schema.shape())?)
                } else {
                    return Err(EvalError::from(format!(
                        "internal: view `{}` reads unknown source `{name}`",
                        plan.name
                    ))
                    .into());
                };
                sources.insert(name.clone(), table);
            }
        }
        let mut stored = Vec::new();
        if drop_all.is_none() {
            match eval_view_table(plan, &sources, &contracts) {
                Ok(table) => {
                    let (kept, drops) = drop_unrepresentable(&plan.name, &table);
                    stored = align(plan, kept).map_err(|e| in_view(e.into()))?;
                    if !drops.is_empty() {
                        degraded.insert(plan.name.clone());
                    }
                    dropped.extend(drops);
                    evaluated.insert(plan.name.clone(), table);
                }
                Err(e) if e.drops_output => drop_all = Some(e.message),
                Err(e) => return Err(in_view(e.into())),
            }
        }
        if let Some(reason) = drop_all {
            wholly_dropped.insert(plan.name.clone());
            degraded.insert(plan.name.clone());
            dropped.push(DroppedOutput {
                view: plan.name.clone(),
                key: None,
                reason,
            });
        }
        if plan.sources.iter().any(|name| degraded.contains(name)) {
            degraded.insert(plan.name.clone());
        }
        backend
            .materialize_view(&plan.shape(), &definitions[&plan.name], &stored, position)
            .map_err(|e| in_view(e.into()))?;
        out.push((plan.name.clone(), stored.len()));
    }
    Ok(Materialized {
        position,
        views: out,
        dropped,
        degraded,
    })
}
