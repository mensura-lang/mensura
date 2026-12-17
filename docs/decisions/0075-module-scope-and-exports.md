# 0075: Module bodies resolve names in the module; `export` marks the API

## Status

Accepted and implemented, with a re-export item limited to the base
units for now (decision 3a).  Amends `0030-const-functions.md`: a
module closure's free names resolve where the module defines it, not
at the call site.
Amends `0027-modules-and-imports.md` Decision 2: a module exports only
the bindings it marks, and lifts the deferral of imports inside a
module.  Amends `0061-scalar-modules.md` decision 1: each primitive is
private to the module that wraps it.  Amends
`0028-standard-library-si.md`: `si` re-exports the seven base units.
Implementation touches `docs/language/12-modules-and-imports.md`,
`04-grammar.md`, the bundled module sources, `expr_check`, and
lowering.  No `formal/` backing is needed (see "Formal note").
Issues #159, #191, and #194.

## Context

ADR 0030 types a const function by substituting its arguments into its
body and typing the result in the caller's context, and lowering
inlines the body the same way.  A closure defined in a bundled module
therefore resolves its free names at the call site, in the importing
program's scope, where only the qualified `stats.mean` exists.  Three
costs follow:

- **A module cannot name its own siblings.**  `stats` redefines `n`
  and `mean` as block locals in nearly every binding, and `math` writes
  `__abs` inside `close_abs` instead of `abs`.
- **Every primitive sits in every program's initial environment.**
  `__sqrt`, `__month`, and the rest are there only so that a module
  body can find them at the call.  The `__` reservation keeps programs
  from spelling them, but they remain shared.
- **Errors surface inside the body.**  `calendar.weekday` applied to a
  `datetime` reports that `calendar.month` and `calendar.year` take a
  `date`, functions the user never called (#194).

Fixing the first raises a second question.  Every top-level `let` in a
module is exported today, and helpers stay private only as block
locals.  Once a module can share a top-level helper, that helper would
become public API by accident.  Lookup inside a module and export
control are two halves of one question, so this ADR settles both.

## Decision

### 1.  A module body resolves its names in the module

A binding defined in a module is typed and lowered against the
module's own environment: its sibling bindings, its imports
(decision 5), its primitives (decision 4), and the intrinsics.  The
caller's names are never in scope in it.  This is lexical scoping,
which a const closure already has for the block locals it captures
(ADR 0030 decision 1); it now holds for top-level names too.

The rule is the same at every scope, so a program's own top-level
functions are unaffected: they are defined where they are called.

Sibling references stay **non-recursive**: a module's bindings form a
DAG under reference, as a program's do (ADR 0027 decision 1, ADR 0030
decision 6).  Lexical scoping changes where a name is found, not which
references are allowed.

### 2.  Inlining keeps the module's scope

Lowering still beta-reduces every call (ADR 0030 decision 5), and the
inlined body still reaches the runtime as plain expressions.  A name in
an inlined body denotes what it denotes in the module: a sibling or a
private helper inlines in turn, and a program binding or parameter of
the same name can never capture it.  The capture-avoiding renaming
lowering already performs is what delivers this, with the module's
names as its scope.

Visibility is about names, not code: an exported function's inlined
body may use private helpers, and they reach the runtime inlined
inside it.

### 3.  Private by default; `export` marks each exported binding

```mensura
let n { |xs| cast[real] (fold `+` (|_| 1) xs) }
export let mean { |xs| fold `+` (|v| v) xs / n xs }
```

A top-level `let` in a module is private unless prefixed with
`export`.  An importer sees only the exported names.

- **Private by default** means adding a helper never grows the API.
  The oracle tests already pin each module's exported set.
- **The marker sits on the binding**, not in a list at the top of the
  file, so a name's visibility shows where it is defined and nothing
  can drift out of step.  `export` is a contextual word in item
  position, which fits the keyword-free lexer.
- **No naming convention** (a leading `_`): a convention is
  unenforced, and `__` already has a meaning.

`stats.n` names a binding that exists but is not exported, and says so:
"`n` is not exported by `stats`", not "unknown name".  A suggestion for
a misspelled member draws on the exported names only.

Private names do not enter the importer's environment, so they cannot
collide with its names (ADR 0027 decision 3 applies to exports only).

Until a program file can be imported, `export` outside a bundled
module's source is rejected as not yet supported, so the language
accepts no marker without a meaning.  The message says why and what to
do: `export` marks what a module offers to importers, a program file
cannot be imported yet so it has nothing to export, and removing the
word fixes it.

### 3a.  A re-export item names a binding the module does not define

```
export_decl = "export" ( let_decl | ident ) ;
```

`export second` re-exports an unqualified name that is in the module's
scope but not defined by it; today that means the built-in names.  One
name per item and no terminator, mirroring `import_decl = "import"
ident`.  The grammar stays LL(1): after `export`, the word `let`
selects the binding form and any other identifier the re-export, so a
binding literally named `let` cannot be re-exported.

- **No new binding.**  A re-export does not define the name again, so
  it cannot collide with the built-in (ADR 0030 makes collisions
  errors) and cannot refer to itself.  The built-in base units stay
  where ADR 0026 put them.
- **Explicit, not implicit.**  "Imports are never re-exported"
  (decision 5) is about a module's imports leaking to its importer
  without a word; a re-export item is a deliberate line in the module.
