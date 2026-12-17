/-
Guards that rule out a failure (ADR 0077,
`docs/decisions/0077-guards-discharge-failure.md`, decisions 1, 2,
and 5).

An `if` condition gives its `then` branch the facts `T(c)` and its
`else` branch the facts `F(c)`.  ADR 0059 gave presence facts to the
state tests; ADR 0077 adds sign facts to comparisons of a path with a
term, keeps the facts both sides share across `or` (true) and `and`
(false), and gives facts to a defaulted condition `(c) ?? b` or
`(c) !! b`.  This module states the guard-soundness theorem
(`guard_sound`): under any valuation of the paths, present, missing, or
failed, where each term's facts hold of its present value, a condition
that evaluates to `true` makes every fact of `T(c)` hold, and one that
evaluates to `false` every fact of `F(c)`.

The scalars are any linear order with a zero, which covers an ordered
field (`real`, a quantity in base units) and `ℤ` (`int`) at once
(`guard_sound_field`, `guard_sound_int`).  A comparison is exact, so no
rounding enters.  The orderings are total on present values, which is
what lets the `F` column use the converse comparison.  A comparison
written with the path on the right (`0.0 < p`) is the same proposition
as the row with the path on the left (`p > 0.0`), since `>` is notation
for the flipped `<`.

With `narrowIf_eq` of `Mensura/Expr/Missing.lean` (the branch taken is
the branch typed), the theorem gives that a partial operation in a
guarded branch does not fail: `guardIf_eq` is its analogue here, the
branch taken receiving the facts as a proof.
-/

module

public import Mathlib.Tactic

@[expose] public section

namespace Mensura.Expr.Guard

/-- A value of an expression: present, missing (`?`), or failed (`!`). -/
inductive St (α : Type*) where
  | ok (a : α)
  | missing
  | failed
  deriving DecidableEq

namespace St

variable {α β γ : Type*}

/-- A unary operation lifted over both markers. -/
def map (f : α → β) : St α → St β
  | ok a => ok (f a)
  | missing => missing
  | failed => failed

/-- A binary operation lifted over both markers: failure wins, then
absence (ADR 0056 decision 2).  `and` and `or` are this, strict. -/
def map2 (f : α → β → γ) : St α → St β → St γ
  | failed, _ => failed
  | _, failed => failed
  | missing, _ => missing
  | _, missing => missing
  | ok a, ok b => ok (f a b)

theorem map2_eq_ok {f : α → β → γ} {a : St α} {b : St β} {c : γ}
    (h : map2 f a b = ok c) : ∃ x y, a = ok x ∧ b = ok y ∧ f x y = c := by
  cases a <;> cases b <;> simp_all [map2]

theorem map_eq_ok {f : α → β} {a : St α} {c : β}
    (h : map f a = ok c) : ∃ x, a = ok x ∧ f x = c := by
  cases a <;> simp_all [map]

end St

/-- The facts the checker records of one path: no `?`, no `!`, non-zero,
non-negative. -/
@[ext]
structure PFacts where
  noMissing : Bool := false
  noFailed : Bool := false
  nz : Bool := false
  nn : Bool := false

namespace PFacts

/-- No fact. -/
def none : PFacts := {}

/-- Both sets: what an `and` that holds establishes. -/
def union (a b : PFacts) : PFacts :=
  ⟨a.noMissing || b.noMissing, a.noFailed || b.noFailed, a.nz || b.nz, a.nn || b.nn⟩

/-- The facts both sets share: what an `or` that holds establishes. -/
def common (a b : PFacts) : PFacts :=
  ⟨a.noMissing && b.noMissing, a.noFailed && b.noFailed, a.nz && b.nz, a.nn && b.nn⟩

variable {K : Type*} [LinearOrder K] [Zero K]

/-- The facts hold of a value: a sign fact is about the present value. -/
def Holds (f : PFacts) (x : St K) : Prop :=
  (f.noMissing → x ≠ .missing) ∧ (f.noFailed → x ≠ .failed) ∧
    (f.nz → ∀ v, x = .ok v → v ≠ 0) ∧ (f.nn → ∀ v, x = .ok v → 0 ≤ v)

theorem holds_none (x : St K) : none.Holds x := by simp [Holds, none]

