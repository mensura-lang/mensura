module

public import Mensura.ReachFields

@[expose] public section

/-!
Keyless tables (ADR 0067): the reach and partition rules at the empty key.

A table keyed by no field has one key value, the empty record, so it has one fiber.
The field-level model of `Mensura.ReachFields` already admits such tables: a `demote`
may erase every key field, and a lookup's right key `G` and carried labels `proj` may
be empty.  This module states what its rules give there, the four obligations of
ADR 0067 decision 5, and the evaluation rule of its decision 7.

1. **Soundness at the empty key.**  `Pipe.reach_sound` carries no hypothesis on the
   size of a key, so it covers pipelines whose shape reaches the empty key.
   `Pipe.demoteAll` erases every field it names (`Pipe.shape_demoteAll`) and is
   well formed when its input is (`Pipe.wf_demoteAll`); a lookup with empty `G` and
   `proj` into a keyless table is well formed (`Pipe.wf_keylessLookup`), and its
   denotation pairs every left row with every right row (`join_empty_key`).
   `Pipe.reach_sound_keylessLookup` is the theorem at such a lookup.
2. **A keyless lookup is unaligned.**  A keyless table's gather is empty, so
   `gatheredAlong` is `none` for a lookup into it (`Pipe.gatheredAlong_keyless`),
   whatever labels it carries, and the result touches every side the right table
   touches, and both sides where the right table reads the split's root for values
   (`Pipe.keylessLookup_touches`, `Pipe.keylessLookup_reads_root`).
3. **A split of a keyless table is constant.**  A predicate reading only fields of an
   empty key reads nothing, so the table lies wholly on one side
   (`Pipe.side_keyless`), and the checker records that side as touched and supported
   (`Reach.split_reads_empty`).
4. **A keyless statistic of a part is in that part.**  The `demote` of every key field
   and the reducer after it keep the split record (`Pipe.stat_splits`), so a statistic
   of a part keeps the part's confinement and support (`Pipe.stat_in_part`).

Decision 7: a reducer at the empty key runs once over the whole table when it has a
row, and not at all when it has none (`bags_empty_key`).

The leak needs no new theorem: `joinMean_not_splitInvariant` in `Mensura.Leak` is the
keyless lookup.
-/

namespace Mensura.Fields

open scoped Classical

noncomputable section

variable {N V S I : Type}

/-! ### The empty key -/

/-- Every record's key at the empty key is the empty record. -/
theorem restrict_empty (r : Rec N V) : restrict ∅ r = fun _ => none := by
  funext n; simp [restrict]

/-- Gluing nothing leaves the record. -/
theorem glue_empty (a r : Rec N V) : glue ∅ a r = r := by
  funext n; simp [glue]

/-- **An empty input gives no row** (ADR 0067 decision 7).  `map_bags` at the empty key
runs its reducer once, over the whole table, when the table has a row, and not at
all when it has none: the one fiber is absent, not present and empty. -/
theorem bags_empty_key (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V))
    (T : Multiset (Rec N V)) :
    bags ∅ Φ T = if T = 0 then 0 else Φ (fun _ => none) T := by
  unfold bags
  split_ifs with hT
  · simp [hT]
  · have hk : (T.map (restrict ∅)).toFinset = {fun _ => none} := by
      ext k
      simp only [Multiset.mem_toFinset, Multiset.mem_map, restrict_empty,
        Finset.mem_singleton]
      constructor
      · rintro ⟨_, _, rfl⟩; rfl
      · rintro rfl
        obtain ⟨a, ha⟩ := Multiset.exists_mem_of_ne_zero hT
        exact ⟨a, ha, rfl⟩
    rw [hk]
    simp [restrict_empty, glue_empty]

/-- A lookup into a keyless table matches every right row. -/
theorem matching_empty (kf : Rec N V → Rec N V) (R : Multiset (Rec N V)) (r : Rec N V) :
    matching ∅ kf R r = R := by
  simp [matching]

/-- **The keyless lookup** (ADR 0067 decision 4): every left row is paired with every
right row; with no right row, `lookup` keeps it as is and `lookup_total` drops it. -/
theorem join_empty_key (total : Bool) (kf : Rec N V → Rec N V) (A : Finset N)
    (R L : Multiset (Rec N V)) :
    join total ∅ kf A R L =
      L.bind fun r => if R = 0 then (if total then 0 else {r}) else R.map fun rr => glue A rr r := by
  simp [join, matching_empty]

