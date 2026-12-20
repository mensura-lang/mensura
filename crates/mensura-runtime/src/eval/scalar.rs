//! Scalar expressions: values, operators, and applications of value
//! functions.

use std::collections::{BTreeMap, BTreeSet};

use mensura_syntax::{BinOp, Expr, ExprKind, Marker, Presence, Stmt, UnOp, flatten_app};
use mensura_types::ColumnType;

use crate::temporal;
use crate::value::Value;

use super::cast::{cast_spec, cast_value};
use super::fold::{eval_fold, eval_fold_by, eval_map_ranked, eval_scan, hoist_invariants, restore};
use super::{EvalError, RtVal, Scope, err, internal, unattributable};

/// Evaluate a scalar expression to a single [`Value`].
fn eval_value(scope: &Scope, expr: &Expr) -> Result<Value, EvalError> {
    match eval_scalar(scope, expr)? {
        RtVal::V(v) => Ok(v),
        RtVal::Bag(_) => internal("expected a single value, found a bag"),
        RtVal::Rec(_) => internal("expected a single value, found a row"),
    }
}

/// Evaluate a boolean expression (an `if` condition, a predicate).
///
/// A condition that shapes a table (a filter, a split) needs a concrete
/// answer, so an unrepresentable one cannot be carried by any single
/// output (ADR 0060 decision 3).
pub(super) fn eval_bool(scope: &Scope, expr: &Expr) -> Result<bool, EvalError> {
    match eval_value(scope, expr)? {
        Value::Bool(b) => Ok(b),
        Value::Unrepresentable(reason) => unattributable(&reason),
        _ => internal("condition did not evaluate to a boolean"),
    }
}

/// Evaluate a scalar expression (`docs/language/06-expressions.md`) over the
/// lambda scope.  The checker has enforced the domain rules, so each
/// operator is implemented only on the variants it can meet.
pub(super) fn eval_scalar(scope: &Scope, expr: &Expr) -> Result<RtVal, EvalError> {
    match &expr.kind {
        ExprKind::Int(i) => Ok(RtVal::V(Value::Int(*i))),
        ExprKind::Float(f) => Ok(RtVal::V(Value::Real(*f))),
        ExprKind::Str(s) => Ok(RtVal::V(Value::Text(s.clone()))),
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
        // ADR 0056 decision 9.
        ExprKind::Marker(Marker::Missing, _) => Ok(RtVal::V(Value::Missing)),
        // A reason is compile-time only (ADR 0079 decision 6).
        ExprKind::Marker(Marker::Invalid, _) => Ok(RtVal::V(Value::Invalid)),
        // Each test asks about one state (ADR 0056 decision 4): a failed
        // value is not missing, and a missing one is not invalid.
        ExprKind::Presence(base, presence) => {
            let value = eval_value(scope, base)?;
            if let Value::Unrepresentable(_) = value {
                return Ok(RtVal::V(value));
            }
            Ok(RtVal::V(Value::Bool(match presence {
                Presence::Missing => matches!(value, Value::Missing),
                Presence::Invalid => matches!(value, Value::Invalid),
            })))
        }
        // An unrepresentable condition leaves the value unrepresentable
        // (ADR 0060 decision 1); only a table-shaping condition needs more.
        ExprKind::If { cond, then, els } => match eval_value(scope, cond)? {
            Value::Bool(true) => eval_scalar(scope, then),
            Value::Bool(false) => eval_scalar(scope, els),
            v @ Value::Unrepresentable(_) => Ok(RtVal::V(v)),
            _ => internal("condition did not evaluate to a boolean"),
        },
        ExprKind::App(..) => {
            let (head, args) = flatten_app(expr);
            apply_value_fn(scope, head, &args)
        }
        ExprKind::Block(_) => {
            let (inner, tail) = bind_block(scope, expr)?;
            eval_scalar(&inner, tail)
        }
        _ => internal("expression form the checker should have rejected"),
    }
}

