//! Compile-time evaluation of top-level const bindings
//! (`docs/language/12-modules-and-imports.md`, ADR 0027).
//!
//! A top-level `let` names an immutable, pure value.  Bindings are
//! order-independent and non-recursive: evaluation is demand-driven with
//! memoization, and a reference cycle is a diagnostic.  A dimensioned
//! constant (`let km = 1000.0 * meter`) evaluates to its base-unit
//! magnitude plus its dimension, which is how units are ordinary constants
//! (ADR 0026, Decision 7).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mensura_syntax::{
    BinOp, Block, Expr, ExprKind, Ident, Span, Stmt, TypeExpr, UnOp, flatten_app,
};

use crate::expr_check::{Builtin, Facts, Known, Optionality, Ty, TyClosure};
use crate::model::ColumnType;
use crate::modules::{ModuleEnv, ModuleScope};
use crate::resolve::ResolveError;
use crate::units::Dimension;

/// A compile-time constant value.  A real carries its magnitude normalized
/// to base units together with its dimension; bare reals carry the group
/// identity.  A closure is a const function (ADR 0030): first-class in the
/// checker, beta-reduced at lowering, never seen by the runtime.
#[derive(Clone, Debug, PartialEq)]
pub enum ConstValue {
    Int(i64),
    Bool(bool),
    Str(String),
    Real { magnitude: f64, dim: Dimension },
    Closure(Arc<Closure>),
}

/// A const function value (ADR 0030).  The body is owned (cloned out of the
/// AST) because a `ConstValue` outlives the borrowed `Program`: it is
/// returned by value from [`eval_const_bindings`] and, for a bundled
/// module, stored behind a `&'static ModuleEnv`.  The environment is
/// captured **by value** at the point the lambda evaluates, since a
/// closure may escape the block whose local `let`s it references.
///
/// Equality is structural and alpha-sensitive (`|a| a != |b| b`).  No
/// language construct observes const equality; the derive exists for
/// tests.
#[derive(Clone, Debug, PartialEq)]
pub struct Closure {
    /// The parameter list: one name, or n names for the tupled form
    /// `|a, b| e`, which binds a single n-tuple parameter (ADR 0030,
    /// Decision 2).
    pub params: Vec<Ident>,
    pub body: Expr,
    /// The captured locals, innermost last; bound arguments are appended,
    /// so a parameter shadows a captured local (the `Name` lookup searches
    /// innermost-first).
    pub env: Vec<(String, ConstValue)>,
    /// The bundled module the body comes from, whose scope its free names
    /// resolve in (ADR 0075 decision 1), or `None` for the program's own.
    pub module: Option<Arc<ModuleScope>>,
}

impl ConstValue {
    /// The scalar domain of this constant; `None` for a function, which
    /// has no `ColumnType` (functions never enter storage).
    pub fn domain(&self) -> Option<ColumnType> {
        match self {
            ConstValue::Int(_) => Some(ColumnType::Int),
            ConstValue::Bool(_) => Some(ColumnType::Bool),
            ConstValue::Str(_) => Some(ColumnType::Text),
            ConstValue::Real { dim, .. } => Some(dim.applied()),
            ConstValue::Closure(_) => None,
        }
    }

    /// A short name for diagnostics: the domain's type name for a scalar,
    /// `function` for a closure.
    pub fn describe(&self) -> String {
        match self.domain() {
            Some(d) => crate::resolve::type_name(&d),
            None => "function".to_string(),
        }
    }

    /// The expression type of this constant: a total single value for a
    /// scalar, the function type for a closure (ADR 0030).  The captured
    /// values lift to their types; free top-level names in the body stay
    /// unresolved here and resolve through the ambient at application
    /// time, preserving order-independence.
    pub fn ty(&self) -> Option<Ty> {
        match self {
            ConstValue::Closure(c) => Some(Ty::Fn(std::sync::Arc::new(TyClosure {
                params: c.params.clone(),
                body: c.body.clone(),
                // A program's const may name a module's member
                // (`let f { stats.mean }`): it keeps the module's scope.
                scope: c.module.clone(),
                // A const function's body is checked at each call.
                shared: true,
                names: c
                    .env
                    .iter()
                    .filter_map(|(n, v)| Some((n.clone(), v.ty()?)))
                    .collect(),
            }))),
            // A constant's sign is known exactly (ADR 0056 decision 7),
            // and it folds (ADR 0077 decision 3), a boolean too (ADR 0079).
            ConstValue::Int(_) | ConstValue::Real { .. } | ConstValue::Bool(_) => Some(Ty::Value {
                domain: self.domain()?,
                opt: Optionality::Total,
                facts: Facts::of_known(Known::of_const(self)?),
            }),
            _ => Some(Ty::Value {
                domain: self.domain()?,
                opt: Optionality::Total,
                facts: Facts::NONE,
            }),
        }
    }

    /// The literal expression node this constant folds to
    /// (`docs/language/12-modules-and-imports.md`: const names are
    /// constant-folded before evaluation, so the runtime never sees them).
    /// `None` for a function, which has no literal: a function application
    /// is beta-reduced at lowering instead (ADR 0030, Decision 5).
    pub fn literal(&self) -> Option<ExprKind> {
        match self {
            ConstValue::Int(n) => Some(ExprKind::Int(*n)),
            ConstValue::Bool(b) => Some(ExprKind::Bool(*b)),
            ConstValue::Str(s) => Some(ExprKind::Str(s.clone())),
            ConstValue::Real { magnitude, .. } => Some(ExprKind::Float(*magnitude)),
            ConstValue::Closure(_) => None,
        }
    }
}

/// One top-level value binding awaiting evaluation.  The body is the
/// braced statement block of ADR 0027 Decision 1 (as revised): local
/// `let`s and a trailing result expression.
pub(crate) struct ConstDecl<'a> {
    pub name: &'a Ident,
    pub ty: Option<&'a TypeExpr>,
    pub value: &'a Block,
}