theorem holds_union {a b : PFacts} {x : St K} (ha : a.Holds x) (hb : b.Holds x) :
    (union a b).Holds x := by
  obtain ⟨a1, a2, a3, a4⟩ := ha
  obtain ⟨b1, b2, b3, b4⟩ := hb
  refine ⟨?_, ?_, ?_, ?_⟩ <;> simp only [union, Bool.or_eq_true] <;> rintro (h | h)
  exacts [a1 h, b1 h, a2 h, b2 h, a3 h, b3 h, a4 h, b4 h]

theorem holds_common_left {a b : PFacts} {x : St K} (ha : a.Holds x) :
    (common a b).Holds x := by
  obtain ⟨a1, a2, a3, a4⟩ := ha
  refine ⟨?_, ?_, ?_, ?_⟩ <;> simp only [common, Bool.and_eq_true] <;> intro h
  exacts [a1 h.1, a2 h.1, a3 h.1, a4 h.1]

theorem holds_common_right {a b : PFacts} {x : St K} (hb : b.Holds x) :
    (common a b).Holds x := by
  obtain ⟨b1, b2, b3, b4⟩ := hb
  refine ⟨?_, ?_, ?_, ?_⟩ <;> simp only [common, Bool.and_eq_true] <;> intro h
  exacts [b1 h.2, b2 h.2, b3 h.2, b4 h.2]

end PFacts

variable {ι K : Type*} [DecidableEq ι] [LinearOrder K] [Zero K]

/-- A term compared with a path: its value under a valuation, the sign
facts the checker computes for it (ADR 0056 decision 7), its value when
it is a constant (ADR 0077 decision 3), and the paths its presence
depends on (ADR 0039: operators lift). -/
structure Term (ι K : Type*) where
  val : (ι → St K) → St K
  nz : Bool
  nn : Bool
  const : Option K
  lifts : ι → Bool

/-- The term's facts hold under `ρ`: of its present value, and a present
term has its lifted paths present. -/
def Term.Sound (ρ : ι → St K) (e : Term ι K) : Prop :=
  ∀ v, e.val ρ = .ok v →
    (e.nz → v ≠ 0) ∧ (e.nn → 0 ≤ v) ∧ (∀ c, e.const = some c → v = c) ∧
      (∀ i, e.lifts i → ∃ w, ρ i = .ok w)

/-- The four orderings. -/
inductive Ord where
  | lt | le | gt | ge

/-- An ordering decided on present values. -/
def Ord.test : Ord → K → K → Bool
  | .lt, x, y => decide (x < y)
  | .le, x, y => decide (x ≤ y)
  | .gt, x, y => decide (x > y)
  | .ge, x, y => decide (x ≥ y)

/-- The converse ordering: `not (x < y)` is `x >= y` on a total order. -/
def Ord.conv : Ord → Ord
  | .lt => .ge
  | .le => .gt
  | .gt => .le
  | .ge => .lt

/-- The conditions of the fragment: a path compared with a term, a path
tested for equality with a term (`int` only in the checker), the state
tests of ADR 0059, the connectives, and a defaulted condition with a
literal default. -/
inductive Cond (ι K : Type*) where
  | cmp (op : Ord) (p : ι) (e : Term ι K)
  | eq (p : ι) (e : Term ι K)
  | ne (p : ι) (e : Term ι K)
  | isMissing (p : ι)
  | isInvalid (p : ι)
  | not (a : Cond ι K)
  | and (a b : Cond ι K)
  | or (a b : Cond ι K)
  | coalesce (a : Cond ι K) (b : Bool)
  | recover (a : Cond ι K) (b : Bool)

namespace Cond

/-- Evaluation: comparisons and connectives lift, the tests are total,
`??` replaces a missing value, and `!!` a failed one. -/
def eval (ρ : ι → St K) : Cond ι K → St Bool
  | cmp op p e => St.map2 op.test (ρ p) (e.val ρ)
  | eq p e => St.map2 (fun x y => decide (x = y)) (ρ p) (e.val ρ)
  | ne p e => St.map2 (fun x y => decide (x ≠ y)) (ρ p) (e.val ρ)
  | isMissing p => .ok (decide (ρ p = .missing))
  | isInvalid p => .ok (decide (ρ p = .failed))
  | not a => St.map (!·) (a.eval ρ)
  | and a b => St.map2 (· && ·) (a.eval ρ) (b.eval ρ)
  | or a b => St.map2 (· || ·) (a.eval ρ) (b.eval ρ)
  | coalesce a b => match a.eval ρ with
    | .missing => .ok b
    | x => x
  | recover a b => match a.eval ρ with
    | .failed => .ok b
    | x => x