/-- Every group is aligned with a predicate that reads nothing. -/
theorem Group.aligned_empty (g : Group N) : g.aligned ∅ = true := by
  cases g <;> simp [Group.aligned]

/-- **A split reading no field** is recorded as touching and supported on its side. -/
theorem Reach.split_reads_empty (r : Reach N S I) (i : I) (b : Bool) :
    (r.split i ∅ b).splits i = some ⟨r.roots, ∅, .of b, some b⟩ := by
  simp [Reach.split, Group.aligned_empty]

/-- A lookup that carries no label is gathered along nothing. -/
theorem Reach.gatheredAlong_empty (a b : Reach N S I) : Reach.gatheredAlong a b ∅ = none := by
  unfold Reach.gatheredAlong
  cases b.gather <;> simp

/-- With nothing gathered, no split is kept by alignment. -/
theorem Reach.alignedAt_none (a b : Reach N S I) (i : I) : Reach.alignedAt a b none i = false := by
  unfold Reach.alignedAt
  cases a.splits i <;> rfl

namespace Pipe

variable (cat : Catalog N S)

/-! ### Demoting every key field -/

/-- `demote f₁ |> demote f₂ |> ...`: each field named, in order. -/
def demoteAll : List N → Pipe N V S I → Pipe N V S I
  | [], x => x
  | f :: fs, x => demoteAll fs (.demote f x)

theorem shape_demoteAll : ∀ (fs : List N) (x : Pipe N V S I),
    (demoteAll fs x).shape cat = ⟨(x.shape cat).key \ fs.toFinset, (x.shape cat).cols⟩
  | [], x => by simp [demoteAll]
  | f :: fs, x => by
    rw [demoteAll, shape_demoteAll fs]
    simp only [shape, Shape.mk.injEq, and_true]
    ext n
    simp only [Finset.mem_sdiff, Finset.mem_erase, List.mem_toFinset, List.mem_cons]
    tauto

/-- Naming every key field leaves the empty key. -/
theorem demoteAll_keyless {fs : List N} {x : Pipe N V S I} (h : (x.shape cat).key ⊆ fs.toFinset) :
    ((demoteAll fs x).shape cat).key = ∅ := by
  rw [shape_demoteAll]
  exact Finset.sdiff_eq_empty_iff_subset.mpr h

theorem den_demoteAll : ∀ (fs : List N) (x : Pipe N V S I), (demoteAll fs x).den cat = x.den cat
  | [], _ => rfl
  | f :: fs, x => by rw [demoteAll, den_demoteAll fs]; rfl

theorem splits_demoteAll : ∀ (fs : List N) (x : Pipe N V S I),
    ((demoteAll fs x).reach cat).splits = (x.reach cat).splits
  | [], _ => rfl
  | f :: fs, x => by rw [demoteAll, splits_demoteAll fs]; rfl

theorem wf_demoteAll : ∀ (fs : List N) (x : Pipe N V S I), (demoteAll fs x).WF cat ↔ x.WF cat
  | [], _ => Iff.rfl
  | f :: fs, x => by rw [demoteAll, wf_demoteAll fs]; rfl

theorem splitsAt_demoteAll (i₀ : I) (p₀ : Rec N V → Bool) (F₀ : Finset N) (X₀ : Pipe N V S I) :
    ∀ (fs : List N) (x : Pipe N V S I),
      SplitsAt i₀ p₀ F₀ X₀ (demoteAll fs x) ↔ SplitsAt i₀ p₀ F₀ X₀ x
  | [], _ => Iff.rfl
  | f :: fs, x => by rw [demoteAll, splitsAt_demoteAll i₀ p₀ F₀ X₀ fs]; rfl

/-! ### Obligation 1: soundness covers the empty key -/

/-- A lookup with no key field and no carried label, into a keyless table, is well
typed when its inputs are and the right table adds no column the left has. -/
theorem wf_keylessLookup {total : Bool} {kf : Rec N V → Rec N V} {r x : Pipe N V S I}
    (hr : r.WF cat) (hx : x.WF cat) (hkey : (r.shape cat).key = ∅)
    (hdis : _root_.Disjoint (r.shape cat).cols (x.shape cat).cols) :
    (lookup total ∅ kf ∅ r x).WF cat :=
  ⟨hr, hx, hkey, by simpa [hkey] using hdis, fun _ hf => absurd hf (Finset.notMem_empty _)⟩

