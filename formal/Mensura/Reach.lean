module

public import Mensura.SelfLookup

@[expose] public section

/-!
The per-operator lemmas behind the reach propagation rules of ADR 0048
(`docs/decisions/0048-reach-and-self-derived-lookups.md`), beyond the headline
`lookup_self_split` of `Mensura.SelfLookup`.

Each section discharges one obligation the ADR lists under "Formal status".

- **A filtered left side.**  The left argument of a self-derived lookup may be
  any operation that commutes with every split (`CommutesSplit`), not only the
  table the reference was built from: `selfJoin_split_left`,
  `lookup_self_split_left`.  Strict fibre maps, hence `flatMap`, commute with
  every split (`commutesSplit_fiberMap`, `commutesSplit_flatMap`), and so does
  taking a side of another split (`commutesSplit_splitFst`,
  `commutesSplit_splitSnd`).
- **Row-wise stages before the `demote`.**  Precomposing an aligned-commuting
  reference with an operation that commutes with every split keeps it
  aligned-commuting (`CommutesAligned.comp_commutesSplit`); the surface instance
  is `lookup_flatMap_demote_aggregate_split`.
- **The upstream-statistic rule.**  A reference computed from the whole table,
  looked up into one side of an aligned split, equals the same lookup with the
  reference computed on that side alone (`biFiberMap_upstream_split`,
  `lookup_upstream_split`, `lookupTotal_upstream_split`).  The left argument is
  any table split by the same predicate, so this covers a side that was
  transformed before the lookup.
- **The amendments at implementation.**  A store is the trivial gather over its
  own key (`commutesAligned_id`), and a lookup of a store into a table that
  reindexes it (a `promote`) is leak-free on splits read through the lookup key
  (`selfJoin_split_along`, `lookup_self_split_along`, via
  `reindexMap_commutesAlong` and `promote_commutesAlong`).  The gather survives
  `demote` (`CommutesAligned.comp`, `CommutesAligned.then_demote`) and is
  carried by `promote` along the fields it already had
  (`CommutesAligned.then_promote`); growing it by an intact promoted field rests
  on the round trip `promote_demote` (`Mensura.Laws`).

The soundness of reach as a whole, that a table confined to a side is a function
of that side's rows for every pipeline the operator set can build, needs
pipelines as syntax and stays open.
-/

namespace Mensura