/// Evaluate a set of const bindings against the intrinsics and the imported
/// modules.  `resolve_ascription` resolves a `let name: type = ...`
/// ascription to a domain in the caller's type environment; `module` is
/// the bundled module whose bindings these are, or `None` for a program's.
/// Returns every successfully evaluated binding plus all diagnostics.
pub(crate) fn eval_const_bindings(
    decls: &[ConstDecl],
    modules: &BTreeMap<String, &'static ModuleEnv>,
    resolve_ascription: &dyn Fn(&TypeExpr) -> Result<ColumnType, ResolveError>,
    module: Option<Arc<ModuleScope>>,
) -> (BTreeMap<String, ConstValue>, Vec<ResolveError>) {
    let mut ev = Evaluator {
        decls: decls
            .iter()
            .map(|d| (d.name.name.as_str(), d))
            .collect::<BTreeMap<_, _>>(),
        modules,
        done: BTreeMap::new(),
        failed: BTreeSet::new(),
        in_progress: Vec::new(),
        depth: 0,
        errors: Vec::new(),
        scope: module.clone(),
        home: module,
    };
    for decl in decls {
        let Some(value) = ev.value_of(&decl.name.name, decl.name.span) else {
            continue;
        };
        // Check the optional ascription against the evaluated domain.  A
        // function binding cannot carry one: the type grammar has no
        // function type to ascribe (ADR 0030).
        if let Some(ty) = decl.ty {
            let Some(domain) = value.domain() else {
                ev.errors.push(ResolveError::new(
                    format!(
                        "`{}` is a function binding and cannot carry a `: type` \
                         ascription (the type grammar has no function type)",
                        decl.name.name,
                    ),
                    ty.span(),
                ));
                continue;
            };
            match resolve_ascription(ty) {
                Ok(declared) if declared == domain => {}
                Ok(declared) => ev.errors.push(ResolveError::new(
                    format!(
                        "`{}` is declared `{}` but its value is `{}`",
                        decl.name.name,
                        crate::resolve::type_name(&declared),
                        crate::resolve::type_name(&domain)
                    ),
                    ty.span(),
                )),
                Err(e) => ev.errors.push(e),
            }
        }
    }
    (ev.done, ev.errors)
}

/// Evaluate one expression as a const, against already-evaluated bindings
/// and the imported modules.  The consumer is a declaration-level const
/// expression outside any `let`, which ADR 0030 anticipated and ADR 0037's
/// `lateness` bound is the first of.
pub(crate) fn eval_const_expr(
    e: &Expr,
    consts: &BTreeMap<String, ConstValue>,
    modules: &BTreeMap<String, &'static ModuleEnv>,
) -> Result<ConstValue, Vec<ResolveError>> {
    let mut ev = Evaluator {
        decls: BTreeMap::new(),
        modules,
        done: consts.clone(),
        failed: BTreeSet::new(),
        in_progress: Vec::new(),
        depth: 0,
        errors: Vec::new(),
        scope: None,
        home: None,
    };
    match ev.eval_expr(e, &mut Vec::new()) {
        Some(v) if ev.errors.is_empty() => Ok(v),
        _ => Err(ev.errors),
    }
}

/// What folding an operator over two constants finds.
pub(crate) enum Fold {
    /// The value a row computes.
    Value(ConstValue),
    /// The operation is undefined on these values, so a row computes the
    /// failed value; the built-in reason says why (ADR 0079 decision 2).
    Undefined(&'static str),
}

/// Fold one operator over two constant operands exactly as a const
/// expression evaluates it, its rounding and its reading of an `int` as a
/// `real` included, so the checker sees the value a row computes
/// (ADR 0077 decision 3).  `None` where the const evaluator rejects the
/// operation for another reason (an overflow is unrepresentable, not
/// invalid); the caller then types it as if nothing were known.
pub(crate) fn fold_binary(
    op: BinOp,
    lhs: &Expr,
    a: ConstValue,
    rhs: &Expr,
    b: ConstValue,
) -> Option<Fold> {
    let modules = BTreeMap::new();
    let mut ev = Evaluator {
        decls: BTreeMap::new(),
        modules: &modules,
        done: BTreeMap::new(),
        failed: BTreeSet::new(),
        in_progress: Vec::new(),
        depth: 0,
        errors: Vec::new(),
        scope: None,
        home: None,
    };
    let (a, b) = read_as_real(op, lhs, a, rhs, b);
    let operands = match (&a, &b) {
        (ConstValue::Real { magnitude: x, .. }, ConstValue::Real { magnitude: y, .. }) => {
            Some((*x, *y))
        }
        (ConstValue::Real { magnitude: x, .. }, ConstValue::Int(n)) => Some((*x, *n as f64)),
        _ => None,
    };
    if let Some(reason) = operands.and_then(|(x, y)| undefined_reason(op, x, y)) {
        return Some(Fold::Undefined(reason));
    }
    ev.arith(op, a, b, lhs.span, rhs.span).map(Fold::Value)
}

/// Fold a comparison, `==`, or `!=` over two constants, as a row compares
/// them (ADR 0079 decision 3): exactly, since a comparison does not round.
/// An `int` beside a `real` is the integer literal ADR 0074 reads as
/// `real`.  `None` for a pair the checker does not fold.
pub(crate) fn fold_compare(op: BinOp, a: &ConstValue, b: &ConstValue) -> Option<bool> {
    use ConstValue::{Bool, Int, Real};
    use std::cmp::Ordering;
    let order = match (a, b) {
        (Int(x), Int(y)) => x.cmp(y),
        (Bool(x), Bool(y)) => x.cmp(y),
        (
            Real {
                magnitude: x,
                dim: dx,
            },
            Real {
                magnitude: y,
                dim: dy,
            },
        ) if dx == dy => x.partial_cmp(y)?,
        (Real { magnitude: x, .. }, Int(n)) => x.partial_cmp(&(*n as f64))?,
        (Int(n), Real { magnitude: y, .. }) => (*n as f64).partial_cmp(y)?,
        _ => return None,
    };
    Some(match op {
        BinOp::Eq => order == Ordering::Equal,
        BinOp::Ne => order != Ordering::Equal,
        BinOp::Lt => order == Ordering::Less,
        BinOp::Le => order != Ordering::Greater,
        BinOp::Gt => order == Ordering::Greater,
        BinOp::Ge => order != Ordering::Less,
        _ => return None,
    })
}

/// Fold a negation over a constant operand, as [`fold_binary`] does.
pub(crate) fn fold_neg(a: ConstValue) -> Option<ConstValue> {
    match a {
        ConstValue::Int(n) => n.checked_neg().map(ConstValue::Int),
        ConstValue::Real { magnitude, dim } => Some(ConstValue::Real {
            magnitude: -magnitude,
            dim,
        }),
        _ => None,
    }
}

/// The constants a program's expressions see: its top-level `let`s and its
/// imports.  Kept on the resolved program so that a tool can evaluate a
/// constant expression written outside the program, as the batch loader
/// does for a column's unit (ADR 0058 decision 2).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scope {
    consts: BTreeMap<String, ConstValue>,
    /// The imported bundled modules, by name.
    imports: Vec<String>,
}

