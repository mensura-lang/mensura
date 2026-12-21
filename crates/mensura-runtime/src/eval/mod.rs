//! The batch evaluator of the processing layer
//! (`docs/toolkit/04-processing-layer.md`).
//!
//! Evaluates a checked view body ([`mensura_types::ViewPlan`]) over batches
//! of typed rows.  The checker has already established that the body is
//! well-typed, so evaluation cannot fail on shape; every "internal" error
//! here marks a case the frontend is supposed to have ruled out.  All Tier A
//! operations execute (`flat_map`, `map_bags`, `promote`, the joins,
//! `split`/`union`, `unpivot`), plus the Tier B stages `pivot` and `demote`
//! (Tier B only for their lineage effect, ADR 0020/0024; batch evaluation
//! is unaffected), and `assume` is an identity: its claim is checked at
//! compile time and trusted at runtime (`ROADMAP.md` M2).

use std::collections::BTreeMap;

use mensura_syntax::{BinOp, Expr, ExprKind, Stmt, flatten_app};
use mensura_types::{ColumnRole, ColumnType, Lateness, Schema, ViewPlan};

use crate::backend::Watermarks;
use crate::value::{OrderedEnum, Row, Value};

mod bags;
mod cast;
mod dense;
mod exact_sum;
mod fold;
mod join;
mod keys;
mod materialize;
mod rows;
mod scalar;
mod split;
mod windows;
mod work;

use bags::eval_map_bags;
use dense::eval_dense;
use join::{JoinKind, eval_join};
use keys::{eval_demote, eval_group_by, eval_pivot, eval_promote, eval_unpivot};
pub use materialize::{DroppedOutput, Materialized, RunError, materialize_views};
use rows::{eval_filter, eval_flat_map};
use split::{eval_bind, eval_split};
use windows::{eval_closed, eval_last, eval_window};

// The names the tests reach through `use super::*`.
#[cfg(test)]
use crate::temporal;
#[cfg(test)]
use cast::{CastMode, real_to_int};
#[cfg(test)]
use dense::{first_full_slot, last_closed_slot};
#[cfg(test)]
use mensura_types::ResolvedProgram;
#[cfg(test)]
use scalar::arithmetic;
#[cfg(test)]
use windows::window_starts;

/// A processing-layer failure.
#[derive(Clone, Debug, PartialEq)]
pub struct EvalError {
    pub message: String,
    /// Whether the failure comes from the data and no single output can
    /// carry it, so the view's whole output is dropped and reported: an
    /// unrepresentable result at a place that needs a concrete value (a
    /// key, a condition that shapes the table, an order; ADR 0060
    /// decision 3), or a `lookup_total` row with no match (ADR 0065).
    pub drops_output: bool,
}

impl From<String> for EvalError {
    fn from(message: String) -> Self {
        EvalError {
            message,
            drops_output: false,
        }
    }
}

/// A failure caused by the data that no single output can carry.
fn unattributable<T>(reason: &str) -> Result<T, EvalError> {
    Err(EvalError {
        message: reason.to_string(),
        drops_output: true,
    })
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for EvalError {}

fn err<T>(message: impl Into<String>) -> Result<T, EvalError> {
    Err(EvalError::from(message.into()))
}

/// An "impossible after type checking" failure, prefixed so a report is
/// recognizably a frontend/runtime disagreement, not a user error.
fn internal<T>(message: impl Into<String>) -> Result<T, EvalError> {
    err(format!("internal: {}", message.into()))
}

/// One column flowing through the evaluator: its name and, when statically
/// known, its domain.  Domains ride along because `pivot` needs the name
/// column's enum variants; a column computed by an expression may lose its
/// domain (`None`), which only matters if a later `pivot` reads it.
#[derive(Clone, Debug, PartialEq)]
struct Col {
    name: String,
    ty: Option<ColumnType>,
}

fn col(name: impl Into<String>, ty: Option<ColumnType>) -> Col {
    Col {
        name: name.into(),
        ty,
    }
}

/// A table value flowing through a pipeline: its key/value column split and
/// its rows (key values first, then attributes, positionally).
#[derive(Clone, Debug, PartialEq)]
pub struct SourceTable {
    key: Vec<Col>,
    attrs: Vec<Col>,
    rows: Vec<Row>,
    /// The store these rows came from, while they still unambiguously come
    /// from one.  `closed` needs it to find the intake contract and the
    /// watermarks (ADR 0037 decision 4); a join or a union makes it `None`,
    /// the same conservative rule the checker applies to the facts.
    origin: Option<String>,
    /// What `window` built, mirroring the checker's window facts so the
    /// evaluator can filter and fill without re-deriving them from the
    /// syntax, keyed by window column.
    windows: BTreeMap<String, WindowInfo>,
    /// Which attribute columns a single combiner produced, by its surface
    /// spelling: the runtime twin of the checker's `Reductions` fact
    /// (ADR 0038 decision 2), recorded by `map_bags` and read by `dense`,
    /// which fills such a column from the combiner's identity.
    reductions: BTreeMap<String, String>,
}

/// One window column's grid, in the point's storage grain (whole
/// milliseconds for an `instant`, a plain count for an `int`).
#[derive(Clone, Debug, PartialEq)]
struct WindowInfo {
    point: String,
    size: i64,
    stride: i64,
}

impl SourceTable {
    /// Present a store's scanned rows to the evaluator.  `rows` are in the
    /// schema's column order, as [`crate::backend::StorageBackend::scan`] returns them.
    ///
    /// A cell of an `ordered` enum column is ranked here, on the way in, by
    /// its column type: from then on it carries its declaration position,
    /// and every comparison orders by that, never by the text (ADR 0055
    /// decision 4).
    pub fn from_store(schema: &Schema, mut rows: Vec<Row>) -> SourceTable {
        let mut key = Vec::new();
        let mut attrs = Vec::new();
        for c in &schema.columns {
            let entry = col(c.name.clone(), Some(c.ty.clone()));
            match c.role {
                ColumnRole::Key => key.push(entry),
                ColumnRole::Attr => attrs.push(entry),
            }
        }
        for (pos, c) in schema.columns.iter().enumerate() {
            let ColumnType::Enum {
                variants,
                ordered: true,
                ..
            } = &c.ty
            else {
                continue;
            };
            let variants: std::sync::Arc<[String]> = variants.clone().into();
            for row in &mut rows {
                if let Some(Value::Enum(text)) = row.get(pos)
                    && let Some(ranked) = OrderedEnum::new(variants.clone(), text)
                {
                    row[pos] = Value::OrderedEnum(ranked);
                }
            }
        }
        SourceTable {
            key,
            attrs,
            rows,
            origin: Some(schema.store.clone()),
            windows: BTreeMap::new(),
            reductions: BTreeMap::new(),
        }
    }

    fn key_len(&self) -> usize {
        self.key.len()
    }

    /// The name of the column at row position `i`: key columns, then
    /// attributes.
    fn column_name(&self, i: usize) -> String {
        self.key
            .iter()
            .chain(self.attrs.iter())
            .nth(i)
            .map_or_else(String::new, |c| c.name.clone())
    }

    fn attr_position(&self, name: &str) -> Option<usize> {
        self.attrs.iter().position(|c| c.name == name)
    }

    /// The same table in canonical column order: key columns, then
    /// attributes, each by name, with every row permuted to match (ADR 0043
    /// decision 4).  The order a view output presents, mirroring the
    /// checker's `Content::canonical`.
    fn canonical(mut self) -> SourceTable {
        let nkeys = self.key.len();
        let mut key: Vec<usize> = (0..nkeys).collect();
        key.sort_by(|&a, &b| self.key[a].name.cmp(&self.key[b].name));
        let mut attrs: Vec<usize> = (0..self.attrs.len()).collect();
        attrs.sort_by(|&a, &b| self.attrs[a].name.cmp(&self.attrs[b].name));
        let order: Vec<usize> = key
            .iter()
            .copied()
            .chain(attrs.iter().map(|&a| nkeys + a))
            .collect();
        self.rows = self
            .rows
            .into_iter()
            .map(|row| order.iter().map(|&p| row[p].clone()).collect())
            .collect();
        self.key = key.iter().map(|&a| self.key[a].clone()).collect();
        self.attrs = attrs.iter().map(|&a| self.attrs[a].clone()).collect();
        self
    }

    /// The rows permuted into the order of `key`, then `attrs`, for a table
    /// that carries the same columns in another order.
    fn rows_in_order(&self, key: &[Col], attrs: &[Col]) -> Result<Vec<Row>, EvalError> {
        let own: Vec<&str> = self
            .key
            .iter()
            .chain(&self.attrs)
            .map(|c| c.name.as_str())
            .collect();
        let mut order = Vec::with_capacity(own.len());
        for c in key.iter().chain(attrs) {
            match own.iter().position(|n| *n == c.name) {
                Some(p) => order.push(p),
                None => return internal(format!("a table has no column `{}`", c.name)),
            }
        }
        Ok(self
            .rows
            .iter()
            .map(|row| order.iter().map(|&p| row[p].clone()).collect())
            .collect())
    }
}

/// A pipeline value: a single table, or the pair a `split` yields and a
/// `union` consumes.  Mirrors the checker's `PipeTy`.
#[derive(Clone, Debug)]
enum TableVal {
    Table(SourceTable),
    Pair(SourceTable, SourceTable),
}

fn expect_table(v: TableVal) -> Result<SourceTable, EvalError> {
    match v {
        TableVal::Table(t) => Ok(t),
        TableVal::Pair(..) => internal("expected a single table, found a pair"),
    }
}

/// One output row of a `flat_map` body: named values in output-column order.
type NamedRow = Vec<(String, Value)>;

/// A scalar-expression value: a single [`Value`], a group's bag at one key,
/// or a row/key record.
#[derive(Clone, Debug)]
enum RtVal {
    V(Value),
    Bag(Vec<Value>),
    Rec(BTreeMap<String, RtVal>),
}

/// The names a lambda body sees.  Values are shared, so extending a copy
/// (a block's bindings, a mapper's element) costs one entry per name, not
/// a copy of the bags the scope holds.
#[derive(Clone, Debug, Default)]
struct Scope(BTreeMap<String, std::sync::Arc<RtVal>>);

impl Scope {
    fn new() -> Scope {
        Scope::default()
    }

    fn get(&self, name: &str) -> Option<&RtVal> {
        self.0.get(name).map(|v| v.as_ref())
    }

    fn insert(&mut self, name: String, value: RtVal) {
        self.0.insert(name, std::sync::Arc::new(value));
    }
}

/// A grouping/join key value.  Index domains are key-eligible (equatable, so
/// never `real`) and never missing, which is what makes this total order
/// sound.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum KeyVal {
    Bool(bool),
    Int(i64),
    Text(String),
}

fn key_of(v: &Value) -> Result<KeyVal, EvalError> {
    match v {
        Value::Int(i) => Ok(KeyVal::Int(*i)),
        Value::Bool(b) => Ok(KeyVal::Bool(*b)),
        Value::Text(s)
        | Value::Date(s)
        | Value::Instant(s)
        | Value::DateTime(s)
        | Value::Enum(s) => Ok(KeyVal::Text(s.clone())),
        // A key is identified by equality, which is the text.
        Value::OrderedEnum(e) => Ok(KeyVal::Text(e.text().to_string())),
        Value::Real(_) => internal("a `real` value as a key"),
        Value::Missing => internal("a missing value as a key"),
        Value::Invalid => internal("an invalid value as a key"),
        Value::Unrepresentable(reason) => unattributable(reason),
    }
}

/// Evaluate a view plan over its sources, returning the materialized rows in
/// the plan's column order (key columns, then attributes).
pub fn eval_view(
    plan: &ViewPlan,
    sources: &BTreeMap<String, SourceTable>,
    contracts: &Contracts,
) -> Result<Vec<Row>, EvalError> {
    align(plan, eval_view_table(plan, sources, contracts)?)
}

/// Evaluate a view plan to its table value, before alignment.  The value
/// keeps the runtime's mirror of the checker's facts, which is what a view
/// reading this one receives (ADR 0042 decision 3).
fn eval_view_table(
    plan: &ViewPlan,
    sources: &BTreeMap<String, SourceTable>,
    contracts: &Contracts,
) -> Result<SourceTable, EvalError> {
    let mut env: BTreeMap<String, TableVal> = sources
        .iter()
        .map(|(name, table)| (name.clone(), TableVal::Table(table.clone())))
        .collect();
    let mut result: Option<TableVal> = None;
    let last = plan.body.stmts.len().saturating_sub(1);
    for (i, stmt) in plan.body.stmts.iter().enumerate() {
        match stmt {
            Stmt::Let { name, value, .. } => {
                let table = eval_pipeline(&env, contracts, value)?;
                env.insert(name.name.clone(), table);
            }
            Stmt::LetPair {
                left, right, value, ..
            } => {
                let TableVal::Pair(a, b) = eval_pipeline(&env, contracts, value)? else {
                    return internal(
                        "`let (a, b)` over a single table the checker should have rejected",
                    );
                };
                for (name, side) in [(left, a), (right, b)] {
                    if name.name != "_" {
                        env.insert(name.name.clone(), TableVal::Table(side));
                    }
                }
            }
            Stmt::Expr(e) if i == last => result = Some(eval_pipeline(&env, contracts, e)?),
            _ => return internal("view body statement the checker should have rejected"),
        }
    }
    let Some(table) = result else {
        return internal("view body without a trailing table expression");
    };
    let table = expect_table(table)?.canonical();
    // The checker discharges every `!` before a row is built (ADR 0056
    // decision 5); this keeps a failed value out of storage if it did not.
    if table.rows.iter().flatten().any(|v| *v == Value::Invalid) {
        return internal(format!(
            "view `{}` computed an invalid value the checker should have rejected",
            plan.name
        ));
    }
    Ok(table)
}

/// Reorder a table's rows into the plan's output column order.  The checker
/// derived the plan's columns from the same body, so this is normally the
/// identity; a name mismatch is an internal error.
fn align(plan: &ViewPlan, table: SourceTable) -> Result<Vec<Row>, EvalError> {
    if table.rows.is_empty() {
        return Ok(Vec::new());
    }
    let actual: Vec<&String> = table
        .key
        .iter()
        .chain(table.attrs.iter())
        .map(|c| &c.name)
        .collect();
    let expected: Vec<&String> = plan.columns.iter().map(|c| &c.name).collect();
    // An ordered enum's rank is the evaluator's device; the rows leave as
    // the variant text, like every enum value outside it.
    let unrank = |v: Value| match v {
        Value::OrderedEnum(e) => Value::Enum(e.text().to_string()),
        other => other,
    };
    if actual == expected {
        return Ok(table
            .rows
            .into_iter()
            .map(|row| row.into_iter().map(unrank).collect())
            .collect());
    }
    let mut positions = Vec::with_capacity(expected.len());
    for name in &expected {
        match actual.iter().position(|a| a == name) {
            Some(pos) => positions.push(pos),
            None => {
                return internal(format!("view `{}` computed no column `{name}`", plan.name));
            }
        }
    }
    Ok(table
        .rows
        .into_iter()
        .map(|row| positions.iter().map(|&p| unrank(row[p].clone())).collect())
        .collect())
}

/// Evaluate a pipeline expression to a table value.  Mirrors the checker's
/// `type_pipeline`.
fn eval_pipeline(
    env: &BTreeMap<String, TableVal>,
    contracts: &Contracts,
    expr: &Expr,
) -> Result<TableVal, EvalError> {
    match &expr.kind {
        ExprKind::Name(name) => match env.get(name) {
            Some(table) => Ok(table.clone()),
            None => internal(format!("unknown source `{name}`")),
        },
        ExprKind::Tuple(items) if items.len() == 2 => {
            let a = expect_table(eval_pipeline(env, contracts, &items[0])?)?;
            let b = expect_table(eval_pipeline(env, contracts, &items[1])?)?;
            Ok(TableVal::Pair(a, b))
        }
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            let input = eval_pipeline(env, contracts, lhs)?;
            let (head, args) = flatten_app(rhs);
            apply_op(env, contracts, head, &args, input)
        }
        ExprKind::App(..) => {
            let (head, mut args) = flatten_app(expr);
            let Some(last) = args.pop() else {
                return internal("pipeline application without an input");
            };
            let input = eval_pipeline(env, contracts, last)?;
            apply_op(env, contracts, head, &args, input)
        }
        _ => internal("expression is not a pipeline"),
    }
}