/// A block's bindings evaluated into a copy of `scope`, each once, in
/// order, and its result expression (ADR 0072).  Nested blocks are peeled
/// too; anything else comes back unchanged with the scope as it was.
pub(super) fn bind_block<'e>(
    scope: &Scope,
    expr: &'e Expr,
) -> Result<(Scope, &'e Expr), EvalError> {
    let mut inner = scope.clone();
    let mut e = expr;
    while let ExprKind::Block(block) = &e.kind {
        let Some((Stmt::Expr(tail), lets)) = block.stmts.split_last() else {
            return internal("a block with no result (the checker rejects this)");
        };
        for stmt in lets {
            let Stmt::Let { name, value, .. } = stmt else {
                return internal("a block statement the checker should have rejected");
            };
            let v = eval_scalar(&inner, value)?;
            inner.insert(name.name.clone(), v);
        }
        e = tail;
    }
    Ok((inner, e))
}

/// The elements a mapper is applied over, one binding per element.
///
/// Over a projected bag the element is a value; over the fiber itself it is a
/// *row* (ADR 0031, Decisions 1 and 4).  The group is stored columnar, so the
/// row case transposes here: this is the one place the two representations
/// actually differ, and it is why `map_bags` records where a row-major
/// executor would matter.
pub(super) fn mapper_elements(scope: &Scope, bag: &Expr) -> Result<Vec<RtVal>, EvalError> {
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
pub(super) fn eval_mapped(
    scope: &Scope,
    mapper: &Expr,
    bag: &Expr,
) -> Result<Vec<Value>, EvalError> {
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
    super::work::tick(elements.len() as u64);
    for element in elements {
        inner.insert(param.name.clone(), element);
        match eval_scalar(&inner, &body)? {
            RtVal::V(v) => out.push(v),
            _ => return internal("a mapper that did not produce a value"),
        }
    }
    Ok(out)
}

/// The result type of a lowered `parse` bracket: a scalar type's name, or
/// an enum's name followed by `ordered` or `unordered` and its variants.
fn parse_target(targs: &[mensura_syntax::TypeArg]) -> Option<ColumnType> {
    let mut names = targs.iter().map(|t| t.ty.named().map(|n| n.name.as_str()));
    let ty = match names.next()?? {
        "int" => ColumnType::Int,
        "real" => ColumnType::Real,
        "bool" => ColumnType::Bool,
        "date" => ColumnType::Date,
        "instant" => ColumnType::Instant,
        "datetime" => ColumnType::DateTime,
        "text" => ColumnType::Text,
        name => ColumnType::Enum {
            name: name.to_string(),
            ordered: names.next()?? == "ordered",
            variants: names
                .map(|v| v.map(str::to_string))
                .collect::<Option<_>>()?,
        },
    };
    Some(ty)
}

/// The fields of a lowered record-form `parse` bracket (ADR 0057 decision
/// 3): each field entry, read with the plain entries after it as one
/// [`parse_target`].  `None` for a bracket with no field entry.
fn parse_fields(targs: &[mensura_syntax::TypeArg]) -> Option<Vec<(String, ColumnType)>> {
    let starts: Vec<usize> = (0..targs.len())
        .filter(|&i| targs[i].field.is_some())
        .collect();
    if starts.first() != Some(&0) {
        return None;
    }
    let mut out = Vec::with_capacity(starts.len());
    for (n, &i) in starts.iter().enumerate() {
        let end = starts.get(n + 1).copied().unwrap_or(targs.len());
        let field = targs[i].field.as_ref()?.name.clone();
        out.push((field, parse_target(&targs[i..end])?));
    }
    Some(out)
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
    // `parse[T!] t s` (ADR 0068): the bracket names the type, lowered with
    // an enum's variants when `T` is one.
    if let ExprKind::TypeApp {
        head: h,
        args: targs,
    } = &head.kind
        && h.name == "parse"
    {
        let [template, text] = args else {
            return internal("`parse` expects a template and a text");
        };
        let ExprKind::Str(template) = &template.kind else {
            return internal("`parse` with a template that is not a literal");
        };
        // The record form (ADR 0057 decision 2): one failable value per
        // field entry.
        if targs.iter().any(|a| a.field.is_some()) {
            let Some(fields) = parse_fields(targs) else {
                return internal("`parse` with a bracket the checker should have rejected");
            };
            let text = eval_value(scope, text)?;
            let record = crate::scalar::parse_record(template, &fields, text)?;
            return Ok(RtVal::Rec(
                record.into_iter().map(|(f, v)| (f, RtVal::V(v))).collect(),
            ));
        }
        let Some(target) = parse_target(targs) else {
            return internal("`parse` with a bracket the checker should have rejected");
        };
        let text = eval_value(scope, text)?;
        return Ok(RtVal::V(crate::scalar::parse_value(
            template, &target, text,
        )?));
    }
    let ExprKind::Name(name) = &head.kind else {
        return internal("application of a non-name");
    };
    // The reduction primitives take more than one argument (ADR 0031,
    // Decision 11); the checker has already saturated them, so an arity
    // mismatch here is internal.
    match name.as_str() {
        // `try e` (ADR 0060 decision 2): an unrepresentable result anywhere
        // in `e` is a failed value.
        "try" => {
            let [arg] = args else {
                return internal("`try` expects one argument");
            };
            return match eval_scalar(scope, arg)? {
                RtVal::V(Value::Unrepresentable(_)) => Ok(RtVal::V(Value::Invalid)),
                RtVal::V(v) => Ok(RtVal::V(v)),
                _ => internal("`try` applied to a bag or a record"),
            };
        }
        "format" => {
            let [template, value] = args else {
                return internal("`format` expects a template and a value");
            };
            let ExprKind::Str(template) = &template.kind else {
                return internal("`format` with a template that is not a literal");
            };
            // The named form reads its fields from a record (ADR 0057
            // decision 2); the checker vetted that each is a value.
            return Ok(RtVal::V(match eval_scalar(scope, value)? {
                RtVal::V(value) => crate::scalar::format_value(template, value)?,
                RtVal::Rec(fields) => {
                    let values = fields
                        .into_iter()
                        .filter_map(|(name, v)| match v {
                            RtVal::V(v) => Some((name, v)),
                            _ => None,
                        })
                        .collect();
                    crate::scalar::format_record(template, &values)?
                }
                RtVal::Bag(_) => return internal("`format` of a bag"),
            }));
        }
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
        "fold_by" => {
            let [combiner, mapper, key, bag] = args else {
                return internal("`fold_by` expects a combiner, a mapper, a key, and a bag");
            };
            return eval_fold_by(scope, combiner, mapper, key, bag);
        }
        "map_ranked" => {
            let [weight, mapper, key, bag] = args else {
                return internal("`map_ranked` expects a weight, a mapper, a key, and a bag");
            };
            return eval_map_ranked(scope, weight, mapper, key, bag);
        }
        "map" => {
            let [mapper, bag] = args else {
                return internal("`map` expects a mapper and a bag");
            };
            return Ok(RtVal::Bag(eval_mapped(scope, mapper, bag)?));
        }
        // A bundled module's primitive (ADR 0061): only those have
        // reserved names.
        name if mensura_syntax::is_reserved(name) => {
            let mut values = Vec::with_capacity(args.len());
            for arg in args {
                values.push(eval_value(scope, arg)?);
            }
            return Ok(RtVal::V(apply_math(name, &values)?));
        }
        _ => {}
    }
    let [arg] = args else {
        return internal(format!("`{name}` expects one argument"));
    };
    // `desc` is transparent at the value level: the direction it marks is read
    // off the key's syntax by `eval_key`, so evaluating it yields the
    // underlying value unchanged.  Keeping the marker out of `Value` is what
    // stops an order annotation from reaching storage.
    if name == "desc" {
        return eval_scalar(scope, arg);
    }
    internal(format!("`{name}` applied to an unsupported value"))
}

/// A `math`, `calendar`, or `unicode` primitive (ADR 0061) on evaluated
/// arguments.  The markers lift as for an operator, an unrepresentable
/// argument first (ADR 0060), then a failed one, then a missing one; the
/// values follow the shared semantics of `mensura_types`, so a const and a
/// computed value agree.
fn apply_math(name: &str, args: &[Value]) -> Result<Value, EvalError> {
    use mensura_types::math::{self, Outcome};
    use mensura_types::{calendar, text, zones};
    let date = |o: Outcome<String>| match o {
        Outcome::Value(d) => Value::Date(d),
        Outcome::Undefined(_) => Value::Invalid,
        Outcome::Unrepresentable(reason) => Value::unrepresentable(reason),
    };
    if let Some(v) = args.iter().find(|v| matches!(v, Value::Unrepresentable(_))) {
        return Ok(v.clone());
    }
    if args.iter().any(|v| matches!(v, Value::Invalid)) {
        return Ok(Value::Invalid);
    }
    if args.iter().any(|v| matches!(v, Value::Missing)) {
        return Ok(Value::Missing);
    }
    let real = |o: Outcome<f64>| match o {
        Outcome::Value(x) => Value::Real(x),
        Outcome::Undefined(_) => Value::Invalid,
        Outcome::Unrepresentable(reason) => Value::unrepresentable(reason),
    };
    let int = |o: Outcome<i64>| match o {
        Outcome::Value(n) => Value::Int(n),
        Outcome::Undefined(_) => Value::Invalid,
        Outcome::Unrepresentable(reason) => Value::unrepresentable(reason),
    };
    Ok(match (name, args) {
        ("__abs", [Value::Int(n)]) => int(math::abs_int(*n)),
        ("__abs", [Value::Real(x)]) => Value::Real(math::abs_real(*x)),
        ("__sqrt", [Value::Real(x)]) => real(math::sqrt(*x)),
        ("__exp", [Value::Real(x)]) => real(math::exp(*x)),
        ("__ln", [Value::Real(x)]) => real(math::ln(*x)),
        ("__div", [Value::Int(a), Value::Int(b)]) => int(math::div(*a, *b)),
        ("__mod", [Value::Int(a), Value::Int(b)]) => int(math::modulo(*a, *b)),
        ("__round", [Value::Int(n), Value::Real(x)]) => {
            real(math::round(*n, *x, math::Ties::AwayFromZero))
        }
        ("__round_even", [Value::Int(n), Value::Real(x)]) => {
            real(math::round(*n, *x, math::Ties::ToEven))
        }
        ("__year" | "__month" | "__day", [Value::Date(d)]) => {
            let (y, m, dd) = calendar::parts(d).map_err(EvalError::from)?;
            Value::Int(match name {
                "__year" => y,
                "__month" => m,
                _ => dd,
            })
        }
        ("__add_days", [Value::Int(n), Value::Date(d)]) => {
            date(calendar::add_days(*n, d).map_err(EvalError::from)?)
        }
        ("__add_months", [Value::Int(n), Value::Date(d)]) => {
            date(calendar::add_months(*n, d).map_err(EvalError::from)?)
        }
        ("__date_in", [Value::Text(zone), Value::Instant(t)]) => date_in(zone, t)?,
        ("__hour" | "__minute" | "__second" | "__date_of", [Value::DateTime(dt)]) => {
            let (h, m, s, day) = calendar::clock_parts(dt).map_err(EvalError::from)?;
            match name {
                "__hour" => Value::Int(h),
                "__minute" => Value::Int(m),
                "__second" => Value::Int(s),
                _ => Value::Date(day),
            }
        }
        ("__days_between", [Value::Date(a), Value::Date(b)]) => {
            Value::Int(calendar::days_between(a, b).map_err(EvalError::from)?)
        }
        ("__datetime_in", [Value::Text(zone), Value::Instant(t)]) => {
            match zones::datetime_in(zone, t).map_err(EvalError::from)? {
                Outcome::Value(v) => Value::DateTime(v),
                Outcome::Undefined(_) => Value::Invalid,
                Outcome::Unrepresentable(reason) => Value::unrepresentable(reason),
            }
        }
        ("__instant_in", [Value::Text(zone), Value::DateTime(dt)]) => {
            match zones::instant_in(zone, dt).map_err(EvalError::from)? {
                Outcome::Value(v) => Value::Instant(v),
                Outcome::Undefined(_) => Value::Invalid,
                Outcome::Unrepresentable(reason) => Value::unrepresentable(reason),
            }
        }
        ("__lower", [Value::Text(x)]) => Value::Text(text::lower(x)),
        ("__upper", [Value::Text(x)]) => Value::Text(text::upper(x)),
        ("__trim", [Value::Text(x)]) => Value::Text(text::trim(x)),
        ("__contains", [Value::Text(n), Value::Text(x)]) => Value::Bool(text::contains(n, x)),
        ("__starts_with", [Value::Text(n), Value::Text(x)]) => Value::Bool(text::starts_with(n, x)),
        ("__ends_with", [Value::Text(n), Value::Text(x)]) => Value::Bool(text::ends_with(n, x)),
        ("__byte_length", [Value::Text(x)]) => Value::Int(text::byte_length(x)),
        ("__code_points", [Value::Text(x)]) => Value::Int(text::code_points(x)),
        ("__join", [Value::Text(s), Value::Text(a), Value::Text(b)]) => {
            Value::Text(text::join(s, a, b))
        }
        _ => return internal(format!("`{name}` applied to values the checker rejects")),
    })
}

/// `calendar.date_in zone t` (ADR 0061 decision 8): the civil date at `t`
/// in an IANA zone.  The zone comes from the database bundled with the
/// toolchain (`jiff-tzdb`), never the machine's, so the answer is the same
/// everywhere; an unknown zone is invalid, and a date outside years
/// 0001-9999 unrepresentable.
fn date_in(zone: &str, instant: &str) -> Result<Value, EvalError> {
    let Some((canonical, tzif)) = mensura_types::zones::lookup(zone) else {
        return Ok(Value::Invalid);
    };
    let tz = jiff::tz::TimeZone::tzif(canonical, tzif).map_err(|e| {
        EvalError::from(format!("the bundled zone `{canonical}` is unreadable: {e}"))
    })?;
    let ms = mensura_syntax::temporal::instant_to_ms(instant).map_err(EvalError::from)?;
    let ts = jiff::Timestamp::from_millisecond(ms)
        .map_err(|e| EvalError::from(format!("instant out of range: {e}")))?;
    let civil = tz.to_datetime(ts).date();
    let (y, m, d) = (
        i64::from(civil.year()),
        i64::from(civil.month()),
        i64::from(civil.day()),
    );
    Ok(match mensura_syntax::temporal::civil_date(y, m, d) {
        Some(s) => Value::Date(s),
        None => Value::unrepresentable(
            "`calendar.date_in` leaves the representable dates (years 0001-9999)",
        ),
    })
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
        // Absence absorbs through the unary operators too (ADR 0039), and
        // so does failure (ADR 0056).
        // And an unrepresentable value before either (ADR 0060).
        (_, v @ Value::Unrepresentable(_)) => v,
        (_, Value::Missing) => Value::Missing,
        (_, Value::Invalid) => Value::Invalid,
        (UnOp::Not, Value::Bool(b)) => Value::Bool(!b),
        (UnOp::Neg, Value::Int(i)) => match i.checked_neg() {
            Some(n) => Value::Int(n),
            None => Value::unrepresentable("integer overflow in negation"),
        },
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
    //
    // Failure lifts the same way and wins over absence (ADR 0056
    // decision 2): failed when any operand failed, otherwise missing when
    // any is missing.  `!!` is its discharge.
    //
    // An unrepresentable operand wins over both, for every operator, the
    // discharges included: only `try` handles it (ADR 0060 decision 2),
    // and both operands are evaluated, so it surfaces even from the side
    // a discharge would have discarded.
    for v in [&a, &b] {
        if let Value::Unrepresentable(_) = v {
            return Ok(RtVal::V(v.clone()));
        }
    }
    if !matches!(op, BinOp::Coalesce | BinOp::Recover) {
        if matches!(a, Value::Invalid) || matches!(b, Value::Invalid) {
            return Ok(RtVal::V(Value::Invalid));
        }
        if matches!(a, Value::Missing) || matches!(b, Value::Missing) {
            return Ok(RtVal::V(Value::Missing));
        }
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
        // A failed left operand is neither: `??` leaves it failed.
        BinOp::Coalesce => {
            if matches!(a, Value::Missing) {
                b
            } else {
                a
            }
        }
        // `!!` (ADR 0056 decision 3): the value unless it failed, the
        // default then.  It leaves an absence absent.
        BinOp::Recover => {
            if matches!(a, Value::Invalid) {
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
        (Value::Text(x), Value::Text(y)) => Ok(x == y),
        (Value::Date(x), Value::Date(y)) => Ok(x == y),
        // Sound because an instant is an exact point on the millisecond
        // grid, in one normalized encoding (ADR 0036).
        (Value::Instant(x), Value::Instant(y)) => Ok(x == y),
        (Value::DateTime(x), Value::DateTime(y)) => Ok(x == y),
        (Value::Enum(x), Value::Enum(y)) => Ok(x == y),
        (Value::Enum(x), Value::Text(y)) | (Value::Text(x), Value::Enum(y)) => Ok(x == y),
        (Value::OrderedEnum(x), Value::OrderedEnum(y)) => Ok(x.text() == y.text()),
        (Value::OrderedEnum(x), Value::Text(y) | Value::Enum(y))
        | (Value::Text(y) | Value::Enum(y), Value::OrderedEnum(x)) => Ok(x.text() == y),
        _ => internal("`==` on values the checker should have rejected"),
    }
}

/// Ordering on orderable domains: `int`, `real`, the temporal points
/// `date` and `instant` (both normalized to fixed-width text, so
/// lexicographic order is chronological order, ADR 0036 decision 7), and an
/// ordered enum, by declaration position and never by text (ADR 0055
/// decision 4).  A string literal facing an ordered enum, which the checker
/// validated against the variants, is ranked in that enum.
pub(super) fn compare(a: &Value, b: &Value) -> Result<std::cmp::Ordering, EvalError> {
    // An order needs concrete values (ADR 0060 decision 3).
    for v in [a, b] {
        if let Value::Unrepresentable(reason) = v {
            return unattributable(reason);
        }
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(y)),
        (Value::Real(x), Value::Real(y)) => match x.partial_cmp(y) {
            Some(ord) => Ok(ord),
            None => err("comparison with a NaN value"),
        },
        // An integer literal beside a `real` reads as one (ADR 0074
        // decision 1).
        (Value::Int(x), Value::Real(_)) => compare(&Value::Real(*x as f64), b),
        (Value::Real(_), Value::Int(y)) => compare(a, &Value::Real(*y as f64)),
        (Value::Date(x), Value::Date(y)) => Ok(x.cmp(y)),
        (Value::Instant(x), Value::Instant(y)) => Ok(x.cmp(y)),
        // Fixed-width too (ADR 0073), so the text order is the clock's.
        (Value::DateTime(x), Value::DateTime(y)) => Ok(x.cmp(y)),
        (Value::OrderedEnum(x), Value::OrderedEnum(y)) => Ok(x.rank().cmp(&y.rank())),
        (Value::OrderedEnum(x), Value::Text(lit)) => match x.sibling(lit) {
            Some(y) => Ok(x.rank().cmp(&y.rank())),
            None => internal(format!("`{lit}` is not a variant of an ordered enum")),
        },
        (Value::Text(_), Value::OrderedEnum(_)) => compare(b, a).map(std::cmp::Ordering::reverse),
        _ => internal("comparison on values the checker should have rejected"),
    }
}

/// A string literal operand of `<<`/`>>` facing an ordered enum takes that
/// enum's type, so the result is the enum whichever side it returns.
fn rank_literal_against(lit: Value, other: &Value) -> Value {
    match (&lit, other) {
        (Value::Text(s), Value::OrderedEnum(e)) => match e.sibling(s) {
            Some(ranked) => Value::OrderedEnum(ranked),
            None => lit,
        },
        _ => lit,
    }
}

/// Whether `x op y` has no real value: a zero divisor, zero to a negative
/// power, or a negative base to a fractional power.  The checker folds
/// with the same rule, so the two agree on what fails.
fn undefined(op: BinOp, x: f64, y: f64) -> bool {
    mensura_types::undefined_reason(op, x, y).is_some()
}

/// A real result, which is always finite (issue #134): what IEEE would make
/// `NaN` or an infinity is invalid where the operation is undefined and
/// unrepresentable where it overflows.
fn finite(op: BinOp, x: f64, y: f64, result: f64) -> Value {
    if result.is_finite() {
        Value::Real(result)
    } else if undefined(op, x, y) {
        // The data made the operation undefined, which the checker typed
        // as `real!` (ADR 0056 decision 6).
        Value::Invalid
    } else {
        // The answer exists but is too large (ADR 0060 decision 1).
        Value::unrepresentable(mensura_types::non_finite_reason(op, x, y, result))
    }
}

/// The name of an arithmetic operator, for a reason.
fn op_symbol(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Pow => "^",
        _ => "an operator",
    }
}

/// Arithmetic on matching numeric domains (ADR 0014); `^` on ints requires
/// a non-negative exponent.  `/` is true division, reading an `int`
/// operand as a `real`, and an integer literal beside a `real` reads as
/// one (ADR 0074).  A result outside its type's range is unrepresentable
/// (ADR 0060 decision 1).
pub(super) fn arithmetic(op: BinOp, a: Value, b: Value) -> Result<Value, EvalError> {
    let as_real = |v: Value| match v {
        Value::Int(i) => Value::Real(i as f64),
        v => v,
    };
    match (a, b) {
        (v @ Value::Unrepresentable(_), _) | (_, v @ Value::Unrepresentable(_)) => Ok(v),
        (a @ Value::Int(_), b @ (Value::Int(_) | Value::Real(_))) if op == BinOp::Div => {
            arithmetic(op, as_real(a), as_real(b))
        }
        (a @ Value::Real(_), b @ Value::Int(_)) if op != BinOp::Pow => {
            arithmetic(op, a, as_real(b))
        }
        (a @ Value::Int(_), b @ Value::Real(_)) if op != BinOp::Pow => {
            arithmetic(op, as_real(a), b)
        }
        (Value::Int(x), Value::Int(y)) => {
            let out = match op {
                BinOp::Add => x.checked_add(y),
                BinOp::Sub => x.checked_sub(y),
                BinOp::Mul => x.checked_mul(y),
                // `int ^ -n` has no `int` answer.
                BinOp::Pow => u32::try_from(y).ok().and_then(|exp| x.checked_pow(exp)),
                BinOp::Div => unreachable!("`/` reads its ints as reals above"),
                _ => unreachable!(),
            };
            Ok(match out {
                Some(v) => Value::Int(v),
                None if op == BinOp::Pow && y < 0 => {
                    Value::unrepresentable("`^` on ints with a negative exponent")
                }
                None => Value::unrepresentable(format!("integer overflow in `{}`", op_symbol(op))),
            })
        }
        (Value::Real(x), Value::Real(y)) => Ok(finite(
            op,
            x,
            y,
            match op {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div => x / y,
                BinOp::Pow => x.powf(y),
                _ => unreachable!(),
            },
        )),
        // A dimensioned base raised to an integer-literal exponent
        // (`r.x ^ 2`, ADR 0026): the only place the checker admits a mixed
        // `real`/`int` pair.
        (Value::Real(x), Value::Int(y)) if op == BinOp::Pow => Ok(match i32::try_from(y) {
            Ok(exp) => finite(op, x, y as f64, x.powi(exp)),
            Err(_) => Value::unrepresentable("`^` exponent out of range"),
        }),
        // The torsor difference (ADR 0036 decision 4): `instant - instant`
        // is a `time[real]`, computed as an exact integer millisecond count
        // and converted *once* to the normalized seconds magnitude
        // (decision 6), never accumulated in floating point.
        (Value::Instant(x), Value::Instant(y)) if op == BinOp::Sub => {
            let xm = temporal::instant_to_ms(&x).map_err(EvalError::from)?;
            let ym = temporal::instant_to_ms(&y).map_err(EvalError::from)?;
            Ok(Value::Real((xm - ym) as f64 / 1000.0))
        }
        // Torsor translation: `instant +/- time[real]`, exact or
        // unrepresentable (ADR 0036 decision 6, ADR 0060 decision 1): the
        // duration must be a whole number of milliseconds, and the result
        // must stay in the representable range.
        (Value::Instant(t), Value::Real(d)) if matches!(op, BinOp::Add | BinOp::Sub) => {
            let ms = match temporal::whole_milliseconds(d) {
                Ok(ms) => ms,
                Err(reason) => return Ok(Value::unrepresentable(reason)),
            };
            let base = temporal::instant_to_ms(&t).map_err(EvalError::from)?;
            let moved = match op {
                BinOp::Add => base.checked_add(ms),
                BinOp::Sub => base.checked_sub(ms),
                _ => unreachable!(),
            };
            let Some(moved) = moved else {
                return Ok(Value::unrepresentable(
                    "translation overflows the millisecond grid",
                ));
            };
            Ok(match temporal::ms_to_instant(moved) {
                Ok(i) => Value::Instant(i),
                Err(reason) => Value::unrepresentable(reason),
            })
        }
        _ => internal("arithmetic on values the checker should have rejected"),
    }
}
