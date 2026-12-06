module

public import Mensura.Reach
public import Mensura.Reshape
public import Mensura.Window.Defs
public import Mensura.Window.Dense

@[expose] public section

/-!
Soundness of reach (ADR 0048) for every pipeline the operators can build.

Reach claims that a table confined to a side of a split depends on no row from
the other side.  We read that as noninterference.  Fix one split and one of its
sides, and let `Agree e e'` say that two environments (the data of every store)
hold the same rows on that side and the same data in every store the split's
input does not read.  A table `F`, a function of the environment, is
**confined** when `Agree e e'` gives `F e = F e'`: whatever the other side's rows
are, the table is the same.  A statistic fitted on the training side is then
exactly the statistic a world without the evaluation rows would have fitted.

Two auxiliary facts carry what the checker's groups, gather, intact fields, and
`supported` flag record.

- `Along Agree q F`: agreeing environments give `F` the same rows on the keys
  `q` selects.  It is what a split by `q` needs of its input
  (`Along.confined_keep`), and what a statistic must satisfy to be looked up
  into one side (`lookup_upstream_confined`).  Confinement is the case
  `q = true` (`confined_iff_along_true`).
- `OnSide q F`: every row of `F` lies on the keys `q` selects.

Each operator moves these facts by one of four shapes: it reads, at an output
key, the input at one key (`readsWithin_of_reads`, every row-wise and
reindexing stage), or at one fibre of keys (`readsWithin_of_gathers`, `demote`
and `pivot`); it is a binary stage reading its right input at the image of the
key (`readsWithin₂_of_reads`, `union` and the lookups); or it is the split
itself.  `Derives` collects the rules as an inductive judgment, and
`Derives.sound` is the soundness of reach as a whole: every fact derivable by
the rules holds of the table, whatever pipeline built it.

The checker's record at a split is mechanized too.  `View` is `Reach` at one
split, `View.merge` is `Reach::merge` clause for clause, and `Checked.sound`
proves that whatever the checker records, over any pipeline, holds: touching
only this side means confined, and supported means every row on the side.
What stays a hypothesis is the field-level part, which the development does
not name (the intact fields and groups of ADR 0048): that a split the checker
lets confine has an input agreeing along its predicate, that each stage moves
the predicate to its output key, and that a lookup it finds aligned is
aligned.  `Mensura.ReachFields` proves them over pipelines with named fields.

Two counterexamples show that the rules as first written were unsound, and
why the amended ones are needed: a union with the unsplit root is not confined
(`union_root_not_confined`), and a statistic looked up into a confined table
whose rows are not all on the side is not confined either
(`lookup_upstream_needs_onSide`).

Results:

- `keep`, `keep_eq_keep_iff`, and the split as two `keep`s
- `ReadsWithin`, `ReadsWithin₂`, and an instance per operator
- `PreservesSide`, and an instance per row-providing operator
- `Along`, `Confined`, `OnSide`, and their transfer rules
- `Along.confined_keep`: the split rule
- `lookup_upstream_confined`, `lookupTotal_upstream_confined`: the aligned
  upstream statistic
- `Derives`, `Derives.sound`
- `View`, `View.merge`, `Checked`, `Checked.sound`, `Checked.onSide`: the
  checker's record, its support claim independent of the sides touched
- `fitted_on_side_confined`, `aligned_statistic_confined`: the surface cases
- `union_root_not_confined`, `lookup_upstream_needs_onSide`,
  `View.mergeOld_unsound`
-/

namespace Mensura

variable {K H : Type _} {σ : H → Type}
variable {K' H' : Type _} {σ' : H' → Type}
variable {K'' H'' : Type _} {σ'' : H'' → Type}
variable {U G : Type _} {τ : G → Type}

/-! ### Keeping one side -/

/-- The rows at the keys `q` selects: the side of a split by `q` on which `q`
holds. -/
def keep (q : K → Bool) (T : Table K H σ) : Table K H σ :=
  ⟨fun k => if q k then T.rows k else 0⟩

theorem keep_rows (q : K → Bool) (T : Table K H σ) (k : K) :
    (keep q T).rows k = if q k then T.rows k else 0 := rfl

theorem split_snd_eq_keep (q : K → Bool) (T : Table K H σ) : (split q T).2 = keep q T := by
  apply Table.ext_rows
  intro k
  simp only [split, keep]
  cases q k <;> rfl

theorem split_fst_eq_keep (q : K → Bool) (T : Table K H σ) :
    (split q T).1 = keep (fun k => !q k) T := by
  apply Table.ext_rows
  intro k
  by_cases hq : q k = true <;> simp [split, keep, hq]

@[simp] theorem keep_true (T : Table K H σ) : keep (fun _ => true) T = T := by
  apply Table.ext_rows
  intro k
  simp [keep]

theorem keep_keep (q : K → Bool) (T : Table K H σ) : keep q (keep q T) = keep q T := by
  apply Table.ext_rows
  intro k
  simp only [keep]
  cases q k <;> simp

