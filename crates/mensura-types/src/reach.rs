//! Reach (ADR 0048): what a table's *values* were computed from, at the
//! granularity of splits.
//!
//! Lineage ([`crate::table::Lineage`]) answers "can these two tables share a
//! key" and is correctly dropped at `demote`.  Reach answers "can this
//! table's values depend on that side's rows" and must survive `demote`,
//! which is how a statistic fitted on `train` stays confined to `train`.
//! The two facts are complementary: the "join back a whole-table
//! statistic" leak is disjoint and not confined.
//!
//! The fact has three parts (ADR 0048 decision 1): the **roots** a table
//! reads, the **sides touched** at each split whose input shares a root
//! with it, and the **cross-row groups** of every lookup whose right table
//! shares a root with its left.  Two auxiliary facts serve the rules: the
//! **gather grade** a statistic built by `demote` carries, and the set of
//! key fields still **intact** from a root, which is what lets alignment
//! compare fields by name soundly (decision 3, "Field identity").
//!
//! Reach changes no runtime behavior.  Nothing demands it yet: the M6
//! learning operations will (decision 4).

use std::collections::{BTreeMap, BTreeSet};

use mensura_syntax::{Block, Expr, ExprKind, RecordItem, Span, Stmt};

use crate::table::{Side, SplitId};

/// The sides of one split a table's values depend on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Touched {
    Left,
    Right,
    Both,
}

impl Touched {
    fn of(side: Side) -> Touched {
        match side {
            Side::Left => Touched::Left,
            Side::Right => Touched::Right,
        }
    }

    fn union(self, other: Touched) -> Touched {
        if self == other { self } else { Touched::Both }
    }

    /// The single side this is, if it is one.
    pub fn side(self) -> Option<Side> {
        match self {
            Touched::Left => Some(Side::Left),
            Touched::Right => Some(Side::Right),
            Touched::Both => None,
        }
    }
}

/// What a table records about one split upstream of its values: the
/// split's own facts, the same in every table that mentions it, and the
/// sides this table touches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitReach {
    /// The roots of the split's input.
    pub roots: BTreeSet<String>,
    /// The key fields the split's predicate reads (over-approximated).
    pub reads: BTreeSet<String>,
    pub touched: Touched,
    /// The side every row of this table lies on, read through `reads`
    /// while those fields stay intact (`OnSide` in
    /// `formal/Mensura/ReachFields.lean`), or `None`.  A split reading only
    /// intact fields establishes it on each side; only the row providers
    /// keep it, so a union of the two sides, or with a table that does not
    /// carry the same side, loses it.  It is independent of `touched`: a
    /// test table that looks up a training statistic touches both sides
    /// and still has every row on the test side.  The aligned case of the
    /// upstream rule needs it on the side touched.  Unary stages never
    /// clear it, so it also names the part a view's rows come from, read
    /// without the field condition: the part a view is confined to when it
    /// names none, and the one a view `in` a part must have (ADR 0050).
    pub supported: Option<Side>,
    /// The stage that first made this table touch both sides, for the
    /// diagnostic of a view's confinement (ADR 0050).  Set by the checker
    /// where `touched` becomes `Both`; carries no meaning for the rules.
    pub widened: Option<Span>,
}

impl Reach {
    /// Record `span` as the stage that widened every split this table now
    /// touches on both sides without a recorded cause.
    pub fn mark_widened(&mut self, span: Span) {
        for s in self.splits.values_mut() {
            if s.touched == Touched::Both && s.widened.is_none() {
                s.widened = Some(span);
            }
        }
    }
}

/// One cross-row group: the key fields of the left table along which a
/// self-derived lookup's right table gathered its values, or `Opaque`
/// when no such fields are established.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Fields(BTreeSet<String>),
    Opaque,
}

impl Group {
    /// Whether a split whose predicate reads `reads` keeps every group of
    /// rows together (`Aligned` in `formal/Mensura/Completeness/BinaryJoins.lean`).
    /// An opaque group is aligned only with a predicate that reads no key
    /// field.
    fn aligned(&self, reads: &BTreeSet<String>) -> bool {
        match self {
            Group::Fields(fields) => reads.is_subset(fields),
            Group::Opaque => reads.is_empty(),
        }
    }
}