impl Scope {
    pub(crate) fn new(
        consts: &BTreeMap<String, ConstValue>,
        modules: &BTreeMap<String, &'static ModuleEnv>,
    ) -> Scope {
        Scope {
            consts: consts.clone(),
            imports: modules.keys().cloned().collect(),
        }
    }

    /// Evaluate `src` as a constant quantity in this scope: its base-unit
    /// magnitude and its dimension.  A bare number is dimensionless.
    pub fn quantity(&self, src: &str) -> Result<(f64, Dimension), String> {
        let tokens = mensura_syntax::tokenize(src).map_err(|e| e.message)?;
        let expr = mensura_syntax::parse_expr(&tokens).map_err(|e| e.message)?;
        let modules = self
            .imports
            .iter()
            .filter_map(|name| match crate::modules::bundled(name) {
                Some(Ok(env)) => Some((name.clone(), env)),
                _ => None,
            })
            .collect();
        match eval_const_expr(&expr, &self.consts, &modules) {
            Ok(ConstValue::Real { magnitude, dim }) => Ok((magnitude, dim)),
            Ok(other) => Err(format!("it is {}, not a quantity", other.describe())),
            Err(errors) => {
                let messages: Vec<String> = errors.into_iter().map(|e| e.message).collect();
                Err(messages.join("; "))
            }
        }
    }
}

/// The maximum function-application nesting depth.  The definitional cycle
/// detector cannot catch dynamic recursion (`let f { |x| f x }` evaluates
/// to a closure without touching `f`), and the language has no loop
/// construct, so every const divergence is application-depth divergence.
/// A depth guard is therefore sufficient, and unlike a large step budget
/// it is stack-safe: recursive applications nest `eval_expr` frames, so a
/// budget big enough to be useful would overflow the Rust stack before it
/// fired (ADR 0030, Decision 6).
const MAX_APPLY_DEPTH: u32 = 256;

struct Evaluator<'a> {
    decls: BTreeMap<&'a str, &'a ConstDecl<'a>>,
    modules: &'a BTreeMap<String, &'static ModuleEnv>,
    done: BTreeMap<String, ConstValue>,
    /// Bindings whose evaluation failed and was reported; a reader of one
    /// fails silently rather than reporting the same error again.
    failed: BTreeSet<String>,
    in_progress: Vec<String>,
    /// Current function-application nesting depth; see [`MAX_APPLY_DEPTH`].
    depth: u32,
    errors: Vec<ResolveError>,
    /// The bundled module whose code is being evaluated, which the
    /// closures it makes inherit ([`Closure::module`]).
    scope: Option<Arc<ModuleScope>>,
    /// The module whose bindings `decls` are, or `None` for a program.
    home: Option<Arc<ModuleScope>>,
}

impl<'a> Evaluator<'a> {
    /// Whether the code being evaluated is defined where `decls` are, so a
    /// free name may be one of them.  A module's body applied from a
    /// program is not: its siblings are its captures (ADR 0075).
    fn at_home(&self) -> bool {
        self.scope == self.home
    }

