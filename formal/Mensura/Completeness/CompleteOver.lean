/-
Completeness propagation for the key-merging boundary (ADR 0023,
`docs/decisions/0023-completeness-consumed-by-the-reducer.md`).

The `Exhaustive` fact of `Mensura.Rectangle` is domain-relative and fully
mechanized; the ADR 0017 `complete_over` fact is *population*-relative and was
left unmechanized (see the doc comment on `Mensura.Exhaustive`).  This file
gives it the honest mechanization: completeness is relative to a **reference
table** `R` that stands for the intended full population, and a table `T` is
complete when it has a row wherever the reference does.

Two results seed ADR 0023.  First, `demote` (the algebra's `demote`,
`Mensura.demote`) **propagates** completeness from the fine key `K × D` to
the coarse key `K`, *relative to a reference that coarsens with the table*
(`demote_completeWrt`).  ADR 0035 sharpens what that does and does not
give: the fact the checker's qualifier tracks is fiber-level completeness
against a **fixed** reference, and that fact does not survive a genuine
coarsening (the fiber-gap counterexample recorded at the end of this
file), which is why the checker clears the qualifier at a coarsening
`demote` and the establishment step sits after it.  The *demand* stays on the reducing `map_bags` downstream,
and `demote` remains responsible only for its lineage break
(`demote_not_preservesDisjoint`).

Second, the **trivial discharge at `card <= 1`**: `CompleteWrt` is key
coverage (no key the population has is absent), but the fact a *fold* needs
is fiber-level (no group it folds is partial), mechanized here as
`FiberCompleteWrt`.  When the population itself is `Functional` (ADR 0001's
identity discipline: at most one observation per identity exists in the
world) and the table holds only genuine observations, every present key
carries its whole fiber (`fiberCompleteWrt_of_functional`): a singleton
group is either absent or whole, never partial.  This is the base case the
checker uses to accept a reducing `map_bags` over a `singletons` store's
full key with no establishment step (ADR 0022 / 0023), and, applied at the
post-move key, it is also what re-derives the qualifier when a key move's
result is graded `singletons` (ADR 0035), keeping `promote`/`demote` a
true inverse pair on the whole qualifier vector.
-/

module

public import Mensura.Core.Ops
public import Mensura.Reshape
public import Mensura.Laws
public import Mensura.Completeness.FiberMap

@[expose] public section

namespace Mensura

variable {K H : Type _} {σ : H → Type}
variable {D : Type _} [Fintype D]

/-- **Population-relative completeness** (ADR 0017 `complete_over`, mechanized).
`T` is complete with respect to a reference table `R` when every key present in
`R` is present in `T`: no row the population has is missing from `T`.  The
reference `R` is what "should be there"; `complete_over(k)` is the instance
where `R` and `T` are keyed by the coarsening `k`. -/
def CompleteWrt (R T : Table K H σ) : Prop := ∀ k, R.Present k → T.Present k

/-- Reflexivity: every table is complete with respect to itself. -/
theorem completeWrt_refl (T : Table K H σ) : CompleteWrt T T := fun _ h => h

/-- **`demote` propagates reference-relative completeness (ADR 0023).**  If
`T` is complete with respect to a reference `R` at the fine key `K × D`,
then `demote T` is complete with respect to `demote R` at the coarse key
`K`.  Coarsening keeps "nothing is missing": a coarse group is present
exactly when some fine key in its fibre is present, and completeness
carries that fine presence from `R` to `T`.  Note the reference coarsens
**with** the table; this is *not* the fact the checker's qualifier tracks
(fiber-level completeness against a fixed reference, which a coarsening
destroys: the counterexample at the end of this file, ADR 0035). -/
theorem demote_completeWrt {R T : Table (K × D) H σ}
    (h : CompleteWrt R T) : CompleteWrt (demote R) (demote T) := by
  intro k hR
  simp only [Table.Present, demote] at hR ⊢
  contrapose hR
  rw [Finset.sum_eq_zero_iff] at hR ⊢
  intro d _
  have hT : (T.rows (k, d)).map (fun f => Row.elim f (fun _ => some d)) = 0 :=
    hR d (Finset.mem_univ d)
  rw [Multiset.map_eq_zero] at hT ⊢
  by_contra hR0
  exact absurd hT (h (k, d) hR0)