/// The column names of a stage's output, the part of its type the reach
/// rules read.
pub struct Shape {
    pub key: BTreeSet<String>,
    /// Every column, key and attribute.
    pub columns: BTreeSet<String>,
}

/// The reach qualifier of ADR 0048.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Reach {
    /// The stores and registries the table reads, transitively, including
    /// through the right side of every lookup and a `dense` population.
    pub roots: BTreeSet<String>,
    /// The roots whose rows are this table's rows: the stores reached
    /// without passing a lookup's right side.  A root outside this set is
    /// read only for values, at keys no split of these rows aligns with
    /// unless a group says so.
    pub row_roots: BTreeSet<String>,
    /// For each split whose input shares a root with the table, the sides
    /// whose rows the table's values depend on.  A split absent from the
    /// map is one whose rows the table does not depend on at all.
    pub splits: BTreeMap<SplitId, SplitReach>,
    pub groups: BTreeSet<Group>,
    /// The gather grade (decision 3): the table was built from its roots
    /// by `demote` to these key fields, followed only by operations that
    /// keep a gather.  `None` when it was not.  A store carries the
    /// trivial gather over its whole key (the identity is a strict fibre
    /// map), which is what lets a `demote c |> promote c` round trip
    /// restore the source type exactly (ADR 0024).
    pub gather: Option<BTreeSet<String>>,
    /// The columns, key or attribute, that are a root's key columns
    /// carried unchanged.  Only the key moves and the stages that change
    /// no value keep a demoted field here; a stage that can rewrite an
    /// attribute drops every attribute from the set, and a field that
    /// enters the key by `window` or `unpivot`, or by `promote` of a
    /// computed column, is never in it.  Alignment compares fields by
    /// name, which is sound only for such fields: a `demote f`, a
    /// rewrite of `f`, and a `promote f` would otherwise reuse the name
    /// for different values.
    pub intact: BTreeSet<String>,
    /// The split that produced this table and the side it is, when no
    /// stage has run since; what `assume { confined }` claims about
    /// (decision 5).
    pub fresh_split: Option<(SplitId, Side)>,
}

impl Reach {
    /// A store or registry: itself as its only root, touching no split,
    /// with no groups, and every key field intact.
    pub fn root(store: &str, key: impl IntoIterator<Item = String>) -> Reach {
        let key: BTreeSet<String> = key.into_iter().collect();
        Reach {
            roots: BTreeSet::from([store.to_string()]),
            row_roots: BTreeSet::from([store.to_string()]),
            gather: Some(key.clone()),
            intact: key,
            ..Reach::default()
        }
    }

    /// The sides this table touches at split `id`, or `None` when its
    /// values do not depend on that split's rows.
    pub fn touched(&self, id: SplitId) -> Option<Touched> {
        self.splits.get(&id).map(|s| s.touched)
    }

    /// The side of split `id` this table is confined to, if any.
    pub fn confined_to(&self, id: SplitId) -> Option<Side> {
        self.touched(id).and_then(Touched::side)
    }

    fn shares_root(&self, roots: &BTreeSet<String>) -> bool {
        !self.roots.is_disjoint(roots)
    }

    /// Whether a root this table reads only for values is a row root of
    /// `other`.
    fn reads_rows_of(&self, other: &Reach) -> bool {
        self.roots
            .difference(&self.row_roots)
            .any(|r| other.row_roots.contains(r))
    }