/-- Every term of the condition is sound under `ρ`. -/
def TermsSound (ρ : ι → St K) : Cond ι K → Prop
  | cmp _ _ e | eq _ e | ne _ e => e.Sound ρ
  | isMissing _ | isInvalid _ => True
  | not a | coalesce a _ | recover a _ => a.TermsSound ρ
  | and a b | or a b => a.TermsSound ρ ∧ b.TermsSound ρ

/-- The paths a condition's presence depends on: those under lifting
operators only.  A test, and a nested discharge, is not entered. -/
def lifted : Cond ι K → ι → Bool
  | cmp _ p e | eq p e | ne p e => fun i => decide (i = p) || e.lifts i
  | isMissing _ | isInvalid _ | coalesce _ _ | recover _ _ => fun _ => false
  | not a => a.lifted
  | and a b | or a b => fun i => a.lifted i || b.lifted i

/-- A fact on one path. -/
def at_ (p : ι) (f : PFacts) : ι → PFacts := fun i => if i = p then f else .none

/-- Sign facts from `p > e` holding (decision 1). -/
def gtFacts (e : Term ι K) : PFacts := { nz := e.nn, nn := e.nn }

/-- Sign facts from `p >= e` holding. -/
def geFacts (e : Term ι K) : PFacts := { nz := e.nn && e.nz, nn := e.nn }

/-- Sign facts from `p < e` holding: `e` a constant at most zero. -/
def ltFacts (e : Term ι K) : PFacts :=
  { nz := match e.const with | some c => decide (c ≤ 0) | none => false }

/-- Sign facts from `p <= e` holding: `e` a constant below zero. -/
def leFacts (e : Term ι K) : PFacts :=
  { nz := match e.const with | some c => decide (c < 0) | none => false }

/-- Sign facts from `p == e` holding: `e`'s facts. -/
def eqFacts (e : Term ι K) : PFacts := { nz := e.nz, nn := e.nn }

/-- Sign facts from `p == e` failing: non-zero if `e` is the constant `0`. -/
def neFacts (e : Term ι K) : PFacts :=
  { nz := match e.const with | some c => decide (c = 0) | none => false }

/-- The facts of an ordering where it holds; the converse comparison
gives the facts where it fails. -/
def ordFacts : Ord → Term ι K → PFacts
  | .lt, e => ltFacts e
  | .le, e => leFacts e
  | .gt, e => gtFacts e
  | .ge, e => geFacts e

/-- No `?` on the lifted paths. -/
def presentOn (a : Cond ι K) : ι → PFacts :=
  fun i => if a.lifted i then { noMissing := true } else .none

/-- No `!` on the lifted paths. -/
def validOn (a : Cond ι K) : ι → PFacts :=
  fun i => if a.lifted i then { noFailed := true } else .none

/-- `T(c)` (`truth = true`) and `F(c)` (`truth = false`): the checker's
`collect_facts`. -/
def facts : Cond ι K → Bool → ι → PFacts
  | cmp op p e, true => at_ p (ordFacts op e)
  | cmp op p e, false => at_ p (ordFacts op.conv e)
  | eq p e, true | ne p e, false => at_ p (eqFacts e)
  | eq p e, false | ne p e, true => at_ p (neFacts e)
  | isMissing _, true | isInvalid _, true => fun _ => .none
  | isMissing p, false => at_ p { noMissing := true }
  | isInvalid p, false => at_ p { noFailed := true }
  | not a, t => a.facts (!t)
  | and a b, true => fun i => (a.facts true i).union (b.facts true i)
  | and a b, false => fun i => (a.facts false i).common (b.facts false i)
  | or a b, true => fun i => (a.facts true i).common (b.facts true i)
  | or a b, false => fun i => (a.facts false i).union (b.facts false i)
  | coalesce a b, t =>
    if b = t then fun _ => .none else fun i => (a.presentOn i).union (a.facts t i)
  | recover a b, t =>
    if b = t then fun _ => .none else fun i => (a.validOn i).union (a.facts t i)