/// Apply a pipeline stage to its input.  `assume` is a runtime identity:
/// its claim is checked at compile time and trusted here (`ROADMAP.md` M2).
fn apply_op(
    env: &BTreeMap<String, TableVal>,
    contracts: &Contracts,
    head: &Expr,
    args: &[&Expr],
    input: TableVal,
) -> Result<TableVal, EvalError> {
    let ExprKind::Name(op) = &head.kind else {
        return internal("pipeline stage without an operation name");
    };
    match op.as_str() {
        "flat_map" => Ok(TableVal::Table(eval_flat_map(expect_table(input)?, args)?)),
        "filter" => Ok(TableVal::Table(eval_filter(expect_table(input)?, args)?)),
        "map_bags" => Ok(TableVal::Table(eval_map_bags(expect_table(input)?, args)?)),
        "promote" => Ok(TableVal::Table(eval_promote(expect_table(input)?, args)?)),
        "split" => eval_split(expect_table(input)?, args),
        "union" => Ok(TableVal::Table(eval_bind(input)?)),
        "lookup" => Ok(TableVal::Table(eval_join(
            env,
            expect_table(input)?,
            args,
            JoinKind::Left,
        )?)),
        "lookup_total" => Ok(TableVal::Table(eval_join(
            env,
            expect_table(input)?,
            args,
            JoinKind::Total,
        )?)),
        "unpivot" => Ok(TableVal::Table(eval_unpivot(expect_table(input)?, args)?)),
        "pivot" => Ok(TableVal::Table(eval_pivot(expect_table(input)?, args)?)),
        // `assume { confined }` follows a `split` and passes its pair
        // through (ADR 0048 decision 5); every other claim is about one
        // table.  Claims are compile-time facts, so the data is unchanged.
        "assume" if matches!(input, TableVal::Pair(..)) => Ok(input),
        "assume" => Ok(TableVal::Table(expect_table(input)?)),
        "demote" => Ok(TableVal::Table(eval_demote(expect_table(input)?, args)?)),
        "group_by" => Ok(TableVal::Table(eval_group_by(expect_table(input)?, args)?)),
        "window" => Ok(TableVal::Table(eval_window(expect_table(input)?, args)?)),
        "closed" => Ok(TableVal::Table(eval_closed(
            expect_table(input)?,
            contracts,
        )?)),
        "last" => Ok(TableVal::Table(eval_last(expect_table(input)?, args)?)),
        "dense" => Ok(TableVal::Table(eval_dense(
            env,
            contracts,
            expect_table(input)?,
            args,
        )?)),
        other => err(format!(
            "`{other}` is not yet executable (docs/toolkit/04-processing-layer.md)"
        )),
    }
}

/// Extract a key-first lambda's parameter names and body (`arity` 1 or 2).
fn lambda_parts<'a>(
    args: &[&'a Expr],
    arity: usize,
) -> Result<(Vec<&'a str>, &'a Expr), EvalError> {
    let [arg] = args else {
        return internal("operation expects exactly a lambda argument");
    };
    let ExprKind::Lambda { params, body, .. } = &arg.kind else {
        return internal("operation expects a lambda argument");
    };
    if params.len() != arity {
        return internal("lambda with the wrong number of parameters");
    }
    Ok((params.iter().map(|p| p.name.as_str()).collect(), body))
}

/// Bind the key-first parameters over one row, skipping `_` (ADR 0015).
fn row_scope(table: &SourceTable, kname: &str, rname: &str, row: &Row) -> Scope {
    let (key, vals) = row.split_at(table.key_len());
    let mut scope = Scope::new();
    if kname != "_" {
        scope.insert(kname.to_string(), record(&table.key, key));
    }
    if rname != "_" {
        scope.insert(rname.to_string(), record(&table.attrs, vals));
    }
    scope
}

fn record(cols: &[Col], values: &[Value]) -> RtVal {
    let mut fields = BTreeMap::new();
    for (c, v) in cols.iter().zip(values.iter().cloned()) {
        nest_insert(&mut fields, &c.name, RtVal::V(v));
    }
    RtVal::Rec(fields)
}

/// Insert a flat dotted column into a nested record (ADR 0032), mirroring
/// the checker's presentation: `course.department.code` lands as `course`
/// holding `department` holding `code`, so a member chain resolves one step
/// at a time.  The resolver reserves a group's prefix, so a scalar column
/// never collides with a group name.
fn nest_insert(map: &mut BTreeMap<String, RtVal>, name: &str, v: RtVal) {
    match name.split_once('.') {
        None => {
            map.insert(name.to_string(), v);
        }
        Some((head, rest)) => {
            let entry = map
                .entry(head.to_string())
                .or_insert_with(|| RtVal::Rec(BTreeMap::new()));
            let RtVal::Rec(sub) = entry else {
                // Unreachable: the resolver reserves group prefixes.
                return;
            };
            nest_insert(sub, rest, v);
        }
    }
}

/// Flatten a (possibly nested) row record back to dotted named values
/// (ADR 0032).  Recursing in map order yields the flat names already
/// sorted, because `.` orders below every identifier character; this is
/// the order the checker's whole-row rule uses.
fn flatten_rec(
    prefix: &str,
    fields: BTreeMap<String, RtVal>,
    out: &mut Vec<(String, Value)>,
) -> Result<(), EvalError> {
    for (name, v) in fields {
        let full = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}.{name}")
        };
        match v {
            RtVal::V(v) => out.push((full, v)),
            RtVal::Rec(sub) => flatten_rec(&full, sub, out)?,
            RtVal::Bag(_) => return internal("a row field that is not a single value"),
        }
    }
    Ok(())
}