    /// Union of roots, groups, and the sides touched at each split.  The
    /// auxiliary facts are the caller's to set.
    ///
    /// A split recorded on one input only is one the other input does not
    /// descend from.  When the other input shares a root with that split's
    /// input it depends on both of its sides, so the result touches both;
    /// only a table sharing no root is independent of the split.  The one
    /// exception, the aligned statistic of a lookup, is `binary`'s to make,
    /// and it names the splits it keeps in `aligned`.  `rows_from_other`
    /// says whether `other` contributes rows (`union`, `dense`) or only
    /// values (`lookup`): a split's `supported` side survives only if every
    /// row provider carries the same side.
    ///
    /// `View.merge` in `formal/Mensura/ReachSound.lean` is this function at
    /// one split, proved sound there, and `formal/Mensura/ReachFields.lean`
    /// mirrors this whole type; keep them in step.
    fn merge(&self, other: &Reach, rows_from_other: bool, aligned: &BTreeSet<SplitId>) -> Reach {
        let mut splits = BTreeMap::new();
        for (id, mine) in &self.splits {
            let mut s = mine.clone();
            match other.splits.get(id) {
                Some(theirs) => {
                    s.touched = s.touched.union(theirs.touched);
                    if rows_from_other && s.supported != theirs.supported {
                        s.supported = None;
                    }
                }
                None => {
                    if other.shares_root(&s.roots) && !aligned.contains(id) {
                        s.touched = Touched::Both;
                    }
                    if rows_from_other {
                        s.supported = None;
                    }
                }
            }
            splits.insert(*id, s);
        }
        for (id, theirs) in &other.splits {
            if splits.contains_key(id) {
                continue;
            }
            let mut s = theirs.clone();
            if self.shares_root(&s.roots) {
                s.touched = Touched::Both;
            }
            // The rows of `self` lie anywhere along this split.
            s.supported = None;
            splits.insert(*id, s);
        }
        let mut row_roots = self.row_roots.clone();
        if rows_from_other {
            row_roots.extend(other.row_roots.iter().cloned());
        }
        Reach {
            roots: self.roots.union(&other.roots).cloned().collect(),
            row_roots,
            splits,
            groups: self.groups.union(&other.groups).cloned().collect(),
            gather: None,
            intact: BTreeSet::new(),
            fresh_split: None,
        }
    }

    /// Restrict the intact fields to the output's columns, or to its key
    /// when the stage may have rewritten an attribute, and turn opaque
    /// every group whose fields are no longer intact.
    fn settle(&mut self, shape: &Shape, keep_attrs: bool) {
        let within = if keep_attrs {
            &shape.columns
        } else {
            &shape.key
        };
        self.intact = self.intact.intersection(within).cloned().collect();
        let intact = &self.intact;
        self.groups = std::mem::take(&mut self.groups)
            .into_iter()
            .map(|g| match g {
                Group::Fields(fields) if !fields.is_subset(intact) => Group::Opaque,
                g => g,
            })
            .collect();
    }

    /// A unary operation (decision 3, first bullet): roots, sides touched,
    /// and groups carry.  The strict per-key maps `flat_map` and
    /// `map_bags` and the content-identity stages keep a gather grade;
    /// `demote` establishes one over a table with no groups that reads
    /// every root for its rows.
    ///
    /// The key moves keep a gather too, restricted to the key they leave
    /// (`demote`) or grown by an intact promoted field (`promote`): both
    /// are reindexings that commute with every split reading only the
    /// fields kept, and without them a round trip would not restore its
    /// source type.  A gathered table never has groups, since only a
    /// lookup adds one and a lookup clears the gather.
    pub fn unary(&self, op: &str, shape: &Shape) -> Reach {
        let mut out = self.clone();
        out.fresh_split = None;
        let keep_attrs = matches!(op, "demote" | "promote" | "assume");
        out.settle(shape, keep_attrs);
        // On every path that keeps or establishes a gather, its fields are
        // the intact key: a strict per-key map keeps the key, `demote`
        // restricts it, and `promote` grows it by an intact field.
        let gathered = match op {
            "flat_map" | "filter" | "map_bags" | "assume" | "promote" => self.gather.is_some(),
            // A root read only for values is read at keys the gather does
            // not follow, so it establishes none.
            "demote" => {
                self.gather.is_some()
                    || (self.groups.is_empty() && self.roots.is_subset(&self.row_roots))
            }
            _ => false,
        };
        let fields: BTreeSet<String> = shape.key.intersection(&out.intact).cloned().collect();
        out.gather = (gathered && !fields.is_empty()).then_some(fields);
        out
    }

