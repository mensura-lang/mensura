/-
The arranged structure: fiber content lifted from the bag monad to the list
monad, the inclusive and exclusive scans over it, and their coherence with the
fold (ADR 0029 Stage 2, ADR 0031 Decision 7).

Main Source:  Chapter 5, the "grouped and arranged" section, of F. A. N. Verri
(2026). Data Science Project: An Inductive Learning Approach. Version v1.0.0.
Victoria, British Columbia, Canada: Leanpub. doi: 10.5281/zenodo.14498010.
url: https://leanpub.com/dsp.

## Why new structure is needed at all

`Mensura.Core.Defs` argues *for* multisets: the chapter calls the order of
nested rows "arbitrary but fixed", and a multiset is exactly that, so the model
declines to assert an order it never uses.  That argument is right, and it is
precisely why neither a scan nor a positional map is expressible over a
`Multiset`: both read the order.  So the ordered verbs need an arrangement, and
this file supplies it without weakening the substrate: a `Table`'s content stays
a `Multiset`, and an arrangement is a *relation* between that content and a list
of the same elements.

## Why the arrangement is a relation, not a sort

The obvious route is `Multiset.sort`, and it does not work.  `Multiset.sort`
demands `Std.Antisymm r` as an *instance* on the element type, and for a
key-induced order (`r a b := key a <= key b`) antisymmetry is exactly the
statement that the key is injective.  ADR 0029's Tier 1 supplies that only
*within a fiber* (two rows in different fibers routinely share a key), and a
per-fiber fact cannot produce a global instance.

`IsArrangement` therefore states the property and splits the two obligations
that `Multiset.sort` conflates:

* **existence** needs no hypothesis at all, because `List.pairwise_mergeSort'`
  asks only for totality and transitivity (`exists_isArrangement`);
* **uniqueness** is Tier 1, and it goes through `List.Perm.eq_of_pairwise`,
  whose antisymmetry argument is a *pointwise hypothesis on the members* rather
  than an instance.  That is what per-fiber injectivity discharges
  (`IsArrangement.unique`).

Splitting them is not a workaround.  It is the honest shape of the surface
obligation: a scan is always *defined*, and it is *deterministic* exactly when
the key has no ties.

## One `scanl`, two scans

`List.scanl f e l` has length `l.length + 1` and carries the seed at position
zero, so it is natively "exclusive plus a final total".  Both surface forms are
slices of it:

    scanBag    op e l = (l.scanl op e).tail       -- inclusive: 1..i
    prescanBag op e l = (l.scanl op e).dropLast   -- exclusive: 1..i-1

So ADR 0031's demand that the two forms cohere is list slicing rather than a
second induction, and `lag`'s missing first row *falls out* of `dropLast` at the
`Option` completion: the exclusive scan's first entry folds the empty prefix,
which for a combiner with no identity is absent.  The missingness is not
designed.

## Which coherence claims exist, and for which combiners

`Multiset.fold` requires `Std.Commutative`, so the fold a scan could cohere
*with* does not exist for every row of the surface's combiner table:

* commutative monoid (`+`, `*`, `or`, `and`): full coherence, `scanBag`'s last
  element is `foldBag` (`scanBag_getLast_eq_foldBag`);
* commutative semigroup (binary `<<` and `>>`): full coherence through the
  `Option` completion (`scanBag_getLast_eq_foldBagOpt`);
* the associative-only tacks (`<:`, `:>`): **no `foldBag` exists**, so there is
  no coherence theorem to state, only the intrinsic `getLast = foldl` fact.
  This is the formal content of the surface rule that a tack is admitted under
  `scan` and rejected under `fold` (ADR 0031 Decision 6): it is not a taste, it
  is that `Multiset.fold` does not typecheck.

Note what coherence does *not* need: injectivity.  Ties may permute the
arrangement, but an associative-commutative combiner cannot observe the
difference, so the *total* is determined even when the intermediates are not.
That asymmetry is exactly why `fold` needs no order and `scan` does.
-/

module

public import Mensura.Fold
public import Mensura.Reshape

@[expose] public section

namespace Mensura

variable {K H : Type _} {σ : H → Type}
variable {α ω : Type _}

/-! ## The arrangement of a fiber -/

/-- A list `l` *arranges* the bag `m` by `key` when it holds exactly `m`'s
elements and its keys are non-decreasing.  Stated as a relation rather than as a
chosen sort, because existence and uniqueness have different hypotheses: every
fiber can be arranged, but only a tie-free key arranges it uniquely. -/
def IsArrangement [LinearOrder ω] (key : α → ω) (m : Multiset α) (l : List α) :
    Prop :=
  (l : Multiset α) = m ∧ l.Pairwise (key ⁻¹'o (· ≤ ·))

/-- **Every fiber can be arranged**, with no hypothesis on the key.  Merge sort
at the key-induced order supplies the witness: `List.pairwise_mergeSort'` asks
only for totality and transitivity, both of which a `LinearOrder` gives through
`Order.Preimage`, and neither of which mentions ties.  This is the half of
`Multiset.sort` that survives without antisymmetry. -/
theorem exists_isArrangement [LinearOrder ω] (key : α → ω) (m : Multiset α) :
    ∃ l, IsArrangement key m l := by
  induction m using Quot.inductionOn with
  | _ l =>
    refine ⟨l.mergeSort fun a b => decide (key a ≤ key b), ?_, ?_⟩
    · exact Quot.sound (List.mergeSort_perm _ _)
    · exact List.pairwise_mergeSort' (key ⁻¹'o (· ≤ ·)) l

/-- **The Tier 1 determinism theorem.**  A key that is injective *on the fiber*
arranges it uniquely.  The proof goes through `List.Perm.eq_of_pairwise`, whose
antisymmetry argument is a pointwise hypothesis about the members rather than an
instance on the type: that is what makes a per-fiber fact usable, and it is why
`Multiset.sort` (which wants `Std.Antisymm` as an instance) cannot state this.