    /// The modules in scope where the code being evaluated was defined.
    fn imports(&self) -> &BTreeMap<String, &'static ModuleEnv> {
        match &self.scope {
            Some(scope) => &scope.imports,
            None => self.modules,
        }
    }

    /// Whether a primitive is in scope here: only in its own module's
    /// source (ADR 0075 decision 4).
    fn owns(&self, builtin: Builtin) -> bool {
        match builtin.module() {
            None => true,
            Some(m) => self.scope.as_ref().is_some_and(|s| s.name == m),
        }
    }

    /// A primitive named outside the module that wraps it.
    fn not_owned(&mut self, builtin: Builtin, span: Span) -> Option<ConstValue> {
        let owner = builtin.module().unwrap_or_default();
        self.fail(
            format!(
                "`{}` is `{owner}`'s primitive: import `{owner}` and call its export",
                builtin.name()
            ),
            span,
        )
    }

    /// The siblings a closure made at home names freely, captured by value
    /// before `locals`, which shadow them (ADR 0075 decision 1).  Bindings
    /// form a DAG, so each is complete, and a reference back to one still
    /// being evaluated is the usual cycle diagnostic.
    fn with_siblings(
        &mut self,
        bound: &[&str],
        body: &Expr,
        locals: &[(String, ConstValue)],
    ) -> Option<Vec<(String, ConstValue)>> {
        let mut env = Vec::new();
        if self.home.is_none() || !self.at_home() {
            env.extend_from_slice(locals);
            return Some(env);
        }
        let mut free = BTreeMap::new();
        free_names(body, &mut bound.to_vec(), &mut free);
        for (name, span) in free {
            if locals.iter().any(|(n, _)| *n == name) {
                continue;
            }
            if let Some(b) = Builtin::from_name(&name)
                && !self.owns(b)
            {
                return self.not_owned(b, span).map(|_| Vec::new());
            }
            if self.decls.contains_key(name.as_str()) {
                let value = self.value_of(&name, span)?;
                env.push((name, value));
            }
        }
        env.extend_from_slice(locals);
        Some(env)
    }
    /// The value of a name: an intrinsic base unit, a memoized binding, or
    /// a binding evaluated on demand (order-independence).  `None` records
    /// a diagnostic.
    fn value_of(&mut self, name: &str, span: Span) -> Option<ConstValue> {
        if let Some(v) = self.done.get(name) {
            return Some(v.clone());
        }
        if self.failed.contains(name) {
            return None;
        }
        // A program cannot redeclare a base unit (the resolver rejects
        // it), so a declaration of one is a bundled module's member, read
        // qualified: `calendar.second` (ADR 0073).
        if let Some(dim) = Dimension::of_base_unit(name)
            && !self.decls.contains_key(name)
        {
            return Some(ConstValue::Real {
                magnitude: 1.0,
                dim,
            });
        }
        let Some(decl) = self.decls.get(name).copied() else {
            if self.modules.contains_key(name) {
                self.errors.push(ResolveError::new(
                    format!("`{name}` is a module, not a value: write `{name}.<member>`"),
                    span,
                ));
            } else {
                self.errors.push(ResolveError::new(
                    format!(
                        "unknown name `{name}` in a const expression{}{}",
                        crate::expr_check::import_hint(name),
                        crate::modules::member_hint(name, &|m| self.imports().contains_key(m))
                    ),
                    span,
                ));
            }
            return None;
        };
        if self.in_progress.iter().any(|n| n == name) {
            let chain = self.in_progress.join("` -> `");
            self.errors.push(ResolveError::new(
                format!("recursive const binding: `{chain}` -> `{name}`"),
                span,
            ));
            return None;
        }
        self.in_progress.push(name.to_string());
        let value = self.eval_block(decl.value, &mut Vec::new());
        self.in_progress.pop();
        match &value {
            Some(v) => {
                self.done.insert(name.to_string(), v.clone());
            }
            None => {
                self.failed.insert(name.to_string());
            }
        }
        value
    }

    /// Evaluate a const block: local `let`s (lexically scoped, shadowing
    /// outer names) and a trailing result expression.  `assert` is not yet
    /// supported here (`12-modules-and-imports.md`, "Deferred").
    fn eval_block(
        &mut self,
        block: &Block,
        locals: &mut Vec<(String, ConstValue)>,
    ) -> Option<ConstValue> {
        // A `let` that swallowed the result line would fail as an
        // application first; the forgotten `;` is the error to report.
        if block.run_on.is_some() {
            let (msg, at) = crate::blocks::no_result(block, "");
            return self.fail(&msg, at);
        }
        let depth = locals.len();
        let mut result = None;
        for (i, stmt) in block.stmts.iter().enumerate() {
            let last = i + 1 == block.stmts.len();
            match stmt {
                Stmt::Let { name, value, .. } => {
                    let v = self.eval_expr(value, locals)?;
                    locals.push((name.name.clone(), v));
                }
                // Only a `split` yields a pair, and only a view body hosts a
                // pipeline (ADR 0047), so a const block has nothing to
                // destructure.
                Stmt::LetPair { span, .. } => {
                    return self.fail(
                        "`let (a, b)` destructures a `split`'s pair, which only a view body has",
                        *span,
                    );
                }
                Stmt::Assert(e) => {
                    return self.fail(
                        "an `assert` in a const binding is not yet supported",
                        e.span,
                    );
                }
                Stmt::Expr(e) if last => {
                    result = Some(self.eval_expr(e, locals)?);
                }
                Stmt::Expr(e) => {
                    return self.fail(
                        "only the final expression of a const block is its result",
                        e.span,
                    );
                }
            }
        }
        locals.truncate(depth);
        match result {
            Some(v) => Some(v),
            None => {
                let (msg, at) = crate::blocks::no_result(
                    block,
                    "a const block must end in its result expression",
                );
                self.fail(&msg, at)
            }
        }
    }

    fn eval_expr(
        &mut self,
        e: &Expr,
        locals: &mut Vec<(String, ConstValue)>,
    ) -> Option<ConstValue> {
        match &e.kind {
            ExprKind::Int(n) => Some(ConstValue::Int(*n)),
            ExprKind::Float(x) => Some(ConstValue::Real {
                magnitude: *x,
                dim: Dimension::DIMENSIONLESS,
            }),
            ExprKind::Str(s) => Some(ConstValue::Str(s.clone())),
            ExprKind::Bool(b) => Some(ConstValue::Bool(*b)),
            // A const is never failed (ADR 0056 decision 5): one that is
            // invalid is rejected with its reason (ADR 0079 decision 5).
            ExprKind::Marker(mensura_syntax::Marker::Invalid, Some(reason)) => {
                self.fail(format!("this value is always invalid: {reason}"), e.span)
            }
            ExprKind::Name(name) => match locals.iter().rev().find(|(n, _)| n == name) {
                Some((_, v)) => Some(v.clone()),
                // A primitive named bare is its eta-expansion, as a partial
                // application is: `let sqrt { __sqrt }` (ADR 0061).
                None => match builtin_head(e) {
                    Some(builtin) if self.owns(builtin) => {
                        self.eta_expand_builtin(e, builtin, 0, locals)
                    }
                    Some(builtin) => self.not_owned(builtin, e.span),
                    // A module's body applied elsewhere sees only its
                    // captures and the intrinsics, never the caller's
                    // bindings (ADR 0075 decision 1).
                    _ if !self.at_home() => match Dimension::of_base_unit(name) {
                        Some(dim) => Some(ConstValue::Real {
                            magnitude: 1.0,
                            dim,
                        }),
                        None => self.fail(format!("unknown name `{name}`"), e.span),
                    },
                    _ => self.value_of(name, e.span),
                },
            },
            ExprKind::Member(base, field) => self.member(base, field, locals),
            ExprKind::Block(block) => self.eval_block(block, locals),
            ExprKind::Unary(UnOp::Neg, operand) => match self.eval_expr(operand, locals)? {
                ConstValue::Int(n) => match n.checked_neg() {
                    Some(n) => Some(ConstValue::Int(n)),
                    None => self.fail("integer overflow in a const expression", e.span),
                },
                ConstValue::Real { magnitude, dim } => Some(ConstValue::Real {
                    magnitude: -magnitude,
                    dim,
                }),
                _ => self.fail("negation expects a number", operand.span),
            },
            ExprKind::Binary(op, lhs, rhs) => {
                let a = self.eval_expr(lhs, locals);
                let b = self.eval_expr(rhs, locals);
                let (a, b) = read_as_real(*op, lhs, a?, rhs, b?);
                self.arith(*op, a, b, lhs.span, rhs.span)
            }
            ExprKind::Lambda { params, ret, body } => {
                if ret.is_some() {
                    return self.fail(
                        "a return-type ascription on a const lambda is not \
                         supported (the type grammar has no function type)",
                        e.span,
                    );
                }
                if params.is_empty() {
                    return self.fail("a const lambda takes at least one parameter", e.span);
                }
                for (i, p) in params.iter().enumerate() {
                    if params[..i].iter().any(|q| q.name == p.name) {
                        return self
                            .fail(format!("duplicate lambda parameter `{}`", p.name), p.span);
                    }
                }
                let bound: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
                let env = self.with_siblings(&bound, body, locals)?;
                Some(ConstValue::Closure(Arc::new(Closure {
                    params: params.clone(),
                    body: (**body).clone(),
                    env,
                    module: self.scope.clone(),
                })))
            }
            ExprKind::App(..) => {
                let (head, args) = flatten_app(e);
                // A partial application of a reduction primitive (ADR 0031,
                // Decision 11) is what a bundled module's
                // ``let sum { fold `+` (|v| v) }`` evaluates to.  There is no
                // body to substitute into, so it is *eta-expanded* into an
                // ordinary closure `|x| fold `+` (|v| v) x` instead of
                // becoming a new `ConstValue` variant.  Everything downstream
                // (the checker's function type, lowering's beta-reduction,
                // `reify`) then works unchanged, and the eta-expansion is
                // sound because a builtin is a pure function of its
                // arguments.
                if let Some(builtin) = builtin_head(head).filter(|b| self.owns(*b)) {
                    if builtin.is_reserved() && args.len() == builtin.arity() {
                        return self.eval_math(builtin, &args, e.span, locals);
                    }
                    return self.eta_expand_builtin(e, builtin, args.len(), locals);
                }
                let mut f = self.eval_expr(head, locals)?;
                for arg in args {
                    f = self.apply_one(f, arg, head.span, locals)?;
                }
                Some(f)
            }
            _ => self.fail(
                "not a const expression (a literal, a name, a lambda, or \
                 arithmetic and application over them)",
                e.span,
            ),
        }
    }

    /// Eta-expand a partially applied reduction primitive into a closure.
    ///
    /// ``fold `+` (|v| v)`` becomes ``|__x0| fold `+` (|v| v) __x0``, which is
    /// extensionally the same function and is representable with the
    /// machinery ADR 0030 already built.  The fresh parameter name is
    /// reserved (it starts with `__`), so the expansion cannot capture a
    /// name the module wrote.
    ///
    /// The applied arguments stay unevaluated in the body, so the closure
    /// captures the locals they may name: in
    /// ``let count_if { |p| fold `+` (|v| if p v then 1 else 0) }``, the
    /// expansion of the body under `count_if (|v| v)` must still know what
    /// `p` is.  Only the outermost closure carries them; the inner curried
    /// slots are lambdas in its body and see them lexically.
    fn eta_expand_builtin(
        &mut self,
        spine: &Expr,
        builtin: Builtin,
        applied: usize,
        locals: &[(String, ConstValue)],
    ) -> Option<ConstValue> {
        let arity = builtin.arity();
        if applied > arity {
            return self.fail(
                format!(
                    "`{}` takes {arity} arguments and is already saturated",
                    builtin.name()
                ),
                spine.span,
            );
        }
        if applied == arity && builtin == Builtin::Try {
            // A const expression has no `!` (ADR 0056 decision 5), and a
            // const overflow is already a diagnostic.
            return self.fail(
                "`try` cannot be evaluated in a const binding: a const \
                 expression is never failed",
                spine.span,
            );
        }
        if applied == arity {
            // Saturated at const time.  A reduction needs a *bag*, and there
            // are no const bags, so this cannot be evaluated here; it is also
            // not something a module would write.
            return self.fail(
                format!(
                    "`{}` cannot be evaluated in a const binding: it needs a \
                     bag, which exists only inside a pipeline",
                    builtin.name()
                ),
                spine.span,
            );
        }
        // One parameter per remaining slot, applied in order.
        let params: Vec<Ident> = (applied..arity)
            .map(|i| Ident {
                name: format!("__x{i}"),
                span: spine.span,
            })
            .collect();
        let mut body = spine.clone();
        for p in &params {
            body = Expr {
                kind: ExprKind::App(
                    Box::new(body),
                    Box::new(Expr {
                        kind: ExprKind::Name(p.name.clone()),
                        span: spine.span,
                    }),
                ),
                span: spine.span,
            };
        }
        // Curried, not tupled: each remaining slot is its own parameter, which
        // is what makes `bag.max b.x` a one-argument call (ADR 0030,
        // Decision 2).
        let mut value = ConstValue::Closure(Arc::new(Closure {
            params: vec![params[params.len() - 1].clone()],
            body,
            env: Vec::new(),
            module: self.scope.clone(),
        }));
        for p in params.iter().rev().skip(1) {
            let ConstValue::Closure(inner) = value else {
                unreachable!("just constructed a closure");
            };
            value = ConstValue::Closure(Arc::new(Closure {
                params: vec![p.clone()],
                body: Expr {
                    kind: ExprKind::Lambda {
                        params: inner.params.clone(),
                        ret: None,
                        body: Box::new(inner.body.clone()),
                    },
                    span: spine.span,
                },
                env: Vec::new(),
                module: self.scope.clone(),
            }));
        }
        let ConstValue::Closure(outermost) = value else {
            unreachable!("just constructed a closure");
        };
        let bound: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let env = self.with_siblings(&bound, spine, locals)?;
        Some(ConstValue::Closure(Arc::new(Closure {
            env,
            ..(*outermost).clone()
        })))
    }

    /// Apply one argument to a const function (ADR 0030, Decision 3): the
    /// application is saturated or an error.  A one-parameter closure binds
    /// any value; a tupled closure of n parameters requires a syntactic
    /// n-tuple.  The body evaluates in the *captured* environment plus the
    /// bound parameters, never in the caller's locals (lexical scoping).
    fn apply_one(
        &mut self,
        f: ConstValue,
        arg: &Expr,
        head_span: Span,
        locals: &mut Vec<(String, ConstValue)>,
    ) -> Option<ConstValue> {
        let ConstValue::Closure(c) = f else {
            return self.fail(
                format!(
                    "cannot apply a value of type `{}`: it is not a function",
                    f.describe()
                ),
                head_span,
            );
        };
        let mut env = c.env.clone();
        match c.params.len() {
            1 => {
                let v = self.eval_expr(arg, locals)?;
                env.push((c.params[0].name.clone(), v));
            }
            n => match &arg.kind {
                ExprKind::Tuple(items) if items.len() == n => {
                    for (p, item) in c.params.iter().zip(items) {
                        let v = self.eval_expr(item, locals)?;
                        env.push((p.name.clone(), v));
                    }
                }
                ExprKind::Tuple(items) => {
                    return self.fail(
                        format!("expects a tuple of {n} values, found {}", items.len()),
                        arg.span,
                    );
                }
                _ => {
                    return self.fail(
                        format!(
                            "expects a tuple of {n} values (a multi-parameter \
                             lambda is tupled; currying is written `|a| |b| ...`)"
                        ),
                        arg.span,
                    );
                }
            },
        }
        if self.depth >= MAX_APPLY_DEPTH {
            return self.fail(
                "const evaluation exceeded the application depth limit: \
                 a const function may be recursive",
                head_span,
            );
        }
        self.depth += 1;
        // The body evaluates in its definition site's scope, and a closure
        // it makes has that provenance.
        let foreign = match (&self.scope, &c.module) {
            (Some(a), Some(b)) => !Arc::ptr_eq(a, b),
            (None, None) => false,
            _ => true,
        };
        let reported = self.errors.len();
        let caller = std::mem::replace(&mut self.scope, c.module.clone());
        let result = self.eval_expr(&c.body, &mut env);
        self.scope = caller;
        // A body from another module has spans into that module's source,
        // so a failure there (`math.exp 1000.0`) is reported at the call.
        if foreign {
            let call = Span::new(head_span.start.min(arg.span.start), arg.span.end);
            for err in &mut self.errors[reported..] {
                err.span = call;
            }
        }
        self.depth -= 1;
        result
    }

    /// `module.member`: the only member access a const expression admits.
    fn member(
        &mut self,
        base: &Expr,
        field: &Ident,
        locals: &[(String, ConstValue)],
    ) -> Option<ConstValue> {
        let ExprKind::Name(module) = &base.kind else {
            return self.fail(
                "member access in a const expression reads a module member (`si.km`)",
                base.span,
            );
        };
        if locals.iter().any(|(n, _)| n == module) {
            return self.fail(
                "member access in a const expression reads a module member (`si.km`)",
                base.span,
            );
        }
        let Some(env) = self.imports().get(module).copied() else {
            return self.fail(
                format!(
                    "unknown module `{module}` in a const expression{}",
                    crate::expr_check::import_hint(module)
                ),
                base.span,
            );
        };
        match env.values.get(&field.name) {
            Some(v) => Some(v.clone()),
            None => self.fail(env.missing_member(module, &field.name), field.span),
        }
    }

    /// The arithmetic rules of the expression checker, mirrored over
    /// values: `int`/`real` separation (ADR 0014) once [`read_as_real`] has
    /// read the operands, and the ADR 0026 dimension rules.  The one
    /// liberalization: a dimensioned base may be raised to any const `int`
    /// (not only a literal), since a const exponent is compile-time known
    /// by construction.
    fn arith(
        &mut self,
        op: BinOp,
        a: ConstValue,
        b: ConstValue,
        lspan: Span,
        rspan: Span,
    ) -> Option<ConstValue> {
        use ConstValue::{Int, Real};
        let operands = match (&a, &b) {
            (Real { magnitude: x, .. }, Real { magnitude: y, .. }) => Some((*x, *y)),
            (Real { magnitude: x, .. }, Int(n)) => Some((*x, *n as f64)),
            _ => None,
        };
        let out = match (op, a, b) {
            (BinOp::Add | BinOp::Sub | BinOp::Mul, Int(x), Int(y)) => {
                let out = match op {
                    BinOp::Add => x.checked_add(y),
                    BinOp::Sub => x.checked_sub(y),
                    _ => x.checked_mul(y),
                };
                match out {
                    Some(v) => Some(Int(v)),
                    None => self.fail("integer overflow in a const expression", lspan),
                }
            }
            (BinOp::Pow, Int(x), Int(y)) => {
                match u32::try_from(y).ok().and_then(|e| x.checked_pow(e)) {
                    Some(v) => Some(Int(v)),
                    None => self.fail(
                        "`^` on const ints requires a non-negative exponent and must not overflow",
                        rspan,
                    ),
                }
            }
            (
                BinOp::Add | BinOp::Sub,
                Real {
                    magnitude: x,
                    dim: dx,
                },
                Real {
                    magnitude: y,
                    dim: dy,
                },
            ) => {
                if dx != dy {
                    return self.fail(
                        format!(
                            "cannot {} `{}` and `{}`: the dimensions differ",
                            if op == BinOp::Add { "add" } else { "subtract" },
                            dx.applied_name(),
                            dy.applied_name(),
                        ),
                        lspan,
                    );
                }
                Some(Real {
                    magnitude: if op == BinOp::Add { x + y } else { x - y },
                    dim: dx,
                })
            }
            (
                BinOp::Mul,
                Real {
                    magnitude: x,
                    dim: dx,
                },
                Real {
                    magnitude: y,
                    dim: dy,
                },
            ) => Some(Real {
                magnitude: x * y,
                dim: dx * dy,
            }),
            (
                BinOp::Div,
                Real {
                    magnitude: x,
                    dim: dx,
                },
                Real {
                    magnitude: y,
                    dim: dy,
                },
            ) => Some(Real {
                magnitude: x / y,
                dim: dx / dy,
            }),
            (BinOp::Pow, Real { magnitude: x, dim }, Int(n)) => {
                let Ok(exp) = i32::try_from(n) else {
                    return self.fail("the exponent of a dimensioned value is out of range", rspan);
                };
                Some(Real {
                    magnitude: x.powi(exp),
                    dim: dim.pow(exp),
                })
            }
            (
                BinOp::Pow,
                Real { magnitude: x, dim },
                Real {
                    magnitude: y,
                    dim: dy,
                },
            ) if dim.is_dimensionless() && dy.is_dimensionless() => Some(Real {
                magnitude: x.powf(y),
                dim,
            }),
            // The tacks (ADR 0031, Decision 6): `a <: b` is `a`, `a :> b` is
            // `b`, at any one domain.  No domain check beyond the checker's,
            // which has already required both operands to agree.
            (BinOp::KeepLeft, a, _) => Some(a),
            (BinOp::KeepRight, _, b) => Some(b),
            // `<<`/`>>` (binary minimum and maximum) at the orderable const
            // domains.  Two `real`s must agree on their dimension, as for
            // `+`: the earlier of two dates is not expressible at const time
            // (there are no const dates), so `int` and `real` are the cases.
            (BinOp::Min | BinOp::Max, Int(x), Int(y)) => {
                Some(Int(if op == BinOp::Min { x.min(y) } else { x.max(y) }))
            }
            (
                BinOp::Min | BinOp::Max,
                Real {
                    magnitude: x,
                    dim: dx,
                },
                Real {
                    magnitude: y,
                    dim: dy,
                },
            ) => {
                if dx != dy {
                    return self.fail(
                        format!(
                            "cannot take the {} of `{}` and `{}`: the dimensions differ",
                            if op == BinOp::Min {
                                "minimum"
                            } else {
                                "maximum"
                            },
                            dx.applied_name(),
                            dy.applied_name(),
                        ),
                        lspan,
                    );
                }
                Some(Real {
                    magnitude: if op == BinOp::Min { x.min(y) } else { x.max(y) },
                    dim: dx,
                })
            }
            (op, a, b) => self.fail(
                format!(
                    "`{}` is not defined on `{}` and `{}` in a const expression",
                    op_name(op),
                    a.describe(),
                    b.describe(),
                ),
                lspan,
            ),
        };
        // A `real` is always finite (issue #134).
        if let (Some(Real { magnitude: r, .. }), Some((x, y))) = (&out, operands)
            && !r.is_finite()
        {
            let reason = non_finite_reason(op, x, y, *r);
            return self.fail(format!("{reason} in a const expression"), lspan);
        }
        out
    }

    /// A saturated `math` primitive over constants (ADR 0061).  A const
    /// expression has no `!` and no unrepresentable value, so either case
    /// is a diagnostic here.
    fn eval_math(
        &mut self,
        builtin: Builtin,
        args: &[&Expr],
        span: Span,
        locals: &mut Vec<(String, ConstValue)>,
    ) -> Option<ConstValue> {
        use crate::math::{self, Outcome};
        use crate::text;
        let mut values = Vec::new();
        for arg in args {
            values.push(self.eval_expr(arg, locals)?);
        }
        let name = builtin.surface();
        let real = |o: Outcome<f64>, dim: Dimension| match o {
            Outcome::Value(m) => Outcome::Value(ConstValue::Real { magnitude: m, dim }),
            Outcome::Undefined(r) => Outcome::Undefined(r),
            Outcome::Unrepresentable(r) => Outcome::Unrepresentable(r),
        };
        let int = |o: Outcome<i64>| match o {
            Outcome::Value(n) => Outcome::Value(ConstValue::Int(n)),
            Outcome::Undefined(r) => Outcome::Undefined(r),
            Outcome::Unrepresentable(r) => Outcome::Unrepresentable(r),
        };
        let outcome = match (builtin, values.as_slice()) {
            (Builtin::Abs, [ConstValue::Int(n)]) => int(math::abs_int(*n)),
            (Builtin::Abs, [ConstValue::Real { magnitude, dim }]) => {
                Outcome::Value(ConstValue::Real {
                    magnitude: math::abs_real(*magnitude),
                    dim: *dim,
                })
            }
            (Builtin::Sqrt, [ConstValue::Real { magnitude, dim }]) => match dim.sqrt() {
                Some(half) => real(math::sqrt(*magnitude), half),
                None => {
                    return self.fail(
                        format!("`{name}` of a quantity needs every exponent even"),
                        span,
                    );
                }
            },
            (Builtin::Exp, [ConstValue::Real { magnitude, dim }]) if dim.is_dimensionless() => {
                real(math::exp(*magnitude), *dim)
            }
            (Builtin::Ln, [ConstValue::Real { magnitude, dim }]) if dim.is_dimensionless() => {
                real(math::ln(*magnitude), *dim)
            }
            (Builtin::Div, [ConstValue::Int(a), ConstValue::Int(b)]) => int(math::div(*a, *b)),
            (Builtin::Mod, [ConstValue::Int(a), ConstValue::Int(b)]) => int(math::modulo(*a, *b)),
            (
                Builtin::Round | Builtin::RoundEven,
                [ConstValue::Int(n), ConstValue::Real { magnitude, dim }],
            ) if dim.is_dimensionless() => {
                let ties = if builtin == Builtin::Round {
                    math::Ties::AwayFromZero
                } else {
                    math::Ties::ToEven
                };
                real(math::round(*n, *magnitude, ties), *dim)
            }
            // `unicode` (ADR 0061 decision 9) on constant text.
            (Builtin::Lower, [ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Str(text::lower(x)))
            }
            (Builtin::Upper, [ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Str(text::upper(x)))
            }
            (Builtin::Trim, [ConstValue::Str(x)]) => Outcome::Value(ConstValue::Str(text::trim(x))),
            (Builtin::Contains, [ConstValue::Str(n), ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Bool(text::contains(n, x)))
            }
            (Builtin::StartsWith, [ConstValue::Str(n), ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Bool(text::starts_with(n, x)))
            }
            (Builtin::EndsWith, [ConstValue::Str(n), ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Bool(text::ends_with(n, x)))
            }
            (Builtin::ByteLength, [ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Int(text::byte_length(x)))
            }
            (Builtin::CodePoints, [ConstValue::Str(x)]) => {
                Outcome::Value(ConstValue::Int(text::code_points(x)))
            }
            (Builtin::Join, [ConstValue::Str(s), ConstValue::Str(a), ConstValue::Str(b)]) => {
                Outcome::Value(ConstValue::Str(text::join(s, a, b)))
            }
            _ => {
                let found: Vec<String> = values.iter().map(|v| v.describe()).collect();
                return self.fail(
                    format!("`{name}` is not defined on {}", found.join(" and ")),
                    span,
                );
            }
        };
        match outcome {
            Outcome::Value(v) => Some(v),
            Outcome::Undefined(r) | Outcome::Unrepresentable(r) => {
                self.fail(format!("{r} in a const expression"), span)
            }
        }
    }

    fn fail(&mut self, message: impl Into<String>, span: Span) -> Option<ConstValue> {
        self.errors.push(ResolveError::new(message, span));
        None
    }
}

