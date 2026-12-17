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
* An `int` read as a `real` (`cast[real]`, an `int` operand of `/`)
  keeps non-negative, non-zero, and one (`intCast_nonneg`,
  `intCast_ne_zero`, `intCast_one`), the last two where one and minus
  one are representable.
* A `real` `+` fold is exact and rounded once (ADR 0062), so it is a
  function of the multiset (`exactSum`), splits into exact shard sums
  (`exactSum_add`), and keeps both facts above (`exactSum_nonneg`,
  `exactSum_pos`).
* The `math` functions of ADR 0061: `abs` is exact, non-negative, and
  keeps non-zero and one (`abs_nonneg`, `abs_ne_zero`, `abs_one`); a
  rounded `sqrt` is non-negative, positive of a positive representable
  value, and one of one (`sqrt_nonneg`, `sqrt_pos`, `sqrt_one`); a
  rounded `exp` is non-negative only, since it underflows to zero
  (`exp_nonneg`); and the floor remainder by a positive divisor is
  non-negative (`fmod_nonneg`).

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

/-- A `+` fold over `real`, exact and rounded once (ADR 0062): a function
of the multiset, so no order or plan changes it. -/
def exactSum (s : Multiset K) : K := R.rnd s.sum

omit [IsStrictOrderedRing K] in
/-- Shards sum exactly, and the union is rounded once. -/
theorem exactSum_add (s t : Multiset K) : R.exactSum (s + t) = R.rnd (s.sum + t.sum) := by
  simp [exactSum, Multiset.sum_add]

theorem exactSum_nonneg (s : Multiset K) (h : ∀ x ∈ s, 0 ≤ x) : 0 ≤ R.exactSum s :=
  R.rnd_nonneg (Multiset.sum_nonneg h)

/-- An exact sum of positive representable values over a non-empty bag is
positive: it is at least any one of them. -/
theorem exactSum_pos (s : Multiset K) (h : ∀ x ∈ s, 0 < x ∧ R.rnd x = x) (hs : s ≠ 0) :
    0 < R.exactSum s := by
  obtain ⟨x, hx⟩ := Multiset.exists_mem_of_ne_zero hs
  have hle : x ≤ s.sum := Multiset.single_le_sum (fun y hy => (h y hy).1.le) x hx
  have := R.mono hle
  rw [(h x hx).2] at this
  exact lt_of_lt_of_le (h x hx).1 this

end Rounding

section Math

variable {K : Type*} [Field K] [LinearOrder K] [IsStrictOrderedRing K]

/-- `math.abs` is exact, and non-negative. -/
theorem abs_nonneg (a : K) : 0 ≤ |a| := _root_.abs_nonneg a

/-- `math.abs` keeps non-zero. -/
theorem abs_ne_zero {a : K} (h : a ≠ 0) : |a| ≠ 0 := _root_.abs_ne_zero.mpr h

/-- `math.abs` keeps one. -/
theorem abs_one : |(1 : K)| = 1 := _root_.abs_one

end Math

/-- A rounded `math.sqrt` is non-negative. -/
theorem Rounding.sqrt_nonneg (R : Rounding ℝ) (a : ℝ) : 0 ≤ R.rnd (Real.sqrt a) :=
  R.rnd_nonneg (Real.sqrt_nonneg a)

/-- A rounded `math.sqrt` of a positive representable value is positive:
the root lies between the value and one, both representable. -/
theorem Rounding.sqrt_pos (R : Rounding ℝ) {a : ℝ} (ha : 0 < a) (hr : R.rnd a = a)
    (h1 : R.rnd 1 = 1) : 0 < R.rnd (Real.sqrt a) := by
  rcases le_total a 1 with h | h
  · have : a ≤ Real.sqrt a := by
      rw [Real.le_sqrt ha.le ha.le]; nlinarith
    have hm := R.mono this
    rw [hr] at hm
    exact lt_of_lt_of_le ha hm
  · have : 1 ≤ Real.sqrt a := Real.one_le_sqrt.mpr h
    have hm := R.mono this
    rw [h1] at hm
    exact lt_of_lt_of_le one_pos hm

/-- A rounded `math.sqrt` of one is one. -/
theorem Rounding.sqrt_one (R : Rounding ℝ) (h1 : R.rnd 1 = 1) : R.rnd (Real.sqrt 1) = 1 := by
  simpa using h1

/-- A rounded `math.exp` is non-negative; not positive, since it
underflows to zero. -/
theorem Rounding.exp_nonneg (R : Rounding ℝ) (a : ℝ) : 0 ≤ R.rnd (Real.exp a) :=
  R.rnd_nonneg (Real.exp_pos a).le

/-- `math.mod` by a positive divisor is non-negative: floor division's
remainder has the divisor's sign. -/
theorem fmod_nonneg (a : ℤ) {b : ℤ} (hb : 0 < b) : 0 ≤ Int.fmod a b :=
  Int.fmod_nonneg_of_pos a hb

/-- A real power of a non-negative base is non-negative. -/
theorem Rounding.rpow_nonneg (R : Rounding ℝ) {a : ℝ} (ha : 0 ≤ a) (y : ℝ) :
    0 ≤ R.rnd (a ^ y) :=
  R.rnd_nonneg (Real.rpow_nonneg ha y)

namespace Rounding

variable {K : Type*} [Field K] [LinearOrder K] [IsStrictOrderedRing K] (R : Rounding K)

/-- An `int` read as a rounded `real` keeps non-negative. -/
theorem intCast_nonneg {n : ℤ} (hn : 0 ≤ n) : 0 ≤ R.rnd (n : K) :=
  R.rnd_nonneg (by exact_mod_cast hn)

/-- An `int` read as a rounded `real` keeps non-zero, where one and minus
one are representable: a non-zero integer is at least one in size, and
rounding is monotone. -/
theorem intCast_ne_zero (h1 : R.rnd 1 = 1) (hm1 : R.rnd (-1) = -1) {n : ℤ} (hn : n ≠ 0) :
    R.rnd (n : K) ≠ 0 := by
  rcases lt_or_gt_of_ne hn with h | h
  · have hle : (n : K) ≤ -1 := by exact_mod_cast Int.le_sub_one_of_lt h
    have hm := R.mono hle
    rw [hm1] at hm
    linarith
  · have hle : (1 : K) ≤ n := by exact_mod_cast h
    have hm := R.mono hle
    rw [h1] at hm
    linarith

omit [IsStrictOrderedRing K] in
/-- An `int` one read as a rounded `real` is one. -/
theorem intCast_one (h1 : R.rnd 1 = 1) : R.rnd ((1 : ℤ) : K) = 1 := by simpa using h1

end Rounding

/-- A fiber, never empty, has a positive count. -/
theorem card_pos {α : Type*} {s : Multiset α} (hs : s ≠ 0) : 0 < Multiset.card s :=
  Multiset.card_pos.mpr hs

end Mensura.Expr
