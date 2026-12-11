module

public import Mensura.ReachSound

@[expose] public section

/-!
Soundness of reach (ADR 0048) at the level of named fields: pipelines as syntax, and
the checker's bookkeeping as a function of that syntax.

`Mensura.ReachSound` proves the checker's per-split record sound (`Checked.sound`)
given three facts it cannot state without field names: that a split the checker lets
confine has an input agreeing on its side, that each stage moves the side to its
output, and that a lookup it finds aligned is aligned.  This module states them over
named fields and proves them, so the theorem is about what the checker computes, with
no hypothesis beyond typing.

**Encoding.**  A record maps every field name to a value or none (`Rec`).  A table
denotes the multiset of its rows, each a record of every column, key fields included
(`Pipe.den`); its key is a projection of the row (`restrict`), fixed by the type
(`Pipe.shape`).  So `demote` and `promote` move a field between key and attributes
without touching any row, and a side of a split is a predicate on rows.  This is the
choice the field-level rules need: after `demote f` a split by `f` reads an
attribute, so a side cannot be a set of keys (as `keep` is in `ReachSound`), and with
the key inside the row the round trip `demote f |> ... |> promote f` keeps a row on
its side by keeping its value at `f`.  The key-indexed table of `Mensura.Core` is the
same data grouped by that projection.

**Lookup keys** (ADR 0051).  A lookup into a table keyed by the fields `G` takes a key
lambda `kf : Rec N V → Rec N V`, the labelled key record, read only on `G`; a right row
matches when its restriction to `G` is the record's, every value present
(`mem_matching`).  The record is a `Rec` rather than a `G`-indexed function or an
`Option` of one because `Rec` already is the type of labelled records with a missing
value at a field: a key with a missing value matches nothing, as before, without a
second layer of `Option`, and with no dependent type `G → V` to carry through the
syntax.  That its labels are exactly `G` is the typing fact `WF` states (the right
table's key is `G`); fields off `G` are never read.  Reach treats a lookup as aligned
along the labels `.f = k.f` that copy the left row's field of the same name (`proj`,
ADR 0066), whatever the record's other labels, when they are intact on the left and in
the right's gather (`Reach.gatheredAlong`); a key copying none, such as a unit
reference, is the two-input merge, exactly as the checker does.  `join_side` is why:
a matched right row agrees with its left row on the copied fields, so it lies on the
left row's side.

**The world of a side.**  Fix a split, of the input `X₀` by `p₀`, and a side `b₀`.  Two
environments agree (`Pipe.Agree`) when each **row root** of `X₀` (a store whose rows are
`X₀`'s rows) holds the same rows on the side, and every other store the same data.  A
store read only for values, like a reference table a lookup reads, is not cut by the
split, and both worlds share it.

**The checker.**  `Reach` and its operations mirror `reach.rs` clause for clause:
`Reach.merge` is `Reach::merge`, `Reach.settle` is `settle`, `Reach.unary`,
`Reach.split`, `Reach.union`, `Reach.lookup` the transfer functions, and `Pipe.reach`
is `propagate_reach`.  `Reach.view` is the record at one split, and
`Reach.view_merge` shows it is `View.merge` of `ReachSound`.

**The three hypotheses, discharged.**

- Rootedness is `Pipe.along`: a table agrees on a side whose fields are intact and
  aligned with every group, in any two worlds agreeing on that side of its row roots
  and wholly on its other roots.
- Predicate transport is `Pipe.sideAt_transport`: a stage that keeps the side's
  fields intact keeps each row's values there from an input row.
- Lookup alignment is `join_side`, with the gather invariant `Reach.Inv`: a gathered
  table has no group and reads every root for its rows.

`Pipe.sound` closes them over every pipeline, and `Pipe.reach_sound` is the result.

**Support names a side** (ADR 0050).  `SplitR.supported` is the side every row lies
on, if any, so a table that reads the other side for values (the test part with a
statistic fitted on the training part looked up into it) keeps its rows on its own
side; `Pipe.reach_sound` states support with no hypothesis on the sides touched.
`Pipe.partition_separated` is the corollary behind a view in part `p` whose rows
identify entities of `p`: a `p` table confined and supported on its side is unchanged by
the rows a `q` table supported on the other side can hold, and no row of one
agrees with a row of the other on all the fields the predicate reads.

**Covered operators**: every operator the checker propagates reach through: stores,
the sides of a split, `demote`, `promote`, `map_bags`, `flat_map`, `lookup`,
`lookup_total`, `union`, `assume`, `completeness_check`, `closed`, `last`, `window`,
`unpivot`, `pivot`, and `dense`.  Each stage's data is modelled at the grain reach
reads: `closed` is a row filter, `last` and `pivot` replace each key's bag, `window`
and `unpivot` make rows from a row under a fresh key field, and `dense` adds a filled
slot for each population row the input leaves empty.  `dense` is covered for a
population keyed by the residual fields themselves; one reached through a unit
reference matches them under other names, which this model does not rename.
`assume { confined }` is a claim, not a rule, and is left out.

Proving this refuted three rules of `reach.rs`, each with a counterexample here and a
regression test in `pipe_check.rs`: a `demote` of a table reading a root for values
only was gathered (`friendStat_leaks`), a union beside the rows of such a root added
no group (`mixed_leaks`), and `dense` kept a residual key field intact when the
population computed it (`renamed_leaks`).  The first two are amended in `reach.rs`
with the row roots, the third by asking the population's field to be intact.
-/

namespace Mensura.Fields

open scoped Classical

noncomputable section

variable {N V S I : Type}

/-! ### Records and the stages over them -/

/-- A record: a value, or none, at every field name. -/
abbrev Rec (N V : Type) := N → Option V

/-- `p` reads only the fields `F`. -/
def Reads (F : Finset N) (p : Rec N V → Bool) : Prop :=
  ∀ r r' : Rec N V, (∀ n ∈ F, r n = r' n) → p r = p r'

/-- `r` on `K`, none elsewhere: the key of `r` at the key fields `K`. -/
def restrict (K : Finset N) (r : Rec N V) : Rec N V := fun n => if n ∈ K then r n else none

/-- `a` on `A`, `r` elsewhere. -/
def glue (A : Finset N) (a r : Rec N V) : Rec N V := fun n => if n ∈ A then a n else r n

theorem Reads.glue_on {F A : Finset N} {p : Rec N V → Bool} (hp : Reads F p) (hA : F ⊆ A)
    (a r : Rec N V) : p (glue A a r) = p a :=
  hp _ _ fun n hn => by simp [Fields.glue, hA hn]

theorem Reads.glue_off {F A : Finset N} {p : Rec N V → Bool} (hp : Reads F p)
    (hA : _root_.Disjoint F A) (a r : Rec N V) : p (glue A a r) = p r :=
  hp _ _ fun n hn => by simp [Fields.glue, Finset.disjoint_left.mp hA hn]

theorem Reads.restrict_eq {F K : Finset N} {p : Rec N V → Bool} (hp : Reads F p) (hK : F ⊆ K)
    (r : Rec N V) : p (restrict K r) = p r :=
  hp _ _ fun n hn => by simp [Fields.restrict, hK hn]

theorem Reads.mono {F G : Finset N} {p : Rec N V → Bool} (hp : Reads F p) (h : F ⊆ G) :
    Reads G p :=
  fun r r' hr => hp r r' fun n hn => hr n (h hn)

/-- A predicate reading no field is constant. -/
theorem Reads.const {p : Rec N V → Bool} (hp : Reads ∅ p) (r r' : Rec N V) : p r = p r' :=
  hp r r' fun _ hn => absurd hn (Finset.notMem_empty _)

/-- `map_bags` with the key fields `K`: each key's bag is replaced by what `Φ` makes of
it, under that key. -/
def bags (K : Finset N) (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V))
    (T : Multiset (Rec N V)) : Multiset (Rec N V) :=
  (T.map (restrict K)).toFinset.val.bind fun k =>
    (Φ k (T.filter fun r => restrict K r = k)).map (glue K k)

/-- `flat_map` with the key fields `K`: each row's key, with the attributes `φ` makes. -/
def rowwise (K : Finset N) (φ : Rec N V → Multiset (Rec N V)) (T : Multiset (Rec N V)) :
    Multiset (Rec N V) :=
  T.bind fun r => (φ r).map (glue K r)

/-- The rows of `R` a left row `r` matches, `R` keyed by the fields `G`: its
restriction to `G` is the key record `kf r`, read on `G`, every value of which is
present (a missing value has no key to match). -/
def matching (G : Finset N) (kf : Rec N V → Rec N V) (R : Multiset (Rec N V))
    (r : Rec N V) : Multiset (Rec N V) :=
  R.filter fun rr => ∀ n ∈ G, (kf r n).isSome ∧ rr n = kf r n

/-- A right row matches exactly when its key is the key record's, all of it present. -/
theorem mem_matching {G : Finset N} {kf : Rec N V → Rec N V} {R : Multiset (Rec N V)}
    {r rr : Rec N V} :
    rr ∈ matching G kf R r ↔
      rr ∈ R ∧ (∀ n ∈ G, (kf r n).isSome) ∧ restrict G rr = restrict G (kf r) := by
  simp only [matching, Multiset.mem_filter, restrict, funext_iff]
  refine and_congr_right fun _ => ⟨fun h => ⟨fun n hn => (h n hn).1, fun n => ?_⟩,
    fun ⟨h1, h2⟩ n hn => ⟨h1 n hn, by simpa [hn] using h2 n⟩⟩
  by_cases hn : n ∈ G <;> simp [hn, (h n _).2]

/-- `lookup` (`total = false`) and `lookup_total` into a table keyed by the fields `G`,
with the key lambda `kf`: each left row takes the attributes `A` of every right row it
matches; unmatched, it is kept as is or dropped. -/
def join (total : Bool) (G : Finset N) (kf : Rec N V → Rec N V) (A : Finset N)
    (R L : Multiset (Rec N V)) : Multiset (Rec N V) :=
  L.bind fun r =>
    if matching G kf R r = 0 then (if total then 0 else {r})
    else (matching G kf R r).map fun rr => glue A rr r

/-! ### Multiset facts -/

/-- Filtering a bind whose every output carries its input's verdict. -/
theorem filter_bind_of {α β : Type} (q : β → Bool) (c : α → Bool) (s : Multiset α)
    (G : α → Multiset β) (h : ∀ a ∈ s, ∀ y ∈ G a, q y = c a) :
    (s.bind G).filter (fun y => q y) = (s.filter fun a => c a).bind G := by
  induction s using Multiset.induction_on with
  | empty => simp
  | cons a s ih =>
    rw [Multiset.cons_bind, Multiset.filter_add, ih fun b hb => h b (Multiset.mem_cons_of_mem hb)]
    by_cases hc : c a = true
    · rw [Multiset.filter_cons_of_pos s hc, Multiset.cons_bind,
        Multiset.filter_eq_self.mpr fun y hy => (h a (Multiset.mem_cons_self _ _) y hy).trans hc]
    · rw [Multiset.filter_cons_of_neg s hc,
        Multiset.filter_eq_nil.mpr fun y hy => by
          rw [h a (Multiset.mem_cons_self _ _) y hy]; exact hc]
      simp

theorem filter_comm {α : Type} (p q : α → Prop) [DecidablePred p] [DecidablePred q]
    (T : Multiset α) : (T.filter p).filter q = (T.filter q).filter p := by
  rw [Multiset.filter_filter, Multiset.filter_filter]
  exact Multiset.filter_congr fun _ _ => And.comm

/-! ### Each stage commutes with a side it keeps -/

theorem rowwise_filter {F K : Finset N} {q : Rec N V → Bool} (hq : Reads F q) (hK : F ⊆ K)
    (φ : Rec N V → Multiset (Rec N V)) (T : Multiset (Rec N V)) :
    (rowwise K φ T).filter (fun r => q r) = rowwise K φ (T.filter fun r => q r) :=
  filter_bind_of q q T _ fun r _ y hy => by
    obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hy
    exact hq.glue_on hK r a

theorem bags_filter {F K : Finset N} {q : Rec N V → Bool} (hq : Reads F q) (hK : F ⊆ K)
    (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V)) (T : Multiset (Rec N V)) :
    (bags K Φ T).filter (fun r => q r) = bags K Φ (T.filter fun r => q r) := by
  unfold bags
  rw [filter_bind_of q q _ _ fun k _ y hy => by
    obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hy
    exact hq.glue_on hK k a]
  have hkeys : ((T.filter fun r => q r).map (restrict K)).toFinset =
      (T.map (restrict K)).toFinset.filter fun k => q k := by
    rw [← Multiset.toFinset_filter, Multiset.filter_map]
    congr 2
    exact Multiset.filter_congr fun r _ => by simp [Function.comp, hq.restrict_eq hK r]
  rw [hkeys, Finset.filter_val]
  refine Multiset.bind_congr fun k hk => ?_
  obtain ⟨hk, hqk⟩ := Multiset.mem_filter.mp hk
  congr 2
  rw [Multiset.filter_filter]
  refine Multiset.filter_congr fun r _ => ?_
  have hr : restrict K r = k → q r = true := fun h => by rw [← hq.restrict_eq hK r, h]; exact hqk
  tauto

theorem join_filter {F A : Finset N} {q : Rec N V → Bool} (hq : Reads F q) (hA : _root_.Disjoint F A)
    (total : Bool) (G : Finset N) (kf : Rec N V → Rec N V) (R L : Multiset (Rec N V)) :
    (join total G kf A R L).filter (fun r => q r) =
      join total G kf A R (L.filter fun r => q r) :=
  filter_bind_of q q L _ fun r _ y hy => by
    split_ifs at hy
    · simp at hy
    · rw [Multiset.mem_singleton.mp hy]
    · obtain ⟨rr, -, rfl⟩ := Multiset.mem_map.mp hy
      exact hq.glue_off hA rr r

