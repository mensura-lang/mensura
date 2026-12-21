# Decision index

One short line per ADR, its main point only.  The ADR is authoritative;
this is a map.  The status
column also names what amended or superseded a decision, so a reader
knows which ADR to open instead.  ADR 0025 is the translation reference
for names used before it (`index` to `key`, `map` to `flat_map`,
`group_map` to `map_bags`, `extend_key`/`shrink_key` to
`promote`/`demote`).  The type ADRs before 0054's amendment call
`string` is `text` today.  Adding an ADR adds a row; amending one updates
both rows.

| ADR | Decision | Status |
|---|---|---|
| 0001 | A `unit` is an identity criterion, nothing else | Accepted |
| 0002 | A `store` tabulates one unit; many stores per unit | Accepted; blocks per 0019 |
| 0003 | A `shape` is a structural contract claimed with `:` | Accepted; blocks per 0019 |
| 0004 | Table type `Table<Qs, C>`; qualifiers propagate facts | Accepted; boundary per 0013 |
| 0005 | Mensura verifies federated SPIFFE-style identities | Proposed; subset in 0045 |
| 0006 | Programs name surfaces, never wires | Proposed; HTTP in 0045, deploy config in 0046 |
| 0007 | One expression sublanguage at every site | Accepted |
| 0008 | The algebra is mechanized in Lean 4 under `formal/` | Accepted |
| 0009 | Pipelines are curried expressions over a small kernel | Accepted; names per 0025 |
| 0010 | Attributes total by default; `T?` admits absence | Accepted |
| 0011 | Comments on a lexer side channel | Proposed |
| 0012 | A `view` hosts a pipeline; its type is computed | Accepted |
| 0013 | `C` is structure, `Qs` is every propagated fact | Accepted |
| 0014 | `int`/`real` split; domain properties gate operations | Accepted; amended by 0074 |
| 0015 | `flat_map` returns a row multiset; key-first lambdas | Accepted; names per 0025; `()` and `filter` per 0082 |
| 0016 | `unpivot`/`pivot` surface syntax | Accepted; amended by 0020 |
| 0017 | `completeness_check` and `assume { complete }` | Accepted; consumer per 0023; `completeness_check` retired by 0063 |
| 0018 | `x \|> g` means `g x`; juxtaposition is application | Accepted |
| 0019 | `attr` blocks; `const`/`var` dropped | Accepted |
| 0020 | `unpivot`/`pivot` as a true inverse pair | Accepted |
| 0021 | CI-gated, blueprint-driven Lean proofs | Accepted |
| 0022 | Stores declare `singletons` or `bag` (`attr*`) | Accepted |
| 0023 | The reducing `map_bags` consumes completeness | Accepted; amended by 0035 |
| 0024 | `promote`/`demote` inverse; key gradings | Accepted |
| 0025 | Nomenclature sweep; the translation reference | Accepted; `lookup_total` per 0065 |
| 0026 | Dimensions as `D[real]` over the seven SI bases | Accepted; alias casing per 0081 |
| 0027 | Top-level `let`, `import`, bundled modules | Accepted; exports and module imports per 0075 |
| 0028 | The bundled `si` standard library | Accepted; re-exports base units per 0075; uppercase symbols reopened by 0081 |
| 0029 | Aggregates as a fold and scan family; two proof stages | Accepted, design-only; revised by 0031 |
| 0030 | Lambdas as const values; explicit currying | Accepted; block bodies in views per 0072; module scope per 0075 |
| 0031 | `fold`/`scan` primitives; `bag` and `series` modules | Accepted; amended by 0052; tuple keys per 0078 |
| 0032 | Compound keys flatten to dotted columns | Accepted |
| 0033 | `registry`: append-only, complete by mechanism | Accepted; amended by 0035 |
| 0034 | Typed ingestion API and `mensura ingest` | Accepted; integer-spelled reals per 0057 |
| 0035 | A coarsening `demote` clears completeness | Accepted; amended by 0083 |
| 0036 | `instant`, civil versus absolute, torsor arithmetic | Accepted; amended by 0073 |
| 0037 | `window`, `lateness`, `closed` | Accepted; amended by 0041, 0044 |
| 0038 | `dense` completes the window grid | Accepted; amended by 0049 |
| 0039 | Operators lift over `T?`; `??` discharges late | Accepted; `!` joins `?` at decision boundaries and `is known` is removed per 0056; narrowing per 0059 |
| 0040 | Partial operator precedence | Accepted |
| 0041 | Per-grain watermark and the closure floor | Accepted |
| 0042 | Views read views, in dependency order | Accepted |
| 0043 | Record spread `...r` | Accepted |
| 0044 | `last p` names the point reduction | Accepted; sequence points per 0078 |
| 0045 | `mensura serve`: roles, write log, HTTP projection | Accepted; unrepresentable outputs dropped per 0060 |
| 0046 | `mensura deploy`: the deploy configuration and the compose bundle | Accepted |
| 0047 | `let (a, b) = ...` destructures a split pair; no `.0`/`.1` | Accepted |
| 0048 | Reach: confinement to a split side; self-derived lookups safe only on aligned splits | Accepted; `supported` refined by 0050; aligned lookup widened by 0066 |
| 0049 | The bridged demonstration: floor by data clock, `dense` through a reference | Accepted; the undecodable value per 0057 |
| 0050 | Named `partition`s with a flow between parts; a view is in a part | Accepted |
| 0051 | Lookup keys are always labelled records of the right table's full key (the bare `\|k, r\| key` form is withdrawn); unit references as keys; alignment unchanged | Accepted; record keys aligned per 0066; no key function into a keyless table per 0067 |
| 0052 | `#` counts the fiber only; `bag.count_known` counts present values | Accepted |
| 0053 | `cast[T] x`: one closed conversion table for numbers and time; retires `to_real` | Accepted; the exact cast is `int!` per 0056 |
| 0054 | Text and identifiers are NFC; unassigned code points are rejected; the type is `text` | Accepted; amended in place |
| 0055 | `enum E ordered { ... }` orders an enum by declaration order | Accepted |
| 0056 | Failure is a second marker: `T!`, `!!`, `is invalid`; never stored | Accepted; record `parse` per 0057; overflow per 0060; guards and dead discharges per 0077; reason required per 0079 |
| 0057 | `format` and `parse` mirror over one template language; one scalar grammar | Accepted, both steps implemented; dot-edge reals and `parse`'s first set per 0068; `%y` and partial `format` patterns per 0073 |
| 0058 | Batch load and export: `mensura run` as a pure function of CSV files | Accepted; dropped outputs per 0060; repeated keys per 0064; header layout per 0070; paths and normalized headers per `08-batch-io.md` |
| 0059 | A state test (`is missing`, `is invalid`) narrows the branch it guards | Accepted; a block binding narrows per 0072; sign facts, shared `or` facts, and `?? false` facts per 0077 |
| 0060 | Undefined is `!`; unrepresentable is caught by `try` or drops the output | Accepted; amends 0045, 0056, 0058; `real` sums per 0062 |
| 0061 | Scalar operations in bundled `math`, `calendar`, `unicode` under shared rules | Accepted; amended by 0073, 0075 |
| 0062 | `real` is accurate up to rounding; a `+` fold over `real` is correctly rounded | Accepted; completes 0060 decision 4 |
| 0063 | Retire `completeness_check`: a predicate over present keys witnesses nothing | Accepted |
| 0064 | A repeated key is a load error unless the binding sets `collapse` | Accepted; amends 0058 |
| 0065 | `lookup_total` requires a match: an unmatched row fails the view | Accepted; amends 0025 |
| 0066 | A lookup is aligned along the fields its key record copies (`.f = k.f`) | Accepted; amends 0048, 0051; diagnostic narrowed by 0067 |
| 0067 | A table may have an empty key (a view, or a store of `unit U {}`): at most one row, looked up with no key function | Accepted; amends 0051, 0066's diagnostic; extended by 0084 |
| 0068 | Reals may start or end with their dot; `parse[T!]` reads what each `format` spec writes, plus grouping `{:,}` | Accepted; amends 0057; amended by 0073 |
| 0069 | `fold_by`: an ordered fold by a data key, with any `T -> T -> T` combiner; `unicode.join` | Accepted; `first_by`/`last_by` bindings per 0080 |
| 0070 | Loader `skip_lines` and `has_header`; a header that is not unique bound only by a checked `position` | Accepted; extends 0058 |
| 0071 | `map_ranked`: each element mapped with the weight below and through its key; no tie demand | Accepted |
| 0072 | A `{ let ...; e }` block stands wherever `e` may, record tails included; records stay stage forms | Accepted |
| 0073 | `datetime`, a civil wall clock read into an `instant` only with a zone; `%y`; `calendar.days_between` and time-of-day parts | Accepted; amends 0036, 0057, 0061, 0068 |
| 0074 | An integer literal beside a `real` reads as `real`; `/` accepts `int` operands; a cast to the operand's own type is the identity | Accepted; amends 0014 |
| 0075 | A module body resolves names in its module; bindings are private unless marked `export` | Accepted; amends 0027, 0028, 0030, 0061 |
| 0076 | A batch load establishes no completeness; a whole file is a keyless `attr*` registry; no implicit row key | Accepted |
| 0077 | A comparison in an `if` gives its branch sign facts on a path; a closed expression has its value's facts; a dead `!!` or `??` is an error | Accepted; amends 0056, 0059; boolean folding and folded failures per 0079 |
| 0078 | A lexicographic order key states the tie order, checked tie-free when it ends in the row's identity | Accepted; extends 0031, 0044; field at an extreme per 0080 |
| 0079 | `invalid "msg"`: every failure has a reason; a call that folds to one is an error at the argument | Accepted; amends 0056, 0077 |
| 0080 | `bag.first_by` and `bag.last_by` name `fold_by` at either tack | Accepted; amends 0069 |
| 0081 | Casing is a style convention, not a compile error; tables and columns distinct regardless of case; type names do not shadow | Accepted; amends 0026 |
| 0082 | `()` is the empty record; `filter` drops rows, `flat_map` never does | Accepted; amends 0015 |
| 0083 | Completeness at a coarser key survives a refine, reduce, coarsen round trip | Accepted; amends 0035 |
| 0084 | `group_by` states the target key; the checker derives the `demote`, the `promote`, or both in that order | Accepted; extends 0067; amended in place |
