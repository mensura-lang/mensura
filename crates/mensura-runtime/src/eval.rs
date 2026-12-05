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
//! is unaffected), and the establish stages (`assume`,
//! `completeness_check`) are identities: their facts are proven at compile
//! time and trusted at runtime (`ROADMAP.md` M2).

use std::collections::{BTreeMap, BTreeSet};

use mensura_syntax::{BinOp, Expr, ExprKind, Presence, RecordItem, Stmt, UnOp};
use mensura_types::record::{Elaborated, elaborate, spread_path};
use mensura_types::{ColumnRole, ColumnType, Lateness, ResolvedProgram, Schema, ViewPlan};

use crate::backend::{StorageBackend, StorageError, Watermarks};
use crate::temporal;
use crate::value::{OrderedEnum, Row, Value};

/// A processing-layer failure.
#[derive(Clone, Debug, PartialEq)]
pub struct EvalError {
    pub message: String,
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl std::error::Error for EvalError {}

fn err<T>(message: impl Into<String>) -> Result<T, EvalError> {
    Err(EvalError {
        message: message.into(),
    })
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
    /// schema's column order, as [`StorageBackend::scan`] returns them.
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

type Scope = BTreeMap<String, RtVal>;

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
        Value::String(s) | Value::Date(s) | Value::Instant(s) | Value::Enum(s) => {
            Ok(KeyVal::Text(s.clone()))
        }
        // A key is identified by equality, which is the text.
        Value::OrderedEnum(e) => Ok(KeyVal::Text(e.text().to_string())),
        Value::Real(_) => internal("a `real` value as a key"),
        Value::Missing => internal("a missing value as a key"),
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
    Ok(expect_table(table)?.canonical())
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

/// Apply a pipeline stage to its input.  The establish stages (`assume`,
/// `completeness_check`) are runtime identities: their facts are proven at
/// compile time and trusted here (`ROADMAP.md` M2).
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
            JoinKind::Inner,
        )?)),
        "unpivot" => Ok(TableVal::Table(eval_unpivot(expect_table(input)?, args)?)),
        "pivot" => Ok(TableVal::Table(eval_pivot(expect_table(input)?, args)?)),
        // `assume { confined }` follows a `split` and passes its pair
        // through (ADR 0048 decision 5); every other claim is about one
        // table.  Claims are compile-time facts, so the data is unchanged.
        "assume" if matches!(input, TableVal::Pair(..)) => Ok(input),
        // `require` demands compile-time facts (ADR 0050), so it too
        // passes the data through.
        "assume" | "require" | "completeness_check" => Ok(TableVal::Table(expect_table(input)?)),
        "demote" => Ok(TableVal::Table(eval_demote(expect_table(input)?, args)?)),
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