/-- **The aligned lookup.**  When every left row lies on the side `q`, `q` reads only
key fields `F` of the right table (keyed by `G`), and the key record carries each of
them from the left row unchanged (`(.f = k.f)` for every `f` in `F`, whatever its
other labels), the join reads only the right table's rows on the side: a matched
right row agrees with its left row on `F`. -/
theorem join_side {F G A : Finset N} {q : Rec N V → Bool} (hq : Reads F q)
    (hF : F ⊆ G) {kf : Rec N V → Rec N V} (hkf : ∀ r, ∀ n ∈ F, kf r n = r n) (total : Bool)
    (R L : Multiset (Rec N V)) (hL : ∀ r ∈ L, q r = true) :
    join total G kf A R L = join total G kf A (R.filter fun r => q r) L := by
  unfold join
  refine Multiset.bind_congr fun r hr => ?_
  have hm : matching G kf R r = matching G kf (R.filter fun r => q r) r := by
    unfold matching
    rw [Multiset.filter_filter]
    refine Multiset.filter_congr fun rr _ => ?_
    have hrr : (∀ n ∈ G, (kf r n).isSome ∧ rr n = kf r n) → q rr = true := fun he => by
      rw [hq rr r fun n hn => ((he n (hF hn)).2.trans (hkf r n hn))]
      exact hL r hr
    exact ⟨fun h => ⟨h, hrr h⟩, fun h => h.1⟩
  rw [hm]

/-! ### Pipelines as syntax -/

/-- The declared fields of each store: its key and its attributes. -/
structure Catalog (N S : Type) where
  key : S → Finset N
  attrs : S → Finset N

/-- A pipeline.  `side i b p F x` is the side `b` of the split `i` of `x` by `p`, whose
reads the checker over-approximates by `F` (`key_reads`); `lookup total G kf proj r x`
looks up into `r`, keyed by its key fields `G`, with the key lambda `kf` making the
key record, labelled by `G`; `proj` is the set of labels `f` whose value is `k.f`, the
left row's field of the same name. -/
inductive Pipe (N V S I : Type) where
  | store (s : S)
  | side (i : I) (b : Bool) (p : Rec N V → Bool) (F : Finset N) (x : Pipe N V S I)
  | demote (f : N) (x : Pipe N V S I)
  | promote (f : N) (x : Pipe N V S I)
  | mapBags (C : Finset N) (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V))
      (x : Pipe N V S I)
  | flatMap (C : Finset N) (φ : Rec N V → Multiset (Rec N V)) (x : Pipe N V S I)
  | lookup (total : Bool) (G : Finset N) (kf : Rec N V → Rec N V) (proj : Finset N)
      (r x : Pipe N V S I)
  | union (x y : Pipe N V S I)
  /-- `assume { complete }` or `assume { arranged }`: a claim, the identity on data. -/
  | assume (x : Pipe N V S I)
  /-- `completeness_check`, the identity on the data it passes. -/
  | check (x : Pipe N V S I)
  /-- `closed`: the rows of closed windows, a filter. -/
  | closed (c : Rec N V → Bool) (x : Pipe N V S I)
  /-- `last`: each key's bag replaced by a part of it. -/
  | last (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V)) (x : Pipe N V S I)
  /-- `window w`: each row in every window containing it, keyed also by its start `w`. -/
  | window (w : N) (φ : Rec N V → Multiset (Rec N V)) (x : Pipe N V S I)
  /-- `unpivot`: each row as one row per name `n`, holding its value `v`. -/
  | unpivot (n v : N) (φ : Rec N V → Multiset (Rec N V)) (x : Pipe N V S I)
  /-- `pivot`: the names `n` of each key gathered back into one row. -/
  | pivot (n : N) (C : Finset N) (Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V))
      (x : Pipe N V S I)
  /-- `dense w pop`: the windowed rows of `x`, with a filled row at every grid slot of a
  population row that `x` leaves empty. -/
  | dense (w : N) (fill : Rec N V → Multiset (Rec N V)) (pop x : Pipe N V S I)

/-- `dense`'s rows: `X`, and for each population row the slots `fill` makes of it,
carrying its key `Kp`, where `X` has no row at that key `K`. -/
def densify (K Kp : Finset N) (fill : Rec N V → Multiset (Rec N V))
    (P X : Multiset (Rec N V)) : Multiset (Rec N V) :=
  X + ((P.bind fun r => (fill r).map (glue Kp r)).filter fun s =>
    restrict K s ∉ X.map (restrict K))

/-- A side reading key fields of the rows and of the population commutes with
`dense`: a filled slot's side is its population row's, and whether `X` fills it is
decided at its key. -/
theorem densify_filter {F K Kp : Finset N} {q : Rec N V → Bool} (hq : Reads F q) (hK : F ⊆ K)
    (hKp : F ⊆ Kp) (fill : Rec N V → Multiset (Rec N V)) (P X : Multiset (Rec N V)) :
    (densify K Kp fill P X).filter (fun r => q r) =
      densify K Kp fill (P.filter fun r => q r) (X.filter fun r => q r) := by
  unfold densify
  rw [Multiset.filter_add, filter_comm, filter_bind_of q q P _ fun r _ y hy => by
    obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hy
    exact hq.glue_on hKp r a]
  congr 1
  refine Multiset.filter_congr fun s hs => ?_
  have hqs : q s = true := by
    obtain ⟨r, hr, hs⟩ := Multiset.mem_bind.mp hs
    obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hs
    rw [hq.glue_on hKp r a]
    exact (Multiset.mem_filter.mp hr).2
  constructor
  · intro h h'
    apply h
    obtain ⟨x, hx, he⟩ := Multiset.mem_map.mp h'
    exact Multiset.mem_map.mpr ⟨x, (Multiset.mem_filter.mp hx).1, he⟩
  · intro h h'
    apply h
    obtain ⟨x, hx, he⟩ := Multiset.mem_map.mp h'
    refine Multiset.mem_map.mpr ⟨x, Multiset.mem_filter.mpr ⟨hx, ?_⟩, he⟩
    rw [← hq.restrict_eq hK x, he, hq.restrict_eq hK s]
    exact hqs

theorem mem_densify {K Kp : Finset N} {fill : Rec N V → Multiset (Rec N V)}
    {P X : Multiset (Rec N V)} {y : Rec N V} (hy : y ∈ densify K Kp fill P X) :
    y ∈ X ∨ ∃ r ∈ P, ∀ n ∈ Kp, y n = r n := by
  rcases Multiset.mem_add.mp hy with hy | hy
  · exact .inl hy
  · obtain ⟨r, hr, hy⟩ := Multiset.mem_bind.mp (Multiset.mem_filter.mp hy).1
    obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hy
    exact .inr ⟨r, hr, fun n hn => by simp [glue, hn]⟩

/-- The column names of a stage's output (`reach::Shape`): its key and every column. -/
structure Shape (N : Type) where
  key : Finset N
  cols : Finset N

namespace Pipe

variable (cat : Catalog N S)

/-- The output shape, as the type checker computes it. -/
def shape : Pipe N V S I → Shape N
  | store s => ⟨cat.key s, cat.key s ∪ cat.attrs s⟩
  | side _ _ _ _ x => x.shape
  | demote f x => ⟨x.shape.key.erase f, x.shape.cols⟩
  | promote f x => ⟨insert f x.shape.key, x.shape.cols⟩
  | mapBags C _ x => ⟨x.shape.key, x.shape.key ∪ C⟩
  | flatMap C _ x => ⟨x.shape.key, x.shape.key ∪ C⟩
  | lookup _ _ _ _ r x => ⟨x.shape.key, x.shape.cols ∪ (r.shape.cols \ r.shape.key)⟩
  | union x _ => x.shape
  | assume x | check x | closed _ x | last _ x => x.shape
  | window w _ x => ⟨insert w x.shape.key, insert w x.shape.cols⟩
  | unpivot n v _ x => ⟨insert n x.shape.key, insert n x.shape.key ∪ {v}⟩
  | pivot n C _ x => ⟨x.shape.key.erase n, x.shape.key.erase n ∪ C⟩
  | dense _ _ _ x => x.shape

/-- **The denotation.**  A table is the multiset of its rows, each a record of every
column, key fields included: the key is a projection (`restrict`), so `demote` and
`promote` move fields between key and attributes without touching a row. -/
def den : Pipe N V S I → (S → Multiset (Rec N V)) → Multiset (Rec N V)
  | store s, e => e s
  | side _ b p _ x, e => (x.den e).filter fun r => p r = b
  | demote _ x, e => x.den e
  | promote f x, e => (x.den e).filter fun r => (r f).isSome
  | mapBags _ Φ x, e => bags (x.shape cat).key Φ (x.den e)
  | flatMap _ φ x, e => rowwise (x.shape cat).key φ (x.den e)
  | lookup total G kf _ r x, e =>
    join total G kf ((r.shape cat).cols \ (r.shape cat).key) (r.den e) (x.den e)
  | union x y, e => x.den e + y.den e
  | assume x, e | check x, e => x.den e
  | closed c x, e => (x.den e).filter fun r => c r
  | last Φ x, e => bags (x.shape cat).key Φ (x.den e)
  | window _ φ x, e | unpivot _ _ φ x, e => rowwise (x.shape cat).key φ (x.den e)
  | pivot n _ Φ x, e => bags ((x.shape cat).key.erase n) Φ (x.den e)
  | dense _ fill pop x, e =>
    densify (x.shape cat).key (pop.shape cat).key fill (pop.den e) (x.den e)

end Pipe

/-! ### The checker's bookkeeping, mirrored from `reach.rs` -/

/-- `Touched`. -/
inductive Touched where
  | left
  | right
  | both
  deriving DecidableEq

/-- `Touched::of`: the side a predicate's value `true` selects is the left. -/
def Touched.of (b : Bool) : Touched := if b then .left else .right

/-- `Touched::union`. -/
def Touched.union (a b : Touched) : Touched := if a = b then a else .both

/-- `Touched::side`: the one side touched, if any, as the predicate's value that
selects it. -/
def Touched.side : Touched → Option Bool
  | .left => some true
  | .right => some false
  | .both => none

theorem Touched.side_of (b : Bool) : (Touched.of b).side = some b := by
  cases b <;> rfl

/-- `SplitReach`.  `supported = some b` says every row lies on the side `b` (the
rows where the predicate is `b`), read through `reads` while they stay intact. -/
structure SplitR (N S : Type) where
  roots : Finset S
  reads : Finset N
  touched : Touched
  supported : Option Bool

/-- `Group`. -/
inductive Group (N : Type) where
  | fields (G : Finset N)
  | opaque

/-- `Group::aligned`. -/
def Group.aligned (F : Finset N) : Group N → Bool
  | .fields G => decide (F ⊆ G)
  | .opaque => decide (F = ∅)

/-- `Reach`, without `fresh_split`, which only `assume { confined }` reads. -/
structure Reach (N S I : Type) where
  roots : Finset S
  rowRoots : Finset S
  splits : I → Option (SplitR N S)
  groups : Finset (Group N)
  gather : Option (Finset N)
  intact : Finset N

namespace Reach

/-- `Reach::root`. -/
def root (s : S) (key : Finset N) : Reach N S I :=
  ⟨{s}, {s}, fun _ => none, ∅, some key, key⟩

/-- `Reach::shares_root`. -/
def shares (r : Reach N S I) (roots : Finset S) : Bool := decide ¬ _root_.Disjoint r.roots roots

/-- `Reach::reads_rows_of`. -/
def readsRowsOf (a b : Reach N S I) : Bool := decide (∃ s ∈ a.roots \ a.rowRoots, s ∈ b.rowRoots)

/-- `Reach::merge`, clause for clause. -/
def merge (a b : Reach N S I) (rows : Bool) (aligned : I → Bool) : Reach N S I where
  roots := a.roots ∪ b.roots
  rowRoots := if rows then a.rowRoots ∪ b.rowRoots else a.rowRoots
  splits i := match a.splits i, b.splits i with
    | some sa, some sb => some { sa with
        touched := sa.touched.union sb.touched
        supported := if rows then (if sa.supported = sb.supported then sa.supported else none)
          else sa.supported }
    | some sa, none => some { sa with
        touched := if b.shares sa.roots && !aligned i then .both else sa.touched
        supported := if rows then none else sa.supported }
    | none, some sb => some { sb with
        touched := if a.shares sb.roots then .both else sb.touched
        supported := none }
    | none, none => none
  groups := a.groups ∪ b.groups
  gather := none
  intact := ∅

/-- A group whose fields are no longer intact turns opaque. -/
def settleGroup (intact : Finset N) : Group N → Group N
  | .fields G => if G ⊆ intact then .fields G else .opaque
  | .opaque => .opaque

/-- `Reach::settle`. -/
def settle (r : Reach N S I) (sh : Shape N) (keepAttrs : Bool) : Reach N S I :=
  { r with
    intact := r.intact ∩ (if keepAttrs then sh.cols else sh.key)
    groups := r.groups.image (settleGroup (r.intact ∩ (if keepAttrs then sh.cols else sh.key))) }

/-- The unary operations of `Reach::unary`. -/
inductive UOp where
  | demote
  | promote
  | flatMap
  | mapBags
  | assume
  | check
  | closed
  | last
  | window
  | unpivot
  | pivot

/-- The stages that keep attributes intact. -/
def UOp.keepAttrs : UOp → Bool
  | .demote | .promote | .assume | .check => true
  | _ => false

/-- Whether the output is gathered, before its fields are known. -/
def UOp.gathered (r : Reach N S I) : UOp → Bool
  | .flatMap | .mapBags | .promote | .assume | .check => r.gather.isSome
  | .demote => r.gather.isSome || (decide (r.groups = ∅) && decide (r.roots ⊆ r.rowRoots))
  | _ => false

/-- `Reach::unary`. -/
def unary (r : Reach N S I) (op : UOp) (sh : Shape N) : Reach N S I :=
  { r.settle sh op.keepAttrs with
    gather :=
      if op.gathered r && decide (sh.key ∩ (r.settle sh op.keepAttrs).intact).Nonempty
      then some (sh.key ∩ (r.settle sh op.keepAttrs).intact) else none }