/// The intake contracts and their watermarks, read once before evaluation
/// and keyed by store (ADR 0037 decision 4, ADR 0041).
///
/// Reading them once per run is what makes a batch run deterministic and
/// pure: two runs over the same database agree, and wall-clock time never
/// enters the semantics.
pub type Contracts = BTreeMap<String, Vec<(Lateness, Watermarks)>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_arithmetic_follows_the_torsor() {
        // ADR 0036 decision 4 at runtime: difference is a seconds magnitude
        // computed from an exact millisecond count, and translation is
        // exact-or-error (decision 6).
        let t = Value::Instant("2026-08-12T08:00:00.000Z".into());
        let u = Value::Instant("2026-08-12T08:15:00.000Z".into());
        assert_eq!(
            arithmetic(BinOp::Sub, u.clone(), t.clone()),
            Ok(Value::Real(900.0))
        );
        assert_eq!(
            arithmetic(BinOp::Add, t.clone(), Value::Real(900.0)),
            Ok(u.clone())
        );
        assert_eq!(
            arithmetic(BinOp::Sub, u.clone(), Value::Real(900.0)),
            Ok(t.clone())
        );
        // `t + (u - t) == u` across the whole representable range: the
        // round-trip property decision 9 proves on the grid, exercised here
        // through the one seconds<->milliseconds float conversion whose
        // safety decision 6's bound states.
        let first = Value::Instant("0001-01-01T00:00:00.000Z".into());
        let last = Value::Instant("9999-12-31T23:59:59.999Z".into());
        let diff = arithmetic(BinOp::Sub, last.clone(), first.clone()).expect("subtracts");
        assert_eq!(arithmetic(BinOp::Add, first, diff), Ok(last));
    }

    /// The reason an unrepresentable value carries.
    fn unrepresentable(v: &Value) -> &str {
        match v {
            Value::Unrepresentable(reason) => reason,
            other => panic!("expected an unrepresentable value, found {other:?}"),
        }
    }

    #[test]
    fn translation_is_exact_or_unrepresentable() {
        let t = Value::Instant("2026-08-12T08:00:00.000Z".into());
        // A tenth of a millisecond is not on the grid, so it is not rounded.
        let v = arithmetic(BinOp::Add, t.clone(), Value::Real(0.0001)).expect("evaluates");
        assert!(unrepresentable(&v).contains("whole number of milliseconds"));
        // A translation past the representable range is not a wrap.
        let last = Value::Instant("9999-12-31T23:59:59.999Z".into());
        let v = arithmetic(BinOp::Add, last, Value::Real(0.001)).expect("evaluates");
        assert!(unrepresentable(&v).contains("representable range"));
    }

    /// Resolve a source and return its program (the test frontend).
    fn program(src: &str) -> ResolvedProgram {
        let tokens = mensura_syntax::tokenize(src).expect("should lex");
        let parsed = mensura_syntax::parse(&tokens).expect("should parse");
        mensura_types::resolve(&parsed).expect("should resolve")
    }

    const MACHINES: &str = r#"
        import bag
        unit Machine { id: text }
        enum MachineStatus { "operational" "degraded" "failure" }
        store machines {
          unit { Machine }
          attr {
            status: MachineStatus
            hours: int
            last_service: date?
          }
        }
    "#;

    fn machine(id: &str, status: &str, hours: i64, last: Option<&str>) -> Row {
        vec![
            Value::Text(id.into()),
            Value::Enum(status.into()),
            Value::Int(hours),
            last.map_or(Value::Missing, |d| Value::Date(d.into())),
        ]
    }

    /// Evaluate the (single) view of `stores + src_view` over the given rows
    /// for the (single) store.
    fn eval_over(stores: &str, src_view: &str, rows_by_store: &[(&str, Vec<Row>)]) -> Vec<Row> {
        try_eval_over(stores, src_view, rows_by_store).expect("should evaluate")
    }

    fn try_eval_over(
        stores: &str,
        src_view: &str,
        rows_by_store: &[(&str, Vec<Row>)],
    ) -> Result<Vec<Row>, EvalError> {
        try_eval_with(stores, src_view, rows_by_store, Contracts::new())
    }

    /// The same, with the intake contracts and watermarks a run would have
    /// prefetched: what `closed` and `dense` read.
    fn try_eval_with(
        stores: &str,
        src_view: &str,
        rows_by_store: &[(&str, Vec<Row>)],
        contracts: Contracts,
    ) -> Result<Vec<Row>, EvalError> {
        let src = format!("{stores}\n{src_view}");
        let program = program(&src);
        let plan = &program.views[0];
        let mut sources = BTreeMap::new();
        for (name, rows) in rows_by_store {
            let schema = program
                .schemas
                .iter()
                .find(|s| &s.store == name)
                .expect("store in program");
            sources.insert(
                name.to_string(),
                SourceTable::from_store(schema, rows.clone()),
            );
        }
        eval_view(plan, &sources, &contracts)
    }

    fn eval(src_view: &str, rows: Vec<Row>) -> Vec<Row> {
        eval_over(MACHINES, src_view, &[("machines", rows)])
    }

    #[test]
    fn map_filters_by_returning_the_empty_collection() {
        let rows = eval(
            r#"view attention_needed {
                 machines |> filter |_, r| r.status == "degraded"
               }"#,
            vec![
                machine("m1", "operational", 10, Some("2026-01-01")),
                machine("m2", "degraded", 20, None),
                machine("m3", "failure", 30, None),
            ],
        );
        // The whole-row body yields the attributes in checker (alphabetical)
        // order: hours, last_service, status.
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("m2".into()),
                Value::Int(20),
                Value::Missing,
                Value::Enum("degraded".into()),
            ]]
        );
    }

    #[test]
    fn a_spread_keeps_the_rest_and_an_override_replaces_its_column() {
        // ADR 0043: `...r` expands to the row's fields, and the explicit
        // `hours` replaces the spread's.  Column order carries no meaning
        // (decision 4), so the view presents the canonical one: hours,
        // last_service, status, twice.
        let rows = eval(
            r#"view mutated {
                 machines |> flat_map |_, r| (.twice = r.hours * 2, .hours = r.hours + 1, ...r)
               }"#,
            vec![machine("m1", "degraded", 20, None)],
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("m1".into()),
                Value::Int(21),
                Value::Missing,
                Value::Enum("degraded".into()),
                Value::Int(40),
            ]]
        );
        // Over no rows the output columns still derive, from the input's.
        let none = eval(
            r#"view mutated { machines |> flat_map |_, r| (.twice = r.hours * 2, ...r) }"#,
            vec![],
        );
        assert!(none.is_empty());
    }

    #[test]
    fn a_spread_fiber_keeps_every_column_beside_a_window_value() {
        // `...b` is one bag per column, zipped with the window value into
        // one row per input row (ADR 0043 decision 2).
        // The overridden `status` replaces the spread's, and the columns
        // come out in canonical order: hours, last_service, status.
        let rows = eval(
            r#"view flagged {
                 machines |> map_bags |_, b| (.status = map (|s| s == "degraded") b.status, ...b)
               }"#,
            vec![
                machine("m1", "degraded", 20, None),
                machine("m2", "operational", 10, Some("2026-01-01")),
            ],
        );
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Int(20),
                    Value::Missing,
                    Value::Bool(true),
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Int(10),
                    Value::Date("2026-01-01".into()),
                    Value::Bool(false),
                ],
            ]
        );
    }

    #[test]
    fn a_union_matches_columns_by_name() {
        // ADR 0043 decision 4: the store lists (status, hours, last_service)
        // and the spread row (hours, last_service, status), and each value
        // still lands in its own column.
        let rows = eval(
            r#"view both {
                 let later = machines |> flat_map |_, r| (.hours = r.hours + 1, ...r);
                 (machines, later) |> union
               }"#,
            vec![machine("m1", "degraded", 20, None)],
        );
        let m1 = vec![
            Value::Text("m1".into()),
            Value::Int(20),
            Value::Missing,
            Value::Enum("degraded".into()),
        ];
        let mut later = m1.clone();
        later[1] = Value::Int(21);
        assert_eq!(rows, vec![m1, later]);
    }

    #[test]
    fn branches_written_in_different_orders_agree() {
        let rows = eval(
            r#"view flagged {
                 machines |> flat_map |_, r| if r.hours > 15
                                             then (.hot = true, ...r)
                                             else (...r, .hot = false)
               }"#,
            vec![
                machine("m1", "degraded", 20, None),
                machine("m2", "operational", 10, None),
            ],
        );
        // By name: hot, hours, last_service, status.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Bool(true),
                    Value::Int(20),
                    Value::Missing,
                    Value::Enum("degraded".into()),
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Bool(false),
                    Value::Int(10),
                    Value::Missing,
                    Value::Enum("operational".into()),
                ],
            ]
        );
    }

    #[test]
    fn absence_absorbs_through_the_lifted_operators() {
        // ADR 0039 decision 1 at runtime: a missing operand makes every
        // lifted operator's result missing.  The columns come out by name
        // (and_false, and_true, negated, same), and `and_false` pins the
        // absorbing (not Kleene) reading: `false and missing` is missing.
        let rows = eval(
            r#"view lifted {
                 machines |> flat_map |_, r| (
                   .same = r.last_service == r.last_service,
                   .and_true  = (r.hours > 0) and (r.last_service == r.last_service),
                   .and_false = (r.hours < 0) and (r.last_service == r.last_service),
                   .negated   = not (r.last_service == r.last_service)
                 )
               }"#,
            vec![
                machine("m1", "operational", 10, Some("2026-01-01")),
                machine("m2", "degraded", 20, None),
            ],
        );
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Bool(false),
                    Value::Bool(true),
                    Value::Bool(false),
                    Value::Bool(true),
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                ],
            ]
        );
    }

    #[test]
    fn a_failure_lifts_wins_over_absence_and_discharges() {
        // ADR 0056 at runtime, over a whole `x`, a fractional one (the
        // exact cast fails), and a missing one.
        let whole = "cast[int!, exact] r.x";
        let rows = eval_over(
            r#"
                unit K { id: text }
                store levels { unit { K } attr { x: real? } }
            "#,
            &format!(
                r#"view states {{
                     levels |> flat_map |_, r| (
                       .absent = ({whole}) is missing,
                       .failed = ({whole}) is invalid,
                       .lifted = ({whole} + 1) !! -1,
                       .kept = ({whole} ?? -2) !! -1,
                       .wins = (({whole} + cast[int!, exact] 0.5) !! -1) ?? -2,
                       .declared = (if (r.x ?? 0.0) > 2.2 then invalid "too large" else 7) !! -1
                     )
                   }}"#
            ),
            &[(
                "levels",
                vec![
                    vec![Value::Text("a".into()), Value::Real(2.0)],
                    vec![Value::Text("b".into()), Value::Real(2.5)],
                    vec![Value::Text("c".into()), Value::Missing],
                ],
            )],
        );
        // By name: absent, declared, failed, kept, lifted, wins.
        let row = |id: &str, absent, declared, failed, kept, lifted: Value| {
            vec![
                Value::Text(id.into()),
                Value::Bool(absent),
                Value::Int(declared),
                Value::Bool(failed),
                Value::Int(kept),
                lifted,
                // A failed operand beside a missing one is a failure.
                Value::Int(-1),
            ]
        };
        assert_eq!(
            rows,
            vec![
                row("a", false, 7, false, 2, Value::Int(3)),
                // `??` left the failure failed, and `!!` took it.
                row("b", false, -1, true, -1, Value::Int(-1)),
                // `!!` left the absence absent.
                row("c", true, 7, false, -2, Value::Missing),
            ]
        );
    }

    #[test]
    fn cast_lifts_over_a_missing_value() {
        // Regression: the conversion (then `to_real`) was already lifted in
        // the checker, but the evaluator crashed on a missing operand before
        // ADR 0039.
        let rows = eval_over(
            r#"
                unit K { id: text }
                store counts { unit { K } attr { n: int? } }
            "#,
            r#"view reals { counts |> flat_map |_, r| (.x = cast[real] r.n) }"#,
            &[(
                "counts",
                vec![
                    vec![Value::Text("k1".into()), Value::Int(3)],
                    vec![Value::Text("k2".into()), Value::Missing],
                ],
            )],
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::Text("k1".into()), Value::Real(3.0)],
                vec![Value::Text("k2".into()), Value::Missing],
            ]
        );
    }

    #[test]
    fn cast_rounds_ties_by_its_mode() {
        // ADR 0053, Decision 3: `round` is ties away from zero,
        // `round_even` ties to even; the directed modes are the usual ones.
        use CastMode::*;
        let cases: [(f64, [i64; 5]); 7] = [
            // x      floor ceil trunc round round_even
            (2.5, [2, 3, 2, 3, 2]),
            (-2.5, [-3, -2, -2, -3, -2]),
            (0.5, [0, 1, 0, 1, 0]),
            (-0.5, [-1, 0, 0, -1, 0]),
            (1.5, [1, 2, 1, 2, 2]),
            (2.4, [2, 3, 2, 2, 2]),
            (-7.0, [-7, -7, -7, -7, -7]),
        ];
        for (x, want) in cases {
            for (mode, n) in [Floor, Ceil, Trunc, Round, RoundEven].into_iter().zip(want) {
                assert_eq!(
                    real_to_int(x, mode).expect("in range"),
                    Value::Int(n),
                    "{mode:?} {x}"
                );
            }
        }
    }

    #[test]
    fn cast_exact_is_invalid_unless_whole() {
        assert_eq!(real_to_int(4.0, CastMode::Exact), Ok(Value::Int(4)));
        assert_eq!(real_to_int(-0.0, CastMode::Exact), Ok(Value::Int(0)));
        for x in [4.5, f64::NAN, f64::INFINITY, 1e300] {
            assert_eq!(real_to_int(x, CastMode::Exact), Ok(Value::Invalid), "{x}");
        }
    }

    #[test]
    fn cast_out_of_the_int_range_is_unrepresentable() {
        // -2^63 is representable, 2^63 is not.
        assert_eq!(
            real_to_int(-9_223_372_036_854_775_808.0, CastMode::Floor),
            Ok(Value::Int(i64::MIN))
        );
        for x in [
            9_223_372_036_854_775_808.0,
            -1e300,
            f64::NAN,
            f64::NEG_INFINITY,
        ] {
            let v = real_to_int(x, CastMode::Round).expect("evaluates");
            assert!(unrepresentable(&v).contains("outside the int range"), "{x}");
        }
    }

    #[test]
    fn cast_evaluates_in_a_view() {
        // End to end: the parsed brackets reach the evaluator, a fallible
        // cast fails and is discharged into a missing value, and a total
        // one yields an int.
        let rows = eval_over(
            r#"
                unit K { id: text }
                store levels { unit { K } attr { x: real } }
            "#,
            r#"view ints {
                 levels |> flat_map |_, r| (
                   .exact = cast[int!, exact] r.x !! missing,
                   .half  = r.x |> cast[int, round],
                   .even  = cast[int, round_even] r.x,
                   .back  = cast[real] (cast[int, floor] r.x)
                 )
               }"#,
            &[(
                "levels",
                vec![
                    vec![Value::Text("a".into()), Value::Real(2.5)],
                    vec![Value::Text("b".into()), Value::Real(-3.0)],
                ],
            )],
        );
        // Attributes in alphabetical order: back, even, exact, half.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("a".into()),
                    Value::Real(2.0),
                    Value::Int(2),
                    Value::Missing,
                    Value::Int(3),
                ],
                vec![
                    Value::Text("b".into()),
                    Value::Real(-3.0),
                    Value::Int(-3),
                    Value::Int(-3),
                    Value::Int(-3),
                ],
            ]
        );
    }

    #[test]
    fn cast_out_of_range_is_unrepresentable_in_the_view() {
        let rows = try_eval_over(
            r#"
                unit K { id: text }
                store levels { unit { K } attr { x: real } }
            "#,
            r#"view ints { levels |> flat_map |_, r| (.n = cast[int, trunc] r.x) }"#,
            &[(
                "levels",
                vec![vec![Value::Text("a".into()), Value::Real(1e19)]],
            )],
        )
        .expect("evaluates");
        assert!(unrepresentable(&rows[0][1]).contains("outside the int range"));
    }

    #[test]
    fn coalesce_takes_the_present_value_or_the_default() {
        // ADR 0039 decision 2 at runtime: `??` returns the left value when
        // present and the default otherwise; an optional default keeps the
        // chain optional, so a missing left and missing default stay missing.
        let rows = eval(
            r#"view svc {
                 machines |> flat_map |_, r| (
                   .svc  = r.last_service ?? r.last_service,
                   .busy = r.hours > 15
                 )
               }"#,
            vec![
                machine("m1", "operational", 10, Some("2026-01-01")),
                machine("m2", "degraded", 20, None),
            ],
        );
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Bool(false),
                    Value::Date("2026-01-01".into()),
                ],
                vec![Value::Text("m2".into()), Value::Bool(true), Value::Missing,],
            ]
        );
    }

    #[test]
    fn map_computes_record_fields_in_canonical_order() {
        // Written `twice` first, presented by name: flagged, twice.
        let rows = eval(
            r#"view doubled {
                 machines |> flat_map |_, r| (.twice = r.hours * 2, .flagged = r.status != "operational")
               }"#,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "degraded", 20, None),
            ],
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::Text("m1".into()), Value::Bool(false), Value::Int(20)],
                vec![Value::Text("m2".into()), Value::Bool(true), Value::Int(40)],
            ]
        );
    }

    #[test]
    fn let_bindings_chain_stages() {
        let rows = eval(
            r#"view chained {
                 let flagged = machines |> filter |_, r| r.last_service is missing;
                 flagged |> flat_map |_, r| (.hours = r.hours)
               }"#,
            vec![
                machine("m1", "operational", 10, Some("2026-01-01")),
                machine("m2", "degraded", 20, None),
            ],
        );
        assert_eq!(rows, vec![vec![Value::Text("m2".into()), Value::Int(20)]]);
    }

    #[test]
    fn promote_promotes_a_column_into_the_key() {
        let rows = eval(
            r#"view keyed {
                 machines |> promote hours |> flat_map |k, _| (.h = k.hours)
               }"#,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "degraded", 20, None),
            ],
        );
        // The promoted column joins the key, which the view presents by name
        // (hours, id); the flat_map body reads it off `k` to prove it moved.
        assert_eq!(
            rows,
            vec![
                vec![Value::Int(10), Value::Text("m1".into()), Value::Int(10)],
                vec![Value::Int(20), Value::Text("m2".into()), Value::Int(20)],
            ]
        );
    }

    #[test]
    fn map_bags_aggregates_one_row_per_key() {
        // `flat_map` expands each row to two, then `map_bags` folds each group
        // back to one aggregate row.  The expansion is complete by
        // construction, a fact the checker cannot yet derive, so the reducer's
        // ADR 0023 obligation is discharged with `assume`.
        let rows = eval(
            r#"view stats {
                 let doubled = machines |> flat_map |_, r| (r, r) |> assume { complete };
                 doubled |> map_bags |_, b| (.total = bag.sum b.hours, .n = #b, .worst = bag.max b.hours)
               }"#,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "degraded", 20, None),
            ],
        );
        // By name: n, total, worst.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Int(2),
                    Value::Int(20),
                    Value::Int(10)
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Int(2),
                    Value::Int(40),
                    Value::Int(20)
                ],
            ]
        );
    }

    #[test]
    fn fold_reduces_a_projected_bag() {
        // ADR 0031, Decision 4, backed by Stage 1 (`Mensura.foldBag`).
        let rows = eval(
            r#"view folded {
                 let doubled = machines |> flat_map |_, r| (r, r) |> assume { complete };
                 doubled |> map_bags |_, b| (
                   .total = fold `+` (|v| v) b.hours,
                   .biggest = fold `>>` (|v| v) b.hours,
                   .sq = fold `+` (|v| v * v) b.hours
                 )
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        // By name: biggest, sq, total.
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("m1".into()),
                Value::Int(10),
                Value::Int(200),
                Value::Int(20),
            ]]
        );
    }

    #[test]
    fn fold_over_the_fiber_sees_whole_rows() {
        // ADR 0029's headline example: the mapper's element is a *row*, which
        // needs the fiber transposed out of the columnar group.
        let rows = eval(
            r#"view folded {
                 let doubled = machines |> flat_map |_, r| (r, r) |> assume { complete };
                 doubled |> map_bags |_, b| (.total = fold `+` (|r| r.hours * 2) b)
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        assert_eq!(rows, vec![vec![Value::Text("m1".into()), Value::Int(40)]]);
    }

    #[test]
    fn map_projects_and_computes() {
        // Decision 3: `map (|r| r.x) b` is `b.x`, and a computed bag is a
        // window value, so the result is one row per member.
        let rows = eval(
            r#"view mapped {
                 let doubled = machines |> flat_map |_, r| (r, r);
                 doubled |> map_bags |_, b| (.h = map (|r| r.hours * 3) b)
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::Text("m1".into()), Value::Int(30)],
                vec![Value::Text("m1".into()), Value::Int(30)],
            ]
        );
    }

    #[test]
    fn cardinality_of_the_fiber_counts_the_groups_rows() {
        // ADR 0031, Decision 1's headline: `#b` is the group's row count, and
        // it agrees with its defining fold `fold `+` (|_| 1) b`.
        let rows = eval(
            r#"view counted {
                 let doubled = machines |> flat_map |_, r| (r, r) |> assume { complete };
                 doubled |> map_bags |_, b| (.rows = #b, .via_fold = fold `+` (|_| 1) b)
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        assert_eq!(
            rows,
            vec![vec![Value::Text("m1".into()), Value::Int(2), Value::Int(2)]]
        );
    }

    #[test]
    fn cardinality_counts_a_missing_value_row() {
        // The mapper discards the element, so a row whose column is missing
        // still counts.  This is the one place `#` differs from the value
        // reductions, which demand a total bag.  Counting the present values
        // is `bag.count_known` (ADR 0052), which agrees with its definition.
        let rows = eval(
            r#"view counted {
                 machines |> assume { complete } |> map_bags |_, b| (
                   .n = #b,
                   .known = bag.count_known b.last_service,
                   .spelled = fold `+` (|r| if r.last_service is missing then 0 else 1) b)
               }"#,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "operational", 10, Some("2026-01-05")),
            ],
        );
        // By name: known, n, spelled.
        let row = |id: &str, known: i64| {
            vec![
                Value::Text(id.into()),
                Value::Int(known),
                Value::Int(1),
                Value::Int(known),
            ]
        };
        assert_eq!(rows, vec![row("m1", 0), row("m2", 1)]);
    }

    #[test]
    fn count_if_and_count_true_count_satisfying_values() {
        // `bag.count_if p` counts the values satisfying `p`, over a projection
        // or the rows themselves, and `bag.count_true` the true values of a
        // `bool` bag; each agrees with its definition written out.  Doubling
        // every row makes a count of 2 distinguishable from a truth test.
        let rows = eval(
            r#"view counted {
                 let doubled = machines |> flat_map |_, r| (r, r) |> assume { complete };
                 doubled |> map_bags |_, b| (
                   .long = bag.count_if (|h| h > 20) b.hours,
                   .serviced = bag.count_if (|r| not (r.last_service is missing)) b,
                   .long_true = bag.count_true (map (|h| h > 20) b.hours),
                   .spelled = fold `+` (|h| if h > 20 then 1 else 0) b.hours)
               }"#,
            vec![
                machine("m1", "operational", 10, Some("2026-01-05")),
                machine("m2", "degraded", 30, None),
            ],
        );
        // By name: long, long_true, serviced, spelled.
        let row = |id: &str, long: i64, serviced: i64| {
            vec![
                Value::Text(id.into()),
                Value::Int(long),
                Value::Int(long),
                Value::Int(serviced),
                Value::Int(long),
            ]
        };
        assert_eq!(rows, vec![row("m1", 0, 2), row("m2", 2, 0)]);
    }

    #[test]
    fn min_max_and_the_tacks_evaluate() {
        // ADR 0031, Decision 6.  `<<`/`>>` return an operand under the same
        // total order the comparisons use; the tacks return their named side.
        let rows = eval(
            r#"view clamped {
                 machines |> flat_map |_, r| ((
                   .lo = r.hours << 15,
                   .hi = r.hours >> 15,
                   .left = r.hours <: 99,
                   .right = r.hours :> 99
                 ))
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        // By name: hi, left, lo, right.
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("m1".into()),
                Value::Int(15),
                Value::Int(10),
                Value::Int(10),
                Value::Int(99),
            ]]
        );
    }

    /// An ordered enum whose declaration order is not its text order: as
    /// strings, `"high" < "low" < "medium"`.  Every assertion below would
    /// come out differently under text comparison (ADR 0055 decision 4).
    const REPORTS: &str = r#"
        import bag
        import series
        enum Severity ordered { "low" "medium" "high" }
        unit Report { team: text  id: text }
        registry reports {
          unit { Report }
          attr { severity: Severity  note: text }
        }
    "#;

    fn report(team: &str, id: &str, severity: &str, note: &str) -> Row {
        vec![
            Value::Text(team.into()),
            Value::Text(id.into()),
            Value::Enum(severity.into()),
            Value::Text(note.into()),
        ]
    }

    fn reports() -> Vec<(&'static str, Vec<Row>)> {
        vec![(
            "reports",
            vec![
                report("a", "1", "medium", "a-medium"),
                report("a", "2", "high", "a-high"),
                report("a", "3", "low", "a-low"),
                report("b", "4", "medium", "b-medium"),
            ],
        )]
    }

    #[test]
    fn an_ordered_enum_compares_by_declaration_position() {
        let rows = eval_over(
            REPORTS,
            r#"view graded {
                 reports |> flat_map |_, r| ((
                   .serious = r.severity >= "medium",
                   .above = r.severity > "low",
                   .capped = r.severity << "medium",
                   .floored = r.severity >> "medium"
                 ))
               }"#,
            &reports(),
        );
        let e = |s: &str| Value::Enum(s.into());
        let t = |s: &str| Value::Text(s.into());
        // Canonical order: the key (id, team), then by name: above, capped,
        // floored, serious.  The enum results leave the evaluator as their
        // variant text.
        assert_eq!(
            rows,
            vec![
                vec![
                    t("1"),
                    t("a"),
                    Value::Bool(true),
                    e("medium"),
                    e("medium"),
                    Value::Bool(true),
                ],
                vec![
                    t("2"),
                    t("a"),
                    Value::Bool(true),
                    e("medium"),
                    e("high"),
                    Value::Bool(true),
                ],
                vec![
                    t("3"),
                    t("a"),
                    Value::Bool(false),
                    e("low"),
                    e("medium"),
                    Value::Bool(false),
                ],
                vec![
                    t("4"),
                    t("b"),
                    Value::Bool(true),
                    e("medium"),
                    e("medium"),
                    Value::Bool(true),
                ],
            ]
        );
    }

    #[test]
    fn an_ordered_enum_reduces_scans_and_picks_by_declaration_position() {
        let e = |s: &str| Value::Enum(s.into());
        let t = |s: &str| Value::Text(s.into());
        // `bag.max`/`bag.min`: text order would give "medium" and "high".
        let extremes = eval_over(
            REPORTS,
            r#"view extremes {
                 reports |> demote id
                         |> assume { complete }
                         |> map_bags |_, b| (.worst = bag.max b.severity, .mildest = bag.min b.severity)
               }"#,
            &reports(),
        );
        assert_eq!(
            extremes,
            vec![
                vec![t("a"), e("low"), e("high")],
                vec![t("b"), e("medium"), e("medium")],
            ]
        );
        // `last` keeps the most severe report of each team, `last (desc ..)`
        // the mildest.  Severities are distinct within a team here, which
        // `assume { arranged }` claims.
        let pick = |direction: &str| {
            eval_over(
                REPORTS,
                &format!(
                    "view picked {{
                       reports |> demote id
                               |> assume {{ complete }}
                               |> assume {{ arranged }}
                               |> last {direction}
                     }}"
                ),
                &reports(),
            )
        };
        // The key, then by name: team, id, note, severity.
        assert_eq!(
            pick("severity"),
            vec![
                vec![t("a"), t("2"), t("a-high"), e("high")],
                vec![t("b"), t("4"), t("b-medium"), e("medium")],
            ]
        );
        assert_eq!(
            pick("(desc severity)"),
            vec![
                vec![t("a"), t("3"), t("a-low"), e("low")],
                vec![t("b"), t("4"), t("b-medium"), e("medium")],
            ]
        );
        // A scan ordered by severity: the first value under the order is the
        // mildest report's note, the last value the most severe one's.
        let bracket = eval_over(
            REPORTS,
            r#"view bracket {
                 reports |> demote id
                         |> assume { arranged }
                         |> map_bags |_, b| (
                           .mildest = series.first_value (|r| r.note) (|r| r.severity) b,
                           .worst = series.last_value (|r| r.note) (|r| r.severity) b
                         )
               }"#,
            &reports(),
        );
        let team_a: Vec<&Row> = bracket.iter().filter(|r| r[0] == t("a")).collect();
        assert_eq!(team_a.len(), 3);
        for row in team_a {
            assert_eq!(row[1], t("a-low"), "first under the order: {row:?}");
            assert_eq!(row[2], t("a-high"), "last under the order: {row:?}");
        }
    }

    #[test]
    fn map_bags_windows_one_row_per_member() {
        let rows = eval(
            r#"view windowed {
                 let doubled = machines |> flat_map |_, r| (r, r);
                 doubled |> map_bags |_, b| (.h = cast[real] b.hours)
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::Text("m1".into()), Value::Real(10.0)],
                vec![Value::Text("m1".into()), Value::Real(10.0)],
            ]
        );
    }

    #[test]
    fn split_and_bind_reconstruct_the_table() {
        let rows = eval(
            r#"view roundtrip {
                 let parts = machines |> split |k| k.id == "m1";
                 parts |> union
               }"#,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "degraded", 20, None),
                machine("m3", "failure", 30, None),
            ],
        );
        // The matching side comes first, then the rest, in input order.
        let ids: Vec<&Value> = rows.iter().map(|r| &r[0]).collect();
        assert_eq!(
            ids,
            vec![
                &Value::Text("m1".into()),
                &Value::Text("m2".into()),
                &Value::Text("m3".into()),
            ]
        );
        assert_eq!(rows.len(), 3);
    }

    fn split_side_ids(body: &str) -> Vec<Value> {
        let rows = eval(
            body,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "degraded", 20, None),
                machine("m3", "failure", 30, None),
            ],
        );
        rows.into_iter().map(|r| r[0].clone()).collect()
    }

    #[test]
    fn let_pair_binds_each_side_of_a_split() {
        // ADR 0047: the first name is the predicate's side, the second the rest.
        let matching = split_side_ids(
            r#"view matching {
                 let (hit, _) = machines |> split |k| k.id == "m1";
                 hit
               }"#,
        );
        assert_eq!(matching, vec![Value::Text("m1".into())]);
        let rest = split_side_ids(
            r#"view rest {
                 let (_, miss) = machines |> split |k| k.id == "m1";
                 miss
               }"#,
        );
        assert_eq!(
            rest,
            vec![Value::Text("m2".into()), Value::Text("m3".into())]
        );
    }

    #[test]
    fn assume_confined_passes_the_pair_through() {
        // ADR 0048 decision 5: a claim changes no data.
        let ids = split_side_ids(
            r#"view claimed {
                 let (hit, _) = machines |> split |k| k.id == "m1"
                                         |> assume { confined };
                 hit
               }"#,
        );
        assert_eq!(ids, vec![Value::Text("m1".into())]);
    }

    const FLEET: &str = r#"
        unit Machine { id: text }
        unit Site { code: text }
        store sites {
          unit { Site }
          attr { region: text }
        }
        store machines {
          unit { Machine }
          attr {
            site: text
            hours: int
          }
        }
    "#;

    fn fleet_rows() -> Vec<(&'static str, Vec<Row>)> {
        vec![
            (
                "sites",
                vec![vec![Value::Text("s1".into()), Value::Text("north".into())]],
            ),
            (
                "machines",
                vec![
                    vec![
                        Value::Text("m1".into()),
                        Value::Text("s1".into()),
                        Value::Int(10),
                    ],
                    vec![
                        Value::Text("m2".into()),
                        Value::Text("sX".into()),
                        Value::Int(20),
                    ],
                ],
            ),
        ]
    }

    #[test]
    fn lookup_keeps_unmatched_rows_with_missing() {
        let rows = eval_over(
            FLEET,
            r#"view located { machines |> lookup sites |_, r| (.code = r.site) }"#,
            &fleet_rows(),
        );
        // By name: hours, region, site.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Int(10),
                    Value::Text("north".into()),
                    Value::Text("s1".into()),
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Int(20),
                    Value::Missing,
                    Value::Text("sX".into()),
                ],
            ]
        );
    }

    #[test]
    fn lookup_by_a_composite_key_and_by_a_reference() {
        let stores = r#"
            unit Site { code: text }
            unit Slot { code: text  day: int }
            unit Visit { site: Site  day: int }
            store sites { unit { Site }  attr { region: text } }
            store slots { unit { Slot }  attr { crew: int } }
            store visits {
              unit { Visit }
              domain { site: sites }
              attr { note: text }
            }
        "#;
        let data = vec![
            (
                "sites",
                vec![
                    vec![Value::Text("s1".into()), Value::Text("north".into())],
                    vec![Value::Text("s2".into()), Value::Text("south".into())],
                ],
            ),
            (
                "slots",
                vec![
                    vec![Value::Text("s1".into()), Value::Int(1), Value::Int(3)],
                    vec![Value::Text("s1".into()), Value::Int(2), Value::Int(5)],
                ],
            ),
            (
                "visits",
                vec![
                    vec![
                        Value::Text("s1".into()),
                        Value::Int(2),
                        Value::Text("a".into()),
                    ],
                    vec![
                        Value::Text("s2".into()),
                        Value::Int(1),
                        Value::Text("b".into()),
                    ],
                ],
            ),
        ];
        // Two key fields, matched by name: only (s1, 2) has a slot.  Rows
        // come back in canonical column order (`day` before `site.code`).
        let rows = eval_over(
            stores,
            r#"view crewed {
              visits
                |> lookup slots |k, _| (.day = k.day, .code = k.site.code)
                |> filter |_, r| not (r.crew is missing)
            }"#,
            &data,
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::Int(2),
                Value::Text("s1".into()),
                Value::Int(5),
                Value::Text("a".into()),
            ]]
        );
        // A reference is the record of its unit's key.
        let rows = eval_over(
            stores,
            r#"view regions { visits |> lookup_total sites |k, _| k.site }"#,
            &data,
        );
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .any(|r| r.contains(&Value::Text("south".into())))
        );
    }

    const KEYLESS: &str = r#"
        import bag
        unit Fleet {}
        unit Machine { id: text }
        store settings { unit { Fleet } attr { cap: int  low: int } }
        store notes { unit { Fleet } attr* { note: text } }
        store machines { unit { Machine } attr { hours: int } }
    "#;

    fn keyless_rows(settings: Vec<Row>) -> Vec<(&'static str, Vec<Row>)> {
        vec![
            ("settings", settings),
            (
                "notes",
                vec![vec![Value::Text("a".into())], vec![Value::Text("b".into())]],
            ),
            (
                "machines",
                vec![
                    vec![Value::Text("m1".into()), Value::Int(10)],
                    vec![Value::Text("m2".into()), Value::Int(30)],
                ],
            ),
        ]
    }

    #[test]
    fn a_reducer_at_the_empty_key_runs_once_or_not_at_all() {
        // ADR 0067 decision 7: one row over the whole table, and no row
        // over an empty one (not one row of missing values).
        let view = "view total {
            machines |> demote id |> assume { complete }
                     |> map_bags |_, b| (.n = #b, .hours = bag.sum b.hours)
        }";
        let rows = eval_over(KEYLESS, view, &keyless_rows(vec![]));
        assert_eq!(rows, vec![vec![Value::Int(40), Value::Int(2)]]);
        let mut empty = keyless_rows(vec![]);
        empty[2].1.clear();
        assert!(eval_over(KEYLESS, view, &empty).is_empty());
    }

    #[test]
    fn a_keyless_lookup_reads_the_one_fiber() {
        // ADR 0067 decision 4: every left row gets the one row's columns
        // (by name: cap, hours, low), or each row of a keyless bag.
        let one = vec![vec![Value::Int(20), Value::Int(5)]];
        let rows = eval_over(
            KEYLESS,
            "view v { machines |> lookup_total settings }",
            &keyless_rows(one),
        );
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Int(20),
                    Value::Int(10),
                    Value::Int(5)
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Int(20),
                    Value::Int(30),
                    Value::Int(5)
                ],
            ]
        );
        let rows = eval_over(
            KEYLESS,
            "view v { machines |> lookup notes }",
            &keyless_rows(vec![]),
        );
        assert_eq!(rows.len(), 4);
        // An empty keyless table: `lookup` leaves the columns missing, and
        // `lookup_total` fails the view.
        let rows = eval_over(
            KEYLESS,
            "view v { machines |> lookup settings }",
            &keyless_rows(vec![]),
        );
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r[1] == Value::Missing));
        let error = try_eval_over(
            KEYLESS,
            "view v { machines |> lookup_total settings }",
            &keyless_rows(vec![]),
        )
        .expect_err("settings is empty");
        assert!(error.drops_output);
        assert!(error.message.contains("which is empty"), "{error}");
    }

    #[test]
    fn unpivot_of_a_keyless_row_is_keyed_by_name() {
        // ADR 0067 decision 3: one row per folded cell, keyed by `name`
        // alone; `pivot` spreads them back to the one row.
        let one = vec![vec![Value::Int(20), Value::Int(5)]];
        let rows = eval_over(
            KEYLESS,
            "view v { settings |> unpivot name value }",
            &keyless_rows(one.clone()),
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::Enum("cap".into()), Value::Int(20)],
                vec![Value::Enum("low".into()), Value::Int(5)],
            ]
        );
        let rows = eval_over(
            KEYLESS,
            "view v { settings |> unpivot name value |> pivot name value }",
            &keyless_rows(one.clone()),
        );
        assert_eq!(rows, one);
        let rows = eval_over(
            KEYLESS,
            "view v { settings |> unpivot name value |> pivot name value }",
            &keyless_rows(vec![]),
        );
        assert!(rows.is_empty());
    }

    #[test]
    fn lookup_total_fails_on_an_unmatched_row() {
        // ADR 0065: an unmatched row is not dropped; it fails the view,
        // naming the key, and the whole output is dropped.
        let error = try_eval_over(
            FLEET,
            r#"view located { machines |> lookup_total sites |_, r| (.code = r.site) }"#,
            &fleet_rows(),
        )
        .expect_err("m2's site is not in sites");
        assert!(error.drops_output);
        assert!(error.message.contains("code = sX"), "{error}");
    }

    #[test]
    fn lookup_into_a_bag_adds_one_row_per_match() {
        let stores = format!(
            "{FLEET}
            store site_log {{
              unit {{ Site }}
              attr* {{ note: text }}
            }}"
        );
        let mut data = fleet_rows();
        data.push((
            "site_log",
            vec![
                vec![Value::Text("s1".into()), Value::Text("a".into())],
                vec![Value::Text("s1".into()), Value::Text("b".into())],
            ],
        ));
        let rows = eval_over(
            &stores,
            r#"view logged { machines |> lookup site_log |_, r| (.code = r.site) }"#,
            &data,
        );
        // `m1` matches both notes; `m2` matches none and keeps one row.
        // By name: hours, note, site.
        let notes: Vec<_> = rows.iter().map(|r| (r[0].clone(), r[2].clone())).collect();
        assert_eq!(
            notes,
            vec![
                (Value::Text("m1".into()), Value::Text("a".into())),
                (Value::Text("m1".into()), Value::Text("b".into())),
                (Value::Text("m2".into()), Value::Missing),
            ]
        );
    }

    const READINGS: &str = r#"
        unit Slot { ts: int }
        store readings {
          unit { Slot }
          attr {
            temperature: real
            humidity: real
          }
        }
    "#;

    #[test]
    fn unpivot_folds_all_attributes_and_drops_missing_cells() {
        let rows = eval_over(
            SPARSE_READINGS,
            r#"view long { readings |> unpivot metric reading }"#,
            &[(
                "readings",
                vec![
                    vec![Value::Int(1), Value::Real(20.0), Value::Real(30.0)],
                    vec![Value::Int(2), Value::Real(21.0), Value::Missing],
                ],
            )],
        );
        // The missing humidity cell at ts=2 yields no row (drop semantics),
        // so the value column is total.  The key presents by name: metric,
        // ts.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Enum("temperature".into()),
                    Value::Int(1),
                    Value::Real(20.0)
                ],
                vec![
                    Value::Enum("humidity".into()),
                    Value::Int(1),
                    Value::Real(30.0)
                ],
                vec![
                    Value::Enum("temperature".into()),
                    Value::Int(2),
                    Value::Real(21.0)
                ],
            ]
        );
    }

    const SPARSE_READINGS: &str = r#"
        unit Slot { ts: int }
        store readings {
          unit { Slot }
          attr {
            temperature: real
            humidity: real?
          }
        }
    "#;

    #[test]
    fn pivot_gathers_each_residual_fiber_into_one_wide_row() {
        // Two long rows per slot gather into one wide row; keys come out in
        // key order, like `map_bags`'s groups.
        let rows = eval_over(
            READINGS,
            r#"view wide { readings |> unpivot metric reading |> pivot metric reading }"#,
            &[(
                "readings",
                vec![
                    vec![Value::Int(2), Value::Real(21.0), Value::Real(31.0)],
                    vec![Value::Int(1), Value::Real(20.0), Value::Real(30.0)],
                ],
            )],
        );
        // By name: humidity, temperature.
        assert_eq!(
            rows,
            vec![
                vec![Value::Int(1), Value::Real(30.0), Value::Real(20.0)],
                vec![Value::Int(2), Value::Real(31.0), Value::Real(21.0)],
            ]
        );
    }

    /// A history keyed by `(machine, taken_at)`: the shape whose grading
    /// survives `demote` (ADR 0024).
    const HISTORY: &str = r#"
        unit Sample {
          machine: text
          taken_at: date
        }
        store history {
          unit { Sample }
          attr { temperature: real }
        }
    "#;

    #[test]
    fn demote_moves_key_columns_into_the_attributes() {
        // `demote c a` moves both columns out of the key and into the
        // attributes, as the checker's `op_demote` types them (ADR 0024
        // section 3).  The view presents canonical order: key b, then a, c,
        // x (ADR 0043 decision 4).
        let rows = eval_over(
            r#"
                unit Triple {
                  a: text
                  b: text
                  c: text
                }
                store t {
                  unit { Triple }
                  attr { x: int }
                }
            "#,
            r#"view coarse { t |> demote c a }"#,
            &[(
                "t",
                vec![vec![
                    Value::Text("a1".into()),
                    Value::Text("b1".into()),
                    Value::Text("c1".into()),
                    Value::Int(7),
                ]],
            )],
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("b1".into()),
                Value::Text("a1".into()),
                Value::Text("c1".into()),
                Value::Int(7),
            ]]
        );
    }

    #[test]
    fn group_by_gives_the_rows_of_the_move_it_derives() {
        // ADR 0084: `group_by` is a derived form, the `demote`, the
        // `promote`, or both that its target implies from the input's key.
        let schema = r#"
            unit Triple {
              a: text
              b: text
              c: text
            }
            store t {
              unit { Triple }
              attr { x: int  y: text }
            }
        "#;
        let text = |s: &str| Value::Text(s.into());
        let data = [(
            "t",
            vec![
                vec![text("a1"), text("b1"), text("c1"), Value::Int(7), text("p")],
                vec![text("a1"), text("b2"), text("c1"), Value::Int(8), text("q")],
                vec![text("a2"), text("b1"), text("c2"), Value::Int(9), text("p")],
            ],
        )];
        for (grouped, moved) in [
            ("t |> group_by b", "t |> demote a c"),
            ("t |> group_by c a", "t |> demote b"),
            ("t |> group_by ()", "t |> demote a b c"),
            ("t |> group_by a b c y", "t |> promote y"),
            (
                "t |> demote b |> group_by a c b",
                "t |> demote b |> promote b",
            ),
            // A mixed target: the demote, then the promote.
            ("t |> group_by y", "t |> demote a b c |> promote y"),
            ("t |> group_by y a", "t |> demote b c |> promote y"),
            ("t |> group_by y x a", "t |> demote b c |> promote y x"),
        ] {
            let rows = |body: &str| eval_over(schema, &format!("view v {{ {body} }}"), &data);
            assert_eq!(rows(grouped), rows(moved), "{grouped}");
        }
    }

    #[test]
    fn promote_then_demote_restores_the_rows() {
        // The exact round trip is the identity on the rows (`demote_promote`),
        // presented in canonical order: hours, last_service, status.
        let rows = eval(
            r#"view same {
                 machines |> promote hours |> demote hours
               }"#,
            vec![machine("m1", "operational", 10, None)],
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("m1".into()),
                Value::Int(10),
                Value::Missing,
                Value::Enum("operational".into()),
            ]]
        );
    }

    #[test]
    fn demote_then_promote_is_the_identity() {
        // The other round-trip order (`promote_demote`): the demoted column
        // is the last attribute, so promoting it back restores the source
        // exactly, column order included.
        let source = vec![
            vec![
                Value::Text("m1".into()),
                Value::Date("2026-01-01".into()),
                Value::Real(300.0),
            ],
            vec![
                Value::Text("m1".into()),
                Value::Date("2026-01-02".into()),
                Value::Real(302.5),
            ],
        ];
        let rows = eval_over(
            HISTORY,
            r#"view same { history |> demote taken_at |> promote taken_at }"#,
            &[("history", source.clone())],
        );
        assert_eq!(rows, source);
    }

    /// The stride grid of ADR 0037 decision 1: window starts are the
    /// multiples of `stride` anchored at the domain's zero, and a point
    /// lands in every window `w` with `w <= p < w + size`.  Mirrors
    /// `Mensura.Units.Instant.mem_windowStarts`.
    #[test]
    fn dense_aligns_the_grid_at_both_ends() {
        // The lower bound rounds *up* to a slot, so the window that merely
        // contains it is excluded: part of it precedes the entity's history
        // (ADR 0038 decision 3).
        assert_eq!(first_full_slot(0, 15), 0);
        assert_eq!(first_full_slot(1, 15), 15);
        assert_eq!(first_full_slot(15, 15), 15);
        // Pre-epoch bounds align the same way, by euclidean division.
        assert_eq!(first_full_slot(-1, 15), 0);
        assert_eq!(first_full_slot(-15, 15), -15);
        assert_eq!(first_full_slot(-16, 15), -15);
        // The upper bound is `closed`'s own predicate, floored to the grid:
        // the largest slot with `slot + size + lateness <= effective`.
        assert_eq!(last_closed_slot(100, 15, 10, 15), 75);
        assert_eq!(last_closed_slot(40, 15, 10, 15), 15);
        assert_eq!(last_closed_slot(25, 15, 10, 15), 0);
        assert_eq!(last_closed_slot(24, 15, 10, 15), -15);
    }

    /// `dense` completes the grid the reduction left holes in, including for
    /// a machine that never reported at all (ADR 0038's motivating case).
    #[test]
    fn dense_fills_the_closed_grid() {
        const FLEET: &str = r#"
            import bag
            import si
            unit Machine { machine_id: text }
            store machines { unit { Machine } attr { activated: instant } }
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
              lateness { taken_at: 10.0 * si.minute }
            }
        "#;
        let ms = |at: &str| temporal::instant_to_ms(at).expect("an instant");
        // One watermark per grain, raised by a declared floor (ADR 0041):
        // the floor is what lets `M-19`, which never reported, have closed
        // windows at all.
        let mut observed = BTreeMap::new();
        observed.insert(vec!["M-07".to_string()], ms("2026-08-10T10:41:00.000Z"));
        let mut contracts = Contracts::new();
        contracts.insert(
            "readings".to_string(),
            vec![(
                Lateness {
                    column: "taken_at".to_string(),
                    bound: 600_000,
                    grain: vec!["machine_id".to_string()],
                    span: mensura_syntax::Span::new(0, 0),
                },
                Watermarks::new(observed, Some(ms("2026-08-10T10:41:00.000Z"))),
            )],
        );
        let mut rows = try_eval_with(
            FLEET,
            r#"view sensor_health {
                 readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)
                          |> demote taken_at
                          |> closed
                          |> map_bags |k, b| (.n = #b,
                                              .hot = bag.count_if (|t| t > 300.0) b.temperature,
                                              .peak = bag.max b.temperature)
                          |> dense w machines activated
               }"#,
            &[
                (
                    "machines",
                    vec![
                        vec![
                            Value::Text("M-07".into()),
                            Value::Instant("2026-08-10T10:00:00.000Z".into()),
                        ],
                        vec![
                            Value::Text("M-19".into()),
                            Value::Instant("2026-08-10T10:00:00.000Z".into()),
                        ],
                    ],
                ),
                (
                    "readings",
                    vec![vec![
                        Value::Text("M-07".into()),
                        Value::Instant("2026-08-10T10:07:31.221Z".into()),
                        Value::Real(351.2),
                    ]],
                ),
            ],
            contracts,
        )
        .expect("should evaluate");
        rows.sort_by_key(|r| (r[0].grain_key(), r[1].grain_key()));
        // Two closed slots per machine (10:00 and 10:15, since 10:30 is not
        // yet final at a 10:41 watermark), and four rows where the reduction
        // produced one.  `n` fills with `+`'s identity, which is true: zero
        // readings were reduced.  `hot` is `bag.count_if`, a fold at `+` once
        // its predicate is applied, so it fills with `0` too: no reading in an
        // empty window was hot.  `peak` has no identity to fill from, so it
        // is absent, and that absence is what distinguishes a silent
        // interval from a cold one.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::Text("M-07".into()),
                    Value::Instant("2026-08-10T10:00:00.000Z".into()),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Real(351.2),
                ],
                vec![
                    Value::Text("M-07".into()),
                    Value::Instant("2026-08-10T10:15:00.000Z".into()),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Missing,
                ],
                vec![
                    Value::Text("M-19".into()),
                    Value::Instant("2026-08-10T10:00:00.000Z".into()),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Missing,
                ],
                vec![
                    Value::Text("M-19".into()),
                    Value::Instant("2026-08-10T10:15:00.000Z".into()),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Missing,
                ],
            ]
        );
    }

    #[test]
    fn window_starts_follow_the_stride_grid() {
        // Tumbling (`stride == size`): exactly one window per point.
        assert_eq!(window_starts(0, 15, 15), vec![0]);
        assert_eq!(window_starts(7, 15, 15), vec![0]);
        assert_eq!(window_starts(15, 15, 15), vec![15]);
        // Overlapping: `size / stride` windows contain the point.
        assert_eq!(window_starts(15, 15, 5), vec![5, 10, 15]);
        assert_eq!(window_starts(0, 15, 5), vec![-10, -5, 0]);
        // A stride wider than the size leaves gaps, and a point in one
        // lands in no window at all (legal, and occasionally wanted).
        assert_eq!(window_starts(10, 5, 15), Vec::<i64>::new());
        assert_eq!(window_starts(15, 5, 15), vec![15]);
        // The left edge is inclusive and the right edge is exclusive, which
        // is what makes a closed window's boundary row safe.
        assert_eq!(window_starts(14, 15, 15), vec![0]);
    }

    /// `last p` keeps one row per fiber, the one with the maximal point
    /// (ADR 0037 decision 7).  A reduction, so the output is one row per
    /// key rather than one per input row.
    #[test]
    fn last_keeps_the_maximal_point_row() {
        const HISTORY: &str = r#"
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
            }
        "#;
        let reading = |m: &str, at: &str, t: f64| -> Row {
            vec![
                Value::Text(m.into()),
                Value::Instant(at.into()),
                Value::Real(t),
            ]
        };
        let rows = eval_over(
            HISTORY,
            r#"view newest {
                 readings |> demote taken_at |> assume { complete } |> last taken_at
               }"#,
            &[(
                "readings",
                vec![
                    // Deliberately out of order, and interleaved across two
                    // machines: the argmax is per fiber, not global.
                    reading("m1", "2026-08-10T10:00:00.000Z", 300.0),
                    reading("m2", "2026-08-10T12:00:00.000Z", 310.0),
                    reading("m1", "2026-08-10T11:00:00.000Z", 305.0),
                    reading("m2", "2026-08-10T09:00:00.000Z", 295.0),
                ],
            )],
        );
        assert_eq!(
            rows,
            vec![
                // The view presents canonical order (ADR 0043 decision 4):
                // (machine_id, taken_at, temperature).
                vec![
                    Value::Text("m1".into()),
                    Value::Instant("2026-08-10T11:00:00.000Z".into()),
                    Value::Real(305.0),
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Instant("2026-08-10T12:00:00.000Z".into()),
                    Value::Real(310.0),
                ],
            ]
        );
        // The marked point is the argmin over the same data: one comparison
        // flip, the same operation at the dual order.
        let oldest = eval_over(
            HISTORY,
            r#"view first_reading {
                 readings |> demote taken_at
                          |> assume { complete }
                          |> last (desc taken_at)
               }"#,
            &[(
                "readings",
                vec![
                    reading("m1", "2026-08-10T10:00:00.000Z", 300.0),
                    reading("m2", "2026-08-10T12:00:00.000Z", 310.0),
                    reading("m1", "2026-08-10T11:00:00.000Z", 305.0),
                    reading("m2", "2026-08-10T09:00:00.000Z", 295.0),
                ],
            )],
        );
        assert_eq!(
            oldest,
            vec![
                vec![
                    Value::Text("m1".into()),
                    Value::Instant("2026-08-10T10:00:00.000Z".into()),
                    Value::Real(300.0),
                ],
                vec![
                    Value::Text("m2".into()),
                    Value::Instant("2026-08-10T09:00:00.000Z".into()),
                    Value::Real(295.0),
                ],
            ]
        );
    }

    /// A sequence order (ADR 0078) compares component by component, each in
    /// its own direction, and `desc` of a sequence flips every component.
    #[test]
    fn a_lexicographic_order_breaks_ties_in_its_later_components() {
        const HISTORY: &str = r#"
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
            }
        "#;
        let at = |h: u32| Value::Instant(format!("2026-08-10T{h:02}:00:00.000Z"));
        let data = || {
            vec![(
                "readings",
                [(10, 300.0), (11, 305.0), (12, 305.0)]
                    .iter()
                    .map(|&(h, t)| vec![Value::Text("m1".into()), at(h), Value::Real(t)])
                    .collect::<Vec<Row>>(),
            )]
        };
        // The kept row's time, per point.
        for (point, hour) in [
            ("(temperature, taken_at)", 12),
            ("(temperature, desc taken_at)", 11),
            ("(desc (temperature, desc taken_at))", 10),
            ("(desc temperature, desc taken_at)", 10),
        ] {
            let rows = eval_over(
                HISTORY,
                &format!(
                    "view v {{ readings |> demote taken_at |> assume {{ complete }} \
                     |> last {point} }}"
                ),
                &data(),
            );
            assert_eq!(rows.len(), 1, "{point}");
            assert_eq!(rows[0][1], at(hour), "{point}");
        }
        // The same orders in a key lambda: the last row's time.
        for (key, hour) in [
            ("(r.temperature, r.taken_at)", 12),
            ("(r.temperature, desc r.taken_at)", 11),
            ("desc (r.temperature, r.taken_at)", 10),
        ] {
            let rows = eval_over(
                HISTORY,
                &format!(
                    "view v {{ readings |> demote taken_at |> assume {{ complete }} \
                     |> map_bags |k, b| (.at = fold_by `:>` (|r| r.taken_at) (|r| {key}) b) }}"
                ),
                &data(),
            );
            assert_eq!(rows[0][1], at(hour), "{key}");
        }
        // A key lambda named with `let` orders as the inline one does, and
        // `desc` distributes over the sequence it returns.
        let rows = eval_over(
            HISTORY,
            "let hot { |r| (r.temperature, desc r.taken_at) }
             view v { readings |> demote taken_at |> assume { complete }
                      |> map_bags |k, b| (
                        .first = fold_by `:>` (|r| r.taken_at) hot b,
                        .last = fold_by `:>` (|r| r.taken_at) (|r| desc (hot r)) b
                      ) }",
            &data(),
        );
        assert_eq!(rows[0][1], at(11));
        assert_eq!(rows[0][2], at(10));
    }

    /// `series.first_value` and `series.last_value` are one scan at keep-left
    /// under the two orders: every row of a fiber sees the fiber's first and
    /// last value, so the two columns are constant across a machine and
    /// nothing is missing anywhere (a keep-left scan has no empty prefix).
    /// The dual order is not coded: `last_value` reuses `scan` at a `desc`
    /// key, exactly as `lead` reuses `prescan`.
    #[test]
    fn first_and_last_value_bracket_each_fiber() {
        const HISTORY: &str = r#"
            import series
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
            }
        "#;
        let reading = |m: &str, at: &str, t: f64| -> Row {
            vec![
                Value::Text(m.into()),
                Value::Instant(at.into()),
                Value::Real(t),
            ]
        };
        let rows = eval_over(
            HISTORY,
            r#"view bracket {
                 readings |> demote taken_at
                          |> map_bags |k, b| (
                            .opening = series.first_value (|r| r.temperature) (|r| r.taken_at) b,
                            .closing = series.last_value (|r| r.temperature) (|r| r.taken_at) b
                          )
               }"#,
            &[(
                "readings",
                vec![
                    // Out of order and interleaved, so "first" and "last"
                    // are under the key, not under insertion.
                    reading("m1", "2026-08-10T11:00:00.000Z", 305.0),
                    reading("m2", "2026-08-10T12:00:00.000Z", 310.0),
                    reading("m1", "2026-08-10T10:00:00.000Z", 300.0),
                    reading("m1", "2026-08-10T12:00:00.000Z", 302.0),
                ],
            )],
        );
        // One output row per input row (the window shape), keyed by machine;
        // within a machine the two columns do not vary.
        assert_eq!(rows.len(), 4);
        let m1: Vec<&Row> = rows
            .iter()
            .filter(|r| r[0] == Value::Text("m1".into()))
            .collect();
        assert_eq!(m1.len(), 3);
        // By name: closing, then opening.
        for r in &m1 {
            assert_eq!(r[1], Value::Real(302.0), "last under the order: {r:?}");
            assert_eq!(r[2], Value::Real(300.0), "first under the order: {r:?}");
        }
        // A single-reading machine: its only row is both the first and the
        // last, so the two agree and neither is missing.
        let m2 = rows
            .iter()
            .find(|r| r[0] == Value::Text("m2".into()))
            .expect("m2 has a reading");
        assert_eq!(m2[1], Value::Real(310.0));
        assert_eq!(m2[2], Value::Real(310.0));
    }

    /// `bag.first_by` and `bag.last_by` (ADR 0080) reduce a fiber to the
    /// value at its first and last row under the order.  Two readings tie at
    /// the top temperature and two at the bottom, so the second component
    /// of the key, and its `desc`, decide which label is kept.
    #[test]
    fn first_and_last_by_keep_the_value_at_either_end() {
        const HISTORY: &str = r#"
            import bag
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real  label: text }
            }
        "#;
        let at = |h: u32| format!("2026-08-10T{h:02}:00:00.000Z");
        let data = vec![(
            "readings",
            [
                (12, 305.0, "noon"),
                (10, 300.0, "ten"),
                (13, 300.0, "one"),
                (11, 305.0, "eleven"),
            ]
            .iter()
            .map(|&(h, t, l)| {
                vec![
                    Value::Text("m1".into()),
                    Value::Instant(at(h)),
                    Value::Real(t),
                    Value::Text(l.into()),
                ]
            })
            .collect::<Vec<Row>>(),
        )];
        let rows = eval_over(
            HISTORY,
            r#"view v {
                 readings |> demote taken_at
                          |> assume { complete }
                          |> map_bags |k, b| (
                    .a_opening = bag.first_by (|r| r.temperature) (|r| r.taken_at) b,
                    .b_closing = bag.last_by (|r| r.temperature) (|r| r.taken_at) b,
                    .c_hottest_latest = bag.last_by (|r| r.label) (|r| (r.temperature, r.taken_at)) b,
                    .d_hottest_earliest = bag.last_by (|r| r.label) (|r| (r.temperature, desc r.taken_at)) b,
                    .e_coldest_earliest = bag.first_by (|r| r.label) (|r| (r.temperature, r.taken_at)) b,
                    .f_coldest_latest = bag.first_by (|r| r.label) (|r| (r.temperature, desc r.taken_at)) b
                  )
               }"#,
            &data,
        );
        assert_eq!(rows.len(), 1);
        let text = |s: &str| Value::Text(s.into());
        assert_eq!(rows[0][1], Value::Real(300.0), "the value at 10:00");
        assert_eq!(rows[0][2], Value::Real(300.0), "the value at 13:00");
        assert_eq!(rows[0][3], text("noon"));
        assert_eq!(rows[0][4], text("eleven"));
        assert_eq!(rows[0][5], text("ten"));
        assert_eq!(rows[0][6], text("one"));
    }

    /// `fold_by` folds each fiber left to right in the key's order, the first
    /// value starting the fold, at a function or at a table operator: the
    /// order is the key's, not insertion's, so `9` precedes `10` and the
    /// descending key reverses the list.
    #[test]
    fn fold_by_folds_each_fiber_in_the_keys_order() {
        const LINES: &str = r#"
            import unicode
            unit Line { order_id: text  line: int }
            registry lines {
              unit { Line }
              attr { sku: text  qty: real }
            }
        "#;
        let line = |o: &str, n: i64, sku: &str, qty: f64| -> Row {
            vec![
                Value::Text(o.into()),
                Value::Int(n),
                Value::Text(sku.into()),
                Value::Real(qty),
            ]
        };
        let rows = eval_over(
            LINES,
            r#"view summary {
                 lines |> demote line
                       |> assume { complete }
                       |> map_bags |k, b| (
                         .listed = fold_by (unicode.join ", ")
                                           (|r| format "{}" r.line) (|r| r.line) b,
                         .reversed = fold_by (unicode.join "/") (|r| r.sku) (|r| desc r.line) b,
                         .smoothed = fold_by (|acc| |x| 0.5 * acc + 0.5 * x)
                                             (|r| r.qty) (|r| r.line) b,
                         .final_qty = fold_by `:>` (|r| r.qty) (|r| r.line) b
                       )
               }"#,
            &[(
                "lines",
                vec![
                    line("a", 10, "bolt", 1.0),
                    line("b", 1, "nut", 5.0),
                    line("a", 9, "gear", 2.0),
                    line("a", 1041, "pin", 4.0),
                ],
            )],
        );
        assert_eq!(rows.len(), 2);
        // By name after the key: final_qty, listed, reversed, smoothed.
        let a = rows
            .iter()
            .find(|r| r[0] == Value::Text("a".into()))
            .expect("order a");
        assert_eq!(a[1], Value::Real(4.0));
        assert_eq!(a[2], Value::Text("9, 10, 1041".into()));
        assert_eq!(a[3], Value::Text("pin/bolt/gear".into()));
        // ((2 + 1) / 2 + 4) / 2: the order decides the value.
        assert_eq!(a[4], Value::Real(2.75));
        // A one-row fiber is its value; the combiner is never called.
        let b = rows
            .iter()
            .find(|r| r[0] == Value::Text("b".into()))
            .expect("order b");
        assert_eq!(b[2], Value::Text("1".into()));
        assert_eq!(b[4], Value::Real(5.0));
    }

    /// Pre-epoch points are the reason the grid uses euclidean division: a
    /// truncating `/` rounds toward zero, which would shift every negative
    /// point's window by a whole stride.
    #[test]
    fn window_starts_do_not_shift_before_the_epoch() {
        assert_eq!(window_starts(-1, 15, 15), vec![-15]);
        assert_eq!(window_starts(-15, 15, 15), vec![-15]);
        assert_eq!(window_starts(-16, 15, 15), vec![-30]);
    }

    /// End to end over instants: the replication adds one key column and
    /// one row per containing window, and the window start is written in
    /// the point's own domain.
    #[test]
    fn window_replicates_rows_onto_the_grid() {
        const READINGS: &str = r#"
            import si
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
              lateness { taken_at: 10.0 * si.minute }
            }
        "#;
        let reading = |m: &str, at: &str, t: f64| -> Row {
            vec![
                Value::Text(m.into()),
                Value::Instant(at.into()),
                Value::Real(t),
            ]
        };
        // Quarter-hour tumbling windows: 10:07:31 lands in 10:00 only.
        let rows = eval_over(
            READINGS,
            r#"view w {
                 readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)
               }"#,
            &[(
                "readings",
                vec![reading("M-07", "2026-08-10T10:07:31.221Z", 351.2)],
            )],
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::Text("M-07".into()),
                Value::Instant("2026-08-10T10:07:31.221Z".into()),
                Value::Instant("2026-08-10T10:00:00.000Z".into()),
                Value::Real(351.2),
            ]]
        );
        // A five-minute stride under a fifteen-minute size puts the same
        // reading in three windows.
        let rows = eval_over(
            READINGS,
            r#"view w {
                 readings |> window w taken_at (15.0 * si.minute) (5.0 * si.minute)
               }"#,
            &[(
                "readings",
                vec![reading("M-07", "2026-08-10T10:07:31.221Z", 351.2)],
            )],
        );
        let starts: Vec<&Value> = rows.iter().map(|r| &r[2]).collect();
        assert_eq!(
            starts,
            vec![
                &Value::Instant("2026-08-10T09:55:00.000Z".into()),
                &Value::Instant("2026-08-10T10:00:00.000Z".into()),
                &Value::Instant("2026-08-10T10:05:00.000Z".into()),
            ]
        );
    }

    /// Two groups of samples for the `stats` module: `a` has the textbook
    /// values `2 4 4 4 5 5 7 9` in `x` (mean 5, population variance 4), and
    /// `b` the pairs `(1, 2) (2, 4) (3, 5) (4, 4) (5, 5)` in `(x, y)`.  `len`
    /// is `x` in meters, so a dimensioned column can be checked against the
    /// same numbers.
    const SAMPLES: &str = r#"
        import si
        import stats
        unit Sample { group: text  id: int }
        registry samples {
          unit { Sample }
          attr { x: real  y: real  len: length[real]  n: int }
        }
    "#;

    fn samples() -> Vec<(&'static str, Vec<Row>)> {
        let a = [2.0, 4.0, 4.0, 4.0, 5.0, 5.0, 7.0, 9.0];
        let b = [(1.0, 2.0), (2.0, 4.0), (3.0, 5.0), (4.0, 4.0), (5.0, 5.0)];
        let sample = |g: &str, id: i64, x: f64, y: f64| {
            vec![
                Value::Text(g.into()),
                Value::Int(id),
                Value::Real(x),
                Value::Real(y),
                Value::Real(x),
                Value::Int(x as i64),
            ]
        };
        let mut rows = Vec::new();
        for (i, x) in a.iter().enumerate() {
            rows.push(sample("a", i as i64, *x, 0.0));
        }
        for (i, (x, y)) in b.iter().enumerate() {
            rows.push(sample("b", 100 + i as i64, *x, *y));
        }
        vec![("samples", rows)]
    }

    /// One statistic per group, as `(group, value)` pairs.
    fn statistic(expr: &str) -> Vec<(String, f64)> {
        let rows = eval_over(
            SAMPLES,
            &format!(
                "view s {{ samples |> demote id |> assume {{ complete }} \
                 |> map_bags |k, b| (.v = try ({expr}) !! missing) }}"
            ),
            &samples(),
        );
        rows.into_iter()
            .map(|row| match &row[..] {
                [Value::Text(g), Value::Real(v)] => (g.clone(), *v),
                other => panic!("unexpected row {other:?} for `{expr}`"),
            })
            .collect()
    }

    fn assert_close(expr: &str, expected: &[(&str, f64)]) {
        let got = statistic(expr);
        assert_eq!(got.len(), expected.len(), "`{expr}`: {got:?}");
        for ((g, v), (eg, ev)) in got.iter().zip(expected) {
            assert_eq!(g, eg, "`{expr}`");
            assert!((v - ev).abs() < 1e-12, "`{expr}` at `{g}`: {v} is not {ev}");
        }
    }

    #[test]
    fn stats_moments_match_hand_computed_values() {
        // Group `a`: deviations from 5 are -3 -1 -1 -1 0 0 2 4, so the sums
        // of their squares, cubes, and fourth powers are 32, 42, and 356, and
        // over n = 8 the central moments are m2 = 4, m3 = 5.25, m4 = 44.5.
        // Group `b`, x = 1..5: deviations -2 -1 0 1 2, squares summing to 10.
        assert_close("stats.mean b.x", &[("a", 5.0), ("b", 3.0)]);
        assert_close("stats.var_pop b.x", &[("a", 4.0), ("b", 2.0)]);
        assert_close("stats.var_samp b.x", &[("a", 32.0 / 7.0), ("b", 2.5)]);
        assert_close("stats.std_pop b.x", &[("a", 2.0), ("b", 2.0f64.sqrt())]);
        assert_close(
            "stats.std_samp b.x",
            &[("a", (32.0f64 / 7.0).sqrt()), ("b", 2.5f64.sqrt())],
        );
        // g1 = m3 / m2^1.5 = 5.25 / 8; G1 = g1 sqrt(n (n - 1)) / (n - 2).
        // Group `b` is symmetric, so both are zero.
        let g1 = 5.25 / 8.0;
        assert_close("stats.skew_pop b.x", &[("a", g1), ("b", 0.0)]);
        assert_close(
            "stats.skew_samp b.x",
            &[("a", g1 * 56.0f64.sqrt() / 6.0), ("b", 0.0)],
        );
        // g2 = m4 / m2^2 - 3; G2 = ((n + 1) g2 + 6) (n - 1) / ((n - 2) (n - 3)).
        // Group `b`: m2 = 2, m4 = 34 / 5, so g2 = 1.7 - 3 = -1.3.
        let g2 = |m2: f64, m4: f64| m4 / (m2 * m2) - 3.0;
        let big_g2 = |n: f64, g2: f64| ((n + 1.0) * g2 + 6.0) * (n - 1.0) / ((n - 2.0) * (n - 3.0));
        let (ga, gb) = (g2(4.0, 44.5), g2(2.0, 6.8));
        assert_close("stats.kurt_pop b.x", &[("a", ga), ("b", gb)]);
        assert_close(
            "stats.kurt_samp b.x",
            &[("a", big_g2(8.0, ga)), ("b", big_g2(5.0, gb))],
        );
        // A dimensioned column gives the same magnitudes, in its own unit
        // (meters, then square meters for the variance).
        assert_close(
            "stats.std_samp b.len",
            &[("a", (32.0f64 / 7.0).sqrt()), ("b", 2.5f64.sqrt())],
        );
        assert_close("stats.var_pop b.len", &[("a", 4.0), ("b", 2.0)]);
        assert_close(
            "stats.skew_samp b.len",
            &[("a", g1 * 56.0f64.sqrt() / 6.0), ("b", 0.0)],
        );
        // An `int` column is converted, or read as `real` by `/`.
        assert_close(
            "stats.mean (map (|v| cast[real] v) b.n)",
            &[("a", 5.0), ("b", 3.0)],
        );
    }

    /// Every statistic over an `int` column (`n`) equals, bit for bit, the
    /// same statistic over the `real` column holding the same values (`x`):
    /// each `int` is read as `cast[real]` reads it.
    #[test]
    fn stats_over_an_int_bag_equal_stats_over_its_reals() {
        for stat in [
            "stats.mean {}",
            "stats.var_pop {}",
            "stats.var_samp {}",
            "stats.std_pop {}",
            "stats.std_samp {}",
            "stats.cov_pop (|r| {}) (|r| r.x) b",
            "stats.cov_samp (|r| r.x) (|r| {}) b",
            "stats.corr (|r| {}) (|r| r.x) b",
            "stats.skew_pop {}",
            "stats.skew_samp {}",
            "stats.kurt_pop {}",
            "stats.kurt_samp {}",
            "stats.median {}",
            "stats.quantile 0.25 {}",
            "stats.quantile 0.9 {}",
            "stats.quantile_w 0.9 (|r| {}) (|r| r.n) b",
        ] {
            let (over_int, over_real) = if stat.contains("|r|") {
                (stat.replace("{}", "r.n"), stat.replace("{}", "r.x"))
            } else {
                (stat.replace("{}", "b.n"), stat.replace("{}", "b.x"))
            };
            let (got, want) = (statistic(&over_int), statistic(&over_real));
            assert_eq!(got.len(), want.len(), "`{over_int}`");
            for ((g, v), (wg, w)) in got.iter().zip(&want) {
                assert_eq!(g, wg, "`{over_int}`");
                assert_eq!(v.to_bits(), w.to_bits(), "`{over_int}` at `{g}`");
            }
        }
    }

    #[test]
    fn an_int_read_as_real_evaluates_as_real() {
        // ADR 0074: wherever the checker reads an `int` as `real`, the
        // value is a `real` and `/` divides truly.
        assert_close("stats.mean b.n", &[("a", 5.0), ("b", 3.0)]);
        assert_close("stats.median b.n", &[("a", 4.5), ("b", 3.0)]);
        assert_close(
            "(fold `+` (|v| v) b.n + 1) / #b",
            &[("a", 5.125), ("b", 3.2)],
        );
        assert_close("stats.mean b.x + 1 / 4", &[("a", 5.25), ("b", 3.25)]);
        // Per row, at the first row, where `x` and `n` are 2.
        let at_first = |expr: &str| -> Value {
            let rows = eval_over(
                SAMPLES,
                &format!("view s {{ samples |> flat_map |k, r| (.v = {expr}) }}"),
                &samples(),
            );
            rows[0].last().expect("a column").clone()
        };
        for (expr, want) in [
            ("r.n / 4", Value::Real(0.5)),
            ("r.x / r.n !! 0.0", Value::Real(1.0)),
            ("r.x * 3 - 1", Value::Real(5.0)),
            ("(if r.x > 1 then r.x else missing) ?? 0", Value::Real(2.0)),
            ("(if r.x > 3 then r.x else missing) ?? 0", Value::Real(0.0)),
            ("if r.x > 3 then r.x else -1", Value::Real(-1.0)),
            ("if r.x > 3 then 7 else r.x", Value::Real(2.0)),
            ("if r.x < 3 then 7 else r.x", Value::Real(7.0)),
            ("cast[real] r.x", Value::Real(2.0)),
            ("cast[int, round] r.n", Value::Int(2)),
        ] {
            assert_eq!(at_first(expr), want, "`{expr}`");
        }
        // A literal in the program's own function reads as `real` where
        // that function is applied to one.
        let rows = eval_over(
            SAMPLES,
            "let cap { |v| if v > 3.0 then 0 else v }\n\
             view s { samples |> flat_map |k, r| (.v = cap r.x + 0.5) }",
            &samples(),
        );
        assert_eq!(rows[0].last(), Some(&Value::Real(2.5)));
        assert_eq!(rows[6].last(), Some(&Value::Real(0.5)));
    }

    #[test]
    fn a_lifted_branch_that_fails_is_raised_only_when_taken() {
        // The `else` branch reads no element, so it is lifted out of the
        // mapper and evaluated once; its overflow fails, and since
        // no element takes the branch, that failure must not surface.
        let src = |cond: &str| {
            format!(
                "view v {{ machines |> assume {{ complete }} |> map_bags |_, b| (
                   .n = fold `+` (|h| if {cond} then h else
                          cast[int, floor] (bag.sum (map (|x| cast[real] x) b.hours) * 1e300 * 1e300))
                        b.hours) }}"
            )
        };
        let rows = || vec![machine("m1", "operational", 10, None)];
        let out = eval(&src("h > 0"), rows());
        assert_eq!(out, vec![vec![Value::Text("m1".into()), Value::Int(10)]]);
        // Taken, its overflow is the element's value.
        let out = eval(&src("h < 0"), rows());
        assert!(unrepresentable(&out[0][1]).contains("overflow"));
    }

    #[test]
    fn a_captured_helper_applied_to_a_function_parameter_reduces() {
        // The helper's parameter `x` captures the enclosing closure's `x`,
        // so lowering renames one of them; the renamed name must reach the
        // head of `x r` too, or the runtime meets an unbound function.
        for (def, expected) in [
            ("|x| |rows| fold `+` (|r| x r) rows", (40.0, 15.0)),
            (
                "let m = |x| |rows| fold `+` (|r| x r) rows; |x| |rows| m x rows",
                (40.0, 15.0),
            ),
            (
                "let m = |x| |rows| fold `+` (|r| x r) rows; \
                 |x| |rows| fold `+` (|r| x r - m x rows) rows",
                (-280.0, -60.0),
            ),
        ] {
            let stores = format!("{SAMPLES}\nlet total {{ {def} }}");
            let rows = eval_over(
                &stores,
                "view s { samples |> demote id |> assume { complete } \
                 |> map_bags |k, b| (.v = total (|r| r.x) b) }",
                &samples(),
            );
            let (a, b) = expected;
            assert_eq!(
                rows,
                vec![
                    vec![Value::Text("a".into()), Value::Real(a)],
                    vec![Value::Text("b".into()), Value::Real(b)],
                ],
                "{def}"
            );
        }
    }

    #[test]
    fn stats_covariance_and_correlation_match_hand_computed_values() {
        // Group `b`: dx = -2 -1 0 1 2, dy = -2 0 1 0 1, so sxy = 6, sxx = 10,
        // syy = 6, and r = 6 / sqrt(60).  Group `a` has a constant `y`: its
        // covariance is zero, and its correlation does not exist (see
        // `stats_that_do_not_exist_are_invalid`).
        assert_close(
            "stats.cov_pop (|r| r.x) (|r| r.y) b",
            &[("a", 0.0), ("b", 6.0 / 5.0)],
        );
        assert_close(
            "stats.cov_samp (|r| r.x) (|r| r.y) b",
            &[("a", 0.0), ("b", 6.0 / 4.0)],
        );
        // z = x + y: in `a` it is `x`, so r = 1; in `b`, dz = -4 -1 1 1 3,
        // so sxz = 16, szz = 28, and r = 16 / sqrt(280).
        assert_close(
            "stats.corr (|r| r.x) (|r| r.x + r.y) b",
            &[("a", 1.0), ("b", 16.0 / 280.0f64.sqrt())],
        );
        // The sign is the covariance's, and the dimensions cancel.
        assert_close(
            "stats.corr (|r| r.len) (|r| 0.0 - r.x - r.y) b",
            &[("a", -1.0), ("b", -16.0 / 280.0f64.sqrt())],
        );
        assert_close(
            "stats.corr (|r| r.x) (|r| r.x) b",
            &[("a", 1.0), ("b", 1.0)],
        );
    }

    #[test]
    fn stats_order_statistics_interpolate_like_numpy() {
        // Group `a` sorted: 2 4 4 4 5 5 7 9.  Even n, so the median is the
        // mean of the 4th and 5th values.  For the quantiles, h = 7 p:
        // p = 0.25 gives h = 1.75 between 4 and 4; p = 0.9 gives h = 6.3,
        // 7 + 0.3 (9 - 7) = 7.6.  Group `b`, 1..5: odd n, median 3;
        // h = 4 p, so 0.25 is exactly the 2nd value and 0.9 is 4.6.
        assert_close("stats.median b.x", &[("a", 4.5), ("b", 3.0)]);
        assert_close("stats.quantile 0.25 b.x", &[("a", 4.0), ("b", 2.0)]);
        assert_close("stats.quantile 0.9 b.x", &[("a", 7.6), ("b", 4.6)]);
        assert_close("stats.quantile 0.0 b.x", &[("a", 2.0), ("b", 1.0)]);
        assert_close("stats.quantile 1.0 b.x", &[("a", 9.0), ("b", 5.0)]);
        assert_close("stats.quantile 0.5 b.len", &[("a", 4.5), ("b", 3.0)]);
    }

    /// `stats.mode` is the most frequent value, the smallest among equally
    /// frequent ones (ADR 0078 decision 6).
    #[test]
    fn stats_mode_is_the_smallest_of_the_most_frequent() {
        // Group `a`: 4 three times.  Group `b`: x is 1..5, every value once,
        // so the smallest; y is 2 4 5 4 5, so 4 and 5 tie at two.
        assert_close("stats.mode b.x", &[("a", 4.0), ("b", 1.0)]);
        assert_close("stats.mode b.y", &[("a", 0.0), ("b", 4.0)]);
        assert_close("cast[real] (stats.mode b.n)", &[("a", 4.0), ("b", 1.0)]);
    }

    /// The order statistics select the same values as the counting
    /// definition they replaced, which passed over the bag once per value
    /// (ADR 0071 decision 6), so the quantiles are bit-identical: the
    /// interpolation around them did not change.
    #[test]
    fn stats_order_statistics_equal_the_counting_definition() {
        let top = "fold `>>` (|w| w) b.x";
        let count = |v: &str| format!("fold `+` (|w| if w <= {v} then 1 else 0) b.x");
        let order = |k: &str| {
            format!(
                "fold `<<` (|v| if {} >= {k} then v else {top}) b.x",
                count("v")
            )
        };
        let n = "fold `+` (|_| 1) b.x";
        for p in ["0.0", "0.1", "0.25", "0.5", "0.9", "1.0"] {
            let h = format!("(cast[real] ({n} - 1) * ({p}))");
            let j = format!("(cast[int, floor] {h})");
            let counted = format!(
                "{a} + ({b} - {a}) * ({h} - cast[real] {j})",
                a = order(&format!("({j} + 1)")),
                b = order(&format!("({j} + 2)")),
            );
            let ranked = statistic(&format!("stats.quantile ({p}) b.x"));
            assert_eq!(statistic(&counted), ranked, "p = {p}");
        }
        let lower = format!(
            "fold `<<` (|v| if 2 * {} >= {n} then v else {top}) b.x",
            count("v")
        );
        let upper = format!(
            "fold `<<` (|v| if 2 * {} > {n} then v else {top}) b.x",
            count("v")
        );
        assert_eq!(
            statistic(&format!("({lower} + {upper}) / 2.0")),
            statistic("stats.median b.x")
        );
    }

    /// Sensors with counted readings: each row stands for `repeats`
    /// observations of its temperature.
    const COUNTED: &str = r#"
        import stats
        unit Reading { sensor: text  seq: int }
        registry readings {
          unit { Reading }
          attr { temperature: real  repeats: int  weight: real }
        }
    "#;

    fn counted(rows: &[(&str, f64, i64)]) -> Vec<(&'static str, Vec<Row>)> {
        let rows = rows
            .iter()
            .enumerate()
            .map(|(i, (s, t, n))| {
                vec![
                    Value::Text((*s).into()),
                    Value::Int(i as i64),
                    Value::Real(*t),
                    Value::Int(*n),
                    Value::Real(*n as f64),
                ]
            })
            .collect();
        vec![("readings", rows)]
    }

    /// `map_ranked` hands each row the weight strictly below its key and
    /// the weight through it; peers share both, whatever their order, and
    /// the result is written back at each row (ADR 0071 decisions 1 and 2).
    #[test]
    fn map_ranked_gives_peers_the_same_place() {
        let rows = eval_over(
            COUNTED,
            "view ranked { readings |> demote seq |> assume { complete } \
             |> map_bags |k, b| ( \
                  .below = map_ranked (|_| 1) (|below| |_| |_| below) (|r| r.temperature) b, \
                  .through = map_ranked (|_| 1) (|_| |through| |_| through) (|r| r.temperature) b, \
                  .hottest = map_ranked (|_| 1) (|below| |_| |_| below + 1) \
                                        (|r| desc r.temperature) b, \
                  .counted = map_ranked (|r| r.repeats) (|_| |through| |_| through) \
                                        (|r| r.temperature) b, \
                  .t = map (|r| r.temperature) b) }",
            &counted(&[
                ("s", 21.5, 1),
                ("s", 20.0, 2),
                ("s", 21.5, 3),
                ("s", 23.0, 1),
                ("s", 21.5, 1),
            ]),
        );
        // By name after the key: below, counted, hottest, t, through.
        let mut seen: Vec<(f64, i64, i64, i64, i64)> = rows
            .iter()
            .map(|r| match &r[..] {
                [
                    _,
                    Value::Int(below),
                    Value::Int(counted),
                    Value::Int(hottest),
                    Value::Real(t),
                    Value::Int(through),
                ] => (*t, *below, *through, *hottest, *counted),
                other => panic!("unexpected row {other:?}"),
            })
            .collect();
        seen.sort_by(|a, b| a.partial_cmp(b).expect("no NaN"));
        assert_eq!(
            seen,
            vec![
                (20.0, 0, 1, 5, 2),
                (21.5, 1, 4, 2, 7),
                (21.5, 1, 4, 2, 7),
                (21.5, 1, 4, 2, 7),
                (23.0, 4, 5, 1, 8),
            ]
        );
    }

    /// A `real` weight sums exactly and rounds once per run (ADR 0062):
    /// summing `1e16 + 1 + 1` left to right in `real` loses both ones,
    /// while the exact sum is representable.
    #[test]
    fn map_ranked_sums_real_weights_exactly() {
        let rows = eval_over(
            COUNTED,
            "view ranked { readings |> demote seq |> assume { complete } \
             |> map_bags |k, b| (.top = fold `>>` (|v| v) (map_ranked (|r| r.weight) \
                  (|_| |through| |_| through) (|r| r.temperature) b)) }",
            &counted(&[("s", 1.0, 0), ("s", 2.0, 1), ("s", 3.0, 1)])
                .into_iter()
                .map(|(name, mut rows)| {
                    rows[0][4] = Value::Real(1e16);
                    (name, rows)
                })
                .collect::<Vec<_>>(),
        );
        assert_eq!(rows[0][1], Value::Real(1e16 + 2.0));
    }

    /// `stats.quantile_w` is `stats.quantile` of the bag with each row
    /// repeated `repeats` times; at weight one it is `stats.quantile`.
    /// Sensor `w` is weighted and `x` is its expansion; the zero-weight
    /// reading of `w` (the coldest) never appears, even at the ends.
    #[test]
    fn stats_quantile_w_is_the_quantile_of_the_expanded_bag() {
        let data = counted(&[
            ("w", 20.0, 2),
            ("w", 18.0, 0),
            ("w", 23.0, 3),
            ("w", 19.0, 1),
            ("w", 21.5, 2),
            ("x", 20.0, 1),
            ("x", 20.0, 1),
            ("x", 23.0, 1),
            ("x", 23.0, 1),
            ("x", 23.0, 1),
            ("x", 19.0, 1),
            ("x", 21.5, 1),
            ("x", 21.5, 1),
        ]);
        for p in ["0.0", "0.1", "0.25", "0.5", "0.9", "1.0"] {
            let rows = eval_over(
                COUNTED,
                &format!(
                    "view q {{ readings |> demote seq |> assume {{ complete }} \
                     |> map_bags |k, b| ( \
                          .counted = stats.quantile_w ({p}) (|r| r.temperature) \
                                                     (|r| r.repeats) b !! missing, \
                          .plain = stats.quantile ({p}) b.temperature) }}"
                ),
                &data,
            );
            let [w, x] = &rows[..] else {
                panic!("two sensors: {rows:?}");
            };
            assert_eq!(w[1], x[1], "p = {p}");
            assert_eq!(x[1], x[2], "p = {p}");
        }
    }

    /// A computed `p` outside `[0, 1]` makes either quantile `invalid`, not
    /// the end it is nearer (ADR 0079 decision 7).  Here `p` is the number
    /// of rows less 1.5: 0.5 for two rows, -0.5 for one, and 1.5 for three.
    #[test]
    fn stats_quantile_of_a_p_outside_the_unit_interval_is_invalid() {
        let rows = eval_over(
            COUNTED,
            "view q { readings |> demote seq |> assume { complete } \
             |> map_bags |k, b| { \
                  let p = cast[real] #b - 1.5; \
                  ( .q = stats.quantile p b.temperature !! missing, \
                    .w = stats.quantile_w p (|r| r.temperature) (|r| r.repeats) b \
                           !! missing ) } }",
            &counted(&[
                ("one", 1.0, 1),
                ("three", 1.0, 1),
                ("three", 2.0, 1),
                ("three", 3.0, 1),
                ("two", 1.0, 1),
                ("two", 3.0, 1),
            ]),
        );
        let q: Vec<(&Value, &Value)> = rows.iter().map(|r| (&r[1], &r[2])).collect();
        assert_eq!(
            q,
            vec![
                (&Value::Missing, &Value::Missing),
                (&Value::Missing, &Value::Missing),
                (&Value::Real(2.0), &Value::Real(2.0)),
            ]
        );
    }

    /// A negative weight, or no observations at all, is `invalid`.
    #[test]
    fn stats_quantile_w_without_observations_is_invalid() {
        let rows = eval_over(
            COUNTED,
            "view q { readings |> demote seq |> assume { complete } \
             |> map_bags |k, b| (.q = stats.quantile_w 0.5 (|r| r.temperature) \
                                       (|r| r.repeats) b !! missing) }",
            &counted(&[
                ("negative", 1.0, -1),
                ("negative", 2.0, 3),
                ("none", 1.0, 0),
                ("none", 2.0, 0),
                ("some", 1.0, 0),
                ("some", 2.0, 4),
            ]),
        );
        let q: Vec<&Value> = rows.iter().map(|r| &r[1]).collect();
        assert_eq!(q, vec![&Value::Missing, &Value::Missing, &Value::Real(2.0)]);
    }

    /// The cost of `stats.quantile` by size, not by wall time: lambda
    /// applications plus key comparisons stay within `c n log2 n`, so
    /// doubling the bag does not quadruple the work.  The counting
    /// definition it replaced did a pass per value, about `5 n^2` here.
    /// `stats.median` is measured with it.
    #[test]
    fn stats_quantile_costs_n_log_n() {
        let work_at = |n: usize| -> u64 {
            let rows = (0..n)
                .map(|i| {
                    vec![
                        Value::Text("s".into()),
                        Value::Int(i as i64),
                        // Ties: about a third of the values repeat.
                        Value::Real(((i * 7919) % (2 * n / 3 + 1)) as f64 / 10.0),
                        Value::Int(1),
                        Value::Real(1.0),
                    ]
                })
                .collect();
            work::take();
            eval_over(
                COUNTED,
                "view q { readings |> demote seq |> assume { complete } \
                 |> map_bags |k, b| (.q = stats.quantile 0.75 b.temperature, \
                                     .m = stats.median b.temperature) }",
                &[("readings", rows)],
            );
            work::take()
        };
        let (small, large) = (work_at(2000), work_at(4000));
        // Five sorts (three order statistics and two middles), each about
        // `n log2 n` comparisons, plus a few linear passes.
        let bound = |n: usize| 12.0 * n as f64 * (n as f64).log2();
        assert!((large as f64) < bound(4000), "{large} at 4000");
        assert!(large < 3 * small, "{small} at 2000, {large} at 4000");
    }

    #[test]
    fn stats_that_do_not_exist_are_invalid() {
        // Without `demote`, a fiber holds one value: the sample statistics
        // are undefined, and the population ones are zero.  With it, group
        // `a`'s constant `y` leaves its correlation undefined.  Undefined is
        // `invalid` (ADR 0056 decision 8), discharged here to missing.
        let run = |prefix: &str, src: &str| {
            eval_over(
                SAMPLES,
                &format!(
                    "view s {{ samples {prefix} |> map_bags |k, b| (.v = try ({src}) !! missing) }}"
                ),
                &samples(),
            )
        };
        let demoted = "|> demote id |> assume { complete }";
        for (prefix, src, exists) in [
            ("", "stats.var_samp b.x", false),
            ("", "stats.std_samp b.x", false),
            ("", "stats.skew_samp b.x", false),
            ("", "stats.kurt_samp b.x", false),
            ("", "stats.var_pop b.x", true),
            ("", "stats.std_pop b.x", true),
            ("", "stats.median b.x", true),
            (demoted, "stats.corr (|r| r.x) (|r| r.y) b", false),
        ] {
            let rows = run(prefix, src);
            let first = rows.first().and_then(|row| row.last()).expect("a row");
            assert_eq!(matches!(first, Value::Real(_)), exists, "`{src}`: {rows:?}");
        }
    }

    // ADR 0075 decision 2: a module's body is inlined in the module's own
    // scope, so the program's bindings named like its helpers (`n`,
    // `count`, `mean`) and its parameter names capture nothing.
    #[test]
    fn a_module_body_is_inlined_in_its_own_scope() {
        let stores = format!(
            "{SAMPLES}\nlet n {{ 100.0 }}\nlet count {{ |xs| 0 }}\nlet mean {{ |xs| 0.0 }}"
        );
        let rows = eval_over(
            &stores,
            "view s { samples |> demote id |> assume { complete } \
             |> map_bags |n, xs| (.v = stats.var_pop xs.x) }",
            &samples(),
        );
        let got: Vec<&Value> = rows.iter().filter_map(|row| row.last()).collect();
        assert_eq!(got, [&Value::Real(4.0), &Value::Real(2.0)], "{rows:?}");
    }

    #[test]
    fn real_arithmetic_without_a_finite_result_is_invalid_or_unrepresentable() {
        use BinOp::*;
        let r = Value::Real;
        // Undefined on the data is `invalid` (ADR 0056 decision 6).
        for (op, a, b) in [
            (Div, r(1.0), r(0.0)),
            (Div, r(0.0), r(-0.0)),
            (Pow, r(-1.0), r(0.5)),
            (Pow, r(0.0), r(-1.0)),
            (Pow, r(0.0), Value::Int(-1)),
        ] {
            assert_eq!(
                arithmetic(op, a.clone(), b.clone()),
                Ok(Value::Invalid),
                "{a:?} {op:?} {b:?}"
            );
        }
        // Overflow is unrepresentable (ADR 0060 decision 1).
        for (op, a, b, needle) in [
            (Mul, r(1e200), r(1e200), "overflow in `*`"),
            (Pow, r(1e200), Value::Int(2), "overflow in `^`"),
            (Sub, r(-f64::MAX), r(f64::MAX), "overflow in `-`"),
        ] {
            let v = arithmetic(op, a.clone(), b.clone()).expect("evaluates");
            assert!(unrepresentable(&v).contains(needle), "{a:?} {op:?} {b:?}");
        }
        // Underflow rounds, as any real result does.
        assert_eq!(arithmetic(Mul, r(1e-200), r(1e-200)), Ok(r(0.0)));
    }

    // ADR 0060.  `n` is an `int`, so `n * n` overflows past about 3e9.

    const ENTRIES: &str = r#"
        import bag
        import series
        import math
        unit Entry { team: text  id: text }
        registry entries {
          unit { Entry }
          attr { n: int  seq: int }
        }
    "#;

    /// Rows of `entries`, `seq` counting from one in the order given.
    fn entries(rows: &[(&str, &str, i64)]) -> Vec<(&'static str, Vec<Row>)> {
        vec![(
            "entries",
            rows.iter()
                .zip(1..)
                .map(|((team, id, n), seq)| {
                    vec![
                        Value::Text((*team).into()),
                        Value::Text((*id).into()),
                        Value::Int(*n),
                        Value::Int(seq),
                    ]
                })
                .collect(),
        )]
    }

    #[test]
    fn an_unrepresentable_result_absorbs_until_try_makes_it_invalid() {
        let rows = eval_over(
            ENTRIES,
            r#"view v {
                 entries |> flat_map |_, r| (
                   .bare = r.n * r.n + 1,
                   .caught = try (r.n * r.n + 1) !! -1,
                   .tested = if try (r.n * r.n) is invalid then 1 else 0
                 )
               }"#,
            &entries(&[("a", "1", 3), ("a", "2", i64::MAX)]),
        );
        // Columns: team, id, bare, caught, tested.
        assert_eq!(
            rows[0][2..],
            [Value::Int(10), Value::Int(10), Value::Int(0)]
        );
        assert!(unrepresentable(&rows[1][2]).contains("overflow in `*`"));
        assert_eq!(rows[1][3..], [Value::Int(-1), Value::Int(1)]);
    }

    #[test]
    fn an_int_sum_overflows_only_when_its_true_sum_does() {
        // `MAX + 1 - 1` overflows midway in input order; the sum does not.
        let out = eval_over(
            ENTRIES,
            r#"view v {
                 entries |> demote id |> assume { complete } |> map_bags |_, b| (
                   .total = bag.sum b.n
                 )
               }"#,
            &entries(&[
                ("a", "1", i64::MAX),
                ("a", "2", 1),
                ("a", "3", -1),
                ("b", "4", i64::MAX),
                ("b", "5", 1),
            ]),
        );
        assert_eq!(out[0], vec![Value::Text("a".into()), Value::Int(i64::MAX)]);
        assert!(unrepresentable(&out[1][1]).contains("overflow in `+`"));
        // A running sum is unrepresentable exactly at the prefixes that are.
        let out = eval_over(
            ENTRIES,
            r#"view v {
                 entries |> demote id |> assume { complete } |> assume { arranged }
                         |> map_bags |_, b| (
                   .running = series.cumsum (|r| r.n) (|r| r.seq) b
                 )
               }"#,
            &entries(&[("a", "1", i64::MAX), ("a", "2", 1), ("a", "3", -1)]),
        );
        assert_eq!(out[0][1], Value::Int(i64::MAX));
        assert!(unrepresentable(&out[1][1]).contains("overflow"));
        assert_eq!(out[2][1], Value::Int(i64::MAX));
    }

    #[test]
    fn math_functions_evaluate_and_fail_as_typed() {
        // ADR 0061: undefined is invalid, too large is unrepresentable.
        let rows = eval_over(
            ENTRIES,
            r#"view v {
                 entries |> flat_map |_, r| (
                   .root = math.sqrt (cast[real] r.n) !! -1.0,
                   .q = math.div r.n 3,
                   .m = math.mod r.n 3,
                   .lg = math.ln (cast[real] r.n) !! 0.0,
                   .grown = math.exp (cast[real] r.n),
                   .mag = math.abs r.n,
                   .s = math.sign (cast[real] r.n)
                 )
               }"#,
            &entries(&[("a", "1", -7), ("a", "2", 9), ("a", "3", 1000)]),
        );
        let r = Value::Real;
        let i = Value::Int;
        // Columns: team, id, grown, lg, m, mag, q, root, s.
        assert_eq!(rows[0][3..], [r(0.0), i(2), i(7), i(-3), r(-1.0), r(-1.0)]);
        assert_eq!(
            rows[1][3..],
            [r(9f64.ln()), i(0), i(9), i(3), r(3.0), r(1.0)]
        );
        assert!(unrepresentable(&rows[2][2]).contains("`math.exp`"));
    }

    #[test]
    fn rounding_to_digits_breaks_ties_by_its_name() {
        let rows = eval_over(
            ENTRIES,
            r#"view v {
                 entries |> flat_map |_, r| (
                   .away = math.round 1 (cast[real] r.n / 4.0),
                   .even = math.round_even 1 (cast[real] r.n / 4.0),
                   .hundreds = math.round (-2) (cast[real] r.n)
                 )
               }"#,
            &entries(&[("a", "1", 1), ("a", "2", -1), ("a", "3", 1250)]),
        );
        let r = Value::Real;
        // Columns: team, id, away, even, hundreds.
        assert_eq!(rows[0][2..], [r(0.3), r(0.2), r(0.0)]);
        assert_eq!(rows[1][2..], [r(-0.3), r(-0.2), r(0.0)]);
        assert_eq!(rows[2][2..], [r(312.5), r(312.5), r(1300.0)]);
    }

    #[test]
    fn calendar_and_unicode_functions_evaluate_and_fail_as_typed() {
        // ADR 0061.  A zone the bundled database lacks is invalid, a date
        // past year 9999 unrepresentable.
        let src = r#"
            import calendar
            import unicode
            unit Visit { id: int }
            registry visits { unit { Visit } attr { on: date  at: instant  zone: text  note: text } }
        "#;
        let row = |id: i64, on: &str, at: &str, zone: &str, note: &str| {
            vec![
                Value::Int(id),
                Value::Date(on.into()),
                Value::Instant(at.into()),
                Value::Text(zone.into()),
                Value::Text(note.into()),
            ]
        };
        let rows = vec![(
            "visits",
            vec![
                // 02:30 UTC is still the previous evening in Sao Paulo.
                row(
                    1,
                    "2024-02-29",
                    "2024-03-01T02:30:00.000Z",
                    "America/Sao_Paulo",
                    " Straße\n",
                ),
                row(
                    2,
                    "9999-12-31",
                    "2024-03-01T02:30:00.000Z",
                    "Mars/Olympus",
                    "ok",
                ),
            ],
        )];
        let out = eval_over(
            src,
            r#"view v {
                 visits |> flat_map |_, r| (
                   .wd = calendar.weekday r.on,
                   .doy = calendar.day_of_year r.on,
                   .next = calendar.add_days 1 r.on,
                   .local = calendar.date_in r.zone r.at !! r.on,
                   .up = unicode.upper (unicode.trim r.note),
                   .bytes = unicode.byte_length r.note,
                   .has = unicode.contains "ß" r.note
                 )
               }"#,
            &rows,
        );
        let (d, i, t) = (
            |s: &str| Value::Date(s.into()),
            Value::Int,
            |s: &str| Value::Text(s.into()),
        );
        // Columns: id, bytes, doy, has, local, next, up, wd.
        assert_eq!(
            out[0][1..],
            [
                i(9),
                i(60),
                Value::Bool(true),
                d("2024-02-29"),
                d("2024-03-01"),
                t("STRASSE"),
                i(4)
            ]
        );
        // An unknown zone falls back through `!!`; one day past 9999-12-31
        // is unrepresentable.
        assert_eq!(out[1][4], d("9999-12-31"));
        assert!(unrepresentable(&out[1][5]).contains("`calendar.add_days`"));
    }

    #[test]
    fn wall_clocks_cross_to_moments_only_where_the_clock_reads_once() {
        // ADR 0073.  Berlin's clock skips 02:00-03:00 on 2026-03-29 and
        // shows 02:00-03:00 twice on 2026-10-25: both readings are invalid,
        // as is a zone the database lacks.  The days between two dates
        // count across a leap day.
        let src = r#"
            import calendar
            unit Shift { id: int }
            registry shifts { unit { Shift } attr { start: datetime  on: date  zone: text } }
        "#;
        let row = |id: i64, start: &str, on: &str, zone: &str| {
            vec![
                Value::Int(id),
                Value::DateTime(start.into()),
                Value::Date(on.into()),
                Value::Text(zone.into()),
            ]
        };
        let rows = vec![(
            "shifts",
            vec![
                row(1, "2024-03-01T10:07:31.250", "2024-02-28", "Europe/Berlin"),
                row(2, "2026-03-29T02:30:00.000", "2026-03-29", "Europe/Berlin"),
                row(3, "2026-10-25T02:30:00.000", "2026-10-25", "Europe/Berlin"),
                row(4, "2026-10-25T03:30:00.000", "2026-10-25", "Mars/Olympus"),
            ],
        )];
        let out = eval_over(
            src,
            r#"view v {
                 shifts |> flat_map |_, r| (
                   .h = calendar.hour r.start,
                   .s = calendar.second r.start,
                   .gap = calendar.days_between r.on (calendar.date_of r.start),
                   .at = calendar.instant_in r.zone r.start !! missing,
                   .back = calendar.datetime_in r.zone
                     (calendar.instant_in r.zone r.start !! missing) !! missing
                 )
               }"#,
            &rows,
        );
        let (dt, i, at) = (
            |s: &str| Value::DateTime(s.into()),
            Value::Int,
            |s: &str| Value::Instant(s.into()),
        );
        // Columns: id, at, back, gap, h, s.
        assert_eq!(
            out[0][1..],
            [
                at("2024-03-01T09:07:31.250Z"),
                dt("2024-03-01T10:07:31.250"),
                i(2),
                i(10),
                i(31)
            ]
        );
        // A skipped hour, a repeated hour, an unknown zone: no moment.
        for row in &out[1..] {
            assert_eq!(row[1..3], [Value::Missing, Value::Missing], "{row:?}");
        }
    }

    #[test]
    fn the_bundled_tzdata_is_the_documented_release() {
        // `calendar.date_in` reads this IANA release (`jiff-tzdb`, pinned
        // exactly).  A new release can move a civil date, so moving it is
        // a release note, and the documented version moves with it.
        assert_eq!(jiff_tzdb::VERSION, "2026f");
    }

    #[test]
    fn weekday_and_day_of_year_agree_with_the_day_count() {
        // The module defines both in Mensura; check them against the epoch
        // day count (1970-01-01 was a Thursday) over every year's first
        // three months and its end, for years spread over 1 to 9999.
        use mensura_syntax::temporal::{date_to_days, days_to_date};
        let src = r#"
            import calendar
            unit Day { id: int }
            registry days { unit { Day } attr { on: date } }
        "#;
        let mut dates = Vec::new();
        for year in (1..=9999)
            .step_by(97)
            .chain([1600, 1900, 2000, 2024, 2100, 9999])
        {
            let first = date_to_days(&format!("{year:04}-01-01")).unwrap();
            for offset in (0..75).chain(300..366) {
                if let Some(d) = days_to_date(first + offset) {
                    dates.push(d);
                }
            }
        }
        let rows: Vec<_> = dates
            .iter()
            .enumerate()
            .map(|(i, d)| vec![Value::Int(i as i64), Value::Date(d.clone())])
            .collect();
        let out = eval_over(
            src,
            r#"view v {
                 days |> flat_map |_, r| (
                   .doy = calendar.day_of_year r.on,
                   .wd = calendar.weekday r.on
                 )
               }"#,
            &[("days", rows)],
        );
        for row in out {
            let Value::Int(i) = row[0] else { panic!() };
            let date = &dates[i as usize];
            let days = date_to_days(date).unwrap();
            let jan1 = date_to_days(&format!("{}-01-01", &date[..4])).unwrap();
            assert_eq!(row[1], Value::Int(days - jan1 + 1), "day_of_year {date}");
            assert_eq!(
                row[2],
                Value::Int((days + 3).rem_euclid(7) + 1),
                "weekday {date}"
            );
        }
    }

    #[test]
    fn a_real_sum_is_exact_then_rounded_once() {
        // ADR 0062.  Added in key order, `1e100 + 1.0 - 1e100` is `0.0`.
        let src = r#"
            import bag
            import series
            unit Entry { team: text  seq: int }
            registry entries { unit { Entry } attr { x: real } }
        "#;
        let row = |seq: i64, x: f64| vec![Value::Text("a".into()), Value::Int(seq), Value::Real(x)];
        let rows = vec![("entries", vec![row(1, 1e100), row(2, 1.0), row(3, -1e100)])];
        let total = eval_over(
            src,
            r#"view v {
                 entries |> demote seq |> assume { complete }
                         |> map_bags |_, b| (.total = bag.sum b.x)
               }"#,
            &rows,
        );
        assert_eq!(total[0][1], Value::Real(1.0));
        let running = eval_over(
            src,
            r#"view v {
                 entries |> demote seq |> assume { complete }
                         |> map_bags |_, b| (.running = series.cumsum (|r| r.x) (|r| r.seq) b)
               }"#,
            &rows,
        );
        let col: Vec<_> = running.iter().map(|r| r[1].clone()).collect();
        assert_eq!(
            col,
            [Value::Real(1e100), Value::Real(1e100), Value::Real(1.0)]
        );
    }

    // ADR 0072: a block means its result with the bindings substituted.

    fn counted_rows(n: usize) -> Vec<(&'static str, Vec<Row>)> {
        let rows: Vec<(&str, f64, i64)> = (0..n).map(|i| ("s", i as f64, 1)).collect();
        counted(&rows)
    }

    // ADR 0082: `filter` keeps whole rows, `()` keeps only the key, and a
    // `map_bags` returning `()` gives each present key once.
    #[test]
    fn filter_keeps_rows_and_unit_keeps_keys() {
        let rows = counted(&[("a", 1.0, 1), ("a", 5.0, 2), ("b", 6.0, 1)]);
        let kept = eval_over(
            COUNTED,
            "view v { readings |> filter |_, r| r.temperature > 2.0 }",
            &rows,
        );
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|row| row.len() == 5));
        let keys = eval_over(COUNTED, "view v { readings |> flat_map |_, r| () }", &rows);
        assert_eq!(keys.len(), 3);
        assert!(keys.iter().all(|row| row.len() == 2));
        let sensors = eval_over(
            COUNTED,
            "view v { readings |> demote seq |> assume { complete } |> map_bags |_, b| () }",
            &rows,
        );
        assert_eq!(
            sensors,
            vec![vec![Value::Text("a".into())], vec![Value::Text("b".into())]]
        );
    }

    #[test]
    fn a_block_evaluates_as_its_substituted_form() {
        let rows = counted_rows(4);
        let with_block = eval_over(
            COUNTED,
            "view v { readings |> flat_map |_, r| { \
               let t = r.temperature * 2.0; let u = t + 1.0; \
               if u > 4.0 then (.a = t, .b = u) else (.a = 0.0, .b = 0.0) } }",
            &rows,
        );
        let substituted = eval_over(
            COUNTED,
            "view v { readings |> flat_map |_, r| \
               if r.temperature * 2.0 + 1.0 > 4.0 \
               then (.a = r.temperature * 2.0, .b = r.temperature * 2.0 + 1.0) \
               else (.a = 0.0, .b = 0.0) }",
            &rows,
        );
        assert_eq!(with_block, substituted);
        assert_eq!(with_block.len(), 4);
    }

    #[test]
    fn a_binding_is_evaluated_once_however_often_it_is_read() {
        let work_of = |view: &str| {
            work::take();
            eval_over(COUNTED, view, &counted_rows(100));
            work::take()
        };
        let once = work_of(
            "view v { readings |> demote seq |> assume { complete } \
             |> map_bags |_, b| { let m = stats.mean b.temperature; \
                                  (.a = m, .b = m + 1.0, .c = m * 2.0) } }",
        );
        let thrice = work_of(
            "view v { readings |> demote seq |> assume { complete } \
             |> map_bags |_, b| (.a = stats.mean b.temperature, \
                                 .b = stats.mean b.temperature + 1.0, \
                                 .c = stats.mean b.temperature * 2.0) }",
        );
        assert!(3 * once <= thrice + 3, "{once} once, {thrice} thrice");
    }

    #[test]
    fn a_binding_that_does_not_read_the_element_is_hoisted() {
        let work_at = |n: usize| {
            work::take();
            eval_over(
                COUNTED,
                "view v { readings |> demote seq |> assume { complete } \
                 |> map_bags |_, b| (.ss = fold `+` (|x| { \
                      let m = stats.mean b.temperature; (x - m) * (x - m) }) b.temperature) }",
                &counted_rows(n),
            );
            work::take()
        };
        let (small, large) = (work_at(500), work_at(1000));
        // Linear: doubling the bag about doubles the work.  Per element the
        // mean would make it quadratic.
        assert!(large < 3 * small, "{small} at 500, {large} at 1000");
    }
}
