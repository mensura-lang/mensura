//! Constant lowering: substitute const names in view bodies with their
//! evaluated literals, and beta-reduce const function applications
//! (`docs/language/12-modules-and-imports.md`, ADR 0030).
//!
//! Runs after type checking, on the [`crate::model::ViewPlan`] body the
//! runtime re-walks.  Every reference to a top-level const, an intrinsic
//! base unit, or an imported module member is replaced by a literal node
//! carrying the original span, and every application of a const function
//! is replaced by its substituted body (`add1 r.x` becomes `r.x + 1`), so
//! the runtime evaluator never sees a const name or a function.  This is
//! sound and total because only a const binding can create a function
//! (ADR 0030, Decision 5), so every closure at every call site is
//! statically known.  Only the positions the runtime actually evaluates
//! are rewritten: lambda bodies (and the value expressions inside them),
//! and an op's **value** arguments (`window`'s extents, ADR 0037
//! decision 3).  Op selector arguments (column and source names), op
//! blocks (`assume`, a runtime identity), and
//! builtin spine heads (`fold`, `cast[real]`, the pipeline ops) are left
//! untouched, mirroring how the checker resolves those positions.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mensura_syntax::{BinOp, Block, Expr, ExprKind, Stmt};

use crate::adapt::SpanKey;
use crate::consts::{Closure, ConstValue};
use crate::model::ColumnType;
use crate::modules::ModuleEnv;

/// The substitution: const names and module members to literal nodes, and
/// const function names to their closures (ADR 0030).
///
/// A module's *function* members are keyed in `closures` by their qualified
/// name (`bag.max`), so a qualified call reduces through exactly the same
/// machinery as an unqualified one (ADR 0031, Decision 8).  Keying by the
/// spelling works because a module name cannot be rebound: the resolver
/// rejects a `let` that collides with an import, so `bag.max` denotes the
/// module member at every site where it is not shadowed, and
/// [`spine_head_is_function`] checks the shadowing.
pub(crate) struct Subst {
    consts: BTreeMap<String, ExprKind>,
    modules: BTreeMap<String, BTreeMap<String, ExprKind>>,
    closures: BTreeMap<String, Arc<Closure>>,
    /// The program's enums by name, for `parse[E!]` ([`carry_enum_variants`]).
    enums: BTreeMap<String, ColumnType>,
    /// The integer literals the view's check read as `real`, rewritten
    /// in the program's own closures as they reduce (`crate::adapt`).
    adapted: BTreeSet<SpanKey>,
}

impl Subst {
    pub(crate) fn new(
        consts: &BTreeMap<String, ConstValue>,
        modules: &BTreeMap<String, &'static ModuleEnv>,
        enums: BTreeMap<String, ColumnType>,
    ) -> Subst {
        let mut all_consts: BTreeMap<String, ExprKind> = crate::units::BASE_UNITS
            .iter()
            .map(|u| (u.to_string(), ExprKind::Float(1.0)))
            .collect();
        let mut closures = BTreeMap::new();
        // A scalar binding folds to its literal; a function binding has no
        // literal and is recorded for beta-reduction at its application
        // sites instead (ADR 0030, Decision 5).
        for (n, v) in consts {
            match v {
                ConstValue::Closure(c) => {
                    closures.insert(n.clone(), c.clone());
                }
                _ => {
                    all_consts.extend(v.literal().map(|l| (n.clone(), l)));
                }
            }
        }
        // A module's scalar members fold to literals, exactly as before; its
        // *function* members join `closures` under their qualified name, so
        // `bag.max b.x` reduces like any other const-function call
        // (ADR 0031, Decision 8, which is what first makes this reachable).
        let mut module_scalars = BTreeMap::new();
        for (name, env) in modules {
            let mut members = BTreeMap::new();
            for (member, value) in &env.values {
                match value {
                    ConstValue::Closure(c) => {
                        closures.insert(format!("{name}.{member}"), c.clone());
                    }
                    _ => {
                        if let Some(lit) = value.literal() {
                            members.insert(member.clone(), lit);
                        }
                    }
                }
            }
            module_scalars.insert(name.clone(), members);
        }
        Subst {
            consts: all_consts,
            modules: module_scalars,
            closures,
            enums,
            adapted: BTreeSet::new(),
        }
    }