/-- `Reach::split`, the side `b`. -/
def split (r : Reach N S I) (i : I) (reads : Finset N) (b : Bool) : Reach N S I :=
  { r with
    gather := none
    splits := Function.update r.splits i (some
      ⟨r.roots, reads,
        if decide (reads ⊆ r.intact) && decide (∀ g ∈ r.groups, g.aligned reads = true)
        then .of b else .both,
        if reads ⊆ r.intact then some b else none⟩) }

/-- `Reach::union`. -/
def union (a b : Reach N S I) (sh : Shape N) : Reach N S I :=
  let m := a.merge b true fun _ => false
  let m := if a.readsRowsOf b || b.readsRowsOf a then { m with groups := insert .opaque m.groups }
    else m
  settle { m with intact := a.intact ∩ b.intact } sh true

/-- `Reach::dense`, the population keyed by the residual fields `residual` themselves:
a residual field stays intact only if the population's is. -/
def dense (input pop : Reach N S I) (residual : Finset N) (sh : Shape N) : Reach N S I :=
  let m := input.merge pop true fun _ => false
  let m := if pop.shares input.roots then { m with groups := insert .opaque m.groups } else m
  settle { m with intact := input.intact.filter fun f => f ∈ residual → f ∈ pop.intact } sh false

/-- The fields a lookup is gathered along: the labels it carries from the left row
(`proj`), intact on the left and in the right's gather, when there is one. -/
def gatheredAlong (left right : Reach N S I) (proj : Finset N) : Option (Finset N) :=
  match right.gather with
  | some G => if (proj ∩ left.intact ∩ G).Nonempty then some (proj ∩ left.intact ∩ G) else none
  | none => none

theorem gatheredAlong_spec {left right : Reach N S I} {proj P : Finset N}
    (h : gatheredAlong left right proj = some P) :
    ∃ G, right.gather = some G ∧ P ⊆ proj ∧ P ⊆ left.intact ∧ P ⊆ G := by
  unfold gatheredAlong at h
  rcases hg : right.gather with _ | G
  · simp [hg] at h
  · simp only [hg] at h
    split_ifs at h
    obtain rfl := Option.some.inj h
    exact ⟨G, rfl, fun n hn => by simp_all, fun n hn => by simp_all,
      Finset.inter_subset_right⟩

/-- `Reach::binary`: the splits kept by alignment. -/
def alignedAt (left right : Reach N S I) (gathered : Option (Finset N)) (i : I) : Bool :=
  match left.splits i, gathered with
  | some s, some P =>
    decide (s.touched ≠ .both) && decide (s.supported = s.touched.side) &&
      (right.splits i).isNone && decide (s.reads ⊆ P)
  | _, _ => false

/-- `Reach::lookup`. -/
def lookup (left right : Reach N S I) (proj : Finset N) (sh : Shape N) : Reach N S I :=
  let gathered := gatheredAlong left right proj
  let m := left.merge right false (alignedAt left right gathered)
  let m := if right.shares left.roots then
      { m with groups := insert (match gathered with
        | some P => .fields P
        | none => .opaque) m.groups }
    else m
  settle { m with intact := left.intact } sh true

end Reach

namespace Pipe

variable (cat : Catalog N S)

/-- **The checker's reach of a pipeline**, as `propagate_reach` computes it. -/
def reach : Pipe N V S I → Reach N S I
  | store s => .root s (cat.key s)
  | side i b _ F x => x.reach.split i F b
  | demote f x => x.reach.unary .demote ((demote f x).shape cat)
  | promote f x => x.reach.unary .promote ((promote f x).shape cat)
  | mapBags C Φ x => x.reach.unary .mapBags ((mapBags C Φ x).shape cat)
  | flatMap C φ x => x.reach.unary .flatMap ((flatMap C φ x).shape cat)
  | lookup total G kf proj r x =>
    Reach.lookup x.reach r.reach proj ((lookup total G kf proj r x).shape cat)
  | union x y => Reach.union x.reach y.reach ((union x y).shape cat)
  | assume x => x.reach.unary .assume ((assume x).shape cat)
  | check x => x.reach.unary .check ((check x).shape cat)
  | closed c x => x.reach.unary .closed ((closed c x).shape cat)
  | last Φ x => x.reach.unary .last ((last Φ x).shape cat)
  | window w φ x => x.reach.unary .window ((window w φ x).shape cat)
  | unpivot n v φ x => x.reach.unary .unpivot ((unpivot n v φ x).shape cat)
  | pivot n C Φ x => x.reach.unary .pivot ((pivot n C Φ x).shape cat)
  | dense w fill pop x =>
    Reach.dense x.reach pop.reach ((x.shape cat).key.erase w) ((dense w fill pop x).shape cat)

/-- What the type checker guarantees and the rules rely on: a split's `F` covers what
its predicate reads, a lookup's right table is keyed by the key record's labels `G`
and adds no column the left has, each label `f` in `proj` carries the left row's
field `f` unchanged (`.f = k.f`), the key fields `window`
and `unpivot` add are fresh, and `dense`'s population is keyed by the residual fields
themselves, its window column carrying a window fact (so not intact). -/
def WF : Pipe N V S I → Prop
  | store _ => True
  | side _ _ p F x => Reads F p ∧ x.WF
  | demote _ x | promote _ x | mapBags _ _ x | flatMap _ _ x => x.WF
  | lookup _ G kf proj r x =>
    r.WF ∧ x.WF ∧ (r.shape cat).key = G ∧
      _root_.Disjoint ((r.shape cat).cols \ (r.shape cat).key) (x.shape cat).cols ∧
      ∀ f ∈ proj, ∀ rec, kf rec f = rec f
  | union x y => x.WF ∧ y.WF
  | assume x | check x | closed _ x | last _ x | pivot _ _ _ x => x.WF
  | window w _ x => x.WF ∧ w ∉ (x.shape cat).cols
  | unpivot n _ _ x => x.WF ∧ n ∉ (x.shape cat).cols
  | dense w _ pop x =>
    pop.WF ∧ x.WF ∧ (pop.shape cat).key = (x.shape cat).key.erase w ∧ w ∉ (x.reach cat).intact

end Pipe

/-! ### What the record always satisfies -/

namespace Reach

section Proj

variable (r a b : Reach N S I) (op : UOp) (sh : Shape N) (i : I) (F : Finset N) (c : Bool)
  (proj : Finset N)

@[simp] theorem unary_roots : (r.unary op sh).roots = r.roots := rfl
@[simp] theorem unary_rowRoots : (r.unary op sh).rowRoots = r.rowRoots := rfl
@[simp] theorem unary_splits : (r.unary op sh).splits = r.splits := rfl
@[simp] theorem unary_intact :
    (r.unary op sh).intact = r.intact ∩ (if op.keepAttrs then sh.cols else sh.key) := rfl
@[simp] theorem unary_groups : (r.unary op sh).groups =
    r.groups.image (settleGroup (r.intact ∩ (if op.keepAttrs then sh.cols else sh.key))) := rfl
@[simp] theorem split_roots : (r.split i F c).roots = r.roots := rfl
@[simp] theorem split_rowRoots : (r.split i F c).rowRoots = r.rowRoots := rfl
@[simp] theorem split_intact : (r.split i F c).intact = r.intact := rfl
@[simp] theorem split_groups : (r.split i F c).groups = r.groups := rfl
@[simp] theorem split_gather : (r.split i F c).gather = none := rfl

@[simp] theorem union_roots : (Reach.union a b sh).roots = a.roots ∪ b.roots := by
  unfold Reach.union; split_ifs <;> rfl
@[simp] theorem union_rowRoots : (Reach.union a b sh).rowRoots = a.rowRoots ∪ b.rowRoots := by
  unfold Reach.union; split_ifs <;> rfl
@[simp] theorem union_splits :
    (Reach.union a b sh).splits = (a.merge b true fun _ => false).splits := by
  unfold Reach.union; split_ifs <;> rfl
@[simp] theorem union_intact : (Reach.union a b sh).intact = a.intact ∩ b.intact ∩ sh.cols := by
  unfold Reach.union; split_ifs <;> rfl
@[simp] theorem union_gather : (Reach.union a b sh).gather = none := by
  unfold Reach.union; split_ifs <;> rfl
theorem union_groups : (Reach.union a b sh).groups =
    (if a.readsRowsOf b || b.readsRowsOf a then insert .opaque (a.groups ∪ b.groups)
      else a.groups ∪ b.groups).image (settleGroup (a.intact ∩ b.intact ∩ sh.cols)) := by
  unfold Reach.union; split_ifs <;> rfl

@[simp] theorem lookup_roots : (Reach.lookup a b proj sh).roots = a.roots ∪ b.roots := by
  unfold Reach.lookup; split_ifs <;> rfl
@[simp] theorem lookup_rowRoots : (Reach.lookup a b proj sh).rowRoots = a.rowRoots := by
  unfold Reach.lookup; split_ifs <;> rfl
@[simp] theorem lookup_splits : (Reach.lookup a b proj sh).splits =
    (a.merge b false (alignedAt a b (gatheredAlong a b proj))).splits := by
  unfold Reach.lookup; split_ifs <;> rfl
@[simp] theorem lookup_intact : (Reach.lookup a b proj sh).intact = a.intact ∩ sh.cols := by
  unfold Reach.lookup; split_ifs <;> rfl
@[simp] theorem lookup_gather : (Reach.lookup a b proj sh).gather = none := by
  unfold Reach.lookup; split_ifs <;> rfl
theorem lookup_groups : (Reach.lookup a b proj sh).groups =
    (if b.shares a.roots then
      insert (match gatheredAlong a b proj with
        | some P => .fields P
        | none => .opaque) (a.groups ∪ b.groups)
      else a.groups ∪ b.groups).image (settleGroup (a.intact ∩ sh.cols)) := by
  unfold Reach.lookup; split_ifs <;> rfl

end Proj

/-- The invariants of a record: row roots are roots, there is a root, and a gathered
table has no group and reads every root for its rows. -/
structure Inv (r : Reach N S I) : Prop where
  row : r.rowRoots ⊆ r.roots
  ne : r.roots.Nonempty
  gather : ∀ G, r.gather = some G → G ⊆ r.intact ∧ r.groups = ∅ ∧ r.roots ⊆ r.rowRoots

theorem Inv.unary {r : Reach N S I} (h : r.Inv) (op : UOp) (sh : Shape N) :
    (r.unary op sh).Inv := by
  refine ⟨h.row, h.ne, fun G hG => ?_⟩
  unfold Reach.unary at hG
  split_ifs at hG with hc
  obtain rfl := Option.some.inj hG
  simp only [Bool.and_eq_true, decide_eq_true_eq] at hc
  have hpre : r.groups = ∅ ∧ r.roots ⊆ r.rowRoots := by
    have hc1 := hc.1
    cases op
    case demote =>
      simp only [UOp.gathered, Bool.or_eq_true, Bool.and_eq_true, decide_eq_true_eq,
        Option.isSome_iff_exists] at hc1
      rcases hc1 with ⟨G', hG'⟩ | hd
      · exact (h.gather G' hG').2
      · exact hd
    all_goals first
      | (simp [UOp.gathered] at hc1; done)
      | (obtain ⟨G', hG'⟩ := Option.isSome_iff_exists.mp hc1
         exact (h.gather G' hG').2)
  refine ⟨Finset.inter_subset_right, ?_, hpre.2⟩
  simp [hpre.1]

theorem Inv.split {r : Reach N S I} (h : r.Inv) (i : I) (F : Finset N) (b : Bool) :
    (r.split i F b).Inv :=
  ⟨h.row, h.ne, fun _ hG => by simp at hG⟩

theorem Inv.union {a b : Reach N S I} (ha : a.Inv) (hb : b.Inv) (sh : Shape N) :
    (Reach.union a b sh).Inv :=
  ⟨by simpa using Finset.union_subset_union ha.row hb.row,
    by simpa using ha.ne.mono Finset.subset_union_left, fun _ hG => by simp at hG⟩

theorem Inv.lookup {a b : Reach N S I} (ha : a.Inv) (proj : Finset N) (sh : Shape N) :
    (Reach.lookup a b proj sh).Inv :=
  ⟨by simpa using ha.row.trans Finset.subset_union_left,
    by simpa using ha.ne.mono Finset.subset_union_left, fun _ hG => by simp at hG⟩

section Dense

variable (a b : Reach N S I) (R : Finset N) (sh : Shape N)

@[simp] theorem dense_roots : (Reach.dense a b R sh).roots = a.roots ∪ b.roots := by
  unfold Reach.dense; split_ifs <;> rfl
@[simp] theorem dense_rowRoots : (Reach.dense a b R sh).rowRoots = a.rowRoots ∪ b.rowRoots := by
  unfold Reach.dense; split_ifs <;> rfl
@[simp] theorem dense_splits :
    (Reach.dense a b R sh).splits = (a.merge b true fun _ => false).splits := by
  unfold Reach.dense; split_ifs <;> rfl
@[simp] theorem dense_intact : (Reach.dense a b R sh).intact =
    (a.intact.filter fun f => f ∈ R → f ∈ b.intact) ∩ sh.key := by
  unfold Reach.dense; split_ifs <;> rfl
@[simp] theorem dense_gather : (Reach.dense a b R sh).gather = none := by
  unfold Reach.dense; split_ifs <;> rfl
theorem dense_groups : (Reach.dense a b R sh).groups =
    (if b.shares a.roots then insert .opaque (a.groups ∪ b.groups) else a.groups ∪ b.groups).image
      (settleGroup ((a.intact.filter fun f => f ∈ R → f ∈ b.intact) ∩ sh.key)) := by
  unfold Reach.dense; split_ifs <;> rfl

end Dense

theorem Inv.dense {a b : Reach N S I} (ha : a.Inv) (hb : b.Inv) (R : Finset N) (sh : Shape N) :
    (Reach.dense a b R sh).Inv :=
  ⟨by simpa using Finset.union_subset_union ha.row hb.row,
    by simpa using ha.ne.mono Finset.subset_union_left, fun _ hG => by simp at hG⟩