/-- A set of facts holds under `ρ`, path by path. -/
def Holds (ρ : ι → St K) (f : ι → PFacts) : Prop := ∀ i, (f i).Holds (ρ i)

theorem holds_at {ρ : ι → St K} {p : ι} {f : PFacts} (h : f.Holds (ρ p)) :
    Holds ρ (at_ p f) := by
  intro i
  by_cases hi : i = p
  · subst hi; simpa [at_] using h
  · simpa [at_, hi] using PFacts.holds_none (ρ i)

omit [DecidableEq ι] in
theorem holds_union {ρ : ι → St K} {f g : ι → PFacts} (hf : Holds ρ f) (hg : Holds ρ g) :
    Holds ρ (fun i => (f i).union (g i)) := fun i => PFacts.holds_union (hf i) (hg i)

/-- A present condition has its lifted paths present. -/
theorem lifted_ok {ρ : ι → St K} :
    ∀ (c : Cond ι K) {b : Bool}, c.TermsSound ρ → c.eval ρ = .ok b →
      ∀ i, c.lifted i → ∃ w, ρ i = .ok w
  | cmp op p e, _, hs, h, i, hi | eq p e, _, hs, h, i, hi | ne p e, _, hs, h, i, hi => by
    obtain ⟨x, y, hx, hy, -⟩ := St.map2_eq_ok h
    simp only [lifted, Bool.or_eq_true, decide_eq_true_eq] at hi
    rcases hi with rfl | hi
    · exact ⟨x, hx⟩
    · exact (hs y hy).2.2.2 i hi
  | isMissing _, _, _, _, _, hi | isInvalid _, _, _, _, _, hi
  | coalesce _ _, _, _, _, _, hi | recover _ _, _, _, _, _, hi => by simp [lifted] at hi
  | not a, _, hs, h, i, hi => by
    obtain ⟨x, hx, -⟩ := St.map_eq_ok h
    exact lifted_ok a hs hx i hi
  | and a b, _, hs, h, i, hi | or a b, _, hs, h, i, hi => by
    obtain ⟨x, y, hx, hy, -⟩ := St.map2_eq_ok h
    simp only [lifted, Bool.or_eq_true] at hi
    rcases hi with hi | hi
    · exact lifted_ok a hs.1 hx i hi
    · exact lifted_ok b hs.2 hy i hi

theorem holds_presentOn {ρ : ι → St K} {a : Cond ι K} {b : Bool} (hs : a.TermsSound ρ)
    (h : a.eval ρ = .ok b) : Holds ρ a.presentOn := by
  intro i
  unfold presentOn
  split_ifs with hi
  · obtain ⟨w, hw⟩ := lifted_ok a hs h i hi
    refine ⟨fun _ => by simp [hw], ?_, ?_, ?_⟩ <;> simp
  · exact PFacts.holds_none _

theorem holds_validOn {ρ : ι → St K} {a : Cond ι K} {b : Bool} (hs : a.TermsSound ρ)
    (h : a.eval ρ = .ok b) : Holds ρ a.validOn := by
  intro i
  unfold validOn
  split_ifs with hi
  · obtain ⟨w, hw⟩ := lifted_ok a hs h i hi
    refine ⟨?_, fun _ => by simp [hw], ?_, ?_⟩ <;> simp
  · exact PFacts.holds_none _

