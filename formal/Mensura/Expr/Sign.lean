/-
Sign facts on numeric expressions (ADR 0056,
`docs/decisions/0056-failure-marker.md`, decision 7).

The checker tracks two facts, non-zero and non-negative, and lets `/`
and `^` stay plain only where they rule the undefined case out.  A
`real` result is rounded, so a rule is admitted only if it survives
rounding.  Rounding is modelled as any monotone map fixing zero
(`Rounding`), which every IEEE rounding mode is on the finite values.

* Non-negative survives a rounded `+`, `*` of non-negatives, a square,
  `/`, and a power of a non-negative base (`add_nonneg`, `mul_nonneg`,
  `mul_self_nonneg`, `div_nonneg`, `zpow_nonneg`, `rpow_nonneg`).
* A rounded `+` fold of non-negatives is non-negative (`foldSum_nonneg`),
  and of positive representable values over a non-empty bag positive
  (`foldSum_pos`); a bag inside a group is never empty, which is what
  makes `stats.mean`'s divisor non-zero.
* A fiber's count is positive (`card_pos`).

Non-zero does not survive `*` or `^`, since a product of two small
values rounds to zero, so no lemma states it.  The exception is a value
that is exactly one, such as a unit: a product, quotient, or integer
power of ones is exactly one (`one_mul_one`, `one_div_one`, `one_zpow`).
-/

module

public import Mathlib.Tactic
public import Mathlib.Analysis.SpecialFunctions.Pow.Real

@[expose] public section

namespace Mensura.Expr

/-- A rounding: a monotone map fixing zero. -/
structure Rounding (K : Type*) [LinearOrder K] [Zero K] where
  rnd : K → K
  mono : Monotone rnd
  zero : rnd 0 = 0

namespace Rounding

variable {K : Type*} [Field K] [LinearOrder K] [IsStrictOrderedRing K] (R : Rounding K)

omit [IsStrictOrderedRing K] in
/-- Rounding keeps a non-negative value non-negative. -/
theorem rnd_nonneg {x : K} (h : 0 ≤ x) : 0 ≤ R.rnd x := R.zero ▸ R.mono h

theorem add_nonneg {a b : K} (ha : 0 ≤ a) (hb : 0 ≤ b) : 0 ≤ R.rnd (a + b) :=
  R.rnd_nonneg (_root_.add_nonneg ha hb)

theorem mul_nonneg {a b : K} (ha : 0 ≤ a) (hb : 0 ≤ b) : 0 ≤ R.rnd (a * b) :=
  R.rnd_nonneg (_root_.mul_nonneg ha hb)

/-- `e * e`, the same expression twice, is non-negative. -/
theorem mul_self_nonneg (a : K) : 0 ≤ R.rnd (a * a) := R.rnd_nonneg (_root_.mul_self_nonneg a)

theorem div_nonneg {a b : K} (ha : 0 ≤ a) (hb : 0 ≤ b) : 0 ≤ R.rnd (a / b) :=
  R.rnd_nonneg (_root_.div_nonneg ha hb)

/-- An integer power of a non-negative base. -/
theorem zpow_nonneg {a : K} (ha : 0 ≤ a) (n : ℤ) : 0 ≤ R.rnd (a ^ n) :=
  R.rnd_nonneg (_root_.zpow_nonneg ha n)

omit [IsStrictOrderedRing K] in
/-- A product of ones is exactly one, since `1` is representable. -/
theorem one_mul_one (h : R.rnd 1 = 1) : R.rnd (1 * 1 : K) = 1 := by simpa using h

omit [IsStrictOrderedRing K] in
/-- A quotient of ones is exactly one. -/
theorem one_div_one (h : R.rnd 1 = 1) : R.rnd (1 / 1 : K) = 1 := by simpa using h

omit [IsStrictOrderedRing K] in
/-- An integer power of one is exactly one. -/
theorem one_zpow (h : R.rnd 1 = 1) (n : ℤ) : R.rnd ((1 : K) ^ n) = 1 := by simpa using h

/-- A `+` fold, rounding at every step. -/
def foldSum (l : List K) : K := l.foldl (fun acc x => R.rnd (acc + x)) 0

theorem foldl_nonneg (l : List K) (acc : K) (h0 : 0 ≤ acc) (h : ∀ x ∈ l, 0 ≤ x) :
    0 ≤ l.foldl (fun acc x => R.rnd (acc + x)) acc := by
  induction l generalizing acc with
  | nil => simpa
  | cons x xs ih =>
    simp only [List.foldl_cons]
    exact ih _ (R.add_nonneg h0 (h x (by simp))) (fun y hy => h y (by simp [hy]))

/-- A `+` fold of non-negatives is non-negative. -/
theorem foldSum_nonneg (l : List K) (h : ∀ x ∈ l, 0 ≤ x) : 0 ≤ R.foldSum l :=
  R.foldl_nonneg l 0 le_rfl h

theorem foldl_pos (l : List K) (acc : K) (h0 : 0 ≤ acc)
    (h : ∀ x ∈ l, 0 < x ∧ R.rnd x = x) (hl : l ≠ []) :
    0 < l.foldl (fun acc x => R.rnd (acc + x)) acc := by
  induction l generalizing acc with
  | nil => exact absurd rfl hl
  | cons x xs ih =>
    simp only [List.foldl_cons]
    have hx := h x (by simp)
    have step : 0 < R.rnd (acc + x) := lt_of_lt_of_le hx.1 (hx.2 ▸ R.mono (by linarith))
    rcases xs with _ | ⟨y, ys⟩
    · simpa using step
    · exact ih _ step.le (fun z hz => h z (by simp [hz])) (by simp)

/-- A `+` fold of positive representable values over a non-empty bag is
positive, hence non-zero. -/
theorem foldSum_pos (l : List K) (h : ∀ x ∈ l, 0 < x ∧ R.rnd x = x) (hl : l ≠ []) :
    0 < R.foldSum l :=
  R.foldl_pos l 0 le_rfl h hl

end Rounding

/-- A real power of a non-negative base is non-negative. -/
theorem Rounding.rpow_nonneg (R : Rounding ℝ) {a : ℝ} (ha : 0 ≤ a) (y : ℝ) :
    0 ≤ R.rnd (a ^ y) :=
  R.rnd_nonneg (Real.rpow_nonneg ha y)

/-- A fiber, never empty, has a positive count. -/
theorem card_pos {α : Type*} {s : Multiset α} (hs : s ≠ 0) : 0 < Multiset.card s :=
  Multiset.card_pos.mpr hs

end Mensura.Expr
