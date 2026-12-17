//! Folds and scans over a bag, and the invariant hoisting that keeps them
//! linear.

use std::collections::BTreeSet;

use mensura_syntax::{BinOp, Expr, ExprKind, Stmt};

use crate::value::Value;

use super::exact_sum::ExactSum;
use super::scalar::{arithmetic, bind_block, compare, eval_mapped, eval_scalar, mapper_elements};
use super::{EvalError, RtVal, Scope, internal, work};

/// An expression lifted out of a mapper body by [`hoist_invariants`].
pub(super) struct Lifted {
    /// The placeholder that replaced it, a name no source identifier can
    /// spell.
    pub(super) name: String,
    pub(super) expr: Expr,
    /// Whether it sat in an `if` branch, which no element may take.
    pub(super) conditional: bool,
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
pub(super) fn hoist_invariants(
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
        // A binding's value lifts like any subexpression (ADR 0072).  The
        // names a block binds exist only inside it, so from each binding
        // on they count as the element: nothing mentioning one is lifted
        // out of the block.  A lifted binding is marked conditional, so a
        // failure to evaluate it once puts it back in place.
        ExprKind::Block(block) => {
            let mut inner = bound.clone();
            for stmt in &mut block.stmts {
                match stmt {
                    Stmt::Let { name, value, .. } => {
                        *value = hoist_invariants(value, &inner, true, out);
                        inner.insert(name.name.clone());
                    }
                    Stmt::Expr(x) => *x = hoist_invariants(x, &inner, conditional, out),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    e
}

/// Put a lifted expression back in place of its placeholder.
pub(super) fn restore(e: &mut Expr, name: &str, expr: &Expr) {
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
        ExprKind::Block(block) => {
            for stmt in &mut block.stmts {
                if let Stmt::Let { value: x, .. } | Stmt::Expr(x) = stmt {
                    restore(x, name, expr);
                }
            }
        }
        _ => {}
    }
}

/// The values and result of a block's statements.
fn block_exprs(block: &mensura_syntax::Block) -> impl Iterator<Item = &Expr> {
    block.stmts.iter().filter_map(|stmt| match stmt {
        Stmt::Let { value: x, .. } | Stmt::Expr(x) => Some(x),
        _ => None,
    })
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
        ExprKind::Block(block) => block_exprs(block).any(has_application),
        _ => false,
    }
}

/// Whether any name in `names` occurs free in `e`.  An inner lambda that
/// rebinds one shadows it in its body, so its own uses do not count.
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
        // A binder that rebinds a name shadows it: inside, that name is the
        // inner parameter, not the element.  So `(|_| 1)` in an invariant
        // count does not tie it to a mapper's own `_` parameter.
        ExprKind::Lambda { params, body, .. } => {
            if params.iter().any(|p| names.contains(&p.name)) {
                let mut inner = names.clone();
                for p in params {
                    inner.remove(&p.name);
                }
                mentions_any(body, &inner)
            } else {
                mentions_any(body, names)
            }
        }
        ExprKind::Tuple(items) => items.iter().any(|i| mentions_any(i, names)),
        ExprKind::Record(fields) => fields.iter().any(|f| mentions_any(f.value(), names)),
        // A binding never rebinds a name in scope (ADR 0072), so a block
        // mentions what its values and result mention.
        ExprKind::Block(block) => block_exprs(block).any(|x| mentions_any(x, names)),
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
pub(super) fn eval_fold(
    scope: &Scope,
    combiner: &Expr,
    mapper: &Expr,
    bag: &Expr,
) -> Result<RtVal, EvalError> {
    let ExprKind::Combiner(raw) = &combiner.kind else {
        return internal("a `fold` combiner that is not a backticked operator");
    };
    let mapped = eval_mapped(scope, mapper, bag)?;
    if raw == "+"
        && let Some(sum) = int_sum(&mapped).or_else(|| real_sum(&mapped))
    {
        return Ok(RtVal::V(sum));
    }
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

/// A `+` fold over `int` values, accumulated in 128 bits and checked once
/// (ADR 0060 decision 4): at most 2^63 values of 64 bits sum below 2^127,
/// so no order or split overflows midway, and the result is
/// unrepresentable exactly when the true sum is.  `None` unless every
/// value is an `int`.
fn int_sum(values: &[Value]) -> Option<Value> {
    let mut acc: i128 = 0;
    for v in values {
        match v {
            Value::Int(n) => acc += i128::from(*n),
            _ => return None,
        }
    }
    Some(int_of(acc))
}

/// A `+` fold over `real` (ADR 0062): the exact sum, rounded once, so the
/// result is the same under any order, split, or plan, and unrepresentable
/// exactly when the rounded sum is.  `None` unless every value is a `real`.
fn real_sum(values: &[Value]) -> Option<Value> {
    let mut acc = ExactSum::new();
    for v in values {
        match v {
            Value::Real(x) => acc.add(*x),
            _ => return None,
        }
    }
    Some(real_of(&acc))
}

/// An exact sum as a `real`, or unrepresentable beyond its range.
fn real_of(acc: &ExactSum) -> Value {
    match acc.round() {
        Some(x) => Value::Real(x),
        None => Value::unrepresentable("real overflow in `+`"),
    }
}

/// An exact integer as an `int`, or unrepresentable outside its range.
fn int_of(n: i128) -> Value {
    match i64::try_from(n) {
        Ok(n) => Value::Int(n),
        Err(_) => Value::unrepresentable("integer overflow in `+`"),
    }
}

/// One step of a fold, dispatched on the combiner's surface spelling.  The
/// table is closed (ADR 0031, Decision 6) and the checker has already vetted
/// both the operator and the domain.  An unrepresentable operand absorbs
/// at every combiner (ADR 0060).
fn combine(op: &str, a: Value, b: Value) -> Result<Value, EvalError> {
    if let Value::Unrepresentable(_) = a {
        return Ok(a);
    }
    if let Value::Unrepresentable(_) = b {
        return Ok(b);
    }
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
pub(super) fn eval_scan(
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
    let keys = apply_key_fn(scope, key, &elements, "a scan order key")?;
    let n = values.len();
    if keys.len() != n {
        return internal("a scan's mapper and key disagree on the row count");
    }
    let perm = arrangement(&keys)?;
    // An `int` running sum accumulates in 128 bits, like the fold, so a
    // prefix is unrepresentable exactly when its true sum is (ADR 0060
    // decision 4).
    if raw == "+" && values.iter().all(|v| matches!(v, Value::Int(_))) {
        let mut out = vec![Value::Missing; n];
        let mut acc: i128 = 0;
        for &row in &perm {
            let Value::Int(x) = values[row] else {
                unreachable!("checked above");
            };
            if exclusive {
                out[row] = int_of(acc);
                acc += i128::from(x);
            } else {
                acc += i128::from(x);
                out[row] = int_of(acc);
            }
        }
        return Ok(RtVal::Bag(out));
    }
    // A `real` running sum is exact and rounded at each prefix (ADR 0062).
    if raw == "+" && values.iter().all(|v| matches!(v, Value::Real(_))) {
        let mut out = vec![Value::Missing; n];
        let mut acc = ExactSum::new();
        for &row in &perm {
            let Value::Real(x) = values[row] else {
                unreachable!("checked above");
            };
            if exclusive {
                out[row] = real_of(&acc);
                acc.add(x);
            } else {
                acc.add(x);
                out[row] = real_of(&acc);
            }
        }
        return Ok(RtVal::Bag(out));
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

/// The arrangement: the permutation that sorts the rows by their keys,
/// component by component, each ascending or descending as marked.  Stable,
/// so ties keep input order (see the note on [`eval_scan`]).
fn arrangement(keys: &[OrderKey]) -> Result<Vec<usize>, EvalError> {
    let mut perm: Vec<usize> = (0..keys.len()).collect();
    let mut cmp_err = None;
    perm.sort_by(|&i, &j| {
        work::tick(1);
        match compare_keys(&keys[i], &keys[j]) {
            Ok(ord) => ord,
            Err(e) => {
                cmp_err.get_or_insert(e);
                std::cmp::Ordering::Equal
            }
        }
    });
    match cmp_err {
        Some(e) => Err(e),
        None => Ok(perm),
    }
}

/// An evaluated order key: its components in order, each with whether it
/// is `desc`-marked.  A scalar key has one component; a sequence
/// `(a, desc b)` has several (ADR 0078).
pub(super) type OrderKey = Vec<(Value, bool)>;

/// Compare two order keys lexicographically: the first component that
/// differs decides, in its own direction.
pub(super) fn compare_keys(a: &OrderKey, b: &OrderKey) -> Result<std::cmp::Ordering, EvalError> {
    for ((x, desc), (y, _)) in a.iter().zip(b) {
        let ord = compare(x, y)?;
        let ord = if *desc { ord.reverse() } else { ord };
        if ord.is_ne() {
            return Ok(ord);
        }
    }
    Ok(std::cmp::Ordering::Equal)
}

/// Apply a key lambda to each row of a transposed fiber.
fn apply_key_fn(
    scope: &Scope,
    f: &Expr,
    elements: &[RtVal],
    what: &str,
) -> Result<Vec<OrderKey>, EvalError> {
    let ExprKind::Lambda { params, body, .. } = &f.kind else {
        return internal(format!("{what} that is not a lambda"));
    };
    let [param] = &params[..] else {
        return internal(format!("{what} that does not take exactly one row"));
    };
    let mut out = Vec::with_capacity(elements.len());
    work::tick(elements.len() as u64);
    let mut inner = scope.clone();
    for element in elements {
        inner.insert(param.name.clone(), element.clone());
        let mut key = Vec::new();
        eval_key(&inner, body, false, &mut key)?;
        out.push(key);
    }
    Ok(out)
}

/// Evaluate an order-key body into its components.
///
/// The direction is read off the *syntax* rather than carried in a `Value`,
/// for the same reason `Ty::Desc` is not a `ColumnType`: direction is a
/// compile-time annotation on a key, and putting it in the runtime value type
/// would let an order marker reach storage.  Lowering preserves the head,
/// since `spine_head_is_function` beta-reduces a literal lambda applied to a
/// row but leaves an unknown head like `desc` in place with its argument
/// reduced.  `desc` of a sequence flips each component, and a nested
/// sequence flattens.
fn eval_key(scope: &Scope, body: &Expr, desc: bool, out: &mut OrderKey) -> Result<(), EvalError> {
    match &body.kind {
        ExprKind::Tuple(items) if items.len() >= 2 => {
            for item in items {
                eval_key(scope, item, desc, out)?;
            }
            Ok(())
        }
        ExprKind::App(f, arg) if matches!(&f.kind, ExprKind::Name(n) if n == "desc") => {
            eval_key(scope, arg, !desc, out)
        }
        ExprKind::Block(_) => {
            let (inner, tail) = bind_block(scope, body)?;
            eval_key(&inner, tail, desc, out)
        }
        _ => match eval_scalar(scope, body)? {
            RtVal::V(v) => {
                out.push((v, desc));
                Ok(())
            }
            _ => internal("an order key that did not produce a value"),
        },
    }
}

/// `fold_by` (ADR 0069): arrange the fiber by the key, map each row, and
/// fold left to right, the first value in key order starting the fold.  The
/// result is the last entry of the corresponding scan.
///
/// The combiner is a table operator or a curried function of two arguments,
/// which lowering has made a lambda `|acc| |x| e`.  A function's
/// associativity is unknown, so the fold runs sequentially.  At `+` the
/// sums are the exact ones `fold` computes, so a `fold_by` at a commutative
/// operator equals the `fold` (`Mensura.foldByList_arrange_eq_foldBagOpt`).
pub(super) fn eval_fold_by(
    scope: &Scope,
    combiner: &Expr,
    mapper: &Expr,
    key: &Expr,
    bag: &Expr,
) -> Result<RtVal, EvalError> {
    let elements = mapper_elements(scope, bag)?;
    let values = apply_row_fn(scope, mapper, &elements, "a `fold_by` mapper")?;
    let keys = apply_key_fn(scope, key, &elements, "a `fold_by` order key")?;
    if keys.len() != values.len() {
        return internal("a `fold_by`'s mapper and key disagree on the row count");
    }
    let arranged: Vec<Value> = arrangement(&keys)?
        .into_iter()
        .map(|i| values[i].clone())
        .collect();
    let Some((first, rest)) = arranged.split_first() else {
        // A group arises from rows and is never empty, so the checker's
        // total result holds; reaching here means that invariant broke.
        return internal("`fold_by` over an empty bag");
    };
    if let ExprKind::Combiner(raw) = &combiner.kind {
        if raw == "+"
            && let Some(sum) = int_sum(&arranged).or_else(|| real_sum(&arranged))
        {
            return Ok(RtVal::V(sum));
        }
        let mut acc = first.clone();
        for v in rest {
            acc = combine(raw, acc, v.clone())?;
        }
        return Ok(RtVal::V(acc));
    }
    // A function: `|acc| |x| e`, applied by binding both parameters.
    let ExprKind::Lambda { params, body, .. } = &combiner.kind else {
        return internal("a `fold_by` combiner that is not a lambda");
    };
    let (
        [acc_name],
        ExprKind::Lambda {
            params: inner,
            body,
            ..
        },
    ) = (&params[..], &body.kind)
    else {
        return internal("a `fold_by` combiner that does not take two arguments");
    };
    let [x_name] = &inner[..] else {
        return internal("a `fold_by` combiner that does not take two arguments");
    };
    let mut inner_scope = scope.clone();
    let mut acc = first.clone();
    for v in rest {
        inner_scope.insert(acc_name.name.clone(), RtVal::V(acc));
        inner_scope.insert(x_name.name.clone(), RtVal::V(v.clone()));
        acc = match eval_scalar(&inner_scope, body)? {
            RtVal::V(next) => next,
            _ => return internal("a `fold_by` combiner that did not produce a value"),
        };
    }
    Ok(RtVal::V(acc))
}

/// `map_ranked` (ADR 0071): map each element `e` to `f below through e`,
/// where `below` sums the weights of the elements whose key is strictly
/// less than `e`'s and `through` those whose key is at most `e`'s.
///
/// One sort, then one walk over runs of equal keys: every peer of a run gets
/// the same `below` (the weight before the run) and `through` (the weight to
/// its end), so the sort's order among peers is unobservable and stability
/// is not relied on (`Mensura.rankedList_arrange_eq`).  The results are
/// written back at each element's input position, as a scan's are.  An
/// `int` sum accumulates in 128 bits and a `real` one exactly, rounded at
/// each run's boundaries (ADR 0060, ADR 0062), so both are functions of the
/// multiset.  The mapper's element-invariant subexpressions are hoisted, as
/// `map`'s are.
pub(super) fn eval_map_ranked(
    scope: &Scope,
    weight: &Expr,
    mapper: &Expr,
    key: &Expr,
    bag: &Expr,
) -> Result<RtVal, EvalError> {
    let elements = mapper_elements(scope, bag)?;
    let weights = apply_row_fn(scope, weight, &elements, "a `map_ranked` weight")?;
    let keys = apply_key_fn(scope, key, &elements, "a `map_ranked` order key")?;
    let n = elements.len();
    if weights.len() != n || keys.len() != n {
        return internal("a `map_ranked`'s weight and key disagree on the row count");
    }
    let perm = arrangement(&keys)?;
    // The runs of equal keys along the arrangement, as half-open ranges.
    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for i in 1..=n {
        let ends = i == n || {
            work::tick(1);
            compare_keys(&keys[perm[start]], &keys[perm[i]])?.is_ne()
        };
        if ends {
            runs.push((start, i));
            start = i;
        }
    }
    let (below, through) = ranked_sums(&weights, &perm, &runs)?;
    // The mapper: `|below| |through| |e| body`, curried.
    let ExprKind::Lambda { params, body, .. } = &mapper.kind else {
        return internal("a `map_ranked` mapper that is not a lambda");
    };
    let ([b_name], ExprKind::Lambda { params, body, .. }) = (&params[..], &body.kind) else {
        return internal("a `map_ranked` mapper that does not take three arguments");
    };
    let ([t_name], ExprKind::Lambda { params, body, .. }) = (&params[..], &body.kind) else {
        return internal("a `map_ranked` mapper that does not take three arguments");
    };
    let [e_name] = &params[..] else {
        return internal("a `map_ranked` mapper that does not take three arguments");
    };
    let mut inner = scope.clone();
    let mut hoisted = Vec::new();
    let mut body = if n == 0 {
        body.as_ref().clone()
    } else {
        let bound = BTreeSet::from([
            b_name.name.clone(),
            t_name.name.clone(),
            e_name.name.clone(),
        ]);
        hoist_invariants(body, &bound, false, &mut hoisted)
    };
    for lifted in hoisted {
        match eval_scalar(&inner, &lifted.expr) {
            Ok(value) => {
                inner.insert(lifted.name, value);
            }
            Err(_) if lifted.conditional => restore(&mut body, &lifted.name, &lifted.expr),
            Err(e) => return Err(e),
        }
    }
    work::tick(n as u64);
    let mut out = vec![Value::Missing; n];
    for (i, element) in elements.into_iter().enumerate() {
        inner.insert(b_name.name.clone(), RtVal::V(below[i].clone()));
        inner.insert(t_name.name.clone(), RtVal::V(through[i].clone()));
        inner.insert(e_name.name.clone(), element);
        out[i] = match eval_scalar(&inner, &body)? {
            RtVal::V(v) => v,
            _ => return internal("a `map_ranked` mapper that did not produce a value"),
        };
    }
    Ok(RtVal::Bag(out))
}

/// Each element's `below` and `through`, by input position, from the weights
/// summed run by run along the arrangement.
fn ranked_sums(
    weights: &[Value],
    perm: &[usize],
    runs: &[(usize, usize)],
) -> Result<(Vec<Value>, Vec<Value>), EvalError> {
    let n = weights.len();
    let mut below = vec![Value::Missing; n];
    let mut through = vec![Value::Missing; n];
    let mut assign = |lo: usize, hi: usize, b: Value, t: Value| {
        for &row in &perm[lo..hi] {
            below[row] = b.clone();
            through[row] = t.clone();
        }
    };
    if weights.iter().all(|v| matches!(v, Value::Int(_))) {
        let mut acc: i128 = 0;
        for &(lo, hi) in runs {
            let b = int_of(acc);
            for &row in &perm[lo..hi] {
                let Value::Int(x) = weights[row] else {
                    unreachable!("checked above");
                };
                acc += i128::from(x);
            }
            assign(lo, hi, b, int_of(acc));
        }
    } else if weights.iter().all(|v| matches!(v, Value::Real(_))) {
        let mut acc = ExactSum::new();
        for &(lo, hi) in runs {
            let b = real_of(&acc);
            for &row in &perm[lo..hi] {
                let Value::Real(x) = weights[row] else {
                    unreachable!("checked above");
                };
                acc.add(x);
            }
            assign(lo, hi, b, real_of(&acc));
        }
    } else {
        // An unrepresentable weight among numbers: `+` absorbs it, so every
        // sum that includes it is unrepresentable (ADR 0060).
        let Some(first) = weights.first() else {
            return Ok((below, through));
        };
        let mut acc = identity_of("+", first).unwrap_or(Value::Int(0));
        for &(lo, hi) in runs {
            let b = acc.clone();
            for &row in &perm[lo..hi] {
                acc = combine("+", acc, weights[row].clone())?;
            }
            assign(lo, hi, b, acc.clone());
        }
    }
    Ok((below, through))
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
    work::tick(elements.len() as u64);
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

/// The combiner's identity at the sample's domain, for `prescan`'s first
/// position (whose prefix is empty).
///
/// Derived from a sample element rather than from a type, because the runtime
/// does not carry a `ColumnType` here; a dimensioned real is just a real, and
/// its identity is `0.0` at any dimension.  An identity-free combiner returns
/// `Value::Missing`, which the checker has already reflected by typing the
/// column optional (`type_scan`'s matrix), so this is not a silent widening.
pub(super) fn identity_of(op: &str, sample: &Value) -> Result<Value, EvalError> {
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