omit [DecidableEq ι] in
/-- The sign facts of an ordering that holds between present values. -/
theorem ordFacts_holds (op : Ord) {e : Term ι K} {x y : K}
    (hy : (e.nz → y ≠ 0) ∧ (e.nn → 0 ≤ y) ∧ (∀ c, e.const = some c → y = c))
    (h : op.test x y = true) : (ordFacts op e).Holds (St.ok x) := by
  obtain ⟨hz, hn, hc⟩ := hy
  -- The constant a `<` or `<=` row needs, as a bound on `y`.
  have hconst : ∀ (P : K → Prop) [DecidablePred P],
      (match e.const with | some c => decide (P c) | none => false) = true → P y := by
    intro P _ hf
    cases hk : e.const with
    | none => simp [hk] at hf
    | some c => simp only [hk, decide_eq_true_eq] at hf; rwa [hc c hk]
  cases op <;> simp only [Ord.test, decide_eq_true_eq] at h
  · refine ⟨by simp [ordFacts], by simp [ordFacts], ?_, by simp [ordFacts, ltFacts]⟩
    rintro hf v ⟨⟩
    exact (lt_of_lt_of_le h (hconst (· ≤ 0) hf)).ne
  · refine ⟨by simp [ordFacts], by simp [ordFacts], ?_, by simp [ordFacts, leFacts]⟩
    rintro hf v ⟨⟩
    exact (lt_of_le_of_lt h (hconst (· < 0) hf)).ne
  · refine ⟨by simp [ordFacts], by simp [ordFacts], ?_, ?_⟩ <;> rintro hf v ⟨⟩ <;>
      simp only [ordFacts, gtFacts] at hf
    · exact (lt_of_le_of_lt (hn hf) h).ne'
    · exact le_of_lt (lt_of_le_of_lt (hn hf) h)
  · refine ⟨by simp [ordFacts], by simp [ordFacts], ?_, ?_⟩ <;> rintro hf v ⟨⟩ <;>
      simp only [ordFacts, geFacts, Bool.and_eq_true] at hf
    · exact (lt_of_lt_of_le (lt_of_le_of_ne (hn hf.1) (hz hf.2).symm) h).ne'
    · exact le_trans (hn hf) h

omit [DecidableEq ι] [Zero K] in
/-- An ordering that fails holds conversely: the orderings are total. -/
theorem ord_test_conv (op : Ord) (x y : K) (h : op.test x y = false) :
    op.conv.test x y = true := by
  cases op <;> simp_all [Ord.test, Ord.conv, not_lt, not_le]

