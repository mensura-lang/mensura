//! Value-expression type checking (`docs/language/09-typing-reference.md`
//! section 5, `06-expressions.md`, ADR 0014).
//!
//! Types an expression against a row/group context derived from a [`TableType`].
//! Mirrors `resolve`'s contract: it collects all diagnostics rather than failing
//! on the first. Operators are gated by the scalar domain's properties
//! (equatable / orderable / numeric); typing is strict, with no `int`/`real`
//! coercion. The `|>` pipe routes to the same application path as juxtaposition
//! (ADR 0018, `docs/toolkit/01-application-checking.md`), over the intrinsics
//! (`fold` and `map`, the reduction primitives of ADR 0031; `cast`, ADR 0053) and
//! const functions (ADR 0030), whether named bare or qualified by a module: a
//! function value applies by the saturated-or-error rule, and a const
//! function's body re-types at each call site.  The derived reduction
//! vocabulary (`sum`, `min`, ...) is *not* here: it is const bindings in the
//! bundled `bag` module, imported like any other (ADR 0031, Decision 8).
//! Lambdas as *values in view bodies*, record/tuple literals, and narrowing
//! by a state test remain deferred.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use mensura_syntax::{
    BinOp, Block, Expr, ExprKind, Ident, Marker, Presence, Span, Stmt, TypeArg, TypeExpr, UnOp,
    flatten_app,
};

use crate::consts::ConstValue;
use crate::model::ColumnType;
use crate::modules::ModuleScope;
use crate::table::{Arranged, Cardinality, Completeness, TableType};
use crate::units::{BASE_UNITS, Dimension};

/// The optional axis of a single value (`09` section 3.3 / 5.3). Distinct from
/// the table-scoped `table::Totality`; here it is a per-value flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Optionality {
    Total,
    /// `T?`: the value may be missing (ADR 0010).
    Optional,
    /// `T!`: the value may have failed (ADR 0056).  It lives only inside
    /// an expression: no column of any table has it.
    Failing,
    /// `T?!`: the value may be missing or may have failed.
    OptionalFailing,
}

impl Optionality {
    /// The state with these two independent markers.
    pub fn new(missing: bool, failed: bool) -> Optionality {
        match (missing, failed) {
            (false, false) => Optionality::Total,
            (true, false) => Optionality::Optional,
            (false, true) => Optionality::Failing,
            (true, true) => Optionality::OptionalFailing,
        }
    }

    /// Whether the value may be missing (the `?` marker).
    pub fn may_be_missing(self) -> bool {
        matches!(self, Optionality::Optional | Optionality::OptionalFailing)
    }

    /// Whether the value may have failed (the `!` marker).
    pub fn may_fail(self) -> bool {
        matches!(self, Optionality::Failing | Optionality::OptionalFailing)
    }

    /// The markers of a lifted operation's result (ADR 0039 decision 1,
    /// ADR 0056 decision 2): each marker is present if either operand has
    /// it.
    pub fn join(self, other: Optionality) -> Optionality {
        Optionality::new(
            self.may_be_missing() || other.may_be_missing(),
            self.may_fail() || other.may_fail(),
        )
    }

    /// The markers as written after a type: ``, `?`, `!`, or `?!`.
    pub fn suffix(self) -> &'static str {
        match self {
            Optionality::Total => "",
            Optionality::Optional => "?",
            Optionality::Failing => "!",
            Optionality::OptionalFailing => "?!",
        }
    }
}

/// What the checker knows about a numeric value's sign (ADR 0056
/// decision 7): the evidence that lets `/` and `^` stay plain.  Facts are
/// a refinement, not part of a type's identity, so two types that differ
/// only in facts compare equal; a merge keeps the facts both sides share.
/// `one` marks a value that is exactly 1, such as a unit: products and
/// integer powers of ones are exact, so they stay non-zero where a
/// rounded product of non-zeros might not.  `value` is the exact value of
/// a closed expression (literals, consts, units, and operators on them),
/// which an operation on known values folds (ADR 0077 decision 3).
#[derive(Clone, Copy, Debug, Default)]
pub struct Facts {
    pub nonzero: bool,
    pub nonneg: bool,
    pub one: bool,
    pub value: Option<Known>,
}

impl PartialEq for Facts {
    fn eq(&self, _: &Facts) -> bool {
        true
    }
}

impl Eq for Facts {}

/// The value of a closed expression, as the const evaluator computes it:
/// a scalar [`ConstValue`] that is `Copy`.  A `real` is its magnitude in
/// base units with its dimension.  A boolean folds too, and a value that
/// is surely invalid is known with its reason (ADR 0079 decisions 2
/// and 3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Known {
    Int(i64),
    Real {
        magnitude: f64,
        dim: Dimension,
    },
    Bool(bool),
    /// The failed value, with the reason it failed: an `invalid "msg"`'s
    /// text or a built-in failure's.
    Invalid(&'static str),
}

impl Known {
    /// The known value of a constant, if it is one the checker folds.
    pub fn of_const(v: &ConstValue) -> Option<Known> {
        match v {
            ConstValue::Int(n) => Some(Known::Int(*n)),
            ConstValue::Real { magnitude, dim } => Some(Known::Real {
                magnitude: *magnitude,
                dim: *dim,
            }),
            ConstValue::Bool(b) => Some(Known::Bool(*b)),
            _ => None,
        }
    }

    /// The constant a present known value is; `None` for a failed one.
    fn to_const(self) -> Option<ConstValue> {
        match self {
            Known::Int(n) => Some(ConstValue::Int(n)),
            Known::Real { magnitude, dim } => Some(ConstValue::Real { magnitude, dim }),
            Known::Bool(b) => Some(ConstValue::Bool(b)),
            Known::Invalid(_) => None,
        }
    }
}

/// A reason as the `'static` text [`Known::Invalid`] carries.  Each
/// distinct text is stored once for the life of the process, so a reason
/// costs its bytes once however often it is folded.
pub(crate) fn intern_reason(text: &str) -> &'static str {
    use std::sync::{Mutex, OnceLock};
    static REASONS: OnceLock<Mutex<BTreeSet<&'static str>>> = OnceLock::new();
    let mut set = REASONS
        .get_or_init(|| Mutex::new(BTreeSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(known) = set.get(text) {
        return known;
    }
    let leaked: &'static str = Box::leak(text.to_owned().into_boxed_str());
    set.insert(leaked);
    leaked
}

impl Facts {
    pub const NONE: Facts = Facts {
        nonzero: false,
        nonneg: false,
        one: false,
        value: None,
    };
    pub const POSITIVE: Facts = Facts {
        nonzero: true,
        nonneg: true,
        one: false,
        value: None,
    };
    pub const ONE: Facts = Facts {
        nonzero: true,
        nonneg: true,
        one: true,
        value: None,
    };

    /// The facts of a known number.
    pub fn of_value(v: f64) -> Facts {
        Facts {
            nonzero: v != 0.0,
            nonneg: v >= 0.0,
            one: v == 1.0,
            value: None,
        }
    }

    /// The facts of a known value, which they carry for folding.
    pub fn of_known(k: Known) -> Facts {
        let v = match k {
            Known::Int(n) => n as f64,
            Known::Real { magnitude, .. } => magnitude,
            Known::Bool(_) | Known::Invalid(_) => {
                return Facts {
                    value: Some(k),
                    ..Facts::NONE
                };
            }
        };
        Facts {
            value: Some(k),
            ..Facts::of_value(v)
        }
    }

    /// The facts that hold on both sides of a merge.
    pub fn meet(self, other: Facts) -> Facts {
        Facts {
            nonzero: self.nonzero && other.nonzero,
            nonneg: self.nonneg && other.nonneg,
            one: self.one && other.one,
            value: None,
        }
    }

    /// `self`, or the facts of exactly 1 where `one` holds.
    fn or_one(self, one: bool) -> Facts {
        if one { Facts::ONE } else { self }
    }
}

/// The type of an expression value (`09` section 5).
#[derive(Clone, Debug, PartialEq)]
pub enum Ty {
    /// A card-1 value carrying its domain and optionality (section 5.3),
    /// and its sign facts when numeric.
    Value {
        domain: ColumnType,
        opt: Optionality,
        facts: Facts,
    },
    /// A bag at one key, consumable only by combinators (section 5.4). It
    /// carries a totality so an aggregate can demand a total bag (ADR 0014).
    Bag {
        domain: ColumnType,
        opt: Optionality,
    },
    /// The **fiber**: the bag of rows at one key (ADR 0031, Decision 1).  This
    /// is the type of the `b` in `map_bags |k, b| ...`, and it matches
    /// `formal/Mensura/Core/Defs.lean`'s `rows : K -> Multiset (Row H σ)`
    /// exactly; the columnar record-of-bags of ADR 0015 is the *presentation*
    /// (see [`Ty::project`]), not the model.
    ///
    /// It carries each field's domain and optionality, so member access can
    /// hand back today's [`Ty::Bag`] unchanged.  Deliberately *not* a `Bag` of
    /// `Record`: nested collections do not arrive by the back door (Decision
    /// 10).  A rows value never enters a column and is not user-writable in
    /// type position; it is constructible only where groups are.
    Rows(BTreeMap<String, Ty>),
    /// A row (fields are `Value`) or a group (fields are `Bag`).
    Record(BTreeMap<String, Ty>),
    /// A const function (ADR 0030).  It carries its closure, so a saturated
    /// application is typed by binding the parameters to the arguments'
    /// types and re-typing the body at each call site: exact, per-site, no
    /// inference.  A function never enters a column and cannot be ascribed.
    Fn(Arc<TyClosure>),
    /// An orderable value marked **descending** (ADR 0031, Decision 7): the
    /// order dual, `desc e`.  Orderable in, orderable out.
    ///
    /// A variant rather than a flag on [`Ty::Value`], for the same reason
    /// [`Ty::Rows`] is one: a descending marker must never reach a column, and
    /// making it a distinct inhabitant gets that exclusion *by construction*,
    /// since `column_of` is the only door to storage and matches exhaustively.
    /// A flag would instead be silently *accepted* everywhere a `Ty::Value` is
    /// destructured, which is the wrong default for a checker-internal notion.
    /// It is not a `ColumnType` either: that is the storable vocabulary, and
    /// this is precisely a thing that cannot be stored.
    ///
    /// Never ascribable, and that falls out free: `desc` has no spelling in
    /// type position.  Because the marker sits on *values*, direction is
    /// per-component, which is what lets `|r| (r.date, desc r.priority)` mean
    /// `ORDER BY date ASC, priority DESC`.
    Desc(Box<Ty>),
    /// A **lexicographic order key** `(a, desc b, ...)` (ADR 0078): two or
    /// more components, each a `Value` or a `Desc`, flattened.  Like `Desc`
    /// it is consumed only by the order-key sites and never stored, so it
    /// is not a value tuple and ADR 0030's `f (a, b)` is untouched.
    Lex(Vec<Ty>),
    /// A **builtin** function value (ADR 0031, Decision 11).  `fold`, `scan`,
    /// and `map` have function types but no lambda bodies: the language has no
    /// recursion and cannot express bag iteration, so they are primitives
    /// whose *types* are function-shaped.
    ///
    /// A builtin cannot be a [`Ty::Fn`], because a `TyClosure` is a lambda
    /// body rather than an arrow: there is nothing to re-type per call site.
    /// Nor is it a uniform arrow, since each slot has its own rule (a combiner
    /// token, then functions, then the bag).  So it carries the primitive's
    /// identity plus the arguments already applied, and each application step
    /// consults the primitive's own table.  A partial application is an
    /// ordinary value, which is what lets a bundled module write
    /// `let sum { fold `+` (|v| v) }`.
    Builtin(Arc<PartialBuiltin>),
}

/// Which primitive a [`Ty::Builtin`] is.  The set is closed and extends by
/// decision record, exactly as the combiner table does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    /// `fold : combiner -> (element -> value) -> bag -> value`
    /// (ADR 0031, Decision 4).  Gated by ADR 0029's Stage 1, proved in
    /// `formal/Mensura/Fold.lean`.
    Fold,
    /// `scan : combiner -> (row -> value) -> (row -> key) -> rows -> bag`
    /// (ADR 0031, Decision 7).  The ordered sibling: same combiner table, same
    /// mapper, plus an order key, emitting every intermediate where `fold`
    /// keeps the last.
    ///
    /// Both lambdas take a **row**, and the trailing argument is the fiber
    /// rather than a projected bag.  That is forced rather than chosen: sorting
    /// values by a sibling column requires seeing the row that carries both, so
    /// a projected bag (a bag of bare scalars) has nothing left to order by.
    /// ADR 0031 Decision 8 writes the derived bindings with a `(|v| v)` mapper,
    /// which cannot typecheck for this reason; the value extractor comes from
    /// the call site instead.  Gated by ADR 0029's Stage 2, proved in
    /// `formal/Mensura/Arranged.lean`.
    ///
    /// The key is an ordinary *argument* rather than a `by` clause, because a
    /// clause cannot be partially applied and the derived vocabulary is
    /// partial applications (`let cumsum { scan `+` (|v| v) }`).
    Scan,
    /// `prescan`, the exclusive scan (Blelloch's naming): position `i` carries
    /// the fold of the proper prefix `1..i-1`, so its first output is the
    /// combiner's identity, or *missing* for an identity-free row.  That is
    /// where `lag`'s missing first row comes from, and it falls out of the
    /// identity-and-emptiness rule rather than being designed
    /// (`Mensura.prescanBag`).
    Prescan,
    /// `fold_by : (T -> T -> T) -> (row -> T) -> (row -> key) -> rows -> T`
    /// (ADR 0069): the ordered fold, `scan`'s many-to-one sibling.  The key
    /// fixes the order, so the combiner needs no law and may be any curried
    /// function of two arguments, besides a backticked table operator.
    /// Proved in `formal/Mensura/Arranged.lean` (`foldByFiber`).
    FoldBy,
    /// `map_ranked : (element -> W) -> (W -> W -> element -> value) ->
    /// (element -> key) -> bag -> bag` (ADR 0071): `map` whose mapper also
    /// receives the total weight strictly below the element's key and the
    /// total through it.  Peers get equal arguments, so the key needs no tie
    /// discharge.  Proved in `formal/Mensura/Arranged.lean` (`rankedBag`).
    MapRanked,
    /// `map : (element -> value) -> bag -> bag` (ADR 0031, Decision 3): the
    /// projection functor, the explicit form of `b.x`.  Order-free, so it is
    /// not derivable from `fold` or `scan`.
    Map,
    /// `try : T -> T!` (ADR 0060 decision 2): an unrepresentable result
    /// anywhere in the evaluation of its argument is a failed value.
    Try,
    /// The `math` module's primitives (ADR 0061 decision 7).  Their names
    /// are reserved (`__sqrt`), which only a bundled module's source can
    /// spell, so a program reaches them as `math.sqrt` and the rest.
    Abs,
    Sqrt,
    Exp,
    Ln,
    Div,
    Mod,
    /// `math.round digits x` and `math.round_even digits x`: `x` to
    /// `digits` decimal digits, ties away from zero or to even, decided on
    /// the exact binary value.
    Round,
    RoundEven,
    /// The `calendar` module's primitives (ADR 0061 decision 8), named
    /// like `math`'s.
    Year,
    Month,
    Day,
    AddDays,
    AddMonths,
    DateIn,
    /// The wall clock's parts and day, the day count, and the two zone
    /// crossings of ADR 0073.
    Hour,
    Minute,
    Second,
    DateOf,
    DaysBetween,
    DateTimeIn,
    InstantIn,
    /// The `unicode` module's primitives (ADR 0061 decision 9).
    Lower,
    Upper,
    Trim,
    Contains,
    StartsWith,
    EndsWith,
    ByteLength,
    CodePoints,
    /// `unicode.join s a b` (ADR 0069): `a`, then `s`, then `b`, as NFC.
    Join,
}

/// The fixed signature of a `calendar` or `unicode` primitive: its argument
/// domains, its result domain, whether the data can make it undefined (so
/// it adds `!`), and the facts of its result.
struct Signature {
    args: &'static [ColumnType],
    result: ColumnType,
    undefined: bool,
    facts: Facts,
}

impl Builtin {
    /// Every primitive, as the initial environment holds them.
    pub const ALL: [Builtin; 37] = [
        Builtin::Fold,
        Builtin::Scan,
        Builtin::Prescan,
        Builtin::FoldBy,
        Builtin::MapRanked,
        Builtin::Map,
        Builtin::Try,
        Builtin::Abs,
        Builtin::Sqrt,
        Builtin::Exp,
        Builtin::Ln,
        Builtin::Div,
        Builtin::Mod,
        Builtin::Round,
        Builtin::RoundEven,
        Builtin::Year,
        Builtin::Month,
        Builtin::Day,
        Builtin::AddDays,
        Builtin::AddMonths,
        Builtin::DateIn,
        Builtin::Hour,
        Builtin::Minute,
        Builtin::Second,
        Builtin::DateOf,
        Builtin::DaysBetween,
        Builtin::DateTimeIn,
        Builtin::InstantIn,
        Builtin::Lower,
        Builtin::Upper,
        Builtin::Trim,
        Builtin::Contains,
        Builtin::StartsWith,
        Builtin::EndsWith,
        Builtin::ByteLength,
        Builtin::CodePoints,
        Builtin::Join,
    ];

    /// The signature of a primitive whose arguments and result have fixed
    /// domains, which is every `calendar` and `unicode` primitive.
    fn signature(self) -> Option<Signature> {
        use ColumnType::{Bool, Date, DateTime, Instant, Int, Real, Text};
        const NONNEG: Facts = Facts {
            nonzero: false,
            nonneg: true,
            one: false,
            value: None,
        };
        let sig = |args, result, undefined, facts| {
            Some(Signature {
                args,
                result,
                undefined,
                facts,
            })
        };
        match self {
            // Defined everywhere; past the `real` range is unrepresentable.
            Builtin::Round | Builtin::RoundEven => sig(&[Int, Real], Real, false, Facts::NONE),
            // A year, a month, and a day of the month are each at least 1.
            Builtin::Year | Builtin::Month | Builtin::Day => {
                sig(&[Date], Int, false, Facts::POSITIVE)
            }
            // Out of range is unrepresentable (ADR 0060), not undefined.
            Builtin::AddDays | Builtin::AddMonths => sig(&[Int, Date], Date, false, Facts::NONE),
            // An unknown zone is undefined.
            Builtin::DateIn => sig(&[Text, Instant], Date, true, Facts::NONE),
            // The clock's parts lie in 0 to 59 (ADR 0073).
            Builtin::Hour | Builtin::Minute | Builtin::Second => {
                sig(&[DateTime], Int, false, NONNEG)
            }
            Builtin::DateOf => sig(&[DateTime], Date, false, Facts::NONE),
            Builtin::DaysBetween => sig(&[Date, Date], Int, false, Facts::NONE),
            // An unknown zone is undefined, and for `instant_in` a reading
            // the clock skips or repeats; a const zone settles the first,
            // and a fixed-offset one the second (`zone_settles`).
            Builtin::DateTimeIn => sig(&[Text, Instant], DateTime, true, Facts::NONE),
            Builtin::InstantIn => sig(&[Text, DateTime], Instant, true, Facts::NONE),
            Builtin::Lower | Builtin::Upper | Builtin::Trim => {
                sig(&[Text], Text, false, Facts::NONE)
            }
            Builtin::Contains | Builtin::StartsWith | Builtin::EndsWith => {
                sig(&[Text, Text], Bool, false, Facts::NONE)
            }
            Builtin::ByteLength | Builtin::CodePoints => sig(&[Text], Int, false, NONNEG),
            Builtin::Join => sig(&[Text, Text, Text], Text, false, Facts::NONE),
            _ => None,
        }
    }

    /// Whether this is a module's primitive, named with a reserved `__`
    /// name that only a bundled module's source can spell (ADR 0061
    /// decision 1).
    pub fn is_reserved(self) -> bool {
        mensura_syntax::is_reserved(self.name())
    }

    /// The module that wraps this primitive, the only scope it is in
    /// (ADR 0075 decision 4); `None` for an intrinsic.
    pub fn module(self) -> Option<&'static str> {
        if !self.is_reserved() {
            return None;
        }
        self.surface().split_once('.').map(|(m, _)| m)
    }

    /// The spelling a program uses, for diagnostics: the module member
    /// for a module's primitive.
    pub fn surface(self) -> &'static str {
        match self {
            Builtin::Abs => "math.abs",
            Builtin::Sqrt => "math.sqrt",
            Builtin::Exp => "math.exp",
            Builtin::Ln => "math.ln",
            Builtin::Div => "math.div",
            Builtin::Mod => "math.mod",
            Builtin::Round => "math.round",
            Builtin::RoundEven => "math.round_even",
            Builtin::Year => "calendar.year",
            Builtin::Month => "calendar.month",
            Builtin::Day => "calendar.day",
            Builtin::AddDays => "calendar.add_days",
            Builtin::AddMonths => "calendar.add_months",
            Builtin::DateIn => "calendar.date_in",
            Builtin::Hour => "calendar.hour",
            Builtin::Minute => "calendar.minute",
            Builtin::Second => "calendar.second",
            Builtin::DateOf => "calendar.date_of",
            Builtin::DaysBetween => "calendar.days_between",
            Builtin::DateTimeIn => "calendar.datetime_in",
            Builtin::InstantIn => "calendar.instant_in",
            Builtin::Lower => "unicode.lower",
            Builtin::Upper => "unicode.upper",
            Builtin::Trim => "unicode.trim",
            Builtin::Contains => "unicode.contains",
            Builtin::StartsWith => "unicode.starts_with",
            Builtin::EndsWith => "unicode.ends_with",
            Builtin::ByteLength => "unicode.byte_length",
            Builtin::CodePoints => "unicode.code_points",
            Builtin::Join => "unicode.join",
            other => other.name(),
        }
    }

    /// The surface spelling, for diagnostics and for the initial environment.
    pub fn name(self) -> &'static str {
        match self {
            Builtin::Fold => "fold",
            Builtin::Scan => "scan",
            Builtin::Prescan => "prescan",
            Builtin::FoldBy => "fold_by",
            Builtin::MapRanked => "map_ranked",
            Builtin::Map => "map",
            Builtin::Try => "try",
            Builtin::Abs => "__abs",
            Builtin::Sqrt => "__sqrt",
            Builtin::Exp => "__exp",
            Builtin::Ln => "__ln",
            Builtin::Div => "__div",
            Builtin::Mod => "__mod",
            Builtin::Round => "__round",
            Builtin::RoundEven => "__round_even",
            Builtin::Year => "__year",
            Builtin::Month => "__month",
            Builtin::Day => "__day",
            Builtin::AddDays => "__add_days",
            Builtin::AddMonths => "__add_months",
            Builtin::DateIn => "__date_in",
            Builtin::Hour => "__hour",
            Builtin::Minute => "__minute",
            Builtin::Second => "__second",
            Builtin::DateOf => "__date_of",
            Builtin::DaysBetween => "__days_between",
            Builtin::DateTimeIn => "__datetime_in",
            Builtin::InstantIn => "__instant_in",
            Builtin::Lower => "__lower",
            Builtin::Upper => "__upper",
            Builtin::Trim => "__trim",
            Builtin::Contains => "__contains",
            Builtin::StartsWith => "__starts_with",
            Builtin::EndsWith => "__ends_with",
            Builtin::ByteLength => "__byte_length",
            Builtin::CodePoints => "__code_points",
            Builtin::Join => "__join",
        }
    }

    /// How many arguments saturate this primitive.
    pub fn arity(self) -> usize {
        match self {
            // combiner, mapper, bag
            Builtin::Fold => 3,
            // combiner, mapper, key, rows.  The bag stays last so a scan pipes
            // (ADR 0018) and so the derived bindings are partial applications.
            Builtin::Scan | Builtin::Prescan | Builtin::FoldBy => 4,
            // weight, mapper, key, bag: `fold_by`'s positions (ADR 0071).
            Builtin::MapRanked => 4,
            // mapper, bag
            Builtin::Map => 2,
            Builtin::Try | Builtin::Abs | Builtin::Sqrt | Builtin::Exp | Builtin::Ln => 1,
            Builtin::Div | Builtin::Mod => 2,
            other => other.signature().map_or(0, |s| s.args.len()),
        }
    }

    /// Which slot takes a backticked combiner rather than a value, if any.
    ///
    /// It is the first slot for every primitive that has one, but asking the
    /// question per primitive (rather than testing `applied.is_empty()` at the
    /// call site) keeps the slot layout beside [`Builtin::arity`], where a
    /// reader adding a primitive looks, so the two cannot drift.
    pub fn combiner_slot(self) -> Option<usize> {
        match self {
            Builtin::Fold | Builtin::Scan | Builtin::Prescan | Builtin::FoldBy => Some(0),
            _ => None,
        }
    }

    /// Whether this primitive orders its bag, hence takes a key.
    pub fn is_ordered(self) -> bool {
        matches!(
            self,
            Builtin::Scan | Builtin::Prescan | Builtin::FoldBy | Builtin::MapRanked
        )
    }

    /// The primitive a name denotes, if any.  The set is closed, so this is
    /// also the test for "is this an intrinsic reduction".
    pub fn from_name(name: &str) -> Option<Builtin> {
        Builtin::ALL.into_iter().find(|b| b.name() == name)
    }
}

/// A builtin with the arguments applied so far: the value form of a partial
/// application (ADR 0030's currying, at a primitive).  Saturating it types the
/// result; short of that it stays a function value.
#[derive(Clone, Debug, PartialEq)]
pub struct PartialBuiltin {
    pub which: Builtin,
    /// The argument *types* bound so far, in order.  A combiner slot records
    /// the operator it quoted rather than a type, since a combiner is not a
    /// value.
    pub applied: Vec<BuiltinArg>,
    /// A zone argument written as a string literal, checked against the
    /// bundled database when applied: its canonical name (ADR 0073).
    pub zone: Option<&'static str>,
}

/// One argument already applied to a builtin.
#[derive(Clone, Debug, PartialEq)]
pub enum BuiltinArg {
    /// A backticked operator from the closed combiner table.
    Combiner(BinOp),
    /// Any other argument, kept as its type.
    Ty(Ty),
}

/// The checker's view of a closure (ADR 0030): the lambda plus the
/// definition-site name environment, at the type level.  `names` holds the
/// bindings *local* to the definition (captured block locals, enclosing
/// lambda parameters, and for a module's closure the siblings it names);
/// free top-level names resolve through the definition site's ambient at
/// application time instead, which is what keeps a program's top-level
/// bindings order-independent (`add1`'s body may reference `add` declared
/// later).
#[derive(Clone, Debug, PartialEq)]
pub struct TyClosure {
    /// One name, or n names for the tupled form `|a, b| e`, which binds a
    /// single n-tuple parameter (ADR 0030, Decision 2).
    pub params: Vec<Ident>,
    pub body: Expr,
    pub names: BTreeMap<String, Ty>,
    /// The **bundled module** whose source the body was parsed from, or
    /// `None` for the file being checked.  The body types in the module's
    /// scope, never the caller's (ADR 0075 decision 1).  Spans carry no file
    /// identity yet, so a body diagnostic from such a closure cannot be
    /// rendered against the importing file: [`apply_closure`] reports it at
    /// the call's argument instead.
    pub scope: Option<Arc<ModuleScope>>,
    /// Whether the closure is a function body checked per call: a const
    /// function or a bundled module's binding, or a lambda one of them
    /// creates.  A dead discharge is not an error in it, since one call may
    /// need a discharge another does not (ADR 0077 decision 6).
    pub shared: bool,
}

impl TyClosure {
    /// Whether the body comes from a bundled module's source.
    pub fn foreign(&self) -> bool {
        self.scope.is_some()
    }
}

impl Ty {
    /// This type as it enters an importer's ambient from a **bundled
    /// module**.  A function already carries its module's scope; only a
    /// zone-taking primitive changes, below.
    pub fn from_module(self) -> Ty {
        match self {
            // A member that is a zone-taking primitive, eta-expanded, is the
            // primitive itself, so that its call site's zone argument is
            // seen as written and a literal zone is checked (ADR 0073).
            Ty::Fn(c) if eta_primitive(&c).is_some_and(Builtin::takes_zone) => {
                Ty::Builtin(Arc::new(PartialBuiltin {
                    which: eta_primitive(&c).expect("just matched"),
                    applied: Vec::new(),
                    zone: None,
                }))
            }
            other => other,
        }
    }

    /// Project a field out of the fiber: the sugar equation of ADR 0031,
    /// Decision 2, stated once.
    ///
    /// ```text
    /// b.x  ==  map (|r| r.x) b
    /// ```
    ///
    /// In `formal/` this is `Multiset.map` at a field projection.  It is
    /// well defined because the fiber's columns are jointly indexed by the
    /// group's rows; that alignment is *provenance*, not structure a type
    /// could carry, which is why there is no generic `zip` of two arbitrary
    /// bags (ADR 0031, Alternatives).  Do not generalize it.
    fn project(fields: &BTreeMap<String, Ty>, field: &str) -> Option<Ty> {
        fields.get(field).cloned()
    }

    /// `Some(domain)` iff this is a card-1, not-missing value: the gate the
    /// scalar rule checks (section 5.3).
    pub fn known_value_domain(&self) -> Option<&ColumnType> {
        match self {
            Ty::Value {
                domain,
                opt: Optionality::Total,
                ..
            } => Some(domain),
            _ => None,
        }
    }
}

/// **The closed combiner table** (ADR 0031, Decision 6).
///
/// A backticked operator is admitted as a combiner only if it appears here.
/// The set is closed on purpose: a fold over an *unordered* bag is
/// deterministic only for associative-commutative combiners, and those are
/// laws no checker can verify on a user lambda, so the algebra is compiler
/// knowledge rather than something a call site asserts.  The mapper, by
/// contrast, stays fully open, because its obligation is a type check.  That
/// asymmetry (a law versus a type) is the whole design.
///
/// Each row records what the checker needs: which primitives admit it, the
/// identity it fabricates (as the empty case's answer, so `None` means the
/// result is optional there), and the domain property both operands need.
/// The identity and absorber columns of the ADR's table play opposite roles:
/// an absorber is *read* (a licensed short-circuit, invisible to typing),
/// while an identity is *written*, so only the identity is modelled here.
struct CombinerRow {
    op: BinOp,
    /// Spelled as the surface writes it inside backticks.
    spelling: &'static str,
    /// Whether `fold` admits this row.  A fold reduces an *unordered* bag, so
    /// it needs commutativity as well as associativity: without it the answer
    /// would depend on how the executor happened to shard the bag.  Stated as
    /// an admission rather than derived from a `commutative` flag, because the
    /// call site's question is "does this row admit this primitive", which is
    /// what `09-typing-reference.md` section 5.4's "admitted under" column
    /// answers, and because the algebra behind an admission is this table's
    /// knowledge rather than a fact to be re-derived per use.
    folds: bool,
    /// Whether `scan` admits this row.  Every row does: a scan's key supplies
    /// the order a bag lacks, so associativity alone suffices, and that is
    /// what lets the tacks be combiners at all (ADR 0029 Decision 10's
    /// ordered-only column, ADR 0031 Decision 6).
    scans: bool,
    /// Whether the domain carries an identity for this operator, i.e. whether
    /// the empty bag has a true answer.  `<<`/`>>` have none ("there is no
    /// smallest element of nothing"), which is what the `Option` completion of
    /// `formal/Mensura/Fold.lean` exists for.
    has_identity: bool,
    /// The property both operands' shared domain must have.
    domain: CombinerDomain,
}

/// The domain restriction a combiner row carries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CombinerDomain {
    /// Any numeric domain, dimension included: `+` requires equal dimensions
    /// and preserves them, so `sum` works at every dimension.
    Numeric,
    /// **Dimensionless** numerics only (`int`, bare `real`).  A fold's
    /// accumulator type must be invariant, and dimensioned `*` *adds* exponent
    /// vectors (ADR 0026), so folding it would give a product whose dimension
    /// depends on the bag's cardinality, which no static type can carry.
    DimensionlessNumeric,
    /// Any orderable domain, dimension included.
    Orderable,
    /// `bool` only.
    Boolean,
    /// No restriction: the tacks discard a value rather than inspect it.
    Any,
}

/// The table.  It extends by ADR, never by a user assertion.
const COMBINERS: [CombinerRow; 8] = [
    CombinerRow {
        op: BinOp::Add,
        spelling: "+",
        folds: true,
        scans: true,
        has_identity: true,
        domain: CombinerDomain::Numeric,
    },
    CombinerRow {
        op: BinOp::Mul,
        spelling: "*",
        folds: true,
        scans: true,
        has_identity: true,
        domain: CombinerDomain::DimensionlessNumeric,
    },
    CombinerRow {
        op: BinOp::Min,
        spelling: "<<",
        folds: true,
        scans: true,
        has_identity: false,
        domain: CombinerDomain::Orderable,
    },
    CombinerRow {
        op: BinOp::Max,
        spelling: ">>",
        folds: true,
        scans: true,
        has_identity: false,
        domain: CombinerDomain::Orderable,
    },
    CombinerRow {
        op: BinOp::Or,
        spelling: "or",
        folds: true,
        scans: true,
        has_identity: true,
        domain: CombinerDomain::Boolean,
    },
    CombinerRow {
        op: BinOp::And,
        spelling: "and",
        folds: true,
        scans: true,
        has_identity: true,
        domain: CombinerDomain::Boolean,
    },
    CombinerRow {
        op: BinOp::KeepLeft,
        spelling: "<:",
        folds: false,
        scans: true,
        has_identity: false,
        domain: CombinerDomain::Any,
    },
    CombinerRow {
        op: BinOp::KeepRight,
        spelling: ":>",
        folds: false,
        scans: true,
        has_identity: false,
        domain: CombinerDomain::Any,
    },
];

impl CombinerRow {
    /// Whether this row admits `which`.  The call site asks the admission
    /// question directly rather than re-deriving it from an algebraic
    /// property, so the reason a row is refused lives in the table (with the
    /// documented column it mirrors) instead of at each use.
    fn admits(&self, which: Builtin) -> bool {
        match which {
            Builtin::Fold => self.folds,
            Builtin::Scan | Builtin::Prescan => self.scans,
            // The key fixes the order, so every row folds in it (ADR 0069).
            Builtin::FoldBy => true,
            // The others have no combiner slot, so the question does not
            // arise.
            _ => false,
        }
    }
}

fn combiner_row(op: BinOp) -> Option<&'static CombinerRow> {
    COMBINERS.iter().find(|row| row.op == op)
}

/// Whether the combiner table gives this row an identity: whether the empty
/// bag has a true answer at this operator (ADR 0031 Decision 6).
///
/// The one part of the table `dense` needs (ADR 0038 decision 2), exposed as
/// a question rather than as the table, so the rows stay in one place: a
/// column whose combiner has an identity fills with it and stays total, and
/// every other column goes optional because there is no minimum of nothing.
pub fn combiner_has_identity(op: BinOp) -> bool {
    combiner_row(op).is_some_and(|row| row.has_identity)
}

/// The combiner a reducing field reduces at, when its defining expression is
/// a **single** fold application (ADR 0038 decision 2).
///
/// Recognition is syntactic plus the const resolution the checker already
/// does, and it accepts exactly three spellings, which are three spellings of
/// one thing:
///
/// * `#b`, cardinality, which is a fold at `+` over ones (ADR 0031
///   Decision 9, ADR 0052), so a filled row counts zero rows;
/// * `fold `+` (|v| v) b.x`, written out;
/// * `bag.sum b.x` and its siblings, which are const bindings that resolve to
///   the same partial application (ADR 0031 Decision 8).  A binding enters
///   the ambient eta-expanded, a one-parameter closure whose body applies
///   that partial `fold` to the parameter, so the callee is looked through
///   one such closure.
///
/// Everything else, compound expressions included, has no single combiner and
/// gets no entry.  That is the whole rule: `(bag.sum b.v) / cast[real] #b` is
/// two folds joined by a division, and filling its parts from their
/// identities would compute `0 / 0.0`, so absence is the honest answer and
/// the caller makes the column optional.
pub fn field_reduction(ctx: &Context, expr: &Expr) -> Option<BinOp> {
    if let ExprKind::Unary(UnOp::Card, _) = &expr.kind {
        return Some(BinOp::Add);
    }
    // Anything else must be an application whose callee is a `fold` waiting
    // only for its bag.  Asking the callee rather than walking the spine is
    // what makes the bundled bindings free: `bag.sum` *is* that callee.
    let ExprKind::App(callee, _) = &expr.kind else {
        return None;
    };
    let partial = match type_expr(ctx, callee).ok()? {
        Ty::Builtin(partial) => partial,
        // `bag.sum` as it reaches a call site: `|x| fold `+` (|v| v) x`.
        Ty::Fn(c) => {
            let [param] = c.params.as_slice() else {
                return None;
            };
            let ExprKind::App(inner, arg) = &c.body.kind else {
                return None;
            };
            if !matches!(&arg.kind, ExprKind::Name(n) if *n == param.name) {
                return None;
            }
            match type_expr(&ctx.for_closure_body(&c, Vec::new()), inner).ok()? {
                Ty::Builtin(partial) => partial,
                _ => return None,
            }
        }
        _ => return None,
    };
    if partial.which != Builtin::Fold || partial.applied.len() + 1 != Builtin::Fold.arity() {
        return None;
    }
    match partial.applied.first() {
        Some(BuiltinArg::Combiner(op)) => Some(*op),
        _ => None,
    }
}

/// Resolve a backticked token against the table.  An unknown combiner names
/// the table, since the set is closed and the writer cannot extend it.
fn resolve_combiner(raw: &str, span: Span) -> Result<BinOp, Vec<TypeError>> {
    match COMBINERS.iter().find(|row| row.spelling == raw) {
        Some(row) => Ok(row.op),
        None => {
            let known = COMBINERS
                .iter()
                .map(|row| format!("`{}`", row.spelling))
                .collect::<Vec<_>>()
                .join(", ");
            Err(vec![TypeError::new(
                format!("`{raw}` is not a combiner; the table is {known}"),
                span,
            )])
        }
    }
}

/// A type-checking diagnostic, located by span. Mirrors `ResolveError`.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeError {
    pub message: String,
    pub span: Span,
    /// Context for the error at other spans, such as the call whose body
    /// it is in; not errors of their own.
    pub notes: Vec<Note>,
}

/// A secondary location of a diagnostic, with what happens there.
#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub message: String,
    pub span: Span,
}

impl TypeError {
    pub(crate) fn new(message: impl Into<String>, span: Span) -> Self {
        TypeError {
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }
}

/// The ambient value environment (`12-modules-and-imports.md`): names in
/// scope at every expression site before a lambda binds its parameters.
/// It holds the seven intrinsic base units ([`intrinsics`]), and the
/// resolver extends it with top-level const bindings and imported modules
/// (each module a [`Ty::Record`] of its members, so `si.km` types through
/// ordinary member access).
pub type Ambient = BTreeMap<String, Ty>;

/// The intrinsic initial environment (ADR 0026, Decision 6; ADR 0027,
/// Decision 4): the seven base units, each a total dimensioned value of
/// its base dimension.
pub fn intrinsics() -> Ambient {
    let mut env: Ambient = BASE_UNITS
        .iter()
        .map(|unit| {
            let dim = Dimension::of_base_unit(unit).expect("a base unit has a base dimension");
            (
                unit.to_string(),
                Ty::Value {
                    domain: ColumnType::Quantity(dim),
                    opt: Optionality::Total,
                    // A unit is exactly 1 (ADR 0056 decision 7), and it
                    // folds (ADR 0077 decision 3).
                    facts: Facts::of_known(Known::Real {
                        magnitude: 1.0,
                        dim,
                    }),
                },
            )
        })
        .collect();
    // The primitives (ADR 0031, Decision 11).  They are *values* in the
    // initial environment, not a parser special form, which is what lets a
    // bundled module bind their partial applications by name.  The derived
    // vocabulary (`sum`, `min`, ...) is deliberately absent: it lives in the
    // `bag` and `series` modules and is imported (Decision 8).  A module's
    // primitives are in its own scope only ([`primitives_of`]).
    env.extend(builtins(|b| !b.is_reserved()));
    env
}

/// The primitives `module` wraps, as values in its scope alone (ADR 0075
/// decision 4).
pub(crate) fn primitives_of(module: &str) -> Ambient {
    builtins(|b| b.module() == Some(module))
}

fn builtins(keep: impl Fn(Builtin) -> bool) -> Ambient {
    Builtin::ALL
        .into_iter()
        .filter(|b| keep(*b))
        .map(|which| {
            (
                which.name().to_string(),
                Ty::Builtin(Arc::new(PartialBuiltin {
                    which,
                    applied: Vec::new(),
                    zone: None,
                })),
            )
        })
        .collect()
}

/// The typing context `Gamma` (section 5.1): the named values in scope and the
/// in-scope builtins. Which builtins are in scope is a property of the context,
/// not the grammar.  Lambda parameters are bound after the ambient names, so a
/// parameter shadows an ambient name (ordinary lexical scoping; the top-level
/// collision rule is the resolver's, not this layer's).
#[derive(Clone)]
pub struct Context {
    names: BTreeMap<String, Ty>,
    /// The program's pristine ambient (intrinsics, top-level bindings,
    /// modules), before any lambda parameters.  A program's const
    /// function body types against this, never against the caller's lambda
    /// scope: the closure's free names are its captures and the top level,
    /// by lexical scoping (ADR 0030).  A module's closure types against its
    /// module's ambient instead ([`TyClosure::scope`]).
    ambient: BTreeMap<String, Ty>,
    /// Function-application nesting depth; see [`MAX_FN_DEPTH`].
    fn_depth: u32,
    /// What the enclosing table knows about its fibers, for a scan's two
    /// demands: tie-freedom of the order key (ADR 0029 Decision 11's tier 1)
    /// and completeness under a fold-admitting combiner (ADR 0037
    /// decision 5).  `None` outside a group lambda, since only there is a
    /// fiber in scope.
    fiber_facts: Option<FiberFacts>,
    /// The bundled module whose source the expression being typed came
    /// from; see [`TyClosure::scope`].  Set while typing a module closure's
    /// body, so a lambda that body creates keeps the module's scope.
    scope: Option<Arc<ModuleScope>>,
    /// The block bindings in scope (ADR 0072): the path a binding names
    /// (`let g = r.sensor`), so that a spread of `g` is a spread of the
    /// path, or `None` for a computed value, which no spread can take.
    aliases: BTreeMap<String, Option<Expr>>,
    /// Whether the expression is inside a function body checked per call
    /// ([`TyClosure::shared`]), where a dead discharge is not an error.
    in_fn_body: bool,
    /// Whether the expression is in the branch an `if` whose condition
    /// folds does not take (ADR 0079 decision 4): still checked, but a
    /// failure folding finds there is never reached.
    dead: bool,
}

/// The evidence a scan's demands can be discharged against.
///
/// A scan is deterministic only when its key is injective *on each fiber*
/// (`Mensura.IsArrangement.unique`), and under a fold-admitting combiner it is
/// honest only when the fiber is whole (ADR 0037 decision 5).  Both are
/// properties of the data, so the checker cannot decide them in general; what
/// it can do is look up the facts the table already carries.
///
/// The tracked tie fact is a **grading** (ADR 0024): a column set over which
/// the flat table is known functional.  A projection key `|r| r.c` is
/// injective on the fiber exactly when `key + {c}` contains a grading, because
/// then two rows of one fiber agreeing on `c` agreed on a full grading and are
/// the same row.  `Mensura.keyInjOn_demote_tag` is that argument, and it is
/// why the common window shape (a history keyed by entity and time, projected
/// to the entity) needs no ceremony: `demote` carries gradings unchanged.
#[derive(Clone, Debug, PartialEq)]
pub struct FiberFacts {
    /// The current key's column names.
    pub key: BTreeSet<String>,
    /// The column sets over which the flat table is known functional.
    pub gradings: BTreeSet<BTreeSet<String>>,
    /// Whether the pipeline claimed tie-freedom by fiat, for keys no grading
    /// covers (`assume { arranged }`).  The escape hatch of ADR 0029
    /// Decision 11's tier 3, which had no home until this rule needed one.
    pub assumed: bool,
    /// Whether every fiber of the enclosing table is known whole: `Complete`
    /// at the current key, or a `singletons` cardinality (a present key's
    /// single row is its whole fiber, `fiberCompleteWrt_of_functional`).
    /// Exactly the fact a reducing `map_bags` consumes (ADR 0023); the
    /// fold-admitting scans consume it too (ADR 0037 decision 5).
    pub complete: bool,
    /// Every column of the row, key columns included, for the every-column
    /// discharge (ADR 0078).
    pub columns: BTreeSet<String>,
    /// The columns an order may end in: orderable and total (a failure is
    /// never a column).
    pub orderable: BTreeSet<String>,
    /// How a missing completeness is best established here.  Set by the
    /// caller, which knows the sources.
    pub remedy: CompletenessRemedy,
}

/// The establishment a completeness diagnostic leads with: a mechanism when
/// one would discharge the demand at that point, `assume { complete }`
/// otherwise.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum CompletenessRemedy {
    /// No mechanism applies: the claim is `assume { complete }`.
    #[default]
    Assume,
    /// The table is a keyless `store` read whole, so declaring it a
    /// `registry` makes the fact hold by mechanism (ADR 0076).
    Registry(String),
    /// The table is windowed by this column over a point with a `lateness`
    /// contract, and `closed` inserted before the demanding stage checks
    /// and establishes the fact (ADR 0037 decision 4).
    Closed(String),
}

impl FiberFacts {
    /// The facts of a table's fibers.
    pub fn of(table: &TableType) -> FiberFacts {
        FiberFacts {
            key: table.key_names(),
            gradings: table.qualifiers.functional.clone(),
            assumed: table.qualifiers.arranged == Arranged::Assumed,
            complete: table.qualifiers.cardinality == Cardinality::Singletons
                || table.qualifiers.completeness == Completeness::Complete,
            columns: table
                .key_names()
                .into_iter()
                .chain(table.content.columns.iter().map(|c| c.name.clone()))
                .collect(),
            orderable: table
                .content
                .columns
                .iter()
                .filter(|c| c.domain.is_orderable() && table.qualifiers.totality.is_total(&c.name))
                .map(|c| c.name.clone())
                .collect(),
            remedy: CompletenessRemedy::Assume,
        }
    }

    /// Whether an order whose components project `projected` is tie-free.
    fn tie_free(&self, projected: &BTreeSet<String>) -> bool {
        tie_free(&self.key, &self.gradings, &self.columns, projected)
    }

    /// The remedy a tie diagnostic names first.
    fn identity_hint(&self, projected: &BTreeSet<String>) -> Option<Vec<String>> {
        identity_hint(
            &self.key,
            &self.gradings,
            &self.columns,
            &self.orderable,
            projected,
        )
    }
}

/// Whether an order is tie-free on every fiber (ADR 0078 decision 2): the
/// key columns with the projected ones contain a grading
/// (`Mensura.keyInjOn_of_gradedOn`), or cover every column
/// (`Mensura.keyInjOn_of_covers`).  A computed component projects nothing.
pub(crate) fn tie_free(
    key: &BTreeSet<String>,
    gradings: &BTreeSet<BTreeSet<String>>,
    columns: &BTreeSet<String>,
    projected: &BTreeSet<String>,
) -> bool {
    let with: BTreeSet<String> = key.union(projected).cloned().collect();
    // Functionality is monotone upward: a grading inside the union means
    // grouping by the union is also at most one row.
    gradings.iter().any(|g| g.is_subset(&with)) || columns.is_subset(&with)
}

/// The columns that, appended to an order, would make it tie-free: the
/// fewest a grading lacks, else every column it does not reach, provided
/// each may end an order.  `None` when no such ending exists.
pub(crate) fn identity_hint(
    key: &BTreeSet<String>,
    gradings: &BTreeSet<BTreeSet<String>>,
    columns: &BTreeSet<String>,
    orderable: &BTreeSet<String>,
    projected: &BTreeSet<String>,
) -> Option<Vec<String>> {
    let with: BTreeSet<String> = key.union(projected).cloned().collect();
    gradings
        .iter()
        .chain(std::iter::once(columns))
        .map(|g| g.difference(&with).cloned().collect::<Vec<_>>())
        .filter(|missing| !missing.is_empty() && missing.iter().all(|c| orderable.contains(c)))
        .min_by_key(Vec::len)
}

/// The tie diagnostic's remedy (ADR 0078): end the order in the row's
/// identity, naming the columns when the checker knows them, and only then
/// the claim.
pub(crate) fn tie_remedy(hint: Option<Vec<String>>) -> String {
    match hint {
        Some(cols) => {
            let names: Vec<String> = cols.iter().map(|c| format!("`{c}`")).collect();
            format!(
                "end the order in the columns that identify the row, here {} \
                 (an order `(a, b)` is compared component by component), or \
                 claim it with `assume {{ arranged }}`",
                names.join(", ")
            )
        }
        None => "end the order in columns that identify the row (an order \
                 `(a, b)` is compared component by component, and one that \
                 ends in a column projected out of the key, which `demote` \
                 tracks, has no ties), or claim it with `assume { arranged }`"
            .to_string(),
    }
}

impl Context {
    /// Bind a row lambda's key-first parameters `|k, r|` (ADR 0015): `kname` to
    /// the key (key columns as total values), `rname` to the value row
    /// (non-key columns as single values carrying their totality).
    pub fn row(ambient: &Ambient, kname: &str, rname: &str, table: &TableType) -> Context {
        Context {
            names: bind2(
                ambient,
                kname,
                key_record(table),
                rname,
                value_record(table),
            ),
            ambient: ambient.clone(),
            fn_depth: 0,
            fiber_facts: None,
            scope: None,
            aliases: BTreeMap::new(),
            in_fn_body: false,
            dead: false,
        }
    }

    /// Bind a group lambda's key-first parameters `|k, b|`: `kname` to the key
    /// (key columns as total values, constant within a bag), `bname` to the
    /// **fiber**, the bag of rows at that key (ADR 0031, Decision 1).
    ///
    /// `b` was the columnar record-of-bags of ADR 0015; that is now the
    /// derived presentation, reached by member access ([`Ty::project`]).  Bare
    /// `b` in a scalar position was a type error before (a record is not a
    /// value) and remains one (a bag of rows is not a value), so no existing
    /// program reads differently.
    pub fn bag(ambient: &Ambient, kname: &str, bname: &str, table: &TableType) -> Context {
        Context {
            names: bind2(ambient, kname, key_record(table), bname, fiber(table)),
            ambient: ambient.clone(),
            fn_depth: 0,
            fiber_facts: Some(FiberFacts::of(table)),
            scope: None,
            aliases: BTreeMap::new(),
            in_fn_body: false,
            dead: false,
        }
    }

    /// Record how the fiber in scope's completeness is best established,
    /// for the completeness diagnostics.
    pub(crate) fn mark_remedy(&mut self, remedy: CompletenessRemedy) {
        if let Some(facts) = &mut self.fiber_facts {
            facts.remedy = remedy;
        }
    }

    /// Bind a `split` predicate's parameter `|k|` to a record of the table's
    /// key columns as total values (the key, `09` section 6.5).
    pub fn key(ambient: &Ambient, param: &str, table: &TableType) -> Context {
        Context {
            names: bind(ambient, param, key_record(table)),
            ambient: ambient.clone(),
            fn_depth: 0,
            fiber_facts: None,
            scope: None,
            aliases: BTreeMap::new(),
            in_fn_body: false,
            dead: false,
        }
    }

    pub fn lookup(&self, name: &str) -> Option<&Ty> {
        self.names.get(name)
    }

    /// The path `e` names, with a block binding at its head replaced by the
    /// path it names: `g.name` under `let g = r.sensor` is `r.sensor.name`.
    /// `None` when `e` is not a path, or its head is a computed binding.
    pub fn follow(&self, e: &Expr) -> Option<Expr> {
        match &e.kind {
            ExprKind::Name(n) => match self.aliases.get(n) {
                Some(path) => path.clone(),
                None => Some(e.clone()),
            },
            ExprKind::Member(base, field) => Some(Expr {
                kind: ExprKind::Member(Box::new(self.follow(base)?), field.clone()),
                span: e.span,
            }),
            _ => None,
        }
    }

    /// This context with one block binding added.
    fn bind_local(&self, name: &str, ty: Ty, value: &Expr) -> Context {
        let mut out = self.clone();
        out.names.insert(name.to_string(), ty);
        out.aliases.insert(name.to_string(), self.follow(value));
        out
    }

    /// The context a branch guarded by `cond` types in: where `cond` is
    /// `truth`, each path its facts name loses the tested marker
    /// (ADR 0059) and gains the sign facts a comparison establishes
    /// (ADR 0077).  Values are immutable and only the taken branch runs,
    /// so nothing inside the branch can undo a fact.  The facts are those
    /// of `Cond.guard_sound` in `formal/Mensura/Expr/Guard.lean`.
    pub fn narrowed(&self, cond: &Expr, truth: bool) -> Option<Context> {
        let facts = guard_facts(self, cond, truth);
        if facts.is_empty() {
            return None;
        }
        let mut out = self.clone();
        for (path, fact) in facts {
            if let Some((head, rest)) = path.split_first()
                && let Some(ty) = out.names.get_mut(*head)
            {
                narrow_at(ty, rest, fact);
            }
        }
        Some(out)
    }

    /// The context a const function's body types in: the pristine ambient,
    /// the closure's definition-site names, then the bound parameters,
    /// innermost last (a parameter shadows a capture, both shadow the top
    /// level).  The caller's lambda scope is deliberately absent
    /// (ADR 0030): a body cannot read the caller's `r`.
    fn for_closure_body(&self, closure: &TyClosure, bound: Vec<(String, Ty)>) -> Context {
        // A module's closure sees its module, never the caller's names
        // (ADR 0075 decision 1).
        let mut names = match &closure.scope {
            Some(scope) => scope.ambient.clone(),
            None => self.ambient.clone(),
        };
        for (name, ty) in &closure.names {
            names.insert(name.clone(), ty.clone());
        }
        for (name, ty) in bound {
            names.insert(name, ty);
        }
        Context {
            names,
            ambient: self.ambient.clone(),
            fn_depth: self.fn_depth + 1,
            // Fiber facts describe the *enclosing table*, not the name scope,
            // so they survive into a closure body: `series.cumsum f k b`
            // applies the module's lambda, and the key `k` it forwards must
            // still be checked against the fiber it will arrange (and the
            // fiber's completeness against the combiner it will fold).
            fiber_facts: self.fiber_facts.clone(),
            // The body's lambdas keep its definition site's scope.
            scope: closure.scope.clone(),
            // A closure body is its own scope: the caller's bindings are
            // not visible in it.
            aliases: BTreeMap::new(),
            // Where the lambda was written decides, not where it is
            // applied: a view's lambda handed to `bag.count_if` is checked.
            in_fn_body: closure.shared,
            dead: self.dead,
        }
    }
}

/// A block's bindings typed into `ctx`, and its result expression
/// (ADR 0072): a block stands wherever its result may, with the bindings
/// in scope.  Nested blocks are peeled too, so the expression returned is
/// never a block.
pub fn peel_block<'e>(
    ctx: &Context,
    expr: &'e Expr,
) -> Result<(Option<Context>, &'e Expr), Vec<TypeError>> {
    let mut cur: Option<Context> = None;
    let mut e = expr;
    while let ExprKind::Block(block) = &e.kind {
        let (next, tail) = bind_block(cur.as_ref().unwrap_or(ctx), block)?;
        cur = Some(next);
        e = tail;
    }
    Ok((cur, e))
}

/// Type a value block's statements: each `let` extends the context in turn,
/// and the final expression is the result.
fn bind_block<'e>(ctx: &Context, block: &'e Block) -> Result<(Context, &'e Expr), Vec<TypeError>> {
    let err = |msg: &str, at: Span| Err(vec![TypeError::new(msg, at)]);
    let Some((Stmt::Expr(tail), lets)) = block.stmts.split_last() else {
        let (msg, at) = crate::blocks::no_result(block, "a block ends in its result expression");
        return err(&msg, at);
    };
    let mut ctx = ctx.clone();
    let mut errs = Vec::new();
    // A `let` that failed has been reported; one reading it is skipped,
    // rather than calling the name unknown.
    let mut failed: Vec<&str> = Vec::new();
    for stmt in lets {
        match stmt {
            Stmt::Let { name, value, .. }
                if failed.iter().any(|f| crate::blocks::mentions(value, f)) =>
            {
                failed.push(&name.name);
            }
            Stmt::Let { name, ty, value } => match type_binding(&ctx, ty.as_ref(), value) {
                Ok(t) => {
                    failed.retain(|f| *f != name.name);
                    ctx = ctx.bind_local(&name.name, t, value);
                }
                Err(e) => {
                    errs.extend(e);
                    failed.push(&name.name);
                }
            },
            Stmt::LetPair { span, .. } => errs.push(TypeError::new(
                "`let (a, b)` destructures a `split`'s pair, which only a view body has",
                *span,
            )),
            Stmt::Assert(e) => errs.push(TypeError::new(
                "an `assert` is not allowed inside an expression",
                e.span,
            )),
            Stmt::Expr(e) => errs.push(TypeError::new(
                "only the final expression of a block is its result; bind this \
                 one with `let`, or remove it",
                e.span,
            )),
        }
    }
    if errs.is_empty() {
        Ok((ctx, tail))
    } else {
        Err(errs)
    }
}

/// The type a block `let` binds: any value the checker types, but not a
/// record literal, a collection, or a function (ADR 0072 decision 3).
fn type_binding(
    ctx: &Context,
    ascription: Option<&TypeExpr>,
    value: &Expr,
) -> Result<Ty, Vec<TypeError>> {
    let err = |msg: &str| Err(vec![TypeError::new(msg, value.span)]);
    let mut shape = value;
    while let ExprKind::Block(b) = &shape.kind {
        match b.stmts.last() {
            Some(Stmt::Expr(e)) => shape = e,
            _ => break,
        }
    }
    match &shape.kind {
        ExprKind::Record(_) => {
            return err(
                "a record is built only where a row or a key is expected; bind \
                 its fields with separate `let`s",
            );
        }
        ExprKind::Tuple(_) => {
            return err(
                "a collection is built only where a `flat_map` body yields rows; \
                 bind its items with separate `let`s",
            );
        }
        ExprKind::Lambda { .. } => {
            return err("a function is named only at the top level, as in `let f { |x| ... }`");
        }
        _ => {}
    }
    let ty = type_expr(ctx, value)?;
    if matches!(ty, Ty::Fn(_) | Ty::Builtin(_)) {
        return err("a function is named only at the top level, as in `let f { |x| ... }`");
    }
    match ascription {
        None => Ok(ty),
        Some(declared) => ascribe(ctx, declared, ty),
    }
}

/// Check a block binding's `: T` against its value's type.  The declared
/// markers may widen the value's (`real` into `real?`), never narrow them.
fn ascribe(ctx: &Context, declared: &TypeExpr, ty: Ty) -> Result<Ty, Vec<TypeError>> {
    use mensura_syntax::TypeKind;
    let err = |msg: String| Err(vec![TypeError::new(msg, declared.span)]);
    let TypeKind::Named(tname) = &declared.kind else {
        return err(
            "a `let` inside an expression is ascribed a scalar type or an enum".to_string(),
        );
    };
    let domain = match tname.name.as_str() {
        "int" => ColumnType::Int,
        "real" => ColumnType::Real,
        "bool" => ColumnType::Bool,
        "date" => ColumnType::Date,
        "instant" => ColumnType::Instant,
        "text" => ColumnType::Text,
        other => match ctx.ambient.get(&enum_entry(other)) {
            Some(Ty::Value { domain, .. }) => domain.clone(),
            _ => {
                return err(format!(
                    "a `let` inside an expression is ascribed a scalar type or an \
                     enum, and `{other}` is neither"
                ));
            }
        },
    };
    let opt = Optionality::new(declared.optional.is_some(), declared.failing.is_some());
    match ty {
        Ty::Value {
            domain: d,
            opt: o,
            facts,
        } if d == domain
            && (!o.may_be_missing() || opt.may_be_missing())
            && (!o.may_fail() || opt.may_fail()) =>
        {
            Ok(Ty::Value {
                domain: d,
                opt,
                facts,
            })
        }
        other => err(format!(
            "this `let` is declared `{}` but its value is {}",
            type_expr_text(declared, &tname.name),
            describe_ty(&other)
        )),
    }
}

/// The text of a named type with its markers, for a diagnostic.
fn type_expr_text(t: &TypeExpr, name: &str) -> String {
    format!(
        "{name}{}{}",
        if t.optional.is_some() { "?" } else { "" },
        if t.failing.is_some() { "!" } else { "" }
    )
}

/// A path a state test narrows: a name, or member access on one
/// (ADR 0059 decision 1).
fn narrowable_path(e: &Expr) -> Option<Vec<&str>> {
    match &e.kind {
        ExprKind::Name(n) => Some(vec![n.as_str()]),
        ExprKind::Member(base, field) => {
            let mut path = narrowable_path(base)?;
            path.push(field.name.as_str());
            Some(path)
        }
        _ => None,
    }
}

/// What a guard establishes about one path: a marker removed
/// (ADR 0059) or a sign fact (ADR 0077 decision 1).
#[derive(Clone, Copy, Debug, Default)]
struct PathFact {
    no_missing: bool,
    no_invalid: bool,
    nonzero: bool,
    nonneg: bool,
}

impl PathFact {
    /// Both facts hold.
    fn union(self, other: PathFact) -> PathFact {
        PathFact {
            no_missing: self.no_missing || other.no_missing,
            no_invalid: self.no_invalid || other.no_invalid,
            nonzero: self.nonzero || other.nonzero,
            nonneg: self.nonneg || other.nonneg,
        }
    }

    /// What both facts share.
    fn common(self, other: PathFact) -> PathFact {
        PathFact {
            no_missing: self.no_missing && other.no_missing,
            no_invalid: self.no_invalid && other.no_invalid,
            nonzero: self.nonzero && other.nonzero,
            nonneg: self.nonneg && other.nonneg,
        }
    }
}

/// The facts a condition establishes, path by path.
type GuardFacts<'e> = BTreeMap<Vec<&'e str>, PathFact>;

/// Both sets of facts hold: an `and` that is true, an `or` that is false.
fn union_facts<'e>(mut a: GuardFacts<'e>, b: GuardFacts<'e>) -> GuardFacts<'e> {
    for (path, fact) in b {
        let entry = a.entry(path).or_default();
        *entry = entry.union(fact);
    }
    a
}

/// The facts both sets share: one side holds, but not which (ADR 0077
/// decision 2).
fn common_facts<'e>(a: GuardFacts<'e>, b: &GuardFacts<'e>) -> GuardFacts<'e> {
    a.into_iter()
        .filter_map(|(path, fact)| {
            let shared = fact.common(*b.get(&path)?);
            Some((path, shared))
        })
        .collect()
}

/// The facts `cond` establishes where it evaluates to `truth`
/// (ADR 0059 decision 2, ADR 0077 decisions 1, 2, and 5).  `and` and `or`
/// are strict, so each side is read on its own.
fn guard_facts<'e>(ctx: &Context, cond: &'e Expr, truth: bool) -> GuardFacts<'e> {
    let mut out = GuardFacts::new();
    match &cond.kind {
        ExprKind::Presence(base, test) if !truth => {
            if let Some(path) = narrowable_path(base) {
                let fact = PathFact {
                    no_missing: *test == Presence::Missing,
                    no_invalid: *test == Presence::Invalid,
                    ..PathFact::default()
                };
                out.insert(path, fact);
            }
        }
        ExprKind::Unary(UnOp::Not, inner) => return guard_facts(ctx, inner, !truth),
        ExprKind::Binary(op @ (BinOp::And | BinOp::Or), a, b) => {
            let fa = guard_facts(ctx, a, truth);
            let fb = guard_facts(ctx, b, truth);
            return if (*op == BinOp::And) == truth {
                union_facts(fa, fb)
            } else {
                common_facts(fa, &fb)
            };
        }
        // `(c) ?? false` is true only where `c` is present and true, and
        // the three other forms likewise (ADR 0077 decision 5).
        ExprKind::Binary(op @ (BinOp::Coalesce | BinOp::Recover), c, default) => {
            if let ExprKind::Bool(b) = default.kind
                && b != truth
            {
                let mut paths = Vec::new();
                lifted_paths(c, &mut paths);
                let removed = PathFact {
                    no_missing: *op == BinOp::Coalesce,
                    no_invalid: *op == BinOp::Recover,
                    ..PathFact::default()
                };
                let present = paths.into_iter().map(|p| (p, removed)).collect();
                return union_facts(present, guard_facts(ctx, c, truth));
            }
        }
        ExprKind::Binary(
            op @ (BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne),
            lhs,
            rhs,
        ) => {
            // Each side that is a path learns from the other; `0.0 < p`
            // reads as `p > 0.0`.
            for (p, e, op) in [(lhs, rhs, *op), (rhs, lhs, flip(*op))] {
                if let Some(path) = narrowable_path(p)
                    && let Some(fact) = comparison_fact(ctx, p, op, e, truth)
                {
                    out = union_facts(out, GuardFacts::from([(path, fact)]));
                }
            }
        }
        _ => {}
    }
    out
}

/// The comparison with its operands exchanged: `e < p` is `p > e`.
fn flip(op: BinOp) -> BinOp {
    match op {
        BinOp::Lt => BinOp::Gt,
        BinOp::Le => BinOp::Ge,
        BinOp::Gt => BinOp::Lt,
        BinOp::Ge => BinOp::Le,
        other => other,
    }
}

/// The sign facts `p op e` gives the path `p` where it evaluates to
/// `truth` (ADR 0077 decision 1).  Where it is false the converse
/// comparison holds, since the orderings are total on present values.
/// `==` and `!=` give facts only on an `int`, since a `real` has no
/// equality.
fn comparison_fact(ctx: &Context, p: &Expr, op: BinOp, e: &Expr, truth: bool) -> Option<PathFact> {
    let Ok(Ty::Value { domain, .. }) = type_expr(ctx, p) else {
        return None;
    };
    let ordered = matches!(
        domain,
        ColumnType::Int | ColumnType::Real | ColumnType::Quantity(_)
    );
    let ef = match type_expr(ctx, e) {
        Ok(Ty::Value { facts, .. }) => facts,
        _ => return None,
    };
    // `e` is a constant with this sign.
    let constant = |sign: fn(Facts) -> bool| ef.value.is_some() && sign(ef);
    let sign = |nonzero: bool, nonneg: bool| PathFact {
        nonzero,
        nonneg,
        ..PathFact::default()
    };
    let op = match (op, truth) {
        (op, true) => op,
        (BinOp::Lt, false) => BinOp::Ge,
        (BinOp::Le, false) => BinOp::Gt,
        (BinOp::Gt, false) => BinOp::Le,
        (BinOp::Ge, false) => BinOp::Lt,
        (BinOp::Eq, false) => BinOp::Ne,
        (BinOp::Ne, false) => BinOp::Eq,
        _ => return None,
    };
    match op {
        BinOp::Gt if ordered => Some(sign(ef.nonneg, ef.nonneg)),
        BinOp::Ge if ordered => Some(sign(ef.nonneg && ef.nonzero, ef.nonneg)),
        // `p < e` with `e <= 0`, and `p <= e` with `e < 0`.
        BinOp::Lt if ordered => Some(sign(constant(|f| !(f.nonzero && f.nonneg)), false)),
        BinOp::Le if ordered => Some(sign(constant(|f| !f.nonneg), false)),
        BinOp::Eq if domain == ColumnType::Int => Some(sign(ef.nonzero, ef.nonneg)),
        BinOp::Ne if domain == ColumnType::Int => Some(sign(constant(|f| !f.nonzero), false)),
        _ => None,
    }
}

/// The paths whose absence or failure a value inherits: those under
/// operators that lift (ADR 0039 decision 1, ADR 0056 decision 2).  A
/// test, a discharge, an application, and an `if` are not entered, which
/// only withholds a fact.
fn lifted_paths<'e>(e: &'e Expr, out: &mut Vec<Vec<&'e str>>) {
    if let Some(path) = narrowable_path(e) {
        out.push(path);
        return;
    }
    match &e.kind {
        ExprKind::Unary(UnOp::Neg | UnOp::Not, a) => lifted_paths(a, out),
        ExprKind::Binary(op, a, b)
            if !matches!(
                op,
                BinOp::Coalesce | BinOp::Recover | BinOp::Pipe | BinOp::In
            ) =>
        {
            lifted_paths(a, out);
            lifted_paths(b, out);
        }
        _ => {}
    }
}

/// Remove the markers `fact` rules out from the value at `path` inside
/// `ty`, and add its sign facts.
fn narrow_at(ty: &mut Ty, path: &[&str], fact: PathFact) {
    match (ty, path.split_first()) {
        (Ty::Value { opt, facts, .. }, None) => {
            *opt = Optionality::new(
                opt.may_be_missing() && !fact.no_missing,
                opt.may_fail() && !fact.no_invalid,
            );
            facts.nonzero |= fact.nonzero;
            facts.nonneg |= fact.nonneg;
        }
        (Ty::Record(fields), Some((head, rest))) => {
            if let Some(field) = fields.get_mut(*head) {
                narrow_at(field, rest, fact);
            }
        }
        _ => {}
    }
}

fn bind(ambient: &Ambient, param: &str, ty: Ty) -> BTreeMap<String, Ty> {
    let mut names = ambient.clone();
    names.insert(param.to_string(), ty);
    names
}

/// Bind two key-first parameters over the ambient names, skipping `_` (the
/// ignored key).  Parameters land last, so they shadow ambient names.
fn bind2(ambient: &Ambient, a: &str, aty: Ty, b: &str, bty: Ty) -> BTreeMap<String, Ty> {
    let mut names = ambient.clone();
    if a != "_" {
        names.insert(a.to_string(), aty);
    }
    if b != "_" {
        names.insert(b.to_string(), bty);
    }
    names
}

/// Group flat dotted column names into nested record groups (ADR 0032): the
/// column `course.department.code` presents as `course` holding
/// `department` holding `code`, so member access follows the unit hierarchy
/// exactly as `01-units.md` writes it.  The resolver reserves a group's
/// prefix, so a scalar column can never collide with a group name.
fn nest_fields(fields: BTreeMap<String, Ty>) -> BTreeMap<String, Ty> {
    let mut out: BTreeMap<String, Ty> = BTreeMap::new();
    let mut groups: BTreeMap<String, BTreeMap<String, Ty>> = BTreeMap::new();
    for (name, ty) in fields {
        match name.split_once('.') {
            None => {
                out.insert(name, ty);
            }
            Some((head, rest)) => {
                groups
                    .entry(head.to_string())
                    .or_default()
                    .insert(rest.to_string(), ty);
            }
        }
    }
    for (head, sub) in groups {
        out.insert(head, Ty::Record(nest_fields(sub)));
    }
    out
}

/// The value row `r` of a table (ADR 0015): the non-key columns as single
/// values carrying their totality. The key columns live in the key `k`.
fn value_record(table: &TableType) -> Ty {
    let mut fields = BTreeMap::new();
    for col in &table.content.columns {
        fields.insert(
            col.name.clone(),
            Ty::Value {
                domain: col.domain.clone(),
                opt: column_opt(table, &col.name),
                facts: Facts::NONE,
            },
        );
    }
    Ty::Record(nest_fields(fields))
}

/// The **fiber** `b` of a table (ADR 0031, Decision 1): the bag of rows at one
/// key.  The field types are the *projections* (`b.x` is a bag of `x`), which
/// is the columnar presentation of ADR 0015 kept as sugar; the key columns
/// live in `k`.  A unit-reference group nests as a record of bags
/// (ADR 0032), so `b.course.name` is still a projection.
fn fiber(table: &TableType) -> Ty {
    let mut fields = BTreeMap::new();
    for col in &table.content.columns {
        fields.insert(
            col.name.clone(),
            Ty::Bag {
                domain: col.domain.clone(),
                opt: column_opt(table, &col.name),
            },
        );
    }
    Ty::Rows(nest_fields(fields))
}

/// A key view of a table: the key columns as total values.
fn key_record(table: &TableType) -> Ty {
    let mut fields = BTreeMap::new();
    for col in &table.content.key {
        fields.insert(
            col.name.clone(),
            Ty::Value {
                domain: col.domain.clone(),
                opt: Optionality::Total,
                facts: Facts::NONE,
            },
        );
    }
    Ty::Record(nest_fields(fields))
}

fn column_opt(table: &TableType, name: &str) -> Optionality {
    if table.qualifiers.totality.is_total(name) {
        Optionality::Total
    } else {
        Optionality::Optional
    }
}

/// Whether two expressions are the same expression, spans aside: the
/// `e * e` of ADR 0056 decision 7.  Only names, literals, member access,
/// application, and operators are compared; any other node is "not the
/// same", which only withholds a fact.
fn same_expr(a: &Expr, b: &Expr) -> bool {
    match (&a.kind, &b.kind) {
        (ExprKind::Name(x), ExprKind::Name(y)) => x == y,
        (ExprKind::Int(x), ExprKind::Int(y)) => x == y,
        (ExprKind::Float(x), ExprKind::Float(y)) => x == y,
        (ExprKind::Member(x, f), ExprKind::Member(y, g)) => f.name == g.name && same_expr(x, y),
        (ExprKind::App(f, x), ExprKind::App(g, y)) => same_expr(f, g) && same_expr(x, y),
        (ExprKind::Unary(o, x), ExprKind::Unary(p, y)) => o == p && same_expr(x, y),
        (ExprKind::Binary(o, x1, x2), ExprKind::Binary(p, y1, y2)) => {
            o == p && same_expr(x1, y1) && same_expr(x2, y2)
        }
        _ => false,
    }
}

/// `ty` with its facts replaced, when it is a value.
fn with_facts(ty: Ty, facts: Facts) -> Ty {
    match ty {
        Ty::Value { domain, opt, .. } => Ty::Value { domain, opt, facts },
        other => other,
    }
}

/// The facts of a value type; none for anything else.
pub fn facts_of(ty: &Ty) -> Facts {
    match ty {
        Ty::Value { facts, .. } => *facts,
        _ => Facts::NONE,
    }
}

fn total(domain: ColumnType) -> Ty {
    Ty::Value {
        domain,
        opt: Optionality::Total,
        facts: Facts::NONE,
    }
}

/// Type an expression, collecting all diagnostics (parallels
/// `resolve(&Program) -> Result<Vec<Schema>, Vec<ResolveError>>`).
pub fn type_expr(ctx: &Context, expr: &Expr) -> Result<Ty, Vec<TypeError>> {
    match &expr.kind {
        // A literal's sign is its parsed value's (ADR 0056 decision 7).
        ExprKind::Int(n) => Ok(with_facts(
            total(ColumnType::Int),
            Facts::of_known(Known::Int(*n)),
        )),
        ExprKind::Float(x) => Ok(with_facts(
            total(ColumnType::Real),
            Facts::of_known(Known::Real {
                magnitude: *x,
                dim: Dimension::DIMENSIONLESS,
            }),
        )),
        ExprKind::Str(_) => Ok(total(ColumnType::Text)),
        ExprKind::Bool(b) => Ok(with_facts(
            total(ColumnType::Bool),
            Facts::of_known(Known::Bool(*b)),
        )),
        // ADR 0056 decision 9: the literal has no type of its own.  The
        // positions that supply one (a discharge's default, an `if` branch)
        // consume it before it gets here.
        ExprKind::Marker(marker, _) => {
            let word = marker_word(*marker);
            Err(vec![TypeError::new(
                format!(
                    "`{word}` has no type here; it takes one as the default \
                     of `??` or `!!`, or from the other branch of an `if`"
                ),
                expr.span,
            )])
        }
        ExprKind::Name(name) => type_name(ctx, name, expr.span),
        ExprKind::Member(base, field) => type_member(ctx, base, field),
        ExprKind::Binary(op, lhs, rhs) => type_binary(ctx, *op, lhs, rhs, expr.span),
        ExprKind::Unary(op, operand) => type_unary(ctx, *op, operand),
        ExprKind::App(..) => apply_value(ctx, expr, None),
        ExprKind::Presence(base, _) => type_presence(ctx, base, expr.span),
        ExprKind::If { cond, then, els } => type_if(ctx, cond, then, els, expr.span),
        // A lambda types as a function value closing over the current
        // names (ADR 0030).  This is what lets a *curried* const function
        // type: applying `|a| |b| a + b` types its body, which is this
        // lambda.  A lambda cannot reach a column (`column_of`) and only a
        // `Name` head applies, so a view body still cannot make use of one
        // it creates.
        ExprKind::Lambda { params, ret, body } => {
            if ret.is_some() {
                return Err(vec![TypeError::new(
                    "a return-type ascription on a lambda is not supported \
                     (the type grammar has no function type)",
                    expr.span,
                )]);
            }
            Ok(Ty::Fn(Arc::new(TyClosure {
                params: params.clone(),
                body: (**body).clone(),
                names: ctx.names.clone(),
                scope: ctx.scope.clone(),
                shared: ctx.in_fn_body,
            })))
        }
        // A combiner is not a value: it names an operator whose *algebra* is
        // compiler knowledge, and it is meaningful only in a reduction's
        // combiner slot, where `apply_builtin` consumes it (ADR 0031,
        // Decision 6).  Reaching here means it was written somewhere else.
        ExprKind::Combiner(raw) => {
            // Still resolve it, so a typo is reported as a typo rather than
            // hidden behind the position complaint.
            resolve_combiner(raw, expr.span)?;
            Err(vec![TypeError::new(
                format!(
                    "`` `{raw}` `` is a combiner, not a value; it belongs in a \
                     reduction's combiner slot, as in ``fold `{raw}` (|v| v) b``"
                ),
                expr.span,
            )])
        }
        // A bracketed head written without its operand (ADR 0053).
        ExprKind::TypeApp { head, args } => apply_type_app(ctx, head, args, &[], expr.span),
        // A block is its result with the bindings in scope (ADR 0072).
        ExprKind::Block(block) => {
            let (inner, tail) = bind_block(ctx, block)?;
            type_expr(&inner, tail)
        }
        ExprKind::Tuple(items) if items.len() >= 2 => type_lex(ctx, items),
        ExprKind::Tuple(..) | ExprKind::Record(..) => {
            let what = match expr.kind {
                ExprKind::Tuple(..) => "a tuple",
                _ => "a record",
            };
            Err(vec![TypeError::new(
                format!("{what} is not a single value, so it cannot appear inside an expression"),
                expr.span,
            )])
        }
    }
}

fn type_name(ctx: &Context, name: &str, span: Span) -> Result<Ty, Vec<TypeError>> {
    match ctx.lookup(name) {
        Some(ty) => Ok(ty.clone()),
        None if name == "format" => type_format(ctx, &[], span),
        None if name == "parse" => Err(vec![parse_needs_bracket(span)]),
        None => Err(vec![TypeError::new(
            format!(
                "unknown name `{name}`{}{}",
                import_hint(name),
                member_hint(ctx, name)
            ),
            span,
        )]),
    }
}

/// Where a value that may be invalid gets its marker: the smallest
/// subexpression of `expr` that may be invalid while none of its operands
/// may.  A diagnostic about the marker then points at the `cast`, the
/// `parse`, or the `invalid` that produced it, not at the whole field.
/// This only re-types operands in `expr`'s own context; a lambda or a
/// block, whose body sees other names, is not entered.
pub(crate) fn failure_origin(ctx: &Context, expr: &Expr) -> Span {
    // A bare `invalid` has no type by itself, so it is recognized by form.
    let may_fail = |e: &Expr| {
        matches!(e.kind, ExprKind::Marker(Marker::Invalid, _))
            || matches!(
                type_expr(ctx, e),
                Ok(Ty::Value { opt, .. } | Ty::Bag { opt, .. }) if opt.may_fail()
            )
    };
    let operands: Vec<&Expr> = match &expr.kind {
        ExprKind::App(f, a) => vec![f, a],
        ExprKind::Unary(_, a) | ExprKind::Member(a, _) => vec![a],
        // `!!` discharges its left side, so a failure that remains came
        // from its right.
        ExprKind::Binary(BinOp::Recover, _, d) => vec![d],
        ExprKind::Binary(_, a, b) => vec![a, b],
        ExprKind::If { then, els, .. } => vec![then, els],
        _ => Vec::new(),
    };
    match operands.into_iter().find(|e| may_fail(e)) {
        Some(inner) => failure_origin(ctx, inner),
        None => expr.span,
    }
}

/// The hint for an unknown name that is a bundled module the program did
/// not import: a module is in scope only after its `import` (ADR 0027).
pub(crate) fn import_hint(name: &str) -> String {
    if crate::modules::BUNDLED_MODULES.contains(&name) {
        format!("; `{name}` is a bundled module: add `import {name}`")
    } else {
        String::new()
    }
}

/// The hint for an unqualified name a bundled module exports.
fn member_hint(ctx: &Context, name: &str) -> String {
    crate::modules::member_hint(name, &|m| ctx.lookup(m).is_some())
}

fn type_member(ctx: &Context, base: &Expr, field: &Ident) -> Result<Ty, Vec<TypeError>> {
    // A record projects its field; the fiber projects too, by the sugar
    // equation `b.x == map (|r| r.x) b` (ADR 0031, Decision 2).  Both spell
    // the same failure the same way, so `b.nope` and `r.nope` read alike.
    let fields = match type_expr(ctx, base)? {
        Ty::Record(fields) | Ty::Rows(fields) => fields,
        ty => {
            return Err(vec![TypeError::new(
                non_record_member(base, &field.name, &ty),
                field.span,
            )]);
        }
    };
    match Ty::project(&fields, &field.name) {
        Some(ty) => Ok(ty),
        // An imported module's member: say whether it is private, and
        // suggest from the exports (ADR 0075 decision 3).
        None if let ExprKind::Name(m) = &base.kind
            && let Some(Ok(env)) = crate::modules::bundled(m)
            && ctx.lookup(m) == Some(&env.record()) =>
        {
            Err(vec![TypeError::new(
                env.missing_member(m, &field.name),
                field.span,
            )])
        }
        None => Err(vec![TypeError::new(
            format!("unknown column `{}`", field.name),
            field.span,
        )]),
    }
}

/// `x.f` where `x` is not a record: a value has no methods, so name the
/// bundled function `f` most likely meant, applied as `module.f x`.
fn non_record_member(base: &Expr, field: &str, ty: &Ty) -> String {
    let shown = path_text(base);
    let what = match &shown {
        Some(p) => format!("`{p}` is {}", describe_ty(ty)),
        None => format!("this is {}", describe_ty(ty)),
    };
    let arg = shown.unwrap_or_else(|| "x".to_string());
    let domain = match ty {
        Ty::Value { domain, .. } => Some(domain),
        _ => None,
    };
    let func = match domain {
        Some(ColumnType::Text) => text_function(field).map(|f| ("unicode", f)),
        Some(ColumnType::Date | ColumnType::Instant | ColumnType::DateTime) => {
            calendar_function(field).map(|f| ("calendar", f))
        }
        _ => None,
    };
    match func {
        Some((module, f)) => format!(
            "member access on a non-record value: {what}, which has no members; \
             apply a function to it instead, as in `{module}.{f} {arg}`"
        ),
        None => format!(
            "member access on a non-record value: {what}, which has no members; \
             a function is applied to a value (`module.f {arg}`), not accessed \
             as its member"
        ),
    }
}

/// The hint for a function found where a value is expected, when it is a
/// paired statistic given bag columns rather than mappers:
/// `stats.corr b.x b.y` is a function still waiting for its bag.
pub(crate) fn under_applied_hint(e: &Expr) -> String {
    let mut args = Vec::new();
    let mut head = e;
    while let ExprKind::App(f, a) = &head.kind {
        args.push(a.as_ref());
        head = f;
    }
    args.reverse();
    let ExprKind::Member(m, f) = &head.kind else {
        return String::new();
    };
    if !matches!(&m.kind, ExprKind::Name(n) if n == "stats")
        || !matches!(f.name.as_str(), "corr" | "cov_pop" | "cov_samp")
    {
        return String::new();
    }
    // `b.x b.y` names the columns and the bag; otherwise use placeholders.
    let column = |a: Option<&&Expr>| match a.map(|a| &a.kind) {
        Some(ExprKind::Member(b, c)) if let ExprKind::Name(b) = &b.kind => {
            Some((b.clone(), c.name.clone()))
        }
        _ => None,
    };
    let (bag, x, y) = match (column(args.first()), column(args.get(1))) {
        (Some((b, x)), Some((_, y))) => (b, x, y),
        _ => ("b".to_string(), "x".to_string(), "y".to_string()),
    };
    format!(
        "; `stats.{}` takes two mappers and a bag, as in \
         `stats.{} (|r| r.{x}) (|r| r.{y}) {bag}`",
        f.name, f.name
    )
}

/// The source text of a name or a chain of members (`r.spent_on`), if the
/// expression is one.
fn path_text(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Name(n) => Some(n.clone()),
        ExprKind::Member(base, f) => Some(format!("{}.{}", path_text(base)?, f.name)),
        _ => None,
    }
}

/// The `unicode` function a text method name means.
fn text_function(method: &str) -> Option<&'static str> {
    Some(match method {
        "lower" | "lowercase" | "to_lower" | "casefold" => "lower",
        "upper" | "uppercase" | "to_upper" => "upper",
        "trim" | "strip" | "lstrip" | "rstrip" | "trim_start" | "trim_end" => "trim",
        "contains" | "includes" => "contains",
        "starts_with" | "startswith" => "starts_with",
        "ends_with" | "endswith" => "ends_with",
        "len" | "length" | "size" | "code_points" => "code_points",
        "byte_length" => "byte_length",
        _ => return None,
    })
}

/// The `calendar` function a date or time accessor name means.
fn calendar_function(accessor: &str) -> Option<&'static str> {
    Some(match accessor {
        "year" => "year",
        "month" => "month",
        "day" => "day",
        "hour" => "hour",
        "minute" => "minute",
        "second" => "second",
        "weekday" | "dayofweek" | "day_of_week" => "weekday",
        "day_of_year" | "dayofyear" => "day_of_year",
        "date" => "date_of",
        _ => return None,
    })
}

/// Apply a value operation, whether the argument arrived from the left of a
/// `|>` (`piped` is `Some`) or as a trailing argument in a bare application
/// `op arg` (`piped` is `None`). Both spellings converge here, so `x |> op` and
/// `op x` are checked identically (ADR 0018,
/// `docs/toolkit/01-application-checking.md`).
///
/// The head may be a const function, a reduction primitive (`fold`, `map`),
/// `desc`, or a bracketed `cast[T]` (ADR 0053), and may be spelled bare or
/// qualified by a module (`bag.max`, ADR 0031 Decision 8).  Only `desc` and
/// `cast` are 1-ary: the primitives are curried, so a partial application is
/// an ordinary value.
fn apply_value(ctx: &Context, op_expr: &Expr, piped: Option<&Expr>) -> Result<Ty, Vec<TypeError>> {
    let (head, mut args) = flatten_app(op_expr);
    if let Some(input) = piped {
        args.push(input);
    }
    // A bracketed head (`cast[real]`, ADR 0053) is not a value to look up:
    // its brackets carry compile-time choices, so it is typed on its own.
    if let ExprKind::TypeApp {
        head: name,
        args: targs,
    } = &head.kind
    {
        return apply_type_app(ctx, name, targs, &args, head.span);
    }
    // Resolve the head to a function value, whichever way it is spelled: a
    // bare name (ADR 0030) or a module member (`bag.max`, ADR 0031
    // Decision 8).  A module is an ambient `Ty::Record`, so a qualified name
    // is ordinary member access whose result is routed into the
    // application path.
    let head_ty = match &head.kind {
        ExprKind::Name(name) => ctx.lookup(name).cloned(),
        // A malformed qualified head propagates its own diagnostic (unknown
        // module, unknown member) rather than the generic complaint below.
        ExprKind::Member(..) => Some(type_member_head(ctx, head)?),
        _ => return Err(not_applicable(ctx, head)),
    };
    // The resolver forbids a binding that collides with a builtin, so a
    // function head can never shadow `cast` or a primitive.
    match head_ty {
        Some(Ty::Fn(closure)) => {
            return apply_closure(ctx, &head_name(head), closure, &args, head.span);
        }
        // A builtin primitive (ADR 0031, Decision 11): same currying, but the
        // slots have their own rules rather than a lambda body to re-type.
        Some(Ty::Builtin(partial)) => {
            return apply_builtin(ctx, partial, &args, head.span);
        }
        _ => {}
    }
    let ExprKind::Name(name) = &head.kind else {
        return Err(not_applicable(ctx, head));
    };
    // `format` takes a value or a record as its template says, so it is
    // typed on its own, like `desc`.  A local of that name shadows it.
    if name == "format" && ctx.lookup(name).is_none() {
        return type_format(ctx, &args, head.span);
    }
    if name == "parse" && ctx.lookup(name).is_none() {
        return Err(vec![parse_needs_bracket(head.span)]);
    }
    let [arg] = args[..] else {
        return Err(not_applicable(ctx, head));
    };
    // `desc` is 1-ary and has no slots, so it is typed directly rather than
    // becoming a `Builtin` (whose contract is a curried primitive with a
    // per-slot rule).
    if name == "desc" {
        return type_desc(ctx, arg);
    }
    match retired_aggregate_hint(ctx, name, arg) {
        Some(hint) => Err(vec![TypeError::new(hint, head.span)]),
        None => Err(not_applicable(ctx, head)),
    }
}

/// Why `head` cannot be applied: it names nothing, names a value that is
/// not a function, or is not a name at all.
fn not_applicable(ctx: &Context, head: &Expr) -> Vec<TypeError> {
    let message = match &head.kind {
        ExprKind::Name(name) if ctx.lookup(name).is_none() => {
            format!("unknown function `{name}`{}", member_hint(ctx, name))
        }
        ExprKind::Name(name) => format!("`{name}` is not a function, so it cannot be applied"),
        _ => "only a function named by `let` or a module can be applied".to_string(),
    };
    vec![TypeError::new(message, head.span)]
}

/// The six aggregates left the initial environment (ADR 0031, Decision 8):
/// with `fold` a builtin there is no reason to keep so many *names* in the
/// language, and ADR 0027 Decision 4's "nothing else is in scope that you did
/// not import" now holds without the exception it used to carry.  The names
/// are ordinary again, so `unknown name` is the honest diagnostic; this hint
/// exists because an unqualified `sum b.x` is the single most likely thing an
/// existing program says.  The suggestion uses the writer's own group and
/// column when the argument is a plain projection, and asks for `import bag`
/// only when it is missing.  The retired conversion `to_real` shares the
/// hint (ADR 0053, Decision 6), pointing at `cast[real]`.
fn retired_aggregate_hint(ctx: &Context, name: &str, arg: &Expr) -> Option<String> {
    let import = bag_import_suffix(ctx);
    let proj = projection_of(ctx, arg);
    let replacement = match name {
        "sum" | "min" | "max" | "any" | "all" => match &proj {
            Some((g, c)) => format!("`bag.{name} {g}.{c}`{import}"),
            None => format!("`bag.{name}`{import}"),
        },
        // Rows are `#`; a column's other counts (present values, true
        // values) are offered only where they differ from it.
        "count" => match (group_name(ctx, arg), &proj) {
            (Some(g), _) => format!("`#{g}`"),
            (None, Some((g, c))) => {
                let counts = match type_expr(ctx, arg) {
                    Ok(Ty::Bag { domain, opt }) => value_counts(ctx, g, c, &domain, opt),
                    _ => None,
                };
                match counts {
                    Some(counts) => format!("`#{g}` to count rows; {counts}"),
                    None => format!("`#{g}`"),
                }
            }
            (None, None) => format!(
                "`#b` to count rows, or `bag.count_known b.x`{import} to count \
                 present values"
            ),
        },
        "mean" => {
            let import = stats_import_suffix(ctx);
            match &proj {
                Some((g, c)) => format!("`stats.mean {g}.{c}`{import}"),
                None => format!("`stats.mean b.x`{import}"),
            }
        }
        // `to_real` retired with the one conversion form (ADR 0053,
        // Decision 6).  Its only row was `int` to `real`, so the
        // replacement is exact.
        "to_real" => "`cast[real]`".to_string(),
        _ => return None,
    };
    Some(format!(
        // ADR 0031 (the aggregates), ADR 0053 (`to_real`).
        "`{name}` is no longer a builtin: it is {replacement}"
    ))
}

/// Type an application head that is a member access (`bag.max`).  Separate
/// from [`type_member`] only so a failure here is not swallowed by the
/// generic "unsupported" arm of [`apply_value`].
fn type_member_head(ctx: &Context, head: &Expr) -> Result<Ty, Vec<TypeError>> {
    let ExprKind::Member(base, field) = &head.kind else {
        unreachable!("called only on a member head");
    };
    type_member(ctx, base, field)
}

/// How a head prints in a call-site note: `f` or `bag.max`.
fn head_name(head: &Expr) -> String {
    match &head.kind {
        ExprKind::Name(n) => n.clone(),
        ExprKind::Member(base, field) => match &base.kind {
            ExprKind::Name(m) => format!("{m}.{}", field.name),
            _ => field.name.clone(),
        },
        _ => "the function".to_string(),
    }
}

/// The maximum function-application nesting depth while typing.  Mutual
/// recursion between const functions escapes the const evaluator's own
/// guard (each body types fine in isolation) and would otherwise recurse
/// the checker; see the evaluator's `MAX_APPLY_DEPTH` for the rationale.
const MAX_FN_DEPTH: u32 = 64;

/// Apply a const function (ADR 0030, Decision 3): every application is
/// saturated or an error.  Arguments type in the caller's context; the
/// body re-types per call site in the function's own environment
/// ([`Context::for_closure_body`]), which is what makes the checking exact
/// with no inference.  Body diagnostics carry definition-site spans, so a
/// call-site note is appended to them (ADR 0030, Consequences).
///
/// **Unless the definition site is a bundled module.**  Its body is a
/// closed term over the module, so a failure inside it is caused by an
/// argument, and is reported at that argument in terms of what the
/// function requires ([`module_call_error`], ADR 0075 decision 6).
fn apply_closure(
    ctx: &Context,
    name: &str,
    closure: Arc<TyClosure>,
    args: &[&Expr],
    head_span: Span,
) -> Result<Ty, Vec<TypeError>> {
    if closure.foreign()
        && let Some((partial, forwarded)) = forwarded_primitive(ctx, &closure)
        && args.len() >= forwarded
    {
        // The primitive's own diagnostic, moved from the call's head to the
        // argument that causes it.  Inside a module the outermost call does
        // this, once (probing at every level would multiply).
        return apply_builtin(ctx, partial.clone(), args, head_span).map_err(|errs| {
            if ctx.scope.is_some() {
                return errs;
            }
            let try_call =
                |c: &Context, a: &[&Expr]| apply_builtin(c, partial.clone(), a, head_span).is_ok();
            match blame_argument(ctx, args, args.len() - 1, &try_call) {
                Some(blame) => errs
                    .into_iter()
                    .map(|e| match e.span == head_span {
                        true => TypeError::new(e.message, args[blame.at].span),
                        false => e,
                    })
                    .collect(),
                None => errs,
            }
        });
    }
    match apply_steps(ctx, name, closure.clone(), args, head_span) {
        // A call whose value folding decides is invalid is an error at the
        // argument that decided it (ADR 0079 decision 5).  Inside a function
        // body the failed value is carried to the program's call instead.
        Ok(ty) => match invalid_reason(&ty) {
            Some(reason) if !ctx.in_fn_body && !ctx.dead => {
                let span = surely_invalid_call_site(ctx, name, &closure, args, head_span);
                Err(vec![TypeError::new(
                    format!("`{name}` is always invalid here: {reason}"),
                    span,
                )])
            }
            _ => Ok(ty),
        },
        Err(CallError::Plain(errs)) => Err(errs),
        // A call inside a module's body: the program's call reports it.
        Err(CallError::Body { errs, .. }) if ctx.scope.is_some() => Err(errs),
        Err(CallError::Body { errs, step }) if closure.foreign() => {
            let try_call = |c: &Context, a: &[&Expr]| {
                apply_steps(c, name, closure.clone(), a, head_span).is_ok()
            };
            Err(module_call_error(name, ctx, args, errs, step, &try_call))
        }
        Err(CallError::Body { mut errs, .. }) => {
            note_application(
                &mut errs,
                format!("while applying `{name}` here"),
                head_span,
            );
            Err(errs)
        }
    }
}

/// Mark each error of a function's body with the application it came
/// through: a note, not an error of its own.  With no error to mark, the
/// application itself is the error.
fn note_application(errs: &mut Vec<TypeError>, message: String, span: Span) {
    if errs.is_empty() {
        errs.push(TypeError::new(message, span));
        return;
    }
    for err in errs.iter_mut() {
        err.notes.push(Note {
            message: message.clone(),
            span,
        });
    }
}

/// Where a call that is surely invalid is reported: at the argument whose
/// value decides it, found by forgetting that argument's folded value and
/// checking that the call then no longer folds to invalid; at the whole
/// call when no single argument decides it, or several do.
fn surely_invalid_call_site(
    ctx: &Context,
    name: &str,
    closure: &Arc<TyClosure>,
    args: &[&Expr],
    head_span: Span,
) -> Span {
    let decides = |i: usize| {
        let Ok(Ty::Value { domain, opt, facts }) = type_expr(ctx, args[i]) else {
            return false;
        };
        if facts.value.is_none() {
            return false;
        }
        let mut probe_ctx = ctx.clone();
        let unknown = Ty::Value {
            domain,
            opt,
            facts: Facts {
                value: None,
                ..facts
            },
        };
        probe_ctx.names.insert(PROBE.to_string(), unknown);
        let probe = Expr {
            kind: ExprKind::Name(PROBE.to_string()),
            span: args[i].span,
        };
        let mut probed = args.to_vec();
        probed[i] = &probe;
        matches!(
            apply_steps(&probe_ctx, name, closure.clone(), &probed, head_span),
            Ok(ty) if invalid_reason(&ty).is_none()
        )
    };
    let deciding: Vec<usize> = (0..args.len()).filter(|&i| decides(i)).collect();
    match deciding[..] {
        [i] => args[i].span,
        _ => Span::new(
            head_span.start,
            args.last().map_or(head_span.end, |a| a.span.end),
        ),
    }
}

/// Why applying a closure failed: in the caller's own terms (an argument
/// that does not type, an arity mistake), or inside the body at the
/// `step`-th argument.
enum CallError {
    Plain(Vec<TypeError>),
    Body { errs: Vec<TypeError>, step: usize },
}

/// The application loop of [`apply_closure`], with body failures kept
/// apart from the caller's own.
fn apply_steps(
    ctx: &Context,
    name: &str,
    closure: Arc<TyClosure>,
    args: &[&Expr],
    head_span: Span,
) -> Result<Ty, CallError> {
    let mut ty = Ty::Fn(closure);
    for (i, arg) in args.iter().enumerate() {
        // A closure whose body is a partially applied primitive returns a
        // builtin value, not another closure, so the remaining arguments belong
        // to the primitive's slot rules.  `series.lead value key b` is the case
        // that needs this: the outer lambda yields a 3-slot `prescan`.
        if let Ty::Builtin(partial) = &ty {
            return apply_builtin(ctx, partial.clone(), &args[i..], head_span)
                .map_err(CallError::Plain);
        }
        let Ty::Fn(c) = ty else {
            return Err(CallError::Plain(vec![TypeError::new(
                format!(
                    "cannot apply a value of type `{}`: it is not a function",
                    ty_name(&ty)
                ),
                arg.span,
            )]));
        };
        // Bind the parameters to the arguments' types: a one-parameter
        // function binds any value; a tupled function requires its tuple.
        let mut bound = Vec::new();
        match c.params.len() {
            1 => bound.push((
                c.params[0].name.clone(),
                type_expr(ctx, arg).map_err(CallError::Plain)?,
            )),
            n => match &arg.kind {
                ExprKind::Tuple(items) if items.len() == n => {
                    for (param, item) in c.params.iter().zip(items) {
                        bound.push((
                            param.name.clone(),
                            type_expr(ctx, item).map_err(CallError::Plain)?,
                        ));
                    }
                }
                _ => {
                    return Err(CallError::Plain(vec![TypeError::new(
                        format!(
                            "`{name}` expects a tuple of {n} values (a \
                             multi-parameter lambda is tupled; currying is \
                             written `|a| |b| ...`)"
                        ),
                        arg.span,
                    )]));
                }
            },
        }
        if ctx.fn_depth >= MAX_FN_DEPTH {
            return Err(CallError::Plain(vec![TypeError::new(
                "const function applications nest too deeply: a const \
                 function may be recursive",
                head_span,
            )]));
        }
        let body_ctx = ctx.for_closure_body(&c, bound);
        ty = type_expr(&body_ctx, &c.body).map_err(|errs| CallError::Body { errs, step: i })?;
    }
    Ok(ty)
}

/// The name a probe argument is bound to: reserved, so no program or
/// module spells it.
const PROBE: &str = "__probe";

/// A failed call to a module function, reported at the argument that
/// causes it (ADR 0075 decision 6), as what the function requires of it:
/// "`calendar.weekday` takes `date`, found `datetime`".  The requirement is
/// every type [`blame_argument`] finds the call accepts there, so the
/// message names nothing inside the body.  When no single argument can be
/// blamed (a function argument, a bag of rows), the body's diagnostics are
/// kept, at the argument the failing step applied.
fn module_call_error(
    name: &str,
    ctx: &Context,
    args: &[&Expr],
    errs: Vec<TypeError>,
    step: usize,
    try_call: &dyn Fn(&Context, &[&Expr]) -> bool,
) -> Vec<TypeError> {
    let Some(Blame {
        at: i,
        actual,
        accepted,
    }) = blame_argument(ctx, args, step, try_call)
    else {
        return keep_at(errs, args[step].span);
    };
    let labels: Vec<String> = accepted.iter().map(|(label, _)| label.clone()).collect();
    // The domain fits and only a marker does not: say how to discharge it.
    let marker = accepted
        .iter()
        .any(|(_, ty)| probe_domain(ty) == probe_domain(&actual));
    // `??` and `!!` take one value, so a bag's values are discharged one
    // by one inside `map`, or its rows dropped by an earlier stage; a bag
    // column stays aligned with its rows, so nothing filters it alone.
    let is_bag = matches!(actual, Ty::Bag { .. });
    let hint = match (marker, probe_opt(&actual)) {
        (true, Optionality::Optional) if is_bag => {
            "; give each missing value a meaning with `map (|v| v ?? d)`, \
             or drop the rows where it is missing in a stage before this one"
        }
        (true, Optionality::Failing) if is_bag => {
            "; give each failed value a meaning with `map (|v| v !! d)`"
        }
        (true, Optionality::OptionalFailing) if is_bag => {
            "; give each missing or failed value a meaning inside `map (|v| ...)` \
             with `??` and `!!`"
        }
        (true, Optionality::Optional) => "; state what a missing value means with `??`",
        (true, Optionality::Failing) => "; state what a failed value means with `!!`",
        (true, Optionality::OptionalFailing) => {
            "; state what a missing or failed value means with `??` and `!!`"
        }
        // An `int` where a `real` would do: say how to convert it.
        _ if probe_domain(&actual) == Some(&ColumnType::Int)
            && accepted
                .iter()
                .any(|(_, ty)| probe_domain(ty) == Some(&ColumnType::Real)) =>
        {
            match actual {
                Ty::Bag { .. } => "; convert the values with `map (|v| cast[real] v)`",
                _ => "; convert it with `cast[real]`",
            }
        }
        _ => "",
    };
    vec![TypeError::new(
        format!(
            "`{name}` takes {}, found {}{hint}",
            one_of(&labels),
            probe_label(&actual)
        ),
        args[i].span,
    )]
}

/// The argument a failed call is blamed on: its position, its type, and
/// every probed type, with its label, the call accepts there.
struct Blame {
    at: usize,
    actual: Ty,
    accepted: Vec<(String, Ty)>,
}

/// The argument a failed call is blamed on, among the first `last + 1`:
/// the first for which some other type makes `try_call` succeed.
fn blame_argument(
    ctx: &Context,
    args: &[&Expr],
    last: usize,
    try_call: &dyn Fn(&Context, &[&Expr]) -> bool,
) -> Option<Blame> {
    (0..=last).find_map(|i| {
        let actual = type_expr(ctx, args[i]).ok()?;
        let accepted: Vec<(String, Ty)> = probe_candidates(&actual)
            .into_iter()
            .filter(|(_, ty)| {
                let mut probe_ctx = ctx.clone();
                probe_ctx.names.insert(PROBE.to_string(), ty.clone());
                let probe = Expr {
                    kind: ExprKind::Name(PROBE.to_string()),
                    span: args[i].span,
                };
                let mut probed: Vec<&Expr> = args[..=last].to_vec();
                probed[i] = &probe;
                try_call(&probe_ctx, &probed)
            })
            .collect();
        (!accepted.is_empty()).then_some(Blame {
            at: i,
            actual,
            accepted,
        })
    })
}

/// The markers of a probed value or bag.
fn probe_opt(ty: &Ty) -> Optionality {
    match ty {
        Ty::Value { opt, .. } | Ty::Bag { opt, .. } => *opt,
        _ => Optionality::Total,
    }
}

/// The body's diagnostics, each once, at the argument `at`.
fn keep_at(errs: Vec<TypeError>, at: Span) -> Vec<TypeError> {
    let mut out: Vec<TypeError> = Vec::new();
    for err in errs {
        if !out.iter().any(|e| e.message == err.message) {
            out.push(TypeError::new(err.message, at));
        }
    }
    out
}

/// The domain of a probed value or bag.
fn probe_domain(ty: &Ty) -> Option<&ColumnType> {
    match ty {
        Ty::Value { domain, .. } | Ty::Bag { domain, .. } => Some(domain),
        _ => None,
    }
}

/// The types a probe tries in place of an argument of type `actual`: every
/// total scalar domain, as a value or as a bag as `actual` is.  A quantity
/// is tried at `actual`'s own dimension, or at length.
fn probe_candidates(actual: &Ty) -> Vec<(String, Ty)> {
    let (domain, bag) = match actual {
        Ty::Value { domain, .. } => (domain, false),
        Ty::Bag { domain, .. } => (domain, true),
        _ => return Vec::new(),
    };
    // Any dimension stands for every one unless the actual has its own.
    let (quantity, sample) = match domain {
        ColumnType::Quantity(d) => (*d, false),
        _ => (Dimension::of_base_unit("meter").expect("a base unit"), true),
    };
    let mut domains = vec![
        ColumnType::Int,
        ColumnType::Real,
        ColumnType::Quantity(quantity),
        ColumnType::Bool,
        ColumnType::Text,
        ColumnType::Date,
        ColumnType::DateTime,
        ColumnType::Instant,
    ];
    if !domains.contains(domain) {
        domains.push(domain.clone());
    }
    domains
        .into_iter()
        .map(|domain| {
            let label = match (&domain, bag) {
                (ColumnType::Quantity(_), false) if sample => Some("a quantity".to_string()),
                (ColumnType::Quantity(_), true) if sample => {
                    Some("a bag of quantities".to_string())
                }
                _ => None,
            };
            let ty = if bag {
                Ty::Bag {
                    domain,
                    opt: Optionality::Total,
                }
            } else {
                Ty::Value {
                    domain,
                    opt: Optionality::Total,
                    facts: Facts::NONE,
                }
            };
            (label.unwrap_or_else(|| probe_label(&ty)), ty)
        })
        .collect()
}

/// A probed type as a requirement or a finding: `` `date` ``, `` `real?` ``,
/// or `` a bag of `real` ``.
fn probe_label(ty: &Ty) -> String {
    match ty {
        Ty::Value { domain, opt, .. } => format!("`{}{}`", domain_name(domain), opt.suffix()),
        Ty::Bag { domain, opt } => {
            format!("a bag of `{}{}`", domain_name(domain), opt.suffix())
        }
        other => describe_ty(other),
    }
}

/// `a`, `a or b`, `a, b, or c`.
fn one_of(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} or {b}"),
        [init @ .., last] => format!("{}, or {last}", init.join(", ")),
    }
}

/// Apply arguments to a builtin (ADR 0031, Decision 11).  Each step consults
/// the primitive's own slot rule; short of saturation the result is another
/// builtin value, which is what makes `let sum { fold `+` (|v| v) }` a
/// binding rather than a special form.
fn apply_builtin(
    ctx: &Context,
    partial: Arc<PartialBuiltin>,
    args: &[&Expr],
    head_span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let which = partial.which;
    let mut applied = partial.applied.clone();
    let mut zone = partial.zone;
    for arg in args {
        // A zone written as a literal is looked up now, in the database
        // the evaluator reads (ADR 0073): unknown is a diagnostic, and a
        // known one settles the zone's share of the failure.
        if which.takes_zone()
            && applied.is_empty()
            && let ExprKind::Str(name) = &arg.kind
        {
            match crate::zones::lookup(name) {
                Some((canonical, _)) => zone = Some(canonical),
                None => {
                    return Err(vec![TypeError::new(
                        format!(
                            "`{name}` is not a time zone the bundled database \
                             knows; zones are IANA names such as \
                             `\"Europe/Berlin\"` or `\"UTC\"`{}",
                            crate::suggest::suffix(name, crate::zones::names().map(str::to_string))
                        ),
                        arg.span,
                    )]);
                }
            }
        }
        if applied.len() >= which.arity() {
            return Err(vec![TypeError::new(
                format!(
                    "`{}` takes {} arguments and is already saturated",
                    which.name(),
                    which.arity()
                ),
                arg.span,
            )]);
        }
        // The combiner slot takes a backticked operator: for `fold` and the
        // scans a combiner's algebra is compiler knowledge, so it cannot be
        // computed.  `fold_by` also takes a function there, since its key
        // fixes the order and determinism needs no law (ADR 0069).
        if which.combiner_slot() == Some(applied.len()) {
            let ExprKind::Combiner(raw) = &arg.kind else {
                if which == Builtin::FoldBy {
                    applied.push(BuiltinArg::Ty(type_expr(ctx, arg)?));
                    continue;
                }
                let hint = if which == Builtin::Fold {
                    "; to fold with a function, give the bag an order with \
                     `fold_by`"
                } else {
                    ""
                };
                return Err(vec![TypeError::new(
                    format!(
                        "`{}`'s first argument is a backticked combiner, \
                         like `` `+` ``{hint}",
                        which.name()
                    ),
                    arg.span,
                )]);
            };
            let op = resolve_combiner(raw, arg.span)?;
            let row = combiner_row(op).expect("resolved from the table");
            // Admission is the table's own column (Decision 6).  Only `fold`
            // refuses a row today: it reduces an *unordered* bag, so it needs
            // commutativity, while a scan's key supplies the order a bag lacks.
            if !row.admits(which) {
                return Err(vec![TypeError::new(
                    format!(
                        "`` `{}` `` is not commutative, so it is admitted under \
                         `scan` and `fold_by` only; a fold over an unordered \
                         bag would depend on the order",
                        row.spelling
                    ),
                    arg.span,
                )]);
            }
            applied.push(BuiltinArg::Combiner(op));
            continue;
        }
        applied.push(BuiltinArg::Ty(type_expr(ctx, arg)?));
    }
    if applied.len() < which.arity() {
        // Still partial: an ordinary value (ADR 0030's currying).
        return Ok(Ty::Builtin(Arc::new(PartialBuiltin {
            which,
            applied,
            zone,
        })));
    }
    saturated_builtin(ctx, which, &applied, zone, head_span)
}

/// Type a saturated builtin application.
fn saturated_builtin(
    ctx: &Context,
    which: Builtin,
    applied: &[BuiltinArg],
    zone: Option<&'static str>,
    head_span: Span,
) -> Result<Ty, Vec<TypeError>> {
    match which {
        Builtin::Fold => {
            let [
                BuiltinArg::Combiner(op),
                BuiltinArg::Ty(mapper),
                BuiltinArg::Ty(bag),
            ] = applied
            else {
                return Err(vec![TypeError::new(
                    "`fold` expects a combiner, a mapper, and a bag",
                    head_span,
                )]);
            };
            type_fold(ctx, *op, mapper, bag, head_span)
        }
        Builtin::Scan | Builtin::Prescan => {
            let [
                BuiltinArg::Combiner(op),
                BuiltinArg::Ty(mapper),
                BuiltinArg::Ty(key),
                BuiltinArg::Ty(bag),
            ] = applied
            else {
                return Err(vec![TypeError::new(
                    format!(
                        "`{}` expects a combiner, a mapper, an order key, and \
                         a bag",
                        which.name()
                    ),
                    head_span,
                )]);
            };
            type_scan(ctx, which, *op, mapper, key, bag, head_span)
        }
        Builtin::FoldBy => {
            let [
                combiner,
                BuiltinArg::Ty(mapper),
                BuiltinArg::Ty(key),
                BuiltinArg::Ty(bag),
            ] = applied
            else {
                return Err(vec![TypeError::new(
                    "`fold_by` expects a combiner, a mapper, an order key, and a bag",
                    head_span,
                )]);
            };
            type_fold_by(ctx, combiner, mapper, key, bag, head_span)
        }
        Builtin::MapRanked => {
            let [
                BuiltinArg::Ty(weight),
                BuiltinArg::Ty(mapper),
                BuiltinArg::Ty(key),
                BuiltinArg::Ty(bag),
            ] = applied
            else {
                return Err(vec![TypeError::new(
                    "`map_ranked` expects a weight, a mapper, an order key, and a bag",
                    head_span,
                )]);
            };
            type_map_ranked(ctx, weight, mapper, key, bag, head_span)
        }
        Builtin::Map => {
            let [BuiltinArg::Ty(mapper), BuiltinArg::Ty(bag)] = applied else {
                return Err(vec![TypeError::new(
                    "`map` expects a mapper and a bag",
                    head_span,
                )]);
            };
            type_map(ctx, mapper, bag, head_span)
        }
        Builtin::Try => {
            let [BuiltinArg::Ty(arg)] = applied else {
                return Err(vec![TypeError::new("`try` expects one value", head_span)]);
            };
            type_try(arg, head_span)
        }
        Builtin::Abs | Builtin::Sqrt | Builtin::Exp | Builtin::Ln => {
            let [BuiltinArg::Ty(arg)] = applied else {
                return Err(vec![TypeError::new(
                    format!("`{}` expects one value", which.surface()),
                    head_span,
                )]);
            };
            type_math_unary(which, arg, head_span)
        }
        Builtin::Div | Builtin::Mod => {
            let [BuiltinArg::Ty(a), BuiltinArg::Ty(b)] = applied else {
                return Err(vec![TypeError::new(
                    format!("`{}` expects two values", which.surface()),
                    head_span,
                )]);
            };
            type_int_division(which, a, b, head_span)
        }
        _ => {
            let Some(sig) = which.signature() else {
                unreachable!("every other primitive has a fixed signature");
            };
            type_fixed(which, &sig, applied, zone, head_span)
        }
    }
}

/// A module function that only forwards its parameters to a partially
/// applied primitive, `|a| |b| fold `+` f a b`: the primitive with its
/// leading arguments, typed in the module, and how many parameters it
/// forwards.  Its call is the primitive's, so the primitive's own slot
/// rules check each argument where it is written (ADR 0075 decision 6).
fn forwarded_primitive(ctx: &Context, c: &TyClosure) -> Option<(Arc<PartialBuiltin>, usize)> {
    let [first] = c.params.as_slice() else {
        return None;
    };
    let mut params = vec![first.name.as_str()];
    let mut body = &c.body;
    while let ExprKind::Lambda {
        params: inner,
        body: next,
        ..
    } = &body.kind
    {
        let [p] = inner.as_slice() else {
            return None;
        };
        params.push(p.name.as_str());
        body = next;
    }
    // Peel the forwarded parameters off the end of the spine.
    let mut prefix = body;
    for p in params.iter().rev() {
        let ExprKind::App(f, a) = &prefix.kind else {
            return None;
        };
        if !matches!(&a.kind, ExprKind::Name(n) if n == p) {
            return None;
        }
        prefix = f;
    }
    if params
        .iter()
        .any(|p| crate::lower::mentions_name(prefix, p))
    {
        return None;
    }
    match type_expr(&ctx.for_closure_body(c, Vec::new()), prefix).ok()? {
        Ty::Builtin(partial) => Some((partial, params.len())),
        _ => None,
    }
}

/// The primitive a closure merely eta-expands, `|a| |b| p a b` with no
/// captures, as a bundled module's `let f { p }` evaluates.
fn eta_primitive(c: &TyClosure) -> Option<Builtin> {
    if !c.names.is_empty() || c.params.len() != 1 {
        return None;
    }
    let mut params = vec![c.params[0].name.as_str()];
    let mut body = &c.body;
    while let ExprKind::Lambda {
        params: inner,
        body: next,
        ..
    } = &body.kind
    {
        let [p] = inner.as_slice() else {
            return None;
        };
        params.push(p.name.as_str());
        body = next;
    }
    let (head, args) = flatten_app(body);
    let ExprKind::Name(name) = &head.kind else {
        return None;
    };
    let which = Builtin::from_name(name)?;
    let forwards = args.len() == params.len()
        && args
            .iter()
            .zip(&params)
            .all(|(a, p)| matches!(&a.kind, ExprKind::Name(n) if n == p));
    (forwards && which.arity() == params.len()).then_some(which)
}

impl Builtin {
    /// Whether the first argument is an IANA zone name.
    fn takes_zone(self) -> bool {
        matches!(
            self,
            Builtin::DateIn | Builtin::DateTimeIn | Builtin::InstantIn
        )
    }
}

/// Whether a literal zone (its canonical name) rules out every case that
/// makes `which` undefined (ADR 0073): an unknown zone for each crossing,
/// and for `instant_in` also a skipped or repeated reading, which only a
/// zone fixed by definition rules out.
fn zone_settles(which: Builtin, zone: Option<&str>) -> bool {
    match (which, zone) {
        (Builtin::DateIn | Builtin::DateTimeIn, Some(_)) => true,
        (Builtin::InstantIn, Some(z)) => crate::zones::is_fixed_offset(z),
        _ => false,
    }
}

/// What to write instead, when a `calendar` function gets a temporal
/// domain it does not take (ADR 0073), or `math.round` a quantity.
fn calendar_hint(which: Builtin, found: &ColumnType) -> String {
    use ColumnType::{Date, DateTime, Instant};
    let name = which.surface();
    match (which, found) {
        (Builtin::Hour | Builtin::Minute | Builtin::Second, Instant) => format!(
            "; an instant has no clock reading until a zone is given: \
             `{name} (calendar.datetime_in \"UTC\" t)`"
        ),
        (Builtin::Hour | Builtin::Minute | Builtin::Second, Date) => {
            "; a `date` has no time of day, a `datetime` does".into()
        }
        (
            Builtin::Year
            | Builtin::Month
            | Builtin::Day
            | Builtin::AddDays
            | Builtin::AddMonths
            | Builtin::DaysBetween,
            DateTime,
        ) => "; take the day of a `datetime` with `calendar.date_of`".into(),
        (
            Builtin::Year
            | Builtin::Month
            | Builtin::Day
            | Builtin::AddDays
            | Builtin::AddMonths
            | Builtin::DaysBetween,
            Instant,
        ) => "; the date of an instant needs a zone: `calendar.date_in`".into(),
        // Decimal places depend on the unit.
        (Builtin::Round | Builtin::RoundEven, ColumnType::Quantity(_)) => {
            format!("; divide by a unit first, as in `{name} 2 (d / si.km)`")
        }
        _ => String::new(),
    }
}

/// `math.round` or a `calendar` or `unicode` primitive (ADR 0061): each argument a single
/// value of its slot's domain, the markers lifting as for an operator
/// (decision 3), and `!` added where the data can make it undefined.
fn type_fixed(
    which: Builtin,
    sig: &Signature,
    applied: &[BuiltinArg],
    zone: Option<&str>,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let mut opt = Optionality::new(false, sig.undefined && !zone_settles(which, zone));
    for (want, arg) in sig.args.iter().zip(applied) {
        let BuiltinArg::Ty(ty) = arg else {
            unreachable!("no combiner slot");
        };
        let (domain, arg_opt, _) = math_operand(which, ty, span)?;
        if domain != *want {
            let wanted: Vec<String> = sig
                .args
                .iter()
                .map(|d| format!("`{}`", domain_name(d)))
                .collect();
            return Err(vec![TypeError::new(
                format!(
                    "`{}` takes {}, found `{}`{}",
                    which.surface(),
                    wanted.join(" and "),
                    domain_name(&domain),
                    calendar_hint(which, &domain)
                ),
                span,
            )]);
        }
        opt = opt.join(arg_opt);
    }
    Ok(Ty::Value {
        domain: sig.result.clone(),
        opt,
        facts: sig.facts,
    })
}

/// The scalar argument of a `math` primitive: its domain, markers, and
/// facts.  A bag or a row is an error: the functions lift over `?` and `!`
/// as operators do (ADR 0061 decision 3), never over a bag.
fn math_operand(
    which: Builtin,
    arg: &Ty,
    span: Span,
) -> Result<(ColumnType, Optionality, Facts), Vec<TypeError>> {
    match arg {
        Ty::Value { domain, opt, facts } => Ok((domain.clone(), *opt, *facts)),
        other => Err(vec![TypeError::new(
            format!(
                "`{}` expects a single value, found {}",
                which.surface(),
                describe_ty(other)
            ),
            span,
        )]),
    }
}

/// `math.abs`, `math.sqrt`, `math.exp`, `math.ln` (ADR 0061 decisions 4, 5
/// and 7).  An operation the data can make undefined adds `!` unless a sign
/// fact rules the case out; an unrepresentable result (`exp` too large,
/// `abs` of the least `int`) keeps the plain type (ADR 0060).  The facts of
/// the result are proved in `formal/Mensura/Expr/Sign.lean`.
fn type_math_unary(which: Builtin, arg: &Ty, span: Span) -> Result<Ty, Vec<TypeError>> {
    let (domain, opt, facts) = math_operand(which, arg, span)?;
    let name = which.surface();
    let real_only = |what: &str| {
        Err(vec![TypeError::new(
            format!("`{name}` takes {what}, found `{}`", domain_name(&domain)),
            span,
        )])
    };
    let (domain, undefined, facts) = match (which, &domain) {
        // Exact on every value, so it keeps non-zero and one.
        (Builtin::Abs, ColumnType::Int | ColumnType::Real | ColumnType::Quantity(_)) => (
            domain.clone(),
            false,
            Facts {
                nonzero: facts.nonzero,
                nonneg: true,
                one: facts.one,
                value: None,
            },
        ),
        (Builtin::Abs, _) => return real_only("an `int`, a `real`, or a quantity"),
        (Builtin::Sqrt, ColumnType::Real) => (ColumnType::Real, !facts.nonneg, sqrt_facts(facts)),
        (Builtin::Sqrt, ColumnType::Quantity(dim)) => match dim.sqrt() {
            Some(half) => (half.applied(), !facts.nonneg, sqrt_facts(facts)),
            None => {
                return Err(vec![TypeError::new(
                    format!(
                        "`{name}` of `{}` has no dimension: every exponent must \
                         be even, as in an area",
                        domain_name(&domain)
                    ),
                    span,
                )]);
            }
        },
        (Builtin::Sqrt, ColumnType::Int) => {
            return real_only("a `real` or a quantity (convert with `cast[real]`)");
        }
        (Builtin::Sqrt, _) => return real_only("a `real` or a quantity"),
        // `exp` underflows to zero, so the result is only non-negative.
        (Builtin::Exp, ColumnType::Real) => (
            ColumnType::Real,
            false,
            Facts {
                nonzero: false,
                nonneg: true,
                one: false,
                value: None,
            },
        ),
        (Builtin::Ln, ColumnType::Real) => (
            ColumnType::Real,
            !(facts.nonneg && facts.nonzero),
            Facts::NONE,
        ),
        (Builtin::Exp | Builtin::Ln, ColumnType::Quantity(_)) => {
            return real_only("a dimensionless `real` (divide by a unit first)");
        }
        (Builtin::Exp | Builtin::Ln, ColumnType::Int) => {
            return real_only("a `real` (convert with `cast[real]`)");
        }
        (Builtin::Exp | Builtin::Ln, _) => return real_only("a dimensionless `real`"),
        _ => unreachable!("a unary `math` primitive"),
    };
    Ok(Ty::Value {
        domain,
        opt: opt.join(Optionality::new(false, undefined)),
        facts,
    })
}

/// A square root is non-negative; it is non-zero and one exactly when its
/// operand is.
fn sqrt_facts(facts: Facts) -> Facts {
    Facts {
        nonzero: facts.nonzero && facts.nonneg,
        nonneg: true,
        one: facts.one,
        value: None,
    }
}

/// `math.div` and `math.mod` (ADR 0061 decision 7): floor division on
/// `int`, undefined by a divisor not known to be non-zero.  `mod` by a
/// positive divisor is non-negative.
fn type_int_division(which: Builtin, a: &Ty, b: &Ty, span: Span) -> Result<Ty, Vec<TypeError>> {
    let (da, oa, _) = math_operand(which, a, span)?;
    let (db, ob, fb) = math_operand(which, b, span)?;
    if da != ColumnType::Int || db != ColumnType::Int {
        return Err(vec![TypeError::new(
            format!(
                "`{}` takes two `int`s, found `{}` and `{}`",
                which.surface(),
                domain_name(&da),
                domain_name(&db)
            ),
            span,
        )]);
    }
    let facts = if which == Builtin::Mod && fb.nonneg && fb.nonzero {
        Facts {
            nonzero: false,
            nonneg: true,
            one: false,
            value: None,
        }
    } else {
        Facts::NONE
    };
    Ok(Ty::Value {
        domain: ColumnType::Int,
        opt: oa.join(ob).join(Optionality::new(false, !fb.nonzero)),
        facts,
    })
}

/// `try e : T!` (ADR 0060 decision 2): the argument's type with the
/// failure marker joined, `T?` giving `T?!`.  Only a single value: a bag
/// or a row is never a `!` value.  The result carries no sign facts, since
/// a failed value has none.
fn type_try(arg: &Ty, span: Span) -> Result<Ty, Vec<TypeError>> {
    match arg {
        Ty::Value { domain, opt, .. } => Ok(Ty::Value {
            domain: domain.clone(),
            opt: opt.join(Optionality::new(false, true)),
            facts: Facts::NONE,
        }),
        other => Err(vec![TypeError::new(
            format!("`try` expects a single value, found {}", describe_ty(other)),
            span,
        )]),
    }
}

/// The element type a bag or fiber hands to a mapper.  Over a projected bag
/// the element is a *value*; over the fiber itself it is a *row*, which is how
/// a row-mapper fold like `fold `+` (|r| r.mass / r.height ^ 2) b` becomes
/// expressible (ADR 0031, Decision 4).
fn element_of(ty: &Ty, what: &str, span: Span) -> Result<Ty, Vec<TypeError>> {
    match ty {
        Ty::Bag { domain, opt } => Ok(Ty::Value {
            domain: domain.clone(),
            opt: *opt,
            facts: Facts::NONE,
        }),
        // A row of the fiber: each field as a single value, which is exactly
        // the `flat_map` row view.  The fiber's fields are stored as their
        // projections, so unwrap one level.
        Ty::Rows(fields) => Ok(Ty::Record(
            fields
                .iter()
                .map(|(name, ty)| {
                    let field = match ty {
                        Ty::Bag { domain, opt } => Ty::Value {
                            domain: domain.clone(),
                            opt: *opt,
                            facts: Facts::NONE,
                        },
                        other => other.clone(),
                    };
                    (name.clone(), field)
                })
                .collect(),
        )),
        other => Err(vec![TypeError::new(
            format!("{what} expects a bag, found {}", describe_ty(other)),
            span,
        )]),
    }
}

/// Apply a mapper (a one-parameter function value) to one element type.
fn apply_mapper(
    ctx: &Context,
    mapper: &Ty,
    element: Ty,
    what: &str,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let Ty::Fn(c) = mapper else {
        return Err(vec![TypeError::new(
            format!(
                "{what}'s mapper must be a function, found {}",
                describe_ty(mapper)
            ),
            span,
        )]);
    };
    if c.params.len() != 1 {
        return Err(vec![TypeError::new(
            format!(
                "{what}'s mapper takes one element, but this function takes {}",
                c.params.len()
            ),
            span,
        )]);
    }
    if ctx.fn_depth >= MAX_FN_DEPTH {
        return Err(vec![TypeError::new(
            "function applications nest too deeply: a const function may be \
             recursive",
            span,
        )]);
    }
    let bound = vec![(c.params[0].name.clone(), element)];
    let body_ctx = ctx.for_closure_body(c, bound);
    type_expr(&body_ctx, &c.body).map_err(|mut errs| {
        // A mapper written in a bundled module (`bag.count_if`'s) carries
        // spans into that module's source, so its diagnostics are re-anchored
        // at the call site, as `apply_closure` does for a module's body.  A
        // curried binding reaches here rather than through `apply_closure`
        // once its last argument goes to the primitive's bag slot.
        if c.foreign() {
            for err in &mut errs {
                err.span = span;
            }
        }
        note_application(&mut errs, format!("while applying {what} here"), span);
        errs
    })
}

/// `fold : combiner -> (element -> value) -> bag -> value` (ADR 0031,
/// Decision 4).  Backed by ADR 0029's Stage 1, proved in
/// `formal/Mensura/Fold.lean`: `foldBag` over a commutative monoid, the shard
/// lemma, and the `Option` completion with its presence lemma.
fn type_fold(
    ctx: &Context,
    op: BinOp,
    mapper: &Ty,
    bag: &Ty,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let element = element_of(bag, "`fold`", span)?;
    let mapped = apply_mapper(ctx, mapper, element, "`fold`", span)?;
    let row = combiner_row(op).expect("resolved from the table");
    let domain = accumulator_domain(&mapped, "`fold`", span)?;
    require_combiner_domain(row, &domain, span)?;
    // The result is total either way, but for two different reasons, and the
    // distinction is the whole content of ADR 0029 Decision 4:
    //
    // - A combiner *with* an identity has a true answer for the empty bag
    //   (`0` is the sum of nothing), so the fold is total unconditionally.
    // - A combiner *without* one has none ("there is no smallest element of
    //   nothing"), so it folds through the `Option` completion and is total
    //   only on a non-empty bag.  A group arises from rows and is never
    //   empty, which is exactly the hypothesis
    //   `Mensura.foldBagOpt_isSome_of_ne_zero` discharges.
    //
    // Both land on `total` here because a bag in this position is always a
    // group.  When a possibly-empty bag becomes expressible, the identity-free
    // rows must yield an optional value, and this is the branch that changes.
    //
    // The assertion below is deliberately *fold-local*: it holds because a
    // fold only ever sees the six commutative rows, among which exactly the
    // orderable pair lacks an identity.  It is not true of the table as a
    // whole, since the tacks are identity-free too and `scan` reaches them
    // (`type_scan`).  Do not lift it.
    debug_assert!(
        row.has_identity || matches!(row.domain, CombinerDomain::Orderable),
        "only the orderable rows (`<<`, `>>`) lack an identity among the \
         fold-admitted six"
    );
    // A `+` fold of non-negatives is non-negative, and of positives over a
    // bag, never empty as above, positive (ADR 0056 decision 7 and its
    // first open question).
    let m = facts_of(&mapped);
    let facts = if op == BinOp::Add {
        Facts {
            nonzero: m.nonzero && m.nonneg,
            nonneg: m.nonneg,
            one: false,
            value: None,
        }
    } else {
        Facts::NONE
    };
    Ok(with_facts(total(domain), facts))
}

/// The accumulator's domain: the mapper's result is what the combiner folds, so
/// a fold's (and a scan's) accumulator type is that result's domain.  The type
/// must be invariant under the combiner, which is what the per-row domain
/// restriction of [`require_combiner_domain`] enforces.
///
/// A mapper that may produce a missing value is rejected here: a reduction over
/// a bag with holes has no defined answer, and the fix is upstream (filter, or
/// coalesce the mapper).
fn accumulator_domain(mapped: &Ty, what: &str, span: Span) -> Result<ColumnType, Vec<TypeError>> {
    let (domain, opt) = match mapped {
        Ty::Value { domain, opt, .. } => (domain.clone(), *opt),
        other => {
            return Err(vec![TypeError::new(
                format!(
                    "{what}'s mapper must produce a value, found {}",
                    describe_ty(other)
                ),
                span,
            )]);
        }
    };
    // ADR 0056 decision 5: the value of a fold or scan is free of `!`.
    if opt.may_fail() {
        return Err(vec![TypeError::new(
            format!(
                "{what} requires a bag of values; this mapper may produce an \
                 invalid one, so discharge it with `!!` upstream"
            ),
            span,
        )]);
    }
    if opt.may_be_missing() {
        return Err(vec![TypeError::new(
            format!(
                // ADR 0039; the filter narrows the field.
                "{what} requires a total bag; this mapper may produce a missing value: \
                 drop the rows where it is missing upstream, as in \
                 `filter |_, r| not (r.x is missing)`, after which \
                 `r.x` is total, or, to count a missing value as a stated default \
                 instead, write `r.x ?? default` upstream"
            ),
            span,
        )]);
    }
    Ok(domain)
}

/// Check the combiner row's domain restriction against the accumulator's
/// domain.  Shared by `fold` and `scan` so the two primitives cannot drift on
/// it: the restrictions are properties of the *combiner*, not of the direction
/// the bag is reduced in.
fn require_combiner_domain(
    row: &'static CombinerRow,
    domain: &ColumnType,
    span: Span,
) -> Result<(), Vec<TypeError>> {
    let domain = domain.clone();
    let ok = match row.domain {
        CombinerDomain::Numeric => domain.is_numeric(),
        CombinerDomain::DimensionlessNumeric => {
            domain == ColumnType::Int || domain == ColumnType::Real
        }
        CombinerDomain::Orderable => domain.is_orderable(),
        CombinerDomain::Boolean => domain == ColumnType::Bool,
        CombinerDomain::Any => true,
    };
    if !ok {
        let expected = match row.domain {
            CombinerDomain::Numeric => "a numeric domain",
            // Name the reason: this is the one row whose restriction is not
            // obvious from the operator (ADR 0031, Decision 6).
            CombinerDomain::DimensionlessNumeric => {
                "a dimensionless numeric domain (`int` or bare `real`), since \
                 a dimensioned product's dimension would depend on the bag's \
                 size"
            }
            CombinerDomain::Orderable => "an orderable domain",
            CombinerDomain::Boolean => "`bool`",
            CombinerDomain::Any => unreachable!("`Any` always admits"),
        };
        // `bag.max` over an unordered enum: suggest `ordered` (ADR 0055).
        // `bag.sum` over a `bool`: the count of the true values is a
        // function of its own.
        let hint = match row.domain {
            CombinerDomain::Orderable => ordered_enum_hint(&domain),
            CombinerDomain::Numeric if domain == ColumnType::Bool => {
                "; to count the true values, use `bag.count_true`".to_string()
            }
            _ => String::new(),
        };
        return Err(vec![TypeError::new(
            format!(
                "the combiner `{}` folds {expected}, found {}{hint}",
                row.spelling,
                domain_name(&domain)
            ),
            span,
        )]);
    }
    Ok(())
}

/// `scan`/`prescan : combiner -> (row -> value) -> (row -> key) -> rows ->
/// bag` (ADR 0031, Decision 7).  Backed by ADR 0029's Stage 2, proved in
/// `formal/Mensura/Arranged.lean`: `IsArrangement` with its existence and
/// Tier 1 uniqueness theorems, `scanBag`/`prescanBag` as two slices of one
/// `List.scanl`, the coherence theorem that a scan's last element is the
/// corresponding fold, and `scanFiber_splitSafe`.
///
/// The result is a **bag**, not a value: a scan emits one row per input row, so
/// it is the window shape of `map_bags` rather than the reducing one.
///
/// # Completeness
///
/// The completeness demand is **per combiner row**, not per output shape
/// (ADR 0037 decision 5).  Under a fold-admitting combiner a scan *contains*
/// its reduction: the last entry of the inclusive scan is the fold
/// (`Mensura.scanl_getLast_eq_foldBag`), and every output row folds a prefix,
/// so a missing early row corrupts every later output.  It therefore demands
/// the same fiber-completeness fact a reducing `map_bags` demands (ADR 0023);
/// exempting it would make `` scan `+` `` a loophole recomputing `` fold `+` ``
/// without the obligation.  The keep combiners' outputs are claims about
/// adjacency among *present* rows ("the previous reading in this bag"), which
/// a partial bag represents honestly, so they demand nothing.  The demand axis
/// is "does any output row's claim quantify over absent rows", and the closed
/// table's `folds` column is that line.
///
/// # Optionality
///
/// | | identity (`+ * or and`) | identity-free (`<< >> <: :>`) |
/// | --- | --- | --- |
/// | `scan` | total | total |
/// | `prescan` | total | **optional** |
///
/// An inclusive scan is total at every row because position `i` folds elements
/// `1..i`, which is never empty, so the identity is never consulted.  An
/// exclusive scan's first position folds the *empty* prefix, so an
/// identity-free combiner has no answer there and the result carries a missing
/// value.  That is where `lag`'s missing first row comes from: it falls out of
/// the row's `has_identity` being false, not from any rule about `lag`.
///
/// `type_fold`'s comment on its own totality branch anticipated this change and
/// named a possibly-empty bag as the trigger.  `prescan` is a *second* trigger
/// it did not name: the bag is non-empty, but a proper prefix of it can be.
fn type_scan(
    ctx: &Context,
    which: Builtin,
    op: BinOp,
    mapper: &Ty,
    key: &Ty,
    bag: &Ty,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let what = format!("`{}`", which.name());
    let element = element_of(bag, &what, span)?;
    let mapped = apply_mapper(ctx, mapper, element.clone(), &what, span)?;
    let row = combiner_row(op).expect("resolved from the table");
    let domain = accumulator_domain(&mapped, &what, span)?;
    require_combiner_domain(row, &domain, span)?;
    // The key orders the fiber, so its obligation is decidable (an orderable
    // domain) and it contributes nothing to the result type.
    let key_ty = apply_mapper(ctx, key, element, &format!("{what}'s order key"), span)?;
    require_orderable_key(&key_ty, &what, span)?;
    require_tie_free_key(ctx, key, &what, span)?;
    require_complete_fiber(ctx, row, &what, span)?;
    let opt = if which == Builtin::Prescan && !row.has_identity {
        Optionality::Optional
    } else {
        Optionality::Total
    };
    Ok(Ty::Bag { domain, opt })
}

/// The order key's obligation: a single value in an orderable domain, present
/// at every row.
///
/// Totality is required for a reason the ADR does not name: a missing key has
/// no position in the order, so there is no arrangement to scan over.  The fix
/// is upstream, which the diagnostic says.
///
/// A `desc`-marked key is accepted and its direction discarded here: direction
/// changes the arrangement, not the obligation, since the dual of a total order
/// is total (`Mensura.arrangeList` at `OrderDual`).
fn require_orderable_key(key_ty: &Ty, what: &str, span: Span) -> Result<(), Vec<TypeError>> {
    // A lexicographic key: each component obeys the scalar rules (ADR 0078).
    if let Ty::Lex(parts) = key_ty {
        return parts
            .iter()
            .try_for_each(|part| require_orderable_key(part, what, span));
    }
    let inner = match key_ty {
        Ty::Desc(inner) => inner.as_ref(),
        other => other,
    };
    match inner {
        Ty::Value { domain, opt, .. } => {
            // ADR 0056 decision 5: a failure is no key.
            if opt.may_fail() {
                return Err(vec![TypeError::new(
                    format!(
                        "{what}'s order key may produce an invalid value, \
                         which has no position in the order; discharge the \
                         key with `!!` first"
                    ),
                    span,
                )]);
            }
            if opt.may_be_missing() {
                return Err(vec![TypeError::new(
                    format!(
                        // ADR 0039.
                        "{what}'s order key may produce a missing value, which \
                         has no position in the order; filter the bag or \
                         discharge the key with `??` first"
                    ),
                    span,
                )]);
            }
            if !domain.is_orderable() {
                return Err(vec![TypeError::new(
                    format!(
                        "{what}'s order key must land in an orderable domain \
                         (`int`, `real`, a dimensioned real, `date`, `datetime`, \
                         `instant`, or an ordered enum), found {}{}",
                        domain_name(domain),
                        ordered_enum_hint(domain)
                    ),
                    span,
                )]);
            }
            Ok(())
        }
        // A record's labels carry no meaning in an order (ADR 0078).
        Ty::Record(_) => Err(vec![TypeError::new(
            format!(
                "{what}'s order key must be an orderable value or a \
                 sequence of them, as in `|r| (r.a, desc r.b)`, not a record"
            ),
            span,
        )]),
        other => Err(vec![TypeError::new(
            format!(
                "{what}'s order key must produce an orderable value, found {}",
                describe_ty(other)
            ),
            span,
        )]),
    }
}

/// **The Tier 1 obligation**: a scan's order key must be tie-free on each fiber,
/// because otherwise the arrangement is not unique and the intermediate values
/// are not determined (`Mensura.IsArrangement.unique`).
///
/// This is the ordered counterpart of the reducing shape's completeness demand
/// (ADR 0023), and it is the same *kind* of obligation: a property of the data,
/// undecidable in general, decidable in a tracked special case, established
/// upstream or admitted by fiat.  ADR 0029 Decision 11 already says ties are
/// "structurally the same problem as completeness"; this is that, enforced.
///
/// Two ways to discharge it:
///
/// 1. **The row's identity, checked** (ADR 0078 decision 2).  The columns the
///    key's components project (`r.c`, under `desc` or in a sequence), with
///    the current key columns, contain a grading (ADR 0024), so two tied rows
///    of one fiber agree on a whole grading and are the same row
///    (`Mensura.keyInjOn_of_gradedOn`, generalizing
///    `Mensura.keyInjOn_demote_tag`); or they cover every column, so two tied
///    rows are equal rows (`Mensura.keyInjOn_of_covers`).  A computed
///    component projects nothing and spoils nothing.
/// 2. **`assume { arranged }`**, for an order no grading covers: the claim
///    ADR 0029 Decision 11 calls tier 3, admitted locally and visibly the way
///    `assume { complete }` admits completeness (ADR 0017).
///
/// A `desc` marker is transparent: the dual of an injective key is injective.
fn require_tie_free_key(
    ctx: &Context,
    key: &Ty,
    what: &str,
    span: Span,
) -> Result<(), Vec<TypeError>> {
    let Some(facts) = &ctx.fiber_facts else {
        // No fiber in scope, so nothing to arrange.  Unreachable through
        // `type_scan` (its bag argument came from a group lambda), but the
        // conservative branch is to demand nothing rather than to invent a fact.
        return Ok(());
    };
    if facts.assumed {
        return Ok(());
    }
    let projected = key_projections(key);
    if facts.tie_free(&projected) {
        return Ok(());
    }
    let order = if projected.is_empty() {
        "is computed and may have ties".to_string()
    } else {
        let names: Vec<String> = projected.iter().map(|c| format!("`{c}`")).collect();
        format!(
            "on {} may have ties: nothing says at most one row per key \
             shares {}",
            names.join(", "),
            if names.len() == 1 { "it" } else { "them" }
        )
    };
    Err(vec![TypeError::new(
        format!(
            "{what}'s order key {order}, so the arrangement is not \
             determined; {}",
            tie_remedy(facts.identity_hint(&projected))
        ),
        span,
    )])
}

/// `fold_by : (T -> T -> T) -> (row -> T) -> (row -> key) -> rows -> T`
/// (ADR 0069): arrange the fiber by the key, map each row, and fold left to
/// right, the first value in key order starting the fold.  Its result is the
/// last entry of the corresponding scan.
///
/// The key fixes the order, so determinism needs no law on the combiner
/// (`Mensura.foldByFiber_eq_of_isArrangement`), and the combiner may be any
/// curried function `T -> T -> T` besides a backticked table operator.  The
/// key obeys `scan`'s rules unchanged.  The result is one value per group,
/// so a body using it is the reducing shape, whose completeness demand the
/// pipeline layer makes for every reducer, `fold_by` at every combiner
/// included.  A group is never empty, so the result is total
/// (`Mensura.foldByList_isSome`).
fn type_fold_by(
    ctx: &Context,
    combiner: &BuiltinArg,
    mapper: &Ty,
    key: &Ty,
    bag: &Ty,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let what = "`fold_by`";
    let element = element_of(bag, what, span)?;
    let mapped = apply_mapper(ctx, mapper, element.clone(), what, span)?;
    let domain = accumulator_domain(&mapped, what, span)?;
    match combiner {
        BuiltinArg::Combiner(op) => {
            let row = combiner_row(*op).expect("resolved from the table");
            require_combiner_domain(row, &domain, span)?;
        }
        BuiltinArg::Ty(f) => require_binary_combiner(ctx, f, &domain, span)?,
    }
    let key_ty = apply_mapper(ctx, key, element, &format!("{what}'s order key"), span)?;
    require_orderable_key(&key_ty, what, span)?;
    require_tie_free_key(ctx, key, what, span)?;
    Ok(total(domain))
}

/// `map_ranked : (element -> W) -> (W -> W -> element -> value) ->
/// (element -> key) -> bag -> bag` (ADR 0071).  Each element `e` maps to
/// `f below through e`: the summed weight of the elements whose key is
/// strictly less than `e`'s, and of those whose key is at most `e`'s.
///
/// The result is a function of the multiset whatever the arrangement
/// (`Mensura.rankedBag` is defined on it directly), so the key obeys the
/// scans' domain rules but carries **no tie demand**.  Every output
/// quantifies over the whole bag, so completeness is demanded at every
/// weight (ADR 0037 decision 5's axis).  The weight is summed with `+`, so it
/// lands in a numeric domain, total and valid, as a fold's values do.
fn type_map_ranked(
    ctx: &Context,
    weight: &Ty,
    mapper: &Ty,
    key: &Ty,
    bag: &Ty,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let what = "`map_ranked`";
    let element = element_of(bag, what, span)?;
    let weighed = apply_mapper(
        ctx,
        weight,
        element.clone(),
        &format!("{what}'s weight"),
        span,
    )?;
    let w = accumulator_domain(&weighed, &format!("{what}'s weight"), span)?;
    let plus = combiner_row(BinOp::Add).expect("`+` is in the table");
    require_combiner_domain(plus, &w, span)?;
    // A sum of non-negative weights is non-negative, and the sum through an
    // element includes its own weight, so positive weights give a positive
    // `through` (ADR 0056 decision 7).
    let wf = facts_of(&weighed);
    let below = with_facts(
        total(w.clone()),
        Facts {
            nonneg: wf.nonneg,
            ..Facts::NONE
        },
    );
    let through = with_facts(
        total(w),
        Facts {
            nonneg: wf.nonneg,
            nonzero: wf.nonneg && wf.nonzero,
            one: false,
            value: None,
        },
    );
    let result = apply_ranked_mapper(ctx, mapper, [below, through, element.clone()], span)?;
    let key_ty = apply_mapper(ctx, key, element, &format!("{what}'s order key"), span)?;
    require_orderable_key(&key_ty, what, span)?;
    require_whole_fiber(ctx, what, span)?;
    match result {
        Ty::Value { domain, opt, .. } => Ok(Ty::Bag { domain, opt }),
        other => Err(vec![TypeError::new(
            format!(
                "{what}'s mapper must produce a value, found {}",
                describe_ty(&other)
            ),
            span,
        )]),
    }
}

/// Apply `map_ranked`'s mapper to its three arguments, one at a time: it is
/// curried, `|below| |through| |e| ...`, as `fold_by`'s combiner is.
fn apply_ranked_mapper(
    ctx: &Context,
    mapper: &Ty,
    args: [Ty; 3],
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let what = "`map_ranked`'s mapper";
    let mut f = mapper.clone();
    for (i, arg) in args.into_iter().enumerate() {
        f = match &f {
            Ty::Fn(c) if c.params.len() == 1 => apply_mapper(ctx, &f, arg, what, span)?,
            Ty::Fn(_) => {
                return Err(vec![TypeError::new(
                    format!(
                        "{what} takes the weight below, the weight through, \
                         and the element, one at a time: write \
                         `|below| |through| |e| ...`; `|below, through, e| ...` \
                         takes one tuple"
                    ),
                    span,
                )]);
            }
            other if i == 0 => {
                return Err(vec![TypeError::new(
                    format!(
                        "{what} must be a function of three arguments, \
                         `|below| |through| |e| ...`, found {}",
                        describe_ty(other)
                    ),
                    span,
                )]);
            }
            other => {
                return Err(vec![TypeError::new(
                    format!(
                        "{what} takes three arguments, `|below| |through| |e| \
                         ...`, but this one returns {} after {i}",
                        describe_ty(other)
                    ),
                    span,
                )]);
            }
        };
    }
    Ok(f)
}

/// `map_ranked`'s completeness demand: unlike a scan's, it does not depend
/// on a combiner row, since every output counts the whole bag (ADR 0071
/// decision 4).  Discharged as a reducer's is.
fn require_whole_fiber(ctx: &Context, what: &str, span: Span) -> Result<(), Vec<TypeError>> {
    match &ctx.fiber_facts {
        Some(facts) if !facts.complete => Err(vec![TypeError::new(
            format!(
                "{what} weighs each element against the whole bag, so it \
                 needs completeness over the current key like any reducer; {}",
                completeness_remedy(&facts.remedy)
            ),
            span,
        )]),
        // No fiber in scope, so no bag to be partial, as for the scans.
        _ => Ok(()),
    }
}

/// A function combiner's obligation (ADR 0069 decision 2): two curried
/// arguments, typed by substitution at the accumulator's type `T`, and a body
/// of type `T` exactly, dimension included and free of `?` and `!`.  The
/// accumulator's type must be invariant, as a table row's is.
fn require_binary_combiner(
    ctx: &Context,
    f: &Ty,
    domain: &ColumnType,
    span: Span,
) -> Result<(), Vec<TypeError>> {
    let what = "`fold_by`'s combiner";
    let t = domain_name(domain);
    let step = |f: &Ty| -> Result<Ty, Vec<TypeError>> {
        match f {
            Ty::Fn(c) if c.params.len() == 1 => {
                apply_mapper(ctx, f, total(domain.clone()), what, span)
            }
            Ty::Fn(_) => Err(vec![TypeError::new(
                format!(
                    "{what} takes the accumulator and then the next value, one \
                     at a time: write `|acc| |x| ...`; `|acc, x| ...` takes \
                     one pair"
                ),
                span,
            )]),
            other => Err(vec![TypeError::new(
                format!(
                    "{what} must be a backticked operator or a function of two \
                     arguments, `|acc| |x| ...`, found {}",
                    describe_ty(other)
                ),
                span,
            )]),
        }
    };
    let once = step(f)?;
    if !matches!(once, Ty::Fn(_)) {
        return Err(vec![TypeError::new(
            format!(
                "{what} takes two arguments, `|acc| |x| ...`, but this one \
                 returns {} after the first",
                describe_ty(&once)
            ),
            span,
        )]);
    }
    match step(&once)? {
        Ty::Value { domain: d, opt, .. } => {
            if opt.may_fail() {
                return Err(vec![TypeError::new(
                    format!(
                        "{what} may produce an invalid value; it must return \
                         a `{t}`, so discharge it with `!!`"
                    ),
                    span,
                )]);
            }
            if opt.may_be_missing() {
                return Err(vec![TypeError::new(
                    format!(
                        "{what} may produce a missing value; it must return \
                         a `{t}`, so discharge it with `??`"
                    ),
                    span,
                )]);
            }
            if d != *domain {
                return Err(vec![TypeError::new(
                    format!(
                        "{what} must return the type it folds, `{t}`, found \
                         `{}`",
                        domain_name(&d)
                    ),
                    span,
                )]);
            }
            Ok(())
        }
        other => Err(vec![TypeError::new(
            format!(
                "{what} must return the type it folds, `{t}`, found {}",
                describe_ty(&other)
            ),
            span,
        )]),
    }
}

/// **The per-combiner completeness demand** (ADR 0037 decision 5, settling
/// ADR 0029's flag): under a fold-admitting combiner a scan contains its
/// reduction, so it demands the fiber-completeness fact a reducing `map_bags`
/// demands (ADR 0023), discharged the same two ways (`Complete` at the current
/// key, or a `singletons` cardinality whose present fiber is trivially whole).
/// The keep combiners demand nothing: their outputs are claims about adjacency
/// among *present* rows, which a partial bag represents honestly.  The line is
/// the closed table's own admission column, so this is a lookup, not an
/// analysis.
fn require_complete_fiber(
    ctx: &Context,
    row: &CombinerRow,
    what: &str,
    span: Span,
) -> Result<(), Vec<TypeError>> {
    if !row.folds {
        return Ok(());
    }
    let Some(facts) = &ctx.fiber_facts else {
        // No fiber in scope, so no bag to be partial: the same conservative
        // branch as the tie demand above.
        return Ok(());
    };
    if facts.complete {
        return Ok(());
    }
    Err(vec![TypeError::new(
        format!(
            // ADR 0037 decision 5.
            "{what} at the combiner `{}` contains its reduction (every output \
             row folds a prefix of the bag, and its last row is the fold \
             itself), so it needs completeness over the current key like any \
             reducer; {}",
            row.spelling,
            completeness_remedy(&facts.remedy)
        ),
        span,
    )])
}

/// How to establish the completeness a reducer demands.  A mechanism leads
/// when one applies: over a keyless `store` read whole, declaring it a
/// `registry` (ADR 0076); over a window on a contracted point, `closed`
/// (ADR 0037 decision 4).  Elsewhere the claim is `assume { complete }`,
/// after any `demote`, since a registry's fact does not survive a
/// coarsening (ADR 0035).
pub(crate) fn completeness_remedy(remedy: &CompletenessRemedy) -> String {
    match remedy {
        CompletenessRemedy::Registry(store) => format!(
            "`{store}` is a keyless `store`, so declare it a `registry` \
             instead, which is complete by mechanism, or else establish \
             completeness with `assume {{ complete }}` first"
        ),
        CompletenessRemedy::Closed(window) => format!(
            "`{window}` windows a point with a `lateness` contract, so insert \
             `closed` before this stage, which drops the windows that can \
             still receive a row and makes the rest complete by mechanism, \
             or else establish completeness with `assume {{ complete }}` \
             first, which claims the still-open windows whole too"
        ),
        // ADR 0083: a claim survives a `demote` back to the key it was
        // made at, so "after any `demote`" is advice, not the only form.
        CompletenessRemedy::Assume => "establish it with `assume { complete }` first, after any \
                 `demote` or `group_by` that moves key columns out (a claim \
                 does not survive a coarsening below the key it was made at)"
            .to_string(),
    }
}

/// The columns a key lambda's components project (`|r| r.c`, possibly under
/// `desc`, possibly in a sequence).  A computed component projects nothing,
/// since its injectivity is not a question the checker can answer.
fn key_projections(key: &Ty) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Ty::Fn(c) = key
        && let [row] = &c.params[..]
    {
        projected_columns(&c.body, &row.name, &c.names, &mut out);
    }
    out
}

/// The columns an order-key body projects, looking through `desc`, into the
/// components of a sequence (ADR 0078), and through a lambda applied to the
/// row.
///
/// The last case is not an edge case: `series.lead` is defined as
/// `|value| |key| prescan `:>` value (|r| desc (key r))`, so once the caller's
/// key is substituted the body reads `desc ((|r| r.taken_at) r)`.  Refusing to
/// look through that application would make `lead` permanently unprovable while
/// `lag` at the same column is fine, which would be an artefact of how the
/// library happens to be written rather than a fact about the data.
fn projected_columns(
    body: &Expr,
    row: &str,
    env: &BTreeMap<String, Ty>,
    out: &mut BTreeSet<String>,
) {
    let is_row = |e: &Expr| matches!(&e.kind, ExprKind::Name(n) if n == row);
    match &body.kind {
        // `desc` is transparent: the dual of an injective key is injective.
        ExprKind::App(head, arg) if matches!(&head.kind, ExprKind::Name(n) if n == "desc") => {
            projected_columns(arg, row, env, out)
        }
        ExprKind::Tuple(items) => {
            for item in items {
                projected_columns(item, row, env, out);
            }
        }
        ExprKind::App(head, arg) if is_row(arg) => match &head.kind {
            // A lambda applied to the row: its parameter is the row.
            ExprKind::Lambda { params, body, .. } if params.len() == 1 => {
                projected_columns(body, &params[0].name, env, out)
            }
            // A *captured* function applied to the row.  This is the `lead`
            // case: the caller's key arrives in the closure's environment rather
            // than inlined in the body, so follow it there.
            ExprKind::Name(n) => {
                if let Some(Ty::Fn(inner)) = env.get(n)
                    && let [p] = &inner.params[..]
                {
                    projected_columns(&inner.body, &p.name, &inner.names, out);
                }
            }
            _ => {}
        },
        ExprKind::Member(base, field) if is_row(base) => {
            out.insert(field.name.clone());
        }
        _ => {}
    }
}

/// `map : (element -> value) -> bag -> bag` (ADR 0031, Decision 3): the
/// projection functor and the explicit form of `b.x`.  It is not a reduction,
/// so it needs no combiner and no proof gate beyond `Multiset.map`.
fn type_map(ctx: &Context, mapper: &Ty, bag: &Ty, span: Span) -> Result<Ty, Vec<TypeError>> {
    let element = element_of(bag, "`map`", span)?;
    match apply_mapper(ctx, mapper, element, "`map`", span)? {
        Ty::Value { domain, opt, .. } => Ok(Ty::Bag { domain, opt }),
        other => Err(vec![TypeError::new(
            format!(
                "`map`'s mapper must produce a value, found {}",
                describe_ty(&other)
            ),
            span,
        )]),
    }
}

/// A short name for a `Ty` in diagnostics.
fn ty_name(ty: &Ty) -> String {
    match ty {
        Ty::Value { domain, .. } => domain_name(domain),
        Ty::Bag { domain, .. } => format!("bag of {}", domain_name(domain)),
        Ty::Rows(_) => "bag of rows".to_string(),
        Ty::Record(_) => "record".to_string(),
        Ty::Desc(inner) => format!("descending {}", ty_name(inner)),
        Ty::Lex(_) => "order key".to_string(),
        Ty::Fn(_) | Ty::Builtin(_) => "function".to_string(),
    }
}

/// `desc` (ADR 0031, Decision 7): wrap an orderable value in its order dual.
/// Orderable in, orderable out, never storable and never ascribable.
///
/// A direction *marker* rather than a comparator, forced by the same epistemics
/// as the combiner table: a comparator's obligation is a law (a strict total
/// order), unverifiable on a user lambda, so keys stay values in orderable
/// domains and direction stays a marker.  In `formal/` the marker is Mathlib's
/// `OrderDual`, so `Mensura.arrangeList` absorbs it with no new structure and
/// Tier 1 survives it (the dual of a total order is total, and the dual of an
/// injective key is injective).
fn type_desc(ctx: &Context, arg: &Expr) -> Result<Ty, Vec<TypeError>> {
    let span = arg.span;
    match type_expr(ctx, arg)? {
        // `desc` of a sequence distributes, flipping each component
        // (ADR 0078): the dual of a lexicographic order is the
        // lexicographic order of the duals.
        Ty::Lex(parts) => parts
            .into_iter()
            .map(|part| match part {
                Ty::Desc(inner) => Ok(*inner),
                Ty::Value { domain, opt, .. } if domain.is_orderable() => {
                    Ok(Ty::Desc(Box::new(Ty::Value {
                        domain,
                        opt,
                        facts: Facts::NONE,
                    })))
                }
                Ty::Value { domain, .. } => Err(vec![not_orderable_desc(&domain, span)]),
                other => Err(vec![TypeError::new(
                    format!("`desc` orders a value, found {}", describe_ty(&other)),
                    span,
                )]),
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Ty::Lex),
        Ty::Value { domain, opt, .. } if domain.is_orderable() => {
            Ok(Ty::Desc(Box::new(Ty::Value {
                domain,
                opt,
                facts: Facts::NONE,
            })))
        }
        Ty::Value { domain, .. } => Err(vec![not_orderable_desc(&domain, span)]),
        // The dual of the dual is the original order, so a double marker is
        // always a mistake rather than a no-op worth accepting silently.
        Ty::Desc(_) => Err(vec![TypeError::new(
            "`desc` is already applied here; the dual of the dual is the \
             original order",
            span,
        )]),
        other => Err(vec![TypeError::new(
            format!(
                "`desc` marks an orderable value or an order key `(a, b)` \
                 as descending, found {}",
                describe_ty(&other)
            ),
            span,
        )]),
    }
}

fn not_orderable_desc(domain: &ColumnType, span: Span) -> TypeError {
    TypeError::new(
        format!(
            "`desc` orders an orderable domain (`int`, `real`, a \
             dimensioned real, `date`, `datetime`, `instant`, or an \
             ordered enum), found {}{}",
            domain_name(domain),
            ordered_enum_hint(domain)
        ),
        span,
    )
}

/// A parenthesized sequence `(a, desc b, ...)` (ADR 0078): a lexicographic
/// order key.  Each component is a value or a `desc`-marked one, and a
/// nested sequence flattens into its place, since lexicographic comparison
/// is associative.  The order-key rules (orderable, total, valid) are the
/// key site's, as they are for a scalar key.
fn type_lex(ctx: &Context, items: &[Expr]) -> Result<Ty, Vec<TypeError>> {
    let mut parts = Vec::new();
    let mut errs = Vec::new();
    for item in items {
        match type_expr(ctx, item) {
            Ok(Ty::Lex(inner)) => parts.extend(inner),
            Ok(ty @ (Ty::Value { .. } | Ty::Desc(_))) => parts.push(ty),
            Ok(other) => errs.push(TypeError::new(
                format!(
                    "a tuple is not a single value; `( ... )` is only an \
                     order key, whose components are values, found {}",
                    describe_ty(&other)
                ),
                item.span,
            )),
            Err(e) => errs.extend(e),
        }
    }
    if errs.is_empty() {
        Ok(Ty::Lex(parts))
    } else {
        Err(errs)
    }
}

/// `format t x` (ADR 0057): the text of `x` in template `t`, a string
/// literal with one anonymous placeholder whose spec must fit `x`'s type.
/// With named placeholders, `format t r` writes each named field of the
/// record `r`, which may carry others.  Never fails; it lifts `?` and `!`
/// from the values it writes.  A quantity is rejected (decision 7): the
/// unit belongs in the template's text.
fn type_format(ctx: &Context, args: &[&Expr], head_span: Span) -> Result<Ty, Vec<TypeError>> {
    use mensura_syntax::formatting::{Spec, Template};
    let err = |msg: String, at: Span| Err(vec![TypeError::new(msg, at)]);
    let Some((template, values)) = args.split_first() else {
        return err(
            "`format` needs a template and a value, as in `format \"{}\" x`".to_string(),
            head_span,
        );
    };
    let ExprKind::Str(src) = &template.kind else {
        return err(
            "the template of `format` is a string literal, so that it is \
             checked with the program"
                .to_string(),
            template.span,
        );
    };
    let t = Template::parse(src).map_err(|e| vec![TypeError::new(e, template.span)])?;
    let what = if t.is_named() { "record" } else { "value" };
    let value = match values {
        [value] => value,
        [] => {
            return err(
                format!(
                    "`format` needs the {what} for its template's \
                     placeholders, as in `format \"{{}}\" x` or \
                     `format \"{{.a}}\" r`"
                ),
                head_span,
            );
        }
        [_, extra, ..] => {
            return err(
                format!("the template takes one {what}, so `format` takes one value after it"),
                extra.span,
            );
        }
    };
    let ty = type_expr(ctx, value)?;
    // Each placeholder's value type, with where to point a complaint.
    let holes: Vec<(Ty, String)> = if t.is_named() {
        // Decision 2: the record may carry fields the template does not
        // name, such as a whole row.
        let Ty::Record(fields) = &ty else {
            return err(
                format!(
                    "a template with named placeholders writes the fields of \
                     a record, found {}",
                    describe_ty(&ty)
                ),
                value.span,
            );
        };
        let mut holes = Vec::new();
        for p in &t.holes {
            let name = p.field.as_ref().expect("named");
            let Some(field) = fields.get(name) else {
                return err(
                    format!("the record has no field `.{name}` for the template's `{{.{name}}}`"),
                    value.span,
                );
            };
            holes.push((field.clone(), format!("field `.{name}`")));
        }
        holes
    } else {
        vec![(ty, "the value".to_string())]
    };
    let mut opt = Optionality::Total;
    for ((ty, what), p) in holes.iter().zip(&t.holes) {
        let domain = match ty {
            Ty::Value { domain, opt: o, .. } => {
                opt = opt.join(*o);
                domain
            }
            other => {
                return err(
                    if p.field.is_some() {
                        format!(
                            "`format` writes a single value into each \
                             placeholder, and {what} is {}",
                            describe_ty(other)
                        )
                    } else {
                        format!(
                            "`format` writes a single value, found {}",
                            describe_ty(other)
                        )
                    },
                    value.span,
                );
            }
        };
        let Some(kind) = template_kind(domain) else {
            return err(
                format!(
                    "`format` does not write a quantity ({}): divide it by a \
                     unit and put the unit in the template, as in \
                     `format \"{{}} km\" (d / si.km)`",
                    domain_name(domain)
                ),
                value.span,
            );
        };
        Spec::parse(p.spec.as_deref(), kind).map_err(|e| vec![TypeError::new(e, template.span)])?;
    }
    Ok(Ty::Value {
        domain: ColumnType::Text,
        opt,
        facts: Facts::NONE,
    })
}

/// The ambient entry under which the resolver records an enum declaration,
/// so that a bracket naming it (`parse[Status!]`) types.  The space makes
/// it a name no program can write, so it never collides with a binding.
pub fn enum_entry(name: &str) -> String {
    format!("__enum {name}")
}

/// The template's placeholder kind for a domain `format` and `parse`
/// handle, or `None` for a quantity.
fn template_kind(domain: &ColumnType) -> Option<mensura_syntax::formatting::Kind> {
    use mensura_syntax::formatting::Kind;
    Some(match domain {
        ColumnType::Int => Kind::Int,
        ColumnType::Real => Kind::Real,
        ColumnType::Bool => Kind::Bool,
        ColumnType::Date => Kind::Date,
        ColumnType::Instant => Kind::Instant,
        ColumnType::DateTime => Kind::DateTime,
        ColumnType::Text => Kind::Text,
        ColumnType::Enum { .. } => Kind::Enum,
        ColumnType::Quantity(_) => return None,
    })
}

/// `parse` written without its bracket: the bracket names the result type,
/// which the text cannot.
fn parse_needs_bracket(span: Span) -> TypeError {
    TypeError::new(
        "`parse` names the type it reads in brackets, with its `!`, as in \
         `parse[int!] \"{}\" s`",
        span,
    )
}

/// `parse[T!] t s` (ADR 0057 decision 2, ADR 0068): the value of type `T`
/// that text `s` holds in template `t`, failed when `s` is outside the
/// template's language.  The bracket is the result type and must carry its
/// `!`; the input's `?` and `!` lift, so a `text?` gives a `T?!`.
///
/// `parse[.f: F!, ...] t s`, the record form (decisions 2 and 3): one field
/// entry per named placeholder, in any order, and a record whose every
/// field is `F!`.  It reads a total `text`.
fn type_parse(
    ctx: &Context,
    targs: &[TypeArg],
    args: &[&Expr],
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    use mensura_syntax::formatting::{Spec, Template};
    let err = |msg: String, at: Span| Err(vec![TypeError::new(msg, at)]);
    let record = targs.iter().any(|a| a.field.is_some());
    if record {
        if let Some(plain) = targs.iter().find(|a| a.field.is_none()) {
            return err(
                "a `parse` bracket holds one result type or only field \
                 entries, never both, as in `parse[int!]` or \
                 `parse[.a: int!, .b: text!]`"
                    .to_string(),
                plain.span,
            );
        }
        for (i, a) in targs.iter().enumerate() {
            let f = a.field.as_ref().expect("a field entry");
            if targs[..i]
                .iter()
                .any(|b| b.field.as_ref().is_some_and(|g| g.name == f.name))
            {
                return err(
                    format!("the field `.{}` is listed twice in the bracket", f.name),
                    a.span,
                );
            }
        }
    } else if targs.len() != 1 {
        return err(
            "`parse` takes one result type, as in `parse[int!] \"{}\" s`".to_string(),
            span,
        );
    }
    let mut domains = Vec::with_capacity(targs.len());
    for a in targs {
        domains.push(parse_domain(ctx, a)?);
    }
    let (template, text) = match args {
        [template, text] => (template, text),
        [] | [_] => {
            return err(
                "`parse[...]` needs a template and the text to read, as in \
                 `parse[int!] \"{}\" s`"
                    .to_string(),
                span,
            );
        }
        [_, _, extra, ..] => {
            return err(
                "`parse` reads one text after its template".to_string(),
                extra.span,
            );
        }
    };
    let ExprKind::Str(src) = &template.kind else {
        return err(
            "the template of `parse` is a string literal, so that it is \
             checked with the program"
                .to_string(),
            template.span,
        );
    };
    let t = Template::parse(src).map_err(|e| vec![TypeError::new(e, template.span)])?;
    let at_template = |e: String| vec![TypeError::new(e, template.span)];
    if record != t.is_named() {
        return err(
            if record {
                "the bracket lists fields, so the template names them, as in \
                 `parse[.a: int!, .b: text!] \"{.a} {.b}\" s`"
            } else {
                "the template names its fields, so the bracket lists them, as \
                 in `parse[.a: int!, .b: text!] \"{.a} {.b}\" s`"
            }
            .to_string(),
            template.span,
        );
    }
    // The domain of each placeholder, in template order.
    let mut holes = Vec::with_capacity(t.holes.len());
    if record {
        for p in &t.holes {
            let name = p.field.as_ref().expect("named");
            let Some(i) = targs
                .iter()
                .position(|a| a.field.as_ref().is_some_and(|f| &f.name == name))
            else {
                return err(
                    format!(
                        "the template's field `.{name}` has no entry in the \
                         bracket; add `.{name}: T!` with its type"
                    ),
                    template.span,
                );
            };
            holes.push(&domains[i]);
        }
        if let Some(a) = targs.iter().find(|a| {
            let f = a.field.as_ref().expect("a field entry");
            !t.holes
                .iter()
                .any(|p| p.field.as_ref().is_some_and(|g| *g == f.name))
        }) {
            return err(
                format!(
                    "the bracket's field `.{}` is not in the template",
                    a.field.as_ref().expect("a field entry").name
                ),
                a.span,
            );
        }
    } else {
        holes.push(&domains[0]);
    }
    for (i, (p, domain)) in t.holes.iter().zip(&holes).enumerate() {
        let kind = template_kind(domain).expect("a named scalar type is no quantity");
        let spec = Spec::parse(p.spec.as_deref(), kind).map_err(at_template)?;
        t.check_parse(i, &spec, kind).map_err(at_template)?;
    }
    let opt = match type_expr(ctx, text)? {
        Ty::Value {
            domain: ColumnType::Text,
            opt,
            ..
        } => opt,
        other => {
            return err(
                format!("`parse` reads a `text`, found {}", describe_ty(&other)),
                text.span,
            );
        }
    };
    if !record {
        return Ok(Ty::Value {
            domain: domains.pop().expect("one result type"),
            opt: opt.join(Optionality::Failing),
            facts: Facts::NONE,
        });
    }
    // Decision 2: the markers sit on the fields, never on the record, so
    // the input is total.  ADR 0057 leaves a `text?` input open.
    if opt != Optionality::Total {
        return err(
            format!(
                "the record form of `parse` reads a total `text`, and this \
                 one is `text{}`; settle the text first (`s ?? \"\"`, \
                 `s !! \"\"`), or read each value with `parse[T!] \"{{}}\"`, \
                 which lifts the markers",
                opt.suffix()
            ),
            text.span,
        );
    }
    Ok(Ty::Record(
        targs
            .iter()
            .zip(domains)
            .map(|(a, domain)| {
                (
                    a.field.as_ref().expect("a field entry").name.clone(),
                    Ty::Value {
                        domain,
                        opt: Optionality::Failing,
                        facts: Facts::NONE,
                    },
                )
            })
            .collect(),
    ))
}

/// The domain a `parse` bracket element names: a scalar type or an enum,
/// with its `!` and no `?`.
fn parse_domain(ctx: &Context, arg: &TypeArg) -> Result<ColumnType, Vec<TypeError>> {
    use mensura_syntax::TypeKind;
    let err = |msg: String, at: Span| Err(vec![TypeError::new(msg, at)]);
    let target = &arg.ty;
    let TypeKind::Named(tname) = &target.kind else {
        return err(
            "`parse` does not read a quantity: read a `real` and multiply it \
             by its unit, as in `parse[real!] \"{} km\" s * si.km`"
                .to_string(),
            target.span,
        );
    };
    if let Some(q) = target.optional {
        return err(
            if arg.field.is_some() {
                "a field type of `parse` takes no `?`: the text holds the \
                 field, or the field has failed"
            } else {
                "the result type of `parse` takes no `?`: a missing text gives \
                 a missing value without it"
            }
            .to_string(),
            q,
        );
    }
    let domain = match tname.name.as_str() {
        "int" => ColumnType::Int,
        "real" => ColumnType::Real,
        "bool" => ColumnType::Bool,
        "date" => ColumnType::Date,
        "instant" => ColumnType::Instant,
        "datetime" => ColumnType::DateTime,
        "text" => ColumnType::Text,
        "string" => return err(crate::model::RETIRED_STRING.to_string(), tname.span),
        other => match ctx.ambient.get(&enum_entry(other)) {
            Some(Ty::Value { domain, .. }) => domain.clone(),
            _ => {
                return err(
                    format!(
                        "`parse` reads `int`, `real`, `bool`, `date`, `datetime`, \
                         `instant`, `text`, or an enum, and `{other}` is none of them"
                    ),
                    tname.span,
                );
            }
        },
    };
    if target.failing.is_none() {
        return err(
            match &arg.field {
                Some(f) => format!(
                    "`parse` fails on a text outside its template, so each \
                     field's type says so: write `.{}: {}!`",
                    f.name, tname.name
                ),
                None => format!(
                    "`parse` fails on a text outside its template, so its \
                     result type says so: write `parse[{}!]`",
                    tname.name
                ),
            },
            target.span,
        );
    }
    Ok(domain)
}

/// The rounding modes of a `real` to `int` cast (ADR 0053, Decision 3), in
/// the order a diagnostic lists them.  `exact` is the fallible sibling and
/// is listed separately, since it needs an `int?` target.
const ROUNDING_MODES: [&str; 5] = ["floor", "ceil", "trunc", "round", "round_even"];

/// Every mode name a `cast` accepts, as one diagnostic phrase.
fn valid_int_modes() -> String {
    let modes: Vec<String> = ROUNDING_MODES.iter().map(|m| format!("`{m}`")).collect();
    format!(
        "{} (as `cast[int, m]`), or `exact` (as `cast[int!, exact]`, invalid \
         unless the value is whole)",
        modes.join(", ")
    )
}

/// A bracketed head applied to `args` (ADR 0053, Decision 7).  `cast` and
/// `parse` (ADR 0057) accept brackets; any other head does not.  A field
/// entry `.f: T` belongs to `parse` alone (ADR 0057 decision 3).
fn apply_type_app(
    ctx: &Context,
    head: &Ident,
    targs: &[TypeArg],
    args: &[&Expr],
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    if head.name == "cast"
        && let Some(entry) = targs.iter().find(|a| a.field.is_some())
    {
        return Err(vec![TypeError::new(
            "a field entry such as `.a: int!` belongs in the bracket of the \
             record form of `parse` only; `cast` takes a type and a mode",
            entry.span,
        )]);
    }
    match head.name.as_str() {
        "cast" => match args {
            [arg] => {
                let targs: Vec<_> = targs.iter().map(|a| a.ty.clone()).collect();
                type_cast(ctx, &targs, arg, span)
            }
            [] => Err(vec![TypeError::new(
                "`cast[...]` needs the value to convert, as in `cast[real] x`",
                span,
            )]),
            _ => Err(vec![TypeError::new(
                "`cast[...]` converts one value; anything that varies per row \
                 is not part of a cast",
                span,
            )]),
        },
        "parse" => type_parse(ctx, targs, args, span),
        other => Err(vec![TypeError::new(
            format!(
                "`{other}` does not take bracketed type arguments; only `cast` \
                 and `parse` do (apply `{other}` to its arguments by \
                 juxtaposition)"
            ),
            span,
        )]),
    }
}

/// `cast[T] x` and `cast[T, mode] x` (ADR 0053): the one conversion form,
/// over a closed table of numeric rows.
///
/// - `int` to `real`: `cast[real] n`, total, no mode.
/// - `real` to `int`: `cast[int, m] x`, `m` a rounding mode; out of range is
///   an evaluation error, not a missing value, so the target is total.
/// - `real` to `int!`: `cast[int!, exact] x`, invalid unless whole
///   (ADR 0056 decision 6).
///
/// The bracket's type is the result type, `!` included: a fallible row must
/// say `!` and a total one must not, so the `!` always marks a conversion
/// that can fail.  Optional input lifts as for every operator, and a bag
/// lifts element-wise (the behaviour of the `to_real` it replaces).
/// Dimensioned values, text, and `bool` are never cast; each gets a pointer
/// to what to write instead.
fn type_cast(
    ctx: &Context,
    targs: &[mensura_syntax::TypeExpr],
    arg: &Expr,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    use mensura_syntax::TypeKind;
    let err = |msg: String, at: Span| Err(vec![TypeError::new(msg, at)]);
    let (target, mode) = match targs {
        [t] => (t, None),
        [t, m] => (t, Some(m)),
        _ => {
            return err(
                "`cast` takes a target type and at most one mode, as in \
                 `cast[int, round] x`"
                    .to_string(),
                span,
            );
        }
    };
    // The mode is a bare name; anything else in its slot is a type written
    // where a mode belongs.
    let mode = match mode {
        None => None,
        Some(m) => match &m.kind {
            TypeKind::Named(id) if m.optional.is_none() && m.failing.is_none() => Some(id),
            _ => {
                return err(
                    "the second bracket argument of `cast` is a mode name, \
                     such as `round`"
                        .to_string(),
                    m.span,
                );
            }
        },
    };
    let TypeKind::Named(tname) = &target.kind else {
        // ADR 0053, Decision 4.
        return err(
            "a dimensioned quantity is never cast: make one by multiplying by \
             its unit (`x * si.km`)"
                .to_string(),
            target.span,
        );
    };
    // ADR 0056 decision 6: the exact cast says it may fail with `!`.  An
    // absent operand stays absent by lifting, so no target takes a `?`.
    if let Some(q) = target.optional {
        return err(
            "a cast's target takes no `?`: an absent operand stays absent \
             without it, and a cast that may fail is `cast[int!, exact]`"
                .to_string(),
            q,
        );
    }
    let fallible_target = target.failing.is_some();
    let (domain, opt, bag, arg_facts) = match type_expr(ctx, arg)? {
        Ty::Value { domain, opt, facts } => (domain, opt, false, facts),
        Ty::Bag { domain, opt } => (domain, opt, true, Facts::NONE),
        other => {
            return err(
                format!(
                    "`cast` converts a value or a bag of values, found {}",
                    describe_ty(&other)
                ),
                arg.span,
            );
        }
    };
    if let ColumnType::Quantity(dim) = &domain {
        // ADR 0053, Decision 4.
        return err(
            format!(
                "a dimensioned value ({}) is never cast: read it as a number by \
                 dividing by a unit, as in `d / si.km`",
                dim.type_name()
            ),
            arg.span,
        );
    }
    let text = |at: Span| {
        err(
            "text is not converted by `cast`: write a value as text with \
             `format`, and read one from text with `parse`, as in \
             `parse[real!] \"{}\" s`"
                .to_string(),
            at,
        )
    };
    if domain == ColumnType::Text {
        return text(arg.span);
    }
    let result_domain = match (&domain, tname.name.as_str()) {
        (_, "text") => return text(target.span),
        (_, "string") => return err(crate::model::RETIRED_STRING.to_string(), target.span),
        // ADR 0053, Decision 5.
        (ColumnType::Bool, "int") => {
            return err(
                "there is no cast from bool to int; count true values with \
                 `bag.count_true` or `bag.count_if`"
                    .to_string(),
                span,
            );
        }
        // A cast to the operand's own type is the identity (ADR 0074
        // decision 4).  An integer is already whole, so every mode keeps
        // it, but none can fail.
        (ColumnType::Int, "int") => {
            if let Some(m) = mode
                && m.name != "exact"
                && !ROUNDING_MODES.contains(&m.name.as_str())
            {
                return err(
                    format!(
                        "unknown mode `{}` for a cast to `int`; the valid modes are {}",
                        m.name,
                        valid_int_modes()
                    ),
                    m.span,
                );
            }
            if fallible_target {
                let fix = match mode {
                    Some(m) => format!("cast[int, {}]", m.name),
                    None => "cast[int]".to_string(),
                };
                return err(
                    format!(
                        "the value is already an `int`, so the cast cannot \
                         fail and its target takes no `!`; write `{fix}`"
                    ),
                    target.span,
                );
            }
            ColumnType::Int
        }
        (ColumnType::Real, "real") => {
            if let Some(m) = mode {
                return err(
                    format!(
                        "a cast to `real` takes no mode, found `{}`; write `cast[real]`",
                        m.name
                    ),
                    m.span,
                );
            }
            if fallible_target {
                return err(
                    "a cast to `real` cannot fail, so its target takes no `!`; \
                     write `cast[real]`"
                        .to_string(),
                    target.span,
                );
            }
            ColumnType::Real
        }
        (ColumnType::Int, "real") => {
            if let Some(m) = mode {
                return err(
                    format!(
                        "`int` to `real` is exact and takes no mode, found `{}`; \
                         write `cast[real]`",
                        m.name
                    ),
                    m.span,
                );
            }
            if fallible_target {
                return err(
                    "`int` to `real` cannot fail, so its target takes no `!`; \
                     write `cast[real]`"
                        .to_string(),
                    target.span,
                );
            }
            ColumnType::Real
        }
        (ColumnType::Real, "int") => {
            let Some(m) = mode else {
                return err(
                    format!(
                        "a cast from `real` to `int` must name how it rounds: {}",
                        valid_int_modes()
                    ),
                    span,
                );
            };
            if m.name == "exact" {
                if !fallible_target {
                    return err(
                        "`exact` fails on a value that is not whole, so the \
                         cast must say so: write `cast[int!, exact]`"
                            .to_string(),
                        target.span,
                    );
                }
            } else if ROUNDING_MODES.contains(&m.name.as_str()) {
                if fallible_target {
                    return err(
                        format!(
                            "`{0}` always yields an int, so the target takes no \
                             `!`; write `cast[int, {0}]`",
                            m.name
                        ),
                        target.span,
                    );
                }
            } else {
                return err(
                    format!(
                        "unknown mode `{}` for a cast from `real` to `int`; the \
                         valid modes are {}",
                        m.name,
                        valid_int_modes()
                    ),
                    m.span,
                );
            }
            ColumnType::Int
        }
        (from, to) => {
            return err(
                format!(
                    "there is no cast from {} to {to}; `cast` converts `int` to \
                     `real` and `real` to `int`",
                    domain_name(from)
                ),
                span,
            );
        }
    };
    let opt = if fallible_target {
        opt.join(Optionality::Failing)
    } else {
        opt
    };
    Ok(if bag {
        Ty::Bag {
            domain: result_domain,
            opt,
        }
    } else {
        // `cast[real]` is exact on the values it converts, so it keeps the
        // sign (ADR 0056 decision 7); the identity keeps every fact.
        let facts = if result_domain == domain {
            arg_facts
        } else if result_domain == ColumnType::Real {
            Facts {
                value: None,
                ..arg_facts
            }
        } else {
            Facts::NONE
        };
        Ty::Value {
            domain: result_domain,
            opt,
            facts,
        }
    })
}

fn type_binary(
    ctx: &Context,
    op: BinOp,
    lhs: &Expr,
    rhs: &Expr,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    match op {
        // `+`/`-` require *equal* numeric domains, dimension included
        // (ADR 0026), plus the three torsor rows of ADR 0036 decision 4.
        BinOp::Add | BinOp::Sub => type_add_sub(ctx, op, lhs, rhs),
        BinOp::Mul => type_mul(ctx, lhs, rhs),
        BinOp::Div => type_div(ctx, lhs, rhs, span),
        BinOp::Pow => type_pow(ctx, lhs, rhs, span),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let (opt, known) = match ordered_enum_vs_literal(ctx, lhs, rhs, "a comparison") {
                Some(res) => (res?.1, None),
                None => {
                    let (_, opt, known) = matching_values(
                        ctx,
                        lhs,
                        rhs,
                        ColumnType::is_orderable,
                        "a comparison",
                        ORDERABLE_VALUE,
                        true,
                    )?;
                    (opt, known)
                }
            };
            Ok(folded_bool(op, opt, known))
        }
        // `<<`/`>>` (binary minimum and maximum, ADR 0031 Decision 6) take
        // both operands of *one* orderable domain, dimension included, and
        // return that domain: the earlier of two dates and the smaller of two
        // temperatures both work.  Same operand rule as the comparisons; only
        // the result differs (the domain, not `bool`).
        // An ordered enum against a string literal returns the enum, the
        // literal naming one of its variants.
        BinOp::Min | BinOp::Max => {
            let (domain, opt) = match ordered_enum_vs_literal(ctx, lhs, rhs, "a minimum or maximum")
            {
                Some(res) => res?,
                None => matching_operands(
                    ctx,
                    lhs,
                    rhs,
                    ColumnType::is_orderable,
                    "a minimum or maximum",
                    ORDERABLE_VALUE,
                )?,
            };
            Ok(Ty::Value {
                domain,
                opt,
                facts: Facts::NONE,
            })
        }
        // `<:`/`:>` (keep-left and keep-right) take both operands of one
        // domain and return it.  They demand no property *of* the domain,
        // only that the two agree: the operation discards a value rather than
        // inspecting it, so there is nothing to require.  In particular
        // `real` is admissible here though it is not equatable (ADR 0014),
        // since keeping a value never compares it.  Lifting is uniform
        // (ADR 0039): an absent operand makes the result absent even on the
        // discarded side.
        BinOp::KeepLeft | BinOp::KeepRight => {
            let (domain, opt) = matching_operands(
                ctx,
                lhs,
                rhs,
                |_| true,
                "keep-left or keep-right",
                "a value",
            )?;
            Ok(Ty::Value {
                domain,
                opt,
                facts: Facts::NONE,
            })
        }
        BinOp::Coalesce => type_coalesce(ctx, lhs, rhs),
        BinOp::Recover => type_recover(ctx, lhs, rhs),
        BinOp::Eq | BinOp::Ne => type_equality(ctx, op, lhs, rhs),
        BinOp::And | BinOp::Or => {
            let (_, opt, known) = matching_values(
                ctx,
                lhs,
                rhs,
                |d| *d == ColumnType::Bool,
                "a boolean operator",
                "a boolean",
                false,
            )?;
            Ok(folded_bool(op, opt, known))
        }
        BinOp::In => type_membership(ctx, lhs, rhs),
        BinOp::Pipe => apply_value(ctx, rhs, Some(lhs)),
    }
}

/// A boolean operator's result: folded where both operands fold (ADR 0079
/// decision 3), as a row computes it.  `and` and `or` are strict, so a
/// known side never decides an unknown one, and a surely invalid operand
/// makes the result surely invalid.
fn folded_bool(op: BinOp, opt: Optionality, known: Option<KnownPair>) -> Ty {
    let value = match known {
        Some((Known::Invalid(reason), _) | (_, Known::Invalid(reason))) => {
            let (opt, facts) = carried_invalid(reason);
            return Ty::Value {
                domain: ColumnType::Bool,
                opt,
                facts,
            };
        }
        Some((Known::Bool(a), Known::Bool(b))) if op == BinOp::And => Some(a && b),
        Some((Known::Bool(a), Known::Bool(b))) if op == BinOp::Or => Some(a || b),
        Some((a, b)) => a
            .to_const()
            .zip(b.to_const())
            .and_then(|(a, b)| crate::consts::fold_compare(op, &a, &b)),
        None => None,
    };
    Ty::Value {
        domain: ColumnType::Bool,
        opt,
        facts: value.map_or(Facts::NONE, |b| Facts::of_known(Known::Bool(b))),
    }
}

/// `??` (ADR 0039 decision 2): the coalescing discharge, the one exit from
/// optionality.  The left operand may be optional (accepting one is this
/// operator's purpose); the default must be of the same scalar domain,
/// dimension included, so `r.peak ?? 0.0` on a `temperature[real]?` is the
/// same compile error as any other dimension mismatch.  The result is total
/// exactly when the (chained) default is; a total left operand is legal and
/// simply makes the default unreachable.
fn type_coalesce(ctx: &Context, lhs: &Expr, rhs: &Expr) -> Result<Ty, Vec<TypeError>> {
    let (ld, lo, rd, ro) = discharge_operands(ctx, "`??`", Marker::Missing, lhs, rhs)?;
    if ld != rd {
        return Err(vec![TypeError::new(
            format!(
                "`??` expects a default of the same type, found {} and {}{}",
                domain_name(&ld),
                domain_name(&rd),
                int_real_hint(&ld, &rd)
            ),
            rhs.span,
        )]);
    }
    if !lo.may_be_missing() && !ctx.in_fn_body {
        return Err(dead_discharge("??", "missing", lhs, rhs));
    }
    // `??` leaves a failure failed (ADR 0056 decision 3): the left's `!`
    // stays, and the default's `!` arrives only where the default can.
    let opt = Optionality::new(
        lo.may_be_missing() && ro.may_be_missing(),
        lo.may_fail() || (lo.may_be_missing() && ro.may_fail()),
    );
    Ok(Ty::Value {
        domain: ld,
        opt,
        facts: Facts::NONE,
    })
}

/// `!!` (ADR 0056 decision 3): the failure discharge, typed as `??` is
/// with the two markers exchanged.  The result keeps a `!` only if the
/// default has one, and `!!` leaves an absence absent.
fn type_recover(ctx: &Context, lhs: &Expr, rhs: &Expr) -> Result<Ty, Vec<TypeError>> {
    let (ld, lo, rd, ro) = discharge_operands(ctx, "`!!`", Marker::Invalid, lhs, rhs)?;
    if ld != rd {
        return Err(vec![TypeError::new(
            format!(
                "`!!` expects a default of the same type, found {} and {}{}",
                domain_name(&ld),
                domain_name(&rd),
                int_real_hint(&ld, &rd)
            ),
            rhs.span,
        )]);
    }
    if !lo.may_fail() && !ctx.in_fn_body {
        return Err(dead_discharge("!!", "invalid", lhs, rhs));
    }
    let opt = Optionality::new(
        lo.may_be_missing() || (lo.may_fail() && ro.may_be_missing()),
        lo.may_fail() && ro.may_fail(),
    );
    Ok(Ty::Value {
        domain: ld,
        opt,
        facts: Facts::NONE,
    })
}

/// A discharge whose left side cannot be in the state it removes is an
/// error (ADR 0077 decision 6), except in a function body checked per
/// call, where one call may need the discharge and another not.
fn dead_discharge(op: &str, state: &str, lhs: &Expr, rhs: &Expr) -> Vec<TypeError> {
    vec![TypeError::new(
        format!("`{op}` has nothing to remove: this value cannot be {state}"),
        Span::new(lhs.span.start, rhs.span.end),
    )]
}

/// The operands of a discharge, `??` or `!!`.  The default may be the
/// literal `missing` or `invalid` (ADR 0056 decision 9), which takes the
/// left operand's type; the literal an operator discharges is refused as
/// its own default, since it would discharge nothing.
fn discharge_operands(
    ctx: &Context,
    what: &str,
    discharged: Marker,
    lhs: &Expr,
    rhs: &Expr,
) -> Result<(ColumnType, Optionality, ColumnType, Optionality), Vec<TypeError>> {
    let mut errs = Vec::new();
    let lt = collect_ty(type_expr(ctx, lhs), &mut errs);
    if let ExprKind::Marker(marker, _) = rhs.kind {
        let Some(lt) = lt else {
            return Err(errs);
        };
        let (ld, lo) = discharged_value(&lt, what, lhs)?;
        if marker == discharged {
            return Err(vec![TypeError::new(
                format!("{what} with this default discharges nothing"),
                rhs.span,
            )]);
        }
        return Ok((ld.clone(), lo, ld, marker_opt(marker)));
    }
    let rt = collect_ty(type_expr(ctx, rhs), &mut errs);
    let (Some(lt), Some(rt)) = (lt, rt) else {
        return Err(errs);
    };
    let (ld, lo) = discharged_value(&lt, what, lhs)?;
    let (mut rd, ro) = as_value(&rt, what, rhs.span)?;
    adapt_result_literal(ctx, rhs, &mut rd, &ld)?;
    Ok((ld, lo, rd, ro))
}

/// The markers of a literal `missing` or `invalid` once it has a type.
fn marker_opt(marker: Marker) -> Optionality {
    match marker {
        Marker::Missing => Optionality::Optional,
        Marker::Invalid => Optionality::Failing,
    }
}

/// `+`/`-` (ADR 0014, ADR 0026, ADR 0036).  Matching numeric domains,
/// dimension included, so `meter + second` and `meter + 1.0` are rejected;
/// plus the three torsor rows of ADR 0036 decision 4, gated by
/// `formal/Mensura/Units/Torsor.lean`:
///
/// * `instant - instant : time[real]` (difference),
/// * `instant + time[real] : instant` and `instant - time[real] : instant`
///   (translation; the whole-millisecond exactness of decision 6 is checked
///   at evaluation for data-dependent durations).
///
/// Nothing else: points do not add, a point never scales, and the temporal
/// families never mix (decision 1: `instant - date` is a category error no
/// conversion silently repairs).  `diff(date)` is deferred, so `date`
/// supports no arithmetic at all.  The rejections below are spelled per
/// case, because each has a different fix and the generic "expects a
/// number" would send the author the wrong way.
fn type_add_sub(ctx: &Context, op: BinOp, lhs: &Expr, rhs: &Expr) -> Result<Ty, Vec<TypeError>> {
    // Type the operands with no domain predicate up front: which pairs are
    // admissible is decided by the match below, so a torsor operand is not
    // prematurely rejected as "not a number".
    let mut errs = Vec::new();
    let ld = operand_value(ctx, lhs, |_| true, "arithmetic", "a value", &mut errs);
    let rd = operand_value(ctx, rhs, |_| true, "arithmetic", "a value", &mut errs);
    let (Some((mut ld, lo, lf)), Some((mut rd, ro, rf))) = (ld, rd) else {
        return Err(errs);
    };
    adapt_operand_literal(lhs, &mut ld, rhs, &mut rd);
    // The result's optionality is the join of the operands' (ADR 0039):
    // absence flows through the torsor rows exactly as through the numeric
    // ones.
    let opt = join_opt(lo, ro);
    // A sum of non-negatives is non-negative (ADR 0056 decision 7).
    let facts = Facts {
        nonzero: false,
        nonneg: op == BinOp::Add && lf.nonneg && rf.nonneg,
        one: false,
        value: None,
    };
    let (opt, facts) = match folded(
        ctx,
        op,
        lhs,
        (lo, lf),
        rhs,
        (ro, rf),
        Span::new(lhs.span.start, rhs.span.end),
    ) {
        Some(folded) => folded?,
        None => (opt, facts),
    };
    let lifted = |domain: ColumnType| Ok(Ty::Value { domain, opt, facts });
    let duration = Dimension::base("time")
        .expect("time is a base dimension")
        .applied();
    let reject = |message: String| Err(vec![TypeError::new(message, lhs.span)]);
    match (op, &ld, &rd) {
        // Difference: `instant - instant : time[real]`.
        (BinOp::Sub, ColumnType::Instant, ColumnType::Instant) => lifted(duration),
        // Points do not add (ADR 0036 decision 3).
        (BinOp::Add, ColumnType::Instant, ColumnType::Instant) => reject(
            "two instants do not add: points are not quantities; \
             subtract them for a `time[real]` duration, or translate one by a \
             duration"
                .into(),
        ),
        // Translation: `instant +/- time[real] : instant`.
        (_, ColumnType::Instant, rd) if *rd == duration => lifted(ColumnType::Instant),
        // Translation writes the point on the left; a duration does not
        // left-translate (decision 4 has exactly two operation families).
        (BinOp::Add, rd, ColumnType::Instant) if *rd == duration => reject(
            // ADR 0036.
            "translation writes the point first: `instant + duration`, not \
             `duration + instant`"
                .into(),
        ),
        // The families never mix (decision 1).
        (_, ColumnType::Instant, ColumnType::Date) | (_, ColumnType::Date, ColumnType::Instant) => {
            reject(
                "`instant` and `date` are different temporal families (absolute \
                 versus civil): no conversion relates them without a \
                 zone, so they never share an operator"
                    .into(),
            )
        }
        // A wall clock is not a moment (ADR 0073).
        (_, ColumnType::Instant, ColumnType::DateTime)
        | (_, ColumnType::DateTime, ColumnType::Instant) => reject(
            "`instant` and `datetime` are different temporal families: a \
             `datetime` is a wall-clock reading with no zone; convert it with \
             `calendar.instant_in` and a zone, or the instant with \
             `calendar.datetime_in`"
                .into(),
        ),
        // `diff(date)` is deferred (ADR 0036 decision 4); the day count is
        // a function (ADR 0073).
        (BinOp::Sub, ColumnType::Date, ColumnType::Date) => reject(
            "dates do not subtract; `calendar.days_between a b` counts the \
             days from `a` to `b`"
                .into(),
        ),
        // ADR 0073: no `diff(datetime)`; the program names the clock.
        (BinOp::Sub, ColumnType::DateTime, ColumnType::DateTime) => reject(
            "date-times do not subtract: a wall clock is not uniform across a \
             clock change; convert each with `calendar.instant_in` and a zone \
             (`\"UTC\"` for a clock that never changes), then subtract the \
             instants"
                .into(),
        ),
        (_, ColumnType::Date, _) | (_, _, ColumnType::Date) => reject(
            "`date` supports no arithmetic: move a date with \
             `calendar.add_days` or `calendar.add_months`, and count the days \
             between two with `calendar.days_between`"
                .into(),
        ),
        (_, ColumnType::DateTime, _) | (_, _, ColumnType::DateTime) => reject(
            "`datetime` supports no arithmetic: convert it with \
             `calendar.instant_in` and a zone, move the `instant`, and read \
             it back with `calendar.datetime_in`"
                .into(),
        ),
        // Any other instant pairing: name what the domain does support.
        (_, ColumnType::Instant, other) | (_, other, ColumnType::Instant) => reject(format!(
            // ADR 0036.
            "`instant` subtracts another instant (giving `time[real]`) or \
             translates by a `time[real]` duration; found {}",
            domain_name(other)
        )),
        // The numeric rule (ADR 0026): equal domains, dimension included.
        _ => {
            for (domain, operand) in [(&ld, lhs), (&rd, rhs)] {
                if !domain.is_numeric() {
                    errs.push(TypeError::new(
                        format!(
                            "arithmetic expects a number, found a {}",
                            domain_name(domain)
                        ),
                        operand.span,
                    ));
                }
            }
            if !errs.is_empty() {
                return Err(errs);
            }
            if ld == rd {
                lifted(ld)
            } else {
                reject(format!(
                    "arithmetic expects operands of the same type, found {} and {}{}",
                    domain_name(&ld),
                    domain_name(&rd),
                    int_real_hint(&ld, &rd)
                ))
            }
        }
    }
}

/// `*` (ADR 0026, `11-physical-units.md`): matching `int`s stay `int`; two
/// `real`-backed operands multiply their dimensions (bare `real` is the
/// group identity, and an identity result collapses back to `real`); `int`
/// never mixes with a `real`-backed domain (no coercion, ADR 0014).
fn type_mul(ctx: &Context, lhs: &Expr, rhs: &Expr) -> Result<Ty, Vec<TypeError>> {
    let mut errs = Vec::new();
    let ld = operand_value(
        ctx,
        lhs,
        ColumnType::is_numeric,
        "arithmetic",
        "a number",
        &mut errs,
    );
    let rd = operand_value(
        ctx,
        rhs,
        ColumnType::is_numeric,
        "arithmetic",
        "a number",
        &mut errs,
    );
    let (Some((mut ld, lo, lf)), Some((mut rd, ro, rf))) = (ld, rd) else {
        return Err(errs);
    };
    adapt_operand_literal(lhs, &mut ld, rhs, &mut rd);
    let opt = join_opt(lo, ro);
    // A square, or a product of non-negatives, is non-negative; non-zero
    // does not survive rounding, except in a product of ones, which is
    // exact (ADR 0056 decision 7).
    let facts = Facts {
        nonzero: false,
        nonneg: same_expr(lhs, rhs) || (lf.nonneg && rf.nonneg),
        one: false,
        value: None,
    }
    .or_one(lf.one && rf.one);
    let (opt, facts) = match folded(
        ctx,
        BinOp::Mul,
        lhs,
        (lo, lf),
        rhs,
        (ro, rf),
        Span::new(lhs.span.start, rhs.span.end),
    ) {
        Some(folded) => folded?,
        None => (opt, facts),
    };
    match (ld.dimension(), rd.dimension()) {
        (Some(a), Some(b)) => Ok(Ty::Value {
            domain: (a * b).applied(),
            opt,
            facts,
        }),
        _ if ld == rd => Ok(Ty::Value {
            domain: ld,
            opt,
            facts,
        }),
        _ => {
            // A count times a measurement converts the count (ADR 0074
            // decision 3).
            let hint = match (&ld, &rd) {
                (ColumnType::Int, ColumnType::Quantity(_))
                | (ColumnType::Quantity(_), ColumnType::Int) => {
                    "; convert the `int` with `cast[real]`"
                }
                _ => int_real_hint(&ld, &rd),
            };
            Err(vec![TypeError::new(
                format!(
                    "arithmetic expects operands of the same type, found {} and {}{hint}",
                    domain_name(&ld),
                    domain_name(&rd)
                ),
                lhs.span,
            )])
        }
    }
}

/// `/` (ADR 0014, ADR 0026, ADR 0074 decision 2): true division, with a
/// `real` result.  An `int` operand reads as a bare `real`, keeping its
/// sign facts as `cast[real]` does (`Rounding.intCast_nonneg`,
/// `Rounding.intCast_ne_zero` in `formal/Mensura/Expr/Sign.lean`); the
/// result divides the dimensions, so a same-dimension ratio cancels to bare
/// `real`.
fn type_div(ctx: &Context, lhs: &Expr, rhs: &Expr, span: Span) -> Result<Ty, Vec<TypeError>> {
    let mut errs = Vec::new();
    let ok = |d: &ColumnType| {
        matches!(
            d,
            ColumnType::Int | ColumnType::Real | ColumnType::Quantity(_)
        )
    };
    let ld = operand_value(ctx, lhs, ok, "`/`", "a number", &mut errs);
    let rd = operand_value(ctx, rhs, ok, "`/`", "a number", &mut errs);
    let (Some((ld, lo, lf)), Some((rd, ro, rf))) = (ld, rd) else {
        return Err(errs);
    };
    let as_real = |d: ColumnType| match d {
        ColumnType::Int => ColumnType::Real,
        d => d,
    };
    let (Some(a), Some(b)) = (as_real(ld).dimension(), as_real(rd).dimension()) else {
        unreachable!("`/` operands are real-backed, so both carry a dimension");
    };
    // A divisor not known non-zero makes the quotient `real!`
    // (ADR 0056 decision 6).
    let opt = join_opt(lo, ro).join(Optionality::new(false, !rf.nonzero));
    let facts = Facts {
        nonzero: false,
        nonneg: lf.nonneg && rf.nonneg,
        one: false,
        value: None,
    }
    .or_one(lf.one && rf.one);
    let (opt, facts) = match folded(ctx, BinOp::Div, lhs, (lo, lf), rhs, (ro, rf), span) {
        Some(folded) => folded?,
        None => (opt, facts),
    };
    Ok(Ty::Value {
        domain: (a / b).applied(),
        opt,
        facts,
    })
}

/// `^` (ADR 0026, `11-physical-units.md`): on a dimensionless base the
/// status quo (matching numeric operands, so `real ^ real` and `int ^ int`);
/// on a dimensioned base the exponent must be an integer literal (optionally
/// negated), because the result dimension is computed at compile time.
/// `^ 0` cancels to bare `real`.
fn type_pow(ctx: &Context, lhs: &Expr, rhs: &Expr, span: Span) -> Result<Ty, Vec<TypeError>> {
    let mut errs = Vec::new();
    let ld = operand_value(
        ctx,
        lhs,
        ColumnType::is_numeric,
        "arithmetic",
        "a number",
        &mut errs,
    );
    let Some((ld, lo, lf)) = ld else {
        return Err(errs);
    };
    // A power is non-negative where its base is, and an integer power of
    // one is exactly one (ADR 0056 decision 7).
    let facts = Facts {
        nonzero: false,
        nonneg: lf.nonneg,
        one: false,
        value: None,
    }
    .or_one(lf.one && int_literal(rhs).is_some());
    if let ColumnType::Quantity(dim) = ld {
        let Some(n) = int_literal(rhs) else {
            return Err(vec![TypeError::new(
                "the exponent of a dimensioned value must be an integer literal \
                 (the result dimension is computed at compile time)",
                rhs.span,
            )]);
        };
        let Ok(n) = i32::try_from(n) else {
            return Err(vec![TypeError::new(
                "the exponent of a dimensioned value is out of range",
                rhs.span,
            )]);
        };
        // A negative integer exponent divides: the base must be non-zero
        // (ADR 0056 decision 6).
        let opt = lo.join(Optionality::new(false, n < 0 && !lf.nonzero));
        let exponent = (
            Optionality::Total,
            Facts::of_known(Known::Int(i64::from(n))),
        );
        let (opt, facts) = match folded(ctx, BinOp::Pow, lhs, (lo, lf), rhs, exponent, span) {
            Some(folded) => folded?,
            None => (opt, facts),
        };
        return Ok(Ty::Value {
            domain: dim.pow(n).applied(),
            opt,
            facts,
        });
    }
    let rd = operand_value(
        ctx,
        rhs,
        ColumnType::is_numeric,
        "arithmetic",
        "a number",
        &mut errs,
    );
    let Some((rd, ro, rf)) = rd else {
        return Err(errs);
    };
    if ld == rd {
        // A `real` exponent needs a non-negative base, and a non-zero one
        // unless the exponent is a non-negative literal (decision 6).
        // `int ^ int` keeps its rule: a negative exponent is an error.
        let fails = ld != ColumnType::Int && !(lf.nonneg && (lf.nonzero || nonneg_literal(rhs)));
        let opt = join_opt(lo, ro).join(Optionality::new(false, fails));
        let (opt, facts) = match folded(ctx, BinOp::Pow, lhs, (lo, lf), rhs, (ro, rf), span) {
            Some(folded) => folded?,
            None => (opt, facts),
        };
        Ok(Ty::Value {
            domain: ld,
            opt,
            facts,
        })
    } else {
        Err(vec![TypeError::new(
            format!(
                "arithmetic expects operands of the same type, found {} and {}",
                domain_name(&ld),
                domain_name(&rd)
            ),
            lhs.span,
        )])
    }
}

/// An operation on two closed operands has the facts of the value it
/// folds to, and cannot fail where folding succeeds (ADR 0077 decision 3).
/// Where the operation is undefined on those values, or an operand is
/// already surely invalid, the result is the failed value (ADR 0079
/// decision 5; see [`surely_invalid`]).  `None` where an operand is not a
/// known value or folding does not apply; the operation is then typed by
/// the rules of ADR 0056 decision 7.  The folding is the const
/// evaluator's own, so the value is the one a row computes.
fn folded(
    ctx: &Context,
    op: BinOp,
    lhs: &Expr,
    (lo, lf): (Optionality, Facts),
    rhs: &Expr,
    (ro, rf): (Optionality, Facts),
    span: Span,
) -> Option<Result<(Optionality, Facts), Vec<TypeError>>> {
    let (a, b) = (known_operand(lo, lf)?, known_operand(ro, rf)?);
    let (a, b) = match (a, b) {
        (Known::Invalid(reason), _) | (_, Known::Invalid(reason)) => {
            return Some(Ok(carried_invalid(reason)));
        }
        (a, b) => (a.to_const()?, b.to_const()?),
    };
    match crate::consts::fold_binary(op, lhs, a, rhs, b)? {
        crate::consts::Fold::Value(v) => Some(Ok((
            Optionality::Total,
            Facts::of_known(Known::of_const(&v)?),
        ))),
        crate::consts::Fold::Undefined(reason) => Some(surely_invalid(ctx, reason, span)),
    }
}

/// The known value of an operand: a total value folding knows, or the
/// failed value with its reason.
fn known_operand(opt: Optionality, facts: Facts) -> Option<Known> {
    match facts.value? {
        k @ Known::Invalid(_) => Some(k),
        k if opt == Optionality::Total => Some(k),
        _ => None,
    }
}

/// The markers and facts of a value known to be invalid for `reason`.
fn carried_invalid(reason: &'static str) -> (Optionality, Facts) {
    (
        Optionality::Failing,
        Facts::of_known(Known::Invalid(reason)),
    )
}

/// The reason a value is surely invalid, if folding has decided it is.
fn invalid_reason(ty: &Ty) -> Option<&'static str> {
    match ty {
        Ty::Value {
            facts:
                Facts {
                    value: Some(Known::Invalid(reason)),
                    ..
                },
            ..
        } => Some(reason),
        _ => None,
    }
}

/// Folding has decided that the value at `span` is invalid for `reason`
/// (ADR 0079 decision 5).  Written directly in a view, that is an error
/// there.  Inside a function body checked per call, the failed value is
/// carried to the call, which reports it at its argument; in the branch a
/// folded condition does not take, it is never reached.
fn surely_invalid(
    ctx: &Context,
    reason: &'static str,
    span: Span,
) -> Result<(Optionality, Facts), Vec<TypeError>> {
    if ctx.dead {
        Ok((Optionality::Failing, Facts::NONE))
    } else if ctx.in_fn_body {
        Ok(carried_invalid(reason))
    } else {
        Err(vec![TypeError::new(
            format!("this value is always invalid: {reason}"),
            span,
        )])
    }
}

/// Whether `e` is a numeric literal that is not negative.
fn nonneg_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(n) => *n >= 0,
        ExprKind::Float(x) => *x >= 0.0,
        _ => false,
    }
}

/// The value of an integer-literal expression, seeing through one unary
/// negation (`x ^ -2` parses as `x ^ (-2)`).
fn int_literal(e: &Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Int(n) => Some(*n),
        ExprKind::Unary(UnOp::Neg, inner) => match &inner.kind {
            ExprKind::Int(n) => n.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a domain is `real`-backed: bare `real` or a dimensioned value.
fn real_backed(domain: &ColumnType) -> bool {
    matches!(domain, ColumnType::Real | ColumnType::Quantity(_))
}

/// The span of the integer literal `e` is, seeing through one negation.
fn literal_span(e: &Expr) -> Option<Span> {
    match &e.kind {
        ExprKind::Int(_) => Some(e.span),
        ExprKind::Unary(UnOp::Neg, inner) => match inner.kind {
            ExprKind::Int(_) => Some(inner.span),
            _ => None,
        },
        _ => None,
    }
}

/// An integer-literal operand beside a `real`-backed one reads as the bare
/// `real` literal of its value (ADR 0074 decision 1); the dimension rules
/// then apply to it as to `1.0`.  The evaluator computes such a mixed pair
/// in `real` by itself.
fn adapt_operand_literal(lhs: &Expr, ld: &mut ColumnType, rhs: &Expr, rd: &mut ColumnType) {
    if *ld == ColumnType::Int && literal_span(lhs).is_some() && real_backed(rd) {
        *ld = ColumnType::Real;
    } else if *rd == ColumnType::Int && literal_span(rhs).is_some() && real_backed(ld) {
        *rd = ColumnType::Real;
    }
}

/// An integer literal that is a result (a discharge's default, an `if`
/// branch) reads as `real` beside a `real`-backed value (ADR 0074
/// decision 1).  Nothing at run time tells which it stands for, so the
/// reading is recorded for lowering to rewrite (`crate::adapt`).
fn adapt_result_literal(
    ctx: &Context,
    lit: &Expr,
    domain: &mut ColumnType,
    other: &ColumnType,
) -> Result<(), Vec<TypeError>> {
    let Some(span) = literal_span(lit) else {
        return Ok(());
    };
    if *domain != ColumnType::Int {
        return Ok(());
    }
    let as_real = real_backed(other);
    if ctx.scope.is_some() {
        // A bundled body is never rewritten, so it spells its reals.
        if as_real {
            return Err(vec![TypeError::new(
                "a bundled function writes a `real` result as a real literal",
                span,
            )]);
        }
        return Ok(());
    }
    if !crate::adapt::record(span, as_real) {
        return Err(vec![TypeError::new(
            "this integer literal stands for a `real` at one use of its \
             function and for an `int` at another; write it as a real \
             literal, or give each use its own function",
            span,
        )]);
    }
    if as_real {
        *domain = ColumnType::Real;
    }
    Ok(())
}

/// The conversion hint for an `int` meeting a `real` (ADR 0074
/// decision 3); empty for any other pair.
fn int_real_hint(a: &ColumnType, b: &ColumnType) -> &'static str {
    match (a, b) {
        (ColumnType::Int, ColumnType::Real) | (ColumnType::Real, ColumnType::Int) => {
            "; convert the `int` with `cast[real]`"
        }
        _ => "",
    }
}

/// Type both operands as values whose domain satisfies `ok` and that match
/// each other; return the common domain and the joined optionality
/// (ADR 0039: an optional operand is accepted and its absence propagates,
/// so the result is optional when either operand is).  `label`/`expected`
/// shape the messages.
fn matching_operands(
    ctx: &Context,
    lhs: &Expr,
    rhs: &Expr,
    ok: fn(&ColumnType) -> bool,
    label: &str,
    expected: &str,
) -> Result<(ColumnType, Optionality), Vec<TypeError>> {
    matching_operands_with(ctx, lhs, rhs, ok, label, expected, false)
}

/// [`matching_operands`], reading an integer-literal operand as `real`
/// beside a `real`-backed one when `adapt` (the orderings, ADR 0074
/// decision 1).
fn matching_operands_with(
    ctx: &Context,
    lhs: &Expr,
    rhs: &Expr,
    ok: fn(&ColumnType) -> bool,
    label: &str,
    expected: &str,
    adapt: bool,
) -> Result<(ColumnType, Optionality), Vec<TypeError>> {
    matching_values(ctx, lhs, rhs, ok, label, expected, adapt).map(|(d, o, _)| (d, o))
}

/// The values two operands fold to.
type KnownPair = (Known, Known);

/// [`matching_operands_with`], with the value both operands fold to when
/// they do: each a total known value, or one surely invalid.
fn matching_values(
    ctx: &Context,
    lhs: &Expr,
    rhs: &Expr,
    ok: fn(&ColumnType) -> bool,
    label: &str,
    expected: &str,
    adapt: bool,
) -> Result<(ColumnType, Optionality, Option<KnownPair>), Vec<TypeError>> {
    let mut errs = Vec::new();
    let ld = operand_value(ctx, lhs, ok, label, expected, &mut errs);
    let rd = operand_value(ctx, rhs, ok, label, expected, &mut errs);
    let (Some((mut ld, lo, lf)), Some((mut rd, ro, rf))) = (ld, rd) else {
        return Err(errs);
    };
    if adapt {
        adapt_operand_literal(lhs, &mut ld, rhs, &mut rd);
    }
    if ld == rd {
        let known = known_operand(lo, lf).zip(known_operand(ro, rf));
        Ok((ld, join_opt(lo, ro), known))
    } else {
        // Two enums are both "enum" by domain name; name the declarations
        // so a comparison across two enum types says which two.
        let (ln, rn) = match (&ld, &rd) {
            (ColumnType::Enum { name: a, .. }, ColumnType::Enum { name: b, .. }) => {
                (format!("enum `{a}`"), format!("enum `{b}`"))
            }
            _ => (domain_name(&ld), domain_name(&rd)),
        };
        Err(vec![TypeError::new(
            format!(
                "{label} expects operands of the same type, found {ln} and {rn}{}{}",
                temporal_hint(&ld, &rd),
                int_real_hint(&ld, &rd)
            ),
            lhs.span,
        )])
    }
}

/// How to bring two different temporal domains to one (ADR 0073), for a
/// mismatch diagnostic; empty for any other pair.
fn temporal_hint(a: &ColumnType, b: &ColumnType) -> &'static str {
    use ColumnType::{Date, DateTime, Instant};
    match (a, b) {
        (DateTime, Date) | (Date, DateTime) => {
            "; take the day of a `datetime` with `calendar.date_of`"
        }
        (DateTime, Instant) | (Instant, DateTime) => {
            "; a `datetime` names a moment only with a zone: convert it with \
             `calendar.instant_in`, or the instant with `calendar.datetime_in`"
        }
        (Date, Instant) | (Instant, Date) => {
            "; the date of an instant needs a zone: `calendar.date_in`"
        }
        _ => "",
    }
}

/// The `expected` text of the ordering operators' operand rule.
const ORDERABLE_VALUE: &str =
    "an orderable value (int, real, date, datetime, instant, or an ordered enum)";

/// An operand's domain and markers, with its sign facts (ADR 0056
/// decision 7).
fn operand_value(
    ctx: &Context,
    operand: &Expr,
    ok: fn(&ColumnType) -> bool,
    label: &str,
    expected: &str,
    errs: &mut Vec<TypeError>,
) -> Option<(ColumnType, Optionality, Facts)> {
    match type_expr(ctx, operand) {
        Err(e) => {
            errs.extend(e);
            None
        }
        Ok(ty) => match as_value(&ty, label, operand.span) {
            Err(e) => {
                errs.extend(e);
                None
            }
            Ok((domain, opt)) if ok(&domain) => Some((domain, opt, facts_of(&ty))),
            Ok((domain, _)) => {
                // An unordered enum the rule would admit were it `ordered`
                // gets the hint to declare it so (ADR 0055 decision 3).
                let hint = match &domain {
                    ColumnType::Enum {
                        name,
                        variants,
                        ordered: false,
                    } if ok(&ColumnType::Enum {
                        name: name.clone(),
                        variants: variants.clone(),
                        ordered: true,
                    }) =>
                    {
                        ordered_enum_hint(&domain)
                    }
                    _ => String::new(),
                };
                errs.push(TypeError::new(
                    format!(
                        "{label} expects {expected}, found a {}{hint}",
                        domain_name(&domain)
                    ),
                    operand.span,
                ));
                None
            }
        },
    }
}

/// `value in bag` (section 5.4): the left side a value matching the bag's
/// element domain; the right side a bag of *total* elements, since
/// membership quantifies over the bag's values the way a fold does
/// (ADR 0039 decision 3).  An optional left side lifts, so the result is
/// then an optional boolean.
fn type_membership(ctx: &Context, lhs: &Expr, rhs: &Expr) -> Result<Ty, Vec<TypeError>> {
    let mut errs = Vec::new();
    let lt = collect_ty(type_expr(ctx, lhs), &mut errs);
    let rt = collect_ty(type_expr(ctx, rhs), &mut errs);
    let (Some(lt), Some(rt)) = (lt, rt) else {
        return Err(errs);
    };
    let elem = match rt {
        Ty::Bag {
            domain,
            opt: Optionality::Total,
        } => domain,
        Ty::Bag { opt, .. } if opt.may_fail() => {
            errs.push(TypeError::new(
                // ADR 0056 decision 5.
                "`in` quantifies over the bag's values, so none may be \
                 invalid; discharge the elements with `!!` upstream",
                rhs.span,
            ));
            return Err(errs);
        }
        Ty::Bag { .. } => {
            errs.push(TypeError::new(
                // ADR 0039.
                "`in` quantifies over the bag's values, so it requires a total \
                 bag; discharge the elements with `??` upstream",
                rhs.span,
            ));
            return Err(errs);
        }
        _ => {
            errs.push(TypeError::new("`in` expects a bag on the right", rhs.span));
            return Err(errs);
        }
    };
    match as_value(&lt, "`in`", lhs.span) {
        Ok((domain, opt)) if domain == elem => Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt,
            facts: Facts::NONE,
        }),
        Ok((domain, _)) => Err(vec![TypeError::new(
            format!(
                "`in` expects a {} value to match the bag, found a {}",
                domain_name(&elem),
                domain_name(&domain)
            ),
            lhs.span,
        )]),
        Err(e) => {
            errs.extend(e);
            Err(errs)
        }
    }
}

/// `e is missing` and `e is invalid` (ADR 0039, ADR 0056 decision 4): a
/// total boolean that does not narrow, each asking about one marker.  A
/// failed value is not missing and a missing one is not invalid.
fn type_presence(ctx: &Context, base: &Expr, span: Span) -> Result<Ty, Vec<TypeError>> {
    match type_expr(ctx, base)? {
        Ty::Value { .. } => Ok(total(ColumnType::Bool)),
        _ => Err(vec![TypeError::new(
            "`is missing` / `is invalid` apply to a value",
            span,
        )]),
    }
}

/// A literal marker as written.
fn marker_word(marker: Marker) -> &'static str {
    match marker {
        Marker::Missing => "missing",
        Marker::Invalid => "invalid",
    }
}

fn type_unary(ctx: &Context, op: UnOp, operand: &Expr) -> Result<Ty, Vec<TypeError>> {
    match op {
        UnOp::Neg => {
            let mut errs = Vec::new();
            let d = operand_value(
                ctx,
                operand,
                ColumnType::is_numeric,
                "negation",
                "a number",
                &mut errs,
            );
            match d {
                Some((domain, opt, facts)) if errs.is_empty() => {
                    // A negated constant folds (ADR 0077 decision 3).
                    let (opt, facts) = match known_operand(opt, facts) {
                        // A failure is carried (ADR 0079).
                        Some(Known::Invalid(reason)) => carried_invalid(reason),
                        known => (
                            opt,
                            known
                                .and_then(Known::to_const)
                                .and_then(crate::consts::fold_neg)
                                .and_then(|v| Known::of_const(&v))
                                .map_or(Facts::NONE, Facts::of_known),
                        ),
                    };
                    Ok(Ty::Value { domain, opt, facts })
                }
                _ => Err(errs),
            }
        }
        // `not` lifts like the binary boolean operators (ADR 0039): the
        // negation of an absent boolean is absent.
        UnOp::Not => {
            let mut errs = Vec::new();
            let d = operand_value(
                ctx,
                operand,
                |d| *d == ColumnType::Bool,
                "`not`",
                "a boolean",
                &mut errs,
            );
            match d {
                // A known boolean negates (ADR 0079 decision 3).
                Some((domain, opt, facts)) if errs.is_empty() => {
                    let (opt, facts) = match known_operand(opt, facts) {
                        Some(Known::Invalid(reason)) => carried_invalid(reason),
                        Some(Known::Bool(b)) => (opt, Facts::of_known(Known::Bool(!b))),
                        _ => (opt, Facts::NONE),
                    };
                    Ok(Ty::Value { domain, opt, facts })
                }
                _ => Err(errs),
            }
        }
        // `#` (cardinality, ADR 0031 Decision 9): `#e == fold `+` (|_| 1) e`,
        // so it consumes a bag and yields an `int`.  Unlike the value
        // reductions it does *not* require a total bag: the mapper discards
        // the element, so a missing value still counts its row.  Backed by
        // Stage 1 (`Mensura.foldBag`, the additive-monoid instance).
        //
        // The operand is the fiber only (ADR 0052): projection is `map`,
        // which keeps the number of rows, so `#b.x` would always equal `#b`
        // while reading like SQL's `COUNT(x)`.  Every bag-valued expression
        // today is a projection or an element-wise map of one, so a bag is
        // rejected outright.
        UnOp::Card => match type_expr(ctx, operand)? {
            // A fiber is never empty, so its count is positive.
            Ty::Rows(_) => Ok(with_facts(total(ColumnType::Int), Facts::POSITIVE)),
            Ty::Bag { domain, opt } => Err(vec![TypeError::new(
                cardinality_of_a_bag_message(ctx, operand, &domain, opt),
                operand.span,
            )]),
            other => Err(vec![TypeError::new(
                format!("`#` counts a bag of rows, found {}", describe_ty(&other)),
                operand.span,
            )]),
        },
    }
}

/// The diagnostic for `#` over a bag (ADR 0052).  A plain projection
/// `g.x` (or a nested `g.course.name`) names its bag of rows and column, so
/// the suggested spellings use them; any other bag gets the generic wording.
/// The wording says "bag of rows", never "group", which is not Mensura
/// vocabulary (`docs/language/00-overview.md`).
/// The other counts a column admits follow, from [`value_counts`].
fn cardinality_of_a_bag_message(
    ctx: &Context,
    operand: &Expr,
    domain: &ColumnType,
    opt: Optionality,
) -> String {
    let Some((group, column)) = projection_of(ctx, operand) else {
        return "`#` counts a bag of rows, not a bag of values: mapping \
                keeps every row, so count the bag of rows itself"
            .to_string();
    };
    let head = format!(
        "`#` counts a bag of rows, not a column: projecting \
         `{column}` keeps every row, so write `#{group}`"
    );
    match value_counts(ctx, &group, &column, domain, opt) {
        Some(counts) => format!("{head}; {counts}"),
        None => head,
    }
}

/// The counts of a column's values that differ from its row count `#g`, as
/// a diagnostic clause in the writer's names, ending with the import `bag`
/// needs when it is not in scope; `None` when there is none.
///
/// Over an optional column, the rows where it is present are
/// `bag.count_known` (ADR 0052); over a total one that would equal `#g`, so
/// it is not offered.  Over a `bool` column, the rows where it is true are
/// `bag.count_true`, the reading `bag.count_known` must not be mistaken
/// for; an optional one states what a missing value counts as, since an
/// `if` condition is total (ADR 0039, Decision 3).
fn value_counts(
    ctx: &Context,
    group: &str,
    column: &str,
    domain: &ColumnType,
    opt: Optionality,
) -> Option<String> {
    let optional = opt.may_be_missing();
    let boolean = *domain == ColumnType::Bool;
    let present = format!("`bag.count_known {group}.{column}`");
    let truth = if optional {
        format!("`bag.count_if (|v| v ?? false) {group}.{column}`")
    } else {
        format!("`bag.count_true {group}.{column}`")
    };
    let clause = match (optional, boolean) {
        (false, false) => return None,
        (true, false) => format!("to count the rows where `{column}` is present, write {present}"),
        (false, true) => format!("to count the rows where `{column}` is true, write {truth}"),
        (true, true) => format!(
            "to count the rows where `{column}` is present, write {present}, \
             and where it is true, {truth}"
        ),
    };
    Some(format!("{clause}{}", bag_import_suffix(ctx)))
}

/// The group and column path of a plain projection `g.x` (or a nested
/// `g.course.name`) of a group `g`, for diagnostics that suggest a rewrite
/// in the writer's own names.
fn projection_of(ctx: &Context, e: &Expr) -> Option<(String, String)> {
    let mut path = Vec::new();
    let mut cur = e;
    while let ExprKind::Member(base, field) = &cur.kind {
        path.push(field.name.as_str());
        cur = base;
    }
    let group = group_name(ctx, cur)?;
    if path.is_empty() {
        return None;
    }
    path.reverse();
    Some((group, path.join(".")))
}

/// The name of a group `g` (the `b` of a bag lambda), when `e` is one.
fn group_name(ctx: &Context, e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Name(name) if matches!(type_expr(ctx, e), Ok(Ty::Rows(_))) => Some(name.clone()),
        _ => None,
    }
}

/// " after `import bag`" when the `bag` module is not in scope, so a
/// suggested `bag.*` spelling compiles once followed.
fn bag_import_suffix(ctx: &Context) -> &'static str {
    match ctx.ambient.get("bag") {
        // The bundled module, not some other record a program named `bag`.
        Some(Ty::Record(members)) if members.contains_key("count_known") => "",
        _ => " after `import bag`",
    }
}

/// The same for the bundled `stats` module.
fn stats_import_suffix(ctx: &Context) -> &'static str {
    match ctx.ambient.get("stats") {
        Some(Ty::Record(members)) if members.contains_key("var_samp") => "",
        _ => " after `import stats`",
    }
}

/// `==` / `!=` (equatable, ADR 0014): both sides values of the same
/// equatable domain (so `real` is rejected), with the enum-vs-string-literal
/// exception of section 5.7.  Optional operands lift (ADR 0039): the
/// comparison is then an optional boolean, absent when either side is,
/// never a three-valued "missing equals missing".
fn type_equality(ctx: &Context, op: BinOp, lhs: &Expr, rhs: &Expr) -> Result<Ty, Vec<TypeError>> {
    let mut errs = Vec::new();
    let lt = collect_ty(type_expr(ctx, lhs), &mut errs);
    let rt = collect_ty(type_expr(ctx, rhs), &mut errs);
    let (Some(lt), Some(rt)) = (lt, rt) else {
        return Err(errs);
    };

    if let Some(res) = enum_vs_literal(&lt, rhs) {
        return res;
    }
    if let Some(res) = enum_vs_literal(&rt, lhs) {
        return res;
    }

    let ld = equatable_value(&lt, lhs.span, &mut errs);
    let rd = equatable_value(&rt, rhs.span, &mut errs);
    let (Some((ld, lo)), Some((rd, ro))) = (ld, rd) else {
        return Err(errs);
    };
    if ld == rd {
        let known = known_operand(lo, facts_of(&lt)).zip(known_operand(ro, facts_of(&rt)));
        Ok(folded_bool(op, join_opt(lo, ro), known))
    } else {
        Err(vec![TypeError::new(
            format!(
                "`==`/`!=` expects matching types, found a {} and a {}{}",
                domain_name(&ld),
                domain_name(&rd),
                temporal_hint(&ld, &rd)
            ),
            lhs.span,
        )])
    }
}

fn equatable_value(
    ty: &Ty,
    span: Span,
    errs: &mut Vec<TypeError>,
) -> Option<(ColumnType, Optionality)> {
    match as_value(ty, "`==`/`!=`", span) {
        Err(e) => {
            errs.extend(e);
            None
        }
        Ok((domain, opt)) if domain.is_equatable() => Some((domain, opt)),
        Ok((domain, _)) => {
            errs.push(TypeError::new(
                // Only the `real`-backed domains are not equatable.
                format!(
                    "`==`/`!=` is not defined on {}: rounding makes exact equality \
                     unreliable; compare within a tolerance with `math.close_abs tol a b` \
                     (`|a - b| <= tol`) or `math.close_rel r a b` (within the fraction \
                     `r` of the larger magnitude), after `import math`",
                    domain_name(&domain)
                ),
                span,
            ));
            None
        }
    }
}

fn collect_ty(result: Result<Ty, Vec<TypeError>>, errs: &mut Vec<TypeError>) -> Option<Ty> {
    match result {
        Ok(ty) => Some(ty),
        Err(e) => {
            errs.extend(e);
            None
        }
    }
}

/// The section 5.7 exception: an enum value compared to a string literal,
/// validating the literal against the variant set. `None` if `value` is not an
/// enum or `other` is not a string literal.  An optional enum lifts like any
/// other operand (ADR 0039): the comparison is then an optional boolean.
fn enum_vs_literal(value: &Ty, other: &Expr) -> Option<Result<Ty, Vec<TypeError>>> {
    Some(
        enum_literal_operand(value, other)?.map(|(_, opt)| Ty::Value {
            domain: ColumnType::Bool,
            opt,
            facts: Facts::NONE,
        }),
    )
}

/// The enum side of an enum-versus-string-literal operand pair, with the
/// literal validated against the variant set: the enum domain and its
/// optionality.  `None` if `value` is not an enum or `other` is not a string
/// literal.  Shared by `==`/`!=` and, for an ordered enum, the ordering
/// operators (ADR 0055 decision 2).
fn enum_literal_operand(
    value: &Ty,
    other: &Expr,
) -> Option<Result<(ColumnType, Optionality), Vec<TypeError>>> {
    let Ty::Value {
        domain: domain @ ColumnType::Enum { name, variants, .. },
        opt,
        ..
    } = value
    else {
        return None;
    };
    let ExprKind::Str(lit) = &other.kind else {
        return None;
    };
    if variants.iter().any(|v| v == lit) {
        Some(Ok((domain.clone(), *opt)))
    } else {
        Some(Err(vec![TypeError::new(
            format!("`{lit}` is not a variant of `{name}`"),
            other.span,
        )]))
    }
}

/// The ordering operators (`< <= > >=`, `<<`, `>>`) with one side a string
/// literal: if the other side is an enum, the literal is checked against its
/// variants and the enum must be `ordered` (ADR 0055 decisions 2 and 3).
/// `None` when neither side is a string literal facing an enum, so the
/// ordinary matching-operand rule applies.
fn ordered_enum_vs_literal(
    ctx: &Context,
    lhs: &Expr,
    rhs: &Expr,
    label: &str,
) -> Option<Result<(ColumnType, Optionality), Vec<TypeError>>> {
    let (value, lit) = match (&lhs.kind, &rhs.kind) {
        (ExprKind::Str(_), ExprKind::Str(_)) => return None,
        (_, ExprKind::Str(_)) => (lhs, rhs),
        (ExprKind::Str(_), _) => (rhs, lhs),
        _ => return None,
    };
    let ty = match type_expr(ctx, value) {
        Ok(ty) => ty,
        Err(e) => return Some(Err(e)),
    };
    let res = enum_literal_operand(&ty, lit)?;
    Some(res.and_then(|(domain, opt)| {
        if domain.is_orderable() {
            Ok((domain, opt))
        } else {
            Err(vec![TypeError::new(
                format!(
                    "{label} expects an orderable value, found an unordered enum{}",
                    ordered_enum_hint(&domain)
                ),
                value.span,
            )])
        }
    }))
}

/// The hint on an ordering diagnostic whose operand is an unordered enum:
/// an enum is orderable only when its declaration says so (ADR 0055
/// decision 3).  Empty for any other domain.
fn ordered_enum_hint(domain: &ColumnType) -> String {
    match domain {
        ColumnType::Enum {
            name,
            ordered: false,
            ..
        } => format!(
            "; to order `{name}` by its variants' declaration order, declare it \
             `enum {name} ordered {{ ... }}`"
        ),
        _ => String::new(),
    }
}

/// [`as_value`] of the operand `e`, whose error says how to finish an
/// under-applied statistic.
fn discharged_value(
    ty: &Ty,
    what: &str,
    e: &Expr,
) -> Result<(ColumnType, Optionality), Vec<TypeError>> {
    as_value(ty, what, e.span).map_err(|mut errs| {
        if matches!(ty, Ty::Fn(_) | Ty::Builtin(_)) {
            for err in &mut errs {
                err.message.push_str(&under_applied_hint(e));
            }
        }
        errs
    })
}

/// The domain and optionality of `ty` as a single value, else a located
/// error (the scalar rule, section 5.3, under ADR 0039's lifting: the
/// cardinality axis is still hard, but an optional value is accepted and
/// its absence propagates through the operator).
fn as_value(ty: &Ty, what: &str, span: Span) -> Result<(ColumnType, Optionality), Vec<TypeError>> {
    match ty {
        Ty::Value { domain, opt, .. } => Ok((domain.clone(), *opt)),
        Ty::Bag { .. } => Err(vec![TypeError::new(
            format!("{what} expects a single value, found a bag"),
            span,
        )]),
        // Bare `b` was a type error before ADR 0031 (a record is not a value)
        // and remains one (a bag of rows is not a value), so no existing
        // program reads differently; only the noun changes.  The hint names
        // the projection, since that is what the writer almost always wanted.
        Ty::Rows(_) => Err(vec![TypeError::new(
            format!("{what} expects a value, found a bag of rows (project a column, `b.name`)"),
            span,
        )]),
        Ty::Record(_) => Err(vec![TypeError::new(
            format!("{what} expects a value, found a row"),
            span,
        )]),
        // A descending marker orders a key; it is not itself a value one can
        // compute with or store (ADR 0031, Decision 7).
        Ty::Desc(_) => Err(vec![TypeError::new(
            format!(
                "{what} expects a value, found a descending marker; `desc` \
                 belongs in a scan's order key, not in a value position"
            ),
            span,
        )]),
        // ADR 0078: a sequence is an order key, not a value tuple.
        Ty::Lex(_) => Err(vec![TypeError::new(
            format!(
                "{what} expects a value, found a tuple; a tuple is not a \
                 single value, and `(a, b)` is only an order key, as in \
                 `|r| (r.a, r.b)` or `last (a, b)`"
            ),
            span,
        )]),
        Ty::Fn(_) | Ty::Builtin(_) => Err(vec![TypeError::new(
            format!("{what} expects a value, found a function (apply it)"),
            span,
        )]),
    }
}

/// `if c then a else b` (section 5, ADR 0015): `c` is a total boolean and the
/// two branches unify to one value type, which is the result.
fn type_if(
    ctx: &Context,
    cond: &Expr,
    then: &Expr,
    els: &Expr,
    span: Span,
) -> Result<Ty, Vec<TypeError>> {
    let (mut errs, decided) = require_bool(ctx, cond, "an `if` condition");
    // Each branch types under the facts its guard establishes (ADR 0059).
    // Where the condition folds, the branch not taken is still checked,
    // but nothing folded there is ever reached (ADR 0079 decision 4).
    let then_narrowed = ctx.narrowed(cond, true);
    let els_narrowed = ctx.narrowed(cond, false);
    let then_ctx = branch_ctx(ctx, &then_narrowed, decided == Some(false));
    let els_ctx = branch_ctx(ctx, &els_narrowed, decided == Some(true));
    let (then_ctx, els_ctx) = (then_ctx.as_ref(), els_ctx.as_ref());
    // A literal `missing` or `invalid` branch takes the other branch's
    // type (ADR 0056 decision 9).
    let literal = match (&then.kind, &els.kind) {
        (ExprKind::Marker(..), ExprKind::Marker(..)) => None,
        (ExprKind::Marker(m, reason), _) => Some((*m, reason, els, els_ctx, then, true)),
        (_, ExprKind::Marker(m, reason)) => Some((*m, reason, then, then_ctx, els, false)),
        _ => None,
    };
    if let Some((marker, reason, typed, typed_ctx, lit, lit_is_then)) = literal {
        let ty = collect_ty(type_expr(typed_ctx, typed), &mut errs);
        let Some(ty) = ty.filter(|_| errs.is_empty()) else {
            return Err(errs);
        };
        return match ty {
            // The literal's branch is taken: the value is that literal.
            Ty::Value { domain, .. } if decided == Some(lit_is_then) => {
                let (opt, facts) = match (marker, reason) {
                    (Marker::Invalid, Some(reason)) => {
                        surely_invalid(ctx, intern_reason(reason), cond.span)?
                    }
                    _ => (marker_opt(marker), Facts::NONE),
                };
                Ok(Ty::Value { domain, opt, facts })
            }
            // The other branch is taken: the value is that branch's.
            ty @ Ty::Value { .. } if decided.is_some() => Ok(ty),
            Ty::Value { domain, opt, .. } => Ok(Ty::Value {
                domain,
                opt: opt.join(marker_opt(marker)),
                facts: Facts::NONE,
            }),
            other => Err(vec![TypeError::new(
                format!(
                    "`{}` stands for a single value, but the other branch is {}",
                    marker_word(marker),
                    describe_ty(&other)
                ),
                lit.span,
            )]),
        };
    }
    let then_ty = collect_ty(type_expr(then_ctx, then), &mut errs);
    let els_ty = collect_ty(type_expr(els_ctx, els), &mut errs);
    let (Some(mut then_ty), Some(mut els_ty)) = (then_ty, els_ty) else {
        return Err(errs);
    };
    if !errs.is_empty() {
        return Err(errs);
    }
    // An integer-literal branch beside a `real`-backed one reads as `real`
    // (ADR 0074 decision 1).
    if let (Ty::Value { domain: dt, .. }, Ty::Value { domain: de, .. }) =
        (&mut then_ty, &mut els_ty)
    {
        let other = de.clone();
        adapt_result_literal(ctx, then, dt, &other)?;
        let other = dt.clone();
        adapt_result_literal(ctx, els, de, &other)?;
    }
    let merged = unify_branches(&then_ty, &els_ty, span)?;
    match decided {
        // The `if` has the type of the branch it takes (ADR 0079
        // decision 4): its markers, and its value where that folds.
        Some(truth) => Ok(taken_branch(if truth { then_ty } else { els_ty })),
        None => Ok(merged),
    }
}

/// The context of one branch of an `if`: narrowed by its guard where that
/// establishes something, and marked dead where a folded condition does
/// not take it.
fn branch_ctx<'a>(
    ctx: &'a Context,
    narrowed: &'a Option<Context>,
    dead: bool,
) -> std::borrow::Cow<'a, Context> {
    use std::borrow::Cow;
    let base = narrowed.as_ref().unwrap_or(ctx);
    if dead {
        let mut owned = base.clone();
        owned.dead = true;
        Cow::Owned(owned)
    } else {
        Cow::Borrowed(base)
    }
}

/// The type of the branch a folded condition takes, its known value read
/// at the merged domain: an integer literal beside a `real` branch has
/// been read as `real` (ADR 0074), and so is its value.
fn taken_branch(ty: Ty) -> Ty {
    match ty {
        Ty::Value {
            domain,
            opt,
            mut facts,
        } => {
            if let (Some(Known::Int(n)), true) = (facts.value, domain != ColumnType::Int) {
                facts.value = (domain == ColumnType::Real).then_some(Known::Real {
                    magnitude: n as f64,
                    dim: Dimension::DIMENSIONLESS,
                });
            }
            Ty::Value { domain, opt, facts }
        }
        other => other,
    }
}

/// Unify the two branch types of a conditional. Two values of the same domain
/// merge (the result is optional if either branch is); otherwise the branches
/// must be identical. A mismatch is a located error.
fn unify_branches(then_ty: &Ty, els_ty: &Ty, span: Span) -> Result<Ty, Vec<TypeError>> {
    match (then_ty, els_ty) {
        (
            Ty::Value {
                domain: da,
                opt: oa,
                ..
            },
            Ty::Value {
                domain: db,
                opt: ob,
                ..
            },
        ) if da == db => Ok(Ty::Value {
            domain: da.clone(),
            opt: join_opt(*oa, *ob),
            facts: facts_of(then_ty).meet(facts_of(els_ty)),
        }),
        _ if then_ty == els_ty => Ok(then_ty.clone()),
        _ => Err(vec![TypeError::new(
            format!(
                "the `if` branches must have the same type, found {} and {}",
                describe_ty(then_ty),
                describe_ty(els_ty)
            ),
            span,
        )]),
    }
}

/// The optional axis of a merge: optional if either input is.
fn join_opt(a: Optionality, b: Optionality) -> Optionality {
    a.join(b)
}

/// A short human description of a `Ty` for diagnostics.
fn describe_ty(ty: &Ty) -> String {
    match ty {
        Ty::Value { domain, .. } => format!("a {}", domain_name(domain)),
        Ty::Bag { domain, .. } => format!("a bag of {}", domain_name(domain)),
        Ty::Rows(_) => "a bag of rows".to_string(),
        Ty::Record(_) => "a record".to_string(),
        Ty::Desc(inner) => format!("a descending {}", ty_name(inner)),
        Ty::Lex(_) => "an order key `( ... )`".to_string(),
        Ty::Fn(_) | Ty::Builtin(_) => "a function".to_string(),
    }
}

/// Require `operand` to be a *total* boolean: the branching boundary of
/// ADR 0039 decision 3.  Absence may flow through values, never past a
/// decision unconsulted, so an optional boolean is rejected with the
/// policy the author must state.  Also the value the operand folds to,
/// if it does (ADR 0079 decision 3).
fn require_bool(ctx: &Context, operand: &Expr, what: &str) -> (Vec<TypeError>, Option<bool>) {
    let errs = match type_expr(ctx, operand) {
        Err(errs) => errs,
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Total,
            facts,
        }) => {
            let decided = match facts.value {
                Some(Known::Bool(b)) => Some(b),
                _ => None,
            };
            return (Vec::new(), decided);
        }
        // ADR 0056 decision 5: a failure never passes a decision.
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt,
            ..
        }) if opt.may_fail() => vec![TypeError::new(
            format!(
                "{what} may be invalid; state what a failure decides with \
                 `!! true` or `!! false`"
            ),
            operand.span,
        )],
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            ..
        }) => vec![TypeError::new(
            format!(
                // ADR 0039.
                "{what} may be missing; state the absent-row policy with \
                 `?? true` or `?? false`"
            ),
            operand.span,
        )],
        Ok(_) => vec![TypeError::new(
            format!("{what} expects a boolean"),
            operand.span,
        )],
    };
    (errs, None)
}

pub(crate) fn domain_name(domain: &ColumnType) -> String {
    match domain {
        ColumnType::Text => "text".into(),
        ColumnType::Int => "int".into(),
        ColumnType::Real => "real".into(),
        ColumnType::Quantity(dim) => dim.type_name(),
        ColumnType::Bool => "bool".into(),
        ColumnType::Date => "date".into(),
        ColumnType::Instant => "instant".into(),
        ColumnType::DateTime => "datetime".into(),
        ColumnType::Enum { .. } => "enum".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column as StorageColumn, ColumnRole, Schema};
    use mensura_syntax::StoreKind;

    fn scol(name: &str, ty: ColumnType, role: ColumnRole, optional: bool) -> StorageColumn {
        StorageColumn {
            name: name.to_string(),
            ty,
            role,
            optional,
            span: Span::new(0, 0),
        }
    }

    fn sample_table() -> TableType {
        let schema = Schema {
            store: "readings".to_string(),
            kind: StoreKind::Store,
            unit: "Machine".to_string(),
            columns: vec![
                scol("machine", ColumnType::Text, ColumnRole::Key, false),
                scol("size", ColumnType::Int, ColumnRole::Attr, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
                scol("peak", ColumnType::Real, ColumnRole::Attr, true),
                scol("note", ColumnType::Text, ColumnRole::Attr, true),
                scol("at", ColumnType::Date, ColumnRole::Attr, false),
                scol(
                    "status",
                    ColumnType::Enum {
                        name: "Status".to_string(),
                        variants: vec!["active".to_string(), "closed".to_string()],
                        ordered: false,
                    },
                    ColumnRole::Attr,
                    false,
                ),
                scol(
                    "severity",
                    ColumnType::Enum {
                        name: "Severity".to_string(),
                        variants: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
                        ordered: true,
                    },
                    ColumnRole::Attr,
                    false,
                ),
                scol(
                    "level",
                    ColumnType::Enum {
                        name: "Level".to_string(),
                        variants: vec!["low".to_string(), "high".to_string()],
                        ordered: true,
                    },
                    ColumnRole::Attr,
                    false,
                ),
                scol("flag", ColumnType::Bool, ColumnRole::Attr, false),
                scol(
                    "kelvin_reading",
                    ColumnType::Quantity(Dimension::base("temperature").unwrap()),
                    ColumnRole::Attr,
                    false,
                ),
                scol("started", ColumnType::Instant, ColumnRole::Attr, false),
                scol("ended", ColumnType::Instant, ColumnRole::Attr, false),
                scol("confirmed", ColumnType::Instant, ColumnRole::Attr, true),
                scol("logged", ColumnType::DateTime, ColumnRole::Attr, false),
                scol("cleared", ColumnType::DateTime, ColumnRole::Attr, true),
            ],
            cardinality: crate::table::Cardinality::Singletons,
            foreign_keys: Vec::new(),
            lateness: Vec::new(),
            span: Span::new(0, 0),
        };
        TableType::from_store(&schema)
    }

    fn ty_of(ctx: &Context, src: &str) -> Result<Ty, Vec<TypeError>> {
        let toks = mensura_syntax::tokenize(src).expect("lex");
        let expr = mensura_syntax::parse_expr(&toks).expect("parse");
        type_expr(ctx, &expr)
    }

    fn row_ctx() -> Context {
        Context::row(&test_ambient(), "k", "r", &sample_table())
    }

    fn bag_ctx() -> Context {
        Context::bag(&test_ambient(), "k", "b", &sample_table())
    }

    /// The ambient a program gets from `import bag` (ADR 0031, Decision 8).
    /// These tests type bare expressions, so there is no `import` item to
    /// resolve; injecting the module's env is the equivalent, and keeps the
    /// fixtures reading as a user would write them.
    fn test_ambient() -> Ambient {
        let mut ambient = intrinsics();
        for name in ["bag", "series", "stats", "math", "calendar", "unicode"] {
            let env = crate::modules::bundled(name)
                .expect("bundled")
                .as_ref()
                .expect("resolves cleanly");
            ambient.insert(name.to_string(), env.record());
        }
        // The declaration of `r.status`'s enum, as the resolver records it.
        ambient.insert(
            enum_entry("Status"),
            Ty::Value {
                domain: ColumnType::Enum {
                    name: "Status".to_string(),
                    variants: vec!["active".to_string(), "closed".to_string()],
                    ordered: false,
                },
                opt: Optionality::Total,
                facts: Facts::NONE,
            },
        );
        ambient
    }

    #[test]
    fn operators_lift_over_optional_operands() {
        // ADR 0039 decision 1: any optional operand makes the result
        // optional; the domain and dimension rules are unchanged, applied
        // under the `?`.
        let ctx = row_ctx();
        let opt = |domain: ColumnType| Ty::Value {
            domain,
            opt: Optionality::Optional,
            facts: Facts::NONE,
        };
        // Comparisons and equality yield an optional boolean.
        assert_eq!(ty_of(&ctx, "r.peak > 1.0"), Ok(opt(ColumnType::Bool)));
        assert_eq!(ty_of(&ctx, "r.note == \"x\""), Ok(opt(ColumnType::Bool)));
        // The torsor rows lift: an optional instant's difference is an
        // optional duration, and translating by it stays optional.
        let duration = Dimension::base("time").unwrap().applied();
        assert_eq!(
            ty_of(&ctx, "r.ended - r.confirmed"),
            Ok(opt(duration.clone()))
        );
        assert_eq!(
            ty_of(&ctx, "r.started + (r.ended - r.confirmed)"),
            Ok(opt(ColumnType::Instant))
        );
        // `not` and `and` lift through an optional boolean.
        assert_eq!(ty_of(&ctx, "not (r.peak > 1.0)"), Ok(opt(ColumnType::Bool)));
        assert_eq!(
            ty_of(&ctx, "r.flag and (r.peak > 1.0)"),
            Ok(opt(ColumnType::Bool))
        );
        // Dimension arithmetic under the `?`: optional real times a kelvin
        // quantity is an optional quantity.
        assert_eq!(
            ty_of(&ctx, "r.peak * r.kelvin_reading"),
            Ok(opt(ColumnType::Quantity(
                Dimension::base("temperature").unwrap()
            )))
        );
        // The bool representations are one (the Ty::Bool collapse): a bool
        // column compares against a literal.
        assert_eq!(ty_of(&ctx, "r.flag == true"), Ok(total(ColumnType::Bool)));
    }

    #[test]
    fn decision_boundaries_demand_total() {
        // ADR 0039 decision 3: absence flows through values, never past a
        // decision unconsulted.
        let ctx = row_ctx();
        // An optional condition names the policy in its rejection.
        let errs = ty_of(&ctx, "if r.peak > 1.0 then 1 else 0").expect_err("optional cond");
        assert!(errs[0].message.contains("?? true"), "{}", errs[0].message);
        // Discharged, it types; the branches still unify.
        assert_eq!(
            ty_of(&ctx, "if (r.peak > 1.0) ?? false then 1 else 0"),
            Ok(total(ColumnType::Int))
        );
        // A presence test applies to a lifted result and stays total.
        assert_eq!(
            ty_of(&ctx, "(r.peak + 1.0) is missing"),
            Ok(total(ColumnType::Bool))
        );
    }

    #[test]
    fn coalesce_discharges_optionality() {
        // ADR 0039 decision 2: `??` is the exit from optionality.  A total
        // default makes the result total; an optional default keeps the
        // chain optional.
        let ctx = row_ctx();
        assert_eq!(ty_of(&ctx, "r.peak ?? 0.0"), Ok(total(ColumnType::Real)));
        assert_eq!(
            ty_of(&ctx, "r.peak ?? r.temperature"),
            Ok(total(ColumnType::Real))
        );
        assert_eq!(
            ty_of(&ctx, "r.peak ?? r.peak"),
            Ok(Ty::Value {
                domain: ColumnType::Real,
                opt: Optionality::Optional,
                facts: Facts::NONE,
            })
        );
        assert_eq!(
            ty_of(&ctx, "r.peak ?? r.peak ?? 0.0"),
            Ok(total(ColumnType::Real))
        );
        assert_eq!(
            ty_of(&ctx, "r.note ?? \"unnamed\""),
            Ok(total(ColumnType::Text))
        );
        // A parenthesized comparison discharges to a total boolean.
        assert_eq!(
            ty_of(&ctx, "(r.peak > 1.0) ?? true"),
            Ok(total(ColumnType::Bool))
        );
    }

    #[test]
    fn coalesce_demands_a_matching_default() {
        let ctx = row_ctx();
        let msg = |src: &str| ty_of(&ctx, src).expect_err(src)[0].message.clone();
        // The default's domain must match, dimension included (the `0.0`
        // and the `0` here are a bare real against a temperature).  An
        // `int` default that is not a literal is not read as `real`.
        assert!(msg("r.peak ?? r.size").contains("convert the `int` with `cast[real]`"));
        assert!(msg("r.kelvin_reading ?? 0.0").contains("same type"));
        assert!(msg("r.kelvin_reading ?? 0").contains("same type"));
        // A bag is not a value; the cardinality axis is untouched.
        let bag = bag_ctx();
        let e = ty_of(&bag, "b.peak ?? 0.0").expect_err("bag operand");
        assert!(e[0].message.contains("value"), "{}", e[0].message);
    }

    #[test]
    fn torsor_rows_type_instant_arithmetic() {
        // ADR 0036 decision 4, gated by `formal/Mensura/Units/Torsor.lean`:
        // difference is a `time[real]` duration, translation returns the
        // point, and nothing else types.
        let ctx = row_ctx();
        let duration = total(Dimension::base("time").unwrap().applied());
        assert_eq!(ty_of(&ctx, "r.ended - r.started"), Ok(duration));
        assert_eq!(
            ty_of(&ctx, "r.started + (r.ended - r.started)"),
            Ok(total(ColumnType::Instant))
        );
        assert_eq!(
            ty_of(&ctx, "r.ended - (r.ended - r.started)"),
            Ok(total(ColumnType::Instant))
        );
    }

    #[test]
    fn torsor_rejections_name_their_rule() {
        let ctx = row_ctx();
        let msg = |src: &str| ty_of(&ctx, src).expect_err(src)[0].message.clone();
        // Points do not add (decision 3).
        assert!(msg("r.started + r.ended").contains("points are not quantities"));
        // The families never mix (decision 1); `r.at` is a `date`.
        assert!(msg("r.started - r.at").contains("different temporal families"));
        // `diff(date)` is deferred (decision 4); the day count is a
        // function (ADR 0073), and a wall clock has no difference.
        for (src, needle) in [
            ("r.at - r.at", "calendar.days_between"),
            ("r.at + 1", "calendar.add_days"),
            ("r.logged - r.logged", "calendar.instant_in"),
            ("r.logged + 60.0 * second", "calendar.datetime_in"),
            ("r.logged - r.started", "calendar.instant_in"),
        ] {
            assert!(msg(src).contains(needle), "{src}: {}", msg(src));
        }
        // Translation is by a `time[real]` only, and writes the point first.
        assert!(msg("r.started + r.kelvin_reading").contains("time[real]"));
        assert!(msg("r.started + 1.0").contains("time[real]"));
        assert!(msg("(r.ended - r.started) + r.started").contains("point first"));
    }

    #[test]
    fn literals_split_int_and_real() {
        let ctx = row_ctx();
        assert_eq!(ty_of(&ctx, "42"), Ok(total(ColumnType::Int)));
        assert_eq!(ty_of(&ctx, "3.5"), Ok(total(ColumnType::Real)));
        assert_eq!(ty_of(&ctx, "\"hi\""), Ok(total(ColumnType::Text)));
        assert_eq!(ty_of(&ctx, "true"), Ok(total(ColumnType::Bool)));
    }

    #[test]
    fn member_reads_columns_with_totality() {
        let ctx = row_ctx();
        assert_eq!(ty_of(&ctx, "r.temperature"), Ok(total(ColumnType::Real)));
        assert_eq!(
            ty_of(&ctx, "r.note"),
            Ok(Ty::Value {
                domain: ColumnType::Text,
                opt: Optionality::Optional,
                facts: Facts::NONE,
            })
        );
        assert!(ty_of(&ctx, "r.missing").is_err());
        // Key-first split (ADR 0015): the key column lives on `k`, not `r`.
        assert_eq!(ty_of(&ctx, "k.machine"), Ok(total(ColumnType::Text)));
        let errs = ty_of(&ctx, "r.machine").expect_err("key column is not on r");
        assert!(errs[0].message.contains("unknown column"));
    }

    #[test]
    fn arithmetic_requires_matching_numeric() {
        let ctx = row_ctx();
        assert_eq!(ty_of(&ctx, "r.size + 1"), Ok(total(ColumnType::Int)));
        assert_eq!(ty_of(&ctx, "2 ^ 3"), Ok(total(ColumnType::Int)));
        assert_eq!(ty_of(&ctx, "-r.size"), Ok(total(ColumnType::Int)));
        assert_eq!(
            ty_of(&ctx, "r.temperature + 1.0"),
            Ok(total(ColumnType::Real))
        );
        // int mixed with real is a type error (no coercion).
        let errs = ty_of(&ctx, "r.size + 1.0").expect_err("mixed");
        assert!(errs[0].message.contains("same type"));
        // arithmetic on a non-number.
        assert!(ty_of(&ctx, "k.machine + 1").is_err());
        // An optional operand lifts (ADR 0039): the sum is optional, absent
        // when `peak` is.
        assert_eq!(
            ty_of(&ctx, "r.peak + 1.0"),
            Ok(Ty::Value {
                domain: ColumnType::Real,
                opt: Optionality::Optional,
                facts: Facts::NONE,
            })
        );
    }

    #[test]
    fn only_a_literal_or_a_division_reads_an_int_as_real() {
        // ADR 0074: an `int` that is not a literal, beside a `real`, stays
        // an error that names the conversion; an adapted literal is a bare
        // `real`, so the dimension and equality rules still apply; the
        // exponent of `^` does not adapt; the identity cast cannot fail.
        let ctx = row_ctx();
        let convert = "convert the `int` with `cast[real]`";
        for (src, needle) in [
            ("r.size + r.temperature", convert),
            ("r.temperature - r.size", convert),
            ("r.size * r.temperature", convert),
            ("r.size * r.kelvin_reading", convert),
            ("r.temperature < r.size", convert),
            ("r.peak ?? r.size", convert),
            ("r.kelvin_reading + 1", "same type"),
            ("r.kelvin_reading > 1", "same type"),
            ("r.kelvin_reading ?? 0", "same type"),
            (
                "if r.flag then 1 else r.kelvin_reading",
                "branches must have the same type",
            ),
            ("r.temperature == 3", "`==`/`!=`"),
            ("r.temperature ^ 2", "same type"),
            ("cast[int!, exact] r.size", "the value is already an `int`"),
            ("cast[int!, floor] r.size", "write `cast[int, floor]`"),
            ("cast[int, nearest] r.size", "unknown mode `nearest`"),
            ("cast[real, floor] r.temperature", "takes no mode"),
            ("cast[real!] r.temperature", "write `cast[real]`"),
            ("cast[real] r.kelvin_reading", "never cast"),
        ] {
            let msg = cast_error(&ctx, src);
            assert!(msg.contains(needle), "{src}: {msg}");
        }
    }

    #[test]
    fn division_reads_an_int_as_real() {
        // ADR 0074 decision 2: `/` is true division whatever its operands'
        // numeric types, and an `int` keeps its sign facts, so a literal
        // divisor leaves the quotient plain and a column makes it `real!`.
        use ColumnType::Real;
        let ctx = row_ctx();
        let kelvin = ColumnType::Quantity(Dimension::base("temperature").unwrap());
        for (src, want) in [
            ("r.temperature / 2.0", (Real, "")),
            ("r.temperature / 2", (Real, "")),
            ("r.size / 2", (Real, "")),
            ("1 / 4", (Real, "")),
            ("r.size / r.size", (Real, "!")),
            ("r.temperature / r.size", (Real, "!")),
            ("2 / r.temperature", (Real, "!")),
            ("r.kelvin_reading / 2", (kelvin.clone(), "")),
            ("r.kelvin_reading / r.size", (kelvin, "!")),
        ] {
            assert_eq!(markers(&ctx, src), want, "{src}");
        }
        let errs = ty_of(&ctx, "r.note / 2").expect_err("text division");
        assert!(errs[0].message.contains("a number"));
    }

    #[test]
    fn ordering_is_orderable_including_date() {
        let ctx = row_ctx();
        assert_eq!(
            ty_of(&ctx, "r.temperature > 30.0"),
            Ok(total(ColumnType::Bool))
        );
        assert_eq!(ty_of(&ctx, "r.size < 2"), Ok(total(ColumnType::Bool)));
        assert_eq!(ty_of(&ctx, "r.at < r.at"), Ok(total(ColumnType::Bool))); // date is orderable
        let errs = ty_of(&ctx, "k.machine < \"z\"").expect_err("string not orderable");
        assert!(errs[0].message.contains("orderable"));
    }

    #[test]
    fn equality_excludes_real_and_validates_enum() {
        let ctx = row_ctx();
        assert_eq!(ty_of(&ctx, "r.size == 1"), Ok(total(ColumnType::Bool)));
        assert_eq!(
            ty_of(&ctx, "k.machine == \"m1\""),
            Ok(total(ColumnType::Bool))
        );
        assert_eq!(
            ty_of(&ctx, "r.status == \"active\""),
            Ok(total(ColumnType::Bool))
        );
        assert_eq!(ty_of(&ctx, "r.at == r.at"), Ok(total(ColumnType::Bool)));
        for needle in ["not defined on real", "`math.close_abs", "`math.close_rel"] {
            let errs = ty_of(&ctx, "r.temperature == 30.0").expect_err("real equality");
            assert!(errs[0].message.contains(needle), "{needle}");
        }
        let errs = ty_of(&ctx, "r.status == \"activ\"").expect_err("bad variant");
        assert!(errs[0].message.contains("not a variant of `Status`"));
    }

    #[test]
    fn an_ordered_enum_is_orderable_and_checks_its_literals() {
        let ctx = row_ctx();
        let severity = ColumnType::Enum {
            name: "Severity".to_string(),
            variants: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
            ordered: true,
        };
        // Two values of one ordered enum, and a literal on either side.
        assert_eq!(
            ty_of(&ctx, "r.severity < r.severity"),
            Ok(total(ColumnType::Bool))
        );
        assert_eq!(
            ty_of(&ctx, "r.severity >= \"medium\""),
            Ok(total(ColumnType::Bool))
        );
        assert_eq!(
            ty_of(&ctx, "\"low\" < r.severity"),
            Ok(total(ColumnType::Bool))
        );
        // `<<`/`>>` return the enum, a literal operand included.
        assert_eq!(
            ty_of(&ctx, "r.severity >> \"medium\""),
            Ok(total(severity.clone()))
        );
        assert_eq!(ty_of(&ctx, "r.severity << r.severity"), Ok(total(severity)));
        // A misspelled literal is checked against the variants.
        let errs = ty_of(&ctx, "r.severity >= \"meduim\"").expect_err("bad variant");
        assert!(errs[0].message.contains("not a variant of `Severity`"));
        // Both operands must be one enum type.
        let errs = ty_of(&ctx, "r.severity < r.level").expect_err("two enum types");
        assert!(
            errs[0].message.contains("enum `Severity` and enum `Level`"),
            "unexpected: {}",
            errs[0].message
        );
        // No arithmetic on an ordinal scale.
        assert!(ty_of(&ctx, "r.severity + r.severity").is_err());
    }

    #[test]
    fn ordering_an_unordered_enum_suggests_ordered() {
        let ctx = row_ctx();
        for src in [
            "r.status < r.status",
            "r.status >= \"active\"",
            "r.status >> \"closed\"",
        ] {
            let errs = ty_of(&ctx, src).expect_err("unordered enum");
            assert!(
                errs[0].message.contains("enum Status ordered"),
                "{src}: unexpected: {}",
                errs[0].message
            );
        }
        // Equality on an unordered enum is unaffected.
        assert_eq!(
            ty_of(&ctx, "r.status != \"closed\""),
            Ok(total(ColumnType::Bool))
        );
    }

    #[test]
    fn conditional_unifies_branches() {
        let ctx = row_ctx();
        // Both branches a total int.
        assert_eq!(
            ty_of(&ctx, "if true then 1 else 2"),
            Ok(total(ColumnType::Int))
        );
        // A row predicate as the condition.
        assert_eq!(
            ty_of(&ctx, "if r.flag then 1 else 2"),
            Ok(total(ColumnType::Int))
        );
        // An optional branch makes the whole conditional optional.
        assert_eq!(
            ty_of(&ctx, "if r.flag then r.note else \"x\""),
            Ok(Ty::Value {
                domain: ColumnType::Text,
                opt: Optionality::Optional,
                facts: Facts::NONE,
            })
        );
        // Mismatched branch domains.
        let errs = ty_of(&ctx, "if true then 1 else \"x\"").expect_err("branch mismatch");
        assert!(errs[0].message.contains("same type"));
        // A non-boolean condition.
        let errs = ty_of(&ctx, "if 1 then 1 else 2").expect_err("non-bool condition");
        assert!(errs[0].message.contains("boolean"));
    }

    #[test]
    fn aggregates_have_per_domain_signatures() {
        let ctx = bag_ctx();
        assert_eq!(ty_of(&ctx, "#b"), Ok(total(ColumnType::Int)));
        assert_eq!(ty_of(&ctx, "bag.sum b.size"), Ok(total(ColumnType::Int)));
        assert_eq!(
            ty_of(&ctx, "bag.sum b.temperature"),
            Ok(total(ColumnType::Real))
        );
        assert_eq!(ty_of(&ctx, "bag.min b.at"), Ok(total(ColumnType::Date))); // date is orderable
        assert_eq!(
            ty_of(&ctx, "bag.max b.temperature"),
            Ok(total(ColumnType::Real))
        );
        assert_eq!(ty_of(&ctx, "bag.any b.flag"), Ok(total(ColumnType::Bool)));
        // sum on a non-numeric bag, min on a non-orderable bag.
        assert!(ty_of(&ctx, "bag.sum b.note").is_err());
        assert!(ty_of(&ctx, "bag.min b.note").is_err());
    }

    #[test]
    fn min_and_max_reduce_an_ordered_enum_only() {
        let ctx = bag_ctx();
        let severity = ColumnType::Enum {
            name: "Severity".to_string(),
            variants: vec!["low".to_string(), "medium".to_string(), "high".to_string()],
            ordered: true,
        };
        assert_eq!(
            ty_of(&ctx, "bag.max b.severity"),
            Ok(total(severity.clone()))
        );
        assert_eq!(ty_of(&ctx, "bag.min b.severity"), Ok(total(severity)));
        // An ordered enum is still not numeric.
        assert!(ty_of(&ctx, "bag.sum b.severity").is_err());
        // An unordered enum has no maximum; the diagnostic says how to get one.
        let errs = ty_of(&ctx, "bag.max b.status").expect_err("unordered");
        assert!(
            errs[0].message.contains("enum Status ordered"),
            "unexpected: {}",
            errs[0].message
        );
    }

    #[test]
    fn stats_bindings_type_as_reals_and_demand_a_total_real_bag() {
        let ctx = bag_ctx();
        // A statistic that divides only by the count is a plain `real`; one
        // undefined on too few values or a constant bag is `real!`
        // (ADR 0056 decision 8).
        for (src, want) in [
            ("stats.mean b.temperature", ""),
            ("stats.var_pop b.temperature", ""),
            ("stats.std_pop b.temperature", ""),
            (
                "stats.cov_pop (|r| r.temperature) (|r| r.temperature) b",
                "",
            ),
            ("stats.median b.temperature", ""),
            ("stats.quantile 0.75 b.temperature", ""),
            ("stats.mean (map (|v| cast[real] v) b.size)", ""),
            // `/` reads the `int` sum as `real` (ADR 0074 decision 2).
            ("stats.mean b.size", ""),
            // Every statistic reads an `int` bag as `real`, and so returns
            // a `real` over it.
            ("stats.var_pop b.size", ""),
            ("stats.std_pop b.size", ""),
            ("stats.cov_pop (|r| r.size) (|r| r.temperature) b", ""),
            ("stats.median b.size", ""),
            ("stats.quantile 0.75 b.size", ""),
            ("stats.std_samp b.size", "!"),
            ("stats.corr (|r| r.size) (|r| r.size) b", "!"),
            ("stats.skew_samp b.size", "!"),
            ("stats.kurt_samp b.size", "!"),
            ("stats.quantile_w 0.5 (|r| r.size) (|r| r.size) b", "!"),
            ("b.temperature |> stats.var_pop", ""),
            ("stats.var_samp b.temperature", "!"),
            ("stats.std_samp b.temperature", "!"),
            (
                "stats.cov_samp (|r| r.temperature) (|r| r.temperature) b",
                "!",
            ),
            (
                "stats.corr (|r| r.temperature) (|r| cast[real] r.size) b",
                "!",
            ),
            ("stats.skew_pop b.temperature", "!"),
            ("stats.skew_samp b.temperature", "!"),
            ("stats.kurt_pop b.temperature", "!"),
            ("stats.kurt_samp b.temperature", "!"),
        ] {
            assert_eq!(markers(&ctx, src), (ColumnType::Real, want), "{src}");
        }
    }

    // ADR 0075 decision 6: a call to a module function fails at the
    // argument that causes it, in terms of what the function requires, and
    // names nothing inside the body.
    #[test]
    fn a_module_call_reports_its_requirement_at_the_argument() {
        for (ctx, src, needles, at) in [
            (
                row_ctx(),
                "calendar.weekday r.temperature",
                &["`calendar.weekday` takes `date`", "found `real`"][..],
                "r.temperature",
            ),
            (
                row_ctx(),
                "calendar.weekday (if r.size > 1 then r.at else missing)",
                &["takes `date`", "found `date?`", "`??`"],
                "if r.size > 1 then r.at else missing",
            ),
            (
                row_ctx(),
                "math.close_abs 0.1 r.temperature r.note",
                &["`math.close_abs` takes `real`", "found `text?`"],
                "r.note",
            ),
            // A function that forwards to a primitive keeps the primitive's
            // own rule, at the argument.
            (
                row_ctx(),
                "calendar.month r.size",
                &["`calendar.month` takes `date`"],
                "r.size",
            ),
            (
                bag_ctx(),
                "stats.var_pop b.at",
                &[
                    "`stats.var_pop` takes a bag of `int`, a bag of `real`",
                    "found a bag of `date`",
                ],
                "b.at",
            ),
            (
                bag_ctx(),
                "stats.quantile 0.5 b.note",
                &[
                    "`stats.quantile` takes a bag of `int`",
                    "found a bag of `text?`",
                ],
                "b.note",
            ),
            // Missing values are never skipped.  `??` takes one value, so
            // an optional bag is discharged per value inside `map`, or its
            // rows dropped upstream; a bag column stays aligned with its
            // rows, so nothing filters it alone.
            (
                bag_ctx(),
                "stats.mean b.peak",
                &[
                    "found a bag of `real?`",
                    "`map (|v| v ?? d)`",
                    "drop the rows",
                ],
                "b.peak",
            ),
            (
                bag_ctx(),
                "stats.quantile \"q\" b.temperature",
                &["`stats.quantile` takes `real`", "found `text`"],
                "\"q\"",
            ),
        ] {
            let errs = ty_of(&ctx, src).expect_err(src);
            assert!(
                errs.iter()
                    .any(|e| needles.iter().all(|n| e.message.contains(n))),
                "{needles:?} not found for `{src}`: {errs:?}"
            );
            for e in &errs {
                assert_eq!(e.span.slice(src), at, "`{src}`: {}", e.message);
                assert!(!e.message.contains("__"), "`{src}`: {}", e.message);
            }
        }
    }

    // ADR 0079 decision 5: a value folding decides is invalid is an error
    // with its reason, at the argument that decides a call, and at the
    // condition or the failing operation written in a view.
    #[test]
    fn a_surely_invalid_value_is_reported_with_its_reason() {
        for (ctx, src, needles, at) in [
            (
                bag_ctx(),
                "stats.quantile 90.0 b.temperature",
                &[
                    "`stats.quantile` is always invalid here",
                    "for the 90th percentile write 0.9",
                ][..],
                "90.0",
            ),
            (
                bag_ctx(),
                "stats.quantile_w 1.5 (|r| r.temperature) (|r| r.size) b",
                &["`stats.quantile_w` is always invalid here", "a fraction"],
                "1.5",
            ),
            (
                row_ctx(),
                "2.0 * (1.0 / 0)",
                &["always invalid", "division by zero"],
                "1.0 / 0",
            ),
            (
                row_ctx(),
                "0.0 ^ -1.0 + 1.0",
                &["always invalid", "zero raised to a negative power"],
                "0.0 ^ -1.0",
            ),
            (
                row_ctx(),
                "if 1 > 2 or not true then r.temperature else invalid \"never here\"",
                &["always invalid: never here"],
                "1 > 2 or not true",
            ),
        ] {
            let errs = ty_of(&ctx, src).expect_err(src);
            assert!(
                errs.iter()
                    .any(|e| needles.iter().all(|n| e.message.contains(n))),
                "{needles:?} not found for `{src}`: {errs:?}"
            );
            for e in &errs {
                assert_eq!(e.span.slice(src), at, "`{src}`: {}", e.message);
                assert!(!e.message.contains("__"), "`{src}`: {}", e.message);
            }
        }
    }

    // ADR 0079 decisions 3 and 4: a condition that folds selects its
    // branch's type; the branch not taken is checked, but what it folds to
    // is never reached.
    #[test]
    fn a_folded_condition_takes_its_branch() {
        use ColumnType::Real;
        let t = "r.temperature";
        for (ctx, src, want) in [
            (
                bag_ctx(),
                "stats.quantile 0.9 b.temperature".to_string(),
                (Real, ""),
            ),
            (
                bag_ctx(),
                "stats.quantile (1.0 / cast[real] #b) b.temperature".to_string(),
                (Real, "!"),
            ),
            (
                row_ctx(),
                format!("if 1 < 2 then {t} else invalid \"never\""),
                (Real, ""),
            ),
            (
                row_ctx(),
                format!("if 1 > 2 then 1.0 / (2.0 - 2.0) else {t}"),
                (Real, ""),
            ),
            (
                row_ctx(),
                format!("if 2 >= 1 and not false then 1.0 / {t} else 0.0"),
                (Real, "!"),
            ),
            (
                row_ctx(),
                format!("if 2 == 1 then 1.0 / {t} else 0.0"),
                (Real, ""),
            ),
            (
                row_ctx(),
                format!("if r.size > 0 then {t} else invalid \"negative\""),
                (Real, "!"),
            ),
        ] {
            assert_eq!(markers(&ctx, &src), want, "{src}");
        }
        // The branch not taken is still checked.
        assert!(ty_of(&row_ctx(), "if 1 > 2 then r.nope else 1.0").is_err());
    }

    // ADR 0075 decision 3: an importer sees the exports only.
    #[test]
    fn a_private_module_binding_is_not_a_member() {
        let ctx = bag_ctx();
        for (src, needle) in [
            ("stats.n b.temperature", "`n` is not exported by `stats`"),
            ("stats.meen b.temperature", "did you mean `mean`"),
            // No close spelling: the nearest exports, a containing one first.
            ("bag.argmax b.temperature", "nearest members are `max`"),
            ("stats.percentile 0.5 b.temperature", "`quantile`"),
        ] {
            let errs = ty_of(&ctx, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
    }

    // A value has no methods: the diagnostic names the function to apply.
    #[test]
    fn a_method_style_call_points_to_the_function() {
        for (ctx, src, needle) in [
            (row_ctx(), "r.at.month", "`calendar.month r.at`"),
            (row_ctx(), "r.started.hour", "`calendar.hour r.started`"),
            (row_ctx(), "r.note.strip", "`unicode.trim r.note`"),
            (row_ctx(), "r.temperature.round", "`module.f r.temperature`"),
            (
                bag_ctx(),
                "stats.corr b.temperature b.size !! missing",
                "`stats.corr (|r| r.temperature) (|r| r.size) b`",
            ),
            (bag_ctx(), "bag.sum b.flag", "`bag.count_true`"),
        ] {
            let errs = ty_of(&ctx, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
    }

    // ADR 0075 decision 4: a primitive is in its own module's scope only.
    #[test]
    fn primitives_leave_the_initial_environment() {
        assert!(intrinsics().keys().all(|n| !mensura_syntax::is_reserved(n)));
        let math = primitives_of("math");
        assert!(math.contains_key("__sqrt") && !math.contains_key("__month"));
    }

    #[test]
    fn aggregates_require_a_total_bag() {
        let ctx = bag_ctx();
        // The hint leads with dropping the missing rows, which narrows the
        // field; a default is the alternative.
        for (src, needle) in [
            ("bag.sum b.peak", "total bag"),
            ("bag.sum b.peak", "filter |_, r| not (r.x is missing)"),
            (
                "fold `+` (|r| r.peak) b",
                "drop the rows where it is missing",
            ),
            (
                "fold `+` (|r| r.peak) b",
                "to count a missing value as a stated default",
            ),
        ] {
            let errs = ty_of(&ctx, src).expect_err(src);
            assert!(errs[0].message.contains(needle), "{src}: {needle}");
        }
    }

    /// Projections, folds, and casts, one row per typing rule.  `true` in
    /// the first slot types the source over the fiber `b`, `false` over the
    /// row `r`.
    #[test]
    fn projections_folds_and_casts_type_by_the_table() {
        let value = |domain, opt| Ty::Value {
            domain,
            opt,
            facts: Facts::NONE,
        };
        let bag = |domain, opt| Ty::Bag { domain, opt };
        use ColumnType::{Int, Real};
        use Optionality::{Optional, Total};
        for (over_bag, src, expected) in [
            // `b.x` is the projection `map (|r| r.x) b` (ADR 0031, Decisions
            // 1 to 3), and optionality survives it.
            (true, "b.size", bag(Int, Total)),
            (true, "b.peak", bag(Real, Optional)),
            (true, "map (|r| r.size) b", bag(Int, Total)),
            (true, "map (|v| v * 2) b.size", bag(Int, Total)),
            // A fold takes a combiner, an open mapper, and the trailing bag,
            // whose element is a value or, over the fiber, a row (Decision 4).
            (true, "fold `+` (|v| v) b.size", value(Int, Total)),
            (true, "fold `+` (|v| v * v) b.size", value(Int, Total)),
            (true, "b.size |> fold `+` (|v| v)", value(Int, Total)),
            (true, "fold `+` (|r| r.size) b", value(Int, Total)),
            // `mean` is not a primitive: sum, `#`, and a cast recover it.
            (
                true,
                "bag.sum b.temperature / cast[real] #b",
                value(Real, Total),
            ),
            // `cast[real]` converts an int value or bag; a cast lifts an
            // optional operand like every operator (ADR 0039).
            (true, "cast[real] b.size", bag(Real, Total)),
            (false, "cast[real] r.size", value(Real, Total)),
            (false, "cast[int, floor] r.peak", value(Int, Optional)),
        ] {
            let ctx = if over_bag { bag_ctx() } else { row_ctx() };
            assert_eq!(ty_of(&ctx, src), Ok(expected), "{src}");
        }
        assert!(ty_of(&row_ctx(), "cast[real] k.machine").is_err());
    }

    #[test]
    fn a_bare_fiber_is_not_a_value() {
        // Unchanged behaviour, new noun: bare `b` was an error before the rows
        // model (a record is not a value) and remains one (a bag of rows is
        // not a value), so no existing program reads differently.
        let ctx = bag_ctx();
        let errs = ty_of(&ctx, "b + 1").expect_err("the fiber is not a value");
        assert!(
            errs[0].message.contains("bag of rows"),
            "diagnostic should name the fiber: {}",
            errs[0].message
        );
    }

    #[test]
    fn an_unknown_projection_reads_like_an_unknown_column() {
        let ctx = bag_ctx();
        let errs = ty_of(&ctx, "b.nope").expect_err("no such column");
        assert!(errs[0].message.contains("unknown column `nope`"));
    }

    #[test]
    fn cardinality_counts_the_fiber() {
        // `#b` is the bag's row count (ADR 0031 Decision 1's headline).
        let ctx = bag_ctx();
        assert_eq!(ty_of(&ctx, "#b"), Ok(total(ColumnType::Int)));
        // A value has no cardinality to take.
        let row = row_ctx();
        let errs = ty_of(&row, "#r.size").expect_err("a value is not a bag");
        assert!(errs[0].message.contains("counts a bag of rows"));
        assert!(!errs[0].message.contains("group"));
    }

    #[test]
    fn cardinality_of_a_projection_is_rejected() {
        // ADR 0052: projection keeps every row, so `#b.x` is `#b` in a
        // spelling that reads like `COUNT(x)`.  The diagnostic names the
        // fiber, and over an optional column also `bag.count_known`, which
        // counts present values; over a total one that would equal `#b`.
        let ctx = bag_ctx();
        let errs = ty_of(&ctx, "#b.size").expect_err("a projection is not the fiber");
        let msg = &errs[0].message;
        assert!(msg.ends_with("so write `#b`"), "{msg}");
        let errs = ty_of(&ctx, "#b.peak").expect_err("a projection is not the fiber");
        let msg = &errs[0].message;
        assert!(msg.contains("write `#b`"), "{msg}");
        assert!(msg.ends_with("`bag.count_known b.peak`"), "{msg}");
        // Over a `bool` column the count of true values is offered by name,
        // since `bag.count_known` would count false ones too.
        let errs = ty_of(&ctx, "#b.flag").expect_err("a projection is not the fiber");
        let msg = &errs[0].message;
        assert!(
            msg.ends_with("where `flag` is true, write `bag.count_true b.flag`"),
            "{msg}"
        );
        // Without `import bag`, the suggestion says so.
        let bare = Context::bag(&intrinsics(), "k", "b", &sample_table());
        let errs = ty_of(&bare, "#b.peak").expect_err("a projection is not the fiber");
        assert!(
            errs[0]
                .message
                .ends_with("`bag.count_known b.peak` after `import bag`"),
            "{}",
            errs[0].message
        );
        // Any other bag is rejected too, with the generic wording.
        let errs = ty_of(&ctx, "#(cast[real] b.size)").expect_err("a mapped bag");
        assert!(errs[0].message.contains("count the bag of rows itself"));
    }

    #[test]
    fn retired_aggregates_suggest_the_writers_own_spelling() {
        // The hint rewrites the call in the writer's names, offers
        // `bag.count_known` only where it differs from `#`, and asks for
        // `import bag` only when it is missing.
        let hint = |ctx: &Context, src: &str| {
            let errs = ty_of(ctx, src).expect_err("a retired aggregate");
            errs[0].message.clone()
        };
        let ctx = bag_ctx();
        for (src, replacement) in [
            ("count b", "`#b`"),
            ("count b.size", "`#b`"),
            (
                "count b.peak",
                "`#b` to count rows; to count the rows where `peak` is \
                 present, write `bag.count_known b.peak`",
            ),
            // Over a `bool` column the pandas reading of `count` is the
            // number of true values, so that count is offered by name.
            (
                "count b.flag",
                "`#b` to count rows; to count the rows where `flag` is true, \
                 write `bag.count_true b.flag`",
            ),
            ("sum b.size", "`bag.sum b.size`"),
            ("mean b.temperature", "`stats.mean b.temperature`"),
        ] {
            let msg = hint(&ctx, src);
            assert!(
                msg.ends_with(&format!("it is {replacement}")),
                "{src}: {msg}"
            );
        }
        let bare = Context::bag(&intrinsics(), "k", "b", &sample_table());
        for (src, tail) in [
            (
                "count b.peak",
                "`bag.count_known b.peak` after `import bag`",
            ),
            ("sum b.size", "`bag.sum b.size` after `import bag`"),
            (
                "mean b.temperature",
                "`stats.mean b.temperature` after `import stats`",
            ),
        ] {
            let msg = hint(&bare, src);
            assert!(msg.contains(tail), "{src}: {msg}");
        }
        // `#` needs no import, so the bare row count never asks for one.
        assert!(hint(&bare, "count b.size").ends_with("it is `#b`"));
    }

    #[test]
    fn bag_count_known_counts_present_values() {
        // ADR 0052 decision 3: a fold at `+` whose mapper discharges the
        // missing value, so it is total over an optional column, and equal
        // to `#b` over a total one.  Its definition written out agrees.
        let ctx = bag_ctx();
        for src in [
            "bag.count_known b.peak",
            "bag.count_known b.size",
            "fold `+` (|r| if r.peak is missing then 0 else 1) b",
        ] {
            assert_eq!(ty_of(&ctx, src), Ok(total(ColumnType::Int)), "{src}");
        }
    }

    #[test]
    fn bag_count_if_and_count_true_count_satisfying_values() {
        // Folds at `+` whose mapper decides with an `if`, so the count is a
        // total `int`, over a projection or over the rows themselves.
        let ctx = bag_ctx();
        for src in [
            "bag.count_true b.flag",
            "bag.count_if (|v| v > 2) b.size",
            "bag.count_if (|r| r.flag and r.size > 2) b",
            "bag.count_if (|v| (v > 1.0) ?? false) b.peak",
        ] {
            assert_eq!(ty_of(&ctx, src), Ok(total(ColumnType::Int)), "{src}");
        }
        // An `if` condition must be total, so over an optional column the
        // writer states what a missing value counts as; it is never skipped
        // silently.  The diagnostic is anchored at the call, not inside the
        // module's source.
        let src = "bag.count_if (|v| v > 1.0) b.peak";
        let errs = ty_of(&ctx, src).expect_err("an optional condition");
        assert!(errs[0].message.contains("may be missing"), "{errs:?}");
        assert!(errs.iter().all(|e| e.span.end <= src.len()), "{errs:?}");
        // A predicate must decide: a non-boolean is refused.
        let errs = ty_of(&ctx, "bag.count_true b.size").expect_err("not a bool");
        assert!(errs[0].message.contains("expects a boolean"), "{errs:?}");
    }

    #[test]
    fn field_reduction_sees_through_module_bindings() {
        // A `bag` binding reaches the call site eta-expanded, so `dense` must
        // look through the closure to find the fold's combiner; otherwise
        // `bag.sum` and `bag.count_known` lose their zero fill.
        let ctx = bag_ctx();
        for (src, op) in [
            ("#b", Some(BinOp::Add)),
            ("fold `+` (|v| v) b.size", Some(BinOp::Add)),
            ("bag.sum b.size", Some(BinOp::Add)),
            ("bag.count_known b.peak", Some(BinOp::Add)),
            ("bag.count_true b.flag", Some(BinOp::Add)),
            ("bag.count_if (|v| v > 2) b.size", Some(BinOp::Add)),
            ("bag.max b.size", Some(BinOp::Max)),
            ("bag.sum b.size + 1", None),
        ] {
            let toks = mensura_syntax::tokenize(src).expect("lex");
            let expr = mensura_syntax::parse_expr(&toks).expect("parse");
            assert_eq!(field_reduction(&ctx, &expr), op, "{src}");
        }
    }

    #[test]
    fn a_partial_reduction_is_a_value() {
        // ADR 0031, Decision 11: short of saturation a builtin is an ordinary
        // function value, which is what lets `bag` bind `fold `+` (|v| v)` to
        // a name (Decision 8).
        let ctx = bag_ctx();
        assert!(matches!(
            ty_of(&ctx, "fold `+` (|v| v)"),
            Ok(Ty::Builtin(_))
        ));
        assert!(matches!(ty_of(&ctx, "fold `+`"), Ok(Ty::Builtin(_))));
    }

    #[test]
    fn the_combiner_table_is_closed_and_per_primitive() {
        let ctx = bag_ctx();
        // An unknown combiner names the table; the set extends by ADR, never
        // by a call site.
        let errs = ty_of(&ctx, "fold `%` (|v| v) b.size").expect_err("not a row");
        assert!(errs[0].message.contains("is not a combiner"));
        assert!(errs[0].message.contains("`+`"));
        // The tacks are associative but not commutative, so they are
        // `scan`-only (Decision 6's ordered-only column).
        let errs = ty_of(&ctx, "fold `<:` (|v| v) b.size").expect_err("scan only");
        assert!(errs[0].message.contains("not commutative"));
        // A combiner is not a value.
        let errs = ty_of(&ctx, "`+`").expect_err("not a value");
        assert!(errs[0].message.contains("not a value"));
        // The combiner slot takes an operator, never a computed function.
        let errs = ty_of(&ctx, "fold (|a| a) (|v| v) b.size").expect_err("needs a combiner");
        assert!(errs[0].message.contains("backticked combiner"));
    }

    /// The table's admission column mirrors `09-typing-reference.md` section
    /// 5.4 row by row.  Pinned as data rather than derived from `commutative`,
    /// so a future row cannot drift from the documented table silently, and so
    /// the doc and the code fail together (the spirit of the module oracles).
    #[test]
    fn the_admission_column_mirrors_the_documented_table() {
        // (spelling, admitted under `fold`, admitted under `scan`)
        let documented = [
            ("+", true, true),
            ("*", true, true),
            ("<<", true, true),
            (">>", true, true),
            ("or", true, true),
            ("and", true, true),
            // The ordered-only column: associative but not commutative, so a
            // key must supply the order a bag lacks.
            ("<:", false, true),
            (":>", false, true),
        ];
        assert_eq!(
            documented.len(),
            COMBINERS.len(),
            "the table gained or lost a row without the doc column following"
        );
        for (spelling, folds, scans) in documented {
            let row = COMBINERS
                .iter()
                .find(|r| r.spelling == spelling)
                .unwrap_or_else(|| panic!("no row spelled `{spelling}`"));
            assert_eq!(row.folds, folds, "`{spelling}`'s `fold` admission");
            assert_eq!(row.scans, scans, "`{spelling}`'s `scan` admission");
        }
        // Every row is scan-admitted, which is what makes the tacks combiners
        // at all; the fold-admitted set is strictly smaller.
        assert!(COMBINERS.iter().all(|r| r.scans));
        assert!(COMBINERS.iter().filter(|r| r.folds).count() < COMBINERS.len());
    }

    /// The optionality matrix of ADR 0031 Decision 7, all four cells.  An
    /// inclusive scan is total at every row because position `i` folds a
    /// non-empty prefix; an exclusive scan's first position folds the *empty*
    /// prefix, so an identity-free combiner has no answer there.
    #[test]
    fn the_scan_optionality_matrix() {
        let ctx = bag_ctx();
        let bag = |domain, opt| Ty::Bag { domain, opt };
        // scan, identity row: total.
        assert_eq!(
            ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.at) b"),
            Ok(bag(ColumnType::Real, Optionality::Total))
        );
        // scan, identity-free row: still total, because no prefix is empty.
        assert_eq!(
            ty_of(&ctx, "scan `>>` (|r| r.temperature) (|r| r.at) b"),
            Ok(bag(ColumnType::Real, Optionality::Total))
        );
        // prescan, identity row: total, the identity answers the empty prefix.
        assert_eq!(
            ty_of(&ctx, "prescan `+` (|r| r.temperature) (|r| r.at) b"),
            Ok(bag(ColumnType::Real, Optionality::Total))
        );
        // prescan, identity-free row: OPTIONAL.  This is `lag`'s missing first
        // row, and it falls out of the row's `has_identity` rather than from
        // any rule about `lag` (ADR 0031, Decision 7).
        assert_eq!(
            ty_of(&ctx, "prescan `:>` (|r| r.temperature) (|r| r.at) b"),
            Ok(bag(ColumnType::Real, Optionality::Optional))
        );
    }

    #[test]
    fn a_scan_admits_the_tacks_but_a_fold_still_does_not() {
        let ctx = bag_ctx();
        // The ordered-only column is now reachable: a key supplies the order a
        // bag lacks, so associativity alone suffices.
        assert!(ty_of(&ctx, "scan `<:` (|r| r.temperature) (|r| r.at) b").is_ok());
        assert!(ty_of(&ctx, "scan `:>` (|r| r.temperature) (|r| r.at) b").is_ok());
        // A fold over an unordered bag still refuses them.
        let errs = ty_of(&ctx, "fold `<:` (|v| v) b.temperature").expect_err("scan only");
        assert!(errs[0].message.contains("not commutative"));
    }

    #[test]
    fn a_scans_order_key_must_be_orderable_and_total() {
        let ctx = bag_ctx();
        // An unordered enum is equatable but not orderable, so it cannot
        // order a scan; the diagnostic suggests `ordered`.
        let errs =
            ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.status) b").expect_err("not ordered");
        assert!(
            errs[0].message.contains("orderable domain"),
            "unexpected: {}",
            errs[0].message
        );
        assert!(errs[0].message.contains("enum Status ordered"));
        // An ordered enum orders a scan, ascending or descending.
        assert!(ty_of(&ctx, "scan `+` (|r| r.size) (|r| r.severity) b").is_ok());
        assert!(ty_of(&ctx, "scan `+` (|r| r.size) (|r| desc r.severity) b").is_ok());
        // A missing key has no position in the order.
        let errs =
            ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.peak) b").expect_err("optional key");
        assert!(
            errs[0].message.contains("no position in the order"),
            "unexpected: {}",
            errs[0].message
        );
        // A dimensioned real is orderable, so it may order a scan.
        assert!(ty_of(&ctx, "scan `+` (|r| r.size) (|r| r.kelvin_reading) b").is_ok());
    }

    #[test]
    fn desc_marks_a_key_and_is_not_a_value() {
        let ctx = bag_ctx();
        // A descending key orders the dual, and the obligation is unchanged:
        // the dual of a total order is total.
        assert!(ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| desc r.at) b").is_ok());
        // `desc` of a non-orderable domain is an error naming the set.
        let errs = ty_of(&ctx, "desc \"x\"").expect_err("not orderable");
        assert!(errs[0].message.contains("orderable domain"));
        // The dual of the dual is the original order, so a double marker is a
        // mistake rather than a silent no-op.
        let errs = ty_of(&ctx, "desc (desc 1)").expect_err("already descending");
        assert!(errs[0].message.contains("already applied"));
        // A descending marker is not a value: it cannot be computed with.
        let errs = ty_of(&ctx, "desc 1 + 2").expect_err("not a value");
        assert!(!errs.is_empty());
    }

    #[test]
    fn a_scan_is_curried_like_a_fold() {
        let ctx = bag_ctx();
        // Short of saturation each step is an ordinary value, which is what
        // lets `series` bind partial applications by name (Decision 8).
        for src in [
            "scan `+`",
            "scan `+` (|r| r.temperature)",
            "scan `+` (|r| r.temperature) (|r| r.at)",
        ] {
            assert!(
                matches!(ty_of(&ctx, src), Ok(Ty::Builtin(_))),
                "`{src}` should still be a function value"
            );
        }
        // Over-application names the arity.
        let errs =
            ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.at) b b.size").expect_err("saturated");
        assert!(errs[0].message.contains("already saturated"));
    }

    /// A const function whose body is a *partially applied primitive* returns a
    /// builtin value rather than another closure, so the remaining arguments
    /// must reach the primitive's slot rules.  `series.lead` is the case that
    /// needs it: its outer lambda yields a 3-slot `prescan`.
    ///
    /// This was a real gap, not a hypothetical: nothing before `series` had a
    /// const function returning a partial builtin, so `apply_closure`'s loop
    /// only ever followed `Ty::Fn` and reported "cannot apply a value of type
    /// `function`" on the next argument.
    #[test]
    fn a_closure_returning_a_partial_builtin_keeps_applying() {
        let ctx = bag_ctx();
        // A local stand-in for `series.lead`'s shape: curried, and the inner
        // body is a partial `prescan` awaiting its key and bag.
        // One argument in, `lead` is still a function (its inner `|key|`
        // lambda); two in, the inner body has yielded a partial `prescan`,
        // which is a *builtin* value.  It is the third argument that used to
        // report "cannot apply a value of type `function`".
        assert!(matches!(
            ty_of(&ctx, "series.lead (|r| r.temperature)"),
            Ok(Ty::Fn(_))
        ));
        assert!(matches!(
            ty_of(&ctx, "series.lead (|r| r.temperature) (|r| r.at)"),
            Ok(Ty::Builtin(_))
        ));
        // Applying through the closure to saturation reaches `type_scan`, so
        // the result is the window's bag.  `lead` is a `prescan` at keep-right,
        // so it is optional: the *last* row under the order has no successor.
        assert_eq!(
            ty_of(&ctx, "series.lead (|r| r.temperature) (|r| r.at) b"),
            Ok(Ty::Bag {
                domain: ColumnType::Real,
                opt: Optionality::Optional
            })
        );
    }

    /// A bag-cardinality fiber whose only grading is `{machine, at}`: the shape
    /// `demote` leaves behind, and the one a real window has.  Completeness is
    /// pinned `Complete` so these fixtures isolate the *tie* axis; the
    /// completeness axis has its own fixtures below (ADR 0037 decision 5).
    fn bag_ctx_graded_by(gradings: &[&[&str]]) -> Context {
        let mut table = sample_table();
        table.qualifiers.cardinality = crate::table::Cardinality::Bag;
        table.qualifiers.completeness = crate::table::Completeness::Complete;
        table.qualifiers.functional = gradings
            .iter()
            .map(|g| g.iter().map(|c| c.to_string()).collect())
            .collect();
        Context::bag(&test_ambient(), "k", "b", &table)
    }

    /// **The Tier 1 obligation.**  A scan's order key must be tie-free, and the
    /// checker discharges that from a grading: `key + {c}` containing one means
    /// two rows of a fiber agreeing on `c` agreed on a whole grading and are the
    /// same row (`Mensura.keyInjOn_demote_tag`).
    #[test]
    fn a_graded_order_key_needs_no_claim() {
        // `machine` is the key, so the grading `{machine, at}` says at most one
        // row per machine shares an `at`: exactly the demoted-key shape.
        let ctx = bag_ctx_graded_by(&[&["machine", "at"]]);
        assert!(ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.at) b").is_ok());
        // `desc` is transparent: the dual of an injective key is injective.
        assert!(ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| desc r.at) b").is_ok());
        // A *different* column is not covered by that grading.
        let errs = ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.size) b")
            .expect_err("size is not graded");
        assert!(
            errs[0].message.contains("may have ties"),
            "unexpected: {}",
            errs[0].message
        );
    }

    /// A sequence key (ADR 0078) is compared component by component, each
    /// under the scalar rules, and is tie-free when its projected columns
    /// with the key reach a grading: the union, not any one component.
    #[test]
    fn a_lexicographic_key_is_checked_by_its_components() {
        let ctx = bag_ctx_graded_by(&[&["machine", "at"]]);
        for src in [
            "scan `+` (|r| r.temperature) (|r| (r.temperature, r.at)) b",
            "fold_by `:>` (|r| r.temperature) (|r| (r.temperature, desc r.at)) b",
            "fold_by `:>` (|r| r.temperature) (|r| desc (r.temperature, desc r.at)) b",
            "fold_by `:>` (|r| r.temperature) (|r| ((r.size, r.temperature), r.at)) b",
            // A computed component projects nothing and spoils nothing.
            "fold_by `:>` (|r| r.temperature) (|r| (r.size + 1, r.at)) b",
            "map_ranked (|_| 1) (|below| |_| |_| below) (|r| (r.size, desc r.temperature)) b",
        ] {
            assert!(ty_of(&ctx, src).is_ok(), "{src}: {:?}", ty_of(&ctx, src));
        }
        for (src, needle) in [
            (
                "scan `+` (|r| r.temperature) (|r| (r.temperature, r.size)) b",
                "may have ties",
            ),
            // The remedy names the column that completes the grading.
            (
                "scan `+` (|r| r.temperature) (|r| (r.temperature, r.size)) b",
                "here `at`",
            ),
            (
                "scan `+` (|r| r.temperature) (|r| (r.temperature, r.peak)) b",
                "no position in the order",
            ),
            (
                "scan `+` (|r| r.temperature) (|r| (r.at, r.status)) b",
                "orderable domain",
            ),
            ("desc (1, \"x\")", "orderable domain"),
            // A key is not a value: it is neither mapped nor computed with.
            ("map (|r| (r.temperature, r.at)) b", "must produce a value"),
            ("fold `+` (|r| (r.size, r.size)) b", "must produce a value"),
            (
                "fold `+` (|r| r.size + (r.size, r.size)) b",
                "a tuple is not a single value",
            ),
        ] {
            let errs = ty_of(&ctx, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {errs:?}"
            );
        }
    }

    #[test]
    fn an_ungraded_or_computed_order_key_is_rejected() {
        let ctx = bag_ctx_graded_by(&[]);
        // Nothing says `at` is unique per machine.
        let errs =
            ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.at) b").expect_err("no grading");
        assert!(errs[0].message.contains("may have ties"));
        // The diagnostic names both fixes.
        assert!(errs[0].message.contains("demote"));
        assert!(errs[0].message.contains("assume { arranged }"));
        // A computed key cannot be analysed at all, so it says so instead.
        let errs = ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.size + 1) b")
            .expect_err("computed key");
        assert!(
            errs[0].message.contains("is computed"),
            "unexpected: {}",
            errs[0].message
        );
    }

    /// The demoted-bag shape with **no completeness fact**: graded, so the tie
    /// demand discharges and what remains is ADR 0037 decision 5's axis.
    fn incomplete_bag_ctx() -> Context {
        let mut table = sample_table();
        table.qualifiers.cardinality = crate::table::Cardinality::Bag;
        table.qualifiers.completeness = crate::table::Completeness::Incomplete;
        table.qualifiers.functional = [["machine", "at"]]
            .iter()
            .map(|g| g.iter().map(|c| c.to_string()).collect())
            .collect();
        Context::bag(&test_ambient(), "k", "b", &table)
    }

    /// **The completeness demand is per combiner row, not per output shape**
    /// (ADR 0037 decision 5, settling ADR 0029's flag).  A fold-admitting scan
    /// contains its reduction (`Mensura.scanl_getLast_eq_foldBag`), so over a
    /// bag with no completeness fact it is rejected exactly as the fold it
    /// contains would be; the keep combiners' outputs are claims about
    /// adjacency among *present* rows, which a partial bag represents
    /// honestly, so they stay ceremony-free at the very same fiber.
    #[test]
    fn a_fold_admitting_scan_demands_completeness() {
        let ctx = incomplete_bag_ctx();
        let errs = ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.at) b")
            .expect_err("scan `+` contains the fold");
        assert!(
            errs[0].message.contains("contains its reduction"),
            "unexpected: {}",
            errs[0].message
        );
        // The diagnostic names both establishments and the placement rule.
        assert!(errs[0].message.contains("assume { complete }"));
        assert!(errs[0].message.contains("demote"));
        // The exclusive form reads the same prefixes.
        assert!(ty_of(&ctx, "prescan `+` (|r| r.temperature) (|r| r.at) b").is_err());
        // The orderable pair is fold-admitting too, identity or not.
        assert!(ty_of(&ctx, "scan `>>` (|r| r.temperature) (|r| r.at) b").is_err());
        // The tacks demand nothing at the very same fiber.
        assert!(ty_of(&ctx, "prescan `:>` (|r| r.temperature) (|r| r.at) b").is_ok());
        assert!(ty_of(&ctx, "scan `<:` (|r| r.temperature) (|r| r.at) b").is_ok());
    }

    /// The bundled `series` bindings ripple with no per-binding exemption
    /// (ADR 0037 decision 5): the scans at `+`/`>>` demand the fact, the
    /// prescan/scan at the tacks do not.
    #[test]
    fn series_bindings_ripple_per_combiner() {
        let ctx = incomplete_bag_ctx();
        for rejected in [
            "series.cumsum (|r| r.temperature) (|r| r.at) b",
            "series.running_max (|r| r.temperature) (|r| r.at) b",
            "series.rank (|r| r.at) b",
        ] {
            let errs = ty_of(&ctx, rejected).expect_err("fold-admitting");
            assert!(
                errs[0].message.contains("contains its reduction"),
                "unexpected for `{rejected}`: {}",
                errs[0].message
            );
        }
        for accepted in [
            "series.lag (|r| r.temperature) (|r| r.at) b",
            "series.lead (|r| r.temperature) (|r| r.at) b",
            "series.first_value (|r| r.temperature) (|r| r.at) b",
            "series.last_value (|r| r.temperature) (|r| r.at) b",
        ] {
            assert!(ty_of(&ctx, accepted).is_ok(), "`{accepted}` should pass");
        }
    }

    #[test]
    fn a_module_binding_reports_at_the_call_site() {
        // A `series` binding's body lives in `stdlib/series.mensura`, whose spans
        // do not address the file being checked.  Every diagnostic from inside
        // one is re-anchored at the call site, so no offset can escape the
        // source: unrendered, such a span crashed the language server's line
        // index, and printed a nonsense line in the CLI.
        let mut table = sample_table();
        table.qualifiers.cardinality = crate::table::Cardinality::Bag;
        table.qualifiers.functional = crate::table::Functional::new();
        let ctx = Context::bag(&test_ambient(), "k", "b", &table);
        let src = "series.running_max (|r| r.temperature) (|r| r.at) b";
        let errs = ty_of(&ctx, src).expect_err("no grading covers `at`");
        assert!(errs[0].message.contains("may have ties"));
        for err in &errs {
            assert!(
                err.span.end <= src.len(),
                "span {:?} escapes the source: {}",
                err.span,
                err.message
            );
        }
        // A binding that forwards to `scan` is checked as that `scan` call,
        // in the program's file.
        assert_eq!(errs[0].span.slice(src), "series.running_max", "{errs:?}");
    }

    #[test]
    fn assume_arranged_discharges_the_tie_obligation() {
        let mut table = sample_table();
        table.qualifiers.cardinality = crate::table::Cardinality::Bag;
        table.qualifiers.functional = crate::table::Functional::new();
        table.qualifiers.arranged = Arranged::Assumed;
        let ctx = Context::bag(&test_ambient(), "k", "b", &table);
        // The claim covers what no grading could, including a computed key: it
        // is an assertion about the data, not about the expression's shape.
        assert!(ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.at) b").is_ok());
        assert!(ty_of(&ctx, "scan `+` (|r| r.temperature) (|r| r.size + 1) b").is_ok());
    }

    #[test]
    fn folding_a_dimensioned_product_is_rejected() {
        // The one row with a domain restriction (Decision 6): a fold's
        // accumulator type must be invariant, but dimensioned `*` *adds*
        // exponent vectors (ADR 0026), so the product's dimension would depend
        // on the bag's cardinality.  `+` preserves dimensions, so `sum` works
        // at every dimension while `prod` does not.
        let ctx = bag_ctx();
        let errs =
            ty_of(&ctx, "fold `*` (|v| v) b.kelvin_reading").expect_err("dimensioned product");
        assert!(
            errs[0].message.contains("dimensionless"),
            "should explain the restriction: {}",
            errs[0].message
        );
        // The same bag folds fine under `+`, which preserves the dimension.
        assert!(ty_of(&ctx, "fold `+` (|v| v) b.kelvin_reading").is_ok());
    }

    #[test]
    fn min_max_and_the_tacks_type_at_one_domain() {
        // ADR 0031, Decision 6.  `<<`/`>>` need an orderable domain and return
        // it; the tacks need only that the operands agree, so `real` works
        // even though it is not equatable (ADR 0014).
        let ctx = row_ctx();
        assert_eq!(ty_of(&ctx, "r.size << 3"), Ok(total(ColumnType::Int)));
        assert_eq!(ty_of(&ctx, "r.size >> 3"), Ok(total(ColumnType::Int)));
        assert_eq!(ty_of(&ctx, "1.5 <: 2.5"), Ok(total(ColumnType::Real)));
        assert_eq!(ty_of(&ctx, "1.5 :> 2.5"), Ok(total(ColumnType::Real)));
        // Mismatched domains have no shared order.
        // Both sides are orderable, so only the domain mismatch can fire.
        let errs = ty_of(&ctx, "r.size << r.temperature").expect_err("int vs real");
        assert!(errs[0].message.contains("same type"), "{errs:?}");
    }

    /// The first error message of a rejected expression.
    fn cast_error(ctx: &Context, src: &str) -> String {
        ty_of(ctx, src).expect_err(src)[0].message.clone()
    }

    #[test]
    fn cast_from_real_to_int_names_its_mode() {
        // ADR 0053, Decision 3: every rounding mode yields a total `int`,
        // and `exact` an `int!` (ADR 0056 decision 6).
        let row = row_ctx();
        for mode in ["floor", "ceil", "trunc", "round", "round_even"] {
            assert_eq!(
                ty_of(&row, &format!("cast[int, {mode}] r.temperature")),
                Ok(total(ColumnType::Int)),
                "{mode}"
            );
        }
        assert_eq!(
            markers(&row, "cast[int!, exact] r.temperature"),
            (ColumnType::Int, "!")
        );
        // A missing mode and an unknown one both list the valid modes.
        for src in [
            "cast[int] r.temperature",
            "cast[int, nearest] r.temperature",
        ] {
            let msg = cast_error(&row, src);
            assert!(
                msg.contains("`floor`, `ceil`, `trunc`, `round`, `round_even`")
                    && msg.contains("`cast[int!, exact]`"),
                "{src}: {msg}"
            );
        }
        // A mode in the type slot is not a mode.
        assert!(cast_error(&row, "cast[int, round?] r.temperature").contains("mode name"));
        assert!(cast_error(&row, "cast[int, round, floor] r.temperature").contains("at most one"));
    }

    #[test]
    fn the_failure_marker_marks_exactly_the_fallible_casts() {
        // ADR 0053, Decision 2, as ADR 0056 amends it: a fallible cast
        // must say `!`, a total one must not, and none takes a `?`.
        let row = row_ctx();
        for (src, needle) in [
            (
                "cast[int, exact] r.temperature",
                "write `cast[int!, exact]`",
            ),
            (
                "cast[int!, round] r.temperature",
                "write `cast[int, round]`",
            ),
            ("cast[real!] r.size", "write `cast[real]`"),
            ("cast[int?, exact] r.temperature", "takes no `?`"),
            ("cast[int?!, exact] r.temperature", "takes no `?`"),
        ] {
            let msg = cast_error(&row, src);
            assert!(msg.contains(needle), "{src}: {msg}");
        }
        // `int` to `real` takes no mode.
        assert!(cast_error(&row, "cast[real, floor] r.size").contains("takes no mode"));
    }

    #[test]
    fn cast_rejects_what_its_table_does_not_list() {
        let row = row_ctx();
        // Dimensions are made and read with units, never cast.
        assert!(
            cast_error(&row, "cast[real] r.kelvin_reading")
                .contains("dividing by a unit, as in `d / si.km`")
        );
        assert!(cast_error(&row, "cast[int, round] r.kelvin_reading").contains("never cast"));
        assert!(
            cast_error(&row, "cast[temperature[real]] r.temperature")
                .contains("multiplying by its unit")
        );
        // Text is format and parse, not a cast.
        assert!(cast_error(&row, "cast[real] r.note").contains("with `parse`"));
        assert!(cast_error(&row, "cast[text] r.size").contains("with `format`"));
        assert!(cast_error(&row, "cast[string] r.size").contains("renamed"));
        // Counting true values has its own names.
        assert!(cast_error(&row, "cast[int] r.flag").contains("`bag.count_true`"));
        // Nothing outside the table.
        assert!(cast_error(&row, "cast[int] r.at").contains("no cast from date to int"));
    }

    #[test]
    fn brackets_are_accepted_only_on_cast_and_parse() {
        let row = row_ctx();
        assert!(
            cast_error(&row, "desc[int] r.size")
                .contains("`desc` does not take bracketed type arguments")
        );
        // A cast needs its operand.
        assert!(cast_error(&row, "cast[real]").contains("needs the value to convert"));
    }

    #[test]
    fn to_real_is_retired_with_a_hint() {
        // ADR 0053, Decision 6, in the style of the retired aggregates.
        let row = row_ctx();
        let msg = cast_error(&row, "to_real r.size");
        assert!(
            msg.contains("`to_real`") && msg.contains("`cast[real]`"),
            "{msg}"
        );
    }

    #[test]
    fn presence_is_bool_and_collects_errors() {
        let ctx = row_ctx();
        assert_eq!(
            ty_of(&ctx, "r.note is missing"),
            Ok(total(ColumnType::Bool))
        );
        assert_eq!(
            ty_of(&ctx, "r.temperature is invalid"),
            Ok(total(ColumnType::Bool))
        );
        let errs = ty_of(&ctx, "r.bogus + r.gone").expect_err("two errors");
        assert_eq!(errs.len(), 2);
    }

    /// The domain and the markers (``, `?`, `!`, `?!`) of a value
    /// expression.
    fn markers(ctx: &Context, src: &str) -> (ColumnType, &'static str) {
        match ty_of(ctx, src) {
            Ok(Ty::Value { domain, opt, .. }) => (domain, opt.suffix()),
            other => panic!("`{src}` is not a value: {other:?}"),
        }
    }

    // ADR 0056.  `r.temperature` is a `real`, `r.peak` a `real?`, and the
    // exact cast is the one operation that produces a `!`.

    #[test]
    fn failure_lifts_and_each_discharge_removes_its_own_marker() {
        use ColumnType::{Bool, Int, Real};
        let ctx = row_ctx();
        let failing = "cast[int!, exact] r.temperature";
        let both = "cast[int!, exact] r.peak";
        for (src, want) in [
            // Decision 1: the markers are independent.
            (failing.to_string(), (Int, "!")),
            (both.to_string(), (Int, "?!")),
            // Decision 2: every operator lifts over `!` as over `?`.
            (format!("{failing} + 1"), (Int, "!")),
            (format!("{failing} + r.size"), (Int, "!")),
            (format!("-({both})"), (Int, "?!")),
            (format!("{failing} > 2"), (Bool, "!")),
            (format!("{failing} > 2 and r.flag"), (Bool, "!")),
            (format!("cast[real] ({failing}) * r.peak"), (Real, "?!")),
            // Decision 3: `!!` removes the `!` and leaves the `?`.
            (format!("{failing} !! 0"), (Int, "")),
            (format!("{both} !! 0"), (Int, "?")),
            (format!("{failing} !! missing"), (Int, "?")),
            (format!("{failing} !! {failing} !! 0"), (Int, "")),
            // `??` removes the `?` and leaves the `!`.
            (format!("{both} ?? 0"), (Int, "!")),
            (format!("({both} ?? 0) !! 0"), (Int, "")),
            (format!("({both} !! 0) ?? 0"), (Int, "")),
            ("r.peak ?? invalid \"unknown\"".to_string(), (Real, "!")),
            // Decision 4: the tests are total and do not narrow.
            (format!("({both}) is invalid"), (Bool, "")),
            (format!("({both}) is missing"), (Bool, "")),
            // Decision 9: a literal takes the other branch's type.
            (
                "if r.size >= 0 then r.size else invalid \"negative\"".to_string(),
                (Int, "!"),
            ),
            (
                "if r.flag then missing else r.temperature".to_string(),
                (Real, "?"),
            ),
            (
                "if r.flag then invalid \"flagged\" else r.peak".to_string(),
                (Real, "?!"),
            ),
        ] {
            assert_eq!(markers(&ctx, &src), want, "{src}");
        }
    }

    // ADR 0056 decisions 6 and 7: `/` and `^` fail unless a fact rules it
    // out.  `r.temperature` is a `real` with no facts, `kelvin` a unit.

    #[test]
    fn division_and_power_fail_unless_a_sign_fact_rules_it_out() {
        use ColumnType::Real;
        let row = row_ctx();
        let bag = bag_ctx();
        let t = "r.temperature";
        for (ctx, src, want) in [
            // Decision 6: a divisor not known non-zero.
            (&row, format!("1.0 / {t}"), "!"),
            (&row, format!("{t} / 2.0"), ""),
            (&row, format!("{t} / 0.0"), "!"),
            // A closed divisor has the facts of its folded value
            // (ADR 0077 decision 3).
            (&row, format!("{t} / (0.0 - 2.0)"), ""),
            (&row, format!("{t} / -2.0"), ""),
            (&row, format!("{t} / (2.0 - 2.0)"), "!"),
            (&row, format!("{t} / cast[real] 3"), ""),
            (&row, format!("{t} / (2.0 * 3.0)"), ""),
            (&row, format!("{t} / (1e-200 * 1e-200)"), "!"),
            (&row, format!("(0.0 - {t}) ^ 0.5"), "!"),
            (&row, format!("({t} / 2.0) / ({t} - {t})"), "!"),
            // A count and a `+` fold of positives are non-zero.
            (&bag, "1.0 / cast[real] #b".to_string(), ""),
            (
                &bag,
                "1.0 / cast[real] (fold `+` (|_| 1) b.size)".to_string(),
                "",
            ),
            (
                &bag,
                "1.0 / cast[real] (fold `+` (|v| v) b.size)".to_string(),
                "!",
            ),
            (
                &bag,
                "1.0 / cast[real] (fold `+` (|_| 0) b.size)".to_string(),
                "!",
            ),
            // `^` with a `real` exponent: a non-negative base, and a non-zero
            // one unless the exponent is a non-negative literal.
            (&row, format!("({t} * {t}) ^ 0.5"), ""),
            (&row, format!("{t} ^ 0.5"), "!"),
            (&row, format!("({t} * {t}) ^ (0.0 - 0.5)"), "!"),
            (&row, "4.0 ^ (0.0 - 0.5)".to_string(), ""),
            (&row, format!("(({t} * {t}) / 2.0 + 1.0) ^ {t}"), "!"),
            // Non-negative survives `+`, `*`, `/`, `^`, and an `if` whose
            // branches agree; a difference has no fact.
            (&row, format!("({t} * {t} + 2.0 * ({t} * {t})) ^ 0.5"), ""),
            (&row, format!("(2.0 * {t} * {t}) ^ 0.5"), "!"),
            (&row, format!("({t} * {t} - 1.0) ^ 0.5"), "!"),
            (
                &row,
                format!("(if r.flag then 1.0 else {t} * {t}) ^ 0.5"),
                "",
            ),
            (&row, format!("(if r.flag then 1.0 else {t}) ^ 0.5"), "!"),
        ] {
            assert_eq!(markers(ctx, &src), (Real, want), "{src}");
        }
        // A unit is exactly one, and so are products, quotients, and integer
        // powers of units; a negative power of a dimensioned value needs a
        // non-zero base.
        for (src, want) in [
            ("1.0 / kelvin", ""),
            ("kelvin ^ -1", ""),
            ("1.0 / second ^ 2", ""),
            ("1.0 / (meter * second) ^ -2", ""),
            ("1.0 / (meter / second)", ""),
            ("1.0 / (2.0 * second)", ""),
            ("1.0 / (60.0 * second)", ""),
            ("r.temperature / (second - second)", "!"),
            ("1.0 / (1.0 * second)", ""),
            ("(r.kelvin_reading - r.kelvin_reading) ^ -1", "!"),
            ("r.kelvin_reading ^ 2", ""),
        ] {
            assert_eq!(markers(&row, src).1, want, "{src}");
        }
    }

    // ADR 0061.  `r.size` is an `int`, `r.temperature` a `real`, `r.peak`
    // a `real?`.

    #[test]
    fn math_functions_type_by_their_rows() {
        use ColumnType::{Bool, Int, Quantity, Real};
        let row = row_ctx();
        let length = Quantity(Dimension::base("length").unwrap());
        for (src, want) in [
            // Undefined is `!` unless a sign fact rules it out.
            ("math.sqrt r.temperature", (Real, "!")),
            ("math.sqrt (r.temperature * r.temperature)", (Real, "")),
            ("math.sqrt (math.abs r.temperature)", (Real, "")),
            ("math.sqrt r.peak", (Real, "?!")),
            ("math.ln r.temperature", (Real, "!")),
            ("math.ln 2.0", (Real, "")),
            ("math.div r.size r.size", (Int, "!")),
            ("math.div r.size 2", (Int, "")),
            ("math.mod r.size 7", (Int, "")),
            // Too large is plain (ADR 0060).
            ("math.exp r.temperature", (Real, "")),
            ("math.abs r.size", (Int, "")),
            // Dimensions follow the function.
            (
                "math.sqrt (r.temperature * r.temperature * meter * meter)",
                (length.clone(), ""),
            ),
            ("math.abs (r.temperature * meter)", (length.clone(), "")),
            ("math.sign (r.temperature * meter)", (Real, "")),
            (
                "math.close_abs (0.1 * meter) (r.temperature * meter) meter",
                (Bool, ""),
            ),
            ("math.close_rel 0.01 r.temperature 1.0", (Bool, "")),
            // Defined everywhere, so it adds nothing; markers lift.
            ("math.round 2 r.temperature", (Real, "")),
            ("math.round r.size r.peak", (Real, "?")),
            ("math.round_even (-1) r.temperature", (Real, "")),
            // The result facts: a root of a non-zero square is non-zero, an
            // `exp` may underflow to zero, and `mod` by a positive divisor
            // is non-negative.
            ("1.0 / math.sqrt 4.0", (Real, "")),
            ("1.0 / math.abs r.temperature", (Real, "!")),
            ("1.0 / math.exp r.temperature", (Real, "!")),
            ("math.sqrt (cast[real] (math.mod r.size 3))", (Real, "")),
            ("math.sqrt (cast[real] (math.mod r.size (-3)))", (Real, "!")),
        ] {
            assert_eq!(markers(&row, src), want, "{src}");
        }
        for (src, needle) in [
            (
                "math.sqrt (r.temperature * meter)",
                "every exponent must be even",
            ),
            ("math.sqrt r.size", "convert with `cast[real]`"),
            ("math.exp (r.temperature * meter)", "dimensionless"),
            ("math.div r.temperature 2.0", "takes two `int`s"),
            ("math.abs r.note", "`math.abs` takes"),
            ("math.round 2 (r.temperature * meter)", "divide by a unit"),
            ("math.round 2 r.size", "`math.round` takes"),
            ("math.round 2.0 r.temperature", "`math.round` takes"),
            (
                "math.round_even 2 (r.temperature * meter)",
                "divide by a unit",
            ),
        ] {
            let errs = ty_of(&row, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
        let errs = ty_of(&bag_ctx(), "math.sqrt b.temperature").expect_err("a bag");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("expects a single value")),
            "{errs:?}"
        );
    }

    // ADR 0061.  `r.at` is a `date`, `r.note` a `text?`, `r.size` an `int`.

    #[test]
    fn calendar_and_unicode_functions_type_by_their_signatures() {
        use ColumnType::{Bool, Date, DateTime, Instant, Int, Real, Text};
        let row = row_ctx();
        for (src, want) in [
            // ADR 0073: the clock's parts, its day, the day count, and the
            // zone crossings.  A literal zone settles the zone's failure,
            // and a fixed offset also a skipped or repeated reading.
            ("calendar.hour r.logged", (Int, "")),
            // Non-negative, so its root is plain.
            (
                "math.sqrt (cast[real] (calendar.minute r.logged))",
                (Real, ""),
            ),
            ("calendar.second r.cleared", (Int, "?")),
            ("calendar.date_of r.logged", (Date, "")),
            (
                "calendar.days_between r.at (calendar.date_of r.logged)",
                (Int, ""),
            ),
            ("calendar.date_in \"UTC\" r.started", (Date, "")),
            ("calendar.date_in r.note r.started", (Date, "?!")),
            (
                "calendar.datetime_in \"europe/berlin\" r.started",
                (DateTime, ""),
            ),
            (
                "calendar.datetime_in (unicode.trim \"UTC\") r.started",
                (DateTime, "!"),
            ),
            ("calendar.instant_in \"UTC\" r.logged", (Instant, "")),
            ("calendar.instant_in \"Etc/GMT+3\" r.logged", (Instant, "")),
            (
                "calendar.instant_in \"Europe/Berlin\" r.logged",
                (Instant, "!"),
            ),
            ("calendar.instant_in \"UTC\" r.cleared", (Instant, "?")),
            ("calendar.year r.at", (Int, "")),
            ("calendar.weekday r.at", (Int, "")),
            ("calendar.day_of_year r.at", (Int, "")),
            ("calendar.add_days r.size r.at", (Date, "")),
            ("calendar.add_months 1 r.at", (Date, "")),
            // A month is at least 1, so it divides plainly.
            ("1.0 / cast[real] (calendar.month r.at)", (Real, "")),
            // Markers lift.
            ("unicode.lower r.note", (Text, "?")),
            ("unicode.contains \"x\" r.note", (Bool, "?")),
            ("unicode.byte_length r.note", (Int, "?")),
            ("unicode.trim (unicode.upper \"a\")", (Text, "")),
        ] {
            assert_eq!(markers(&row, src), want, "{src}");
        }
        for (src, needle) in [
            (
                "calendar.year r.size",
                "`calendar.year` takes `date`, found `int`",
            ),
            (
                "calendar.date_in \"UTC\" r.at",
                "takes `text` and `instant`",
            ),
            ("unicode.lower r.size", "`unicode.lower` takes `text`"),
            // ADR 0073: each wrong temporal domain names the conversion.
            ("calendar.hour r.started", "calendar.datetime_in \"UTC\""),
            ("calendar.hour r.at", "a `datetime` does"),
            ("calendar.year r.logged", "calendar.date_of"),
            ("calendar.month r.started", "calendar.date_in"),
            ("calendar.days_between r.at r.logged", "calendar.date_of"),
            (
                "calendar.instant_in \"UTC\" r.started",
                "takes `text` and `datetime`",
            ),
            (
                "calendar.datetime_in \"UTC\" r.logged",
                "takes `text` and `instant`",
            ),
            // A literal zone is checked against the bundled database.
            (
                "calendar.date_in \"Europe/Berln\" r.started",
                "Europe/Berlin",
            ),
            (
                "calendar.instant_in \"Mars/Olympus\" r.logged",
                "not a time zone",
            ),
            // Comparing across temporal domains names the conversion.
            ("r.logged < r.started", "calendar.instant_in"),
            ("r.logged == r.at", "calendar.date_of"),
            ("r.at == r.started", "calendar.date_in"),
        ] {
            let errs = ty_of(&row, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
    }

    // ADR 0060.  `r.size` is an `int`, `r.peak` a `real?`.

    #[test]
    fn try_marks_its_argument_as_failing() {
        use ColumnType::{Int, Real};
        let row = row_ctx();
        for (src, want) in [
            ("try (r.size * r.size)", (Int, "!")),
            ("try r.peak", (Real, "?!")),
            ("try (cast[int!, exact] r.temperature)", (Int, "!")),
            ("try (r.size * r.size) !! 0", (Int, "")),
        ] {
            assert_eq!(markers(&row, src), want, "{src}");
        }
        // Only a single value can fail.
        let errs = ty_of(&bag_ctx(), "try b.size").expect_err("a bag");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("`try` expects a single value")),
            "{errs:?}"
        );
    }

    // ADR 0059.  `r.peak` is a `real?` and `r.note` a `text?`.

    #[test]
    fn a_state_test_narrows_the_branch_it_guards() {
        use ColumnType::{Int, Real};
        let ctx = row_ctx();
        let both = "cast[int!, exact] r.peak";
        for (src, want) in [
            // Decisions 2 and 3: the guarded branch loses the marker.
            ("if r.peak is missing then 0.0 else r.peak", (Real, "")),
            (
                "if not (r.peak is missing) then r.peak else 0.0",
                (Real, ""),
            ),
            (
                "if not (r.peak is missing) and not (r.note is missing) \
                 then r.peak else 0.0",
                (Real, ""),
            ),
            (
                "if r.note is missing or r.peak is missing then 0.0 else r.peak",
                (Real, ""),
            ),
            ("if r.peak is missing then r.peak else 0.0", (Real, "?")),
            (
                "if r.peak is missing or r.flag then 0.0 else r.peak",
                (Real, ""),
            ),
            // Only the facts a condition establishes: neither side of an
            // `or` holds where it is true, nor of an `and` where it is false.
            (
                "if r.peak is missing or r.flag then r.peak else 0.0",
                (Real, "?"),
            ),
            (
                "if not (r.peak is missing) and r.flag then 0.0 else r.peak",
                (Real, "?"),
            ),
            // `?? false` makes its true branch see every path present
            // (ADR 0077 decision 5); its false branch learns nothing.
            (
                "if (r.peak > 0.0) ?? false then r.peak else 0.0",
                (Real, ""),
            ),
            (
                "if (r.peak > 0.0) ?? false then 0.0 else r.peak",
                (Real, "?"),
            ),
            ("if (r.peak > 0.0) ?? true then 0.0 else r.peak", (Real, "")),
            (
                "if (r.peak > 0.0) ?? true then r.peak else 0.0",
                (Real, "?"),
            ),
            (
                "if (r.peak + 1.0 > 0.0 and r.flag) ?? false then r.peak else 0.0",
                (Real, ""),
            ),
            // A discharge inside the condition hides its operand.
            (
                "if ((r.peak ?? r.peak) > 0.0) ?? false then r.peak else 0.0",
                (Real, "?"),
            ),
            // A computed expression has no path to narrow.
            (
                "if (r.peak + 1.0) is missing then 0.0 else r.peak",
                (Real, "?"),
            ),
            // Each test removes its own marker.
            (
                &format!("if ({both}) is missing then 0 else {both}"),
                (Int, "?!"),
            ),
            ("if r.peak is invalid then 0.0 else r.peak", (Real, "?")),
        ] {
            assert_eq!(markers(&ctx, src), want, "{src}");
        }
        // A narrowed value meets a decision boundary.
        ty_of(
            &ctx,
            "if r.peak is missing then 0 else if r.peak > 1.0 then 1 else 2",
        )
        .expect("narrowed comparison is a total condition");
    }

    // ADR 0077.  `r.temperature` is a `real` with no facts, `r.size` an
    // `int`, `r.peak` a `real?`.

    #[test]
    fn a_comparison_guard_gives_its_branches_sign_facts() {
        let ctx = row_ctx();
        let t = "r.temperature";
        for (src, want) in [
            // Decision 1: each row, read in either operand order.
            (format!("if {t} > 0.0 then 1.0 / {t} else 0.0"), ""),
            (format!("if 0.0 < {t} then 1.0 / {t} else 0.0"), ""),
            (format!("if {t} > 0.0 then {t} ^ 0.5 else 0.0"), ""),
            (format!("if {t} >= 0.0 then 1.0 / {t} else 0.0"), "!"),
            (format!("if {t} >= 0.0 then math.sqrt {t} else 0.0"), ""),
            (format!("if {t} >= 1.0 then math.ln {t} else 0.0"), ""),
            (format!("if {t} < 0.0 then 1.0 / {t} else 0.0"), ""),
            (format!("if {t} <= -1.0 then 1.0 / {t} else 0.0"), ""),
            (format!("if {t} <= 0.0 then 1.0 / {t} else 0.0"), "!"),
            (format!("if {t} < 2.0 then 1.0 / {t} else 0.0"), "!"),
            // Where a comparison is false, its converse holds.
            (format!("if {t} < 0.0 then 0.0 else math.sqrt {t}"), ""),
            (format!("if {t} <= 0.0 then 0.0 else 1.0 / {t}"), ""),
            (format!("if {t} >= 0.0 then 0.0 else 1.0 / {t}"), ""),
            (format!("if {t} > 0.0 then 0.0 else 1.0 / {t}"), "!"),
            // `int` equality.
            ("if r.size != 0 then 1.0 / r.size else 0.0".to_string(), ""),
            ("if r.size == 0 then 0.0 else 1.0 / r.size".to_string(), ""),
            ("if r.size == 2 then 1.0 / r.size else 0.0".to_string(), ""),
            ("if r.size == 0 then 1.0 / r.size else 0.0".to_string(), "!"),
            // Decision 2: connectives, and the facts both sides share.
            (
                format!("if {t} < 0.0 or {t} > 0.0 then 1.0 / {t} else 0.0"),
                "",
            ),
            (
                format!("if {t} > 0.0 or r.flag then 1.0 / {t} else 0.0"),
                "!",
            ),
            (
                format!("if r.flag and {t} > 0.0 then 1.0 / {t} else 0.0"),
                "",
            ),
            (
                format!("if not ({t} <= 0.0 or r.flag) then 1.0 / {t} else 0.0"),
                "",
            ),
            (
                format!("if {t} >= 1.0 and r.flag then 0.0 else 1.0 / {t}"),
                "!",
            ),
            // A fact stays in its branch: a binding made before the guard
            // keeps its type, one made inside sees the fact, and a computed
            // expression is not a path.
            (
                format!("{{ let inv = 1.0 / {t}; if {t} > 0.0 then inv else 0.0 }}"),
                "!",
            ),
            (
                format!("if {t} > 0.0 then {{ let inv = 1.0 / {t}; inv }} else 0.0"),
                "",
            ),
            (
                format!("{{ let d = {t} - 1.0; if d > 0.0 then 1.0 / d else 0.0 }}"),
                "",
            ),
            (
                format!("if {t} - 1.0 > 0.0 then 1.0 / ({t} - 1.0) else 0.0"),
                "!",
            ),
            // Decision 4: a narrowed path, then a guard on its value.
            (
                "if r.peak is missing then 0.0 \
                 else if r.peak > 0.0 then 1.0 / r.peak else 0.0"
                    .to_string(),
                "",
            ),
            // Decision 5: a defaulted condition.
            (
                "if (r.peak > 0.0) ?? false then 1.0 / r.peak else 0.0".to_string(),
                "",
            ),
            (
                "if (r.peak <= 0.0) ?? true then 0.0 else 1.0 / r.peak".to_string(),
                "",
            ),
            // A dimensioned path against a dimensioned zero.
            (
                "if r.kelvin_reading > 0.0 * kelvin then 1.0 / r.kelvin_reading \
                 else 1.0 / kelvin"
                    .to_string(),
                "",
            ),
        ] {
            assert_eq!(markers(&ctx, &src).1, want, "{src}");
        }
        // `math.div` and `math.mod` take the same facts on an `int`.
        assert_eq!(
            markers(&ctx, "if r.size > 0 then math.mod 7 r.size else 0"),
            (ColumnType::Int, "")
        );
    }

    #[test]
    fn a_failure_is_rejected_at_every_decision_and_untyped_literal() {
        let row = row_ctx();
        let bag = bag_ctx();
        let failing = "cast[int!, exact] r.temperature";
        for (ctx, src, needle) in [
            // Decision 5: the condition of an `if`.
            (
                &row,
                format!("if {failing} > 2 then 1 else 0"),
                "`!! true` or `!! false`",
            ),
            // The value of a fold and of a scan, and an order key.
            (
                &bag,
                "fold `+` (|v| cast[int!, exact] v) b.temperature".to_string(),
                "discharge it with `!!`",
            ),
            (
                &bag,
                "bag.sum (cast[int!, exact] b.temperature)".to_string(),
                "discharge it with `!!`",
            ),
            (
                &bag,
                "scan `+` (|r| r.size) (|r| cast[int!, exact] r.temperature) b".to_string(),
                "order key may produce an invalid value",
            ),
            (
                &bag,
                "3 in cast[int!, exact] b.temperature".to_string(),
                "none may be invalid",
            ),
            // Decision 3: the default has the left operand's type.
            (&row, format!("{failing} !! 0.0"), "same type"),
            (
                &row,
                format!("{failing} !! invalid \"x\""),
                "discharges nothing",
            ),
            (&row, "r.peak ?? missing".to_string(), "discharges nothing"),
            // ADR 0077 decision 2: `and` is strict, so its right side
            // gets no fact from its left.
            (
                &row,
                "if r.temperature > 0.0 and 1.0 / r.temperature > 1.0 then 1 else 0".to_string(),
                "`!! true` or `!! false`",
            ),
            // ADR 0077 decision 6: a discharge with nothing to remove.
            (
                &row,
                "r.size !! 0".to_string(),
                "`!!` has nothing to remove",
            ),
            (
                &row,
                "r.size ?? 0".to_string(),
                "`??` has nothing to remove",
            ),
            (&row, "r.peak !! missing".to_string(), "cannot be invalid"),
            (
                &row,
                "(r.size > 0) ?? false".to_string(),
                "cannot be missing",
            ),
            // A lambda is checked where it is written, even when a module
            // function applies it.
            (
                &bag,
                "bag.count_if (|v| v ?? false) b.flag".to_string(),
                "`??` has nothing to remove",
            ),
            (
                &row,
                "if r.temperature > 0.0 then 1.0 / r.temperature !! 0.0 else 0.0".to_string(),
                "`!!` has nothing to remove",
            ),
            (
                &row,
                "if r.peak is missing then 0.0 else r.peak ?? 0.0".to_string(),
                "`??` has nothing to remove",
            ),
            // Decision 9: a literal needs a position that types it.
            (&row, "invalid \"x\"".to_string(), "has no type here"),
            (&row, "missing + 1".to_string(), "has no type here"),
            (&row, "invalid \"x\" !! 0".to_string(), "has no type here"),
            (
                &row,
                "if r.flag then missing else invalid \"flagged\"".to_string(),
                "has no type here",
            ),
            (
                &row,
                "if r.flag then invalid \"flagged\" else r".to_string(),
                "stands for a single value",
            ),
        ] {
            let errs = ty_of(ctx, &src).expect_err(&src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {errs:?}"
            );
        }
    }

    // ADR 0018: in the value layer too, `x |> op` and `op x` are one application,
    // checked identically over the built-in operations
    // (`docs/toolkit/01-application-checking.md`).

    #[test]
    fn application_equals_pipe_for_aggregate() {
        // ADR 0018 holds for a *qualified* head too: the module member is the
        // operation and the piped input is its trailing argument.
        let ctx = bag_ctx();
        assert_eq!(
            ty_of(&ctx, "bag.sum b.temperature"),
            ty_of(&ctx, "b.temperature |> bag.sum"),
        );
        // And for the primitive it is derived from.
        assert_eq!(
            ty_of(&ctx, "fold `+` (|v| v) b.temperature"),
            ty_of(&ctx, "b.temperature |> fold `+` (|v| v)"),
        );
    }

    // ADR 0057: `format` with one anonymous placeholder.  The template's
    // grammar and the spec table are pinned in `mensura_syntax::formatting`.

    #[test]
    fn format_is_a_text_that_lifts_its_value_markers() {
        use ColumnType::Text;
        let ctx = row_ctx();
        for (src, want) in [
            ("format \"{}\" r.size", (Text, "")),
            ("format \"{:+}\" r.size", (Text, "")),
            ("format \"{:.2f} USD\" r.temperature", (Text, "")),
            ("format \"{:%d/%m/%Y}\" r.at", (Text, "")),
            ("format \"{:%H:%M%z}\" r.started", (Text, "")),
            ("format \"{}\" r.status", (Text, "")),
            ("format \"{}\" r.flag", (Text, "")),
            ("format \"{}\" r.note", (Text, "?")),
            ("format \"{:.1e}\" r.peak", (Text, "?")),
            ("format \"{}\" (cast[int!, exact] r.peak)", (Text, "?!")),
            ("format \"{} K\" (r.kelvin_reading / kelvin)", (Text, "")),
            // The named form joins its fields' markers; fields the
            // template does not name are not read.
            ("format \"{.size} at {.temperature:.1f}\" r", (Text, "")),
            ("format \"{.status}: {.note}\" r", (Text, "?")),
            ("format \"{.at:%d/%m/%Y}\" r", (Text, "")),
            ("format \"{.note}, {.peak:.1f}\" r", (Text, "?")),
            (
                "format \"{.b}/{.a}\" (parse[.a: int!, .b: int!] \"{.a} {.b}\" k.machine)",
                (Text, "!"),
            ),
        ] {
            assert_eq!(markers(&ctx, src), want, "{src}");
        }
        assert_eq!(
            ty_of(&ctx, "format \"{:4}\" r.size"),
            ty_of(&ctx, "r.size |> format \"{:4}\"")
        );
    }

    #[test]
    fn format_rejects_what_its_template_does_not_fit() {
        let row = row_ctx();
        let bag = bag_ctx();
        for (ctx, src, needle) in [
            (&row, "format", "needs a template and a value"),
            (&row, "format \"{}\"", "needs the value"),
            (&row, "format \"{}\" r.size r.size", "takes one value"),
            (&row, "format r.note r.size", "a string literal"),
            (&row, "format \"{} and {}\" r.size", "2 placeholders"),
            // The named form (decisions 1 and 2) writes a record's fields.
            (&row, "format \"{.size}\" r.size", "the fields of a record"),
            (&bag, "format \"{.size}\" b", "the fields of a record"),
            (&row, "format \"{.nope}\" r", "no field `.nope`"),
            (&row, "format \"{.size}\" r r", "takes one record"),
            (&row, "format \"{.size}\"", "needs the record"),
            (
                &row,
                "format \"{.kelvin_reading} K\" r",
                "divide it by a unit",
            ),
            (&row, "format \"{.size:.2f}\" r", "`cast[real]`"),
            (&row, "format \"{.size}{.temperature}\" r", "adjacent"),
            (&row, "format \"{.note}{.size}\" r", "adjacent"),
            (&row, "format \"{.size} {.size:+}\" r", "occurs twice"),
            (&row, "format \"{} {.size}\" r", "mixes"),
            (&row, "format \"{:.2f}\" r.size", "`cast[real]`"),
            (&row, "format \"{:+}\" r.note", "takes no spec"),
            (&row, "format \"{:%Y-%m-%d %H:%M}\" r.started", "needs `%z`"),
            (
                &row,
                "format \"{}\" r.kelvin_reading",
                "divide it by a unit",
            ),
            (&bag, "format \"{}\" b.size", "a single value"),
        ] {
            let errs = ty_of(ctx, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {errs:?}"
            );
        }
    }

    // ADR 0068: `parse[T!]` with one anonymous placeholder.  The reading
    // languages and the templates `parse` rejects are pinned in
    // `mensura_syntax::formatting`.

    #[test]
    fn parse_is_its_bracket_type_failed_and_lifts_the_input_markers() {
        use ColumnType::{Bool, Date, Instant, Int, Real, Text};
        let ctx = row_ctx();
        let status = markers(&ctx, "r.status").0;
        for (src, want) in [
            ("parse[int!] \"{}\" k.machine", (Int, "!")),
            ("parse[int!] \"{:,}\" k.machine", (Int, "!")),
            ("parse[real!] \"{:.2f} USD\" k.machine", (Real, "!")),
            ("parse[bool!] \"{}\" k.machine", (Bool, "!")),
            ("parse[date!] \"{:%d/%m/%Y}\" k.machine", (Date, "!")),
            (
                "parse[instant!] \"{:%Y-%m-%d %H:%M%z}\" k.machine",
                (Instant, "!"),
            ),
            ("parse[text!] \"id-{}\" k.machine", (Text, "!")),
            ("parse[int!] \"{}\" r.note", (Int, "?!")),
            ("parse[int!] \"{}\" (format \"{}\" r.size)", (Int, "!")),
        ] {
            assert_eq!(markers(&ctx, src), want, "{src}");
        }
        assert_eq!(
            markers(&ctx, "parse[Status!] \"[{}]\" k.machine"),
            (status, "!")
        );
        assert_eq!(
            ty_of(&ctx, "parse[int!] \"{}\" k.machine"),
            ty_of(&ctx, "k.machine |> parse[int!] \"{}\"")
        );
    }

    #[test]
    fn record_parse_is_a_record_of_failed_fields() {
        // ADR 0057 decision 2: every field is `F!`, and the record itself
        // carries no marker.  The entries may come in any order.
        use ColumnType::{Date, Int, Real, Text};
        let ctx = row_ctx();
        let status = markers(&ctx, "r.status").0;
        let p = "parse[.qty: int!, .price: real!, .on: date!, .s: Status!, .who: text!] \
                 \"{.who}: {.price:.2f} x {.qty} on {.on:%d/%m/%Y} [{.s}]\" k.machine";
        for (field, want) in [
            ("qty", (Int, "!")),
            ("price", (Real, "!")),
            ("on", (Date, "!")),
            ("s", (status, "!")),
            ("who", (Text, "!")),
        ] {
            assert_eq!(markers(&ctx, &format!("({p}).{field}")), want, "{field}");
        }
        let Ok(Ty::Record(fields)) = ty_of(&ctx, p) else {
            panic!("a record");
        };
        assert_eq!(fields.len(), 5);
        assert_eq!(
            ty_of(&ctx, "parse[.a: int!] \"<{.a}>\" k.machine"),
            ty_of(&ctx, "k.machine |> parse[.a: int!] \"<{.a}>\"")
        );
    }

    #[test]
    fn parse_rejects_what_its_bracket_or_template_does_not_fit() {
        let row = row_ctx();
        let bag = bag_ctx();
        for (ctx, src, needle) in [
            (&row, "parse \"{}\" k.machine", "in brackets"),
            (&row, "parse[int] \"{}\" k.machine", "write `parse[int!]`"),
            (&row, "parse[int?!] \"{}\" k.machine", "takes no `?`"),
            (
                &row,
                "parse[int!, exact] \"{}\" k.machine",
                "one result type",
            ),
            (&row, "parse[length[real]!] \"{}\" k.machine", "multiply it"),
            (
                &row,
                "parse[Nope!] \"{}\" k.machine",
                "`Nope` is none of them",
            ),
            (&row, "parse[int!] \"{}\"", "a template and the text"),
            (
                &row,
                "parse[int!] \"{}\" k.machine k.machine",
                "reads one text",
            ),
            (&row, "parse[int!] r.note k.machine", "a string literal"),
            (&row, "parse[int!] \"{} {}\" k.machine", "2 placeholders"),
            (&row, "parse[int!] \"{:.2f}\" k.machine", "`cast[real]`"),
            (&row, "parse[Status!] \"{:5}\" k.machine", "takes no spec"),
            (&row, "parse[int!] \"{}\" r.size", "reads a `text`"),
            (
                &row,
                "parse[real!] \"{}.\" k.machine",
                "cannot read this template back",
            ),
            (
                &row,
                "parse[instant!] \"{:%H:%M%z}\" k.machine",
                "which one it is",
            ),
            // ADR 0073: a wall clock reads with no offset, and its pattern
            // says which reading it is.
            (
                &row,
                "parse[datetime!] \"{:%Y-%m-%d %H:%M%z}\" k.machine",
                "read an `instant`",
            ),
            (
                &row,
                "parse[datetime!] \"{:%H:%M}\" k.machine",
                "which one it is",
            ),
            (
                &row,
                "parse[date!] \"{:%Y-%m}\" k.machine",
                "which date it is",
            ),
            (&bag, "parse[int!] \"{}\" b.note", "reads a `text`"),
            // The record form (decisions 2 and 3).
            (
                &row,
                "parse[.a: int!, int!] \"{.a}\" k.machine",
                "never both",
            ),
            (
                &row,
                "parse[.a: int!, .a: real!] \"{.a}\" k.machine",
                "listed twice",
            ),
            (
                &row,
                "parse[.a: int] \"{.a}\" k.machine",
                "write `.a: int!`",
            ),
            (&row, "parse[.a: int?!] \"{.a}\" k.machine", "takes no `?`"),
            (
                &row,
                "parse[.a: length[real]!] \"{.a}\" k.machine",
                "multiply it",
            ),
            (
                &row,
                "parse[.a: Nope!] \"{.a}\" k.machine",
                "`Nope` is none of them",
            ),
            (
                &row,
                "parse[.a: int!] \"{}\" k.machine",
                "the bracket lists fields",
            ),
            (
                &row,
                "parse[int!] \"{.a}\" k.machine",
                "the template names its fields",
            ),
            (
                &row,
                "parse[.a: int!] \"{.a} {.b}\" k.machine",
                "`.b` has no entry",
            ),
            (
                &row,
                "parse[.a: int!, .b: int!] \"{.a}\" k.machine",
                "`.b` is not in the template",
            ),
            (
                &row,
                "parse[.a: int!, .b: int!] \"{.a}{.b}\" k.machine",
                "adjacent",
            ),
            (
                &row,
                "parse[.a: text!, .b: int!] \"{.a}{.b}\" k.machine",
                "adjacent",
            ),
            (
                &row,
                "parse[.a: int!, .b: int!] \"{.a} {.a}\" k.machine",
                "occurs twice",
            ),
            (
                &row,
                "parse[.a: real!, .b: int!] \"{.a}.{.b}\" k.machine",
                "cannot read this template back",
            ),
            (
                &row,
                "parse[.a: int!, .b: int!] \"{.a} {.b}5\" k.machine",
                "cannot read this template back",
            ),
            (
                &row,
                "parse[.a: instant!] \"at {.a:%H:%M%z}\" k.machine",
                "which one it is",
            ),
            (
                &row,
                "parse[.a: Status!] \"{.a:5}\" k.machine",
                "takes no spec",
            ),
            (&row, "parse[.a: int!] \"{.a}\" r.size", "reads a `text`"),
            (
                &row,
                "parse[.a: int!] \"{.a}\" r.note",
                "reads a total `text`",
            ),
            (
                &row,
                "parse[.a: int!] \"{.a}\" (parse[text!] \"{}\" k.machine)",
                "reads a total `text`",
            ),
            (
                &row,
                "cast[.a: real] r.size",
                "the record form of `parse` only",
            ),
        ] {
            let errs = ty_of(ctx, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {errs:?}"
            );
        }
    }

    #[test]
    fn application_equals_pipe_for_cast() {
        let ctx = row_ctx();
        assert_eq!(
            ty_of(&ctx, "cast[real] r.size"),
            ty_of(&ctx, "r.size |> cast[real]")
        );
        assert_eq!(
            ty_of(&ctx, "cast[int, round] r.temperature"),
            ty_of(&ctx, "r.temperature |> cast[int, round]")
        );
    }

    #[test]
    fn an_application_says_what_cannot_be_applied() {
        // `r.size` is an `int`.
        let row = row_ctx();
        for (src, needle) in [
            ("row_count r.size", "unknown function `row_count`"),
            ("row_count 1 2", "unknown function `row_count`"),
            // A bundled module's member written unqualified names its module.
            ("abs r.temperature", "did you mean `math.abs`?"),
            ("r.size 1", "only a function named by `let` or a module"),
            ("(1, 2) == 1", "a tuple is not a single value"),
        ] {
            let errs = ty_of(&row, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
    }

    // ADR 0072: a block is its result, with bindings that hold values only.
    #[test]
    fn a_value_block_types_as_its_result() {
        let row = row_ctx();
        assert_eq!(
            ty_of(&row, "{ let t = r.temperature; let u = t * 2.0; u + 1.0 }"),
            ty_of(&row, "r.temperature * 2.0 + 1.0")
        );
        // A binding is a path, so a state test on it narrows its branch.
        assert_eq!(
            ty_of(&row, "{ let p = r.peak; if p is missing then 0.0 else p }"),
            ty_of(&row, "r.temperature")
        );
        // An ascription may widen the markers.
        assert!(ty_of(&row, "{ let t: real? = r.temperature; t ?? 0.0 }").is_ok());
    }

    #[test]
    fn a_value_block_rejects_what_it_cannot_bind() {
        let row = row_ctx();
        for (src, needle) in [
            (
                "{ let c = r.size }",
                "a block ends in its result expression",
            ),
            // A forgotten `;` lets the result line run on as an argument.
            ("{\n  let c = r.size\n  (c) }", "expected `;` after this"),
            ("{ r.size; r.size }", "only the final expression of a block"),
            ("{ let p = (.a = 1); p.a }", "a record is built only where"),
            (
                "{ let q = (1, 2); r.size }",
                "a collection is built only where",
            ),
            (
                "{ let f = |x| x; f 1 }",
                "a function is named only at the top level",
            ),
            (
                "{ let s = bag.sum; r.size }",
                "a function is named only at the top level",
            ),
            ("{ let (a, b) = r.size; a }", "`let (a, b)` destructures"),
            (
                "{ assert r.size > 0; r.size }",
                "an `assert` is not allowed",
            ),
            ("{ let a = c; let c = 1; a }", "unknown name `c`"),
            (
                "{ let t: int = r.temperature; t }",
                "declared `int` but its value is",
            ),
            (
                "{ let t: real = r.peak; t }",
                "declared `real` but its value is",
            ),
        ] {
            let errs = ty_of(&row, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
    }

    #[test]
    fn a_failed_block_let_fails_its_readers_silently() {
        // The failed `let` is the only error: a later `let` reading it,
        // directly or through another, is not an unknown name.  A rebinding
        // that types clears the failure.
        let row = row_ctx();
        for (src, count) in [
            ("{ let a = r.ghost; let b = a + 1; let c = b; c }", 1),
            ("{ let a = r.ghost; let b = r.alsoghost; a + b }", 2),
            ("{ let a = r.ghost; let a = r.size; let b = a; b }", 1),
        ] {
            let errs = ty_of(&row, src).expect_err(src);
            assert_eq!(errs.len(), count, "{src}: {errs:?}");
        }
    }

    #[test]
    fn pipe_to_a_non_builtin_is_rejected() {
        // The value layer does not (yet) admit general application; piping into a
        // non-builtin is an error, mirroring the bare form (ADR 0018 open
        // question 2).
        let ctx = bag_ctx();
        assert!(ty_of(&ctx, "b.temperature |> bogus").is_err());
        assert!(ty_of(&ctx, "bogus b.temperature").is_err());
    }

    // ADR 0026 (`11-physical-units.md`): dimensional arithmetic over the
    // intrinsic base units and dimensioned columns.

    fn quantity(dim: &str) -> ColumnType {
        ColumnType::Quantity(Dimension::base(dim).unwrap())
    }

    #[test]
    fn dimensional_arithmetic_follows_the_group() {
        let ctx = row_ctx();
        // The intrinsics are ambient dimensioned values of magnitude one.
        assert_eq!(ty_of(&ctx, "kelvin"), Ok(total(quantity("temperature"))));
        // Scaling by a bare real keeps the dimension (real is the identity).
        assert_eq!(
            ty_of(&ctx, "350.0 * kelvin"),
            Ok(total(quantity("temperature")))
        );
        // `9.8 * meter / second^2` is an acceleration.
        let accel = Dimension::base("length").unwrap() / Dimension::base("time").unwrap().pow(2);
        assert_eq!(
            ty_of(&ctx, "9.8 * meter / second^2"),
            Ok(total(ColumnType::Quantity(accel)))
        );
        // A same-dimension ratio cancels to bare `real`.
        assert_eq!(ty_of(&ctx, "meter / meter"), Ok(total(ColumnType::Real)));
        // `+` requires equal dimensions, and bare `real` is a different
        // dimension (the identity) from `length`.
        let errs = ty_of(&ctx, "meter + second").expect_err("dimension mismatch");
        assert!(errs[0].message.contains("same type"));
        assert!(ty_of(&ctx, "meter + 1.0").is_err());
        // An integer literal reads as a bare `real` (ADR 0074 decision 1),
        // so it scales a quantity and does not add to one.
        assert_eq!(ty_of(&ctx, "2 * meter"), Ok(total(quantity("length"))));
        assert!(ty_of(&ctx, "meter + 1").is_err());
        // Negation preserves the dimension.
        assert_eq!(ty_of(&ctx, "-kelvin"), Ok(total(quantity("temperature"))));
    }

    #[test]
    fn dimensioned_pow_takes_an_integer_literal() {
        let ctx = row_ctx();
        // `^ 0` cancels to bare `real`; a negative literal is allowed.
        assert_eq!(ty_of(&ctx, "second ^ 0"), Ok(total(ColumnType::Real)));
        let hz = Dimension::base("time").unwrap().pow(-1);
        assert_eq!(
            ty_of(&ctx, "second ^ -1"),
            Ok(total(ColumnType::Quantity(hz)))
        );
        let errs = ty_of(&ctx, "second ^ 2.0").expect_err("non-literal exponent");
        assert!(errs[0].message.contains("integer literal"));
        // Dimensionless bases keep the status quo: `real ^ int` stays
        // rejected (`11-physical-units.md`).
        assert!(ty_of(&ctx, "3.0 ^ 2").is_err());
        assert_eq!(ty_of(&ctx, "2 ^ 3"), Ok(total(ColumnType::Int)));
    }

    #[test]
    fn dimensions_gate_comparison_and_equality() {
        let ctx = row_ctx();
        // Same dimension: orderable.
        assert_eq!(
            ty_of(&ctx, "r.kelvin_reading > kelvin"),
            Ok(total(ColumnType::Bool))
        );
        // Cross-dimension comparison is a mismatch.
        assert!(ty_of(&ctx, "meter < second").is_err());
        assert!(ty_of(&ctx, "r.kelvin_reading > 30.0").is_err());
        // Equality stays undefined on any real-backed domain, and the
        // diagnostic renders the dimensioned type.
        let errs = ty_of(&ctx, "kelvin == kelvin").expect_err("real-backed equality");
        assert!(errs[0].message.contains("temperature[real]"));
    }

    #[test]
    fn aggregates_preserve_the_dimension() {
        let ctx = bag_ctx();
        assert_eq!(
            ty_of(&ctx, "bag.max b.kelvin_reading"),
            Ok(total(quantity("temperature")))
        );
        assert_eq!(
            ty_of(&ctx, "bag.sum b.kelvin_reading"),
            Ok(total(quantity("temperature")))
        );
        // A mean-style ratio: dimensioned sum over a dimensionless count.
        assert_eq!(
            ty_of(&ctx, "bag.sum b.kelvin_reading / cast[real] #b"),
            Ok(total(quantity("temperature")))
        );
    }

    #[test]
    fn lambda_parameters_shadow_intrinsics() {
        // A pre-existing lambda parameter named like an intrinsic keeps
        // working: parameters bind after the ambient names.
        let ctx = Context::row(&intrinsics(), "k", "meter", &sample_table());
        assert_eq!(
            ty_of(&ctx, "meter.temperature"),
            Ok(total(ColumnType::Real))
        );
    }
}