end Reach

namespace Pipe

variable (cat : Catalog N S)

theorem inv : ∀ P : Pipe N V S I, (P.reach cat).Inv
  | store s => ⟨by simp [reach, Reach.root], by simp [reach, Reach.root],
      fun G hG => by simp_all [reach, Reach.root]⟩
  | side _ _ _ _ x => (inv x).split _ _ _
  | demote _ x | promote _ x | mapBags _ _ x | flatMap _ _ x | assume x | check x
  | closed _ x | last _ x | window _ _ x | unpivot _ _ _ x | pivot _ _ _ x => (inv x).unary _ _
  | lookup _ _ _ _ _ x => (inv x).lookup _ _
  | union x y => (inv x).union (inv y) _
  | dense _ _ pop x => (inv x).dense (inv pop) _ _

/-- The intact fields are columns. -/
theorem intact_subset : ∀ P : Pipe N V S I, (P.reach cat).intact ⊆ (P.shape cat).cols
  | store s => by simp [reach, Reach.root, shape]
  | side _ _ _ _ x => by simpa [reach, shape] using intact_subset x
  | demote _ x | promote _ x => by simp [reach, Reach.UOp.keepAttrs, shape]
  | mapBags _ _ x | flatMap _ _ x => by
    simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape]
    exact Finset.inter_subset_right.trans Finset.subset_union_left
  | lookup _ _ _ _ _ x => by simp [reach]
  | union x y => by
    simp only [reach, Reach.union_intact]
    exact Finset.inter_subset_right
  | assume x | check x => by simp [reach, Reach.UOp.keepAttrs, shape]
  | closed _ x | last _ x => by
    simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape]
    exact Finset.inter_subset_left.trans (intact_subset x)
  | window _ _ x => by
    simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape]
    exact Finset.inter_subset_left.trans ((intact_subset x).trans (Finset.subset_insert _ _))
  | unpivot _ _ _ x | pivot _ _ _ x => by
    simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape]
    exact Finset.inter_subset_right.trans Finset.subset_union_left
  | dense _ _ _ x => by
    simp only [reach, Reach.dense_intact, shape]
    exact Finset.inter_subset_left.trans (Finset.filter_subset _ _ |>.trans (intact_subset x))

theorem gather_key : ∀ P : Pipe N V S I, ∀ G, (P.reach cat).gather = some G →
    G ⊆ (P.shape cat).key
  | store s, G, h => by simp_all [reach, Reach.root, shape]
  | side _ _ _ _ _, G, h => by simp [reach] at h
  | demote _ _, G, h | promote _ _, G, h | mapBags _ _ _, G, h | flatMap _ _ _, G, h
  | assume _, G, h | check _, G, h | closed _ _, G, h | last _ _, G, h | window _ _ _, G, h
  | unpivot _ _ _ _, G, h | pivot _ _ _ _, G, h => by
    simp only [reach, Reach.unary] at h
    split_ifs at h
    obtain rfl := Option.some.inj h
    exact Finset.inter_subset_left
  | lookup _ _ _ _ _ _, G, h => by simp [reach] at h
  | union _ _, G, h => by simp [reach] at h
  | dense _ _ _ _, G, h => by simp [reach] at h