/-- **Guard soundness** (ADR 0077).  Where every term's facts hold, a
condition that is `true` establishes `T(c)` and one that is `false`
establishes `F(c)`. -/
theorem guard_sound {ρ : ι → St K} :
    ∀ (c : Cond ι K) (t : Bool), c.TermsSound ρ → c.eval ρ = .ok t → Holds ρ (c.facts t)
  | cmp op p e, t, hs, h => by
    obtain ⟨x, y, hx, hy, hxy⟩ := St.map2_eq_ok h
    have hy' := hs y hy
    cases t
    · exact holds_at (hx ▸ ordFacts_holds op.conv ⟨hy'.1, hy'.2.1, hy'.2.2.1⟩
        (ord_test_conv op x y hxy))
    · exact holds_at (hx ▸ ordFacts_holds op ⟨hy'.1, hy'.2.1, hy'.2.2.1⟩ hxy)
  | eq p e, t, hs, h | ne p e, t, hs, h => by
    obtain ⟨x, y, hx, hy, hxy⟩ := St.map2_eq_ok h
    obtain ⟨hz, hn, hc, -⟩ := hs y hy
    cases t <;> simp only [facts] <;> apply holds_at <;> rw [hx] <;>
      refine ⟨by simp [eqFacts, neFacts], by simp [eqFacts, neFacts], ?_, ?_⟩ <;>
      rintro hf v ⟨⟩ <;> simp only [decide_eq_true_eq, decide_eq_false_iff_not, not_not]
        at hxy <;> simp only [eqFacts, neFacts] at hf
    all_goals first
      | (subst hxy; first | exact hz hf | exact hn hf)
      | (cases hk : e.const with
          | none => simp [hk] at hf
          | some c =>
            simp only [hk, decide_eq_true_eq] at hf
            rw [hc c hk, hf] at hxy
            exact hxy)
      | simp at hf
  | isMissing p, t, _, h => by
    cases t
    · simp only [eval, St.ok.injEq, decide_eq_false_iff_not] at h
      exact holds_at ⟨fun _ => h, by simp, by simp, by simp⟩
    · exact fun _ => PFacts.holds_none _
  | isInvalid p, t, _, h => by
    cases t
    · simp only [eval, St.ok.injEq, decide_eq_false_iff_not] at h
      exact holds_at ⟨by simp, fun _ => h, by simp, by simp⟩
    · exact fun _ => PFacts.holds_none _
  | not a, t, hs, h => by
    obtain ⟨x, hx, rfl⟩ := St.map_eq_ok h
    simpa [facts] using guard_sound a x hs hx
  | and a b, t, hs, h => by
    obtain ⟨x, y, hx, hy, hxy⟩ := St.map2_eq_ok h
    cases t
    · intro i
      rcases Bool.and_eq_false_iff.mp hxy with rfl | rfl
      · exact PFacts.holds_common_left (guard_sound a false hs.1 hx i)
      · exact PFacts.holds_common_right (guard_sound b false hs.2 hy i)
    · obtain ⟨rfl, rfl⟩ := Bool.and_eq_true_iff.mp hxy
      exact holds_union (guard_sound a true hs.1 hx) (guard_sound b true hs.2 hy)
  | or a b, t, hs, h => by
    obtain ⟨x, y, hx, hy, hxy⟩ := St.map2_eq_ok h
    cases t
    · obtain ⟨rfl, rfl⟩ := Bool.or_eq_false_iff.mp hxy
      exact holds_union (guard_sound a false hs.1 hx) (guard_sound b false hs.2 hy)
    · intro i
      rcases Bool.or_eq_true_iff.mp hxy with rfl | rfl
      · exact PFacts.holds_common_left (guard_sound a true hs.1 hx i)
      · exact PFacts.holds_common_right (guard_sound b true hs.2 hy i)
  | coalesce a b, t, hs, h => by
    simp only [facts]
    split_ifs with hb
    · exact fun _ => PFacts.holds_none _
    · have ha : a.eval ρ = .ok t := by
        simp only [eval] at h
        split at h <;> simp_all
      exact holds_union (holds_presentOn hs ha) (guard_sound a t hs ha)
  | recover a b, t, hs, h => by
    simp only [facts]
    split_ifs with hb
    · exact fun _ => PFacts.holds_none _
    · have ha : a.eval ρ = .ok t := by
        simp only [eval] at h
        split at h <;> simp_all
      exact holds_union (holds_validOn hs ha) (guard_sound a t hs ha)

/-- The guarded conditional: each branch receives its facts as a proof,
as `narrowIf` hands the `else` branch the present value.  A total
condition is `true` or `false`; the last argument is the value of a
condition that is not, which the checker rules out. -/
def guardIf (ρ : ι → St K) (c : Cond ι K) (hs : c.TermsSound ρ) {β : Type*}
    (a : Holds ρ (c.facts true) → β) (b : Holds ρ (c.facts false) → β) (d : β) : β :=
  match h : c.eval ρ with
  | .ok true => a (guard_sound c true hs h)
  | .ok false => b (guard_sound c false hs h)
  | _ => d

/-- The guarded conditional is the unguarded one: the facts are
evidence only, and the branch taken is the branch typed. -/
theorem guardIf_eq (ρ : ι → St K) (c : Cond ι K) (hs : c.TermsSound ρ) {β : Type*}
    (a b d : β) :
    guardIf ρ c hs (fun _ => a) (fun _ => b) d =
      match c.eval ρ with
      | .ok true => a
      | .ok false => b
      | _ => d := by
  unfold guardIf
  split <;> simp_all

/-- Over an ordered field: the `real` and quantity rows. -/
theorem guard_sound_field {F : Type*} [Field F] [LinearOrder F] [IsStrictOrderedRing F]
    {ρ : ι → St F} (c : Cond ι F) (t : Bool) (hs : c.TermsSound ρ) (h : c.eval ρ = .ok t) :
    Holds ρ (c.facts t) :=
  guard_sound c t hs h

/-- Over `ℤ`: the `int` rows, `==` and `!=` included. -/
theorem guard_sound_int {ρ : ι → St ℤ} (c : Cond ι ℤ) (t : Bool) (hs : c.TermsSound ρ)
    (h : c.eval ρ = .ok t) : Holds ρ (c.facts t) :=
  guard_sound c t hs h

/-- What a branch uses: a path the guard makes non-zero is a non-zero
divisor where it is present. -/
theorem guard_nonzero {ρ : ι → St K} {c : Cond ι K} {t : Bool} (hs : c.TermsSound ρ)
    (h : c.eval ρ = .ok t) {p : ι} (hp : (c.facts t p).nz) {x : K} (hx : ρ p = .ok x) :
    x ≠ 0 :=
  (guard_sound c t hs h p).2.2.1 hp x hx

end Cond

end Mensura.Expr.Guard