    /// This substitution for a view whose check read the literals at
    /// `adapted` as `real` (ADR 0074 decision 1).
    pub(crate) fn for_view(&self, adapted: BTreeSet<SpanKey>) -> Subst {
        Subst {
            consts: self.consts.clone(),
            modules: self.modules.clone(),
            closures: self.closures.clone(),
            enums: self.enums.clone(),
            adapted,
        }
    }
}

/// Lower one view body in place.  The literals the view's check read as
/// `real` are rewritten first, while every node is still the program's own.
pub(crate) fn lower_view_body(block: &mut Block, subst: &Subst) {
    crate::adapt::rewrite_block(block, &subst.adapted);
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Expr(value)
            | Stmt::Assert(value) => {
                lower_pipeline(value, subst);
            }
        }
    }
}

/// A pipeline-position expression: sources stay names; only operation
/// applications carry expressions to lower.
fn lower_pipeline(e: &mut Expr, s: &Subst) {
    match &mut e.kind {
        ExprKind::Tuple(items) => {
            for item in items {
                lower_pipeline(item, s);
            }
        }
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            lower_pipeline(lhs, s);
            lower_op(rhs, s);
        }
        ExprKind::App(..) => lower_op(e, s),
        _ => {}
    }
}

/// An operation application spine: the head and the selector/source/block
/// arguments stay; a lambda argument's body is a value expression the
/// runtime evaluates, so it is lowered.
fn lower_op(e: &mut Expr, s: &Subst) {
    if let ExprKind::App(f, arg) = &mut e.kind {
        lower_op(f, s);
        match &mut arg.kind {
            ExprKind::Lambda { params, body, .. } => {
                let mut env: Vec<Binding> = params
                    .iter()
                    .map(|p| Binding::Shadow(p.name.clone()))
                    .collect();
                let mut fresh = 0;
                reduce(body, s, &mut env, 0, &mut fresh);
            }
            // A **value** argument, the third kind of op argument after
            // selectors and blocks: `window`'s extents (ADR 0037 decision
            // 3) are const expressions the runtime evaluates, so their
            // const names must be substituted like any other value
            // position.  Left alone they would reach the evaluator as a
            // free `si.minute`, which has no runtime meaning.
            //
            // A bare `Name` is a selector (a column or a source) and a
            // `Block` is an op block (`assume`);
            // both are resolved by position and stay untouched, which is
            // what keeps this a no-op for every operation but `window`.
            ExprKind::Name(_) | ExprKind::Block(_) => {}
            _ => {
                let mut env: Vec<Binding> = Vec::new();
                let mut fresh = 0;
                reduce(arg, s, &mut env, 0, &mut fresh);
            }
        }
    }
}

/// One lexical entry during reduction: a name is either **shadowed** (bound
/// at runtime by a pipeline-lambda parameter, an inner lambda, or a block
/// `let`; never substituted) or **substituted** by an expression (a bound
/// const-function parameter or a captured value, ADR 0030).
enum Binding {
    Shadow(String),
    Subst(String, Expr),
}

impl Binding {
    fn name(&self) -> &str {
        match self {
            Binding::Shadow(n) | Binding::Subst(n, _) => n,
        }
    }
}

/// The reduction depth backstop.  The checker's own depth guard has
/// already accepted the program, so the chain terminates; past this cap
/// the spine is left unreduced (the runtime then reports it) rather than
/// recursing without bound.
const MAX_REDUCE_DEPTH: u32 = 512;