/// The operands of a const arithmetic operator, each `int` read as a bare
/// `real` where the checker reads it so (ADR 0074): an operand of `/`, and
/// an integer literal beside a `real` under `+ - * /`.  Whether an operand
/// is a literal is syntactic, so a bound `int` keeps its type.
fn read_as_real(
    op: BinOp,
    lhs: &Expr,
    a: ConstValue,
    rhs: &Expr,
    b: ConstValue,
) -> (ConstValue, ConstValue) {
    let real = |v: ConstValue| match v {
        ConstValue::Int(n) => ConstValue::Real {
            magnitude: n as f64,
            dim: Dimension::DIMENSIONLESS,
        },
        v => v,
    };
    let literal = |e: &Expr| match &e.kind {
        ExprKind::Int(_) => true,
        ExprKind::Unary(UnOp::Neg, inner) => matches!(inner.kind, ExprKind::Int(_)),
        _ => false,
    };
    let is_real = |v: &ConstValue| matches!(v, ConstValue::Real { .. });
    match op {
        BinOp::Div => (real(a), real(b)),
        BinOp::Add | BinOp::Sub | BinOp::Mul => {
            if literal(lhs) && is_real(&b) {
                (real(a), b)
            } else if literal(rhs) && is_real(&a) {
                (a, real(b))
            } else {
                (a, b)
            }
        }
        _ => (a, b),
    }
}