Two rows with equal keys would be interchangeable in the arrangement, so
injectivity is not merely sufficient here, it is what the conclusion is about
(ADR 0029 Decision 11's tie model, tier 1). -/
theorem IsArrangement.unique [LinearOrder ω] (key : α → ω) {m : Multiset α}
    (hinj : Set.InjOn key {a | a ∈ m}) {l₁ l₂ : List α}
    (h₁ : IsArrangement key m l₁) (h₂ : IsArrangement key m l₂) : l₁ = l₂ := by
  have hperm : l₁.Perm l₂ := Multiset.coe_eq_coe.mp (h₁.1.trans h₂.1.symm)
  refine List.Perm.eq_of_pairwise (fun a b ha hb hab hba => ?_) h₁.2 h₂.2 hperm
  have ham : a ∈ m := by rw [← h₁.1]; exact ha
  have hbm : b ∈ m := by rw [← h₂.1]; exact hb
  exact hinj ham hbm (le_antisymm hab hba)

/-- The canonical arrangement, chosen once so downstream statements need not
carry a witness.  `Classical.choice` is inside the axiom gate (ADR 0021), and
`arrangeList` below is the computable companion for the executable story. -/
noncomputable def arrange [LinearOrder ω] (key : α → ω) (m : Multiset α) :
    List α :=
  (exists_isArrangement key m).choose

theorem arrange_spec [LinearOrder ω] (key : α → ω) (m : Multiset α) :
    IsArrangement key m (arrange key m) :=
  (exists_isArrangement key m).choose_spec

/-- Under Tier 1 the canonical choice is the *only* choice, so `arrange` is
deterministic and any arrangement a reader exhibits is that one. -/
theorem arrange_eq_of_injOn [LinearOrder ω] (key : α → ω) {m : Multiset α}
    (hinj : Set.InjOn key {a | a ∈ m}) {l : List α}
    (h : IsArrangement key m l) : arrange key m = l :=
  IsArrangement.unique key hinj (arrange_spec key m) h

@[simp] theorem arrange_coe [LinearOrder ω] (key : α → ω) (m : Multiset α) :
    ((arrange key m : List α) : Multiset α) = m := (arrange_spec key m).1

@[simp] theorem arrange_length [LinearOrder ω] (key : α → ω) (m : Multiset α) :
    (arrange key m).length = Multiset.card m := by
  conv_rhs => rw [← arrange_coe key m]
  exact (Multiset.coe_card _).symm

/-- The computable arrangement of a list: merge sort at the key-induced order.
`arrange` is for reasoning (it picks a witness classically); this is what an
executor runs, and `arrangeList_isArrangement` says they agree on the property. -/
def arrangeList [LinearOrder ω] (key : α → ω) (l : List α) : List α :=
  l.mergeSort fun a b => decide (key a ≤ key b)

theorem arrangeList_isArrangement [LinearOrder ω] (key : α → ω) (l : List α) :
    IsArrangement key (l : Multiset α) (arrangeList key l) :=
  ⟨Quot.sound (List.mergeSort_perm _ _),
   List.pairwise_mergeSort' (key ⁻¹'o (· ≤ ·)) l⟩

/-! ## The two scans, as slices of one `List.scanl`

`List.scanl op e l` has length `l.length + 1`: the seed at position zero, then
one entry per element.  Dropping the seed gives the inclusive scan, dropping the
final total gives the exclusive one.  Everything about how the two relate is
therefore slicing, not induction. -/

/-- The **inclusive** scan: position `i` carries the fold of elements `1..i`.
No typeclass is required to define it; the laws enter only where a theorem needs
them. -/
def scanBag (op : α → α → α) (e : α) (l : List α) : List α :=
  (l.scanl op e).tail