    /// `split` (decision 2): record the split under its identity with its
    /// input's roots and its predicate's key reads.  Each side touches only
    /// itself when the predicate reads only intact fields and every
    /// cross-row group of the input is aligned with it; otherwise both
    /// sides touch both.  A predicate over a computed key field (one
    /// entered by `window`, `unpivot`, or a `promote` of a computed column)
    /// names no side of the roots' rows, so it confines nothing: a sliding
    /// window, for one, puts the same reading on both sides.
    pub fn split(&self, id: SplitId, reads: BTreeSet<String>) -> (Reach, Reach) {
        let rooted = reads.is_subset(&self.intact);
        let aligned = rooted && self.groups.iter().all(|g| g.aligned(&reads));
        let side = |s: Side| {
            let mut out = self.clone();
            out.gather = None;
            out.fresh_split = Some((id, s));
            out.splits.insert(
                id,
                SplitReach {
                    roots: self.roots.clone(),
                    reads: reads.clone(),
                    touched: if aligned {
                        Touched::of(s)
                    } else {
                        Touched::Both
                    },
                    supported: rooted.then_some(s),
                    widened: None,
                },
            );
            out
        };
        (side(Side::Left), side(Side::Right))
    }

    /// `assume { confined }` immediately after a split (decision 5): each
    /// side touches only itself at that split.  The pair must be the
    /// split's own, in its order: the claim is recorded by position, so a
    /// swapped or repeated side would be recorded as the other one.
    pub fn assume_confined(left: &Reach, right: &Reach) -> Result<(Reach, Reach), String> {
        match (left.fresh_split, right.fresh_split) {
            (Some((a, Side::Left)), Some((b, Side::Right))) if a == b => {
                let claim = |r: &Reach, side: Side| {
                    let mut out = r.clone();
                    if let Some(s) = out.splits.get_mut(&a) {
                        s.touched = Touched::of(side);
                    }
                    out
                };
                Ok((claim(left, Side::Left), claim(right, Side::Right)))
            }
            _ => Err(
                "`assume { confined }` claims what a `split` cannot derive, so it \
                 must follow the `split` directly"
                    .to_string(),
            ),
        }
    }

    /// `union` (decision 3): roots, groups, and the sides touched at each
    /// split union; a field is intact only if it is on both sides.  When
    /// one side read for values a root whose rows the other side carries,
    /// those rows now feed values at unaligned keys: an opaque group.
    pub fn union(a: &Reach, b: &Reach, shape: &Shape) -> Reach {
        let mut out = a.merge(b, true, &BTreeSet::new());
        if a.reads_rows_of(b) || b.reads_rows_of(a) {
            out.groups.insert(Group::Opaque);
        }
        out.intact = a.intact.intersection(&b.intact).cloned().collect();
        out.settle(shape, true);
        out
    }

    /// `lookup` and `lookup_total` (decision 3, widened by ADR 0066).
    /// `carried` is the set of labels `f` of the key record whose value is
    /// `k.f`, the left key field of the same name, carried unchanged.
    pub fn lookup(left: &Reach, right: &Reach, carried: &BTreeSet<String>, shape: &Shape) -> Reach {
        // The fields the right table was gathered along that the lookup
        // carries from an intact left field (`gatheredAlong` in
        // `formal/Mensura/ReachFields.lean`).  A matched right row agrees
        // with its left row on them.
        let gathered: Option<BTreeSet<String>> = right.gather.as_ref().and_then(|g| {
            let fields: BTreeSet<String> = carried
                .iter()
                .filter(|f| left.intact.contains(*f) && g.contains(*f))
                .cloned()
                .collect();
            (!fields.is_empty()).then_some(fields)
        });
        let mut out = Reach::binary(left, right, gathered.as_ref());
        if right.shares_root(&left.roots) {
            out.groups.insert(match gathered {
                Some(fields) => Group::Fields(fields),
                None => Group::Opaque,
            });
        }
        out.intact = left.intact.clone();
        out.settle(shape, true);
        out
    }

