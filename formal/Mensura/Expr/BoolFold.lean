/-
Boolean folding and the reasoned `invalid` (ADR 0079,
`docs/decisions/0079-invalid-reasons.md`, "Formal backing").

ADR 0077 folds a closed expression to the value evaluation computes.
ADR 0079 extends the folding to the boolean operators: a comparison of
two operands that fold, and `not`, `and`, `or` over operands that fold.
A connective folds only when every operand does, since `and` and `or`
are strict.  This module states that the extension keeps the premise:
if every operand folds to the value it evaluates to, so does the
expression (`fold_sound`).  An operand's folded value is a present
value or the failed one, so a failure folds too, and wins as it does in
evaluation.

`invalid "msg"` is an ordinary failure: it evaluates to `failed`,
whatever its reason (`eval_invalid`, `eval_invalid_reason`).  With the
branch-taken lemma `ite_of_fold_true` / `ite_of_fold_false`, an `if`
whose condition folds has the value of the branch it takes, which is
decision 4's typing.

The scalars are any linear order, so `int`, `real`, and a quantity in
base units are covered at once; a comparison is exact, so no rounding
enters.  Values carry both markers through `Guard.St`.
-/

module

public import Mensura.Expr.Guard

@[expose] public section

namespace Mensura.Expr.BoolFold

open Mensura.Expr.Guard

/-- The comparison operators. -/
inductive Cmp where
  | lt | le | gt | ge | eq | ne

/-- A comparison of two present values, exactly. -/
def Cmp.eval {K : Type*} [LinearOrder K] : Cmp → K → K → Bool
  | .lt, a, b => decide (a < b)
  | .le, a, b => decide (a ≤ b)
  | .gt, a, b => decide (a > b)
  | .ge, a, b => decide (a ≥ b)
  | .eq, a, b => decide (a = b)
  | .ne, a, b => decide (a ≠ b)

/-- The boolean fragment of ADR 0079 decision 3 over operands named by
`ι`, with the boolean literals and the reasoned `invalid`. -/
inductive Cond (ι : Type*) where
  | cmp (c : Cmp) (a b : ι)
  | lit (b : Bool)
  | not (c : Cond ι)
  | and (c d : Cond ι)
  | or (c d : Cond ι)
  | invalid (reason : String)

variable {ι K : Type*} [LinearOrder K]

/-- Evaluation under a valuation of the operands: every operator is
lifted over both markers, strictly (`St.map2`), and `invalid` is the
failed value. -/
def eval (ρ : ι → St K) : Cond ι → St Bool
  | .cmp c a b => St.map2 c.eval (ρ a) (ρ b)
  | .lit b => .ok b
  | .not c => St.map (fun x => !x) (eval ρ c)
  | .and c d => St.map2 (fun x y => x && y) (eval ρ c) (eval ρ d)
  | .or c d => St.map2 (fun x y => x || y) (eval ρ c) (eval ρ d)
  | .invalid _ => .failed

/-- Folding, given what the checker knows of each operand: its value, or
nothing.  A connective folds only when every operand does. -/
def fold (κ : ι → Option (St K)) : Cond ι → Option (St Bool)
  | .cmp c a b => (κ a).bind fun x => (κ b).map fun y => St.map2 c.eval x y
  | .lit b => some (.ok b)
  | .not c => (fold κ c).map (St.map fun x => !x)
  | .and c d =>
      (fold κ c).bind fun x => (fold κ d).map fun y => St.map2 (fun x y => x && y) x y
  | .or c d =>
      (fold κ c).bind fun x => (fold κ d).map fun y => St.map2 (fun x y => x || y) x y
  | .invalid _ => some .failed

/-- **Boolean folding.**  If every operand that folds folds to the value
it evaluates to, every condition that folds folds to the value it
evaluates to. -/
theorem fold_sound {ρ : ι → St K} {κ : ι → Option (St K)}
    (hκ : ∀ i x, κ i = some x → ρ i = x) :
    ∀ (c : Cond ι) {s : St Bool}, fold κ c = some s → eval ρ c = s
  | .cmp c a b, s, h => by
      simp only [fold, Option.bind_eq_some_iff, Option.map_eq_some_iff] at h
      obtain ⟨x, hx, y, hy, rfl⟩ := h
      simp [eval, hκ a x hx, hκ b y hy]
  | .lit b, s, h => by
      simp only [fold, Option.some.injEq] at h
      simp [eval, h]
  | .not c, s, h => by
      simp only [fold, Option.map_eq_some_iff] at h
      obtain ⟨x, hx, rfl⟩ := h
      simp [eval, fold_sound hκ c hx]
  | .and c d, s, h => by
      simp only [fold, Option.bind_eq_some_iff, Option.map_eq_some_iff] at h
      obtain ⟨x, hx, y, hy, rfl⟩ := h
      simp [eval, fold_sound hκ c hx, fold_sound hκ d hy]
  | .or c d, s, h => by
      simp only [fold, Option.bind_eq_some_iff, Option.map_eq_some_iff] at h
      obtain ⟨x, hx, y, hy, rfl⟩ := h
      simp [eval, fold_sound hκ c hx, fold_sound hκ d hy]
  | .invalid _, s, h => by
      simp only [fold, Option.some.injEq] at h
      simp [eval, h]

/-- `invalid "msg"` evaluates to the failed value. -/
@[simp] theorem eval_invalid (ρ : ι → St K) (reason : String) :
    eval ρ (.invalid reason) = .failed := rfl

/-- The reason never reaches the value: it is compile-time only
(ADR 0079 decision 6). -/
theorem eval_invalid_reason (ρ : ι → St K) (r r' : String) :
    eval ρ (.invalid r) = eval ρ (.invalid r') := rfl

/-- An `if` over a total condition. -/
def ite {β : Type*} (c : Bool) (a b : β) : β := if c then a else b

/-- A condition that folds to `true` takes the `then` branch. -/
theorem ite_of_fold_true {β : Type*} {ρ : ι → St K} {κ : ι → Option (St K)}
    (hκ : ∀ i x, κ i = some x → ρ i = x) {c : Cond ι}
    (h : fold κ c = some (.ok true)) (a b : β) :
    eval ρ c = .ok true ∧ ite true a b = a :=
  ⟨fold_sound hκ c h, rfl⟩

/-- A condition that folds to `false` takes the `else` branch. -/
theorem ite_of_fold_false {β : Type*} {ρ : ι → St K} {κ : ι → Option (St K)}
    (hκ : ∀ i x, κ i = some x → ρ i = x) {c : Cond ι}
    (h : fold κ c = some (.ok false)) (a b : β) :
    eval ρ c = .ok false ∧ ite false a b = b :=
  ⟨fold_sound hκ c h, rfl⟩

end Mensura.Expr.BoolFold