/// Rewrite a value expression in place: substitute const names and module
/// members with their literals, and beta-reduce const function
/// applications (ADR 0030, Decision 5).
fn reduce(e: &mut Expr, s: &Subst, env: &mut Vec<Binding>, depth: u32, fresh: &mut u32) {
    match &e.kind {
        ExprKind::Name(n) => {
            match env.iter().rev().find(|b| b.name() == n) {
                Some(Binding::Shadow(_)) => {}
                Some(Binding::Subst(_, x)) => {
                    // The payload was reduced before it was bound; do not
                    // re-reduce it.
                    *e = x.clone();
                }
                None => {
                    if let Some(kind) = s.consts.get(n) {
                        e.kind = kind.clone();
                    } else if let Some(c) = s.closures.get(n) {
                        // A function passed as an argument (`twice add3 x`)
                        // reifies to its lambda; a function in head
                        // position is consumed by the `App` arm instead.
                        *e = reify(&c.clone(), s, e.span, depth, fresh);
                    }
                }
            }
            return;
        }
        ExprKind::Member(base, field) => {
            // A module member (`si.km`) folds to its literal when the base
            // is an unshadowed module name; anything else recurses.
            if let ExprKind::Name(module) = &base.kind
                && !env.iter().any(|b| b.name() == module)
                && let Some(kind) = s.modules.get(module).and_then(|m| m.get(&field.name))
            {
                e.kind = kind.clone();
                return;
            }
            // A module's *function* member in argument position reifies to
            // its lambda, mirroring the `Name` arm above; in head position
            // the `App` arm consumes it instead (ADR 0031, Decision 8).
            if let Some(c) = qualified_key(e, env).and_then(|key| s.closures.get(&key)) {
                *e = reify(&c.clone(), s, e.span, depth, fresh);
                return;
            }
        }
        _ => {}
    }
    match &mut e.kind {
        ExprKind::Member(base, _) => reduce(base, s, env, depth, fresh),
        ExprKind::App(..) => reduce_spine(e, s, env, depth, fresh, None),
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            // `x |> f a` is `f a x` (ADR 0018).  When `f` is a const
            // function the whole pipe reduces with the input as the
            // trailing argument; a builtin pipe (`x |> sum`) keeps its
            // shape and only the operands are reduced.
            reduce(lhs, s, env, depth, fresh);
            if spine_head_is_function(rhs, s, env) {
                let input = take(lhs);
                let mut spine = take(rhs);
                reduce_spine(&mut spine, s, env, depth, fresh, Some(input));
                *e = spine;
            } else if let ExprKind::App(..) = &rhs.kind {
                reduce_spine(rhs, s, env, depth, fresh, None);
            }
        }
        ExprKind::Binary(_, lhs, rhs) => {
            reduce(lhs, s, env, depth, fresh);
            reduce(rhs, s, env, depth, fresh);
        }
        ExprKind::Unary(_, operand) => reduce(operand, s, env, depth, fresh),
        ExprKind::Presence(base, _) => reduce(base, s, env, depth, fresh),
        ExprKind::If { cond, then, els } => {
            reduce(cond, s, env, depth, fresh);
            reduce(then, s, env, depth, fresh);
            reduce(els, s, env, depth, fresh);
        }
        ExprKind::Tuple(items) => {
            for item in items {
                reduce(item, s, env, depth, fresh);
            }
        }
        ExprKind::Record(fields) => {
            for field in fields {
                reduce(field.value_mut(), s, env, depth, fresh);
            }
        }
        ExprKind::Lambda { params, body, .. } => {
            let base = env.len();
            shadow_params(params, env, fresh);
            reduce(body, s, env, depth, fresh);
            env.truncate(base);
        }
        ExprKind::Block(block) => {
            let base = env.len();
            let mut aliases = Vec::new();
            for (i, stmt) in block.stmts.iter_mut().enumerate() {
                match stmt {
                    Stmt::Let { name, value, .. } => {
                        reduce(value, s, env, depth, fresh);
                        if crate::record::spread_path(value).is_some() {
                            // A binding that names a path is the path
                            // (ADR 0072): substituting it costs nothing, and
                            // leaves the evaluator only real paths to spread.
                            env.push(Binding::Subst(name.name.clone(), value.clone()));
                            aliases.push(i);
                        } else {
                            // Renamed if it would capture a free name of a
                            // pending substitution, as a parameter is.
                            shadow_params(std::slice::from_mut(name), env, fresh);
                        }
                    }
                    Stmt::LetPair {
                        left, right, value, ..
                    } => {
                        reduce(value, s, env, depth, fresh);
                        env.push(Binding::Shadow(left.name.clone()));
                        env.push(Binding::Shadow(right.name.clone()));
                    }
                    Stmt::Assert(inner) | Stmt::Expr(inner) => reduce(inner, s, env, depth, fresh),
                }
            }
            for i in aliases.into_iter().rev() {
                block.stmts.remove(i);
            }
            env.truncate(base);
        }
        _ => {}
    }
}