    /// `dense`: its population is a second input, which determines which
    /// rows exist.  It combines like a lookup with no gather: a population
    /// sharing a root with the input adds an opaque group.  `residual`
    /// pairs each key field of the input but the window column with the
    /// population key column it matches: a filled row takes its value from
    /// there, so the field stays intact only if that column is.
    pub fn dense(
        input: &Reach,
        population: &Reach,
        residual: &[(String, String)],
        shape: &Shape,
    ) -> Reach {
        // The population's keys become rows, so it is a row provider; it
        // carries no gather, so no split is kept by alignment.
        let mut out = input.merge(population, true, &BTreeSet::new());
        if population.shares_root(&input.roots) {
            out.groups.insert(Group::Opaque);
        }
        out.intact = input
            .intact
            .iter()
            .filter(|f| {
                residual
                    .iter()
                    .all(|(r, p)| r != *f || population.intact.contains(p))
            })
            .cloned()
            .collect();
        // A filled row's attributes are fills, not a root's values.
        out.settle(shape, false);
        out
    }

    /// The part of a two-input stage shared by `lookup` and `dense`: merge
    /// the inputs (`merge`), where a split recorded on one input only and
    /// sharing a root with the other touches both sides.  The exception is
    /// a split at which the left is confined, whose rows all lie on the
    /// side it touches (`supported` names that side), and which the right
    /// was computed upstream of while gathered along fields the lookup
    /// carries, the split reading only those fields
    /// (`lookup_upstream_confined` in `formal/Mensura/ReachSound.lean`,
    /// `join_side` in `formal/Mensura/ReachFields.lean`).
    fn binary(left: &Reach, right: &Reach, gathered: Option<&BTreeSet<String>>) -> Reach {
        let aligned: BTreeSet<SplitId> = left
            .splits
            .iter()
            .filter(|(id, s)| {
                s.touched != Touched::Both
                    && s.supported == s.touched.side()
                    && !right.splits.contains_key(id)
                    && gathered.is_some_and(|g| s.reads.is_subset(g))
            })
            .map(|(id, _)| *id)
            .collect();
        left.merge(right, false, &aligned)
    }
}

/// The key fields a lambda body reads through its key parameter `param`,
/// over-approximated: a path `k.a.b` reads the key columns named `a.b` or
/// under `a.b.`, and any other use of `k` reads every key field.  A `_`
/// parameter reads nothing.  A nested lambda rebinding the name is walked
/// too, which can only add reads.
pub fn key_reads(param: &str, body: &Expr, key: &[String]) -> BTreeSet<String> {
    let mut reads = BTreeSet::new();
    if param != "_" {
        walk(param, body, key, &mut reads);
    }
    reads
}

/// The labels of a join's key record that carry the left key field of the
/// same name unchanged: each `.f = k.f` with `f` a key column (ADR 0066).
/// A label computed from the key, renamed (`.g = k.f`), or read from the
/// row carries nothing, and a record with a spread is not looked into.
pub fn carried_fields(param: &str, body: &Expr, key: &[String]) -> BTreeSet<String> {
    // A block is read through to its record, and a field naming a binding
    // is read as the binding's value (ADR 0072): `let s = k.f; (.f = s)`
    // carries `f`.  No binding can rebind `param`, so following is safe.
    let mut bindings: BTreeMap<&str, &Expr> = BTreeMap::new();
    let mut body = body;
    while let ExprKind::Block(block) = &body.kind {
        let Some(Stmt::Expr(tail)) = block.stmts.last() else {
            return BTreeSet::new();
        };
        for stmt in &block.stmts {
            if let Stmt::Let { name, value, .. } = stmt {
                bindings.insert(&name.name, value);
            }
        }
        body = tail;
    }
    let ExprKind::Record(items) = &body.kind else {
        return BTreeSet::new();
    };
    let mut carried = BTreeSet::new();
    for item in items {
        let RecordItem::Field(f) = item else {
            return BTreeSet::new();
        };
        let value = followed(&f.value, &bindings);
        if member_path(param, &value).is_some_and(|p| p == f.name.name && key.contains(&p)) {
            carried.insert(f.name.name.clone());
        }
    }
    carried
}