/-- A pipeline reads only its roots. -/
theorem den_congr : ∀ (P : Pipe N V S I) {e e' : S → Multiset (Rec N V)},
    (∀ s ∈ (P.reach cat).roots, e s = e' s) → P.den cat e = P.den cat e'
  | store s, _, _, h => h s (by simp [reach, Reach.root])
  | side _ _ _ _ x, _, _, h => by simp only [den]; rw [den_congr x (by simpa [reach] using h)]
  | demote _ x, _, _, h => by simp only [den]; rw [den_congr x (by simpa [reach] using h)]
  | promote _ x, _, _, h => by simp only [den]; rw [den_congr x (by simpa [reach] using h)]
  | mapBags _ _ x, _, _, h => by simp only [den]; rw [den_congr x (by simpa [reach] using h)]
  | flatMap _ _ x, _, _, h => by simp only [den]; rw [den_congr x (by simpa [reach] using h)]
  | lookup _ _ _ _ r x, _, _, h => by
    simp only [reach, Reach.lookup_roots, Finset.mem_union] at h
    simp only [den]
    rw [den_congr x fun s hs => h s (.inl hs), den_congr r fun s hs => h s (.inr hs)]
  | union x y, _, _, h => by
    simp only [reach, Reach.union_roots, Finset.mem_union] at h
    simp only [den]
    rw [den_congr x fun s hs => h s (.inl hs), den_congr y fun s hs => h s (.inr hs)]
  | assume x, _, _, h | check x, _, _, h | closed _ x, _, _, h | last _ x, _, _, h
  | window _ _ x, _, _, h | unpivot _ _ _ x, _, _, h | pivot _ _ _ x, _, _, h => by
    simp only [den]; rw [den_congr x (by simpa [reach] using h)]
  | dense _ _ pop x, _, _, h => by
    simp only [reach, Reach.dense_roots, Finset.mem_union] at h
    simp only [den]
    rw [den_congr x fun s hs => h s (.inl hs), den_congr pop fun s hs => h s (.inr hs)]

end Pipe

/-! ### Rootedness: a split reading intact fields has an input agreeing on its side -/

theorem settleGroup_aligned {I F : Finset N} {g : Group N}
    (h : (Reach.settleGroup I g).aligned F = true) : g.aligned F = true := by
  rcases g with G | _
  · simp only [Reach.settleGroup] at h
    split_ifs at h
    · exact h
    · simp only [Group.aligned, decide_eq_true_eq] at h ⊢
      subst h; exact Finset.empty_subset _
  · exact h

theorem aligned_of_image {gs : Finset (Group N)} {I F : Finset N}
    (h : ∀ g ∈ gs.image (Reach.settleGroup I), g.aligned F = true) :
    ∀ g ∈ gs, g.aligned F = true :=
  fun _ hg => settleGroup_aligned (h _ (Finset.mem_image_of_mem _ hg))

theorem empty_of_opaque {gs : Finset (Group N)} {I F : Finset N}
    (h : ∀ g ∈ gs.image (Reach.settleGroup I), g.aligned F = true) (ho : Group.opaque ∈ gs) :
    F = ∅ := by
  have := h _ (Finset.mem_image_of_mem (Reach.settleGroup I) ho)
  simpa [Reach.settleGroup, Group.aligned] using this

namespace Pipe

variable (cat : Catalog N S)

/-- A side reading no field keeps everything or nothing. -/
theorem along_empty (P : Pipe N V S I) {q : Rec N V → Bool} (hq : Reads ∅ q)
    {e e' : S → Multiset (Rec N V)}
    (h1 : ∀ s ∈ (P.reach cat).rowRoots, (e s).filter (fun r => q r) = (e' s).filter fun r => q r)
    (h2 : ∀ s ∈ (P.reach cat).roots, s ∉ (P.reach cat).rowRoots → e s = e' s) :
    (P.den cat e).filter (fun r => q r) = (P.den cat e').filter fun r => q r := by
  cases hc : q (fun _ => none)
  · have h0 : ∀ M : Multiset (Rec N V), M.filter (fun r => q r) = 0 := fun M =>
      Multiset.filter_eq_nil.mpr fun r _ => by rw [hq.const r (fun _ => none), hc]; simp
    rw [h0, h0]
  · have h0 : ∀ M : Multiset (Rec N V), M.filter (fun r => q r) = M := fun M =>
      Multiset.filter_eq_self.mpr fun r _ => by rw [hq.const r (fun _ => none), hc]
    rw [h0, h0]
    refine den_congr cat P fun s hs => ?_
    by_cases hr : s ∈ (P.reach cat).rowRoots
    · simpa [h0] using h1 s hr
    · exact h2 s hs hr

/-- **Rootedness.**  A table agrees on the side `q` of every pair of environments that
agree on that side of each of its row roots and wholly on every other root, provided
`q` reads only intact fields and every group is aligned with them.  This is what the
checker's `rooted` and `aligned` establish for a split's input. -/
theorem along : ∀ (P : Pipe N V S I), P.WF cat → ∀ {F : Finset N} {q : Rec N V → Bool},
    Reads F q → F ⊆ (P.reach cat).intact →
    (∀ g ∈ (P.reach cat).groups, g.aligned F = true) → ∀ {e e' : S → Multiset (Rec N V)},
    (∀ s ∈ (P.reach cat).rowRoots, (e s).filter (fun r => q r) = (e' s).filter fun r => q r) →
    (∀ s ∈ (P.reach cat).roots, s ∉ (P.reach cat).rowRoots → e s = e' s) →
    (P.den cat e).filter (fun r => q r) = (P.den cat e').filter fun r => q r
  | store s, _, _, _, _, _, _, _, _, h1, _ => h1 s (by simp [reach, Reach.root])
  | side _ _ p _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [den]
    conv_lhs => rw [filter_comm]
    conv_rhs => rw [filter_comm]
    rw [along x hwf.2 hq (by simpa [reach] using hF) (by simpa [reach] using hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | demote _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups] at hF hg
    exact along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)
  | promote _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups] at hF hg
    simp only [den]
    conv_lhs => rw [filter_comm]
    conv_rhs => rw [filter_comm]
    rw [along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | mapBags _ _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups, Reach.UOp.keepAttrs, shape] at hF hg
    simp only [den]
    have hK := hF.trans Finset.inter_subset_right
    rw [bags_filter hq (by simpa using hK), bags_filter hq (by simpa using hK)]
    rw [along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | flatMap _ _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups, Reach.UOp.keepAttrs, shape] at hF hg
    simp only [den]
    have hK := hF.trans Finset.inter_subset_right
    rw [rowwise_filter hq (by simpa using hK), rowwise_filter hq (by simpa using hK)]
    rw [along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | lookup total K kf proj r x, hwf, F, q, hq, hF, hg, e, e', h1, h2 => by
    obtain ⟨hwr, hwx, hkey, hdis, hproj⟩ := hwf
    simp only [reach, Reach.lookup_intact, Reach.lookup_groups, Reach.lookup_roots,
      Reach.lookup_rowRoots, Finset.mem_union] at hF hg h1 h2
    have hFx : F ⊆ (x.reach cat).intact := hF.trans Finset.inter_subset_left
    have hA : _root_.Disjoint F ((r.shape cat).cols \ (r.shape cat).key) :=
      (hdis.mono_right (hFx.trans (intact_subset cat x))).symm
    have hgx : ∀ g ∈ (x.reach cat).groups, g.aligned F = true := fun g hgm =>
      aligned_of_image hg g (by split_ifs <;> simp [hgm])
    have hrow := (inv cat x).row
    have ihx := along x hwx hq hFx hgx h1 fun s hs hs' => h2 s (.inl hs) hs'
    simp only [den]
    rw [join_filter hq hA, join_filter hq hA]
    by_cases hsh : (r.reach cat).shares (x.reach cat).roots = true
    · simp only [hsh, ite_true] at hg
      cases hga : Reach.gatheredAlong (x.reach cat) (r.reach cat) proj with
      | none =>
        rw [hga] at hg
        have hF0 := empty_of_opaque hg (Finset.mem_insert_self _ _)
        subst hF0
        rw [← join_filter hq hA, ← join_filter hq hA]
        exact along_empty cat (lookup total K kf proj r x) hq (by simpa [reach] using h1)
          (by simpa [reach] using h2)
      | some P =>
        rw [hga] at hg
        have hFP : F ⊆ P := by
          have := hg _ (Finset.mem_image_of_mem _ (Finset.mem_insert_self _ _))
          simp only [Reach.settleGroup] at this
          split_ifs at this <;> simp_all [Group.aligned]
        obtain ⟨G, hG, hPp, -, hPG⟩ := Reach.gatheredAlong_spec hga
        obtain ⟨hGi, hG0, hGr⟩ := (inv cat r).gather G hG
        have hFK : F ⊆ K := hkey ▸ (hFP.trans hPG).trans (gather_key cat r G hG)
        have hkf : ∀ rec, ∀ n ∈ F, kf rec n = rec n := fun rec n hn => hproj n (hPp (hFP hn)) rec
        have hside : ∀ L : Multiset (Rec N V), ∀ y ∈ L.filter (fun r => q r), q y = true :=
          fun L y hy => (Multiset.mem_filter.mp hy).2
        rw [join_side hq hFK hkf total (r.den cat e) _ (hside _),
          join_side hq hFK hkf total (r.den cat e') _ (hside _), ihx]
        have ihr := along r hwr hq ((hFP.trans hPG).trans hGi) (by simp [hG0])
            (e := e) (e' := e') (fun s hs => by
              by_cases hx : s ∈ (x.reach cat).rowRoots
              · exact h1 s hx
              · rw [h2 s (.inr ((inv cat r).row hs)) hx])
            (fun s hs hs' => absurd (hGr hs) hs')
        rw [ihr]
    · have hR : r.den cat e = r.den cat e' := den_congr cat r fun s hs => by
        refine h2 s (.inr hs) fun hx => hsh ?_
        simp only [Reach.shares, decide_eq_true_eq]
        exact Finset.not_disjoint_iff.mpr ⟨s, hs, hrow hx⟩
      rw [hR, ihx]
  | union x y, hwf, F, q, hq, hF, hg, e, e', h1, h2 => by
    simp only [reach, Reach.union_intact, Reach.union_groups, Reach.union_roots,
      Reach.union_rowRoots, Finset.mem_union] at hF hg h1 h2
    by_cases hc : ((x.reach cat).readsRowsOf (y.reach cat) || (y.reach cat).readsRowsOf
        (x.reach cat)) = true
    · simp only [hc, ite_true] at hg
      have hF0 := empty_of_opaque hg (Finset.mem_insert_self _ _)
      subst hF0
      exact along_empty cat (union x y) hq (by simpa [reach] using h1)
        (by simpa [reach] using h2)
    · simp only [hc, Bool.false_eq_true, ite_false] at hg
      simp only [Bool.or_eq_true, not_or, Reach.readsRowsOf, decide_eq_true_eq, not_exists,
        not_and, Finset.mem_sdiff] at hc
      simp only [den, Multiset.filter_add]
      rw [along x hwf.1 hq (fun n hn => (Finset.mem_inter.mp (Finset.mem_inter.mp (hF hn)).1).1)
          (fun g hgm => aligned_of_image hg g (Finset.mem_union_left _ hgm))
          (fun s hs => h1 s (.inl hs))
          (fun s hs hs' => h2 s (.inl hs) fun h => h.elim hs' fun hy => hc.1 s ⟨hs, hs'⟩ hy),
        along y hwf.2 hq (fun n hn => (Finset.mem_inter.mp (Finset.mem_inter.mp (hF hn)).1).2)
          (fun g hgm => aligned_of_image hg g (Finset.mem_union_right _ hgm))
          (fun s hs => h1 s (.inr hs))
          (fun s hs hs' => h2 s (.inr hs) fun h => h.elim (fun hx => hc.2 s ⟨hs, hs'⟩ hx) hs')]
  | assume x, hwf, _, _, hq, hF, hg, _, _, h1, h2 | check x, hwf, _, _, hq, hF, hg, _, _, h1, h2 =>
    by
    simp only [reach, Reach.unary_intact, Reach.unary_groups] at hF hg
    exact along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)
  | closed _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups] at hF hg
    simp only [den]
    conv_lhs => rw [filter_comm]
    conv_rhs => rw [filter_comm]
    rw [along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | last _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups, Reach.UOp.keepAttrs, shape] at hF hg
    simp only [den]
    have hK := hF.trans Finset.inter_subset_right
    rw [bags_filter hq (by simpa using hK), bags_filter hq (by simpa using hK)]
    rw [along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | pivot _ _ _ x, hwf, _, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups, Reach.UOp.keepAttrs, shape] at hF hg
    simp only [den]
    have hK := hF.trans Finset.inter_subset_right
    rw [bags_filter hq (by simpa using hK), bags_filter hq (by simpa using hK)]
    rw [along x hwf hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | window _ _ x, hwf, F, _, hq, hF, hg, _, _, h1, h2
  | unpivot _ _ _ x, hwf, F, _, hq, hF, hg, _, _, h1, h2 => by
    simp only [reach, Reach.unary_intact, Reach.unary_groups, Reach.UOp.keepAttrs, shape,
      Bool.false_eq_true, ite_false] at hF hg
    simp only [den]
    have hK : F ⊆ (x.shape cat).key := fun n hn => by
      have := hF hn
      simp only [Finset.mem_inter, Finset.mem_insert] at this
      rcases this.2 with rfl | h
      · exact absurd (intact_subset cat x this.1) hwf.2
      · exact h
    rw [rowwise_filter hq hK, rowwise_filter hq hK]
    rw [along x hwf.1 hq (hF.trans Finset.inter_subset_left) (aligned_of_image hg)
      (by simpa [reach] using h1) (by simpa [reach] using h2)]
  | dense w fill pop x, hwf, F, q, hq, hF, hg, e, e', h1, h2 => by
    obtain ⟨hwp, hwx, hkey, hw⟩ := hwf
    simp only [reach, Reach.dense_intact, Reach.dense_groups, Reach.dense_roots,
      Reach.dense_rowRoots, Finset.mem_union, shape] at hF hg h1 h2
    by_cases hsh : (pop.reach cat).shares (x.reach cat).roots = true
    · simp only [hsh, ite_true] at hg
      have hF0 := empty_of_opaque hg (Finset.mem_insert_self _ _)
      subst hF0
      exact along_empty cat (dense w fill pop x) hq (by simpa [reach] using h1)
        (by simpa [reach] using h2)
    · simp only [hsh, Bool.false_eq_true, ite_false] at hg
      have hdis : _root_.Disjoint (pop.reach cat).roots (x.reach cat).roots := by
        simpa [Reach.shares] using hsh
      have hFx : F ⊆ (x.reach cat).intact := fun n hn =>
        (Finset.mem_filter.mp (Finset.mem_inter.mp (hF hn)).1).1
      have hFK : F ⊆ (x.shape cat).key := fun n hn => (Finset.mem_inter.mp (hF hn)).2
      have hFp : F ⊆ (pop.shape cat).key := by
        rw [hkey]
        intro n hn
        exact Finset.mem_erase.mpr ⟨fun h => hw (h ▸ hFx hn), hFK hn⟩
      have hFpi : F ⊆ (pop.reach cat).intact := fun n hn =>
        (Finset.mem_filter.mp (Finset.mem_inter.mp (hF hn)).1).2 (by rw [← hkey]; exact hFp hn)
      simp only [den]
      rw [densify_filter hq hFK hFp, densify_filter hq hFK hFp,
        along x hwx hq hFx (fun g hgm => aligned_of_image hg g (Finset.mem_union_left _ hgm))
          (fun s hs => h1 s (.inl hs)) (fun s hs hs' => h2 s (.inl hs) fun h =>
            h.elim hs' fun hp => Finset.disjoint_left.mp hdis ((inv cat pop).row hp) hs),
        along pop hwp hq hFpi (fun g hgm => aligned_of_image hg g (Finset.mem_union_right _ hgm))
          (fun s hs => h1 s (.inr hs)) (fun s hs hs' => h2 s (.inr hs) fun h =>
            h.elim (fun hx => Finset.disjoint_left.mp hdis hs ((inv cat x).row hx)) hs')]

end Pipe

/-! ### The record at one split, over rows -/

/-- The data of every store. -/
abbrev Env (N V S : Type) := S → Multiset (Rec N V)

/-- Confinement as noninterference, over rows. -/
def Confined (Ag : Env N V S → Env N V S → Prop) (F : Env N V S → Multiset (Rec N V)) : Prop :=
  ∀ e e', Ag e e' → F e = F e'

/-- Every row lies on the side `q`. -/
def OnSide (q : Rec N V → Bool) (F : Env N V S → Multiset (Rec N V)) : Prop :=
  ∀ e, ∀ r ∈ F e, q r = true

/-- `View.Sound` with sides over rows rather than keys: the round trip
`demote f |> ... |> promote f` keeps a side on `f` while `f` is an attribute.  As
there, the support claim does not depend on the sides touched. -/
def RSound (Ag : Env N V S → Env N V S → Prop) (v : View) (q : Rec N V → Bool)
    (F : Env N V S → Multiset (Rec N V)) : Prop :=
  (v.touched = some .mine → Confined Ag F) ∧
  (v.supported = true → OnSide q F) ∧
  (v.touched = none → v.shares = false → Confined Ag F)

theorem Confined.map₂ {Ag : Env N V S → Env N V S → Prop} {F R : Env N V S → Multiset (Rec N V)}
    (g : Multiset (Rec N V) → Multiset (Rec N V) → Multiset (Rec N V)) (hF : Confined Ag F)
    (hR : Confined Ag R) : Confined Ag fun e => g (F e) (R e) :=
  fun e e' h => by beta_reduce; rw [hF e e' h, hR e e' h]

/-- `View.merge_sound` over rows: the same proof, for any two-input stage. -/
theorem merge_sound {Ag : Env N V S → Env N V S → Prop} {a b : View} {q r : Rec N V → Bool}
    {F R : Env N V S → Multiset (Rec N V)}
    (g : Multiset (Rec N V) → Multiset (Rec N V) → Multiset (Rec N V)) (q' : Rec N V → Bool)
    (rowsFromOther aligned : Bool)
    (hrows : rowsFromOther = true → OnSide q F → OnSide r R → OnSide q' fun e => g (F e) (R e))
    (hleft : rowsFromOther = false → OnSide q F → OnSide q' fun e => g (F e) (R e))
    (hal : aligned = true → a.touched = some .mine → a.supported = true ∧
      (Confined Ag F → OnSide q F → Confined Ag fun e => g (F e) (R e)))
    (ha : RSound Ag a q F) (hb : RSound Ag b r R) :
    RSound Ag (View.merge a b rowsFromOther aligned) q' fun e => g (F e) (R e) := by
  obtain ⟨ha₁, has, ha₂⟩ := ha
  obtain ⟨hb₁, hbs, hb₂⟩ := hb
  unfold View.merge
  rcases hta : a.touched with _ | ta <;> rcases htb : b.touched with _ | tb
  · refine ⟨fun ht => by simp at ht, fun hs => by simp at hs, fun _ hs => ?_⟩
    simp only [Bool.or_eq_false_iff] at hs
    exact Confined.map₂ g (ha₂ hta hs.1) (hb₂ htb hs.2)
  · refine ⟨fun ht => ?_, fun hs => by simp at hs, fun ht => by simp at ht⟩
    cases hsa : a.shares
    · simp only [hsa, Option.some.injEq, Bool.false_eq_true, ite_false] at ht
      subst ht
      exact Confined.map₂ g (ha₂ hta hsa) (hb₁ htb)
    · simp [hsa] at ht
  · refine ⟨fun ht => ?_, fun hs => ?_, fun ht => by simp at ht⟩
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
  · refine ⟨fun ht => ?_, fun hs => ?_, fun ht => by simp at ht⟩
    · simp only [Option.some.injEq] at ht
      obtain ⟨rfl, rfl⟩ := Touch.join_eq_mine ht
      exact Confined.map₂ g (ha₁ hta) (hb₁ htb)
    · cases rowsFromOther
      · exact hleft rfl (has (by simpa using hs))
      · simp only [ite_true, Bool.and_eq_true] at hs
        exact hrows rfl (has hs.1) (hbs hs.2)

/-- A one-input stage carries the record. -/
theorem unary_sound {Ag : Env N V S → Env N V S → Prop} {v : View} {q q' : Rec N V → Bool}
    {F : Env N V S → Multiset (Rec N V)} (f : Multiset (Rec N V) → Multiset (Rec N V))
    (hf : OnSide q F → OnSide q' fun e => f (F e)) (h : RSound Ag v q F) :
    RSound Ag v q' fun e => f (F e) :=
  ⟨fun ht e e' hag => by beta_reduce; rw [(h.1 ht) e e' hag],
    fun hs => hf (h.2.1 hs),
    fun ht hs e e' hag => by beta_reduce; rw [(h.2.2 ht hs) e e' hag]⟩

/-! ### The record of `reach.rs` at one split is a `View` -/

/-- A side of the split, named relative to the side `b₀`. -/
def rel (b₀ : Bool) : Touched → Touch
  | .both => .both
  | t => if t = Touched.of b₀ then .mine else .theirs

theorem rel_union (b₀ : Bool) (x y : Touched) :
    rel b₀ (x.union y) = (rel b₀ x).join (rel b₀ y) := by
  cases x <;> cases y <;> cases b₀ <;> rfl

theorem rel_mine {b₀ : Bool} {t : Touched} (h : rel b₀ t = .mine) : t = Touched.of b₀ := by
  cases t <;> cases b₀ <;> simp_all [rel, Touched.of]

/-- `Reach` at the split `i₀`, from the side `b₀`, the split's input having the roots
`roots₀`: supported when `supported` names the side `b₀`. -/
def Reach.view (r : Reach N S I) (i₀ : I) (b₀ : Bool) (roots₀ : Finset S) : View :=
  ⟨(r.splits i₀).map fun s => rel b₀ s.touched, r.shares roots₀,
    ((r.splits i₀).map fun s => decide (s.supported = some b₀)).getD false⟩

/-- **`View.merge` is `Reach::merge` at one split.** -/
theorem Reach.view_merge {a b : Reach N S I} {i₀ : I} {b₀ : Bool} {roots₀ : Finset S}
    (rows : Bool) (al : I → Bool)
    (hA : ∀ s, a.splits i₀ = some s → s.roots = roots₀)
    (hB : ∀ s, b.splits i₀ = some s → s.roots = roots₀) :
    (a.merge b rows al).view i₀ b₀ roots₀ =
      View.merge (a.view i₀ b₀ roots₀) (b.view i₀ b₀ roots₀) rows (al i₀) := by
  have hsh : (a.merge b rows al).shares roots₀ = (a.shares roots₀ || b.shares roots₀) := by
    simp only [shares, merge, Finset.disjoint_union_left]
    by_cases h1 : _root_.Disjoint a.roots roots₀ <;> by_cases h2 : _root_.Disjoint b.roots roots₀ <;>
      simp [h1, h2]
  unfold view View.merge
  rw [hsh]
  rcases ha : a.splits i₀ with _ | sa <;> rcases hb : b.splits i₀ with _ | sb <;>
    simp only [merge, ha, hb, Option.map_some, Option.map_none, Option.getD_some,
      Option.getD_none]
  · rw [hB sb hb]; split_ifs <;> simp_all [rel]
  · rw [hA sa ha]; split_ifs <;> simp_all [rel]
  · cases rows
    · simp [rel_union]
    · by_cases he : sa.supported = sb.supported
      · simp [rel_union, he]
      · have : ¬ (sa.supported = some b₀ ∧ sb.supported = some b₀) :=
          fun h => he (h.1.trans h.2.symm)
        simp_all [rel_union]

theorem Reach.view_lookup (a b : Reach N S I) (proj : Finset N) (sh : Shape N) (i₀ : I)
    (b₀ : Bool) (roots₀ : Finset S) :
    (Reach.lookup a b proj sh).view i₀ b₀ roots₀ =
      (a.merge b false (alignedAt a b (gatheredAlong a b proj))).view i₀ b₀ roots₀ := by
  simp [view, shares, merge]

theorem Reach.view_union (a b : Reach N S I) (sh : Shape N) (i₀ : I) (b₀ : Bool)
    (roots₀ : Finset S) :
    (Reach.union a b sh).view i₀ b₀ roots₀ = (a.merge b true fun _ => false).view i₀ b₀ roots₀ := by
  simp [view, shares, merge]

theorem Reach.view_dense (a b : Reach N S I) (R : Finset N) (sh : Shape N) (i₀ : I) (b₀ : Bool)
    (roots₀ : Finset S) :
    (Reach.dense a b R sh).view i₀ b₀ roots₀ = (a.merge b true fun _ => false).view i₀ b₀ roots₀ := by
  simp [view, shares, merge]

theorem Reach.merge_splits {a b : Reach N S I} {rows : Bool} {al : I → Bool} {i : I}
    {s : SplitR N S} (h : (a.merge b rows al).splits i = some s) :
    (∃ sa, a.splits i = some sa ∧ s.roots = sa.roots ∧ s.reads = sa.reads) ∨
      (∃ sb, b.splits i = some sb ∧ s.roots = sb.roots ∧ s.reads = sb.reads) := by
  simp only [merge] at h
  rcases ha : a.splits i with _ | sa <;> rcases hb : b.splits i with _ | sb <;>
    simp only [ha, hb, Option.some.injEq, reduceCtorEq] at h <;> subst h
  · exact .inr ⟨sb, rfl, rfl, rfl⟩
  · exact .inl ⟨sa, rfl, rfl, rfl⟩
  · exact .inl ⟨sa, rfl, rfl, rfl⟩

/-- `Reach::merge` keeps a support record only from the tables that give rows: the left
alone when the right gives none (`rows = false`, a lookup), both otherwise. -/
theorem Reach.merge_supported {a b : Reach N S I} {rows : Bool} {al : I → Bool} {i : I}
    {s : SplitR N S} {c : Bool} (h : (a.merge b rows al).splits i = some s)
    (hs : s.supported = some c) :
    (∃ sa, a.splits i = some sa ∧ sa.supported = some c) ∧
      (rows = true → ∃ sb, b.splits i = some sb ∧ sb.supported = some c) := by
  simp only [merge] at h
  rcases ha : a.splits i with _ | sa <;> rcases hb : b.splits i with _ | sb <;>
    simp only [ha, hb, Option.some.injEq, reduceCtorEq] at h <;> subst h
  · simp at hs
  · cases rows <;> simp_all
  · cases rows
    · simp_all
    · simp only [ite_true] at hs
      split_ifs at hs with heq
      exact ⟨⟨sa, rfl, hs⟩, fun _ => ⟨sb, rfl, heq ▸ hs⟩⟩

theorem Reads.beq {F : Finset N} {p : Rec N V → Bool} (hp : Reads F p) (b : Bool) :
    Reads F fun r => p r == b :=
  fun r r' h => by show (p r == b) = (p r' == b); rw [hp r r' h]

theorem filter_beq (p : Rec N V → Bool) (b : Bool) (M : Multiset (Rec N V)) :
    M.filter (fun r => p r = b) = M.filter fun r => (p r == b) = true :=
  Multiset.filter_congr fun _ _ => by simp

/-! ### Soundness of the checker's reach, field by field -/

namespace Pipe

variable (cat : Catalog N S) (i₀ : I) (b₀ : Bool) (p₀ : Rec N V → Bool) (F₀ : Finset N)
  (X₀ : Pipe N V S I)

/-- Every occurrence of the split `i₀` is the split of `X₀` by `p₀`, reading `F₀`: the
checker names a split by its source position, and a pipeline that reuses a side
repeats the same split. -/
def SplitsAt : Pipe N V S I → Prop
  | store _ => True
  | side i _ p F x => (i = i₀ → p = p₀ ∧ F = F₀ ∧ x = X₀) ∧ SplitsAt x
  | demote _ x | promote _ x | mapBags _ _ x | flatMap _ _ x => SplitsAt x
  | lookup _ _ _ _ r x => SplitsAt r ∧ SplitsAt x
  | union x y => SplitsAt x ∧ SplitsAt y
  | assume x | check x | closed _ x | last _ x | window _ _ x | unpivot _ _ _ x
  | pivot _ _ _ x => SplitsAt x
  | dense _ _ pop x => SplitsAt pop ∧ SplitsAt x

/-- The world of the side `b₀` of the split: two environments agree when each row root
of the split's input holds the same rows on the side, and every other store the same
data.  A store read only for values, such as a reference a lookup reads, is not cut by
the split, so it is common to both worlds. -/
def Agree (e e' : Env N V S) : Prop :=
  (∀ s ∈ (X₀.reach cat).rowRoots,
    (e s).filter (fun r => (p₀ r == b₀) = true) = (e' s).filter fun r => (p₀ r == b₀) = true) ∧
  (∀ s ∉ (X₀.reach cat).rowRoots, e s = e' s)

/-- The side, at a table: the split's predicate while the fields it reads are intact,
and every row otherwise. -/
def sideAt (r : Reach N S I) (x : Rec N V) : Bool :=
  if F₀ ⊆ r.intact then p₀ x == b₀ else true

/-- Every record of the split `i₀` is about `X₀` and `F₀`, whose predicate reads `F₀`. -/
theorem splits_inv : ∀ P : Pipe N V S I, P.WF cat → SplitsAt i₀ p₀ F₀ X₀ P →
    ∀ s, (P.reach cat).splits i₀ = some s →
      s.roots = (X₀.reach cat).roots ∧ s.reads = F₀ ∧ Reads F₀ p₀
  | store _, _, _, s, h => by simp [reach, Reach.root] at h
  | side i b p F x, hwf, hc, s, h => by
    by_cases hi : i = i₀
    · subst hi
      obtain ⟨rfl, rfl, rfl⟩ := hc.1 rfl
      simp only [reach, Reach.split, Function.update_self, Option.some.injEq] at h
      subst h
      exact ⟨rfl, rfl, hwf.1⟩
    · simp only [reach, Reach.split, Function.update_of_ne (Ne.symm hi)] at h
      exact splits_inv x hwf.2 hc.2 s h
  | demote _ x, hwf, hc, s, h | promote _ x, hwf, hc, s, h | mapBags _ _ x, hwf, hc, s, h
  | flatMap _ _ x, hwf, hc, s, h | assume x, hwf, hc, s, h | check x, hwf, hc, s, h
  | closed _ x, hwf, hc, s, h | last _ x, hwf, hc, s, h | pivot _ _ _ x, hwf, hc, s, h =>
    splits_inv x hwf hc s h
  | window _ _ x, hwf, hc, s, h | unpivot _ _ _ x, hwf, hc, s, h => splits_inv x hwf.1 hc s h
  | dense _ _ pop x, hwf, hc, s, h => by
    simp only [reach, Reach.dense_splits] at h
    rcases Reach.merge_splits h with ⟨sa, ha, h1, h2⟩ | ⟨sb, hb, h1, h2⟩
    · rw [h1, h2]; exact splits_inv x hwf.2.1 hc.2 sa ha
    · rw [h1, h2]; exact splits_inv pop hwf.1 hc.1 sb hb
  | lookup _ _ _ _ r x, hwf, hc, s, h => by
    simp only [reach, Reach.lookup_splits] at h
    rcases Reach.merge_splits h with ⟨sa, ha, h1, h2⟩ | ⟨sb, hb, h1, h2⟩
    · rw [h1, h2]; exact splits_inv x hwf.2.1 hc.2 sa ha
    · rw [h1, h2]; exact splits_inv r hwf.1 hc.1 sb hb
  | union x y, hwf, hc, s, h => by
    simp only [reach, Reach.union_splits] at h
    rcases Reach.merge_splits h with ⟨sa, ha, h1, h2⟩ | ⟨sb, hb, h1, h2⟩
    · rw [h1, h2]; exact splits_inv x hwf.1 hc.1 sa ha
    · rw [h1, h2]; exact splits_inv y hwf.2 hc.2 sb hb

/-- **Predicate transport.**  A stage that keeps the side's fields intact keeps each
output row's values there from some input row, so it keeps rows on the side. -/
theorem sideAt_transport (hp₀ : Reads F₀ p₀) {a o : Reach N S I}
    {Fi Fo : Env N V S → Multiset (Rec N V)} (hsub : o.intact ⊆ a.intact)
    (hrow : F₀ ⊆ o.intact → ∀ e, ∀ y ∈ Fo e, ∃ x ∈ Fi e, ∀ n ∈ F₀, y n = x n)
    (h : OnSide (sideAt b₀ p₀ F₀ a) Fi) : OnSide (sideAt b₀ p₀ F₀ o) Fo := by
  intro e y hy
  unfold sideAt
  split_ifs with hF
  · obtain ⟨x, hx, hxy⟩ := hrow hF e y hy
    have := h e x hx
    simp only [sideAt, hF.trans hsub, ite_true] at this
    rw [show (p₀ y == b₀) = (p₀ x == b₀) from (hp₀.beq b₀) y x hxy]
    exact this
  · rfl

end Pipe

theorem mem_rowwise {K : Finset N} {φ : Rec N V → Multiset (Rec N V)} {T : Multiset (Rec N V)}
    {y : Rec N V} (hy : y ∈ rowwise K φ T) : ∃ x ∈ T, ∀ n ∈ K, y n = x n := by
  obtain ⟨x, hx, hy⟩ := Multiset.mem_bind.mp hy
  obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hy
  exact ⟨x, hx, fun n hn => by simp [glue, hn]⟩

theorem mem_bags {K : Finset N} {Φ : Rec N V → Multiset (Rec N V) → Multiset (Rec N V)}
    {T : Multiset (Rec N V)} {y : Rec N V} (hy : y ∈ bags K Φ T) :
    ∃ x ∈ T, ∀ n ∈ K, y n = x n := by
  obtain ⟨k, hk, hy⟩ := Multiset.mem_bind.mp hy
  obtain ⟨a, -, rfl⟩ := Multiset.mem_map.mp hy
  obtain ⟨x, hx, rfl⟩ := Multiset.mem_map.mp (Multiset.mem_toFinset.mp hk)
  exact ⟨x, hx, fun n hn => by simp [glue, restrict, hn]⟩

theorem mem_join {total : Bool} {G : Finset N} {kf : Rec N V → Rec N V} {A : Finset N}
    {R L : Multiset (Rec N V)} {y : Rec N V} (hy : y ∈ join total G kf A R L) :
    ∃ x ∈ L, ∀ n ∉ A, y n = x n := by
  obtain ⟨x, hx, hy⟩ := Multiset.mem_bind.mp hy
  refine ⟨x, hx, fun n hn => ?_⟩
  split_ifs at hy
  · simp at hy
  · rw [Multiset.mem_singleton.mp hy]
  · obtain ⟨rr, -, rfl⟩ := Multiset.mem_map.mp hy
    simp [glue, hn]

namespace Pipe

variable (cat : Catalog N S) (i₀ : I) (b₀ : Bool) (p₀ : Rec N V → Bool) (F₀ : Finset N)
  (X₀ : Pipe N V S I)

/-- **The checker's reach is sound at every split.**  Whatever `reach.rs` records at the
split `i₀`, seen from its side `b₀`, holds of the pipeline's table: touching only this
side means confined, and supported means every row on the side while its fields are
intact.  No field-level hypothesis remains: rootedness is `along`, predicate transport
is `sideAt_transport`, and lookup alignment is `join_side`. -/
theorem sound (hp₀ : Reads F₀ p₀) : ∀ P : Pipe N V S I, P.WF cat → SplitsAt i₀ p₀ F₀ X₀ P →
    RSound (Agree cat b₀ p₀ X₀) ((P.reach cat).view i₀ b₀ (X₀.reach cat).roots)
      (sideAt b₀ p₀ F₀ (P.reach cat)) (P.den cat)
  | store s, _, _ => by
    refine ⟨fun ht => by simp [Reach.view, reach, Reach.root] at ht,
      fun hs => by simp [Reach.view, reach, Reach.root] at hs, fun _ hs e e' hag => ?_⟩
    have hs' : s ∉ (X₀.reach cat).roots := by
      simpa [Reach.view, reach, Reach.root, Reach.shares] using hs
    exact hag.2 s fun h => hs' ((inv cat X₀).row h)
  | side i b p F x, hwf, hc => by
    by_cases hi : i = i₀
    · subst hi
      obtain ⟨rfl, rfl, rfl⟩ := hc.1 rfl
      refine ⟨fun ht => ?_, fun hs => ?_, fun ht => by
        simp [Reach.view, reach, Reach.split] at ht⟩
      · simp only [Reach.view, reach, Reach.split, Function.update_self, Option.map_some,
          Option.some.injEq] at ht
        split_ifs at ht with hcond
        · have hb : b = b₀ := by cases b <;> cases b₀ <;> simp_all [rel, Touched.of]
          subst hb
          simp only [Bool.and_eq_true, decide_eq_true_eq] at hcond
          intro e e' hag
          show (x.den cat e).filter _ = (x.den cat e').filter _
          rw [filter_beq, filter_beq]
          exact along cat x hwf.2 (hp₀.beq b) hcond.1 hcond.2 hag.1
            fun s _ hs => hag.2 s hs
        · simp [rel] at ht
      · -- supported on `b₀`: the split reads intact fields and this is the side `b₀`,
        -- whether or not it confines
        simp only [Reach.view, reach, Reach.split, Function.update_self, Option.map_some,
          Option.getD_some, decide_eq_true_eq] at hs
        split_ifs at hs with hF
        obtain rfl : b = b₀ := Option.some.inj hs
        intro e y hy
        simp only [sideAt, reach, Reach.split_intact, hF, ite_true]
        have hy' : y ∈ (x.den cat e).filter fun r => p r = b := hy
        simpa using (Multiset.mem_filter.mp hy').2
    · have hv : ((side i b p F x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
          (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := by
        simp only [Reach.view, reach, Reach.split, Function.update_of_ne (Ne.symm hi)]
        rfl
      rw [hv]
      exact unary_sound (fun M => M.filter fun r => p r = b)
        (fun h e y hy => h e y (Multiset.mem_filter.mp hy).1)
        (sound hp₀ x hwf.2 hc.2)
  | demote f x, hwf, hc => by
    have hv : ((demote f x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := by
      rfl
    rw [hv]
    exact unary_sound id (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach])
      fun _ e y hy => ⟨y, hy, fun _ _ => rfl⟩) (sound hp₀ x hwf hc)
  | promote f x, hwf, hc => by
    have hv : ((promote f x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := by
      rfl
    rw [hv]
    exact unary_sound (fun M => M.filter fun r => (r f).isSome)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach])
        fun _ e y hy => ⟨y, (Multiset.mem_filter.mp hy).1, fun _ _ => rfl⟩)
      (sound hp₀ x hwf hc)
  | mapBags C Φ x, hwf, hc => by
    have hv : ((mapBags C Φ x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := by
      rfl
    rw [hv]
    exact unary_sound (bags (x.shape cat).key Φ)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach]) fun hF e y hy => by
        obtain ⟨z, hz, hyz⟩ := mem_bags hy
        refine ⟨z, hz, fun n hn => hyz n ?_⟩
        have := hF hn
        simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape] at this
        simpa using (Finset.mem_inter.mp this).2)
      (sound hp₀ x hwf hc)
  | flatMap C φ x, hwf, hc => by
    have hv : ((flatMap C φ x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := by
      rfl
    rw [hv]
    exact unary_sound (rowwise (x.shape cat).key φ)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach]) fun hF e y hy => by
        obtain ⟨z, hz, hyz⟩ := mem_rowwise hy
        refine ⟨z, hz, fun n hn => hyz n ?_⟩
        have := hF hn
        simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape] at this
        simpa using (Finset.mem_inter.mp this).2)
      (sound hp₀ x hwf hc)
  | lookup total K kf proj r x, hwf, hc => by
    obtain ⟨hwr, hwx, hkey, hdis, hproj⟩ := hwf
    have ihx := sound hp₀ x hwx hc.2
    have ihr := sound hp₀ r hwr hc.1
    rw [show (lookup total K kf proj r x).reach cat = Reach.lookup (x.reach cat) (r.reach cat)
        proj ((lookup total K kf proj r x).shape cat) from rfl, Reach.view_lookup,
      Reach.view_merge _ _ (fun s hs => (splits_inv cat i₀ p₀ F₀ X₀ x hwx hc.2 s hs).1)
        (fun s hs => (splits_inv cat i₀ p₀ F₀ X₀ r hwr hc.1 s hs).1)]
    have hA : ∀ {F : Finset N}, F ⊆ (x.reach cat).intact →
        _root_.Disjoint F ((r.shape cat).cols \ (r.shape cat).key) := fun hF =>
      (hdis.mono_right (hF.trans (intact_subset cat x))).symm
    refine merge_sound (fun L R => join total K kf ((r.shape cat).cols \ (r.shape cat).key) R L)
      _ false _ (fun h => by simp at h) (fun _ h => ?_) (fun hal hta => ?_) ihx ihr
    · refine sideAt_transport b₀ p₀ F₀ hp₀ (by simp) (fun hF e y hy => ?_) h
      obtain ⟨z, hz, hyz⟩ := mem_join hy
      have hF' : F₀ ⊆ (x.reach cat).intact := by
        intro n hn; have := hF hn; simp at this; exact this.1
      exact ⟨z, hz, fun n hn => hyz n (Finset.disjoint_left.mp (hA hF') hn)⟩
    · simp only [Reach.alignedAt] at hal
      rcases hsx : (x.reach cat).splits i₀ with _ | s
      · simp [hsx] at hal
      rcases hga : Reach.gatheredAlong (x.reach cat) (r.reach cat) proj with _ | P
      · simp [hsx, hga] at hal
      simp only [hsx, hga, Bool.and_eq_true, decide_eq_true_eq, Option.isNone_iff_eq_none] at hal
      obtain ⟨⟨⟨-, hsup⟩, hrn⟩, hreads⟩ := hal
      obtain ⟨-, hsr, -⟩ := splits_inv cat i₀ p₀ F₀ X₀ x hwx hc.2 s hsx
      rw [hsr] at hreads
      have hof : s.touched = Touched.of b₀ := by
        simp only [Reach.view, hsx, Option.map_some, Option.some.injEq] at hta
        exact rel_mine hta
      refine ⟨by simp [Reach.view, hsx, hsup, hof, Touched.side_of], fun hL hS => ?_⟩
      obtain ⟨G, hG, hPp, hPx, hPG⟩ := Reach.gatheredAlong_spec hga
      obtain ⟨hGi, hG0, hGr⟩ := (inv cat r).gather G hG
      have hFK : F₀ ⊆ K := hkey ▸ (hreads.trans hPG).trans (gather_key cat r G hG)
      have hkf : ∀ rec, ∀ n ∈ F₀, kf rec n = rec n := fun rec n hn =>
        hproj n (hPp (hreads hn)) rec
      have hFx : F₀ ⊆ (x.reach cat).intact := hreads.trans hPx
      have hside : ∀ e, ∀ y ∈ x.den cat e, (p₀ y == b₀) = true := fun e y hy => by
        have := hS e y hy
        simpa [sideAt, hFx] using this
      intro e e' hag
      have hR := along cat r hwr (hp₀.beq b₀) ((hreads.trans hPG).trans hGi)
          (by simp [hG0]) (e := e) (e' := e')
          (fun s hs => by
            by_cases hx : s ∈ (X₀.reach cat).rowRoots
            · exact hag.1 s hx
            · rw [hag.2 s hx])
          (fun s hs hs' => absurd (hGr hs) hs')
      show join _ _ _ _ (r.den cat e) (x.den cat e) = join _ _ _ _ (r.den cat e') (x.den cat e')
      rw [join_side (hp₀.beq b₀) hFK hkf total (r.den cat e) _ (hside e),
        join_side (hp₀.beq b₀) hFK hkf total (r.den cat e') _ (hside e'), hR, hL e e' hag]
  | union x y, hwf, hc => by
    rw [show (union x y).reach cat = Reach.union (x.reach cat) (y.reach cat)
        ((union x y).shape cat) from rfl, Reach.view_union,
      Reach.view_merge _ _ (fun s hs => (splits_inv cat i₀ p₀ F₀ X₀ x hwf.1 hc.1 s hs).1)
        (fun s hs => (splits_inv cat i₀ p₀ F₀ X₀ y hwf.2 hc.2 s hs).1)]
    refine merge_sound (fun X Y => X + Y) _ true false (fun _ hX hY e z hz => ?_)
      (fun h => by simp at h) (fun h => by simp at h) (sound hp₀ x hwf.1 hc.1)
      (sound hp₀ y hwf.2 hc.2)
    simp only [sideAt]
    split_ifs with hF
    · have hF' : F₀ ⊆ (x.reach cat).intact ∧ F₀ ⊆ (y.reach cat).intact := by
        simp only [Reach.union_intact] at hF
        exact ⟨fun n hn => (Finset.mem_inter.mp (Finset.mem_inter.mp (hF hn)).1).1,
          fun n hn => (Finset.mem_inter.mp (Finset.mem_inter.mp (hF hn)).1).2⟩
      rcases Multiset.mem_add.mp hz with hz | hz
      · simpa [sideAt, hF'.1] using hX e z hz
      · simpa [sideAt, hF'.2] using hY e z hz
    · rfl
  | assume x, hwf, hc | check x, hwf, hc =>
    unary_sound id (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach])
      fun _ e y hy => ⟨y, hy, fun _ _ => rfl⟩) (sound hp₀ x hwf hc)
  | closed c x, hwf, hc => by
    have hv : ((closed c x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := rfl
    rw [hv]
    exact unary_sound (fun M => M.filter fun r => c r)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach])
        fun _ e y hy => ⟨y, (Multiset.mem_filter.mp hy).1, fun _ _ => rfl⟩)
      (sound hp₀ x hwf hc)
  | last Φ x, hwf, hc => by
    have hv : ((last Φ x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := rfl
    rw [hv]
    exact unary_sound (bags (x.shape cat).key Φ)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach]) fun hF e y hy => by
        obtain ⟨z, hz, hyz⟩ := mem_bags hy
        refine ⟨z, hz, fun n hn => hyz n ?_⟩
        have := hF hn
        simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape] at this
        simpa using (Finset.mem_inter.mp this).2)
      (sound hp₀ x hwf hc)
  | pivot n C Φ x, hwf, hc => by
    have hv : ((pivot n C Φ x).reach cat).view i₀ b₀ (X₀.reach cat).roots =
        (x.reach cat).view i₀ b₀ (X₀.reach cat).roots := rfl
    rw [hv]
    exact unary_sound (bags ((x.shape cat).key.erase n) Φ)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach]) fun hF e y hy => by
        obtain ⟨z, hz, hyz⟩ := mem_bags hy
        refine ⟨z, hz, fun n hn => hyz n ?_⟩
        have := hF hn
        simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape] at this
        simpa using (Finset.mem_inter.mp this).2)
      (sound hp₀ x hwf hc)
  | window _ φ x, hwf, hc | unpivot _ _ φ x, hwf, hc => by
    refine unary_sound (rowwise (x.shape cat).key φ)
      (sideAt_transport b₀ p₀ F₀ hp₀ (by simp [reach]) fun hF e y hy => ?_)
      (sound hp₀ x hwf.1 hc)
    obtain ⟨z, hz, hyz⟩ := mem_rowwise hy
    refine ⟨z, hz, fun n hn => hyz n ?_⟩
    have := hF hn
    simp only [reach, Reach.unary_intact, Reach.UOp.keepAttrs, shape, Bool.false_eq_true,
      ite_false, Finset.mem_inter, Finset.mem_insert] at this
    rcases this.2 with rfl | h
    · exact absurd (intact_subset cat x this.1) hwf.2
    · exact h
  | dense w fill pop x, hwf, hc => by
    obtain ⟨hwp, hwx, hkey, hw⟩ := hwf
    rw [show (dense w fill pop x).reach cat = Reach.dense (x.reach cat) (pop.reach cat)
        ((x.shape cat).key.erase w) ((dense w fill pop x).shape cat) from rfl, Reach.view_dense,
      Reach.view_merge _ _ (fun s hs => (splits_inv cat i₀ p₀ F₀ X₀ x hwx hc.2 s hs).1)
        (fun s hs => (splits_inv cat i₀ p₀ F₀ X₀ pop hwp hc.1 s hs).1)]
    refine merge_sound (fun X P => densify (x.shape cat).key (pop.shape cat).key fill P X) _
      true false (fun _ hX hP e z hz => ?_) (fun h => by simp at h) (fun h => by simp at h)
      (sound hp₀ x hwx hc.2) (sound hp₀ pop hwp hc.1)
    simp only [sideAt]
    split_ifs with hF
    · simp only [Reach.dense_intact, shape] at hF
      have hFx : F₀ ⊆ (x.reach cat).intact := fun n hn =>
        (Finset.mem_filter.mp (Finset.mem_inter.mp (hF hn)).1).1
      have hFp : F₀ ⊆ (pop.shape cat).key := by
        rw [hkey]
        intro n hn
        exact Finset.mem_erase.mpr ⟨fun h => hw (h ▸ hFx hn), (Finset.mem_inter.mp (hF hn)).2⟩
      have hFpi : F₀ ⊆ (pop.reach cat).intact := fun n hn =>
        (Finset.mem_filter.mp (Finset.mem_inter.mp (hF hn)).1).2 (by rw [← hkey]; exact hFp hn)
      rcases mem_densify hz with hz | ⟨r, hr, hzr⟩
      · simpa [sideAt, hFx] using hX e z hz
      · have := hP e r hr
        simp only [sideAt, hFpi, ite_true] at this
        rw [show (p₀ z == b₀) = (p₀ r == b₀) from (hp₀.beq b₀) z r fun n hn => hzr n (hFp hn)]
        exact this
    · rfl

/-- **Soundness of reach, with no field-level hypothesis.**  For a well-typed pipeline
`P`, if the checker records the split `i₀` (of `X₀` by `p₀`, read through `F₀`) as
touching only its side `b₀`, then `P`'s table is the same in every two worlds that
agree on that side.  If it records the split as supported on `b₀` while `F₀` is still
intact, every row of `P` lies on the side, whatever sides `P` touches: a table may
read the other side for values and keep its rows on this one.  A pipeline whose
reach does not record the split and shares no root with its input is the same in
every such world too. -/
theorem reach_sound {P : Pipe N V S I} (hwf : P.WF cat) (hc : SplitsAt i₀ p₀ F₀ X₀ P) :
    (∀ s, (P.reach cat).splits i₀ = some s → s.touched = Touched.of b₀ →
      Confined (Agree cat b₀ p₀ X₀) (P.den cat)) ∧
    (∀ s, (P.reach cat).splits i₀ = some s → s.supported = some b₀ →
      F₀ ⊆ (P.reach cat).intact → ∀ e, ∀ r ∈ P.den cat e, p₀ r = b₀) ∧
    ((P.reach cat).splits i₀ = none → _root_.Disjoint (P.reach cat).roots (X₀.reach cat).roots →
      Confined (Agree cat b₀ p₀ X₀) (P.den cat)) := by
  refine ⟨fun s hs ht => ?_, fun s hs hsup hF e r hr => ?_,
    fun _ hd e e' hag => den_congr cat P fun s hs =>
      hag.2 s fun h => Finset.disjoint_left.mp hd hs ((inv cat X₀).row h)⟩
  · have hp₀ := (splits_inv cat i₀ p₀ F₀ X₀ P hwf hc s hs).2.2
    have hmine : ((P.reach cat).view i₀ b₀ (X₀.reach cat).roots).touched = some .mine := by
      simp only [Reach.view, hs, Option.map_some, ht]
      cases b₀ <;> rfl
    exact (sound cat i₀ b₀ p₀ F₀ X₀ hp₀ P hwf hc).1 hmine
  · have hp₀ := (splits_inv cat i₀ p₀ F₀ X₀ P hwf hc s hs).2.2
    have := (sound cat i₀ b₀ p₀ F₀ X₀ hp₀ P hwf hc).2.1 (by simp [Reach.view, hs, hsup]) e r hr
    simpa [sideAt, hF] using this

/-- **Two parts of a partition are separated** (ADR 0050, a view in part `p`
beside one in part `q`, each with its rows on its side).  Let `P` be the `p` table and
`Q` the `q` table, over the same split `i₀` of `X₀` by `p₀` reading `F₀`, with `p` the
side `b` and `q` the side `!b`, and a flow that does not let `q` into `p`.  If `P`
touches only `b` (`confined P.p`), `P` is supported on `b` (`supported P.p`), `Q` on
`!b` (`supported P.q`), and `F₀` stays intact in both, then:

1. every row of `Q` lies on `!b`, and `P` is the same in any two worlds that agree on
   the side `b` of the split's row roots (and on every other store): changing the rows
   on `!b`, the only rows the `q` table can hold, leaves `P` unchanged;
2. no row of `P` and row of `Q`, in any worlds, agree on all of `F₀`: the two tables
   share no key at the fields the predicate reads. -/
theorem partition_separated {P Q : Pipe N V S I} {b : Bool}
    (hwfP : P.WF cat) (hcP : SplitsAt i₀ p₀ F₀ X₀ P)
    (hwfQ : Q.WF cat) (hcQ : SplitsAt i₀ p₀ F₀ X₀ Q)
    {s t : SplitR N S} (hs : (P.reach cat).splits i₀ = some s)
    (ht : (Q.reach cat).splits i₀ = some t)
    (hconf : s.touched = Touched.of b) (hsupP : s.supported = some b)
    (hsupQ : t.supported = some (!b))
    (hFP : F₀ ⊆ (P.reach cat).intact) (hFQ : F₀ ⊆ (Q.reach cat).intact) :
    ((∀ e, ∀ r ∈ Q.den cat e, p₀ r = !b) ∧
      ∀ e e', Agree cat b p₀ X₀ e e' → P.den cat e = P.den cat e') ∧
    ∀ e e', ∀ r ∈ P.den cat e, ∀ r' ∈ Q.den cat e', ¬ ∀ n ∈ F₀, r n = r' n := by
  have hp₀ := (splits_inv cat i₀ p₀ F₀ X₀ P hwfP hcP s hs).2.2
  have hQ := (reach_sound cat i₀ (!b) p₀ F₀ X₀ hwfQ hcQ).2.1 t ht hsupQ hFQ
  have hP := (reach_sound cat i₀ b p₀ F₀ X₀ hwfP hcP).2.1 s hs hsupP hFP
  refine ⟨⟨hQ, (reach_sound cat i₀ b p₀ F₀ X₀ hwfP hcP).1 s hs hconf⟩,
    fun e e' r hr r' hr' hagr => ?_⟩
  have h1 := hP e r hr
  have h2 := hQ e' r' hr'
  have := hp₀ r r' hagr
  cases b <;> simp_all

/-- **The rows of a table supported on a side come from that side** (ADR 0050, the
part a view is in).  If the checker records the split `i₀` of `X₀` as supported on
`b₀`, whether or not the fields the predicate reads are still intact, then `P` has no
row in a world where the side `b₀` of `X₀` has none: every row of `P` is made from
rows of that side.  A union with the other side, or with the split's input, has rows
there and is not supported.  This is the reading of the support record that places a
view in a part; with the fields intact, `reach_sound` says more, that every row lies
on the side. -/
theorem rows_of_side : ∀ P : Pipe N V S I, SplitsAt i₀ p₀ F₀ X₀ P →
    ∀ s, (P.reach cat).splits i₀ = some s → s.supported = some b₀ →
    ∀ e, (X₀.den cat e).filter (fun r => p₀ r = b₀) = 0 → P.den cat e = 0
  | store _, _, t, ht, _, _, _ => by simp [reach, Reach.root] at ht
  | side i b p F x, hc, t, ht, hs, e, he => by
    by_cases hi : i = i₀
    · subst hi
      obtain ⟨rfl, rfl, rfl⟩ := hc.1 rfl
      simp only [reach, Reach.split, Function.update_self, Option.some.injEq] at ht
      subst ht
      simp only at hs
      split_ifs at hs
      obtain rfl := Option.some.inj hs
      simpa [den] using he
    · have ht' : (x.reach cat).splits i₀ = some t := by
        simpa [reach, Reach.split, Function.update_of_ne (Ne.symm hi)] using ht
      simp [den, rows_of_side x hc.2 t ht' hs e he]
  | demote _ x, hc, t, ht, hs, e, he | assume x, hc, t, ht, hs, e, he
  | check x, hc, t, ht, hs, e, he => by
    simpa [den] using rows_of_side x hc t (by simpa [reach] using ht) hs e he
  | promote _ x, hc, t, ht, hs, e, he | closed _ x, hc, t, ht, hs, e, he => by
    simp [den, rows_of_side x hc t (by simpa [reach] using ht) hs e he]
  | mapBags _ _ x, hc, t, ht, hs, e, he | last _ x, hc, t, ht, hs, e, he
  | pivot _ _ _ x, hc, t, ht, hs, e, he => by
    simp [den, bags, rows_of_side x hc t (by simpa [reach] using ht) hs e he]
  | flatMap _ _ x, hc, t, ht, hs, e, he | window _ _ x, hc, t, ht, hs, e, he
  | unpivot _ _ _ x, hc, t, ht, hs, e, he => by
    simp [den, rowwise, rows_of_side x hc t (by simpa [reach] using ht) hs e he]
  | lookup _ _ _ _ r x, hc, t, ht, hs, e, he => by
    obtain ⟨⟨sa, hsa, hsup⟩, -⟩ := Reach.merge_supported (by simpa [reach] using ht) hs
    simp [den, join, rows_of_side x hc.2 sa hsa hsup e he]
  | union x y, hc, t, ht, hs, e, he => by
    obtain ⟨⟨sa, hsa, hsup⟩, hb⟩ := Reach.merge_supported (by simpa [reach] using ht) hs
    obtain ⟨sb, hsb, hsup'⟩ := hb rfl
    simp [den, rows_of_side x hc.1 sa hsa hsup e he, rows_of_side y hc.2 sb hsb hsup' e he]
  | dense _ _ pop x, hc, t, ht, hs, e, he => by
    obtain ⟨⟨sa, hsa, hsup⟩, hb⟩ := Reach.merge_supported (by simpa [reach] using ht) hs
    obtain ⟨sb, hsb, hsup'⟩ := hb rfl
    simp [den, densify, rows_of_side x hc.2 sa hsa hsup e he,
      rows_of_side pop hc.1 sb hsb hsup' e he]

end Pipe

/-! ### Why the amended rules -/

/-- Fields `c`, `id`, `friend` as `0`, `1`, `2`; stores `cohorts` (`true`), keyed by `c`,
and `pals` (`false`), keyed by `(c, id)`, who name a friend cohort. -/
def palCat : Catalog (Fin 3) Bool :=
  ⟨fun s => if s then {0} else {0, 1}, fun s => if s then ∅ else {2}⟩

/-- A pipeline over `palCat`, with one split. -/
abbrev PalPipe := Pipe (Fin 3) Bool Bool Unit

/-- The predicate `c == north`, with `north` as `true`. -/
def isNorth : Rec (Fin 3) Bool → Bool := fun r => r 0 == some true

/-- The pals joined with their friend cohort. -/
def palsFriends : PalPipe := .lookup true {0} (fun r _ => r 2) ∅ (.store true) (.store false)

/-- A per-cohort statistic of the pals' friend cohorts. -/
def friendStat : PalPipe := .demote 1 palsFriends

/-- The north cohorts with the statistic looked up. -/
def northStat : PalPipe :=
  .lookup false {0} id {0} friendStat (.side () true isNorth {0} (.store true))

/-- Two worlds that differ only in the south cohort. -/
def palWorld (south : Bool) : Env (Fin 3) Bool Bool := fun s =>
  if s then (if south then {![some true, none, none], ![some false, none, none]}
    else {![some true, none, none]})
  else {![some true, some true, some false]}

theorem palWorld_agree :
    Pipe.Agree palCat true isNorth (.store true : PalPipe) (palWorld true) (palWorld false) := by
  refine ⟨fun s hs => ?_, fun s hs => ?_⟩
  · simp [Pipe.reach, Reach.root] at hs
    subst hs
    simp [palWorld, isNorth, Multiset.filter_cons, Multiset.filter_singleton]
  · simp [Pipe.reach, Reach.root] at hs
    subst hs
    rfl

/-- **A statistic read through a reference is not gathered.**  `palsFriends` has no
group, which is all the first gather rule asked of a `demote`, yet it reads `cohorts`
for values only; the north cohort's lookup reads `friendStat`, and so the south
cohort's row.  The amended rule asks every root to be a row root. -/
theorem friendStat_leaks :
    (palsFriends.reach palCat).groups = ∅ ∧
    ¬ (palsFriends.reach palCat).roots ⊆ (palsFriends.reach palCat).rowRoots ∧
    ¬ Confined (Pipe.Agree palCat true isNorth (.store true : PalPipe)) (northStat.den palCat) := by
  refine ⟨?_, ?_, fun h => ?_⟩
  · simp [palsFriends, Pipe.reach, Reach.lookup_groups, Reach.shares, Reach.root]
  · simp [palsFriends, Pipe.reach, Reach.root, Finset.ext_iff]
  · have := congrArg (Multiset.map (· 2)) (h _ _ palWorld_agree)
    simp [northStat, friendStat, palsFriends, Pipe.den, palWorld, join, matching, isNorth,
      Pipe.shape, palCat, glue, Multiset.filter_cons, Multiset.filter_singleton] at this

/-- The cohorts as pals of themselves, keyed by `(c, id)`. -/
def cohortPals : PalPipe :=
  .promote 1 (.flatMap {1, 2} (fun _ => {![none, some true, some true]}) (.store true))

/-- The pals with their friend cohort, beside the cohorts as pals. -/
def mixed : PalPipe := .union palsFriends cohortPals

/-- **A union with a root read for values.**  `palsFriends` reads `cohorts` for values,
and `cohortPals` puts `cohorts`'s rows beside it, so a split by cohort cuts a store the
north pals read across: the north side depends on the south cohort.  The amended union
rule adds an opaque group when one side reads for values a row root of the other. -/
theorem mixed_leaks :
    (palsFriends.reach palCat).readsRowsOf (cohortPals.reach palCat) = true ∧
    ¬ Confined (Pipe.Agree palCat true isNorth mixed)
      ((Pipe.side () true isNorth {0} mixed).den palCat) := by
  refine ⟨?_, fun h => ?_⟩
  · simp [palsFriends, cohortPals, Pipe.reach, Reach.root, Reach.readsRowsOf]
  · have hag : Pipe.Agree palCat true isNorth mixed (palWorld true) (palWorld false) := by
      refine ⟨fun s _ => ?_, fun s hs => ?_⟩
      · cases s <;> simp [palWorld, isNorth, Multiset.filter_cons, Multiset.filter_singleton]
      · exfalso; apply hs
        cases s <;> simp [mixed, palsFriends, cohortPals, Pipe.reach, Reach.root]
    have := congrArg Multiset.card (h _ _ hag)
    simp [mixed, cohortPals, palsFriends, Pipe.den, palWorld, join, matching, isNorth, rowwise,
      Pipe.shape, palCat, glue, Multiset.filter_cons, Multiset.filter_singleton] at this

/-- Fields `machine`, `w`, `site` as `0`, `1`, `2`; stores `readings` (`true`), keyed by
`machine`, and `fleet` (`false`), keyed by `(machine, site)`. -/
def fleetCat : Catalog (Fin 3) Bool :=
  ⟨fun s => if s then {0} else {0, 2}, fun _ => ∅⟩

/-- A pipeline over `fleetCat`, with one split. -/
abbrev FleetPipe := Pipe (Fin 3) Bool Bool Unit

/-- A population keyed by a `machine` computed from the site. -/
def renamed : FleetPipe :=
  .demote 2 (.promote 0 (.flatMap {0} (fun r => {![r 2, none, none]}) (.demote 0 (.store false))))

/-- One window per reading. -/
def windowed : FleetPipe := .window 1 (fun _ => {![none, some true, none]}) (.store true)

/-- The grid completed over the renamed population. -/
def grid : FleetPipe := .dense 1 (fun _ => {![none, some true, none]}) renamed windowed

/-- The predicate `machine == true`. -/
def isM : Rec (Fin 3) Bool → Bool := fun r => r 0 == some true

/-- No readings, and a fleet with one machine `false` at site `true`, or none. -/
def fleetWorld (b : Bool) : Env (Fin 3) Bool Bool := fun s =>
  if s then 0 else if b then {![some false, none, some true]} else 0

/-- **A filled row's key is the population's.**  `machine` is intact in the windowed
readings, which is all the first `dense` rule asked, but the population computed it
from the site: machine `false`'s fleet row fills a slot of machine `true`.  The
amended rule keeps a residual field intact only if the population's is. -/
theorem renamed_leaks :
    0 ∈ (windowed.reach fleetCat).intact ∧ 0 ∉ (renamed.reach fleetCat).intact ∧
    ¬ Confined (Pipe.Agree fleetCat true isM grid)
      ((Pipe.side () true isM {0} grid).den fleetCat) := by
  refine ⟨?_, ?_, fun h => ?_⟩
  · simp [windowed, Pipe.reach, Reach.root, Reach.UOp.keepAttrs, Pipe.shape, fleetCat]
  · simp [renamed, Pipe.reach, Reach.root, Reach.UOp.keepAttrs, Pipe.shape, fleetCat]
  · have hag : Pipe.Agree fleetCat true isM grid (fleetWorld true) (fleetWorld false) := by
      refine ⟨fun s _ => ?_, fun s hs => ?_⟩
      · cases s <;> simp [fleetWorld, isM]
      · exfalso; apply hs
        cases s <;> simp [grid, renamed, windowed, Pipe.reach, Reach.root]
    have := congrArg Multiset.card (h _ _ hag)
    simp [grid, renamed, windowed, Pipe.den, fleetWorld, densify, isM, rowwise, Pipe.shape,
      fleetCat, glue] at this

end

end Mensura.Fields