/-- **Obligation 1, at a keyless lookup.**  `reach_sound` holds of a lookup into a
keyless table, with no key field and no carried label. -/
theorem reach_sound_keylessLookup (i₀ : I) (b₀ : Bool) (p₀ : Rec N V → Bool)
    (F₀ : Finset N) (X₀ : Pipe N V S I) {total : Bool} {kf : Rec N V → Rec N V}
    {r x : Pipe N V S I} (hr : r.WF cat) (hx : x.WF cat) (hkey : (r.shape cat).key = ∅)
    (hdis : _root_.Disjoint (r.shape cat).cols (x.shape cat).cols)
    (hc : SplitsAt i₀ p₀ F₀ X₀ (lookup total ∅ kf ∅ r x)) :
    let P := lookup total ∅ kf ∅ r x
    (∀ s, (P.reach cat).splits i₀ = some s → s.touched = Touched.of b₀ →
      Confined (Agree cat b₀ p₀ X₀) (P.den cat)) ∧
    (∀ s, (P.reach cat).splits i₀ = some s → s.supported = some b₀ →
      F₀ ⊆ (P.reach cat).intact → ∀ e, ∀ r ∈ P.den cat e, p₀ r = b₀) ∧
    ((P.reach cat).splits i₀ = none → _root_.Disjoint (P.reach cat).roots (X₀.reach cat).roots →
      Confined (Agree cat b₀ p₀ X₀) (P.den cat)) :=
  reach_sound cat i₀ b₀ p₀ F₀ X₀ (wf_keylessLookup cat hr hx hkey hdis) hc

/-! ### Obligation 2: a keyless lookup is unaligned -/

/-- **A lookup into a keyless table is gathered along nothing**, whatever labels it
carries: a gather's fields are key fields, and there are none. -/
theorem gatheredAlong_keyless {x r : Pipe N V S I} (proj : Finset N)
    (hkey : (r.shape cat).key = ∅) :
    Reach.gatheredAlong (x.reach cat) (r.reach cat) proj = none := by
  unfold Reach.gatheredAlong
  rcases hg : (r.reach cat).gather with _ | G
  · rfl
  · have hG : G = ∅ := Finset.subset_empty.mp (hkey ▸ gather_key cat r G hg)
    simp [hG]

/-- **A keyless lookup touches every side the right table touches**: the right
table's record at a split is kept, or widened to both sides. -/
theorem keylessLookup_touches {total : Bool} {G : Finset N} {kf : Rec N V → Rec N V}
    {proj : Finset N} {r x : Pipe N V S I} (i : I) {sb : SplitR N S}
    (hb : (r.reach cat).splits i = some sb) :
    ∃ s, ((lookup total G kf proj r x).reach cat).splits i = some s ∧
      (s.touched = sb.touched ∨ s.touched = .both) := by
  simp only [reach, Reach.lookup_splits, Reach.merge, hb]
  rcases (x.reach cat).splits i with _ | sa
  · refine ⟨_, rfl, ?_⟩
    split_ifs <;> simp
  · refine ⟨_, rfl, ?_⟩
    simp only [Touched.union]
    split_ifs with h
    · exact .inl h
    · exact .inr rfl

/-- **The global statistic touches both sides.**  A keyless lookup whose right table
reads the split's root for values, with no record of the split, touches both sides of
it wherever the left table has a record: no alignment can keep it. -/
theorem keylessLookup_reads_root {total : Bool} {G : Finset N} {kf : Rec N V → Rec N V}
    {proj : Finset N} {r x : Pipe N V S I} (hkey : (r.shape cat).key = ∅) (i : I)
    {sa : SplitR N S} (ha : (x.reach cat).splits i = some sa)
    (hb : (r.reach cat).splits i = none) (hsh : (r.reach cat).shares sa.roots = true) :
    ∃ s, ((lookup total G kf proj r x).reach cat).splits i = some s ∧ s.touched = .both := by
  simp only [reach, Reach.lookup_splits, Reach.merge, ha, hb, gatheredAlong_keyless cat proj hkey,
    Reach.alignedAt_none, hsh]
  exact ⟨_, rfl, rfl⟩

/-! ### Obligation 3: a split of a keyless table is constant -/