/// Shadow a binder's parameters, alpha-renaming any that would capture a
/// free name of an active substitution payload: substituting `r.col` under
/// a `|r| ...` binder must not capture the caller's `r`, so the binder is
/// renamed (via the substitution mechanism itself) and the payload's `r`
/// stays free.
fn shadow_params(params: &mut [mensura_syntax::Ident], env: &mut Vec<Binding>, fresh: &mut u32) {
    for p in params {
        let captures = env.iter().any(|b| match b {
            Binding::Subst(_, payload) => mentions_name(payload, &p.name),
            Binding::Shadow(_) => false,
        });
        if captures {
            *fresh += 1;
            // Reserved, so it cannot capture a program's name: the digits
            // and the `_` after them delimit the counter, so two renames
            // never collide either.
            let renamed = format!("__{fresh}_{}", p.name);
            env.push(Binding::Subst(
                p.name.clone(),
                Expr {
                    kind: ExprKind::Name(renamed.clone()),
                    span: p.span,
                },
            ));
            env.push(Binding::Shadow(renamed.clone()));
            p.name = renamed;
        } else {
            env.push(Binding::Shadow(p.name.clone()));
        }
    }
}

/// Whether `name` occurs as a free-ish name anywhere in `e` (conservative:
/// any `Name` occurrence counts, binders included).
pub(crate) fn mentions_name(e: &Expr, name: &str) -> bool {
    match &e.kind {
        ExprKind::Name(n) => n == name,
        ExprKind::Member(base, _) => mentions_name(base, name),
        ExprKind::App(f, a) => mentions_name(f, name) || mentions_name(a, name),
        ExprKind::Binary(_, l, r) => mentions_name(l, name) || mentions_name(r, name),
        ExprKind::Unary(_, x) | ExprKind::Presence(x, _) => mentions_name(x, name),
        ExprKind::If { cond, then, els } => {
            mentions_name(cond, name) || mentions_name(then, name) || mentions_name(els, name)
        }
        ExprKind::Tuple(items) => items.iter().any(|i| mentions_name(i, name)),
        ExprKind::Record(fields) => fields.iter().any(|f| mentions_name(f.value(), name)),
        ExprKind::Lambda { body, .. } => mentions_name(body, name),
        ExprKind::Block(block) => block.stmts.iter().any(|stmt| match stmt {
            Stmt::Let { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Assert(value)
            | Stmt::Expr(value) => mentions_name(value, name),
        }),
        _ => false,
    }
}

/// The `closures` key a module-member head denotes (`bag.max`), or `None`
/// when the head is not a qualified name or its module is shadowed by a
/// runtime binding.
fn qualified_key(head: &Expr, env: &[Binding]) -> Option<String> {
    let ExprKind::Member(base, field) = &head.kind else {
        return None;
    };
    let ExprKind::Name(module) = &base.kind else {
        return None;
    };
    if env.iter().any(|b| b.name() == module) {
        return None;
    }
    Some(format!("{module}.{}", field.name))
}

/// Whether an expression's application-spine head is a const function (an
/// env-bound lambda payload, a top-level closure, or a module's function
/// member), i.e. whether a pipe into it merges into a reduction.
fn spine_head_is_function(e: &Expr, s: &Subst, env: &[Binding]) -> bool {
    let mut cur = e;
    while let ExprKind::App(f, _) = &cur.kind {
        cur = f;
    }
    match &cur.kind {
        ExprKind::Name(n) => match env.iter().rev().find(|b| b.name() == n) {
            Some(Binding::Subst(_, payload)) => matches!(payload.kind, ExprKind::Lambda { .. }),
            Some(Binding::Shadow(_)) => false,
            None => s.closures.contains_key(n),
        },
        ExprKind::Member(..) => {
            qualified_key(cur, env).is_some_and(|key| s.closures.contains_key(&key))
        }
        ExprKind::Lambda { .. } => true,
        _ => false,
    }
}

/// Reduce an application spine in place.  The head resolves to a function
/// (an env-bound lambda, a top-level const function, or a lambda literal
/// produced by a curried step); a builtin head (`fold`, `cast[real]`, the
/// pipeline ops) is left in place with its arguments reduced.  `piped`
/// carries a `|>` input as the trailing argument (ADR 0018).
fn reduce_spine(
    e: &mut Expr,
    s: &Subst,
    env: &mut Vec<Binding>,
    depth: u32,
    fresh: &mut u32,
    piped: Option<Expr>,
) {
    let spine = take(e);
    let (mut head, mut args) = flatten_owned(spine);
    for arg in &mut args {
        reduce(arg, s, env, depth, fresh);
    }
    if let Some(input) = piped {
        args.push(input); // already reduced by the caller
    }
    if let ExprKind::TypeApp {
        head: h,
        args: targs,
    } = &mut head.kind
        && h.name == "parse"
    {
        carry_enum_variants(targs, s);
    }
    // A head bound to a non-lambda payload is an alpha-renamed parameter
    // (`x` to `__1_x`, by `shadow_params`): rename the head too, or the
    // application keeps a name nothing binds any more.  This arises when a
    // captured helper is applied to its enclosing closure's function-valued
    // parameter (`let m = |x| ...; |x| m x`).
    if let ExprKind::Name(n) = &head.kind
        && let Some(Binding::Subst(_, payload)) = env.iter().rev().find(|b| b.name() == n)
        && let ExprKind::Name(_) = payload.kind
    {
        head = payload.clone();
    }
    // Resolve the head to a lambda, if it is a const function.  A builtin
    // name stays a name; the checker has already vetted it.
    let fun: Option<Expr> = match &head.kind {
        ExprKind::Name(n) => match env.iter().rev().find(|b| b.name() == n) {
            Some(Binding::Subst(_, payload)) if matches!(payload.kind, ExprKind::Lambda { .. }) => {
                Some(payload.clone())
            }
            Some(_) => None,
            None => s
                .closures
                .get(n)
                .map(|c| reify(&c.clone(), s, head.span, depth, fresh)),
        },
        // A module's function member (`bag.max`), keyed by its qualified
        // name so it reduces exactly like an unqualified const function.
        ExprKind::Member(..) => qualified_key(&head, env)
            .and_then(|key| s.closures.get(&key).cloned())
            .map(|c| reify(&c, s, head.span, depth, fresh)),
        ExprKind::Lambda { .. } => {
            reduce(&mut head, s, env, depth, fresh);
            Some(head.clone())
        }
        _ => None,
    };
    match fun {
        Some(lambda) if depth < MAX_REDUCE_DEPTH => {
            *e = apply_fun(lambda, args, s, depth + 1, fresh);
        }
        _ => *e = rebuild_app(head, args),
    }
}

/// `parse[E!]` into an enum: the evaluator has no declarations, so the
/// bracket gains `ordered` or `unordered` and then one entry per variant,
/// in declaration order, each spelled as a name.  In the record form each
/// enum field entry is followed by its own such entries (ADR 0057 decision
/// 3).  The checker has already typed the bracket; this only lowers it
/// (ADR 0068), and a bracket already lowered is left as it is.
fn carry_enum_variants(targs: &mut Vec<mensura_syntax::TypeArg>, s: &Subst) {
    let record = targs.iter().any(|a| a.field.is_some());
    if !record && targs.len() != 1 {
        return;
    }
    let mut out = Vec::with_capacity(targs.len());
    let mut it = std::mem::take(targs).into_iter().peekable();
    while let Some(arg) = it.next() {
        let lowered = it.peek().is_some_and(|next| next.field.is_none());
        let enum_ty = arg.ty.named().and_then(|n| s.enums.get(&n.name)).cloned();
        let span = arg.ty.span;
        out.push(arg);
        let Some(ColumnType::Enum {
            variants, ordered, ..
        }) = enum_ty
        else {
            continue;
        };
        if lowered {
            continue;
        }
        let entry = |name: &str| {
            mensura_syntax::TypeArg::plain(mensura_syntax::TypeExpr {
                kind: mensura_syntax::TypeKind::Named(mensura_syntax::Ident {
                    name: name.to_string(),
                    span,
                }),
                optional: None,
                failing: None,
                span,
            })
        };
        out.push(entry(if ordered { "ordered" } else { "unordered" }));
        out.extend(variants.iter().map(|v| entry(v)));
    }
    *targs = out;
}

/// Apply a lambda expression to already-reduced arguments, one saturated
/// step at a time (a curried function's step yields the next lambda).  The
/// checker accepted the program, so a non-lambda intermediate or a tuple
/// mismatch is unreachable; both fall back to an unreduced rebuild that
/// the runtime reports.
fn apply_fun(fun: Expr, args: Vec<Expr>, s: &Subst, depth: u32, fresh: &mut u32) -> Expr {
    let mut fun = fun;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let ExprKind::Lambda { params, body, .. } = fun.kind else {
            return rebuild_app(fun, std::iter::once(arg).chain(args).collect());
        };
        let mut env: Vec<Binding> = Vec::new();
        if params.len() == 1 {
            env.push(Binding::Subst(params[0].name.clone(), arg));
        } else if let ExprKind::Tuple(items) = arg.kind {
            for (p, item) in params.iter().zip(items) {
                env.push(Binding::Subst(p.name.clone(), item));
            }
        } else {
            let restored = Expr {
                kind: ExprKind::Lambda {
                    params,
                    ret: None,
                    body,
                },
                span: fun.span,
            };
            return rebuild_app(restored, args.collect());
        }
        let mut next = *body;
        reduce(&mut next, s, &mut env, depth, fresh);
        fun = next;
    }
    fun
}