- **Imported members are deferred.**  `export math.sqrt` is not
  accepted yet.

### 3b.  `si` re-exports the seven base units

`si` carries `export second`, `export meter`, `export kilogram`,
`export ampere`, `export kelvin`, `export mole`, and `export candela`,
so `si.second` works beside the bare `second`.  A writer who reaches
for `si.` because scaled units live there (`si.kilometer`) no longer
trips on the base units (#191).  This amends the contents of `si`
fixed by ADR 0028.

### 4.  Each primitive is private to the module that wraps it

`__sqrt` is `math`'s, `__month` is `calendar`'s, and so on.  The
primitives leave every program's initial environment: they are in the
environment of their own module's source and nowhere else.  A module
that needs another's primitive imports that module and calls its
export (`math.sqrt`).  The `__` reservation remains, for primitives and
for names the compiler generates.

### 5.  A module may import other modules

An `import` inside a module is resolved in the module's environment
and follows the program rules: qualified, collision-free, acyclic
(ADR 0027 decision 3).  Imports are never re-exported implicitly: a
module that imports `math` does not expose `math` to its importer
(an explicit re-export item is decision 3a).  This is what lets
`stats` write `math.sqrt` instead of `__sqrt`, and it is the rule a
third-party module needs in any case.

### 6.  A call is checked against what the function requires, at the call

With decisions 1 and 4, a module function's body is a closed term over
its module: a call contributes nothing but its arguments.  So when
typing a call to a module function fails inside the body, the cause is
an argument, and the diagnostic reports at that argument, phrased as
the function's own requirement on that parameter: "`calendar.weekday`
takes `date`, found `datetime`".  The body's internal names (siblings,
private helpers, primitives) never appear in a call diagnostic.

The requirement is what the body demands of the parameter, read in the
module's scope.  For a wrapped primitive (`export let month
{ __month }`) that is the primitive's own slot rule, reported under the
exported name.  Checking stays per call site by substitution (ADR 0030
decision 4): this decides where an error is reported and in whose
terms, not a new inference.  An arrow in the type grammar, when it
lands (ADR 0030 open questions), would let a function declare the
requirement instead of deriving it, without moving the diagnostic.

A body error that no argument causes is the module's own bug.
Bundled modules are checked in this repository's CI, so it remains an
internal error reported at the import (`12-modules-and-imports.md`,
"Diagnostics and spans").

### 7.  Types follow the same rule when modules export them

Modules export no type aliases yet (ADR 0027, deferred).  When they do,
an alias is private unless marked `export`, and an exported binding's
type or exported alias's expansion may name only exported or imported
types: no exported signature may mention a private type.

### 8.  One rule for bundled and third-party modules

Only bundled modules exist today; user-written modules arrive with the
distribution layer (ADR 0027 decision 7).  Decisions 1 to 7 are the
rule third-party modules will get, so their arrival does not reopen
it.  The one exception is decision 4: primitives exist only in bundled
sources, and a third-party module reaches them through the bundled
modules' exports like any program.

Decision 6 also removes most of the provenance problem ADR 0030
recorded for third-party modules: a call diagnostic reports in the
caller's file, at the argument.  Only errors internal to a module still
need file identities on spans.

## Formal note

No theorem is needed, and the ADR 0021 gate is not triggered.  The
table algebra, the qualifier calculus, and every propagation rule are
untouched.  Lexical scoping under capture-avoiding substitution is the
classic result ADR 0030 already relies on and does not mechanize;
decision 1 changes which environment substitution closes over, not the
substitution.

## Consequences

- `stats` drops its duplicated helpers and calls its own `mean` and
  `n`; `math` writes `abs` in `close_abs`.
- The initial environment a program sees shrinks by every primitive.
- Every bundled module marks its API with `export`, one word per
  exported binding.
- `si.second` and the other base units resolve through `si`.
- Call errors on module functions name the function the user called.

## Alternatives considered

1. **Keep call-site resolution, widen the ambient.**  Put every
   module's siblings in the caller's environment under hidden names.
   Rejected: it grows the shared environment instead of shrinking it,
   and a caller binding could still capture a sibling.
2. **An export list at the top of the module.**  Rejected: it states
   visibility away from the definition and can drift from it.
3. **A naming convention for privacy (`_n`).**  Rejected: unenforced,
   and `__` is taken.
4. **Primitives shared by all bundled sources** rather than private to
   one module.  Rejected: it keeps a second ambient environment alive
   and gives third-party modules a rule bundled ones do not follow.
5. **Report call errors inside the body with a "while applying" note**
   (the current behaviour).  Rejected: it names functions the user
   never called, and the body is source the user cannot see.

## Open questions

- `exposing` lists (selective unqualified import) are the importer's
  side of visibility and stay deferred (ADR 0027 open questions).

## Forward references

- `docs/decisions/0027-modules-and-imports.md` (modules, collisions,
  bundled resolution) and `docs/decisions/0030-const-functions.md`
  (call-site typing and inlining).
- `docs/decisions/0061-scalar-modules.md` (the primitives).
- `docs/decisions/0026-dimensional-physical-units.md` (the base units)
  and `docs/decisions/0028-standard-library-si.md` (the contents of
  `si`).
- `docs/language/12-modules-and-imports.md` (the implemented surface
  this changes).