/// The reduction primitive a spine head names, if any (ADR 0031,
/// Decision 11).  A local binding shadowing the name is impossible: the
/// resolver rejects a `let` that collides with a builtin.
fn builtin_head(head: &Expr) -> Option<Builtin> {
    match &head.kind {
        ExprKind::Name(n) => Builtin::from_name(n),
        _ => None,
    }
}

/// The names `e` reads that `bound` does not bind, each with its first
/// span.  A module reached by member access (`math.sqrt`) counts as its
/// module's name.
fn free_names<'e>(e: &'e Expr, bound: &mut Vec<&'e str>, out: &mut BTreeMap<String, Span>) {
    match &e.kind {
        ExprKind::Name(n) => {
            if !bound.contains(&n.as_str()) {
                out.entry(n.clone()).or_insert(e.span);
            }
        }
        ExprKind::Member(base, _) | ExprKind::Unary(_, base) | ExprKind::Presence(base, _) => {
            free_names(base, bound, out)
        }
        ExprKind::App(f, a) | ExprKind::Binary(_, f, a) => {
            free_names(f, bound, out);
            free_names(a, bound, out);
        }
        ExprKind::If { cond, then, els } => {
            for x in [cond, then, els] {
                free_names(x, bound, out);
            }
        }
        ExprKind::Tuple(items) => {
            for x in items {
                free_names(x, bound, out);
            }
        }
        ExprKind::Record(items) => {
            for x in items {
                free_names(x.value(), bound, out);
            }
        }
        ExprKind::Lambda { params, body, .. } => {
            let depth = bound.len();
            bound.extend(params.iter().map(|p| p.name.as_str()));
            free_names(body, bound, out);
            bound.truncate(depth);
        }
        ExprKind::Block(block) => {
            let depth = bound.len();
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Let { name, value, .. } => {
                        free_names(value, bound, out);
                        bound.push(&name.name);
                    }
                    Stmt::LetPair {
                        left, right, value, ..
                    } => {
                        free_names(value, bound, out);
                        bound.push(&left.name);
                        bound.push(&right.name);
                    }
                    Stmt::Assert(x) | Stmt::Expr(x) => free_names(x, bound, out),
                }
            }
            bound.truncate(depth);
        }
        _ => {}
    }
}