/// A const closure as a lambda expression: the captured environment is
/// substituted into the body (scalars as literals, captured functions
/// reified recursively), which is total because captures are the values of
/// completed, non-recursive bindings.
///
/// A module's closure reduces in its module's scope, not the caller's: its
/// siblings are captures and its imports are the substitution, so no name
/// of the program can capture one of its names (ADR 0075 decision 2).
fn reify(c: &Closure, s: &Subst, span: mensura_syntax::Span, depth: u32, fresh: &mut u32) -> Expr {
    let scoped;
    let s = match &c.module {
        Some(scope) => {
            scoped = Subst::new(&BTreeMap::new(), &scope.imports, BTreeMap::new());
            &scoped
        }
        None => s,
    };
    let mut env: Vec<Binding> = c
        .env
        .iter()
        .map(|(n, v)| {
            let payload = match v {
                ConstValue::Closure(inner) => reify(inner, s, span, depth, fresh),
                scalar => Expr {
                    kind: scalar.literal().expect("a non-closure const is a scalar"),
                    span,
                },
            };
            Binding::Subst(n.clone(), payload)
        })
        .collect();
    let mut params = c.params.clone();
    let base = env.len();
    shadow_params(&mut params, &mut env, fresh);
    let mut body = c.body.clone();
    // A bundled body's spans address another source, and it never relies
    // on a literal read as `real`.
    if c.module.is_none() {
        crate::adapt::rewrite(&mut body, &s.adapted);
    }
    reduce(&mut body, s, &mut env, depth, fresh);
    env.truncate(base);
    Expr {
        kind: ExprKind::Lambda {
            params,
            ret: None,
            body: Box::new(body),
        },
        span,
    }
}

/// Detach an expression, leaving an inert placeholder behind.
fn take(e: &mut Expr) -> Expr {
    let span = e.span;
    std::mem::replace(
        e,
        Expr {
            kind: ExprKind::Bool(false),
            span,
        },
    )
}

/// Flatten an owned application spine: `f x y` yields `(f, [x, y])`.
fn flatten_owned(e: Expr) -> (Expr, Vec<Expr>) {
    let mut args = Vec::new();
    let mut cur = e;
    while let ExprKind::App(f, a) = cur.kind {
        args.push(*a);
        cur = *f;
    }
    args.reverse();
    (cur, args)
}

/// Rebuild an application spine from a head and arguments.
fn rebuild_app(head: Expr, args: Vec<Expr>) -> Expr {
    let mut cur = head;
    for arg in args {
        let span = mensura_syntax::Span::new(cur.span.start, arg.span.end);
        cur = Expr {
            kind: ExprKind::App(Box::new(cur), Box::new(arg)),
            span,
        };
    }
    cur
}