/-- **Fiber-level completeness**: every key present in `T` carries its whole
population fiber.  This is the fact a reducing `map_bags` needs for the rows
it emits (a fold over a partial group is silently wrong); it is weaker than
`CompleteWrt` in that it says nothing about keys absent from `T` (an absent
key manifests as an absent output row, not a wrong value). -/
def FiberCompleteWrt (R T : Table K H σ) : Prop :=
  ∀ k, T.Present k → T.rows k = R.rows k

/-- **Trivial discharge at `card <= 1` (ADR 0023).**  If the intended
population `R` is `Functional` (ADR 0001's identity discipline as a fact about
the world: an identity is observed once or not at all) and `T` holds only
genuine observations (`T.rows k ≤ R.rows k`), then every present key of `T`
carries its whole fiber: at `card <= 1` there is no middle ground between an
absent group and a whole one.  This backs the checker rule that a reducing
`map_bags` over a `singletons` store's full key needs no establishment step.
It does *not* give key coverage (`CompleteWrt R T`): whole keys may still be
absent from `T`, and coarsening converts exactly that absence into a fiber
gap, which is where `demote_completeWrt` and the reference take over. -/
theorem fiberCompleteWrt_of_functional {R T : Table K H σ}
    (hR : Functional R) (hsub : ∀ k, T.rows k ≤ R.rows k) :
    FiberCompleteWrt R T := by
  intro k hk
  have hk' : T.rows k ≠ 0 := hk
  have hcard : (R.rows k).card ≤ (T.rows k).card := by
    have h1 : (R.rows k).card ≤ 1 := hR k
    have h2 : 0 < (T.rows k).card := Multiset.card_pos.mpr hk'
    omega
  exact Multiset.eq_of_le_of_card_le (hsub k) hcard

/-- **Exhaustiveness of the demoted axis** (ADR 0020's `exhaustive(A)`,
mechanized): no fine key the population has is absent from `T`.  This is
exactly the absence that the coarsening below would otherwise turn into a
gap inside a coarse fiber. -/
def ExhaustiveOn (R T : Table (K × D) H σ) : Prop :=
  ∀ k d, R.Present (k, d) → T.Present (k, d)

/-- **`demote` preserves fiber completeness along an exhaustive axis**
(ADR 0035, decision 6).  Fiber completeness at the fine key together with
exhaustiveness of the demoted axis gives fiber completeness at the coarse
key.

The coarse bag is the sum of the fine fibers over `D`, so it suffices that
the summands agree.  Where `T` has the fine key, fiber completeness makes
its fiber whole; where `T` lacks it, exhaustiveness says the population
lacks it too, so both summands are empty.  No key of `T` is left carrying
a partial bag, which is what a reducing `map_bags` needs.

This is the composition the checker performs when every demoted column
carries `exhaustive`.  Drop the hypothesis and the fiber-gap witness
recorded below applies: it fails exactly `ExhaustiveOn`. -/
theorem demote_fiberCompleteWrt_of_exhaustive {R T : Table (K × D) H σ}
    (hfib : FiberCompleteWrt R T) (hex : ExhaustiveOn R T) :
    FiberCompleteWrt (demote R) (demote T) := by
  intro k _
  simp only [demote]
  refine Finset.sum_congr rfl (fun d _ => ?_)
  by_cases hT : T.Present (k, d)
  · rw [hfib (k, d) hT]
  · have hR : ¬ R.Present (k, d) := fun h => hT (hex k d h)
    simp only [Table.Present, not_not] at hT hR
    rw [hT, hR]

/-! **`demote` does not preserve fiber-level completeness (ADR 0035).**
Against a fixed reference, "every present group is whole" is destroyed by
a genuine coarsening.  `FiberCompleteWrt` never constrains a key *absent*
from `T`, and `demote` merges exactly that absence into a coarse fiber,
where it becomes a gap.  Witness: over key `Unit × Bool`, let the
population `R` hold one row at each of `((), false)` and `((), true)`,
and let `T` hold only the `false` row.  `FiberCompleteWrt R T` holds
(the one present key carries its whole fiber), yet after `demote` the
single coarse key `()` is present in `demote T` with a one-row bag where
`demote R`'s has two, so `FiberCompleteWrt (demote R) (demote T)` fails.