/// `e` with a binding at its head replaced by the binding's value, through
/// any chain of bindings: `s.a` under `let s = k.g` is `k.g.a`.
fn followed(e: &Expr, bindings: &BTreeMap<&str, &Expr>) -> Expr {
    match &e.kind {
        ExprKind::Name(n) => match bindings.get(n.as_str()) {
            Some(v) => followed(v, bindings),
            None => e.clone(),
        },
        ExprKind::Member(base, field) => Expr {
            kind: ExprKind::Member(Box::new(followed(base, bindings)), field.clone()),
            span: e.span,
        },
        _ => e.clone(),
    }
}

/// The dotted path of a member chain rooted at `param`: `k.a.b` is `a.b`.
fn member_path(param: &str, expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Member(inner, field) => match &inner.kind {
            ExprKind::Name(n) if n == param => Some(field.name.clone()),
            _ => member_path(param, inner).map(|p| format!("{p}.{}", field.name)),
        },
        _ => None,
    }
}

fn walk(param: &str, expr: &Expr, key: &[String], reads: &mut BTreeSet<String>) {
    if let Some(path) = member_path(param, expr) {
        let under = format!("{path}.");
        reads.extend(
            key.iter()
                .filter(|c| **c == path || c.starts_with(&under))
                .cloned(),
        );
        return;
    }
    match &expr.kind {
        ExprKind::Name(n) if n == param => reads.extend(key.iter().cloned()),
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Marker(..)
        | ExprKind::Name(_)
        | ExprKind::Combiner(_)
        | ExprKind::TypeApp { .. } => {}
        ExprKind::Member(inner, _) | ExprKind::Unary(_, inner) | ExprKind::Presence(inner, _) => {
            walk(param, inner, key, reads)
        }
        ExprKind::App(a, b) | ExprKind::Binary(_, a, b) => {
            walk(param, a, key, reads);
            walk(param, b, key, reads);
        }
        ExprKind::Lambda { body, .. } => walk(param, body, key, reads),
        ExprKind::Tuple(items) => {
            for item in items {
                walk(param, item, key, reads);
            }
        }
        ExprKind::Record(items) => {
            for item in items {
                walk(param, RecordItem::value(item), key, reads);
            }
        }
        ExprKind::Block(block) => walk_block(param, block, key, reads),
        ExprKind::If { cond, then, els } => {
            walk(param, cond, key, reads);
            walk(param, then, key, reads);
            walk(param, els, key, reads);
        }
    }
}