/// Why `x op y` on finite reals has no finite result.  Finite operands
/// make `NaN` only by `0 / 0` or a negative base to a fractional power,
/// and an infinity only by a zero divisor, a zero base to a negative
/// power, or overflow.  Shared by the const folder and the runtime
/// (issue #134).
/// The built-in reason a real operation is undefined on these operands,
/// so that its result is the failed value (ADR 0060 decision 1, ADR 0079
/// decision 2); `None` where it is defined.
pub fn undefined_reason(op: BinOp, x: f64, y: f64) -> Option<&'static str> {
    match op {
        BinOp::Div if y == 0.0 => Some("real division by zero"),
        BinOp::Pow if x == 0.0 && y < 0.0 => Some("zero raised to a negative power"),
        BinOp::Pow if x < 0.0 && y.fract() != 0.0 => {
            Some("a negative number raised to a fractional power has no real value")
        }
        _ => None,
    }
}

pub fn non_finite_reason(op: BinOp, x: f64, y: f64, result: f64) -> String {
    match op {
        BinOp::Div if y == 0.0 => "real division by zero".into(),
        BinOp::Pow if x == 0.0 => "zero raised to a negative power".into(),
        BinOp::Pow if result.is_nan() => {
            "a negative number raised to a fractional power has no real value".into()
        }
        _ => format!("real overflow in `{}`", op_name(op)),
    }
}

fn op_name(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Pow => "^",
        BinOp::Min => "<<",
        BinOp::Max => ">>",
        BinOp::KeepLeft => "<:",
        BinOp::KeepRight => ":>",
        // `??` is scalar-only and const values are total by construction
        // (ADR 0039), so a const `??` is dead code and stays undefined here;
        // this arm only names it in the diagnostic.
        BinOp::Coalesce => "??",
        // A const expression has no `!` (ADR 0056 decision 5).
        BinOp::Recover => "!!",
        _ => "operator",
    }
}

impl Dimension {
    /// `type_name` for prose diagnostics: `real` when dimensionless.
    fn applied_name(&self) -> String {
        if self.is_dimensionless() {
            "real".to_string()
        } else {
            self.type_name()
        }
    }
}