/-- **A keyless table lies wholly on one side** of a split whose predicate reads only
key fields: the empty key has one value, so the predicate is constant. -/
theorem side_keyless {i : I} {b : Bool} {p : Rec N V → Bool} {F : Finset N}
    {x : Pipe N V S I} (hp : Reads (x.shape cat).key p) (hkey : (x.shape cat).key = ∅)
    (e : Env N V S) :
    (side i b p F x).den cat e = if p (fun _ => none) = b then x.den cat e else 0 := by
  have hp' : Reads ∅ p := hkey ▸ hp
  simp only [den]
  split_ifs with hc
  · exact Multiset.filter_eq_self.mpr fun r _ => by rw [hp'.const r (fun _ => none), hc]
  · exact Multiset.filter_eq_nil.mpr fun r _ => by rw [hp'.const r (fun _ => none)]; exact hc

/-- **The checker's record of a keyless split**: reading no field, each side is
recorded as touching only itself and supported on itself, and that record is sound.
Every row of the side lies on it, and it is the same in every two worlds agreeing on
it. -/
theorem side_keyless_sound {i : I} {b : Bool} {p : Rec N V → Bool} {X : Pipe N V S I}
    (hwf : X.WF cat) (hp : Reads ∅ p) (hc : SplitsAt i p ∅ X X) :
    ((side i b p ∅ X).reach cat).splits i = some ⟨(X.reach cat).roots, ∅, .of b, some b⟩ ∧
    Confined (Agree cat b p X) ((side i b p ∅ X).den cat) ∧
    ∀ e, ∀ r ∈ (side i b p ∅ X).den cat e, p r = b := by
  have hrec := Reach.split_reads_empty (X.reach cat) i b
  have hwf' : (side i b p ∅ X).WF cat := ⟨hp, hwf⟩
  have hc' : SplitsAt i p ∅ X (side i b p ∅ X) := ⟨fun _ => ⟨rfl, rfl, rfl⟩, hc⟩
  have hs := reach_sound cat i b p ∅ X hwf' hc'
  exact ⟨hrec, hs.1 _ hrec rfl, hs.2.1 _ hrec rfl (Finset.empty_subset _)⟩

/-! ### Obligation 4: a keyless statistic of a part is in the part -/

/-- The demote of the fields `fs` and the reducer after it keep the split record. -/
theorem stat_splits (fs : List N) (C : Finset N)
    (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V)) (x : Pipe N V S I) :
    ((mapBags C Φ (demoteAll fs x)).reach cat).splits = (x.reach cat).splits :=
  splits_demoteAll cat fs x

/-- **A keyless statistic of a part is in that part** (ADR 0067 decision 5, ADR 0050
decision 4).  Let `x` be a table the checker records, at the split `i₀`, with the
record `s`, and reduce it after a `demote` of the fields `fs`, all of its key when
`fs` covers it (`demoteAll_keyless`).  The statistic keeps the record, so it is
confined to the side `s` touches alone, and when `s` is supported on a side the
statistic has no row in a world where that side is empty. -/
theorem stat_in_part (i₀ : I) (b₀ : Bool) (p₀ : Rec N V → Bool) (F₀ : Finset N)
    (X₀ : Pipe N V S I) (fs : List N) (C : Finset N)
    (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V)) {x : Pipe N V S I}
    (hwf : x.WF cat) (hc : SplitsAt i₀ p₀ F₀ X₀ x) {s : SplitR N S}
    (hs : (x.reach cat).splits i₀ = some s) :
    ((mapBags C Φ (demoteAll fs x)).reach cat).splits i₀ = some s ∧
    (s.touched = Touched.of b₀ →
      Confined (Agree cat b₀ p₀ X₀) ((mapBags C Φ (demoteAll fs x)).den cat)) ∧
    (s.supported = some b₀ → ∀ e, (X₀.den cat e).filter (fun r => p₀ r = b₀) = 0 →
      (mapBags C Φ (demoteAll fs x)).den cat e = 0) := by
  have hrec : ((mapBags C Φ (demoteAll fs x)).reach cat).splits i₀ = some s := by
    rw [stat_splits]; exact hs
  have hwf' : (mapBags C Φ (demoteAll fs x)).WF cat := (wf_demoteAll cat fs x).mpr hwf
  have hc' : SplitsAt i₀ p₀ F₀ X₀ (mapBags C Φ (demoteAll fs x)) :=
    (splitsAt_demoteAll i₀ p₀ F₀ X₀ fs x).mpr hc
  exact ⟨hrec, fun ht => (reach_sound cat i₀ b₀ p₀ F₀ X₀ hwf' hc').1 s hrec ht,
    fun hsup e he => rows_of_side cat i₀ b₀ p₀ F₀ X₀ _ hc' s hrec hsup e he⟩

end Pipe

end

end Mensura.Fields