variable {K H : Type _} {σ : H → Type}
variable {H₀ : Type _} {σ₀ : H₀ → Type}
variable {H' : Type _} {σ' : H' → Type}
variable {U G : Type _} {τ : G → Type}
variable {V G₂ : Type _} {τ₂ : G₂ → Type}
variable {K₀ : Type _}

/-! ### Operations that commute with every split -/

/-- `f` keeps the key and commutes with every split of it: `f` of a side is that
side of `f` of the whole. -/
def CommutesSplit (f : Table K H₀ σ₀ → Table K H σ) : Prop :=
  ∀ (s : K → Bool) (T : Table K H₀ σ₀),
    f (split s T).1 = (split s (f T)).1 ∧ f (split s T).2 = (split s (f T)).2

theorem commutesSplit_id : CommutesSplit (id : Table K H σ → Table K H σ) :=
  fun _ _ => ⟨rfl, rfl⟩

theorem CommutesSplit.comp {f : Table K H₀ σ₀ → Table K H σ}
    {f' : Table K H σ → Table K H' σ'} (hf' : CommutesSplit f') (hf : CommutesSplit f) :
    CommutesSplit (fun T => f' (f T)) := by
  intro s T
  obtain ⟨e₁, e₂⟩ := hf s T
  obtain ⟨e₁', e₂'⟩ := hf' s (f T)
  exact ⟨(congrArg f' e₁).trans e₁', (congrArg f' e₂).trans e₂'⟩

/-- A strict fibre map commutes with every split. -/
theorem commutesSplit_fiberMap {Φ : K → Multiset (Row H₀ σ₀) → Multiset (Row H σ)}
    (hΦ : Strict Φ) : CommutesSplit (fiberMap Φ) :=
  fun s T => fiberMap_strict_split hΦ s T

/-- `flatMap` (the surface `flat_map`) commutes with every split. -/
theorem commutesSplit_flatMap (φ : K → Row H₀ σ₀ → Multiset (Row H σ)) :
    CommutesSplit (flatMap φ) := by
  rw [flatMap_eq_fiberMap]
  exact commutesSplit_fiberMap (fun k => by simp)

/-- Taking the first side of a split commutes with every other split. -/
theorem commutesSplit_splitFst (s' : K → Bool) :
    CommutesSplit (fun T : Table K H σ => (split s' T).1) := by
  intro s T
  constructor <;>
  · apply Table.ext_rows
    intro k
    simp only [split]
    cases s k <;> cases s' k <;> rfl

/-- Likewise the second side. -/
theorem commutesSplit_splitSnd (s' : K → Bool) :
    CommutesSplit (fun T : Table K H σ => (split s' T).2) := by
  intro s T
  constructor <;>
  · apply Table.ext_rows
    intro k
    simp only [split]
    cases s k <;> cases s' k <;> rfl

/-! ### A filtered left side -/

/-- **The self-join with a transformed left side.**  When the left argument is an
operation `f` of the table that commutes with every split, and the reference `g`
commutes with the splits aligned along `key`, each side of the joined table is the
join computed on that side alone.  `selfJoin_split` is the case `f = id`. -/
theorem selfJoin_split_left (key : K → U)
    {Φ : K → Multiset (Row H σ) → Multiset (Row G τ) → Multiset (Row H' σ')}
    (hΦ : JointlyStrict Φ)
    {f : Table K H₀ σ₀ → Table K H σ} (hf : CommutesSplit f)
    {g : Table K H₀ σ₀ → Table U G τ} (hg : CommutesAligned key g)
    {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR) (T : Table K H₀ σ₀) :
    split s (biFiberMap key Φ (f T) (g T))
      = (biFiberMap key Φ (f (split s T).1) (g (split s T).1),
         biFiberMap key Φ (f (split s T).2) (g (split s T).2)) := by
  obtain ⟨h₁, h₂⟩ := hg s sR hal T
  obtain ⟨e₁, e₂⟩ := hf s T
  rw [h₁, h₂, e₁, e₂]
  ext1 <;>
  · apply Table.ext_rows
    intro k
    have := hal k
    simp only [biFiberMap, split]
    cases hs : s k <;> rw [hs] at this <;> rw [← this] <;> simp [hΦ k]

/-- `lookup` against a reference built from the table, with the left side
transformed first. -/
theorem lookup_self_split_left (key : K → U)
    {f : Table K H₀ σ₀ → Table K H σ} (hf : CommutesSplit f)
    {g : Table K H₀ σ₀ → Table U G τ} (hg : CommutesAligned key g)
    {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR) (T : Table K H₀ σ₀) :
    split s (lookup key (g T) (f T))
      = (lookup key (g (split s T).1) (f (split s T).1),
         lookup key (g (split s T).2) (f (split s T).2)) :=
  selfJoin_split_left key (Φ := fun _ m n => m.bind (fun x =>
      if n.card = 0 then {x.elim (fun _ => none)} else n.map (fun r => x.elim r)))
    (fun k => by simp) hf hg hal T

/-- Likewise for `lookupTotal`. -/
theorem lookupTotal_self_split_left (key : K → U)
    {f : Table K H₀ σ₀ → Table K H σ} (hf : CommutesSplit f)
    {g : Table K H₀ σ₀ → Table U G τ} (hg : CommutesAligned key g)
    {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR) (T : Table K H₀ σ₀) :
    split s (lookupTotal key (g T) (f T))
      = (lookupTotal key (g (split s T).1) (f (split s T).1),
         lookupTotal key (g (split s T).2) (f (split s T).2)) :=
  selfJoin_split_left key (Φ := fun _ m n => m.bind (fun x => n.map (fun r => x.elim r)))
    (fun k => by simp) hf hg hal T

/-! ### Row-wise stages before the `demote` -/

/-- Precomposing an aligned-commuting reference with an operation that commutes
with every split keeps it aligned-commuting. -/
theorem CommutesAligned.comp_commutesSplit {key : K → U}
    {g : Table K H σ → Table U G τ} (hg : CommutesAligned key g)
    {f : Table K H₀ σ₀ → Table K H σ} (hf : CommutesSplit f) :
    CommutesAligned key (fun T => g (f T)) := by
  intro s sR hal T
  obtain ⟨e₁, e₂⟩ := hf s T
  obtain ⟨h₁, h₂⟩ := hg s sR hal (f T)
  exact ⟨(congrArg g e₁).trans h₁, (congrArg g e₂).trans h₂⟩

/-- **Headline.**  A row-wise stage before the statistic, and the same stage on
the left: `flat_map`, then a per-group statistic of the result joined back to it,
then a split on the group key, is leak-free. -/
theorem lookup_flatMap_demote_aggregate_split {D : Type _} [Fintype D]
    (φ : K × D → Row H₀ σ₀ → Multiset (Row H σ))
    (agg : K → Multiset (Row (H ⊕ Unit) (Sum.elim σ (fun _ => D))) →
      Row (H ⊕ Unit) (Sum.elim σ (fun _ => D)))
    {s : K × D → Bool} {sR : K → Bool} (hal : Aligned Prod.fst s sR)
    (T : Table (K × D) H₀ σ₀) :
    split s (lookup Prod.fst (aggregate agg (demote (flatMap φ T))) (flatMap φ T))
      = (lookup Prod.fst (aggregate agg (demote (flatMap φ (split s T).1)))
           (flatMap φ (split s T).1),
         lookup Prod.fst (aggregate agg (demote (flatMap φ (split s T).2)))
           (flatMap φ (split s T).2)) :=
  lookup_self_split_left Prod.fst (commutesSplit_flatMap φ)
    ((demote_then_aggregate_commutesAligned agg).comp_commutesSplit
      (commutesSplit_flatMap φ)) hal T

/-! ### The upstream-statistic rule -/

/-- A binary fibre map is left strict when an empty left fibre yields an empty
output whatever the right fibre: a join never fabricates a left row. -/
def LeftStrict (Φ : K → Multiset (Row H σ) → Multiset (Row G τ) → Multiset (Row H' σ')) :
    Prop :=
  ∀ k n, Φ k 0 n = 0

/-- **A reference fitted on the whole, applied to one side of an aligned split.**
Looking a reference computed from the whole of `T` up into a side of any table `L`
split by the same aligned predicate gives the same result as computing the
reference on that side of `T` alone.  The left table is arbitrary, so the side
may have been transformed before the lookup. -/
theorem biFiberMap_upstream_split (key : K → U) {H₁ : Type _} {σ₁ : H₁ → Type}
    {Φ : K → Multiset (Row H₁ σ₁) → Multiset (Row G τ) → Multiset (Row H' σ')}
    (hΦ : LeftStrict Φ) {g : Table K H σ → Table U G τ} (hg : CommutesAligned key g)
    {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR)
    (T : Table K H σ) (L : Table K H₁ σ₁) :
    biFiberMap key Φ (split s L).1 (g T) = biFiberMap key Φ (split s L).1 (g (split s T).1) ∧
    biFiberMap key Φ (split s L).2 (g T) = biFiberMap key Φ (split s L).2 (g (split s T).2) := by
  obtain ⟨h₁, h₂⟩ := hg s sR hal T
  rw [h₁, h₂]
  constructor <;>
  · apply Table.ext_rows
    intro k
    have := hal k
    simp only [biFiberMap, split]
    cases hs : s k <;> rw [hs] at this <;> rw [← this] <;> simp [hΦ k]

/-- The upstream rule for `lookup`. -/
theorem lookup_upstream_split (key : K → U) {H₁ : Type _} {σ₁ : H₁ → Type}
    {g : Table K H σ → Table U G τ} (hg : CommutesAligned key g)
    {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR)
    (T : Table K H σ) (L : Table K H₁ σ₁) :
    lookup key (g T) (split s L).1 = lookup key (g (split s T).1) (split s L).1 ∧
    lookup key (g T) (split s L).2 = lookup key (g (split s T).2) (split s L).2 :=
  biFiberMap_upstream_split key (Φ := fun _ m n => m.bind (fun x =>
      if n.card = 0 then {x.elim (fun _ => none)} else n.map (fun r => x.elim r)))
    (fun k n => by simp) hg hal T L

/-- The upstream rule for `lookupTotal`. -/
theorem lookupTotal_upstream_split (key : K → U) {H₁ : Type _} {σ₁ : H₁ → Type}
    {g : Table K H σ → Table U G τ} (hg : CommutesAligned key g)
    {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR)
    (T : Table K H σ) (L : Table K H₁ σ₁) :
    lookupTotal key (g T) (split s L).1 = lookupTotal key (g (split s T).1) (split s L).1 ∧
    lookupTotal key (g T) (split s L).2 = lookupTotal key (g (split s T).2) (split s L).2 :=
  biFiberMap_upstream_split key (Φ := fun _ m n => m.bind (fun x => n.map (fun r => x.elim r)))
    (fun k n => by simp) hg hal T L

/-! ### The amendments: a store's trivial gather, and the key moves -/

/-- A store is the trivial gather over its own key: the identity commutes with
every split aligned along the identity. -/
theorem commutesAligned_id :
    CommutesAligned (id : K → K) (id : Table K H σ → Table K H σ) := by
  intro s sR hal T
  have h : s = sR := funext fun k => hal k
  subst h
  exact ⟨rfl, rfl⟩

/-- `f` commutes with the splits of its input read through `r`, which maps each
output key to the input key it reads: splitting the input by `s₀` and applying
`f` gives the side of `f`'s output split by `s₀ ∘ r`.  `CommutesSplit` is the
case `r = id`. -/
def CommutesAlong (r : K → K₀) (f : Table K₀ H₀ σ₀ → Table K H σ) : Prop :=
  ∀ (s₀ : K₀ → Bool) (T : Table K₀ H₀ σ₀),
    f (split s₀ T).1 = (split (fun k => s₀ (r k)) (f T)).1 ∧
    f (split s₀ T).2 = (split (fun k => s₀ (r k)) (f T)).2

/-- A strict reindexing map commutes with the splits read through its reindexing. -/
theorem reindexMap_commutesAlong (r : K → K₀)
    {Φ : K → Multiset (Row H₀ σ₀) → Multiset (Row H σ)} (hΦ : Strict Φ) :
    CommutesAlong r (reindexMap r Φ) := by
  intro s₀ T
  constructor <;>
  · apply Table.ext_rows
    intro k
    simp only [reindexMap, split]
    cases s₀ (r k) <;> simp [hΦ k]

/-- `promote` commutes with the splits of its input read through `Prod.fst`. -/
theorem promote_commutesAlong {β : Type} [DecidableEq β] :
    CommutesAlong Prod.fst (promote (K := K) (H := H) (σ := σ) (β := β)) := by
  rw [promote_eq_reindexMap]
  exact reindexMap_commutesAlong Prod.fst (by intro _; simp)

/-- **The self-join through a reindexing.**  The left argument reads the root
through `r`, the reference gathers it along `keyR`, and the join key is their
composite.  A split of the result read through the join key is leak-free: each
side is the join computed on the matching side of the root. -/
theorem selfJoin_split_along (r : K → K₀) (keyR : K₀ → U)
    {Φ : K → Multiset (Row H σ) → Multiset (Row G τ) → Multiset (Row H' σ')}
    (hΦ : JointlyStrict Φ)
    {f : Table K₀ H₀ σ₀ → Table K H σ} (hf : CommutesAlong r f)
    {g : Table K₀ H₀ σ₀ → Table U G τ} (hg : CommutesAligned keyR g)
    (sR : U → Bool) (T : Table K₀ H₀ σ₀) :
    split (fun k => sR (keyR (r k))) (biFiberMap (fun k => keyR (r k)) Φ (f T) (g T))
      = (biFiberMap (fun k => keyR (r k)) Φ (f (split (fun k₀ => sR (keyR k₀)) T).1)
           (g (split (fun k₀ => sR (keyR k₀)) T).1),
         biFiberMap (fun k => keyR (r k)) Φ (f (split (fun k₀ => sR (keyR k₀)) T).2)
           (g (split (fun k₀ => sR (keyR k₀)) T).2)) := by
  obtain ⟨h₁, h₂⟩ := hg (fun k₀ => sR (keyR k₀)) sR (fun _ => rfl) T
  obtain ⟨e₁, e₂⟩ := hf (fun k₀ => sR (keyR k₀)) T
  rw [h₁, h₂, e₁, e₂]
  ext1 <;>
  · apply Table.ext_rows
    intro k
    simp only [biFiberMap, split]
    cases sR (keyR (r k)) <;> simp [hΦ k]

/-- **A store looked up into a table that reindexes it.**  With the store as its
own trivial gather, a lookup of the store into a table that reads it through `r`
(a `promote` of it, say) is leak-free on every split read through the lookup
key. -/
theorem lookup_self_split_along (r : K → U)
    {f : Table U H₀ σ₀ → Table K H σ} (hf : CommutesAlong r f)
    (sR : U → Bool) (T : Table U H₀ σ₀) :
    split (fun k => sR (r k)) (lookup r T (f T))
      = (lookup r (split sR T).1 (f (split sR T).1),
         lookup r (split sR T).2 (f (split sR T).2)) :=
  selfJoin_split_along r id (Φ := fun _ m n => m.bind (fun x =>
      if n.card = 0 then {x.elim (fun _ => none)} else n.map (fun y => x.elim y)))
    (fun k => by simp) hf commutesAligned_id sR T

/-- Aligned-commuting references compose: the alignment key of the composite is
the composite of the alignment keys. -/
theorem CommutesAligned.comp {key₁ : K → U} {g : Table K H σ → Table U G τ}
    (hg : CommutesAligned key₁ g) {key₂ : U → V} {h : Table U G τ → Table V G₂ τ₂}
    (hh : CommutesAligned key₂ h) :
    CommutesAligned (fun k => key₂ (key₁ k)) (fun T => h (g T)) := by
  intro s sR hal T
  obtain ⟨g₁, g₂⟩ := hg s (fun u => sR (key₂ u)) hal T
  obtain ⟨h₁, h₂⟩ := hh (fun u => sR (key₂ u)) sR (fun _ => rfl) (g T)
  exact ⟨(congrArg h g₁).trans h₁, (congrArg h g₂).trans h₂⟩

/-- A gathered table stays gathered through a `demote`, at the key it leaves. -/
theorem CommutesAligned.then_demote {D : Type _} [Fintype D] {key : K → U × D}
    {g : Table K H σ → Table (U × D) G τ} (hg : CommutesAligned key g) :
    CommutesAligned (fun k => (key k).1) (fun T => Mensura.demote (g T)) :=
  hg.comp demote_commutesAligned

/-- `promote` carries a gather along the fields it already had: a split of the
promoted reference that reads only the old key is the promoted side. -/
theorem CommutesAligned.then_promote {β : Type} [DecidableEq β] {key : K → U}
    {g : Table K H σ → Table U (G ⊕ Unit) (Sum.elim τ (fun _ => β))}
    (hg : CommutesAligned key g) {s : K → Bool} {sR : U → Bool} (hal : Aligned key s sR)
    (T : Table K H σ) :
    promote (g (split s T).1) = (split (fun p : U × β => sR p.1) (promote (g T))).1 ∧
    promote (g (split s T).2) = (split (fun p : U × β => sR p.1) (promote (g T))).2 := by
  obtain ⟨h₁, h₂⟩ := hg s sR hal T
  obtain ⟨e₁, e₂⟩ := promote_commutesAlong (K := U) (H := G) (σ := τ) (β := β) sR (g T)
  exact ⟨(congrArg (fun X => promote X) h₁).trans e₁,
    (congrArg (fun X => promote X) h₂).trans e₂⟩

end Mensura