/-- The **exclusive** scan (Blelloch's prescan): position `i` carries the fold of
the proper prefix `1..i-1`, so the first entry folds the empty prefix.  For a
combiner with an identity that is the identity; for one without, it is absent,
which is where `lag`'s missing first row comes from. -/
def prescanBag (op : α → α → α) (e : α) (l : List α) : List α :=
  (l.scanl op e).dropLast

@[simp] theorem scanBag_nil (op : α → α → α) (e : α) : scanBag op e [] = [] := by
  simp [scanBag]

@[simp] theorem prescanBag_nil (op : α → α → α) (e : α) :
    prescanBag op e [] = [] := by simp [prescanBag]

@[simp] theorem length_scanBag (op : α → α → α) (e : α) (l : List α) :
    (scanBag op e l).length = l.length := by
  simp [scanBag]

@[simp] theorem length_prescanBag (op : α → α → α) (e : α) (l : List α) :
    (prescanBag op e l).length = l.length := by
  simp [prescanBag]

/-- **The two forms cohere**: the exclusive scan is the inclusive one shifted,
which is ADR 0031's "drop the last element of the inclusive scan, prepend the
identity" read off the shared `scanl`.  Both sides are slices of one list, so
this is bookkeeping rather than a second induction. -/
theorem prescanBag_eq_dropLast_scanl (op : α → α → α) (e : α) (l : List α) :
    prescanBag op e l = (l.scanl op e).dropLast := rfl

theorem scanBag_eq_tail_scanl (op : α → α → α) (e : α) (l : List α) :
    scanBag op e l = (l.scanl op e).tail := rfl

/-! ## Coherence with the fold

"Same combiner, two variants" is a theorem, not a slogan: the scan's last
element is the fold.  It needs commutativity and associativity, because that is
what `Multiset.fold` needs, and it needs *no* injectivity, because a
commutative-associative combiner cannot observe a tie's permutation. -/

/-- **The coherence theorem.**  The last entry of the inclusive scan over any
arrangement of a bag equals the bag's fold.  This is what licenses the surface's
claim that `fold` and `scan` share one combiner table: the ordered variant
refines the unordered one rather than departing from it.

The arrangement is arbitrary, so ties are harmless here: only the *total* is
claimed, and it is order-independent by `foldBag`'s own laws. -/
theorem scanl_getLast_eq_foldBag [LinearOrder ω] (key : α → ω)
    (op : α → α → α) [Std.Commutative op] [Std.Associative op] (e : α)
    {m : Multiset α} {l : List α} (h : IsArrangement key m l)
    (hne : l.scanl op e ≠ []) :
    (l.scanl op e).getLast hne = foldBag op e m := by
  rw [List.getLast_scanl]
  unfold foldBag
  rw [← h.1, Multiset.coe_fold_l]

/-- The coherence theorem for a combiner with no identity in its own domain: the
scan runs in the `Option` completion and its last entry is `foldBagOpt`.  This
is the pair (`<<`, `>>`) whose surface type is total only on a non-empty bag
(`foldBagOpt_isSome_of_ne_zero`). -/
theorem scanl_getLast_eq_foldBagOpt [LinearOrder ω] (key : α → ω)
    (op : α → α → α) [Std.Commutative op] [Std.Associative op]
    {m : Multiset α} {l : List α} (h : IsArrangement key m l)
    (hne : (l.map some).scanl (optionLift op) none ≠ []) :
    ((l.map some).scanl (optionLift op) none).getLast hne = foldBagOpt op m := by
  rw [List.getLast_scanl]
  unfold foldBagOpt foldBag
  rw [← h.1]
  rw [show ((l : Multiset α).map some) = ((l.map some : List (Option α)) : Multiset (Option α)) from
      (Multiset.map_coe some l)]
  rw [Multiset.coe_fold_l]

/-- **The prefix decomposition**, which licenses a parallel scan: scanning a
concatenation is the first part's scan followed by the second part's scan seeded
at the first part's total.  Stage 2's analogue of `foldBag_shards`, and note it
needs no laws at all, because a list scan asserts no order-independence. -/
theorem scanl_append_decomp (op : α → α → α) (e : α) (l₁ l₂ : List α) :
    (l₁ ++ l₂).scanl op e =
      l₁.scanl op e ++ (l₂.scanl op (l₁.foldl op e)).tail :=
  List.scanl_append

/-! ## Tier 1 as a table property

ADR 0029 asks the determinism hypothesis to compose with `Mensura.Functional`
rather than restate it.  It does compose, but the composition is *vacuous*, and
saying so is more useful than implying the ADR's letter and spirit coincide:
`Functional` bounds a key's fiber at one row, so there are no two rows to tie
and any scan over such a fiber is a one-element list.  The substantive
hypothesis is per-fiber injectivity of the order key, below; `Functional`
implies it, and that implication is a compatibility bridge rather than the
content. -/

/-- The order key is injective on every fiber: ADR 0029 Decision 11's tier 1,
as a property of a table rather than of a bare bag. -/
def KeyInjOn [LinearOrder ω] (key : K → Row H σ → ω) (T : Table K H σ) : Prop :=
  ∀ k, Set.InjOn (key k) {r | r ∈ T.rows k}

/-- In a bag of at most one row, any two members are the same row.  The
underlying fact both Tier 1 discharges rest on. -/
theorem eq_of_mem_card_le_one {m : Multiset α} (hm : Multiset.card m ≤ 1)
    {a b : α} (ha : a ∈ m) (hb : b ∈ m) : a = b := by
  -- `card <= 1` leaves only the empty bag and a singleton; the empty case
  -- contradicts membership, and in a singleton both members are its element.
  interval_cases h : Multiset.card m
  · exact absurd (Multiset.card_eq_zero.mp h ▸ ha) (by simp)
  · obtain ⟨c, rfl⟩ := Multiset.card_eq_one.mp h
    rw [Multiset.mem_singleton] at ha hb
    rw [ha, hb]

/-- A bag of at most one row has no two distinct members, so any function is
injective on it. -/
theorem injOn_of_card_le_one {m : Multiset α} (hm : Multiset.card m ≤ 1)
    (f : α → ω) : Set.InjOn f {a | a ∈ m} := fun _ ha _ hb _ =>
  eq_of_mem_card_le_one hm ha hb

/-- `Functional` discharges Tier 1, vacuously: a functional table's fibers hold
at most one row, so no key can tie.  Useful as a compatibility bridge (a
singleton-cardinality store needs no tie ceremony), but it is not evidence that
a scan over a real bag is deterministic. -/
theorem keyInjOn_of_functional [LinearOrder ω] (key : K → Row H σ → ω)
    {T : Table K H σ} (hT : Functional T) : KeyInjOn key T :=
  fun k => injOn_of_card_le_one (hT k) (key k)

/-! ### The substantive discharge: a demoted key component is injective

The vacuous bridge above is not what a real window rests on.  The load-bearing
fact is this: `demote` merges the rows of every key `(k, d)` into the single
output key `k`, tagging each with its own `d` (`Mensura.demote`).  So if the
input was `Functional` -- at most one row per `(k, d)` -- then each output fiber
holds at most one row per tag value, and **the tag column is injective on the
fiber** even though the fiber itself is a genuine multi-row bag.

That is the common shape of a window: a history keyed by `(entity, time)`,
demoted to `entity`, scanned in time order.  The surface tracks exactly this
fact as a *grading* (ADR 0024): a column set over which the table is known
functional, carried unchanged through `demote` because it is a fact about the
flat table rather than about the current key.  So the checker can discharge
Tier 1 by looking up a grading, and this theorem is what licenses that.

Stated on the tag column `Sum.inr ()`, which is where `demote` puts the
demoted component. -/

/-- **A demoted key component is injective on every fiber.**  The substantive
Tier 1 discharge, and the theorem behind the checker's grading rule: a window
over `demote`d content may be arranged by the demoted column with no assumption,
because two rows of one output fiber that agreed on the tag would have been two
rows of one *input* key, which `Functional` forbids.

Unlike `keyInjOn_of_functional` this is not vacuous: the fiber may hold many
rows, and what is bounded is how many share a tag. -/
theorem keyInjOn_demote_tag [Fintype D] [LinearOrder D] [Inhabited D]
    {T : Table (K × D) H σ} (hT : Functional T) :
    KeyInjOn (K := K) (ω := D)
      (fun _ r => (r (Sum.inr ()) : Cell D).getD default) (demote T) := by
  intro k a ha b hb hab
  simp only [Set.mem_ofPred_eq, demote, Multiset.mem_sum, Multiset.mem_map] at ha hb
  obtain ⟨da, -, ra, hra, rfl⟩ := ha
  obtain ⟨db, -, rb, hrb, rfl⟩ := hb
  -- Each row carries its own tag, so the keys agreeing means the tags agree.
  simp only [Row.elim_inr, Option.getD_some] at hab
  subst hab
  -- Now both rows live at the *same* input key, which holds at most one row,
  -- so they are the same row and their elim-images agree.
  rw [eq_of_mem_card_le_one (hT (k, da)) hra hrb]

/-! ### Lexicographic keys: a grading over the union of columns

An order key may be a sequence of components compared lexicographically (ADR
0078).  In the model it is a key into Mathlib's `Lex` of the components'
orders, `OrderDual` where a component is descending, which is a
`LinearOrder`, so every theorem of this file applies to it unchanged.  What is
new is how the checker discharges its injectivity: the current key columns
together with the columns the components project contain a grading, or cover
every column.

Within one fiber the key columns are fixed, so a grading restricted to a fiber
says only that rows agreeing on its attribute columns `G` are the same row
(`GradedOn`).  The discharge then needs each column of `G` to be readable off
the key's value, and a key is injective when such a function of it is
(`Set.InjOn.of_comp`): a sub-tuple determines nothing the tuple does not. -/

/-- The table is **graded on `G` within each fiber**: two rows of one fiber
that agree on every column of `G` are the same row.  This is what a grading
over the key columns and `G` says about a single fiber, where the key columns
are constant. -/
def GradedOn (G : Set H) (T : Table K H σ) : Prop :=
  ∀ k, ∀ a ∈ T.rows k, ∀ b ∈ T.rows k, (∀ h ∈ G, a h = b h) → a = b

/-- `toLex` is a bijection, so a lexicographic key is injective exactly when
the tuple of its components is. -/
theorem injOn_toLex_iff {β γ : Type _} {c : α → β × γ} {s : Set α} :
    Set.InjOn (fun a => toLex (c a)) s ↔ Set.InjOn c s :=
  ⟨fun h _ ha _ hb hab => h ha hb (congrArg toLex hab),
   fun h _ ha _ hb hab => h ha hb (toLex.injective hab)⟩

/-- A demoted table is graded on its tag within each fiber: the grading
`keyInjOn_demote_tag` rests on, stated as a `GradedOn` fact. -/
theorem gradedOn_demote_tag [Fintype D] {T : Table (K × D) H σ}
    (hT : Functional T) :
    GradedOn (Set.singleton (Sum.inr ())) (demote T) := by
  intro k a ha b hb hab
  simp only [demote, Multiset.mem_sum, Multiset.mem_map] at ha hb
  obtain ⟨da, -, ra, hra, rfl⟩ := ha
  obtain ⟨db, -, rb, hrb, rfl⟩ := hb
  have htag := hab (Sum.inr ()) rfl
  simp only [Row.elim_inr] at htag
  cases Option.some.inj htag
  rw [eq_of_mem_card_le_one (hT (k, da)) hra hrb]

/-- **The union rule.**  When the table is graded on `G` within each fiber and
every column of `G` is a function of the key's value, the key is injective on
every fiber.  This generalizes `keyInjOn_demote_tag` from the one demoted
column to any set: the key's components may project the grading's columns
among others, and a computed component, contributing no column, does not
spoil the rest. -/
theorem keyInjOn_of_gradedOn [LinearOrder ω] (key : K → Row H σ → ω)
    {G : Set H} {T : Table K H σ} (hG : GradedOn G T)
    (hP : ∀ k, ∀ h ∈ G, ∃ π : ω → Cell (σ h), ∀ r ∈ T.rows k,
      r h = π (key k r)) :
    KeyInjOn key T := by
  intro k
  choose π hπ using hP k
  -- The columns of `G`, read off the key's value.
  let read : ω → (h : G) → Cell (σ h) := fun w h => π h.1 h.2 w
  have hcomp : Set.InjOn (read ∘ key k) {r | r ∈ T.rows k} := by
    intro a ha b hb hab
    refine hG k a ha b hb fun h hh => ?_
    rw [hπ h hh a ha, hπ h hh b hb]
    exact congrFun hab ⟨h, hh⟩
  exact hcomp.of_comp

/-- **The every-column rule.**  When every column is a function of the key's
value, two tied rows of one fiber are equal as functions, so they are the
same member of the fiber's support: equal rows are never a tie.  A bag with no
grading reaches a determined arrangement this way. -/
theorem keyInjOn_of_covers [LinearOrder ω] (key : K → Row H σ → ω)
    {T : Table K H σ}
    (hP : ∀ k, ∀ h, ∃ π : ω → Cell (σ h), ∀ r ∈ T.rows k,
      r h = π (key k r)) :
    KeyInjOn key T :=
  keyInjOn_of_gradedOn key (G := Set.univ)
    (fun _ _ _ _ _ hab => funext fun h => hab h trivial)
    (fun k h _ => hP k h)

/-- **A lexicographic key arranges a fiber uniquely** when the tuple of its
components is injective on it: `IsArrangement.unique` at Mathlib's `Lex`
order, here with a descending second component.  So the row at an extreme,
`getLast` of the arrangement, is determined. -/
theorem IsArrangement.unique_lex {β γ : Type _} [LinearOrder β]
    [LinearOrder γ] (c : α → β × γᵒᵈ) {m : Multiset α}
    (hinj : Set.InjOn c {a | a ∈ m}) {l₁ l₂ : List α}
    (h₁ : IsArrangement (fun a => toLex (c a)) m l₁)
    (h₂ : IsArrangement (fun a => toLex (c a)) m l₂) : l₁ = l₂ :=
  IsArrangement.unique _ (injOn_toLex_iff.mpr hinj) h₁ h₂

/-! ## The bridge to the algebra: an arranged verb is a safe fiber action

The blueprint's reserved node called arranged verbs "deliberately not
split-invariant".  That concerns lifting to the list monad *in general*, where an
order across keys would be asserted.  It is not true of these operations under
this `split`: `Mensura.split` routes each key's *whole* multiset to one side, so
a fiber is never torn and an arranged verb sorts an intact bag.  The results
agree whichever side the key lands on, and the proof is Stage 1's, reused
verbatim (ADR 0029, "the demand is a hypothesis to pin, not a contradiction to
resolve"). -/

/-- The fiber action of a scan: arrange the fiber by the key, scan the mapped
elements, and write one output row per input row.  Unlike `foldFiber` this is a
*window* shape (the output bag has the input's cardinality), which is the second
`map_bags` shape `fiberMap_exhaustive` already anticipated. -/
noncomputable def scanFiber [LinearOrder ω] (key : K → Row H σ → ω)
    (op : α → α → α) (e : α) (f : K → Row H σ → α)
    (out : K → Row H σ → α → Row H σ) (k : K) (m : Multiset (Row H σ)) :
    Multiset (Row H σ) :=
  let l := arrange (key k) m
  ((l.zip (scanBag op e (l.map (f k)))).map fun p => out k p.1 p.2 : List _)

/-- A scan never fabricates a row for an absent key: the empty bag arranges to
the empty list, whose scan is empty. -/
theorem scanFiber_strict [LinearOrder ω] (key : K → Row H σ → ω)
    (op : α → α → α) (e : α) (f : K → Row H σ → α)
    (out : K → Row H σ → α → Row H σ) :
    Strict (scanFiber key op e f out) := by
  intro k
  have h : arrange (key k) (0 : Multiset (Row H σ)) = [] :=
    List.length_eq_zero_iff.mp (by simp)
  simp [scanFiber, h]

/-- **A scan is split-safe.**  It is a strict `fiberMap`, so Stage 1's lemma
applies unchanged: the arrangement is computed inside one key's fiber, which a
`split` never tears.  This is the lemma ADR 0029 Stage 2 owes, and it is one
line because the substrate was already right. -/
theorem scanFiber_splitSafe [LinearOrder ω] (key : K → Row H σ → ω)
    (op : α → α → α) (e : α) (f : K → Row H σ → α)
    (out : K → Row H σ → α → Row H σ) :
    SplitSafe (fiberMap (scanFiber key op e f out)) :=
  fiberMap_splitSafe (scanFiber_strict key op e f out)

/-- A scan preserves the rectangle: it emits one output row per input row, so a
present fiber stays present (ADR 0020 section 2).  This is the window-shape half
of `fiberMap_exhaustive`'s docstring, now discharged. -/
theorem scanFiber_exhaustive {N : Type _} [LinearOrder ω]
    (key : K × N → Row H σ → ω) (op : α → α → α) (e : α)
    (f : K × N → Row H σ → α) (out : K × N → Row H σ → α → Row H σ)
    {T : Table (K × N) H σ} (hT : Exhaustive T) :
    Exhaustive (fiberMap (scanFiber key op e f out) T) := by
  refine fiberMap_exhaustive (scanFiber_strict key op e f out) ?_ hT
  intro p m hm
  have hlen : (arrange (key p) m).length = Multiset.card m := arrange_length _ _
  have hpos : 0 < Multiset.card m := Multiset.card_pos.mpr hm
  have : arrange (key p) m ≠ [] := by
    intro h
    rw [h] at hlen
    simp at hlen
    omega
  simp only [scanFiber, ne_eq, Multiset.coe_eq_zero]
  intro hnil
  rw [List.map_eq_nil_iff, List.zip_eq_nil_iff] at hnil
  rcases hnil with h | h
  · exact this h
  · rw [List.eq_nil_iff_length_eq_zero, length_scanBag] at h
    simp only [List.length_map] at h
    exact this (List.eq_nil_iff_length_eq_zero.mpr h)

/-! ## The ordered fold (ADR 0069)

`fold_by` folds an arranged fiber left to right to one value.  The key fixes
the order, so **no law on `op` is assumed anywhere in this section**: the
combiner is an arbitrary function, as a surface lambda is.  The fold runs in
the `Option` completion seeded with `none`, so the first element starts it and
no identity is needed; an empty list folds to `none`, the empty group's
absence. -/

/-- Fold a list left to right with an arbitrary `op`, the first element
starting the fold. -/
def foldByList (op : α → α → α) (l : List α) : Option α :=
  (l.map some).foldl (optionLift op) none

/-- The fiber action of the ordered fold: arrange the fiber by the key, map
each row with `f`, fold, and write one row for a present fiber. -/
noncomputable def foldByFiber [LinearOrder ω] (key : K → Row H σ → ω)
    (op : α → α → α) (f : K → Row H σ → α) (out : K → α → Row H σ)
    (k : K) (m : Multiset (Row H σ)) : Multiset (Row H σ) :=
  (foldByList op ((arrange (key k) m).map (f k))).elim 0 fun a => {out k a}

/-- Once the accumulator holds a value, it keeps one. -/
theorem foldl_optionLift_isSome (op : α → α → α) (l : List α) {acc : Option α}
    (h : acc.isSome) : ((l.map some).foldl (optionLift op) acc).isSome := by
  induction l generalizing acc with
  | nil => simpa using h
  | cons a t ih =>
    apply ih
    cases acc <;> simp_all [optionLift]

/-- **Presence**: a non-empty list folds to a value, so the surface result is
total on a group, which is never empty. -/
theorem foldByList_isSome (op : α → α → α) {l : List α} (hl : l ≠ []) :
    (foldByList op l).isSome := by
  obtain ⟨a, t, rfl⟩ := List.exists_cons_of_ne_nil hl
  exact foldl_optionLift_isSome op t (acc := some a) rfl

/-- **Agreement with the scan**: the ordered fold is the last entry of the
inclusive scan over the same list, in the same `Option` completion.  No law. -/
theorem foldByList_eq_getLast_scanl (op : α → α → α) (l : List α)
    (hne : (l.map some).scanl (optionLift op) none ≠ []) :
    ((l.map some).scanl (optionLift op) none).getLast hne = foldByList op l := by
  rw [List.getLast_scanl]
  rfl

/-- **Agreement with `fold`**: at a commutative, associative `op` the ordered
fold of any list is the bag's `foldBagOpt`, so the order is invisible and no
injectivity is needed. -/
theorem foldByList_eq_foldBagOpt (op : α → α → α) [Std.Commutative op]
    [Std.Associative op] (l : List α) :
    foldByList op l = foldBagOpt op (l : Multiset α) := by
  unfold foldByList foldBagOpt foldBag
  rw [Multiset.map_coe, Multiset.coe_fold_l]

/-- The fiber form of the agreement with `fold`: folding the arranged, mapped
fiber is folding the mapped bag. -/
theorem foldByList_arrange_eq_foldBagOpt [LinearOrder ω] {β : Type _}
    (key : β → ω) (op : α → α → α) [Std.Commutative op] [Std.Associative op]
    (f : β → α) (m : Multiset β) :
    foldByList op ((arrange key m).map f) = foldBagOpt op (m.map f) := by
  rw [foldByList_eq_foldBagOpt, ← Multiset.map_coe, arrange_coe]

/-- **Determinism**: under a key injective on the fiber, every arrangement a
reader exhibits folds to the same value as the canonical one.  No law on
`op`: the order, not an algebraic identity, is what fixes the result. -/
theorem foldByList_eq_of_isArrangement [LinearOrder ω] {β : Type _}
    (key : β → ω) (op : α → α → α) (f : β → α) {m : Multiset β}
    (hinj : Set.InjOn key {a | a ∈ m}) {l : List β}
    (h : IsArrangement key m l) :
    foldByList op ((arrange key m).map f) = foldByList op (l.map f) := by
  rw [arrange_eq_of_injOn key hinj h]

/-- The table form of determinism: under `KeyInjOn`, each fiber's result is
the fold along any arrangement of it. -/
theorem foldByFiber_eq_of_isArrangement [LinearOrder ω]
    (key : K → Row H σ → ω) (op : α → α → α) (f : K → Row H σ → α)
    (out : K → α → Row H σ) {T : Table K H σ} (hT : KeyInjOn key T) (k : K)
    {l : List (Row H σ)} (h : IsArrangement (key k) (T.rows k) l) :
    foldByFiber key op f out k (T.rows k) =
      (foldByList op (l.map (f k))).elim 0 fun a => {out k a} := by
  unfold foldByFiber
  rw [foldByList_eq_of_isArrangement (key k) op (f k) (hT k) h]

/-- The ordered fold never fabricates a row for an absent key. -/
theorem foldByFiber_strict [LinearOrder ω] (key : K → Row H σ → ω)
    (op : α → α → α) (f : K → Row H σ → α) (out : K → α → Row H σ) :
    Strict (foldByFiber key op f out) := by
  intro k
  have h : arrange (key k) (0 : Multiset (Row H σ)) = [] :=
    List.length_eq_zero_iff.mp (by simp)
  simp [foldByFiber, h, foldByList]

/-- **The ordered fold is split-safe**, for an arbitrary `op`: it is a strict
`fiberMap`, and a split never tears the fiber it arranges. -/
theorem foldByFiber_splitSafe [LinearOrder ω] (key : K → Row H σ → ω)
    (op : α → α → α) (f : K → Row H σ → α) (out : K → α → Row H σ) :
    SplitSafe (fiberMap (foldByFiber key op f out)) :=
  fiberMap_splitSafe (foldByFiber_strict key op f out)

/-- The ordered fold preserves the rectangle: a present fiber folds to exactly
one row (`foldByList_isSome`). -/
theorem foldByFiber_exhaustive {N : Type _} [LinearOrder ω]
    (key : K × N → Row H σ → ω) (op : α → α → α)
    (f : K × N → Row H σ → α) (out : K × N → α → Row H σ)
    {T : Table (K × N) H σ} (hT : Exhaustive T) :
    Exhaustive (fiberMap (foldByFiber key op f out) T) := by
  refine fiberMap_exhaustive (foldByFiber_strict key op f out) ?_ hT
  intro p m hm
  have hlen : (arrange (key p) m).length = Multiset.card m := arrange_length _ _
  have hpos : 0 < Multiset.card m := Multiset.card_pos.mpr hm
  have hne : (arrange (key p) m).map (f p) ≠ [] := by
    intro h
    rw [List.map_eq_nil_iff] at h
    rw [h] at hlen
    simp at hlen
    omega
  obtain ⟨a, ha⟩ := Option.isSome_iff_exists.mp (foldByList_isSome op hne)
  simp [foldByFiber, ha]

/-! ## Ranks that need no tie-free key (ADR 0071)

`map_ranked` maps each row with two weighted cumulative counts: `below`, the
weight of the rows whose key is strictly less than its own, and `through`, the
weight of the rows whose key is at most its own.  Both are defined on the bag,
so **no injectivity hypothesis enters the definition or its safety**: tied rows
are peers that share their counts, and determinism under ties is a definition,
not a theorem.  The arrangement appears only to justify the evaluator's
run-wise algorithm (`rankedList_arrange_eq`, `rankedList_eq_takeWhile`) and to
relate the counts to `scan` when the key has no ties
(`rankedBag_eq_scan_of_injOn`). -/

section Ranked

variable {W β : Type _} [AddCommMonoid W]

/-- The ranked map of a bag: each element `e` is mapped by `f below through e`,
where `below` sums `w` over the elements whose key is strictly less than `e`'s,
and `through` over those whose key is at most `e`'s.  Defined on the
`Multiset` directly, so it needs no arrangement and breaks no tie. -/
def rankedBag [LinearOrder ω] (w : α → W) (f : W → W → α → β) (key : α → ω)
    (m : Multiset α) : Multiset β :=
  m.map fun e =>
    f ((m.filter (key · < key e)).map w).sum
      ((m.filter (key · ≤ key e)).map w).sum e

/-- The fiber action of `map_ranked`: rank the fiber by the key and write one
output row per input row.  The key, the weight, and the mapper may read the
group key. -/
def rankedFiber [LinearOrder ω] (key : K → Row H σ → ω) (w : K → Row H σ → W)
    (f : K → W → W → Row H σ → Row H σ) (k : K) (m : Multiset (Row H σ)) :
    Multiset (Row H σ) :=
  rankedBag (w k) (f k) (key k) m

/-- The ranked map never fabricates a row for an absent key. -/
theorem rankedFiber_strict [LinearOrder ω] (key : K → Row H σ → ω)
    (w : K → Row H σ → W) (f : K → W → W → Row H σ → Row H σ) :
    Strict (rankedFiber key w f) := by
  intro k
  simp [rankedFiber, rankedBag]

/-- **The ranked map is split-safe**, with no hypothesis on the key: it is a
strict `fiberMap`, and a split never tears the fiber it ranks.  It is not a
union homomorphism, since a rank changes when rows join the fiber. -/
theorem rankedFiber_splitSafe [LinearOrder ω] (key : K → Row H σ → ω)
    (w : K → Row H σ → W) (f : K → W → W → Row H σ → Row H σ) :
    SplitSafe (fiberMap (rankedFiber key w f)) :=
  fiberMap_splitSafe (rankedFiber_strict key w f)

/-- The ranked map preserves the rectangle: it writes one output row per input
row, so a present fiber stays present. -/
theorem rankedFiber_exhaustive {N : Type _} [LinearOrder ω]
    (key : K × N → Row H σ → ω) (w : K × N → Row H σ → W)
    (f : K × N → W → W → Row H σ → Row H σ)
    {T : Table (K × N) H σ} (hT : Exhaustive T) :
    Exhaustive (fiberMap (rankedFiber key w f) T) :=
  fiberMap_exhaustive (rankedFiber_strict key w f)
    (fun _ _ hm => by simpa [rankedFiber, rankedBag] using hm) hT

/-- The ranked map of a list, with the counts read off the list itself.  Over
an arrangement this is what the evaluator computes. -/
def rankedList [LinearOrder ω] (w : α → W) (f : W → W → α → β) (key : α → ω)
    (l : List α) : List β :=
  l.map fun e =>
    f ((l.filter (key · < key e)).map w).sum
      ((l.filter (key · ≤ key e)).map w).sum e

/-- The list form agrees with the bag form on the list's own elements, in any
order. -/
theorem rankedList_coe [LinearOrder ω] (w : α → W) (f : W → W → α → β)
    (key : α → ω) (l : List α) :
    (rankedList w f key l : Multiset β) = rankedBag w f key (l : Multiset α) := by
  simp [rankedList, rankedBag, Multiset.filter_coe]

/-- **The evaluator computes `rankedBag`**: ranking any arrangement of the bag
gives the bag's ranked map.  Peers may sit in any order in the arrangement,
because `f`'s counts depend on `key e` only. -/
theorem rankedList_eq_of_isArrangement [LinearOrder ω] (w : α → W)
    (f : W → W → α → β) (key : α → ω) {m : Multiset α} {l : List α}
    (h : IsArrangement key m l) :
    (rankedList w f key l : Multiset β) = rankedBag w f key m := by
  rw [rankedList_coe, h.1]

/-- The canonical arrangement's case of `rankedList_eq_of_isArrangement`. -/
theorem rankedList_arrange_eq [LinearOrder ω] (w : α → W) (f : W → W → α → β)
    (key : α → ω) (m : Multiset α) :
    (rankedList w f key (arrange key m) : Multiset β) = rankedBag w f key m :=
  rankedList_eq_of_isArrangement w f key (arrange_spec key m)

/-- Over a list sorted by the key, filtering by a predicate closed downward in
the key takes a prefix. -/
theorem filter_eq_takeWhile_of_pairwise [LinearOrder ω] (key : α → ω)
    {l : List α} (hl : l.Pairwise (key ⁻¹'o (· ≤ ·))) (p : α → Bool)
    (hp : ∀ a b, key a ≤ key b → p b → p a) : l.filter p = l.takeWhile p := by
  induction l with
  | nil => rfl
  | cons a t ih =>
    rw [List.pairwise_cons] at hl
    by_cases ha : p a
    · simp [ha, ih hl.2]
    · have ht : t.filter p = [] :=
        List.filter_eq_nil_iff.mpr fun b hb hpb => ha (hp a b (hl.1 b hb) hpb)
      simp [ha, ht]

/-- **The run-wise algorithm.**  Over a list sorted by the key, `below` sums
the prefix before `e`'s run of equal keys and `through` the prefix through the
end of that run, so one pass of prefix sums, read at run boundaries, computes
both counts.  With `rankedList_arrange_eq`, this is the statement the evaluator
encodes. -/
theorem rankedList_eq_takeWhile [LinearOrder ω] (w : α → W)
    (f : W → W → α → β) (key : α → ω) {l : List α}
    (hl : l.Pairwise (key ⁻¹'o (· ≤ ·))) :
    rankedList w f key l =
      l.map fun e =>
        f ((l.takeWhile (key · < key e)).map w).sum
          ((l.takeWhile (key · ≤ key e)).map w).sum e := by
  unfold rankedList
  refine List.map_congr_left fun e _ => ?_
  rw [filter_eq_takeWhile_of_pairwise key hl _
      (fun a b hab hb => by simp only [decide_eq_true_eq] at hb ⊢; exact lt_of_le_of_lt hab hb),
    filter_eq_takeWhile_of_pairwise key hl _
      (fun a b hab hb => by simp only [decide_eq_true_eq] at hb ⊢; exact le_trans hab hb)]

/-- Over a list strictly sorted by the key, the elements at most the `i`-th
are the first `i + 1`, and those strictly below it the first `i`. -/
theorem filter_key_eq_take_of_pairwise_lt [LinearOrder ω] (key : α → ω)
    {l : List α} (hl : l.Pairwise (key ⁻¹'o (· < ·))) (i : ℕ)
    (hi : i < l.length) :
    l.filter (key · ≤ key l[i]) = l.take (i + 1) ∧
      l.filter (key · < key l[i]) = l.take i := by
  induction l generalizing i with
  | nil => simp at hi
  | cons a t ih =>
    rw [List.pairwise_cons] at hl
    have hlt : ∀ b ∈ t, key a < key b := hl.1
    cases i with
    | zero =>
      have h1 : t.filter (key · ≤ key a) = [] :=
        List.filter_eq_nil_iff.mpr fun b hb h => by
          simp only [decide_eq_true_eq] at h
          exact absurd h (not_le.mpr (hlt b hb))
      have h2 : t.filter (key · < key a) = [] :=
        List.filter_eq_nil_iff.mpr fun b hb h => by
          simp only [decide_eq_true_eq] at h
          exact absurd h (not_lt.mpr (hlt b hb).le)
      simp [h1, h2]
    | succ j =>
      have hj : j < t.length := by simpa using hi
      obtain ⟨h1, h2⟩ := ih hl.2 j hj
      have hat : key a < key t[j] := hlt _ (List.getElem_mem hj)
      simp [h1, h2, hat, hat.le]

/-- Over a list strictly sorted by the key, position `i` of the ranked list
maps the `i`-th element with the exclusive and inclusive sum scans of the
weights at `i`. -/
theorem rankedList_getElem_of_pairwise_lt [LinearOrder ω] (w : α → W)
    (f : W → W → α → β) (key : α → ω) {l : List α}
    (hl : l.Pairwise (key ⁻¹'o (· < ·))) (i : ℕ) (hi : i < l.length) :
    (rankedList w f key l)[i]'(by simpa [rankedList] using hi) =
      f ((prescanBag (· + ·) 0 (l.map w))[i]'(by simpa using hi))
        ((scanBag (· + ·) 0 (l.map w))[i]'(by simpa using hi)) l[i] := by
  obtain ⟨h1, h2⟩ := filter_key_eq_take_of_pairwise_lt key hl i hi
  simp only [rankedList, List.getElem_map, h1, h2, prescanBag, scanBag,
    List.getElem_dropLast, List.getElem_tail, List.getElem_scanl, ← List.map_take,
    List.sum_eq_foldl]

/-- **Coherence with `scan`**: when no two rows of the bag tie on the key,
`below` is the exclusive and `through` the inclusive sum scan of the weights
along the arrangement.  At weight `1` that makes `through` the row's position.

The hypothesis is injectivity on the members *and* no duplicate rows: a bag
may hold one row twice, and those two copies tie with each other, so they
share their counts while the scan separates them.  Without ties of either kind
the arrangement is strictly sorted, and the counts are prefix sums. -/
theorem rankedBag_eq_scan_of_injOn [LinearOrder ω] (w : α → W)
    (f : W → W → α → β) (key : α → ω) {m : Multiset α}
    (hinj : Set.InjOn key {a | a ∈ m}) (hnd : m.Nodup) :
    rankedBag w f key m =
      (((arrange key m).zip ((prescanBag (· + ·) 0 ((arrange key m).map w)).zip
        (scanBag (· + ·) 0 ((arrange key m).map w)))).map
          fun p => f p.2.1 p.2.2 p.1 : List β) := by
  rw [← rankedList_arrange_eq]
  congr 1
  have hkey : ((arrange key m).map key).Nodup := by
    have := Multiset.Nodup.map_on (fun x hx y hy hxy => hinj hx hy hxy) hnd
    rwa [← arrange_coe key m, Multiset.map_coe, Multiset.coe_nodup] at this
  have hl : (arrange key m).Pairwise (key ⁻¹'o (· < ·)) :=
    ((arrange_spec key m).2.and (List.pairwise_map.mp hkey)).imp
      fun h => lt_of_le_of_ne h.1 h.2
  refine List.ext_getElem (by simp [rankedList]) fun i h₁ h₂ => ?_
  have hi : i < (arrange key m).length := by simpa [rankedList] using h₁
  rw [rankedList_getElem_of_pairwise_lt w f key hl i hi]
  simp

/-- **The count**: at unit weight in `ℕ`, `below` and `through` are the
numbers of rows strictly below and at most the row's key. -/
theorem rankedBag_one_through [LinearOrder ω] (f : ℕ → ℕ → α → β)
    (key : α → ω) (m : Multiset α) :
    rankedBag (fun _ => (1 : ℕ)) f key m =
      m.map fun e =>
        f (m.filter (key · < key e)).card (m.filter (key · ≤ key e)).card e := by
  simp [rankedBag]

/-- `through` is `below` plus the weight of `e`'s peers, the rows whose key
equals its own. -/
theorem rankedBelow_add_peers [LinearOrder ω] (w : α → W) (key : α → ω)
    (m : Multiset α) (e : α) :
    ((m.filter (key · < key e)).map w).sum +
        ((m.filter (key · = key e)).map w).sum =
      ((m.filter (key · ≤ key e)).map w).sum := by
  rw [← Multiset.sum_add, ← Multiset.map_add]
  congr 2
  conv_rhs => rw [← Multiset.filter_add_not (key · < key e) (m.filter (key · ≤ key e))]
  rw [Multiset.filter_filter, Multiset.filter_filter]
  congr 1
  · exact Multiset.filter_congr fun x _ => ⟨fun h => ⟨h, h.le⟩, And.left⟩
  · refine Multiset.filter_congr fun x _ => ?_
    simp only [not_lt]
    exact ⟨fun h => ⟨h.ge, h.le⟩, fun h => le_antisymm h.2 h.1⟩

end Ranked

end Mensura