Contrast `demote_completeWrt` above, which is true because its reference
coarsens *with* the table.  The checker tracks the fixed-reference fact,
so a coarsening `demote` clears the qualifier and the establishment step
sits after it; the clearing is conservative and needs no lemma
(ADR 0021).  Mechanizing this witness as `demote_not_fiberCompleteWrt`
is recorded in ADR 0035 as the slice's open formal item, alongside the
`promote` preservation row. -/

/-! ### A fact at a coarser key (ADR 0083)

A table keyed by `K × D` is *complete at `K`* when its coarsening to `K`
is fiber complete: `FiberCompleteWrt (demote R) (demote T)`.  This is the
fact `assume { complete }` states at key `K`, read after a `promote` has
refined the key to `K × D`.  The three results below are what let the
checker carry it through a `promote`, a reducer at the finer key, and the
`demote` back, so that a round trip regrouping the same rows needs one
establishment step, not two.

The fact at the finer key alone is not enough: it permits a whole
`(k, d)` group to be absent, and the `demote` back merges that absence
into `k`'s bag (the fiber-gap witness above).  The coarse fact rules it
out, because a coarse bag that is whole holds every fine group of its
key. -/

variable {H' : Type _} {σ' : H' → Type}

/-- A present fine key makes its coarse key present. -/
theorem demote_present_of_present {T : Table (K × D) H σ} {k : K} {d : D}
    (h : T.Present (k, d)) : (demote T).Present k := by
  simp only [Table.Present, demote] at h ⊢
  rw [Ne, Finset.sum_eq_zero_iff]
  intro hall
  exact h (Multiset.map_eq_zero.mp (hall d (Finset.mem_univ d)))

variable [DecidableEq D]

/-- Equal coarse bags have equal fine bags: `promote` recovers each fine
bag from the coarse one (`promote_demote`). -/
theorem rows_eq_of_demote_rows_eq {R T : Table (K × D) H σ} {k : K}
    (h : (demote T).rows k = (demote R).rows k) (d : D) :
    T.rows (k, d) = R.rows (k, d) := by
  have hT : (promote (demote T)).rows (k, d) = T.rows (k, d) := by
    rw [promote_demote]
  have hR : (promote (demote R)).rows (k, d) = R.rows (k, d) := by
    rw [promote_demote]
  rw [← hT, ← hR]
  simp only [promote, h]

/-- **A coarse fact gives the fact at the current key.**  Completeness at
`K` implies completeness at the finer `K × D`: a present fine key lies in
a present coarse key, whose whole bag holds the whole fine bag.  With
`promote_keeps_coarse` this is the `promote` preservation row that ADR
0035 recorded as open, and it is what lets the checker read a coarse fact
as `Complete` at any key that contains it. -/
theorem fiberCompleteWrt_of_demote {R T : Table (K × D) H σ}
    (h : FiberCompleteWrt (demote R) (demote T)) : FiberCompleteWrt R T := by
  rintro ⟨k, d⟩ hk
  exact rows_eq_of_demote_rows_eq (h k (demote_present_of_present hk)) d

/-- **`promote` keeps a fact at the key it refines.**  A table complete at
its current key `K`, promoted by a total column, is complete at `K`: the
coarsening of the promoted table is the table itself (`demote_promote`).
The totality hypotheses are the pair's inverse-domain side condition,
which the checker enforces at `promote`. -/
theorem promote_keeps_coarse
    {R T : Table K (H ⊕ Unit) (Sum.elim σ (fun _ => D))}
    (hR : ∀ k, ∀ f ∈ R.rows k, f (Sum.inr ()) ≠ none)
    (hT : ∀ k, ∀ f ∈ T.rows k, f (Sum.inr ()) ≠ none)
    (h : FiberCompleteWrt R T) :
    FiberCompleteWrt (demote (promote R)) (demote (promote T)) := by
  rwa [demote_promote hR, demote_promote hT]

/-- **`promote` preserves completeness** (the ADR 0035 open row): a table
complete at its key and promoted by a total column is complete at the
refined key. -/
theorem promote_fiberCompleteWrt
    {R T : Table K (H ⊕ Unit) (Sum.elim σ (fun _ => D))}
    (hR : ∀ k, ∀ f ∈ R.rows k, f (Sum.inr ()) ≠ none)
    (hT : ∀ k, ∀ f ∈ T.rows k, f (Sum.inr ()) ≠ none)
    (h : FiberCompleteWrt R T) :
    FiberCompleteWrt (promote R) (promote T) :=
  fiberCompleteWrt_of_demote (promote_keeps_coarse hR hT h)

/-- **A strict fiber map at the finer key keeps a coarse fact.**  If `T`
is complete at `K`, then so is `fiberMap Φ T` against the population
`fiberMap Φ R`, for any strict `Φ` (one that emits nothing for an empty
bag).  A reducing `map_bags` is such a map, so its output, demoted back to
`K`, is fiber complete: the reducer ran over whole fine bags, and no fine
group of a present coarse key was absent.

Strictness is needed: a present output key must come from a present
input key, or the coarse fact says nothing about it. -/
theorem demote_fiberMap_fiberCompleteWrt {R T : Table (K × D) H σ}
    {Φ : K × D → Multiset (Row H σ) → Multiset (Row H' σ')} (hΦ : Strict Φ)
    (h : FiberCompleteWrt (demote R) (demote T)) :
    FiberCompleteWrt (demote (fiberMap Φ R)) (demote (fiberMap Φ T)) := by
  intro k hk
  have hpres : (demote T).Present k := by
    simp only [Table.Present, demote, fiberMap] at hk
    rw [Ne, Finset.sum_eq_zero_iff] at hk
    push Not at hk
    obtain ⟨d, _, hd⟩ := hk
    refine demote_present_of_present (d := d) (fun h0 => hd ?_)
    rw [h0, hΦ, Multiset.map_zero]
  have hfib := h k hpres
  simp only [demote, fiberMap]
  refine Finset.sum_congr rfl (fun d _ => ?_)
  rw [rows_eq_of_demote_rows_eq hfib d]

/-- **A row-wise stage keeps a coarse fact.**  Every `flatMap` is a strict
fiber map (the bind of an empty bag is empty), so the row-wise stages,
`filter`, `flat_map`, `lookup`, and `lookup_total`, keep completeness at a
coarser key exactly as a reducer does. -/
theorem demote_flatMap_fiberCompleteWrt {R T : Table (K × D) H σ}
    (φ : K × D → Row H σ → Multiset (Row H' σ'))
    (h : FiberCompleteWrt (demote R) (demote T)) :
    FiberCompleteWrt (demote (flatMap φ R)) (demote (flatMap φ T)) := by
  rw [flatMap_eq_fiberMap]
  exact demote_fiberMap_fiberCompleteWrt
    (Φ := fun k m => m.bind (φ k)) (fun _ => Multiset.zero_bind _) h

/-- `filter` keeps a coarse fact. -/
theorem demote_filter_fiberCompleteWrt {R T : Table (K × D) H σ}
    (p : K × D → Row H σ → Bool)
    (h : FiberCompleteWrt (demote R) (demote T)) :
    FiberCompleteWrt (demote (filter p R)) (demote (filter p T)) :=
  demote_flatMap_fiberCompleteWrt _ h

section Lookup

variable {U G : Type _} {τ : G → Type}

/-- `lookup` keeps a coarse fact. -/
theorem demote_lookup_fiberCompleteWrt {R T : Table (K × D) H σ}
    (key : K × D → U) (right : Table U G τ)
    (h : FiberCompleteWrt (demote R) (demote T)) :
    FiberCompleteWrt (demote (lookup key right R)) (demote (lookup key right T)) :=
  demote_flatMap_fiberCompleteWrt _ h

/-- `lookup_total` keeps a coarse fact. -/
theorem demote_lookupTotal_fiberCompleteWrt {R T : Table (K × D) H σ}
    (key : K × D → U) (right : Table U G τ)
    (h : FiberCompleteWrt (demote R) (demote T)) :
    FiberCompleteWrt (demote (lookupTotal key right R))
      (demote (lookupTotal key right T)) :=
  demote_flatMap_fiberCompleteWrt _ h

end Lookup

end Mensura