/-- Two tables agree on a side exactly when they hold the same rows at every key
the side selects. -/
theorem keep_eq_keep_iff {q : K → Bool} {T T' : Table K H σ} :
    keep q T = keep q T' ↔ ∀ k, q k = true → T.rows k = T'.rows k := by
  constructor
  · intro h k hk
    have := congrArg (fun X => X.rows k) h
    simpa [keep, hk] using this
  · intro h
    apply Table.ext_rows
    intro k
    by_cases hk : q k = true
    · simp [keep, hk, h k hk]
    · simp [keep, hk]

/-- A table lies on a side exactly when it holds no row off it. -/
theorem keep_eq_self_iff {q : K → Bool} {T : Table K H σ} :
    keep q T = T ↔ ∀ k, q k = false → T.rows k = 0 := by
  constructor
  · intro h k hk
    have := congrArg (fun X => X.rows k) h
    simp [keep, hk] at this
    exact this.symm
  · intro h
    apply Table.ext_rows
    intro k
    cases hk : q k
    · simp [keep, hk, h k hk]
    · simp [keep, hk]

/-! ### Reading within a side -/

/-- `f` reads, at the output keys `q'` selects, only the input rows at the keys
`q` selects: inputs that agree on `q` give outputs that agree on `q'`. -/
def ReadsWithin (q : K → Bool) (q' : K' → Bool) (f : Table K H σ → Table K' H' σ') :
    Prop :=
  ∀ T T', keep q T = keep q T' → keep q' (f T) = keep q' (f T')

/-- The binary form: the two inputs are read within `q₁` and `q₂`. -/
def ReadsWithin₂ (q₁ : K → Bool) (q₂ : U → Bool) (q' : K' → Bool)
    (g : Table K H σ → Table U G τ → Table K' H' σ') : Prop :=
  ∀ T T' R R', keep q₁ T = keep q₁ T' → keep q₂ R = keep q₂ R' →
    keep q' (g T R) = keep q' (g T' R')

theorem ReadsWithin.comp {q : K → Bool} {q' : K' → Bool} {q'' : K'' → Bool}
    {f : Table K H σ → Table K' H' σ'} {g : Table K' H' σ' → Table K'' H'' σ''}
    (hg : ReadsWithin q' q'' g) (hf : ReadsWithin q q' f) :
    ReadsWithin q q'' (fun T => g (f T)) :=
  fun T T' h => hg _ _ (hf T T' h)

/-- Every operation reads within the whole table. -/
theorem readsWithin_true (f : Table K H σ → Table K' H' σ') :
    ReadsWithin (fun _ => true) (fun _ => true) f := by
  intro T T' h
  simp only [keep_true] at h ⊢
  rw [h]

/-- **The reindexing shape.**  An operation whose output at `k'` is a function of
its input at `r k'` reads within `q ∘ r`. -/
theorem readsWithin_of_reads (r : K' → K) {f : Table K H σ → Table K' H' σ'}
    (hf : ∀ T T' k', T.rows (r k') = T'.rows (r k') → (f T).rows k' = (f T').rows k')
    (q : K → Bool) : ReadsWithin q (fun k' => q (r k')) f := by
  intro T T' h
  rw [keep_eq_keep_iff] at h ⊢
  intro k' hk
  exact hf T T' k' (h _ hk)

/-- **The gathering shape.**  An operation whose output at `k` is a function of
its input on the fibre `(k, _)` reads within the fibres `q` selects. -/
theorem readsWithin_of_gathers {D : Type _} {f : Table (K × D) H σ → Table K H' σ'}
    (hf : ∀ T T' k, (∀ d, T.rows (k, d) = T'.rows (k, d)) → (f T).rows k = (f T').rows k)
    (q : K → Bool) : ReadsWithin (fun p : K × D => q p.1) q f := by
  intro T T' h
  rw [keep_eq_keep_iff] at h ⊢
  intro k hk
  exact hf T T' k (fun d => h (k, d) hk)

/-- **The binary shape.**  A binary operation whose output at `k` is a function of
its left input at `k` and its right input at `key k` reads within any pair of
sides that cover what each selected output key reads. -/
theorem readsWithin₂_of_reads (key : K → U) {g : Table K H σ → Table U G τ → Table K H' σ'}
    (hg : ∀ T T' R R' k, T.rows k = T'.rows k → R.rows (key k) = R'.rows (key k) →
      (g T R).rows k = (g T' R').rows k)
    {q₁ : K → Bool} {q₂ : U → Bool} {q' : K → Bool}
    (hq : ∀ k, q' k = true → q₁ k = true ∧ q₂ (key k) = true) :
    ReadsWithin₂ q₁ q₂ q' g := by
  intro T T' R R' hT hR
  rw [keep_eq_keep_iff] at hT hR ⊢
  intro k hk
  obtain ⟨h₁, h₂⟩ := hq k hk
  exact hg T T' R R' k (hT k h₁) (hR _ h₂)

/-! ### Each operator -/

theorem readsWithin_fiberMap (Φ : K → Multiset (Row H σ) → Multiset (Row H' σ'))
    (q : K → Bool) : ReadsWithin q q (fiberMap Φ) :=
  readsWithin_of_reads id (fun _ _ k h => congrArg (Φ k) h) q

theorem readsWithin_flatMap (φ : K → Row H σ → Multiset (Row H' σ')) (q : K → Bool) :
    ReadsWithin q q (flatMap φ) := by
  rw [flatMap_eq_fiberMap]
  exact readsWithin_fiberMap _ q

theorem readsWithin_aggregate (f : K → Multiset (Row H σ) → Row H σ) (q : K → Bool) :
    ReadsWithin q q (aggregate f) := by
  rw [aggregate_eq_fiberMap]
  exact readsWithin_fiberMap _ q

theorem readsWithin_reindexMap (r : K' → K) (Φ : K' → Multiset (Row H σ) → Multiset (Row H' σ'))
    (q : K → Bool) : ReadsWithin q (fun k' => q (r k')) (reindexMap r Φ) :=
  readsWithin_of_reads r (fun T T' k' h => by simp only [reindexMap]; rw [h]) q

theorem readsWithin_promote {β : Type} [DecidableEq β]
    (q : K → Bool) :
    ReadsWithin q (fun p : K × β => q p.1)
      (promote (K := K) (H := H) (σ := σ) (β := β)) := by
  rw [promote_eq_reindexMap]
  exact readsWithin_reindexMap _ _ q

theorem readsWithin_demote {D : Type _} [Fintype D] (q : K → Bool) :
    ReadsWithin (fun p : K × D => q p.1) q (demote (K := K) (H := H) (σ := σ) (D := D)) :=
  readsWithin_of_gathers (fun T T' k h => by simp only [demote]; simp_rw [h]) q

theorem readsWithin_unpivot {N V : Type _} (q : K → Bool) :
    ReadsWithin q (fun p : K × N => q p.1) (unpivot (K := K) (N := N) (V := V)) :=
  readsWithin_of_reads Prod.fst (fun T T' p h => by simp only [unpivot]; rw [h]) q

theorem readsWithin_pivot {N V : Type _} [Fintype N] (q : K → Bool) :
    ReadsWithin (fun p : K × N => q p.1) q (pivot (K := K) (N := N) (V := V)) :=
  readsWithin_of_gathers (fun T T' k h => by simp only [pivot]; simp_rw [h]) q

theorem readsWithin_window {P : Type} [DecidableEq P] (starts : P → Finset P)
    (point : K → Row H σ → P) (q : K → Bool) :
    ReadsWithin q (fun p : K × P => q p.1) (window starts point) :=
  (readsWithin_promote q).comp (readsWithin_flatMap _ q)

theorem readsWithin_dense {D : Type _} [DecidableEq D] (grid : K → Finset D)
    (fill : K → D → Row H σ) (q : K × D → Bool) : ReadsWithin q q (dense grid fill) :=
  readsWithin_of_reads id (fun T T' p h => by
    obtain ⟨k, d⟩ := p
    have h' : T.rows (k, d) = T'.rows (k, d) := h
    simp only [dense_rows, h']) q

/-- Taking a side of another split reads within any side. -/
theorem readsWithin_keep (s : K → Bool) (q : K → Bool) :
    ReadsWithin q q (keep (H := H) (σ := σ) s) :=
  readsWithin_of_reads id (fun T T' k h => by
    have h' : T.rows k = T'.rows k := h
    simp only [keep, h']) q

theorem readsWithin_splitFst (s : K → Bool) (q : K → Bool) :
    ReadsWithin q q (fun T : Table K H σ => (split s T).1) := by
  simp_rw [split_fst_eq_keep]
  exact readsWithin_keep _ q

theorem readsWithin_splitSnd (s : K → Bool) (q : K → Bool) :
    ReadsWithin q q (fun T : Table K H σ => (split s T).2) := by
  simp_rw [split_snd_eq_keep]
  exact readsWithin_keep _ q

theorem readsWithin₂_union (q : K → Bool) :
    ReadsWithin₂ q q q (union (K := K) (H := H) (σ := σ)) :=
  readsWithin₂_of_reads id (fun T T' R R' k h₁ h₂ => by
    have h₂' : R.rows k = R'.rows k := h₂
    simp only [union, h₁, h₂']) (fun _ h => ⟨h, h⟩)

/-- `lookup` reads its left input at the key and its right input at the image of
the key. -/
theorem lookup_rows_congr (key : K → U) {T T' : Table K H σ} {R R' : Table U G τ} {k : K}
    (h₁ : T.rows k = T'.rows k) (h₂ : R.rows (key k) = R'.rows (key k)) :
    (lookup key R T).rows k = (lookup key R' T').rows k := by
  simp only [lookup, flatMap]
  rw [h₁, h₂]

theorem lookupTotal_rows_congr (key : K → U) {T T' : Table K H σ} {R R' : Table U G τ} {k : K}
    (h₁ : T.rows k = T'.rows k) (h₂ : R.rows (key k) = R'.rows (key k)) :
    (lookupTotal key R T).rows k = (lookupTotal key R' T').rows k := by
  simp only [lookupTotal, flatMap]
  rw [h₁, h₂]

/-- **The aligned lookup.**  Joining a statistic along `key` reads the left input
on the side `p ∘ key` and the statistic on the side `p`. -/
theorem readsWithin₂_lookup_aligned (key : K → U) (p : U → Bool) :
    ReadsWithin₂ (fun k => p (key k)) p (fun k => p (key k))
      (fun (T : Table K H σ) (R : Table U G τ) => lookup key R T) :=
  readsWithin₂_of_reads key (fun _ _ _ _ _ h₁ h₂ => lookup_rows_congr key h₁ h₂)
    (fun _ h => ⟨h, h⟩)

theorem readsWithin₂_lookupTotal_aligned (key : K → U) (p : U → Bool) :
    ReadsWithin₂ (fun k => p (key k)) p (fun k => p (key k))
      (fun (T : Table K H σ) (R : Table U G τ) => lookupTotal key R T) :=
  readsWithin₂_of_reads key (fun _ _ _ _ _ h₁ h₂ => lookupTotal_rows_congr key h₁ h₂)
    (fun _ h => ⟨h, h⟩)

/-- **The fixed lookup.**  Against a right table read whole, a lookup reads its
left input within any side. -/
theorem readsWithin₂_lookup_fixed (key : K → U) (q : K → Bool) :
    ReadsWithin₂ q (fun _ => true) q
      (fun (T : Table K H σ) (R : Table U G τ) => lookup key R T) :=
  readsWithin₂_of_reads key (fun _ _ _ _ _ h₁ h₂ => lookup_rows_congr key h₁ h₂)
    (fun _ h => ⟨h, rfl⟩)

theorem readsWithin₂_lookupTotal_fixed (key : K → U) (q : K → Bool) :
    ReadsWithin₂ q (fun _ => true) q
      (fun (T : Table K H σ) (R : Table U G τ) => lookupTotal key R T) :=
  readsWithin₂_of_reads key (fun _ _ _ _ _ h₁ h₂ => lookupTotal_rows_congr key h₁ h₂)
    (fun _ h => ⟨h, rfl⟩)

/-! ### Keeping rows on a side -/

/-- `f` sends a table lying on the side `q` to one lying on the side `q'`. -/
def PreservesSide (q : K → Bool) (q' : K' → Bool) (f : Table K H σ → Table K' H' σ') :
    Prop :=
  ∀ T, keep q T = T → keep q' (f T) = f T

/-- A reindexing operation that fabricates no row for an absent key keeps rows on
the side read through its reindexing. -/
theorem preservesSide_of_reads (r : K' → K) {f : Table K H σ → Table K' H' σ'}
    (hf : ∀ T k', T.rows (r k') = 0 → (f T).rows k' = 0) (q : K → Bool) :
    PreservesSide q (fun k' => q (r k')) f := by
  intro T h
  rw [keep_eq_self_iff] at h ⊢
  intro k' hk
  exact hf T k' (h _ hk)

theorem preservesSide_of_gathers {D : Type _} {f : Table (K × D) H σ → Table K H' σ'}
    (hf : ∀ T k, (∀ d, T.rows (k, d) = 0) → (f T).rows k = 0) (q : K → Bool) :
    PreservesSide (fun p : K × D => q p.1) q f := by
  intro T h
  rw [keep_eq_self_iff] at h ⊢
  intro k hk
  exact hf T k (fun d => h (k, d) hk)

theorem preservesSide_fiberMap {Φ : K → Multiset (Row H σ) → Multiset (Row H' σ')}
    (hΦ : Strict Φ) (q : K → Bool) : PreservesSide q q (fiberMap Φ) :=
  preservesSide_of_reads id (fun T k h => by
    have h' : T.rows k = 0 := h
    simp only [fiberMap, h', hΦ k]) q

theorem preservesSide_flatMap (φ : K → Row H σ → Multiset (Row H' σ')) (q : K → Bool) :
    PreservesSide q q (flatMap φ) :=
  preservesSide_of_reads id (fun T k h => by
    have h' : T.rows k = 0 := h
    simp [flatMap, h']) q

theorem preservesSide_aggregate (f : K → Multiset (Row H σ) → Row H σ) (q : K → Bool) :
    PreservesSide q q (aggregate f) :=
  preservesSide_of_reads id (fun T k h => by
    have h' : T.rows k = 0 := h
    simp [aggregate, h']) q

theorem preservesSide_promote {β : Type} [DecidableEq β] (q : K → Bool) :
    PreservesSide q (fun p : K × β => q p.1)
      (promote (K := K) (H := H) (σ := σ) (β := β)) :=
  preservesSide_of_reads Prod.fst (fun T p h => by simp only [promote]; rw [h]; simp) q

theorem preservesSide_demote {D : Type _} [Fintype D] (q : K → Bool) :
    PreservesSide (fun p : K × D => q p.1) q (demote (K := K) (H := H) (σ := σ) (D := D)) :=
  preservesSide_of_gathers (fun T k h => by simp only [demote]; simp [h]) q

theorem preservesSide_unpivot {N V : Type _} (q : K → Bool) :
    PreservesSide q (fun p : K × N => q p.1) (unpivot (K := K) (N := N) (V := V)) :=
  preservesSide_of_reads Prod.fst (fun T p h => by simp only [unpivot]; rw [h]; simp) q

theorem preservesSide_pivot {N V : Type _} [Fintype N] (q : K → Bool) :
    PreservesSide (fun p : K × N => q p.1) q (pivot (K := K) (N := N) (V := V)) :=
  preservesSide_of_gathers (fun T k h => by simp only [pivot]; simp [h]) q

theorem preservesSide_window {P : Type} [DecidableEq P] (starts : P → Finset P)
    (point : K → Row H σ → P) (q : K → Bool) :
    PreservesSide q (fun p : K × P => q p.1) (window starts point) := by
  intro T h
  exact preservesSide_promote q _ (preservesSide_flatMap _ q T h)

theorem preservesSide_keep (s : K → Bool) (q : K → Bool) :
    PreservesSide q q (keep (H := H) (σ := σ) s) :=
  preservesSide_of_reads id (fun T k h => by
    have h' : T.rows k = 0 := h
    simp [keep, h']) q

/-- A lookup keeps its left input's rows where they were, whatever the right table. -/
theorem preservesSide_lookup (key : K → U) (R : Table U G τ) (q : K → Bool) :
    PreservesSide q q (lookup (H := H) (σ := σ) key R) :=
  preservesSide_flatMap _ q

theorem preservesSide_lookupTotal (key : K → U) (R : Table U G τ) (q : K → Bool) :
    PreservesSide q q (lookupTotal (H := H) (σ := σ) key R) :=
  preservesSide_flatMap _ q

theorem keep_union (q : K → Bool) (T T' : Table K H σ) :
    keep q (union T T') = union (keep q T) (keep q T') := by
  apply Table.ext_rows
  intro k
  simp only [keep, union]
  cases q k <;> simp

/-! ### The facts reach records -/

variable {E : Type _} (Agree : E → E → Prop)

/-- Agreeing environments give `F` the same rows on the keys `q` selects. -/
def Along (q : K → Bool) (F : E → Table K H σ) : Prop :=
  ∀ e e', Agree e e' → keep q (F e) = keep q (F e')

/-- **Confinement** as noninterference: agreeing environments give `F` the same
value. -/
def Confined (F : E → Table K H σ) : Prop :=
  ∀ e e', Agree e e' → F e = F e'

/-- Every row of `F` lies on the keys `q` selects. -/
def OnSide (q : K → Bool) (F : E → Table K H σ) : Prop :=
  ∀ e, keep q (F e) = F e

variable {Agree}

theorem confined_iff_along_true {F : E → Table K H σ} :
    Confined Agree F ↔ Along Agree (fun _ => true) F := by
  simp only [Confined, Along, keep_true]

theorem Along.map {q : K → Bool} {q' : K' → Bool} {f : Table K H σ → Table K' H' σ'}
    (hf : ReadsWithin q q' f) {F : E → Table K H σ} (hF : Along Agree q F) :
    Along Agree q' (fun e => f (F e)) :=
  fun e e' h => hf _ _ (hF e e' h)

theorem Along.map₂ {q₁ : K → Bool} {q₂ : U → Bool} {q' : K' → Bool}
    {g : Table K H σ → Table U G τ → Table K' H' σ'} (hg : ReadsWithin₂ q₁ q₂ q' g)
    {F : E → Table K H σ} {R : E → Table U G τ}
    (hF : Along Agree q₁ F) (hR : Along Agree q₂ R) :
    Along Agree q' (fun e => g (F e) (R e)) :=
  fun e e' h => hg _ _ _ _ (hF e e' h) (hR e e' h)

theorem Confined.map {F : E → Table K H σ} (f : Table K H σ → Table K' H' σ')
    (hF : Confined Agree F) : Confined Agree (fun e => f (F e)) :=
  fun e e' h => congrArg f (hF e e' h)

theorem Confined.map₂ {F : E → Table K H σ} {R : E → Table U G τ}
    (g : Table K H σ → Table U G τ → Table K' H' σ')
    (hF : Confined Agree F) (hR : Confined Agree R) : Confined Agree (fun e => g (F e) (R e)) :=
  fun e e' h => by
    show g (F e) (R e) = g (F e') (R e')
    rw [hF e e' h, hR e e' h]

theorem Confined.along {F : E → Table K H σ} (hF : Confined Agree F) (q : K → Bool) :
    Along Agree q F :=
  fun e e' h => congrArg (keep q) (hF e e' h)

/-- **The split rule.**  A side of a split whose input agrees on that side is
confined. -/
theorem Along.confined_keep {q : K → Bool} {X : E → Table K H σ} (hX : Along Agree q X) :
    Confined Agree (fun e => keep q (X e)) :=
  hX

theorem onSide_keep (q : K → Bool) (X : E → Table K H σ) : OnSide q (fun e => keep q (X e)) :=
  fun e => keep_keep q (X e)

theorem OnSide.map {q : K → Bool} {q' : K' → Bool} {f : Table K H σ → Table K' H' σ'}
    (hf : PreservesSide q q' f) {F : E → Table K H σ} (hF : OnSide q F) :
    OnSide q' (fun e => f (F e)) :=
  fun e => hf _ (hF e)

theorem OnSide.union {q : K → Bool} {F F' : E → Table K H σ} (hF : OnSide q F)
    (hF' : OnSide q F') : OnSide q (fun e => union (F e) (F' e)) :=
  fun e => by rw [keep_union, hF e, hF' e]

theorem OnSide.lookup {q : K → Bool} {L : E → Table K H σ} (key : K → U) (R : E → Table U G τ)
    (hL : OnSide q L) : OnSide q (fun e => lookup key (R e) (L e)) :=
  fun e => preservesSide_lookup key (R e) q _ (hL e)

theorem OnSide.lookupTotal {q : K → Bool} {L : E → Table K H σ} (key : K → U)
    (R : E → Table U G τ) (hL : OnSide q L) :
    OnSide q (fun e => lookupTotal key (R e) (L e)) :=
  fun e => preservesSide_lookupTotal key (R e) q _ (hL e)

/-! ### The aligned upstream statistic -/

/-- **A statistic computed upstream of a split, joined into a confined side.**
When the statistic agrees on the side `p` and the confined table lies on the
side `p ∘ key`, the join is confined: it reads the statistic only where the two
environments agree.  Dropping `hS` is unsound (`lookup_upstream_needs_onSide`). -/
theorem lookup_upstream_confined (key : K → U) (p : U → Bool) {L : E → Table K H σ}
    {R : E → Table U G τ} (hL : Confined Agree L) (hS : OnSide (fun k => p (key k)) L)
    (hR : Along Agree p R) : Confined Agree (fun e => lookup key (R e) (L e)) := by
  intro e e' h
  have hside : ∀ X : Table U G τ,
      keep (fun k => p (key k)) (lookup key X (L e)) = lookup key X (L e) :=
    fun X => preservesSide_lookup key X _ _ (hS e)
  have hagree := readsWithin₂_lookup_aligned (H := H) (σ := σ) (G := G) (τ := τ) key p
    (L e) (L e) (R e) (R e') rfl (hR e e' h)
  show lookup key (R e) (L e) = lookup key (R e') (L e')
  rw [← hL e e' h, ← hside (R e), ← hside (R e')]
  exact hagree

theorem lookupTotal_upstream_confined (key : K → U) (p : U → Bool) {L : E → Table K H σ}
    {R : E → Table U G τ} (hL : Confined Agree L) (hS : OnSide (fun k => p (key k)) L)
    (hR : Along Agree p R) : Confined Agree (fun e => lookupTotal key (R e) (L e)) := by
  intro e e' h
  have hside : ∀ X : Table U G τ,
      keep (fun k => p (key k)) (lookupTotal key X (L e)) = lookupTotal key X (L e) :=
    fun X => preservesSide_lookupTotal key X _ _ (hS e)
  have hagree := readsWithin₂_lookupTotal_aligned (H := H) (σ := σ) (G := G) (τ := τ) key p
    (L e) (L e) (R e) (R e') rfl (hR e e' h)
  show lookupTotal key (R e) (L e) = lookupTotal key (R e') (L e')
  rw [← hL e e' h, ← hside (R e), ← hside (R e')]
  exact hagree

/-! ### Soundness of reach as a whole -/

/-- A fact the checker derives about a table, for one side of one split. -/
inductive Fact (K : Type) where
  /-- Agreeing environments give the same rows on the keys `q` selects; with
  `q = true`, the table is confined. -/
  | along (q : K → Bool)
  /-- Every row lies on the keys `q` selects. -/
  | onSide (q : K → Bool)

/-- What a fact says of a table. -/
def Fact.Holds {K H : Type} {σ : H → Type} (Agree : E → E → Prop) :
    Fact K → (E → Table K H σ) → Prop
  | .along q, F => Along Agree q F
  | .onSide q, F => OnSide q F

/-- **The rules of reach**, one constructor per rule, over every operator the
calculus has.  An operator enters through the shape it reads by
(`ReadsWithin`, `ReadsWithin₂`) or keeps rows by (`PreservesSide`), so the
instances above (`readsWithin_demote`, `readsWithin₂_lookup_aligned`, ...)
are what a pipeline is built from.  A store is a `root`: on the side the world
restricts, it agrees along the split's predicate; any other store is
confined. -/
inductive Derives (Agree : E → E → Prop) :
    {K H : Type} → {σ : H → Type} → Fact K → (E → Table K H σ) → Prop
  | root {K H : Type} {σ : H → Type} {q : K → Bool} {F : E → Table K H σ} :
      Along Agree q F → Derives Agree (.along q) F
  | map {K H K' H' : Type} {σ : H → Type} {σ' : H' → Type} {q : K → Bool} {q' : K' → Bool}
      {F : E → Table K H σ} (f : Table K H σ → Table K' H' σ') :
      ReadsWithin q q' f → Derives Agree (.along q) F →
        Derives Agree (.along q') (fun e => f (F e))
  | map₂ {K H U G K' H' : Type} {σ : H → Type} {τ : G → Type} {σ' : H' → Type}
      {q₁ : K → Bool} {q₂ : U → Bool} {q' : K' → Bool}
      {F : E → Table K H σ} {R : E → Table U G τ}
      (g : Table K H σ → Table U G τ → Table K' H' σ') :
      ReadsWithin₂ q₁ q₂ q' g → Derives Agree (.along q₁) F → Derives Agree (.along q₂) R →
        Derives Agree (.along q') (fun e => g (F e) (R e))
  | split {K H : Type} {σ : H → Type} {q : K → Bool} {X : E → Table K H σ} :
      Derives Agree (.along q) X → Derives Agree (.along fun _ => true) (fun e => keep q (X e))
  | onSide_keep {K H : Type} {σ : H → Type} (q : K → Bool) (X : E → Table K H σ) :
      Derives Agree (.onSide q) (fun e => keep q (X e))
  | onSide_map {K H K' H' : Type} {σ : H → Type} {σ' : H' → Type} {q : K → Bool}
      {q' : K' → Bool} {F : E → Table K H σ} (f : Table K H σ → Table K' H' σ') :
      PreservesSide q q' f → Derives Agree (.onSide q) F →
        Derives Agree (.onSide q') (fun e => f (F e))
  | onSide_union {K H : Type} {σ : H → Type} {q : K → Bool} {F F' : E → Table K H σ} :
      Derives Agree (.onSide q) F → Derives Agree (.onSide q) F' →
        Derives Agree (.onSide q) (fun e => union (F e) (F' e))
  | onSide_lookup {K H U G : Type} {σ : H → Type} {τ : G → Type} {q : K → Bool}
      {L : E → Table K H σ} (key : K → U) (R : E → Table U G τ) :
      Derives Agree (.onSide q) L → Derives Agree (.onSide q) (fun e => lookup key (R e) (L e))
  | onSide_lookupTotal {K H U G : Type} {σ : H → Type} {τ : G → Type} {q : K → Bool}
      {L : E → Table K H σ} (key : K → U) (R : E → Table U G τ) :
      Derives Agree (.onSide q) L →
        Derives Agree (.onSide q) (fun e => lookupTotal key (R e) (L e))
  | upstream {K H U G : Type} {σ : H → Type} {τ : G → Type} {L : E → Table K H σ}
      {R : E → Table U G τ} (key : K → U) (p : U → Bool) :
      Derives Agree (.along fun _ => true) L → Derives Agree (.onSide fun k => p (key k)) L →
        Derives Agree (.along p) R →
          Derives Agree (.along fun _ => true) (fun e => lookup key (R e) (L e))
  | upstreamTotal {K H U G : Type} {σ : H → Type} {τ : G → Type} {L : E → Table K H σ}
      {R : E → Table U G τ} (key : K → U) (p : U → Bool) :
      Derives Agree (.along fun _ => true) L → Derives Agree (.onSide fun k => p (key k)) L →
        Derives Agree (.along p) R →
          Derives Agree (.along fun _ => true) (fun e => lookupTotal key (R e) (L e))

/-- **Soundness of reach.**  Every fact the rules derive holds of the table, for
every pipeline the operators build. -/
theorem Derives.sound {K H : Type} {σ : H → Type} {φ : Fact K} {F : E → Table K H σ}
    (h : Derives Agree φ F) : φ.Holds Agree F := by
  induction h with
  | root hF => exact hF
  | map f hf _ ih => exact Along.map hf ih
  | map₂ g hg _ _ ih₁ ih₂ => exact Along.map₂ hg ih₁ ih₂
  | split _ ih => exact confined_iff_along_true.mp (Along.confined_keep ih)
  | onSide_keep q X => exact Mensura.onSide_keep q X
  | onSide_map f hf _ ih => exact OnSide.map hf ih
  | onSide_union _ _ ih₁ ih₂ => exact OnSide.union ih₁ ih₂
  | onSide_lookup key R _ ih => exact OnSide.lookup key R ih
  | onSide_lookupTotal key R _ ih => exact OnSide.lookupTotal key R ih
  | upstream key p _ _ _ ihL ihS ihR =>
    exact confined_iff_along_true.mp
      (lookup_upstream_confined key p (confined_iff_along_true.mpr ihL) ihS ihR)
  | upstreamTotal key p _ _ _ ihL ihS ihR =>
    exact confined_iff_along_true.mp
      (lookupTotal_upstream_confined key p (confined_iff_along_true.mpr ihL) ihS ihR)

/-- A table the rules confine is confined. -/
theorem Derives.confined {K H : Type} {σ : H → Type} {F : E → Table K H σ}
    (h : Derives Agree (.along fun _ => true) F) : Confined Agree F :=
  confined_iff_along_true.mpr h.sound

/-! ### The checker's bookkeeping at one split

`Reach` in `crates/mensura-types/src/reach.rs` records, per split, the sides a
table touches, whether the table shares a root with the split's input, and the
side every row lies on, if any (`supported`, an `Option<Side>`).  `View` is
that record at one split, with the sides named relative to the side whose
world `Agree` is: `View.supported` is whether `supported` names that side.
`View.merge` is `Reach::merge` at that split, clause for clause: with
`supported` read relative to one side, keeping it when both inputs name the
same side is a conjunction.

`View.Sound` is what the record claims: touching only this side means
confined; supported means every row on the side, whatever sides the table
touches (a table supported on one side may read the other for values, as the
test part of ADR 0050 reads a statistic fitted on the training part); and
touching no side while sharing no root means confined too.  Each transfer is
proved to keep the claim
(`View.side_mine_sound`, `View.unary_sound`, `View.merge_sound`, and its
instances `View.union_sound`, `View.lookup_sound`), and `Checked.sound`
closes them over every pipeline.

What stays a hypothesis is the field-level part, which the development does
not name: that a split whose predicate reads intact fields with every group
aligned has an input that agrees along it (`Along`), that a stage moves the
side predicate to its output key (`PreservesSide`), and that a lookup the
checker finds aligned is aligned (`q = p ∘ key` with the statistic `Along p`).
-/

/-- The sides of one split a table touches, named relative to the side whose
world `Agree` is: `Touched::Left`, `Right`, `Both` read from one side. -/
inductive Touch where
  | mine
  | theirs
  | both
  deriving DecidableEq

/-- `Touched::union`. -/
def Touch.join (a b : Touch) : Touch := if a = b then a else .both

theorem Touch.join_eq_mine {a b : Touch} (h : a.join b = .mine) : a = .mine ∧ b = .mine := by
  unfold Touch.join at h
  split_ifs at h with hab
  · exact ⟨h, hab ▸ h⟩

/-- What `Reach` records about one split.  `touched = none` is the split absent
from the table's map; `shares` is whether the table's roots meet the split's
input's roots; `supported` is whether `SplitReach::supported` names this
side. -/
structure View where
  touched : Option Touch
  shares : Bool
  supported : Bool

/-- What the record claims, for the side predicate `q` at the table's key.  The
support claim stands apart from `touched`: a table may read the other side for
values and still have every row on this one. -/
def View.Sound (Agree : E → E → Prop) (v : View) (q : K → Bool) (F : E → Table K H σ) :
    Prop :=
  (v.touched = some .mine → Confined Agree F) ∧
  (v.supported = true → OnSide q F) ∧
  (v.touched = none → v.shares = false → Confined Agree F)

/-- `Reach::root`: a store touches no split. -/
def View.store (shares : Bool) : View := ⟨none, shares, false⟩

/-- A store sharing no root with the split's input is one `Agree` leaves alone. -/
theorem View.store_sound {shares : Bool} {F : E → Table K H σ}
    (h : shares = false → Confined Agree F) (q : K → Bool) :
    (View.store shares).Sound Agree q F :=
  ⟨fun ht => by simp [View.store] at ht, fun hs => by simp [View.store] at hs, fun _ hs => h hs⟩

/-- `Reach::split`, one side: confined when the predicate reads only intact
fields and every group is aligned with it (`confines`), supported on its own
side when it reads only intact fields (`rooted`), which names this side only
for the side `.mine`. -/
def View.side (confines rooted : Bool) (t : Touch) : View :=
  ⟨some (if confines then t else .both), true, rooted && decide (t = .mine)⟩

/-- **This side of the split.**  Its rows lie on the side whether or not it is
confined. -/
theorem View.side_mine_sound {confines : Bool} {q : K → Bool} {X : E → Table K H σ}
    (h : confines = true → Along Agree q X) (rooted : Bool) :
    (View.side confines rooted .mine).Sound Agree q (fun e => keep q (X e)) := by
  refine ⟨fun ht => ?_, fun _ => onSide_keep q X, fun ht => by simp [View.side] at ht⟩
  cases confines
  · simp [View.side] at ht
  · exact (h rfl).confined_keep

/-- The other side claims nothing in this side's world. -/
theorem View.side_theirs_sound (confines rooted : Bool) (q : K → Bool) (F : E → Table K H σ) :
    (View.side confines rooted .theirs).Sound Agree q F := by
  refine ⟨fun ht => ?_, fun hs => by simp [View.side] at hs, fun ht => by simp [View.side] at ht⟩
  cases confines <;> simp [View.side] at ht

/-- `Reach::unary`: the record is carried.  `q'` is the side predicate at the
output key; when the stage drops the fields it reads, `q' = true` serves, since
every table lies on the whole key space. -/
theorem View.unary_sound {v : View} {q : K → Bool} {q' : K' → Bool} {F : E → Table K H σ}
    (f : Table K H σ → Table K' H' σ') (hf : PreservesSide q q' f) (h : v.Sound Agree q F) :
    v.Sound Agree q' (fun e => f (F e)) :=
  ⟨fun ht => (h.1 ht).map f, fun hs => (h.2.1 hs).map hf, fun ht hs => (h.2.2 ht hs).map f⟩

/-- `Reach::merge` at one split.  `rowsFromOther` says whether the second input
contributes rows (`union`, `dense`) or only values (`lookup`); `aligned` is
whether `binary` keeps this split by alignment.  Read relative to this side,
`supported` kept when both inputs name the same side is `a.supported &&
b.supported`, and kept from the first input alone is `a.supported`. -/
def View.merge (a b : View) (rowsFromOther aligned : Bool) : View :=
  match a.touched, b.touched with
  | some ta, some tb =>
    ⟨some (ta.join tb), a.shares || b.shares,
      if rowsFromOther then a.supported && b.supported else a.supported⟩
  | some ta, none =>
    ⟨some (if b.shares && !aligned then .both else ta), a.shares || b.shares,
      if rowsFromOther then false else a.supported⟩
  | none, some tb =>
    ⟨some (if a.shares then .both else tb), a.shares || b.shares, false⟩
  | none, none => ⟨none, a.shares || b.shares, false⟩

/-- **The merge is sound** for any two-input stage `g`, given how `g` keeps rows
on the side and, when the split is kept by alignment, that the aligned stage is
confined. -/
theorem View.merge_sound {a b : View} {q : K → Bool} {r : U → Bool}
    {F : E → Table K H σ} {R : E → Table U G τ}
    (g : Table K H σ → Table U G τ → Table K H' σ') (rowsFromOther aligned : Bool)
    (hrows : rowsFromOther = true → OnSide q F → OnSide r R →
      OnSide q (fun e => g (F e) (R e)))
    (hleft : rowsFromOther = false → OnSide q F → OnSide q (fun e => g (F e) (R e)))
    (hal : aligned = true → a.touched = some .mine → a.supported = true ∧
      (Confined Agree F → OnSide q F → Confined Agree (fun e => g (F e) (R e))))
    (ha : a.Sound Agree q F) (hb : b.Sound Agree r R) :
    (View.merge a b rowsFromOther aligned).Sound Agree q (fun e => g (F e) (R e)) := by
  obtain ⟨ha₁, has, ha₂⟩ := ha
  obtain ⟨hb₁, hbs, hb₂⟩ := hb
  unfold View.merge
  rcases hta : a.touched with _ | ta <;> rcases htb : b.touched with _ | tb
  · -- neither input mentions the split
    refine ⟨fun ht => by simp at ht, fun hs => by simp at hs, fun _ hs => ?_⟩
    simp only [Bool.or_eq_false_iff] at hs
    exact Confined.map₂ g (ha₂ hta hs.1) (hb₂ htb hs.2)
  · -- only the second does
    refine ⟨fun ht => ?_, fun hs => by simp at hs, fun ht => by simp at ht⟩
    cases hsa : a.shares
    · simp only [hsa, Option.some.injEq, Bool.false_eq_true, ite_false] at ht
      subst ht
      exact Confined.map₂ g (ha₂ hta hsa) (hb₁ htb)
    · simp [hsa] at ht
  · -- only the first does
    refine ⟨fun ht => ?_, fun hs => ?_, fun ht => by simp at ht⟩
    · simp only [Option.some.injEq] at ht
      by_cases hkeep : (b.shares && !aligned) = true
      · simp [hkeep] at ht
      · simp only [Bool.not_eq_true] at hkeep
        simp only [hkeep] at ht
        subst ht
        have hF := ha₁ hta
        cases hsb : b.shares
        · exact Confined.map₂ g hF (hb₂ htb hsb)
        · have hal' : aligned = true := by
            cases aligned
            · simp [hsb] at hkeep
            · rfl
          obtain ⟨hsup, hconf⟩ := hal hal' hta
          exact hconf hF (has hsup)
    · cases rowsFromOther
      · exact hleft rfl (has hs)
      · simp at hs
  · -- both do
    refine ⟨fun ht => ?_, fun hs => ?_, fun ht => by simp at ht⟩
    · simp only [Option.some.injEq] at ht
      obtain ⟨rfl, rfl⟩ := Touch.join_eq_mine ht
      exact Confined.map₂ g (ha₁ hta) (hb₁ htb)
    · cases rowsFromOther
      · exact hleft rfl (has (by simpa using hs))
      · simp only [ite_true, Bool.and_eq_true] at hs
        exact hrows rfl (has hs.1) (hbs hs.2)

/-- `Reach::union`. -/
def View.union (a b : View) : View := View.merge a b true false

theorem View.union_sound {a b : View} {q : K → Bool} {F F' : E → Table K H σ}
    (ha : a.Sound Agree q F) (hb : b.Sound Agree q F') :
    (View.union a b).Sound Agree q (fun e => Mensura.union (F e) (F' e)) :=
  View.merge_sound Mensura.union true false (fun _ h h' => h.union h')
    (fun h => by simp at h) (fun h => by simp at h) ha hb

/-- `Reach::lookup` at one split: `binary` keeps the split by alignment when the
left touches one side and is supported on that very side (`sideSupported`,
`s.supported == s.touched.side()`, which from the side `.theirs` this view
cannot read), the statistic does not mention the split, and the lookup is
aligned along a single intact field (`fieldAligned`). -/
def View.lookup (a b : View) (sideSupported fieldAligned : Bool) : View :=
  View.merge a b false
    (decide (a.touched ≠ some .both) && sideSupported && decide (b.touched = none) &&
      fieldAligned)

/-- `hside`: touching this side, being supported on the side touched is being
supported on this side. -/
theorem View.lookup_sound {a b : View} {q : K → Bool} {r : U → Bool}
    {L : E → Table K H σ} {R : E → Table U G τ} (key : K → U) (p : U → Bool)
    (sideSupported fieldAligned : Bool)
    (hside : a.touched = some .mine → sideSupported = a.supported)
    (hfa : fieldAligned = true → q = (fun k => p (key k)) ∧ Along Agree p R)
    (ha : a.Sound Agree q L) (hb : b.Sound Agree r R) :
    (View.lookup a b sideSupported fieldAligned).Sound Agree q
      (fun e => Mensura.lookup key (R e) (L e)) := by
  refine View.merge_sound (fun T X => Mensura.lookup key X T) false _ (fun h => by simp at h)
    (fun _ h => h.lookup key R) (fun hal hta => ?_) ha hb
  simp only [Bool.and_eq_true, decide_eq_true_eq] at hal
  obtain ⟨⟨⟨_, hsup⟩, _⟩, hf⟩ := hal
  obtain ⟨rfl, hR⟩ := hfa hf
  exact ⟨hside hta ▸ hsup, fun hL hS => lookup_upstream_confined key p hL hS hR⟩

/-- `Reach::dense`: its population's keys become rows, and it keeps nothing by
alignment.  `hrows` is that the stage fills only keys its inputs lie on. -/
theorem View.dense_sound {a b : View} {q : K → Bool} {F F' : E → Table K H σ}
    (g : Table K H σ → Table K H σ → Table K H' σ')
    (hrows : OnSide q F → OnSide q F' → OnSide q (fun e => g (F e) (F' e)))
    (ha : a.Sound Agree q F) (hb : b.Sound Agree q F') :
    (View.merge a b true false).Sound Agree q (fun e => g (F e) (F' e)) :=
  View.merge_sound g true false (fun _ => hrows) (fun h => by simp at h)
    (fun h => by simp at h) ha hb

/-- **The checker's bookkeeping over a whole pipeline.**  Each constructor is
one transfer of `reach.rs`, with the record it computes; the field-level facts
it cannot see are its hypotheses. -/
inductive Checked (Agree : E → E → Prop) :
    {K H : Type} → {σ : H → Type} → View → (K → Bool) → (E → Table K H σ) → Prop
  | store {K H : Type} {σ : H → Type} {F : E → Table K H σ} (shares : Bool) (q : K → Bool) :
      (shares = false → Confined Agree F) → Checked Agree (View.store shares) q F
  | side_mine {K H : Type} {σ : H → Type} {v : View} {q₀ : K → Bool} {X : E → Table K H σ}
      (confines rooted : Bool) (q : K → Bool) :
      Checked Agree v q₀ X → (confines = true → Along Agree q X) →
        Checked Agree (View.side confines rooted .mine) q (fun e => keep q (X e))
  | side_theirs {K H : Type} {σ : H → Type} {v : View} {q₀ : K → Bool} {X : E → Table K H σ}
      (confines rooted : Bool) (q : K → Bool) (s : K → Bool) :
      Checked Agree v q₀ X →
        Checked Agree (View.side confines rooted .theirs) q (fun e => keep s (X e))
  | unary {K H K' H' : Type} {σ : H → Type} {σ' : H' → Type} {v : View} {q : K → Bool}
      {q' : K' → Bool} {F : E → Table K H σ} (f : Table K H σ → Table K' H' σ') :
      PreservesSide q q' f → Checked Agree v q F → Checked Agree v q' (fun e => f (F e))
  | union {K H : Type} {σ : H → Type} {a b : View} {q : K → Bool} {F F' : E → Table K H σ} :
      Checked Agree a q F → Checked Agree b q F' →
        Checked Agree (View.union a b) q (fun e => Mensura.union (F e) (F' e))
  | lookup {K H U G : Type} {σ : H → Type} {τ : G → Type} {a b : View} {q : K → Bool}
      {r : U → Bool} {L : E → Table K H σ} {R : E → Table U G τ} (key : K → U) (p : U → Bool)
      (sideSupported fieldAligned : Bool) :
      (a.touched = some .mine → sideSupported = a.supported) →
      (fieldAligned = true → q = (fun k => p (key k)) ∧ Along Agree p R) →
        Checked Agree a q L → Checked Agree b r R →
          Checked Agree (View.lookup a b sideSupported fieldAligned) q
            (fun e => Mensura.lookup key (R e) (L e))
  | dense {K H H' : Type} {σ : H → Type} {σ' : H' → Type} {a b : View} {q : K → Bool}
      {F F' : E → Table K H σ} (g : Table K H σ → Table K H σ → Table K H' σ') :
      (OnSide q F → OnSide q F' → OnSide q (fun e => g (F e) (F' e))) →
        Checked Agree a q F → Checked Agree b q F' →
          Checked Agree (View.merge a b true false) q (fun e => g (F e) (F' e))

/-- **The checker's record is sound**: whatever `reach.rs` computes at a split,
over any pipeline, holds of the table, given the field-level facts. -/
theorem Checked.sound {K H : Type} {σ : H → Type} {v : View} {q : K → Bool}
    {F : E → Table K H σ} (h : Checked Agree v q F) : v.Sound Agree q F := by
  induction h with
  | store shares q hs => exact View.store_sound hs q
  | side_mine confines rooted q _ hX _ => exact View.side_mine_sound hX rooted
  | side_theirs confines rooted q s _ _ => exact View.side_theirs_sound confines rooted q _
  | unary f hf _ ih => exact View.unary_sound f hf ih
  | union _ _ iha ihb => exact View.union_sound iha ihb
  | lookup key p ss fa hss hfa _ _ iha ihb => exact View.lookup_sound key p ss fa hss hfa iha ihb
  | dense g hrows _ _ iha ihb => exact View.dense_sound g hrows iha ihb

/-- A table the checker records as touching only this side is confined. -/
theorem Checked.confined {K H : Type} {σ : H → Type} {v : View} {q : K → Bool}
    {F : E → Table K H σ} (h : Checked Agree v q F) (ht : v.touched = some .mine) :
    Confined Agree F :=
  h.sound.1 ht

/-- A table the checker records as supported on this side has every row on it,
whatever sides it touches. -/
theorem Checked.onSide {K H : Type} {σ : H → Type} {v : View} {q : K → Bool}
    {F : E → Table K H σ} (h : Checked Agree v q F) (hs : v.supported = true) :
    OnSide q F :=
  h.sound.2.1 hs

/-! ### The surface cases -/

/-- **A statistic fitted on one side is confined to it**, and so is that side with
the statistic joined back.  The root agrees on the training side of the split
`s` (the side `.1`); the statistic is `demote` followed by a per-key reduction. -/
theorem fitted_on_side_confined {C I : Type _} [Fintype I] {H : Type _} {σ : H → Type}
    (s : C × I → Bool) {P : E → Table (C × I) H σ}
    (hP : Along Agree (fun k => !s k) P)
    (f : C → Multiset (Row (H ⊕ Unit) (Sum.elim σ (fun _ => I)))
      → Row (H ⊕ Unit) (Sum.elim σ (fun _ => I))) :
    Confined Agree (fun e => aggregate f (demote (split s (P e)).1)) ∧
    Confined Agree (fun e => lookup Prod.fst (aggregate f (demote (split s (P e)).1))
      (split s (P e)).1) := by
  have htrain : Confined Agree (fun e => (split s (P e)).1) := by
    simp_rw [split_fst_eq_keep]
    exact hP.confined_keep
  have hfit := htrain.map (fun T => aggregate f (demote T))
  exact ⟨hfit, Confined.map₂ (fun T R => lookup Prod.fst R T) htrain hfit⟩

/-- **A statistic gathered along the split's field is confined to each side.**
The whole-table per-`C` statistic joined back along `C`, then split by a
predicate reading only `C`: each side agrees with the run on that side alone
(`lookup_demote_aggregate_split`, read as noninterference). -/
theorem aligned_statistic_confined {C I : Type _} [Fintype I] {H : Type _} {σ : H → Type}
    (p : C → Bool) {P : E → Table (C × I) H σ} (hP : Along Agree (fun k => p k.1) P)
    (f : C → Multiset (Row (H ⊕ Unit) (Sum.elim σ (fun _ => I)))
      → Row (H ⊕ Unit) (Sum.elim σ (fun _ => I))) :
    Confined Agree (fun e => keep (fun k => p k.1)
      (lookup Prod.fst (aggregate f (demote (P e))) (P e))) := by
  have hstat : Along Agree p (fun e => aggregate f (demote (P e))) :=
    (hP.map (readsWithin_demote p)).map (readsWithin_aggregate f p)
  exact (Along.map₂ (readsWithin₂_lookup_aligned Prod.fst p) hP hstat).confined_keep

/-! ### Why the amended rules -/

/-- The environment of the counterexamples: one store keyed by `Bool`, whose
side `true` the world keeps. -/
abbrev Env₀ := Table Bool Unit (fun _ => Unit)

/-- Two environments agree when they hold the same rows at `true`. -/
def agree₀ (e e' : Env₀) : Prop := keep (fun b => b) e = keep (fun b => b) e'

/-- A store with one row, at `false`, off the side. -/
def offSide₀ : Env₀ := ⟨fun b => if b then 0 else {fun _ => some ()}⟩

/-- The empty store. -/
def empty₀ : Env₀ := ⟨fun _ => 0⟩

theorem agree₀_offSide_empty : agree₀ offSide₀ empty₀ := by
  rw [agree₀, keep_eq_keep_iff]
  intro k hk
  simp [offSide₀, empty₀, hk]

/-- **A union with the unsplit root is not confined.**  The side `true` of the
root is confined (`Along.confined_keep`), and the root does not descend from
the split; reading that absence as independence would confine the union, but
the root carries the other side's rows. -/
theorem union_root_not_confined :
    ¬ Confined agree₀ (fun e : Env₀ => union (keep (fun b => b) e) e) := by
  intro h
  have := congrArg (fun T : Env₀ => T.rows false) (h _ _ agree₀_offSide_empty)
  simp [union, keep, offSide₀, empty₀] at this

/-- **A statistic needs the confined table's rows on the side.**  A foreign table
(confined, sharing no root) with a row off the side, joined with the root
itself (which agrees on the side): the join reads the root off the side, so it
is not confined.  This is why the aligned case of the upstream rule asks for
`OnSide`, the checker's `supported`. -/
theorem lookup_upstream_needs_onSide :
    Confined agree₀ (fun _ : Env₀ => offSide₀) ∧
    Along agree₀ (fun b => b) (fun e : Env₀ => e) ∧
    ¬ Confined agree₀ (fun e : Env₀ => lookupTotal id e offSide₀) := by
  refine ⟨fun _ _ _ => rfl, fun _ _ h => h, ?_⟩
  intro h
  have := congrArg (fun T => T.rows false) (h _ _ agree₀_offSide_empty)
  simp [lookupTotal, flatMap, offSide₀, empty₀] at this

/-- `Reach::merge` as first implemented: a split recorded on one input only
kept that input's sides, whatever the other input shared. -/
def View.mergeOld (a b : View) : View :=
  match a.touched, b.touched with
  | some ta, some tb => ⟨some (ta.join tb), a.shares || b.shares, a.supported⟩
  | some ta, none => ⟨some ta, a.shares || b.shares, a.supported⟩
  | none, some tb => ⟨some tb, a.shares || b.shares, false⟩
  | none, none => ⟨none, a.shares || b.shares, false⟩

/-- **The first merge was unsound.**  On a side unioned with its root, it
records the result as touching only that side, which is not confined
(`union_root_not_confined`); the amended merge records both sides. -/
theorem View.mergeOld_unsound :
    (View.mergeOld (View.side true true .mine) (View.store true)).touched = some .mine ∧
    ¬ Confined agree₀ (fun e : Env₀ => Mensura.union (keep (fun b => b) e) e) ∧
    (View.union (View.side true true .mine) (View.store true)).touched = some .both :=
  ⟨rfl, union_root_not_confined, rfl⟩

end Mensura