/// Decompose a curried application `f a b` into `(f, [a, b])`.  Mirrors the
/// checker's copy.
fn flatten_app(expr: &Expr) -> (&Expr, Vec<&Expr>) {
    let mut args = Vec::new();
    let mut cur = expr;
    while let ExprKind::App(func, arg) = &cur.kind {
        args.push(arg.as_ref());
        cur = func;
    }
    args.reverse();
    (cur, args)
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

// ---------------------------------------------------------------------------
// map

/// `flat_map |k, r| collection` (ADR 0015): evaluate the body once per input row;
/// each yielded value row becomes one output row under the same key, and
/// `( )` yields none.
fn eval_flat_map(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let (params, body) = lambda_parts(args, 2)?;
    let Some(schema) = flat_map_row_schema(&input, params[0], params[1], body)? else {
        return internal("a `flat_map` body that always drops (the checker rejects this)");
    };
    let mut rows = Vec::new();
    for row in &input.rows {
        let scope = row_scope(&input, params[0], params[1], row);
        for named in eval_rows(&scope, body)? {
            if named.len() != schema.len()
                || named.iter().zip(&schema).any(|((n, _), c)| *n != c.name)
            {
                return internal("`flat_map` rows with differing schemas");
            }
            let mut out: Row = row[..input.key_len()].to_vec();
            out.extend(named.into_iter().map(|(_, v)| v));
            rows.push(out);
        }
    }
    Ok(SourceTable {
        key: input.key,
        attrs: schema,
        rows,
        // The body computes a fresh row, so a window's point is gone and
        // the grid with it; the checker resets the same facts here.
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// The output columns of a `flat_map` body, derived statically so they are known
/// even when the input holds no rows.  Mirrors the checker's
/// `row_collection` on names; domains are carried where a field copies a
/// column, and dropped (`None`) where it computes.
fn flat_map_row_schema(
    input: &SourceTable,
    kname: &str,
    rname: &str,
    body: &Expr,
) -> Result<Option<Vec<Col>>, EvalError> {
    match &body.kind {
        ExprKind::Tuple(items) => {
            let mut schema: Option<Vec<Col>> = None;
            for item in items {
                let s = flat_map_single_row(input, kname, rname, item)?;
                schema = Some(match schema {
                    None => s,
                    Some(prev) => unify_cols(prev, s)?,
                });
            }
            Ok(schema)
        }
        ExprKind::If { then, els, .. } => {
            let a = flat_map_row_schema(input, kname, rname, then)?;
            let b = flat_map_row_schema(input, kname, rname, els)?;
            Ok(match (a, b) {
                (Some(a), Some(b)) => Some(unify_cols(a, b)?),
                (a, b) => a.or(b),
            })
        }
        _ => Ok(Some(flat_map_single_row(input, kname, rname, body)?)),
    }
}

fn flat_map_single_row(
    input: &SourceTable,
    kname: &str,
    rname: &str,
    expr: &Expr,
) -> Result<Vec<Col>, EvalError> {
    match &expr.kind {
        ExprKind::Record(items) => {
            let roots = [(kname, &input.key[..]), (rname, &input.attrs[..])];
            Ok(static_record(items, &roots)?
                .into_iter()
                .flat_map(|f| match f {
                    Elaborated::Field(f) => vec![col(
                        f.name.name.clone(),
                        static_domain(input, kname, rname, &f.value),
                    )],
                    Elaborated::Spread { value, .. } => value,
                })
                .collect())
        }
        // A whole-row body: the checker reads the row record's fields off a
        // sorted map, so the output columns are alphabetical.
        ExprKind::Name(n) if n == rname => Ok(sorted_cols(&input.attrs)),
        ExprKind::Name(n) if n == kname => Ok(sorted_cols(&input.key)),
        ExprKind::If { then, els, .. } => {
            let a = flat_map_single_row(input, kname, rname, then)?;
            let b = flat_map_single_row(input, kname, rname, els)?;
            unify_cols(a, b)
        }
        _ => internal("a `flat_map` row form the checker should have rejected"),
    }
}

/// Elaborate a record body without a row (ADR 0043), for the output
/// columns of a stage that may see no input.  A spread operand is a path
/// into one of the `roots` (the lambda parameters and the columns they
/// bind), so its fields are the matching columns, grouped by top-level
/// field in map order: the same order the checker reads off the record
/// type, and the one [`eval_record`] meets at run time.
fn static_record<'a>(
    items: &'a [RecordItem],
    roots: &[(&str, &[Col])],
) -> Result<Vec<Elaborated<'a, Vec<Col>>>, EvalError> {
    let mut spreads = Vec::new();
    for item in items {
        let RecordItem::Spread { value, .. } = item else {
            continue;
        };
        let Some((root, steps)) = spread_path(value) else {
            return internal("a spread of a non-path (the checker rejects this)");
        };
        let Some((_, cols)) = roots.iter().find(|(n, _)| *n == root && *n != "_") else {
            return internal(format!("a spread of an unbound name `{root}`"));
        };
        let prefix: String = steps.iter().map(|s| format!("{s}.")).collect();
        let mut groups: BTreeMap<String, Vec<Col>> = BTreeMap::new();
        for c in cols.iter() {
            if let Some(rel) = c.name.strip_prefix(&prefix) {
                let top = rel.split('.').next().unwrap_or(rel);
                groups
                    .entry(top.to_string())
                    .or_default()
                    .push(col(rel, c.ty.clone()));
            }
        }
        for g in groups.values_mut() {
            g.sort_by(|a, b| a.name.cmp(&b.name));
        }
        spreads.push(groups.into_iter().collect());
    }
    match elaborate(items, spreads) {
        Ok(fields) => Ok(fields),
        Err(_) => internal("a record field collision (the checker rejects this)"),
    }
}

/// Evaluate a record body to its named leaves in output order (ADR 0043):
/// each spread operand is evaluated to its record, the fields are
/// elaborated, and a unit-reference group forwarded by a spread flattens
/// back to its dotted columns.  A leaf is a single value in a row body and
/// a value or a bag in a `map_bags` body.
fn eval_record(scope: &Scope, items: &[RecordItem]) -> Result<Vec<(String, RtVal)>, EvalError> {
    let mut spreads = Vec::new();
    for item in items {
        if let RecordItem::Spread { value, .. } = item {
            match eval_scalar(scope, value)? {
                RtVal::Rec(fields) => spreads.push(fields.into_iter().collect()),
                _ => return internal("a spread of a non-record (the checker rejects this)"),
            }
        }
    }
    let fields = match elaborate(items, spreads) {
        Ok(fields) => fields,
        Err(_) => return internal("a record field collision (the checker rejects this)"),
    };
    let mut out = Vec::new();
    for field in fields {
        match field {
            Elaborated::Field(f) => out.push((f.name.name.clone(), eval_scalar(scope, &f.value)?)),
            Elaborated::Spread { name, value } => flatten_leaves(name, value, &mut out),
        }
    }
    Ok(out)
}

/// Flatten a nested record into its dotted leaves, in map order.
fn flatten_leaves(name: String, v: RtVal, out: &mut Vec<(String, RtVal)>) {
    match v {
        RtVal::Rec(sub) => {
            for (field, v) in sub {
                flatten_leaves(format!("{name}.{field}"), v, out);
            }
        }
        leaf => out.push((name, leaf)),
    }
}

fn sorted_cols(cols: &[Col]) -> Vec<Col> {
    let mut out: Vec<Col> = cols.to_vec();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Unify two column lists: the names must agree, in any order (the checker
/// enforced it, ADR 0043 decision 4); the result is in `a`'s order, and a
/// domain survives only where both sides agree on it.
fn unify_cols(a: Vec<Col>, b: Vec<Col>) -> Result<Vec<Col>, EvalError> {
    if a.len() != b.len() {
        return internal("tables or rows with differing schemas");
    }
    let mut out = Vec::with_capacity(a.len());
    for x in a {
        let Some(y) = b.iter().find(|y| y.name == x.name) else {
            return internal("tables or rows with differing schemas");
        };
        let ty = if x.ty == y.ty { x.ty } else { None };
        out.push(Col { name: x.name, ty });
    }
    Ok(out)
}

/// The statically known domain of a scalar expression: a copied column keeps
/// its domain, a literal has its own, and anything computed is `None` (only
/// a later `pivot` would care).
fn static_domain(input: &SourceTable, kname: &str, rname: &str, expr: &Expr) -> Option<ColumnType> {
    match &expr.kind {
        ExprKind::Int(_) => Some(ColumnType::Int),
        ExprKind::Float(_) => Some(ColumnType::Real),
        ExprKind::Str(_) => Some(ColumnType::String),
        ExprKind::Bool(_) => Some(ColumnType::Bool),
        ExprKind::Member(base, field) => match &base.kind {
            ExprKind::Name(n) if n == rname => input
                .attrs
                .iter()
                .find(|c| c.name == field.name)
                .and_then(|c| c.ty.clone()),
            ExprKind::Name(n) if n == kname => input
                .key
                .iter()
                .find(|c| c.name == field.name)
                .and_then(|c| c.ty.clone()),
            _ => None,
        },
        ExprKind::If { then, els, .. } => {
            let a = static_domain(input, kname, rname, then);
            let b = static_domain(input, kname, rname, els);
            if a == b { a } else { None }
        }
        _ => None,
    }
}

/// Evaluate a `flat_map` body as a collection of value rows (ADR 0015): `( )` is
/// empty, `(a, b)` expands, an `if` filters or branches, and any other body
/// is a single row.
fn eval_rows(scope: &Scope, body: &Expr) -> Result<Vec<NamedRow>, EvalError> {
    match &body.kind {
        ExprKind::Tuple(items) => {
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                rows.push(eval_row(scope, item)?);
            }
            Ok(rows)
        }
        ExprKind::If { cond, then, els } => {
            if eval_bool(scope, cond)? {
                eval_rows(scope, then)
            } else {
                eval_rows(scope, els)
            }
        }
        _ => Ok(vec![eval_row(scope, body)?]),
    }
}

/// Evaluate one value row: a record literal or a record value (for example
/// the row parameter `r`), in canonical order either way (ADR 0043
/// decision 4).
fn eval_row(scope: &Scope, expr: &Expr) -> Result<NamedRow, EvalError> {
    match &expr.kind {
        ExprKind::Record(items) => {
            let mut row = Vec::new();
            for (name, v) in eval_record(scope, items)? {
                match v {
                    RtVal::V(v) => row.push((name, v)),
                    _ => return internal("a `flat_map` row field is not a single value"),
                }
            }
            Ok(row)
        }
        _ => match eval_scalar(scope, expr)? {
            RtVal::Rec(fields) => {
                // A unit-reference group forwarded whole flattens back to
                // its dotted columns (ADR 0032).
                let mut row = Vec::new();
                flatten_rec("", fields, &mut row)?;
                Ok(row)
            }
            _ => internal("a `flat_map` body row is not a record"),
        },
    }
}

// ---------------------------------------------------------------------------
// map_bags

/// `map_bags |k, b| record` (section 6.2): group rows by key and transform
/// each group.  All single-valued fields: one aggregate row per key.  All
/// bag-valued fields: one window row per input row of the group.
fn eval_map_bags(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let (params, body) = lambda_parts(args, 2)?;
    let ExprKind::Record(items) = &body.kind else {
        return internal("`map_bags` body is not a record");
    };
    let roots = [(params[0], &input.key[..]), (params[1], &input.attrs[..])];
    let fields = static_record(items, &roots)?;
    let mut attrs: Vec<Col> = Vec::new();
    let mut reductions: BTreeMap<String, String> = BTreeMap::new();
    for field in fields {
        match field {
            Elaborated::Field(f) => {
                if let Some(op) = field_combiner(&f.value) {
                    reductions.insert(f.name.name.clone(), op);
                }
                attrs.push(col(
                    f.name.name.clone(),
                    bag_static_domain(&input, params[1], &f.value),
                ));
            }
            // A spread of the fiber copies its columns, domains and all.
            Elaborated::Spread { value, .. } => attrs.extend(value),
        }
    }

    // Group row positions by key, ordered by key value.
    let nkeys = input.key_len();
    let mut groups: BTreeMap<Vec<KeyVal>, Vec<usize>> = BTreeMap::new();
    for (i, row) in input.rows.iter().enumerate() {
        let key: Vec<KeyVal> = row[..nkeys].iter().map(key_of).collect::<Result<_, _>>()?;
        groups.entry(key).or_default().push(i);
    }

    let mut rows = Vec::new();
    for members in groups.values() {
        let key = input.rows[members[0]][..nkeys].to_vec();
        let mut scope = Scope::new();
        if params[0] != "_" {
            scope.insert(params[0].to_string(), record(&input.key, &key));
        }
        if params[1] != "_" {
            // `b` *types* as the fiber, a bag of rows (ADR 0031, Decision 1),
            // but the executor is free to keep the group columnar: the rows
            // type is a type-level notion, and the only thing the surface can
            // do with `b` is project (`b.x`) or count (`#b`), both of which a
            // column-major group answers directly.  Building the bags here
            // materializes exactly those projections, so the two
            // representations are observationally identical.  A row-major
            // representation becomes necessary only when a *row-mapper* fold
            // lands, since its lambda sees one whole row at a time.
            let mut bags: BTreeMap<String, RtVal> = BTreeMap::new();
            for (a, c) in input.attrs.iter().enumerate() {
                let column: Vec<Value> = members
                    .iter()
                    .map(|&i| input.rows[i][nkeys + a].clone())
                    .collect();
                // A unit-reference group nests here too (ADR 0032), so
                // `b.course.name` stays a projection.
                nest_insert(&mut bags, &c.name, RtVal::Bag(column));
            }
            scope.insert(params[1].to_string(), RtVal::Rec(bags));
        }

        let mut aggregates: Vec<Value> = Vec::new();
        let mut windows: Vec<Vec<Value>> = Vec::new();
        for (_, v) in eval_record(&scope, items)? {
            match v {
                RtVal::V(v) => aggregates.push(v),
                RtVal::Bag(vs) => windows.push(vs),
                RtVal::Rec(_) => return internal("a `map_bags` field yielded a row"),
            }
        }
        match (aggregates.is_empty(), windows.is_empty()) {
            // All aggregates: one row per key.
            (false, true) => {
                let mut out = key;
                out.extend(aggregates);
                rows.push(out);
            }
            // All windows: one row per group member, zipped element-wise.
            (true, false) => {
                if windows.iter().any(|w| w.len() != members.len()) {
                    return internal("a window bag lost its group's length");
                }
                for i in 0..members.len() {
                    let mut out = key.clone();
                    out.extend(windows.iter().map(|w| w[i].clone()));
                    rows.push(out);
                }
            }
            _ => return internal("a mixed `map_bags` record (the checker rejects this)"),
        }
    }
    // The grid facts cross the reduction, because `dense` runs after it by
    // construction (ADR 0038 decision 1): it reads the stride to enumerate
    // the grid, the origin to reach the intake contract and the watermarks,
    // and the combiner each column reduced at to fill from its identity.
    // The checker's qualifier row carries the same facts across the same
    // stage, and `closed` refuses downstream of here on its own grounds:
    // the point column the grid is over is gone.
    Ok(SourceTable {
        key: input.key,
        attrs,
        rows,
        origin: input.origin,
        windows: input.windows,
        reductions,
    })
}

/// The combiner an aggregate field reduces at, when the field is a **single**
/// fold (ADR 0038 decision 2): the runtime twin of the checker's
/// `field_reduction`, and the same three spellings.
///
/// By the time this runs the bundled bindings have beta-reduced to a `fold`
/// spine (ADR 0031 Decision 8), so `bag.sum b.x` arrives as the primitive and
/// needs no case of its own.  Cardinality is a fold at `+` over ones
/// (Decision 9), which is what makes a filled row's count an honest zero.
fn field_combiner(expr: &Expr) -> Option<String> {
    if let ExprKind::Unary(UnOp::Card, _) = &expr.kind {
        return Some("+".to_string());
    }
    let (head, args) = flatten_app(expr);
    match (&head.kind, &args[..]) {
        (ExprKind::Name(name), [combiner, _, _]) if name == "fold" => match &combiner.kind {
            ExprKind::Combiner(raw) => Some(raw.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// The statically known domain of a `map_bags` field, used to name the output
/// column when no row is available to infer it from.  A window copies its
/// column; `#` is always an `int`; a `cast` is always its target.
///
/// The six aggregates used to have entries here.  They are `bag` module
/// bindings now (ADR 0031, Decision 8), so by the time this runs they have
/// already beta-reduced to a `fold` spine, whose domain depends on the
/// mapper and is left to the data.
fn bag_static_domain(input: &SourceTable, bname: &str, expr: &Expr) -> Option<ColumnType> {
    let member_domain = |e: &Expr| match &e.kind {
        ExprKind::Member(base, field) => match &base.kind {
            ExprKind::Name(n) if n == bname => input
                .attrs
                .iter()
                .find(|c| c.name == field.name)
                .and_then(|c| c.ty.clone()),
            _ => None,
        },
        _ => None,
    };
    let applied = |head: &Expr| match cast_spec(head)?.target {
        CastTarget::Real => Some(ColumnType::Real),
        CastTarget::Int => Some(ColumnType::Int),
    };
    match &expr.kind {
        ExprKind::Member(..) => member_domain(expr),
        // `#` counts, so its column is an `int` whatever it counts.
        ExprKind::Unary(UnOp::Card, _) => Some(ColumnType::Int),
        ExprKind::App(..) => {
            let (head, args) = flatten_app(expr);
            match args[..] {
                [_] => applied(head),
                // A fold through the identity mapper keeps its bag's domain,
                // which is what gives `bag.sum b.x` a column type even over a
                // source with no rows.  `dense` reads it there to fill from
                // the combiner's identity (ADR 0038 decision 2).  A mapper
                // that computes is left to the data, as before: the runtime
                // cannot type an arbitrary expression.
                [_, mapper, bag] if matches!(&head.kind, ExprKind::Name(n) if n == "fold") => {
                    match &mapper.kind {
                        ExprKind::Lambda { params, body, .. }
                            if params.len() == 1
                                && matches!(&body.kind,
                                    ExprKind::Name(v) if *v == params[0].name) =>
                        {
                            member_domain(bag)
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        ExprKind::Binary(BinOp::Pipe, _, rhs) => applied(rhs),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// promote

/// `promote cols` (section 6.3): promote the named attribute columns into
/// the key, in argument order.
fn eval_promote(mut table: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    for arg in args {
        let ExprKind::Name(name) = &arg.kind else {
            return internal("`promote` expects column names");
        };
        let Some(pos) = table.attr_position(name) else {
            return internal(format!("`promote` on unknown column `{name}`"));
        };
        let nkeys = table.key_len();
        let column = table.attrs.remove(pos);
        table.key.push(column);
        for row in &mut table.rows {
            let v = row.remove(nkeys + pos);
            row.insert(nkeys, v);
        }
    }
    Ok(table)
}

/// `demote cols` (section 6.3): drop the named key columns into the
/// attribute part.  Dropped columns keep their relative key order and
/// re-enter at the end of the attribute list, mirroring the checker's
/// `op_demote` (ADR 0024 section 3).  Its obligations (completeness
/// propagation, the lineage drop that makes it Tier B) are compile-time
/// facts; only the rekeying happens here.
fn eval_demote(mut table: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let mut names = Vec::new();
    for arg in args {
        let ExprKind::Name(name) = &arg.kind else {
            return internal("`demote` expects column names");
        };
        names.push(name.as_str());
    }
    let dropped: Vec<usize> = table
        .key
        .iter()
        .enumerate()
        .filter(|(_, c)| names.contains(&c.name.as_str()))
        .map(|(i, _)| i)
        .collect();
    if dropped.len() != names.len() {
        return internal("`demote` on a column outside the key");
    }
    // Walk the dropped positions right to left so earlier removals do not
    // shift later ones; each column and value still lands in key order
    // because insertion happens at the front of the already-demoted block.
    for (offset, &pos) in dropped.iter().rev().enumerate() {
        let column = table.key.remove(pos);
        table.attrs.insert(table.attrs.len() - offset, column);
        for row in &mut table.rows {
            let v = row.remove(pos);
            row.insert(row.len() - offset, v);
        }
    }
    Ok(table)
}

// ---------------------------------------------------------------------------
// window
//
// `window w p size stride` (ADR 0037 decision 1): replicate each row into
// every window that contains its point, adding the window's start as a
// fresh key column.  Specified as a replicating `flat_map` followed by
// `promote w`, but evaluated natively, because `eval_flat_map` fixes the
// key and this operation extends it.

/// The window starts containing `point`, in the point's storage grain: the
/// multiples of `stride` in the half-open interval `(point - size, point]`.
///
/// The grid is anchored at the domain's zero (the epoch for an `instant`,
/// ADR 0036 decision 5), so placement is deterministic with no declaration
/// and no data dependence.  Arithmetic is `div_euclid`, not `/`: a
/// pre-epoch point is negative, and truncation toward zero would shift its
/// grid by a whole stride.  This mirrors `Mensura.Units.Instant.windowStarts`
/// in `formal/Mensura/Window/Defs.lean`, whose `mem_windowStarts` proves the
/// interval test `w <= p < w + size`.
fn window_starts(point: i64, size: i64, stride: i64) -> Vec<i64> {
    let last = point.div_euclid(stride);
    let first = (point - size).div_euclid(stride) + 1;
    (first..=last).map(|n| n * stride).collect()
}

fn eval_window(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [w_arg, p_arg, size_arg, stride_arg] = args else {
        return internal("`window` expects a window column, a point, a size, and a stride");
    };
    let (ExprKind::Name(w), ExprKind::Name(p)) = (&w_arg.kind, &p_arg.kind) else {
        return internal("`window` expects column names");
    };

    // The point may be a key column or an attribute: ADR 0037 decision 2
    // leaves it where it was.
    let nkeys = input.key.len();
    let (point_at, point_ty) = match input.key.iter().position(|c| &c.name == p) {
        Some(i) => (i, input.key[i].ty.clone()),
        None => match input.attrs.iter().position(|c| &c.name == p) {
            Some(i) => (nkeys + i, input.attrs[i].ty.clone()),
            None => return internal("`window` on a column the checker did not find"),
        },
    };

    // The extents are const expressions the checker has already validated;
    // lowering substituted their const names, so they evaluate in an empty
    // scope.  Both sides convert through `whole_milliseconds`, the one
    // exact-or-error predicate (ADR 0036 decision 6).
    let extent = |arg: &Expr, what: &str| -> Result<i64, EvalError> {
        match eval_scalar(&Scope::new(), arg)? {
            RtVal::V(Value::Real(seconds)) => {
                temporal::whole_milliseconds(seconds).map_err(|message| EvalError { message })
            }
            RtVal::V(Value::Int(n)) => Ok(n),
            _ => internal(format!("`window`'s {what} is not a const extent")),
        }
    };
    let size = extent(size_arg, "size")?;
    let stride = extent(stride_arg, "stride")?;
    if stride <= 0 || size <= 0 {
        return internal("`window` extents must be positive");
    }

    // The point in its storage grain, and the inverse for the emitted key.
    let to_grain = |v: &Value| -> Result<i64, EvalError> {
        match v {
            Value::Instant(s) => {
                temporal::instant_to_ms(s).map_err(|message| EvalError { message })
            }
            Value::Int(n) => Ok(*n),
            _ => internal("`window` on a value that is not a point"),
        }
    };
    let from_grain = |g: i64| -> Result<Value, EvalError> {
        match point_ty {
            Some(ColumnType::Instant) => temporal::ms_to_instant(g)
                .map(Value::Instant)
                .map_err(|message| EvalError { message }),
            _ => Ok(Value::Int(g)),
        }
    };

    let mut rows = Vec::new();
    for row in &input.rows {
        let point = to_grain(&row[point_at])?;
        for start in window_starts(point, size, stride) {
            // The key grows by one column, so the window start is spliced
            // in at the end of the key block and the attributes follow.
            let mut out: Row = row[..nkeys].to_vec();
            out.push(from_grain(start)?);
            out.extend_from_slice(&row[nkeys..]);
            rows.push(out);
        }
    }
    let mut key = input.key;
    key.push(col(w.clone(), point_ty));
    let mut windows = input.windows;
    windows.insert(
        w.clone(),
        WindowInfo {
            point: p.clone(),
            size,
            stride,
        },
    );
    Ok(SourceTable {
        key,
        attrs: input.attrs,
        rows,
        origin: input.origin,
        windows,
        reductions: input.reductions,
    })
}

// ---------------------------------------------------------------------------
// last

/// `last p` (ADR 0037 decision 7): keep, per fiber, the row with the
/// maximal point `p`.
///
/// A reduction rather than a window, so it is fiber-to-row: one output row
/// per present key.  The argmax is `getLast` of the arrangement the scans
/// use, taken here in one pass, since the intermediate positions a scan
/// scatters back to their rows are not wanted.
///
/// Ties resolve to the earlier row, matching the `>>` combiner, which takes
/// the later operand only on a strict comparison.  The checker has already
/// demanded tie-freedom, so a tie means the program claimed
/// `assume { arranged }` over data that had one, and the rule is the same
/// one the rest of the ordered vocabulary follows.
///
/// A `desc`-marked point (`last (desc p)`) takes the argmin instead: one
/// comparison flip, which is the same operation over the dual order, and the
/// tie rule is that same rule there (still the earlier row, `<<` where the
/// ascending form is `>>`).  The direction is read off the syntax for the
/// reason `key_is_descending` gives: an order marker must never reach a
/// runtime value, let alone storage.
fn eval_last(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [p_arg] = args else {
        return internal("`last` expects one point column");
    };
    let (inner, descending) = match &p_arg.kind {
        ExprKind::App(head, inner) if matches!(&head.kind, ExprKind::Name(n) if n == "desc") => {
            (inner.as_ref(), true)
        }
        _ => (*p_arg, false),
    };
    let ExprKind::Name(p) = &inner.kind else {
        return internal("`last` expects a column name");
    };
    let Some(at) = input.attr_position(p.as_str()) else {
        return internal("`last` on a column the checker did not find");
    };

    let nkeys = input.key_len();
    // The strict comparison that displaces the held row: the maximal point
    // ascending, the minimal one under `desc`.
    let wanted = if descending {
        std::cmp::Ordering::Less
    } else {
        std::cmp::Ordering::Greater
    };
    // Group by key, keeping the argmax of each fiber.  `BTreeMap` orders
    // the output by key, which is what every other reducing stage produces.
    let mut best: BTreeMap<Vec<KeyVal>, usize> = BTreeMap::new();
    for (i, row) in input.rows.iter().enumerate() {
        let key: Vec<KeyVal> = row[..nkeys].iter().map(key_of).collect::<Result<_, _>>()?;
        match best.get(&key) {
            Some(&held) => {
                if compare(&row[nkeys + at], &input.rows[held][nkeys + at])? == wanted {
                    best.insert(key, i);
                }
            }
            None => {
                best.insert(key, i);
            }
        }
    }
    let rows = best.values().map(|&i| input.rows[i].clone()).collect();
    Ok(SourceTable {
        key: input.key,
        attrs: input.attrs,
        rows,
        // A reduction, so neither the source's contract nor a window grid
        // describes the result any more.
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// closed

/// The intake contracts and their watermarks, read once before evaluation
/// and keyed by store (ADR 0037 decision 4, ADR 0041).
///
/// Reading them once per run is what makes a batch run deterministic and
/// pure: two runs over the same database agree, and wall-clock time never
/// enters the semantics.
pub type Contracts = BTreeMap<String, Vec<(Lateness, Watermarks)>>;

/// `closed` (ADR 0037 decision 4): drop every window that can still receive
/// a row, and keep the rest.
///
/// The predicate is `w + size + lateness <= effective`, per row, against the
/// watermark of *that row's grain* (ADR 0041 decision 2): a slow producer is
/// measured against itself.  A row whose grain has no watermark at all
/// (nothing accepted, no floor) is dropped, because nothing licenses calling
/// any of its windows closed.
///
/// This runs before any grouping, since `demote` is a column-role move and
/// the fibers are not formed until `map_bags`; the stage is therefore a
/// cheap per-row filter rather than a regrouping.
fn eval_closed(mut table: SourceTable, contracts: &Contracts) -> Result<SourceTable, EvalError> {
    let nkeys = table.key.len();
    let Some((at, window, point, size)) = table.key.iter().enumerate().find_map(|(i, c)| {
        table
            .windows
            .get(&c.name)
            .map(|info| (i, c.name.clone(), info.point.clone(), info.size))
    }) else {
        return internal("`closed` without a window column the checker required");
    };
    let Some(origin) = table.origin.clone() else {
        return internal("`closed` on a table with no source the checker required");
    };
    let Some((contract, watermarks)) = contracts
        .get(&origin)
        .and_then(|cs| cs.iter().find(|(c, _)| c.column == point))
    else {
        return internal("`closed` without the intake contract the checker required");
    };

    // The grain columns sit in the key, which is what the checker demands so
    // that each row can name the producer it came from.
    let grain_at: Vec<usize> = contract
        .grain
        .iter()
        .filter_map(|g| table.key.iter().position(|c| &c.name == g))
        .collect();
    if grain_at.len() != contract.grain.len() {
        return internal("`closed` without the watermark grain the checker required");
    }

    let mut kept = Vec::new();
    for row in table.rows {
        let start = match &row[at] {
            Value::Instant(s) => {
                temporal::instant_to_ms(s).map_err(|message| EvalError { message })?
            }
            Value::Int(n) => *n,
            _ => return internal("a window column holding something that is not a point"),
        };
        let grain: Vec<String> = grain_at.iter().map(|&i| row[i].grain_key()).collect();
        let Some(effective) = watermarks.effective(&grain) else {
            continue;
        };
        // The window is final once nothing it could hold may still arrive.
        // An open window is not an error: it is a window whose answer does
        // not exist yet, and its absence is the honest representation.
        if start + size + contract.bound <= effective {
            kept.push(row);
        }
    }
    table.rows = kept;
    let _ = (window, nkeys);
    Ok(table)
}

// ---------------------------------------------------------------------------
// dense

/// The first grid slot at or above a bound: the entity's **first full
/// window** (ADR 0038 decision 3).
///
/// The slot that merely *contains* the bound is excluded deliberately, since
/// part of it precedes the entity's history, and a zero filled into it would
/// read as silence where the truth is that the entity did not yet exist.
/// Euclidean division, so a pre-epoch bound aligns the same way.
fn first_full_slot(bound: i64, stride: i64) -> i64 {
    let q = bound.div_euclid(stride);
    if q * stride == bound {
        bound
    } else {
        (q + 1) * stride
    }
}

/// The last closed slot: the largest grid multiple satisfying the same
/// predicate `closed` filters on, `slot + size + lateness <= effective`.
fn last_closed_slot(effective: i64, size: i64, lateness: i64, stride: i64) -> i64 {
    (effective - size - lateness).div_euclid(stride) * stride
}

/// A stand-in value of a column's domain, for reading an identity off a
/// combiner when no row of that column exists to sample.
///
/// [`identity_of`] asks a value rather than a type, because a dimensioned
/// real is just a real at runtime; over an empty source there is no value to
/// ask, and this is where the column's declared domain steps in.
fn zero_of_domain(ty: &ColumnType) -> Option<Value> {
    match ty {
        ColumnType::Int => Some(Value::Int(0)),
        ColumnType::Real | ColumnType::Quantity(_) => Some(Value::Real(0.0)),
        ColumnType::Bool => Some(Value::Bool(false)),
        _ => None,
    }
}

/// `dense w population bound` (ADR 0038): complete the window grid after the
/// reduction, one row per population entity per closed slot.
///
/// Three inputs and one anti-join.  The grid's step comes from the window
/// fact, its upper bound from the same watermark `closed` read (so the two
/// stages agree by construction rather than by coincidence), and its lower
/// bound per entity from the named column on the named population.  Slots
/// the reduction already produced a row for are left alone; the rest are
/// filled, from the combiner's identity where the column has one and with
/// absence where it does not.
fn eval_dense(
    env: &BTreeMap<String, TableVal>,
    contracts: &Contracts,
    mut table: SourceTable,
    args: &[&Expr],
) -> Result<SourceTable, EvalError> {
    let [w_arg, pop_arg, bound_arg] = args else {
        return internal("`dense` expects a window column, a population, and a bound");
    };
    let (ExprKind::Name(w), ExprKind::Name(pop_name), ExprKind::Name(bound)) =
        (&w_arg.kind, &pop_arg.kind, &bound_arg.kind)
    else {
        return internal("`dense` expects column and source names");
    };

    let Some(at) = table.key.iter().position(|c| &c.name == w) else {
        return internal("`dense` on a column the checker did not put in the key");
    };
    let Some(info) = table.windows.get(w).cloned() else {
        return internal("`dense` without the window fact the checker required");
    };
    let Some(origin) = table.origin.clone() else {
        return internal("`dense` on a table with no source the checker required");
    };
    let Some((contract, watermarks)) = contracts
        .get(&origin)
        .and_then(|cs| cs.iter().find(|(c, _)| c.column == info.point))
    else {
        return internal("`dense` without the intake contract the checker required");
    };
    let Some(TableVal::Table(population)) = env.get(pop_name) else {
        return internal(format!("unknown population `{pop_name}`"));
    };

    // The population is keyed like the windowed rows without the window
    // column (the checker's demand), so its key columns line up positionally
    // with the residual key, and the grain columns are found among them.
    let pop_nkeys = population.key_len();
    let Some(bound_at) = population
        .key
        .iter()
        .position(|c| &c.name == bound)
        .or_else(|| {
            population
                .attrs
                .iter()
                .position(|c| &c.name == bound)
                .map(|i| pop_nkeys + i)
        })
    else {
        return internal(format!("`{pop_name}` has no column `{bound}`"));
    };
    // The grain columns are named as the windowed rows name them, which is
    // not how the population names them when it is reached through a unit
    // reference (`sensor.plant` against `plant`, ADR 0049 decision 4), so
    // each is found in the residual key and read at the same position of
    // the population's.
    let residual_names: Vec<&str> = table
        .key
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != at)
        .map(|(_, c)| c.name.as_str())
        .collect();
    let grain_at: Vec<usize> = contract
        .grain
        .iter()
        .filter_map(|g| residual_names.iter().position(|n| n == g))
        .filter(|&i| i < pop_nkeys)
        .collect();
    if grain_at.len() != contract.grain.len() {
        return internal("`dense` without the watermark grain the checker required");
    }

    // The fill, per attribute column: the combiner's identity where the
    // column is a single fold at one that has an identity, absence
    // otherwise.  The checker has already typed the second kind optional, so
    // absence here is the type's own value rather than a widening
    // (ADR 0038 decision 2).
    let nkeys = table.key.len();
    let mut fill: Vec<Value> = Vec::with_capacity(table.attrs.len());
    for (i, c) in table.attrs.iter().enumerate() {
        let Some(op) = table.reductions.get(&c.name) else {
            fill.push(Value::Missing);
            continue;
        };
        let sample = table
            .rows
            .iter()
            .map(|row| &row[nkeys + i])
            .find(|v| **v != Value::Missing)
            .cloned()
            .or_else(|| c.ty.as_ref().and_then(zero_of_domain));
        match sample {
            Some(sample) => fill.push(identity_of(op, &sample)?),
            // Nothing reduced this column anywhere and its domain did not
            // survive to here, so there is no value to write.  Absence is
            // the conservative answer and the checker typed the column
            // optional only when the combiner had no identity, so say so
            // rather than guessing.
            None => {
                return internal(format!(
                    "`dense` cannot fill `{}`: no row of it exists to read its \
                     domain from",
                    c.name
                ));
            }
        }
    }

    // The anti-join, against the whole key.
    let mut present: BTreeSet<Vec<KeyVal>> = BTreeSet::new();
    for row in &table.rows {
        present.insert(row[..nkeys].iter().map(key_of).collect::<Result<_, _>>()?);
    }

    let window_ty = table.key[at].ty.clone();
    let to_grain = |v: &Value| -> Result<i64, EvalError> {
        match v {
            Value::Instant(s) => {
                temporal::instant_to_ms(s).map_err(|message| EvalError { message })
            }
            Value::Int(n) => Ok(*n),
            _ => internal("`dense` on a bound that is not a point"),
        }
    };
    let from_grain = |g: i64| -> Result<Value, EvalError> {
        match window_ty {
            Some(ColumnType::Instant) => temporal::ms_to_instant(g)
                .map(Value::Instant)
                .map_err(|message| EvalError { message }),
            _ => Ok(Value::Int(g)),
        }
    };

    let mut filled = Vec::new();
    for prow in &population.rows {
        let grain: Vec<String> = grain_at.iter().map(|&i| prow[i].grain_key()).collect();
        // No watermark at all (nothing accepted in this grain and no
        // declared floor) means no slot of this entity is closed, so there
        // is nothing to fill.  With a floor, this is exactly the machine
        // that never reported and still gets its silent slots
        // (ADR 0041 decision 3).
        let Some(effective) = watermarks.effective(&grain) else {
            continue;
        };
        let bound_value = &prow[bound_at];
        if *bound_value == Value::Missing {
            return internal(format!("`dense` on a missing `{bound}`"));
        }
        let first = first_full_slot(to_grain(bound_value)?, info.stride);
        let last = last_closed_slot(effective, info.size, contract.bound, info.stride);
        let mut slot = first;
        while slot <= last {
            let start = from_grain(slot)?;
            let mut key: Vec<Value> = Vec::with_capacity(nkeys);
            let mut residual = prow[..pop_nkeys].iter();
            for i in 0..nkeys {
                if i == at {
                    key.push(start.clone());
                } else {
                    match residual.next() {
                        Some(v) => key.push(v.clone()),
                        None => return internal("`dense` population key shorter than the key"),
                    }
                }
            }
            let probe: Vec<KeyVal> = key.iter().map(key_of).collect::<Result<_, _>>()?;
            if !present.contains(&probe) {
                let mut row = key;
                row.extend(fill.iter().cloned());
                filled.push(row);
            }
            slot += info.stride;
        }
    }
    table.rows.extend(filled);
    Ok(table)
}

// ---------------------------------------------------------------------------
// split / union

/// `split |k| pred` (section 6.5): route each row by a predicate over its
/// key.  `true` goes left, `false` right; both sides keep the schema.
fn eval_split(input: SourceTable, args: &[&Expr]) -> Result<TableVal, EvalError> {
    let (params, body) = lambda_parts(args, 1)?;
    let nkeys = input.key_len();
    let mut left_rows = Vec::new();
    let mut right_rows = Vec::new();
    for row in &input.rows {
        let mut scope = Scope::new();
        if params[0] != "_" {
            scope.insert(params[0].to_string(), record(&input.key, &row[..nkeys]));
        }
        if eval_bool(&scope, body)? {
            left_rows.push(row.clone());
        } else {
            right_rows.push(row.clone());
        }
    }
    let left = SourceTable {
        key: input.key.clone(),
        attrs: input.attrs.clone(),
        rows: left_rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    };
    let right = SourceTable {
        key: input.key,
        attrs: input.attrs,
        rows: right_rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    };
    Ok(TableVal::Pair(left, right))
}

/// `union` (section 6.5): the union of a pair of tables of the same schema,
/// left side first.
fn eval_bind(input: TableVal) -> Result<SourceTable, EvalError> {
    let TableVal::Pair(a, b) = input else {
        return internal("`union` expects a pair of tables");
    };
    // The two sides may list the same columns in different orders (ADR 0043
    // decision 4): the result takes `a`'s, and `b`'s rows follow it.
    let key = unify_cols(a.key, b.key.clone())?;
    let attrs = unify_cols(a.attrs, b.attrs.clone())?;
    let mut rows = a.rows;
    rows.extend(b.rows_in_order(&key, &attrs)?);
    Ok(SourceTable {
        key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// joins

#[derive(Clone, Copy)]
enum JoinKind {
    Left,
    Inner,
}

/// `lookup` / `lookup_total right |k, r| (.f = ...)` (section 6.4): join a fixed
/// right table by a key computed over the left row.  The right table has a
/// single key column; each of its rows at the key matches, so a bag right
/// table yields one output row per match.
fn eval_join(
    env: &BTreeMap<String, TableVal>,
    input: SourceTable,
    args: &[&Expr],
    kind: JoinKind,
) -> Result<SourceTable, EvalError> {
    let [right_arg, key_arg] = args else {
        return internal("a join expects a right table and a key lambda");
    };
    let ExprKind::Name(right_name) = &right_arg.kind else {
        return internal("a join's right side must be a source name");
    };
    let Some(TableVal::Table(right)) = env.get(right_name) else {
        return internal(format!("unknown join target `{right_name}`"));
    };
    // A bag right table holds several rows at a key; each one matches.
    let width = right.key_len();
    let mut by_key: BTreeMap<Vec<KeyVal>, Vec<&[Value]>> = BTreeMap::new();
    for row in &right.rows {
        let key = row[..width].iter().map(key_of).collect::<Result<_, _>>()?;
        by_key.entry(key).or_default().push(&row[width..]);
    }

    // The key is a record of the right key's fields (ADR 0051), read back
    // in the right key's column order.
    let (params, key_body) = lambda_parts(&[key_arg], 2)?;
    let mut rows = Vec::new();
    for row in &input.rows {
        let scope = row_scope(&input, params[0], params[1], row);
        let RtVal::Rec(record) = eval_key(&scope, key_body)? else {
            return internal("a join key is not a record");
        };
        let key = right
            .key
            .iter()
            .map(|c| match field_at(&record, &c.name) {
                Some(v) => key_of(v),
                None => internal(format!("the join key has no field `{}`", c.name)),
            })
            .collect::<Result<Vec<_>, _>>()?;
        match (by_key.get(&key), kind) {
            (Some(matches), _) => {
                for right_vals in matches {
                    let mut out = row.clone();
                    out.extend(right_vals.iter().cloned());
                    rows.push(out);
                }
            }
            (None, JoinKind::Left) => {
                let mut out = row.clone();
                out.extend(std::iter::repeat_n(Value::Missing, right.attrs.len()));
                rows.push(out);
            }
            (None, JoinKind::Inner) => {}
        }
    }
    let mut attrs = input.attrs;
    attrs.extend(right.attrs.iter().cloned());
    Ok(SourceTable {
        key: input.key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// Evaluate a lookup key: a record literal field by field (nested literals
/// included, spreads by their dotted leaves), anything else as a value.
fn eval_key(scope: &Scope, expr: &Expr) -> Result<RtVal, EvalError> {
    let ExprKind::Record(items) = &expr.kind else {
        return eval_scalar(scope, expr);
    };
    let mut spreads = Vec::new();
    for item in items {
        if let RecordItem::Spread { value, .. } = item {
            match eval_scalar(scope, value)? {
                RtVal::Rec(fields) => spreads.push(fields.into_iter().collect()),
                _ => return internal("a spread of a non-record (the checker rejects this)"),
            }
        }
    }
    let Ok(fields) = elaborate(items, spreads) else {
        return internal("a record field collision (the checker rejects this)");
    };
    let mut out = BTreeMap::new();
    for field in fields {
        match field {
            Elaborated::Field(f) => {
                out.insert(f.name.name.clone(), eval_key(scope, &f.value)?);
            }
            Elaborated::Spread { name, value } => {
                out.insert(name, value);
            }
        }
    }
    Ok(RtVal::Rec(out))
}

/// The value at a dotted path of a nested record (`sensor.plant`).
fn field_at<'a>(record: &'a BTreeMap<String, RtVal>, path: &str) -> Option<&'a Value> {
    match path.split_once('.') {
        None => match record.get(path)? {
            RtVal::V(v) => Some(v),
            _ => None,
        },
        Some((head, rest)) => match record.get(head)? {
            RtVal::Rec(sub) => field_at(sub, rest),
            _ => None,
        },
    }
}

// ---------------------------------------------------------------------------
// unpivot / pivot

/// `unpivot name value` (section 6.6, ADR 0020): fold **all** attribute
/// columns into one `value` column, spreading their names into a new `enum`
/// key column `name`.  A missing cell yields **no row** (drop semantics),
/// so the value column is total by construction (`unpivotDrop` in
/// `formal/Mensura/Table.lean`).
fn eval_unpivot(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [name_arg, value_arg] = args else {
        return internal("`unpivot` takes a name column and a value column");
    };
    let (ExprKind::Name(name_col), ExprKind::Name(value_col)) = (&name_arg.kind, &value_arg.kind)
    else {
        return internal("`unpivot`'s name and value must be identifiers");
    };
    // The folded columns share one domain (the checker's gate); the value
    // column keeps it where every column still carries it.
    let mut value_ty: Option<ColumnType> = None;
    for (i, c) in input.attrs.iter().enumerate() {
        value_ty = if i == 0 || value_ty == c.ty {
            c.ty.clone()
        } else {
            None
        };
    }

    let variants: Vec<String> = input.attrs.iter().map(|c| c.name.clone()).collect();
    let mut key = input.key.clone();
    key.push(col(
        name_col.clone(),
        Some(ColumnType::Enum {
            name: name_col.clone(),
            variants: variants.clone(),
            ordered: false,
        }),
    ));
    let attrs = vec![col(value_col.clone(), value_ty)];

    let nkeys = input.key_len();
    let mut rows = Vec::new();
    for row in &input.rows {
        for (fpos, fname) in variants.iter().enumerate() {
            let cell = &row[nkeys + fpos];
            if *cell == Value::Missing {
                continue;
            }
            let mut out: Row = row[..nkeys].to_vec();
            out.push(Value::Enum(fname.clone()));
            out.push(cell.clone());
            rows.push(out);
        }
    }
    Ok(SourceTable {
        key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// `pivot name value` (section 6.6, ADR 0020): the inverse of `unpivot`.
/// `name` is an enum key column and `value` the only attribute (the
/// checker's gates); each residual key's fiber gathers into one wide row,
/// one column per variant, and an absent (key, variant) row becomes a
/// missing cell.  Residual keys come out in key order, like `map_bags`'s
/// groups.
fn eval_pivot(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [name_arg, value_arg] = args else {
        return internal("`pivot` takes a name column and a value column");
    };
    let (ExprKind::Name(name_col), ExprKind::Name(value_col)) = (&name_arg.kind, &value_arg.kind)
    else {
        return internal("`pivot`'s name and value must be identifiers");
    };
    let Some(name_pos) = input.key.iter().position(|c| &c.name == name_col) else {
        return internal(format!("`pivot` on non-key column `{name_col}`"));
    };
    let Some(ColumnType::Enum { variants, .. }) = input.key[name_pos].ty.clone() else {
        return err(format!(
            "`pivot` cannot recover `{name_col}`'s enum variants: an upstream \
             stage computed the column, losing its declared enum; not yet \
             executable (docs/toolkit/04-processing-layer.md)"
        ));
    };
    if input.attrs.len() != 1 || &input.attrs[0].name != value_col {
        return internal("`pivot`'s value must be the only attribute column");
    }
    let value_ty = input.attrs[0].ty.clone();

    let key: Vec<Col> = input
        .key
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != name_pos)
        .map(|(_, c)| c.clone())
        .collect();
    let attrs: Vec<Col> = variants
        .iter()
        .map(|v| col(v.clone(), value_ty.clone()))
        .collect();

    // Gather each residual key's fiber: one slot per variant, missing where
    // the (key, variant) row is absent.  The `singletons` gate makes each
    // slot single-valued; a second write is a frontend/runtime disagreement.
    let nkeys = input.key_len();
    let mut groups: BTreeMap<Vec<KeyVal>, (Row, Vec<Value>)> = BTreeMap::new();
    for row in &input.rows {
        let residual: Vec<&Value> = row[..nkeys]
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != name_pos)
            .map(|(_, v)| v)
            .collect();
        let key: Vec<KeyVal> = residual
            .iter()
            .map(|v| key_of(v))
            .collect::<Result<_, _>>()?;
        let variant_text = match &row[name_pos] {
            Value::Enum(s) | Value::String(s) => s.clone(),
            Value::OrderedEnum(e) => e.text().to_string(),
            _ => return internal("`pivot`'s name cell is not an enum value"),
        };
        let Some(slot) = variants.iter().position(|v| *v == variant_text) else {
            return internal(format!(
                "`pivot` met a value outside `{name_col}`'s declared enum"
            ));
        };
        let entry = groups.entry(key).or_insert_with(|| {
            (
                residual.iter().map(|&v| v.clone()).collect(),
                vec![Value::Missing; variants.len()],
            )
        });
        if entry.1[slot] != Value::Missing {
            return internal("`pivot` on a non-singletons input");
        }
        entry.1[slot] = row[nkeys].clone();
    }

    let rows: Vec<Row> = groups
        .into_values()
        .map(|(mut key, slots)| {
            key.extend(slots);
            key
        })
        .collect();
    Ok(SourceTable {
        key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

// ---------------------------------------------------------------------------
// scalar expressions

/// Evaluate a scalar expression to a single [`Value`].
fn eval_value(scope: &Scope, expr: &Expr) -> Result<Value, EvalError> {
    match eval_scalar(scope, expr)? {
        RtVal::V(v) => Ok(v),
        RtVal::Bag(_) => internal("expected a single value, found a bag"),
        RtVal::Rec(_) => internal("expected a single value, found a row"),
    }
}

/// Evaluate a boolean expression (an `if` condition, a predicate).
fn eval_bool(scope: &Scope, expr: &Expr) -> Result<bool, EvalError> {
    match eval_value(scope, expr)? {
        Value::Bool(b) => Ok(b),
        _ => internal("condition did not evaluate to a boolean"),
    }
}

/// Evaluate a scalar expression (`docs/language/06-expressions.md`) over the
/// lambda scope.  The checker has enforced the domain rules, so each
/// operator is implemented only on the variants it can meet.
fn eval_scalar(scope: &Scope, expr: &Expr) -> Result<RtVal, EvalError> {
    match &expr.kind {
        ExprKind::Int(i) => Ok(RtVal::V(Value::Int(*i))),
        ExprKind::Float(f) => Ok(RtVal::V(Value::Real(*f))),
        ExprKind::Str(s) => Ok(RtVal::V(Value::String(s.clone()))),
        ExprKind::Bool(b) => Ok(RtVal::V(Value::Bool(*b))),
        ExprKind::Name(name) => match scope.get(name) {
            Some(v) => Ok(v.clone()),
            None => internal(format!("unknown name `{name}`")),
        },
        ExprKind::Member(base, field) => match eval_scalar(scope, base)? {
            RtVal::Rec(fields) => match fields.get(&field.name) {
                Some(v) => Ok(v.clone()),
                None => internal(format!("unknown column `{}`", field.name)),
            },
            _ => internal("member access on a non-record value"),
        },
        ExprKind::Unary(op, operand) => eval_unary(scope, *op, operand),
        ExprKind::Binary(op, lhs, rhs) => eval_binary(scope, *op, lhs, rhs),
        ExprKind::Presence(base, presence) => {
            let missing = matches!(eval_value(scope, base)?, Value::Missing);
            Ok(RtVal::V(Value::Bool(match presence {
                Presence::Known => !missing,
                Presence::Missing => missing,
            })))
        }
        ExprKind::If { cond, then, els } => {
            if eval_bool(scope, cond)? {
                eval_scalar(scope, then)
            } else {
                eval_scalar(scope, els)
            }
        }
        ExprKind::App(..) => {
            let (head, args) = flatten_app(expr);
            apply_value_fn(scope, head, &args)
        }
        _ => internal("expression form the checker should have rejected"),
    }
}

/// The elements a mapper is applied over, one binding per element.
///
/// Over a projected bag the element is a value; over the fiber itself it is a
/// *row* (ADR 0031, Decisions 1 and 4).  The group is stored columnar, so the
/// row case transposes here: this is the one place the two representations
/// actually differ, and it is why `map_bags` records where a row-major
/// executor would matter.
fn mapper_elements(scope: &Scope, bag: &Expr) -> Result<Vec<RtVal>, EvalError> {
    match eval_scalar(scope, bag)? {
        RtVal::Bag(vs) => Ok(vs.into_iter().map(RtVal::V).collect()),
        RtVal::Rec(fields) => {
            // Every column of a group has the same length (they are the same
            // rows), so any one gives the row count.
            let n = group_len(&fields).unwrap_or(0);
            let mut rows = Vec::with_capacity(n);
            for i in 0..n {
                rows.push(group_row(&fields, i)?);
            }
            Ok(rows)
        }
        RtVal::V(_) => internal("a mapper applied to a value the checker should have rejected"),
    }
}

/// The row count of a fiber's columnar record: any column's bag length,
/// searched through nested unit-reference groups (ADR 0032).  `None` for a
/// record with no bag column at any depth.
fn group_len(fields: &BTreeMap<String, RtVal>) -> Option<usize> {
    fields.values().find_map(|v| match v {
        RtVal::Bag(vs) => Some(vs.len()),
        RtVal::Rec(sub) => group_len(sub),
        RtVal::V(_) => None,
    })
}

/// The `i`-th row of a fiber's columnar record, following nested
/// unit-reference groups (ADR 0032): each bag contributes its `i`-th value,
/// each group recurses.
fn group_row(fields: &BTreeMap<String, RtVal>, i: usize) -> Result<RtVal, EvalError> {
    let mut row = BTreeMap::new();
    for (name, col) in fields {
        match col {
            RtVal::Bag(vs) => {
                let Some(v) = vs.get(i) else {
                    return internal("ragged group columns");
                };
                row.insert(name.clone(), RtVal::V(v.clone()));
            }
            RtVal::Rec(sub) => {
                row.insert(name.clone(), group_row(sub, i)?);
            }
            RtVal::V(_) => return internal("a group column that is not a bag"),
        }
    }
    Ok(RtVal::Rec(row))
}

/// Apply a mapper to each element, yielding the mapped values.
fn eval_mapped(scope: &Scope, mapper: &Expr, bag: &Expr) -> Result<Vec<Value>, EvalError> {
    let ExprKind::Lambda { params, body, .. } = &mapper.kind else {
        return internal("a mapper that is not a lambda");
    };
    let [param] = &params[..] else {
        return internal("a mapper that does not take exactly one element");
    };
    let mut out = Vec::new();
    let elements = mapper_elements(scope, bag)?;
    // One copy of the scope, the parameter rebound per element: the scope
    // holds the bag itself, so a copy per element would be quadratic in it.
    let mut inner = scope.clone();
    // The applications that do not read the element are evaluated once, not
    // once per element; see [`hoist_invariants`].
    let mut hoisted = Vec::new();
    let mut body = if elements.is_empty() {
        body.as_ref().clone()
    } else {
        let bound = BTreeSet::from([param.name.clone()]);
        hoist_invariants(body, &bound, false, &mut hoisted)
    };
    for lifted in hoisted {
        match eval_scalar(&inner, &lifted.expr) {
            Ok(value) => {
                inner.insert(lifted.name, value);
            }
            // A branch that fails may never have been taken: put it back, so
            // it fails only if and when an element takes it.
            Err(_) if lifted.conditional => restore(&mut body, &lifted.name, &lifted.expr),
            Err(e) => return Err(e),
        }
    }
    for element in elements {
        inner.insert(param.name.clone(), element);
        match eval_scalar(&inner, &body)? {
            RtVal::V(v) => out.push(v),
            _ => return internal("a mapper that did not produce a value"),
        }
    }
    Ok(out)
}

/// An expression lifted out of a mapper body by [`hoist_invariants`].
struct Lifted {
    /// The placeholder that replaced it, a name no source identifier can
    /// spell.
    name: String,
    expr: Expr,
    /// Whether it sat in an `if` branch, which no element may take.
    conditional: bool,
}

/// Lift out of a mapper body the applications that do not read the element,
/// so they are evaluated once per mapper rather than once per element.  An
/// evaluation strategy, not semantics: the language is pure, so a value
/// computed once equals the value computed each time.
///
/// This is what keeps a two-pass statistic linear: `stats.var_samp`
/// subtracts the mean, itself a fold over the same bag, inside its mapper,
/// and without hoisting every element would recompute it.  Lifted are the
/// maximal subexpressions that contain an application and mention no name
/// in `bound` (the element).  An inner lambda's body is left alone: it is
/// lifted from when its own mapper runs.  The caller lifts only over a
/// non-empty bag, so an unconditional expression is evaluated exactly when
/// it would have been; one from an `if` branch is evaluated even if no
/// element takes the branch, so the caller puts it back if it fails.
fn hoist_invariants(
    body: &Expr,
    bound: &BTreeSet<String>,
    conditional: bool,
    out: &mut Vec<Lifted>,
) -> Expr {
    if has_application(body) && !mentions_any(body, bound) {
        let name = format!("hoisted#{}", out.len());
        out.push(Lifted {
            name: name.clone(),
            expr: body.clone(),
            conditional,
        });
        return Expr {
            kind: ExprKind::Name(name),
            span: body.span,
        };
    }
    let mut e = body.clone();
    let lift = |x: &mut Box<Expr>, conditional: bool, out: &mut Vec<Lifted>| {
        **x = hoist_invariants(x, bound, conditional, out);
    };
    match &mut e.kind {
        // Only the arguments: a partial spine (`fold `+``) is not a value
        // the evaluator can produce on its own.
        ExprKind::App(..) => {
            let mut cur = &mut e;
            while let ExprKind::App(f, a) = &mut cur.kind {
                lift(a, conditional, out);
                cur = f;
            }
        }
        ExprKind::Binary(_, l, r) => {
            lift(l, conditional, out);
            lift(r, conditional, out);
        }
        ExprKind::Unary(_, x) | ExprKind::Presence(x, _) | ExprKind::Member(x, _) => {
            lift(x, conditional, out)
        }
        // The condition always runs; the branches only sometimes.
        ExprKind::If { cond, then, els } => {
            lift(cond, conditional, out);
            lift(then, true, out);
            lift(els, true, out);
        }
        _ => {}
    }
    e
}

/// Put a lifted expression back in place of its placeholder.
fn restore(e: &mut Expr, name: &str, expr: &Expr) {
    match &mut e.kind {
        ExprKind::Name(n) if n == name => *e = expr.clone(),
        ExprKind::App(f, a) | ExprKind::Binary(_, f, a) => {
            restore(f, name, expr);
            restore(a, name, expr);
        }
        ExprKind::Unary(_, x) | ExprKind::Presence(x, _) | ExprKind::Member(x, _) => {
            restore(x, name, expr)
        }
        ExprKind::If { cond, then, els } => {
            restore(cond, name, expr);
            restore(then, name, expr);
            restore(els, name, expr);
        }
        _ => {}
    }
}

/// Whether an expression applies a function anywhere (`fold`, `map`,
/// `cast`, a pipe): the only work worth lifting out of a mapper.
fn has_application(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::App(..) | ExprKind::Binary(BinOp::Pipe, ..) => true,
        ExprKind::Binary(_, l, r) => has_application(l) || has_application(r),
        ExprKind::Unary(_, x) | ExprKind::Presence(x, _) | ExprKind::Member(x, _) => {
            has_application(x)
        }
        ExprKind::If { cond, then, els } => {
            has_application(cond) || has_application(then) || has_application(els)
        }
        _ => false,
    }
}

/// Whether any name in `names` occurs in `e`, binders included: an inner
/// lambda that rebinds one counts as a mention, which only forgoes a lift.
fn mentions_any(e: &Expr, names: &BTreeSet<String>) -> bool {
    match &e.kind {
        ExprKind::Name(n) => names.contains(n),
        ExprKind::Member(x, _) | ExprKind::Unary(_, x) | ExprKind::Presence(x, _) => {
            mentions_any(x, names)
        }
        ExprKind::App(f, a) | ExprKind::Binary(_, f, a) => {
            mentions_any(f, names) || mentions_any(a, names)
        }
        ExprKind::If { cond, then, els } => {
            mentions_any(cond, names) || mentions_any(then, names) || mentions_any(els, names)
        }
        ExprKind::Lambda { params, body, .. } => {
            params.iter().any(|p| names.contains(&p.name)) || mentions_any(body, names)
        }
        ExprKind::Tuple(items) => items.iter().any(|i| mentions_any(i, names)),
        ExprKind::Record(fields) => fields.iter().any(|f| mentions_any(f.value(), names)),
        // Literals, combiners, and a `cast[T]` head (whose brackets are
        // types) mention nothing; any other form is kept in place, which is
        // always correct.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Combiner(_)
        | ExprKind::TypeApp { .. } => false,
        _ => true,
    }
}

/// `fold` (ADR 0031, Decision 4): map each element, then combine with the
/// closed table's operator.  Backed by `formal/Mensura/Fold.lean`: the
/// combiner is associative and commutative, so the bag's arbitrary order does
/// not matter, and the identity lives in the accumulator rather than in a
/// user-supplied seed.
fn eval_fold(
    scope: &Scope,
    combiner: &Expr,
    mapper: &Expr,
    bag: &Expr,
) -> Result<RtVal, EvalError> {
    let ExprKind::Combiner(raw) = &combiner.kind else {
        return internal("a `fold` combiner that is not a backticked operator");
    };
    let mapped = eval_mapped(scope, mapper, bag)?;
    let Some((first, rest)) = mapped.split_first() else {
        // The empty bag.  A group arises from rows and is never empty, so the
        // checker's total result type holds; reaching here means the invariant
        // broke rather than that a combiner identity is missing.
        return internal("`fold` over an empty bag");
    };
    let mut acc = first.clone();
    for v in rest {
        acc = combine(raw, acc, v.clone())?;
    }
    Ok(RtVal::V(acc))
}

/// One step of a fold, dispatched on the combiner's surface spelling.  The
/// table is closed (ADR 0031, Decision 6) and the checker has already vetted
/// both the operator and the domain.
fn combine(op: &str, a: Value, b: Value) -> Result<Value, EvalError> {
    match op {
        "+" => arithmetic(BinOp::Add, a, b),
        "*" => arithmetic(BinOp::Mul, a, b),
        "<<" | ">>" => {
            let ord = compare(&a, &b)?;
            let take_left = if op == "<<" { ord.is_le() } else { ord.is_ge() };
            Ok(if take_left { a } else { b })
        }
        "or" | "and" => match (a, b) {
            (Value::Bool(x), Value::Bool(y)) => {
                Ok(Value::Bool(if op == "or" { x || y } else { x && y }))
            }
            _ => internal("a boolean combiner on non-booleans"),
        },
        // The tacks: keep-left discards each later operand, keep-right each
        // earlier one.  Associative but not commutative, so `fold` refuses
        // them and only a scan (whose key supplies an order) admits them.  The
        // const evaluator's `arith` has the same two arms.
        "<:" => Ok(a),
        ":>" => Ok(b),
        other => internal(format!("`{other}` is not a combiner")),
    }
}

/// `scan` and `prescan` (ADR 0031, Decision 7): arrange the fiber by the key,
/// scan the mapped values along that order, and return one value per input row
/// **in input order**.
///
/// Backed by `formal/Mensura/Arranged.lean`: `IsArrangement` (existence needs
/// no hypothesis, uniqueness is Tier 1), `scanBag`/`prescanBag` as the `tail`
/// and `dropLast` of one `List.scanl`, and `scanFiber_splitSafe`.
///
/// The un-permutation at the end is not incidental.  `eval_map_bags` zips a
/// window field element-wise against the group's members in input order, so a
/// scan that returned its values in *key* order would silently attach each
/// value to the wrong row.  Nothing in the type system catches that, which is
/// why the scatter is written explicitly rather than left to a sort's output.
///
/// Ties resolve to input order, because the sort is stable.  That is
/// deterministic but it is *not* a determinism the type system licenses: Tier 1
/// (`Mensura.IsArrangement.unique`) is what would license it, the checker
/// cannot verify key injectivity on data, and ADR 0031 leaves Tier 3's escape
/// hatch unattached.  So the honest position is a reproducible answer plus this
/// note, rather than an arbitrary order or a rejection.
fn eval_scan(
    scope: &Scope,
    which: &str,
    combiner: &Expr,
    mapper: &Expr,
    key: &Expr,
    bag: &Expr,
) -> Result<RtVal, EvalError> {
    let ExprKind::Combiner(raw) = &combiner.kind else {
        return internal("a scan combiner that is not a backticked operator");
    };
    let exclusive = which == "prescan";
    // Both lambdas read the same rows, so the fiber is transposed once.
    let elements = mapper_elements(scope, bag)?;
    let values = apply_row_fn(scope, mapper, &elements, "a scan mapper")?;
    let keys = apply_row_fn(scope, key, &elements, "a scan order key")?;
    let n = values.len();
    if keys.len() != n {
        return internal("a scan's mapper and key disagree on the row count");
    }
    // Arrange: the permutation that sorts the rows by the key.  Stable, so
    // ties keep input order (see the note above).
    let descending = key_is_descending(key);
    let mut perm: Vec<usize> = (0..n).collect();
    let mut cmp_err = None;
    perm.sort_by(|&i, &j| match compare(&keys[i], &keys[j]) {
        Ok(ord) => {
            if descending {
                ord.reverse()
            } else {
                ord
            }
        }
        Err(e) => {
            cmp_err.get_or_insert(e);
            std::cmp::Ordering::Equal
        }
    });
    if let Some(e) = cmp_err {
        return Err(e);
    }
    // Scan along the arrangement, scattering each result back to its row.
    let mut out = vec![Value::Missing; n];
    let mut acc: Option<Value> = None;
    for (rank, &row) in perm.iter().enumerate() {
        if exclusive {
            // The proper prefix `1..i-1`.  At rank 0 that prefix is empty, so
            // the answer is the combiner's identity, or missing where the
            // domain has none: this is where `lag`'s first row comes from.
            out[row] = match &acc {
                Some(v) => v.clone(),
                None => identity_of(raw, &values[row])?,
            };
            acc = Some(match acc {
                Some(a) => combine(raw, a, values[row].clone())?,
                None => values[row].clone(),
            });
        } else {
            let next = match acc {
                Some(a) => combine(raw, a, values[row].clone())?,
                None => values[row].clone(),
            };
            out[row] = next.clone();
            acc = Some(next);
        }
        let _ = rank;
    }
    Ok(RtVal::Bag(out))
}

/// Apply a one-parameter lambda to each row of a transposed fiber.
fn apply_row_fn(
    scope: &Scope,
    f: &Expr,
    elements: &[RtVal],
    what: &str,
) -> Result<Vec<Value>, EvalError> {
    let ExprKind::Lambda { params, body, .. } = &f.kind else {
        return internal(format!("{what} that is not a lambda"));
    };
    let [param] = &params[..] else {
        return internal(format!("{what} that does not take exactly one row"));
    };
    let mut out = Vec::with_capacity(elements.len());
    // One copy of the scope, as in `eval_mapped`.
    let mut inner = scope.clone();
    for element in elements {
        inner.insert(param.name.clone(), element.clone());
        match eval_scalar(&inner, body)? {
            RtVal::V(v) => out.push(v),
            _ => return internal(format!("{what} that did not produce a value")),
        }
    }
    Ok(out)
}

/// Whether a key lambda's body is wrapped in `desc`, i.e. orders the dual.
///
/// The marker is read off the *syntax* rather than carried in a `Value`, for
/// the same reason `Ty::Desc` is not a `ColumnType`: direction is a compile-time
/// annotation on a key, and putting it in the runtime value type would let an
/// order marker reach storage.  Lowering preserves the head, since
/// `spine_head_is_function` beta-reduces a literal lambda applied to a row but
/// leaves an unknown head like `desc` in place with its argument reduced.
fn key_is_descending(key: &Expr) -> bool {
    let ExprKind::Lambda { body, .. } = &key.kind else {
        return false;
    };
    let mut cur = body.as_ref();
    while let ExprKind::App(f, _) = &cur.kind {
        if matches!(&f.kind, ExprKind::Name(n) if n == "desc") {
            return true;
        }
        cur = f;
    }
    false
}

/// The combiner's identity at the sample's domain, for `prescan`'s first
/// position (whose prefix is empty).
///
/// Derived from a sample element rather than from a type, because the runtime
/// does not carry a `ColumnType` here; a dimensioned real is just a real, and
/// its identity is `0.0` at any dimension.  An identity-free combiner returns
/// `Value::Missing`, which the checker has already reflected by typing the
/// column optional (`type_scan`'s matrix), so this is not a silent widening.
fn identity_of(op: &str, sample: &Value) -> Result<Value, EvalError> {
    match op {
        "+" => match sample {
            Value::Int(_) => Ok(Value::Int(0)),
            Value::Real(_) => Ok(Value::Real(0.0)),
            _ => internal("`+` over a non-numeric domain"),
        },
        "*" => match sample {
            Value::Int(_) => Ok(Value::Int(1)),
            Value::Real(_) => Ok(Value::Real(1.0)),
            _ => internal("`*` over a non-numeric domain"),
        },
        "or" => Ok(Value::Bool(false)),
        "and" => Ok(Value::Bool(true)),
        // No smallest element of nothing, and no previous element of the
        // first: the honest answer is absence (ADR 0029 Decision 4).
        "<<" | ">>" | "<:" | ":>" => Ok(Value::Missing),
        other => internal(format!("`{other}` is not a combiner")),
    }
}

/// The target domain of a `cast` (ADR 0053, Decision 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CastTarget {
    Real,
    Int,
}

/// How a `real` to `int` cast picks its integer (ADR 0053, Decision 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CastMode {
    Floor,
    Ceil,
    Trunc,
    /// Nearest, ties away from zero: `2.5` is `3`, `-2.5` is `-3`.
    Round,
    /// Nearest, ties to even: `2.5` is `2`, `0.5` is `0`.
    RoundEven,
    /// The value itself when whole, missing otherwise (`cast[int?, exact]`).
    Exact,
}

/// A checked `cast[T]` or `cast[T, mode]` head, read off its brackets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CastSpec {
    target: CastTarget,
    mode: Option<CastMode>,
}

/// Read a `cast` head (ADR 0053).  The checker has already admitted exactly
/// the table's rows, so this only decodes them; `None` for any other head.
fn cast_spec(head: &Expr) -> Option<CastSpec> {
    let ExprKind::TypeApp { head, args } = &head.kind else {
        return None;
    };
    if head.name != "cast" {
        return None;
    }
    fn named(t: &mensura_syntax::TypeExpr) -> Option<&str> {
        match &t.kind {
            mensura_syntax::TypeKind::Named(id) => Some(id.name.as_str()),
            _ => None,
        }
    }
    let target = match named(args.first()?)? {
        "real" => CastTarget::Real,
        "int" => CastTarget::Int,
        _ => return None,
    };
    let mode = match args.get(1) {
        None => None,
        Some(m) => Some(match named(m)? {
            "floor" => CastMode::Floor,
            "ceil" => CastMode::Ceil,
            "trunc" => CastMode::Trunc,
            "round" => CastMode::Round,
            "round_even" => CastMode::RoundEven,
            "exact" => CastMode::Exact,
            _ => return None,
        }),
    };
    Some(CastSpec { target, mode })
}

/// Apply a cast to one value.  A missing value stays missing (ADR 0039).
fn cast_value(spec: CastSpec, v: Value) -> Result<Value, EvalError> {
    match (spec.target, v) {
        (_, Value::Missing) => Ok(Value::Missing),
        // Exact up to 2^53; beyond it the nearest representable real.
        (CastTarget::Real, Value::Int(i)) => Ok(Value::Real(i as f64)),
        (CastTarget::Int, Value::Real(x)) => match spec.mode {
            Some(mode) => real_to_int(x, mode),
            None => internal("a `real` to `int` cast without a mode"),
        },
        _ => internal("`cast` on a value the checker should have rejected"),
    }
}

/// `real` to `int` under a mode (ADR 0053, Decision 3).  A rounded value
/// outside the `int` range (or a non-finite one) is an evaluation error;
/// under `exact` anything that is not a whole, representable `int` is
/// missing instead, since that cast is typed `int?`.
fn real_to_int(x: f64, mode: CastMode) -> Result<Value, EvalError> {
    // `i64` spans [-2^63, 2^63); both bounds are exact in `f64`.  A NaN
    // fails both comparisons.
    const LO: f64 = -9_223_372_036_854_775_808.0;
    const HI: f64 = 9_223_372_036_854_775_808.0;
    let in_range = |r: f64| (LO..HI).contains(&r);
    let r = match mode {
        CastMode::Floor => x.floor(),
        CastMode::Ceil => x.ceil(),
        CastMode::Trunc => x.trunc(),
        // `f64::round` rounds half away from zero.
        CastMode::Round => x.round(),
        CastMode::RoundEven => x.round_ties_even(),
        CastMode::Exact => {
            if x.fract() != 0.0 || !in_range(x) {
                return Ok(Value::Missing);
            }
            x
        }
    };
    if !in_range(r) {
        return err(format!(
            "cannot cast {x} to int: it is outside the int range"
        ));
    }
    Ok(Value::Int(r as i64))
}

/// The value-level builtins: the reduction primitives `fold` and `map`, and
/// `cast` (`x |> op` and `op x` converge here, ADR 0018).  The derived
/// reductions are gone from here: `bag.sum` and friends beta-reduce to a
/// `fold` spine at lowering, so the runtime only ever sees the primitive
/// (ADR 0031, Decision 8).
fn apply_value_fn(scope: &Scope, head: &Expr, args: &[&Expr]) -> Result<RtVal, EvalError> {
    // `cast` lifts over the missing axis and, element-wise, over a bag.
    if let Some(spec) = cast_spec(head) {
        let [arg] = args else {
            return internal("`cast` expects one argument");
        };
        return match eval_scalar(scope, arg)? {
            RtVal::V(v) => Ok(RtVal::V(cast_value(spec, v)?)),
            RtVal::Bag(vs) => Ok(RtVal::Bag(
                vs.into_iter()
                    .map(|v| cast_value(spec, v))
                    .collect::<Result<_, _>>()?,
            )),
            _ => internal("`cast` applied to a record"),
        };
    }
    let ExprKind::Name(name) = &head.kind else {
        return internal("application of a non-name");
    };
    // The reduction primitives take more than one argument (ADR 0031,
    // Decision 11); the checker has already saturated them, so an arity
    // mismatch here is internal.
    match name.as_str() {
        "fold" => {
            let [combiner, mapper, bag] = args else {
                return internal("`fold` expects a combiner, a mapper, and a bag");
            };
            return eval_fold(scope, combiner, mapper, bag);
        }
        "scan" | "prescan" => {
            let [combiner, mapper, key, bag] = args else {
                return internal(format!(
                    "`{name}` expects a combiner, a mapper, a key, and a bag"
                ));
            };
            return eval_scan(scope, name, combiner, mapper, key, bag);
        }
        "map" => {
            let [mapper, bag] = args else {
                return internal("`map` expects a mapper and a bag");
            };
            return Ok(RtVal::Bag(eval_mapped(scope, mapper, bag)?));
        }
        _ => {}
    }
    let [arg] = args else {
        return internal(format!("`{name}` expects one argument"));
    };
    // `desc` is transparent at the value level: the direction it marks is read
    // off the key's syntax by `key_is_descending`, so evaluating it yields the
    // underlying value unchanged.  Keeping the marker out of `Value` is what
    // stops an order annotation from reaching storage.
    if name == "desc" {
        return eval_scalar(scope, arg);
    }
    internal(format!("`{name}` applied to an unsupported value"))
}

fn eval_unary(scope: &Scope, op: UnOp, operand: &Expr) -> Result<RtVal, EvalError> {
    // `#` (ADR 0031, Decision 9) consumes the *bag*, so it is handled before
    // `eval_value` collapses one.  `#e == fold `+` (|_| 1) e`: the mapper
    // discards the element, so a missing value still counts its row, and the
    // empty bag counts zero (the additive identity, not a missing result).
    if op == UnOp::Card {
        return match eval_scalar(scope, operand)? {
            RtVal::Bag(vs) => Ok(RtVal::V(Value::Int(vs.len() as i64))),
            // `#b` counts the fiber's rows.  The group is stored columnar, so
            // any column's length is the row count; they agree because
            // projection preserves cardinality.  An attribute-less group has
            // no column to measure, but also no rows to count that the key
            // does not already determine, so zero is the honest answer.
            RtVal::Rec(fields) => {
                let n = group_len(&fields).unwrap_or(0);
                Ok(RtVal::V(Value::Int(n as i64)))
            }
            RtVal::V(_) => internal("`#` applied to a value the checker should have rejected"),
        };
    }
    let v = eval_value(scope, operand)?;
    let out = match (op, v) {
        // Absence absorbs through the unary operators too (ADR 0039).
        (_, Value::Missing) => Value::Missing,
        (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
        (UnOp::Neg, Value::Int(i)) => Value::Int(match i.checked_neg() {
            Some(n) => n,
            None => return err("integer overflow in negation"),
        }),
        (UnOp::Neg, Value::Real(r)) => Value::Real(-r),
        _ => return internal("unary operator on an unsupported value"),
    };
    Ok(RtVal::V(out))
}

fn eval_binary(scope: &Scope, op: BinOp, lhs: &Expr, rhs: &Expr) -> Result<RtVal, EvalError> {
    // `x |> op` is `op x` (ADR 0018).
    if op == BinOp::Pipe {
        let (head, mut args) = flatten_app(rhs);
        args.push(lhs);
        return apply_value_fn(scope, head, &args);
    }

    let a = eval_value(scope, lhs)?;
    let b = eval_value(scope, rhs)?;
    // Absence absorbs (ADR 0039 decision 1): a missing operand makes every
    // lifted operator's result missing.  This is why `and`/`or` evaluate
    // both sides rather than short-circuiting: `false and missing` is
    // missing, not false (three-valued logic was rejected), and evaluating
    // the discarded side is the tacks' precedent anyway.  `??` is the one
    // exception, being the discharge itself.
    if op != BinOp::Coalesce && (matches!(a, Value::Missing) || matches!(b, Value::Missing)) {
        return Ok(RtVal::V(Value::Missing));
    }
    let out = match op {
        BinOp::And | BinOp::Or => match (&a, &b) {
            (Value::Bool(x), Value::Bool(y)) => Value::Bool(match op {
                BinOp::And => *x && *y,
                _ => *x || *y,
            }),
            _ => return internal("a boolean operator on non-boolean values"),
        },
        BinOp::Eq => Value::Bool(values_equal(&a, &b)?),
        BinOp::Ne => Value::Bool(!values_equal(&a, &b)?),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let ord = compare(&a, &b)?;
            Value::Bool(match op {
                BinOp::Lt => ord.is_lt(),
                BinOp::Le => ord.is_le(),
                BinOp::Gt => ord.is_gt(),
                _ => ord.is_ge(),
            })
        }
        // `<<`/`>>` (binary minimum and maximum, ADR 0031 Decision 6): the
        // same total order the comparisons use, returning the operand rather
        // than a boolean.  A tie returns the left operand, which is
        // unobservable since the operands are then equal.
        BinOp::Min | BinOp::Max => {
            let a = rank_literal_against(a, &b);
            let b = rank_literal_against(b, &a);
            let ord = compare(&a, &b)?;
            let take_left = match op {
                BinOp::Min => ord.is_le(),
                _ => ord.is_ge(),
            };
            if take_left { a } else { b }
        }
        // The tacks: `a <: b` is `a`, `a :> b` is `b`.  Both operands are
        // evaluated, so a diagnostic in the discarded one still surfaces.
        BinOp::KeepLeft => a,
        BinOp::KeepRight => b,
        // `??` (ADR 0039 decision 2): the present value, or the default.
        // Both operands are evaluated, like the tacks: the default is
        // ordinarily a literal, and a diagnostic in a computed one should
        // surface whether or not this row needed it.
        BinOp::Coalesce => {
            if matches!(a, Value::Missing) {
                b
            } else {
                a
            }
        }
        BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow => arithmetic(op, a, b)?,
        BinOp::In => {
            return err("`in` is not yet executable (docs/toolkit/04-processing-layer.md)");
        }
        BinOp::Pipe => unreachable!("handled above"),
    };
    Ok(RtVal::V(out))
}

/// Equality on equatable domains (ADR 0014).  An enum value compared with a
/// string literal compares the variant text (section 5.6 of the typing
/// reference).
fn values_equal(a: &Value, b: &Value) -> Result<bool, EvalError> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x == y),
        (Value::Bool(x), Value::Bool(y)) => Ok(x == y),
        (Value::String(x), Value::String(y)) => Ok(x == y),
        (Value::Date(x), Value::Date(y)) => Ok(x == y),
        // Sound because an instant is an exact point on the millisecond
        // grid, in one normalized encoding (ADR 0036).
        (Value::Instant(x), Value::Instant(y)) => Ok(x == y),
        (Value::Enum(x), Value::Enum(y)) => Ok(x == y),
        (Value::Enum(x), Value::String(y)) | (Value::String(x), Value::Enum(y)) => Ok(x == y),
        (Value::OrderedEnum(x), Value::OrderedEnum(y)) => Ok(x.text() == y.text()),
        (Value::OrderedEnum(x), Value::String(y) | Value::Enum(y))
        | (Value::String(y) | Value::Enum(y), Value::OrderedEnum(x)) => Ok(x.text() == y),
        _ => internal("`==` on values the checker should have rejected"),
    }
}

/// Ordering on orderable domains: `int`, `real`, the temporal points
/// `date` and `instant` (both normalized to fixed-width text, so
/// lexicographic order is chronological order, ADR 0036 decision 7), and an
/// ordered enum, by declaration position and never by text (ADR 0055
/// decision 4).  A string literal facing an ordered enum, which the checker
/// validated against the variants, is ranked in that enum.
fn compare(a: &Value, b: &Value) -> Result<std::cmp::Ordering, EvalError> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(y)),
        (Value::Real(x), Value::Real(y)) => match x.partial_cmp(y) {
            Some(ord) => Ok(ord),
            None => err("comparison with a NaN value"),
        },
        (Value::Date(x), Value::Date(y)) => Ok(x.cmp(y)),
        (Value::Instant(x), Value::Instant(y)) => Ok(x.cmp(y)),
        (Value::OrderedEnum(x), Value::OrderedEnum(y)) => Ok(x.rank().cmp(&y.rank())),
        (Value::OrderedEnum(x), Value::String(lit)) => match x.sibling(lit) {
            Some(y) => Ok(x.rank().cmp(&y.rank())),
            None => internal(format!("`{lit}` is not a variant of an ordered enum")),
        },
        (Value::String(_), Value::OrderedEnum(_)) => compare(b, a).map(std::cmp::Ordering::reverse),
        _ => internal("comparison on values the checker should have rejected"),
    }
}

/// A string literal operand of `<<`/`>>` facing an ordered enum takes that
/// enum's type, so the result is the enum whichever side it returns.
fn rank_literal_against(lit: Value, other: &Value) -> Value {
    match (&lit, other) {
        (Value::String(s), Value::OrderedEnum(e)) => match e.sibling(s) {
            Some(ranked) => Value::OrderedEnum(ranked),
            None => lit,
        },
        _ => lit,
    }
}

/// Arithmetic on matching numeric domains (no coercion, ADR 0014); `/` is
/// real-only and `^` on ints requires a non-negative exponent.
fn arithmetic(op: BinOp, a: Value, b: Value) -> Result<Value, EvalError> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            let out = match op {
                BinOp::Add => x.checked_add(y),
                BinOp::Sub => x.checked_sub(y),
                BinOp::Mul => x.checked_mul(y),
                BinOp::Pow => match u32::try_from(y) {
                    Ok(exp) => x.checked_pow(exp),
                    Err(_) => return err("`^` on ints requires a non-negative exponent"),
                },
                BinOp::Div => return internal("`/` on ints (it is real-only)"),
                _ => unreachable!(),
            };
            match out {
                Some(v) => Ok(Value::Int(v)),
                None => err("integer overflow in arithmetic"),
            }
        }
        (Value::Real(x), Value::Real(y)) => Ok(Value::Real(match op {
            BinOp::Add => x + y,
            BinOp::Sub => x - y,
            BinOp::Mul => x * y,
            BinOp::Div => x / y,
            BinOp::Pow => x.powf(y),
            _ => unreachable!(),
        })),
        // A dimensioned base raised to an integer-literal exponent
        // (`r.x ^ 2`, ADR 0026): the only place the checker admits a mixed
        // `real`/`int` pair.
        (Value::Real(x), Value::Int(y)) if op == BinOp::Pow => match i32::try_from(y) {
            Ok(exp) => Ok(Value::Real(x.powi(exp))),
            Err(_) => err("`^` exponent out of range"),
        },
        // The torsor difference (ADR 0036 decision 4): `instant - instant`
        // is a `time[real]`, computed as an exact integer millisecond count
        // and converted *once* to the normalized seconds magnitude
        // (decision 6), never accumulated in floating point.
        (Value::Instant(x), Value::Instant(y)) if op == BinOp::Sub => {
            let xm = temporal::instant_to_ms(&x).map_err(|message| EvalError { message })?;
            let ym = temporal::instant_to_ms(&y).map_err(|message| EvalError { message })?;
            Ok(Value::Real((xm - ym) as f64 / 1000.0))
        }
        // Torsor translation: `instant +/- time[real]`, exact-or-error
        // (ADR 0036 decision 6): the duration must be a whole number of
        // milliseconds, and the result must stay in the representable range.
        (Value::Instant(t), Value::Real(d)) if matches!(op, BinOp::Add | BinOp::Sub) => {
            let ms = temporal::whole_milliseconds(d).map_err(|message| EvalError { message })?;
            let base = temporal::instant_to_ms(&t).map_err(|message| EvalError { message })?;
            let moved = match op {
                BinOp::Add => base.checked_add(ms),
                BinOp::Sub => base.checked_sub(ms),
                _ => unreachable!(),
            };
            let Some(moved) = moved else {
                return err("translation overflows the millisecond grid");
            };
            temporal::ms_to_instant(moved)
                .map(Value::Instant)
                .map_err(|message| EvalError { message })
        }
        _ => internal("arithmetic on values the checker should have rejected"),
    }
}

// ---------------------------------------------------------------------------
// orchestration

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

    #[test]
    fn translation_is_exact_or_error() {
        let t = Value::Instant("2026-08-12T08:00:00.000Z".into());
        // A tenth of a millisecond is rejected, not rounded.
        let e = arithmetic(BinOp::Add, t.clone(), Value::Real(0.0001)).expect_err("sub-ms");
        assert!(e.message.contains("whole number of milliseconds"), "{e}");
        // A translation past the representable range is an error, not a wrap.
        let last = Value::Instant("9999-12-31T23:59:59.999Z".into());
        let e = arithmetic(BinOp::Add, last, Value::Real(0.001)).expect_err("range");
        assert!(e.message.contains("representable range"), "{e}");
    }

    /// Resolve a source and return its program (the test frontend).
    fn program(src: &str) -> ResolvedProgram {
        let tokens = mensura_syntax::tokenize(src).expect("should lex");
        let parsed = mensura_syntax::parse(&tokens).expect("should parse");
        mensura_types::resolve(&parsed).expect("should resolve")
    }

    const MACHINES: &str = r#"
        import bag
        unit Machine { id: string }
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
            Value::String(id.into()),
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
                 machines |> flat_map |_, r| if r.status == "degraded" then r else ()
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
                Value::String("m2".into()),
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
                Value::String("m1".into()),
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
                    Value::String("m1".into()),
                    Value::Int(20),
                    Value::Missing,
                    Value::Bool(true),
                ],
                vec![
                    Value::String("m2".into()),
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
            Value::String("m1".into()),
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
                    Value::String("m1".into()),
                    Value::Bool(true),
                    Value::Int(20),
                    Value::Missing,
                    Value::Enum("degraded".into()),
                ],
                vec![
                    Value::String("m2".into()),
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
                    Value::String("m1".into()),
                    Value::Bool(false),
                    Value::Bool(true),
                    Value::Bool(false),
                    Value::Bool(true),
                ],
                vec![
                    Value::String("m2".into()),
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                    Value::Missing,
                ],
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
                unit K { id: string }
                store counts { unit { K } attr { n: int? } }
            "#,
            r#"view reals { counts |> flat_map |_, r| (.x = cast[real] r.n) }"#,
            &[(
                "counts",
                vec![
                    vec![Value::String("k1".into()), Value::Int(3)],
                    vec![Value::String("k2".into()), Value::Missing],
                ],
            )],
        );
        assert_eq!(
            rows,
            vec![
                vec![Value::String("k1".into()), Value::Real(3.0)],
                vec![Value::String("k2".into()), Value::Missing],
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
    fn cast_exact_is_missing_unless_whole() {
        assert_eq!(real_to_int(4.0, CastMode::Exact), Ok(Value::Int(4)));
        assert_eq!(real_to_int(-0.0, CastMode::Exact), Ok(Value::Int(0)));
        for x in [4.5, f64::NAN, f64::INFINITY, 1e300] {
            assert_eq!(real_to_int(x, CastMode::Exact), Ok(Value::Missing), "{x}");
        }
    }

    #[test]
    fn cast_out_of_the_int_range_is_an_evaluation_error() {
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
            let e = real_to_int(x, CastMode::Round).expect_err("out of range");
            assert!(e.message.contains("outside the int range"), "{x}");
        }
    }

    #[test]
    fn cast_evaluates_in_a_view() {
        // End to end: the parsed brackets reach the evaluator, a fallible
        // cast yields missing, and a total one an int.
        let rows = eval_over(
            r#"
                unit K { id: string }
                store levels { unit { K } attr { x: real } }
            "#,
            r#"view ints {
                 levels |> flat_map |_, r| (
                   .exact = cast[int?, exact] r.x,
                   .half  = r.x |> cast[int, round],
                   .even  = cast[int, round_even] r.x,
                   .back  = cast[real] (cast[int, floor] r.x)
                 )
               }"#,
            &[(
                "levels",
                vec![
                    vec![Value::String("a".into()), Value::Real(2.5)],
                    vec![Value::String("b".into()), Value::Real(-3.0)],
                ],
            )],
        );
        // Attributes in alphabetical order: back, even, exact, half.
        assert_eq!(
            rows,
            vec![
                vec![
                    Value::String("a".into()),
                    Value::Real(2.0),
                    Value::Int(2),
                    Value::Missing,
                    Value::Int(3),
                ],
                vec![
                    Value::String("b".into()),
                    Value::Real(-3.0),
                    Value::Int(-3),
                    Value::Int(-3),
                    Value::Int(-3),
                ],
            ]
        );
    }

    #[test]
    fn cast_out_of_range_fails_the_view() {
        let err = try_eval_over(
            r#"
                unit K { id: string }
                store levels { unit { K } attr { x: real } }
            "#,
            r#"view ints { levels |> flat_map |_, r| (.n = cast[int, trunc] r.x) }"#,
            &[(
                "levels",
                vec![vec![Value::String("a".into()), Value::Real(1e19)]],
            )],
        )
        .expect_err("out of range");
        assert!(
            err.message.contains("outside the int range"),
            "{}",
            err.message
        );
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
                   .busy = (r.hours > 15) ?? false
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
                    Value::String("m1".into()),
                    Value::Bool(false),
                    Value::Date("2026-01-01".into()),
                ],
                vec![
                    Value::String("m2".into()),
                    Value::Bool(true),
                    Value::Missing,
                ],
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
                vec![
                    Value::String("m1".into()),
                    Value::Bool(false),
                    Value::Int(20)
                ],
                vec![
                    Value::String("m2".into()),
                    Value::Bool(true),
                    Value::Int(40)
                ],
            ]
        );
    }

    #[test]
    fn let_bindings_chain_stages() {
        let rows = eval(
            r#"view chained {
                 let flagged = machines |> flat_map |_, r| if r.last_service is missing then r else ();
                 flagged |> flat_map |_, r| (.hours = r.hours)
               }"#,
            vec![
                machine("m1", "operational", 10, Some("2026-01-01")),
                machine("m2", "degraded", 20, None),
            ],
        );
        assert_eq!(rows, vec![vec![Value::String("m2".into()), Value::Int(20)]]);
    }

    #[test]
    fn empty_source_materializes_an_empty_view() {
        let rows = eval(
            r#"view attention_needed {
                 machines |> flat_map |_, r| if r.status == "degraded" then r else ()
               }"#,
            Vec::new(),
        );
        assert!(rows.is_empty());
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
                vec![Value::Int(10), Value::String("m1".into()), Value::Int(10)],
                vec![Value::Int(20), Value::String("m2".into()), Value::Int(20)],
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
                    Value::String("m1".into()),
                    Value::Int(2),
                    Value::Int(20),
                    Value::Int(10)
                ],
                vec![
                    Value::String("m2".into()),
                    Value::Int(2),
                    Value::Int(40),
                    Value::Int(20)
                ],
            ]
        );
    }

    #[test]
    fn a_qualified_module_reduction_runs_end_to_end() {
        // ADR 0031, Decision 8: `bag.max` is a const binding in a bundled
        // module, so this exercises the whole path at once -- the module's
        // `fold `>>` (|v| v)` eta-expands to a closure at const evaluation,
        // the checker applies it through a `Member` head, lowering
        // beta-reduces the qualified call, and the runtime folds.
        let rows = eval_over(
            MACHINES,
            r#"view summary {
                 let doubled = machines |> flat_map |_, r| (r, r) |> assume { complete };
                 doubled |> map_bags |_, b| (.hottest = bag.max b.hours, .total = bag.sum b.hours)
               }"#,
            &[("machines", vec![machine("m1", "operational", 10, None)])],
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::String("m1".into()),
                Value::Int(10),
                Value::Int(20),
            ]]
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
                Value::String("m1".into()),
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
        assert_eq!(rows, vec![vec![Value::String("m1".into()), Value::Int(40)]]);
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
                vec![Value::String("m1".into()), Value::Int(30)],
                vec![Value::String("m1".into()), Value::Int(30)],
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
            vec![vec![
                Value::String("m1".into()),
                Value::Int(2),
                Value::Int(2)
            ]]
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
                   .spelled = fold `+` (|r| if r.last_service is known then 1 else 0) b)
               }"#,
            vec![
                machine("m1", "operational", 10, None),
                machine("m2", "operational", 10, Some("2026-01-05")),
            ],
        );
        // By name: known, n, spelled.
        let row = |id: &str, known: i64| {
            vec![
                Value::String(id.into()),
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
                   .serviced = bag.count_if (|r| r.last_service is known) b,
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
                Value::String(id.into()),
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
                Value::String("m1".into()),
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
        unit Report { team: string  id: string }
        registry reports {
          unit { Report }
          attr { severity: Severity  note: string }
        }
    "#;

    fn report(team: &str, id: &str, severity: &str, note: &str) -> Row {
        vec![
            Value::String(team.into()),
            Value::String(id.into()),
            Value::Enum(severity.into()),
            Value::String(note.into()),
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
        let t = |s: &str| Value::String(s.into());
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
        let t = |s: &str| Value::String(s.into());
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
                vec![Value::String("m1".into()), Value::Real(10.0)],
                vec![Value::String("m1".into()), Value::Real(10.0)],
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
                &Value::String("m1".into()),
                &Value::String("m2".into()),
                &Value::String("m3".into()),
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
                 let (hit, miss) = machines |> split |k| k.id == "m1";
                 hit
               }"#,
        );
        assert_eq!(matching, vec![Value::String("m1".into())]);
        let rest = split_side_ids(
            r#"view rest {
                 let (_, miss) = machines |> split |k| k.id == "m1";
                 miss
               }"#,
        );
        assert_eq!(
            rest,
            vec![Value::String("m2".into()), Value::String("m3".into())]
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
        assert_eq!(ids, vec![Value::String("m1".into())]);
    }

    #[test]
    fn destructured_sides_recombine() {
        let ids = split_side_ids(
            r#"view roundtrip {
                 let (a, b) = machines |> split |k| k.id == "m2";
                 (b, a) |> union
               }"#,
        );
        assert_eq!(ids.len(), 3);
    }

    const FLEET: &str = r#"
        unit Machine { id: string }
        unit Site { code: string }
        store sites {
          unit { Site }
          attr { region: string }
        }
        store machines {
          unit { Machine }
          attr {
            site: string
            hours: int
          }
        }
    "#;

    fn fleet_rows() -> Vec<(&'static str, Vec<Row>)> {
        vec![
            (
                "sites",
                vec![vec![
                    Value::String("s1".into()),
                    Value::String("north".into()),
                ]],
            ),
            (
                "machines",
                vec![
                    vec![
                        Value::String("m1".into()),
                        Value::String("s1".into()),
                        Value::Int(10),
                    ],
                    vec![
                        Value::String("m2".into()),
                        Value::String("sX".into()),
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
                    Value::String("m1".into()),
                    Value::Int(10),
                    Value::String("north".into()),
                    Value::String("s1".into()),
                ],
                vec![
                    Value::String("m2".into()),
                    Value::Int(20),
                    Value::Missing,
                    Value::String("sX".into()),
                ],
            ]
        );
    }

    #[test]
    fn lookup_by_a_composite_key_and_by_a_reference() {
        let stores = r#"
            unit Site { code: string }
            unit Slot { code: string  day: int }
            unit Visit { site: Site  day: int }
            store sites { unit { Site }  attr { region: string } }
            store slots { unit { Slot }  attr { crew: int } }
            store visits {
              unit { Visit }
              domain { site: sites }
              attr { note: string }
            }
        "#;
        let data = vec![
            (
                "sites",
                vec![
                    vec![Value::String("s1".into()), Value::String("north".into())],
                    vec![Value::String("s2".into()), Value::String("south".into())],
                ],
            ),
            (
                "slots",
                vec![
                    vec![Value::String("s1".into()), Value::Int(1), Value::Int(3)],
                    vec![Value::String("s1".into()), Value::Int(2), Value::Int(5)],
                ],
            ),
            (
                "visits",
                vec![
                    vec![
                        Value::String("s1".into()),
                        Value::Int(2),
                        Value::String("a".into()),
                    ],
                    vec![
                        Value::String("s2".into()),
                        Value::Int(1),
                        Value::String("b".into()),
                    ],
                ],
            ),
        ];
        // Two key fields, matched by name: only (s1, 2) has a slot.  Rows
        // come back in canonical column order (`day` before `site.code`).
        let rows = eval_over(
            stores,
            r#"view crewed {
              visits |> lookup_total slots |k, _| (.day = k.day, .code = k.site.code)
            }"#,
            &data,
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::Int(2),
                Value::String("s1".into()),
                Value::Int(5),
                Value::String("a".into()),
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
                .any(|r| r.contains(&Value::String("south".into())))
        );
    }

    #[test]
    fn lookup_total_drops_unmatched_rows() {
        let rows = eval_over(
            FLEET,
            r#"view located { machines |> lookup_total sites |_, r| (.code = r.site) }"#,
            &fleet_rows(),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0], Value::String("m1".into()));
        // By name: hours, region, site.
        assert_eq!(rows[0][2], Value::String("north".into()));
    }

    #[test]
    fn lookup_into_a_bag_adds_one_row_per_match() {
        let stores = format!(
            "{FLEET}
            store site_log {{
              unit {{ Site }}
              attr* {{ note: string }}
            }}"
        );
        let mut data = fleet_rows();
        data.push((
            "site_log",
            vec![
                vec![Value::String("s1".into()), Value::String("a".into())],
                vec![Value::String("s1".into()), Value::String("b".into())],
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
                (Value::String("m1".into()), Value::String("a".into())),
                (Value::String("m1".into()), Value::String("b".into())),
                (Value::String("m2".into()), Value::Missing),
            ]
        );
        let total = eval_over(
            &stores,
            r#"view logged { machines |> lookup_total site_log |_, r| (.code = r.site) }"#,
            &data,
        );
        assert_eq!(total.len(), 2);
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
    fn pivot_inverts_unpivot_including_missing_cells() {
        // The round trip (`pivot_unpivotDrop`): the absent long row at
        // (ts=2, humidity) comes back as the missing cell it encoded.
        let rows = eval_over(
            SPARSE_READINGS,
            r#"view wide { readings |> unpivot metric reading |> pivot metric reading }"#,
            &[(
                "readings",
                vec![
                    vec![Value::Int(1), Value::Real(20.0), Value::Real(30.0)],
                    vec![Value::Int(2), Value::Real(21.0), Value::Missing],
                ],
            )],
        );
        // By name: humidity, temperature.
        assert_eq!(
            rows,
            vec![
                vec![Value::Int(1), Value::Real(30.0), Value::Real(20.0)],
                vec![Value::Int(2), Value::Missing, Value::Real(21.0)],
            ]
        );
    }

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
          machine: string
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
                  a: string
                  b: string
                  c: string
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
                    Value::String("a1".into()),
                    Value::String("b1".into()),
                    Value::String("c1".into()),
                    Value::Int(7),
                ]],
            )],
        );
        assert_eq!(
            rows,
            vec![vec![
                Value::String("b1".into()),
                Value::String("a1".into()),
                Value::String("c1".into()),
                Value::Int(7),
            ]]
        );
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
                Value::String("m1".into()),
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
                Value::String("m1".into()),
                Value::Date("2026-01-01".into()),
                Value::Real(300.0),
            ],
            vec![
                Value::String("m1".into()),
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
            unit Machine { machine_id: string }
            store machines { unit { Machine } attr { activated: instant } }
            unit Reading { machine_id: string  taken_at: instant }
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
                            Value::String("M-07".into()),
                            Value::Instant("2026-08-10T10:00:00.000Z".into()),
                        ],
                        vec![
                            Value::String("M-19".into()),
                            Value::Instant("2026-08-10T10:00:00.000Z".into()),
                        ],
                    ],
                ),
                (
                    "readings",
                    vec![vec![
                        Value::String("M-07".into()),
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
                    Value::String("M-07".into()),
                    Value::Instant("2026-08-10T10:00:00.000Z".into()),
                    Value::Int(1),
                    Value::Int(1),
                    Value::Real(351.2),
                ],
                vec![
                    Value::String("M-07".into()),
                    Value::Instant("2026-08-10T10:15:00.000Z".into()),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Missing,
                ],
                vec![
                    Value::String("M-19".into()),
                    Value::Instant("2026-08-10T10:00:00.000Z".into()),
                    Value::Int(0),
                    Value::Int(0),
                    Value::Missing,
                ],
                vec![
                    Value::String("M-19".into()),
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
            unit Reading { machine_id: string  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
            }
        "#;
        let reading = |m: &str, at: &str, t: f64| -> Row {
            vec![
                Value::String(m.into()),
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
                    Value::String("m1".into()),
                    Value::Instant("2026-08-10T11:00:00.000Z".into()),
                    Value::Real(305.0),
                ],
                vec![
                    Value::String("m2".into()),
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
                    Value::String("m1".into()),
                    Value::Instant("2026-08-10T10:00:00.000Z".into()),
                    Value::Real(300.0),
                ],
                vec![
                    Value::String("m2".into()),
                    Value::Instant("2026-08-10T09:00:00.000Z".into()),
                    Value::Real(295.0),
                ],
            ]
        );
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
            unit Reading { machine_id: string  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
            }
        "#;
        let reading = |m: &str, at: &str, t: f64| -> Row {
            vec![
                Value::String(m.into()),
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
            .filter(|r| r[0] == Value::String("m1".into()))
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
            .find(|r| r[0] == Value::String("m2".into()))
            .expect("m2 has a reading");
        assert_eq!(m2[1], Value::Real(310.0));
        assert_eq!(m2[2], Value::Real(310.0));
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
            unit Reading { machine_id: string  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
              lateness { taken_at: 10.0 * si.minute }
            }
        "#;
        let reading = |m: &str, at: &str, t: f64| -> Row {
            vec![
                Value::String(m.into()),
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
                Value::String("M-07".into()),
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
        unit Sample { group: string  id: int }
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
                Value::String(g.into()),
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
                 |> map_bags |k, b| (.v = {expr}) }}"
            ),
            &samples(),
        );
        rows.into_iter()
            .map(|row| match &row[..] {
                [Value::String(g), Value::Real(v)] => (g.clone(), *v),
                other => panic!("unexpected row {other:?} for `{expr}`"),
            })
            .collect()
    }

    fn assert_close(expr: &str, expected: &[(&str, f64)]) {
        let got = statistic(expr);
        assert_eq!(got.len(), expected.len(), "`{expr}`: {got:?}");
        for ((g, v), (eg, ev)) in got.iter().zip(expected) {
            assert_eq!(g, eg, "`{expr}`");
            assert!(
                (v - ev).abs() < 1e-12 || (v.is_nan() && ev.is_nan()),
                "`{expr}` at `{g}`: {v} is not {ev}"
            );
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
        // An `int` column is converted first.
        assert_close(
            "stats.mean (map (|v| cast[real] v) b.n)",
            &[("a", 5.0), ("b", 3.0)],
        );
    }

    #[test]
    fn a_lifted_branch_that_fails_is_raised_only_when_taken() {
        // The `else` branch reads no element, so it is lifted out of the
        // mapper and evaluated once; casting `NaN` to `int` fails, and since
        // no element takes the branch, that failure must not surface.
        let src = |cond: &str| {
            format!(
                "view v {{ machines |> assume {{ complete }} |> map_bags |_, b| (
                   .n = fold `+` (|h| if {cond} then h else
                          cast[int, floor] (bag.sum (map (|x| cast[real] x) b.hours) * 0.0 / 0.0))
                        b.hours) }}"
            )
        };
        let rows = || vec![machine("m1", "operational", 10, None)];
        let out = eval(&src("h > 0"), rows());
        assert_eq!(out, vec![vec![Value::String("m1".into()), Value::Int(10)]]);
        // Taken, it fails as it always did.
        let e = try_eval_over(MACHINES, &src("h < 0"), &[("machines", rows())])
            .expect_err("the branch is taken");
        assert!(e.message.contains("NaN"), "{e}");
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
                    vec![Value::String("a".into()), Value::Real(a)],
                    vec![Value::String("b".into()), Value::Real(b)],
                ],
                "{def}"
            );
        }
    }

    #[test]
    fn stats_covariance_and_correlation_match_hand_computed_values() {
        // Group `b`: dx = -2 -1 0 1 2, dy = -2 0 1 0 1, so sxy = 6, sxx = 10,
        // syy = 6, and r = 6 / sqrt(60).  Group `a` has a constant `y`: its
        // covariance is zero and its correlation undefined.
        assert_close(
            "stats.cov_pop (|r| r.x) (|r| r.y) b",
            &[("a", 0.0), ("b", 6.0 / 5.0)],
        );
        assert_close(
            "stats.cov_samp (|r| r.x) (|r| r.y) b",
            &[("a", 0.0), ("b", 6.0 / 4.0)],
        );
        assert_close(
            "stats.corr (|r| r.x) (|r| r.y) b",
            &[("a", f64::NAN), ("b", 6.0 / 60.0f64.sqrt())],
        );
        // The sign is the covariance's, and the dimensions cancel.
        assert_close(
            "stats.corr (|r| r.len) (|r| 0.0 - r.y) b",
            &[("a", f64::NAN), ("b", -6.0 / 60.0f64.sqrt())],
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
        // Outside [0, 1] the ends are the answer, not an extrapolation.
        assert_close("stats.quantile 1.5 b.x", &[("a", 9.0), ("b", 5.0)]);
        assert_close("stats.quantile (0.0 - 0.5) b.x", &[("a", 2.0), ("b", 1.0)]);
    }

    #[test]
    fn stats_sample_statistics_of_too_few_values_are_nan() {
        // One value per group: the sample variance and deviation divide by
        // zero, and the population ones are zero.
        let rows = |src: &str| {
            eval_over(
                SAMPLES,
                &format!("view s {{ samples |> map_bags |k, b| (.v = {src}) }}"),
                &samples(),
            )
        };
        for (src, nan) in [
            ("stats.var_samp b.x", true),
            ("stats.std_samp b.x", true),
            ("stats.skew_samp b.x", true),
            ("stats.kurt_samp b.x", true),
            ("stats.var_pop b.x", false),
            ("stats.std_pop b.x", false),
            ("stats.median b.x", false),
        ] {
            for row in rows(src) {
                let Some(Value::Real(v)) = row.last() else {
                    panic!("`{src}`: {row:?}");
                };
                assert_eq!(v.is_nan(), nan, "`{src}`: {v}");
            }
        }
    }
}