fn walk_block(param: &str, block: &Block, key: &[String], reads: &mut BTreeSet<String>) {
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => walk(param, value, key, reads),
            Stmt::Assert(e) | Stmt::Expr(e) => walk(param, e, key, reads),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(src: &str) -> (String, Expr) {
        let toks = mensura_syntax::tokenize(src).expect("lex");
        let expr = mensura_syntax::parse_expr(&toks).expect("parse");
        match expr.kind {
            ExprKind::Lambda { params, body, .. } => (params[0].name.clone(), *body),
            _ => panic!("expected a lambda"),
        }
    }

    fn reads(src: &str, key: &[&str]) -> BTreeSet<String> {
        let (param, body) = body(src);
        let key: Vec<String> = key.iter().map(|s| s.to_string()).collect();
        key_reads(&param, &body, &key)
    }

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_predicate_reads_the_fields_it_projects() {
        let key = ["cohort", "id"];
        assert_eq!(reads("|k| k.id < 500", &key), set(&["id"]));
        assert_eq!(
            reads("|k| k.cohort == \"north\" and k.id > 3", &key),
            set(&["cohort", "id"])
        );
        assert_eq!(reads("|_| true", &key), set(&[]));
    }

    #[test]
    fn a_compound_component_reads_its_flattened_columns() {
        let key = ["student.id", "student.school", "term"];
        assert_eq!(reads("|k| k.student.id > 3", &key), set(&["student.id"]));
        assert_eq!(
            reads("|k| f k.student", &key),
            set(&["student.id", "student.school"])
        );
    }

    #[test]
    fn any_other_use_of_the_key_reads_every_field() {
        assert_eq!(reads("|k| f k", &["a", "b"]), set(&["a", "b"]));
    }

    #[test]
    fn a_key_record_carries_only_same_named_key_projections() {
        let key: Vec<String> = vec!["cohort".into(), "id".into()];
        let carried = |src: &str| {
            let toks = mensura_syntax::tokenize(src).expect("lex");
            let expr = mensura_syntax::parse_expr(&toks).expect("parse");
            let ExprKind::Lambda { params, body, .. } = expr.kind else {
                panic!("expected a lambda")
            };
            carried_fields(&params[0].name, &body, &key)
        };
        assert_eq!(carried("|k, r| (.cohort = k.cohort)"), set(&["cohort"]));
        assert_eq!(
            carried("|k, r| (.cohort = k.cohort, .site = r.site)"),
            set(&["cohort"])
        );
        assert_eq!(carried("|k, r| (.cohort = r.cohort)"), set(&[]));
        assert_eq!(carried("|k, r| (.other = k.cohort)"), set(&[]));
        assert_eq!(carried("|k, r| (.cohort = f k.cohort)"), set(&[]));
        assert_eq!(carried("|k, r| (...r, .cohort = k.cohort)"), set(&[]));
        assert_eq!(carried("|k, r| k"), set(&[]));
        // Through a block, a binding is read as its value (ADR 0072).
        assert_eq!(
            carried("|k, r| { let c = k.cohort; let d = c; (.cohort = d) }"),
            set(&["cohort"])
        );
        assert_eq!(
            carried("|k, r| { let c = f k.cohort; (.cohort = c) }"),
            set(&[])
        );
    }

    #[test]
    fn a_split_over_a_computed_key_field_confines_nothing() {
        // `w` is not a root's key column, so the predicate names no side of
        // the roots' rows.
        let mut r = Reach::root("readings", ["sensor".to_string()]);
        let (a, b) = r.split(SplitId(3), set(&["w"]));
        assert_eq!(a.touched(SplitId(3)), Some(Touched::Both));
        assert_eq!(b.touched(SplitId(3)), Some(Touched::Both));
        assert_eq!(a.splits[&SplitId(3)].supported, None);
        r.intact.insert("w".to_string());
        let (a, _) = r.split(SplitId(3), set(&["w"]));
        assert_eq!(a.confined_to(SplitId(3)), Some(Side::Left));
        assert_eq!(a.splits[&SplitId(3)].supported, Some(Side::Left));
    }

    #[test]
    fn an_unaligned_split_of_a_grouped_table_touches_both_sides() {
        let mut r = Reach::root("patients", ["cohort".to_string(), "id".to_string()]);
        r.groups.insert(Group::Fields(set(&["cohort"])));
        let (a, b) = r.split(SplitId(7), set(&["id"]));
        assert_eq!(a.touched(SplitId(7)), Some(Touched::Both));
        assert_eq!(b.touched(SplitId(7)), Some(Touched::Both));
        let (a, b) = r.split(SplitId(7), set(&["cohort"]));
        assert_eq!(a.confined_to(SplitId(7)), Some(Side::Left));
        assert_eq!(b.confined_to(SplitId(7)), Some(Side::Right));
        // An opaque group is aligned only with a predicate reading nothing.
        r.groups.insert(Group::Opaque);
        let (a, _) = r.split(SplitId(7), set(&["cohort"]));
        assert_eq!(a.touched(SplitId(7)), Some(Touched::Both));
        let (a, _) = r.split(SplitId(7), set(&[]));
        assert_eq!(a.confined_to(SplitId(7)), Some(Side::Left));
    }
}
