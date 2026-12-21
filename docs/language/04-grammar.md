# Grammar

This document specifies the surface grammar of Mensura.  Most of it is the
grammar the parser accepts *today*, and it grows one feature at a time: the
implemented subset covers `unit` declarations, the basic form of `store`
declarations, `registry` declarations (`13-registries.md`, ADR 0033,
whose body is a store's verbatim), `shape` declarations (with an
optional unit clause and
`Unit`/`text` parameters, the latter interpolated into attribute names)
claimed through the `:` conformance clause on stores, `enum` declarations,
`view` declarations, top-level `let` bindings and `import` items
(`12-modules-and-imports.md`, ADR 0027), and dimensioned types in type
position (`11-physical-units.md`, ADR 0026).

The final section, the expression sublanguage, is the grammar for the one
expression language of `06-expressions.md` (and
`docs/decisions/0007-single-expression-sublanguage.md`), kept here so the
declaration grammar and the expression grammar live in one place.  The parser
implements it (`parse_expr` in `crates/mensura-syntax/src/parser.rs`), and
`view` declarations host it (`10-views.md`); the remaining hosting sites
(`when:`, `where:`, `@auto`) land with their own features.

The store and shape attribute surface shown here (the `attr` block, with no
mutability markers) is the design decided in
`docs/decisions/0019-attr-blocks-and-dropped-const-var.md`.  It supersedes
the earlier `const`/`var` attribute blocks.

The grammar is **LL(1)**: a hand-written recursive-descent parser decides
every alternative from one token of lookahead, with no backtracking, as
required by `ROADMAP.md`.  Constructs that cannot be expressed in LL(1) are
reworked at the syntax level rather than handled by parser tricks.

## Surface form

The parser implements the surface form specified in
`docs/language/02-stores.md` and `docs/language/03-shapes.md`: a store names
its unit with a `unit { U }` clause and resolves foreign keys in a separate
`domain { ... }` block; a store may claim conformance to one or more shapes
with a `:` clause after its name.  Per `CLAUDE.md`, the design docs are
authoritative; alternative spellings (such as an inline field-level domain
annotation) are deferred sugar and are not accepted yet.

Shapes may take a parameter list and may omit the unit clause, per
`03-shapes.md`.  Parameters are of kind `Unit` or `text`; a `text`
parameter may be interpolated into attribute names with backticks.  Numeric
and predicate parameters, and the parameter list on function signatures, are
deferred to a follow-up.

## Lexical basis

Tokens come from the lexer (`crates/mensura-syntax/src/lexer.rs`).  The lexer
emits every word as an `Ident`; it knows no keywords.  **Keywords are
contextual**: the parser recognizes words such as `unit`, `store`, `shape`,
`attr`, `domain`, `enum`, and `view` by their text *in the position where
they are expected*, not by reserving them globally.

An **identifier** is a UAX#31 identifier, with a leading `_` allowed.
A name starting with `__` is **reserved for the toolchain** and is a
lex error in a program: the primitives a bundled module wraps
(`__sqrt`, in scope in `math`'s source only,
`docs/decisions/0061-scalar-modules.md`) and the names the
compiler generates use that prefix, so neither can collide with a
program's own names.  The same rule holds for a name a template builds.
The lexer converts it to NFC, so two spellings equal by canonical
equivalence are one name (`docs/decisions/0054-nfc-strings.md`).  Which
characters may appear follows the `unicode-xid` tables, whose Unicode
version can trail the pinned one of `docs/toolkit/05-ingestion.md`.

A backtick-delimited **template** (`` `{col}_z` ``) lexes to a single token
carrying its raw inner text; the parser splits it into literal and `{param}`
segments.  Template tokens appear only as shape attribute names.

A **string literal** (`"in-progress"`) is delimited by double quotes and
takes the escapes `\"`, `\\`, `\n`, `\t`, and `\r`.  The lexer converts its
value to NFC, the composed Unicode form
(`docs/decisions/0054-nfc-strings.md`): a literal typed with a decomposed
`é` (`e` plus a combining acute) is the same value as one typed with the
composed `é`.  This is normalization, not a diagnostic, since editors
produce either form invisibly.  A literal containing a code point
unassigned in the toolchain's pinned Unicode version (general category
`Cn`, including the noncharacters) is a lexical error spanned at that code
point; private-use code points are assigned and accepted.  The pinned
version is recorded in `docs/toolkit/05-ingestion.md`, whose decoder holds
ingested strings to the same rule.

A **number literal** follows the scalar grammar of
`docs/decisions/0057-format-and-parse.md`, as
`docs/decisions/0068-dot-edge-reals-and-scalar-parse.md` extends it,
without a sign.  With `I = 0|[1-9][0-9]*` and `E = [eE][+-]?[0-9]+`, it
is `I E?`, `I.[0-9]* E?`, or `.[0-9]+ E?`.  A dot or an exponent makes
it a `real` (`1.5`, `.5`, `5.`, `1e5`, `1.5e-3`); otherwise it is an
`int`.  A leading zero (`007`) and a value too large for its type are
lexical errors.  `-3` is negation applied to `3`.  An `e` not followed
by digits is not part of the number (`1em`).  Two rules keep the dot of
member access and the spread:

- a trailing dot followed by a name or another dot is not the number's,
  so `5.id` is member access on `5` and `5...r` a spread;
- a number with a leading dot must not touch a name, a number, a
  closing bracket, or a string before it: `r.5` is a lexical error,
  where `r .5` applies `r` to `0.5`.

`ident` below is a lexer `Ident` token (UAX#31 identifier); `string` is a
string literal and `template` a backtick template token.  Punctuation tokens
(`{`, `}`, `(`, `)`, `:`, `,`) are as the lexer produces them.

## Grammar

```ebnf
program       = { item } EOF ;

item          = unit_decl | store_decl | registry_decl | shape_decl
              | enum_decl | view_decl | partition_decl | let_decl
              | import_decl | export_decl ;

unit_decl     = "unit" ident "{" { field } "}" ;
field         = ident ":" type ;

enum_decl     = "enum" ident [ "ordered" ] "{" string { string } "}" ;

store_decl    = "store" ident [ conforms ] "{" unit_clause { store_block } "}" ;
conforms      = ":" shape_ref { "," shape_ref } ;
shape_ref     = ident [ args ] ;
args          = "[" arg { "," arg } "]" ;
arg           = ident | string ;
unit_clause   = "unit" "{" ident "}" ;
store_block   = attr_block | domain_block | lateness_block ;
attr_block    = "attr" [ "*" ] "{" { store_attr } "}" ;
store_attr    = ident ":" type ;
domain_block  = "domain" "{" { domain_entry } "}" ;
domain_entry  = ident ":" ident ;
lateness_block = "lateness" "{" lateness_entry "}" ;
lateness_entry = ident ":" expr ;

registry_decl = "registry" ident [ conforms ] "{" unit_clause { store_block } "}" ;

shape_decl    = "shape" ident [ params ] "{" [ unit_clause ] { shape_block } "}" ;
params        = "[" param { "," param } "]" ;
param         = ident ":" ident ;
shape_block   = shape_attr_block ;
shape_attr_block = "attr" [ "*" ] "{" { shape_attr } "}" ;
shape_attr    = attr_name ":" type ;
attr_name     = ident | template ;

view_decl     = "view" ident [ "in" part_ref ] [ conforms ] block ;
part_ref      = ident "." ident ;

partition_decl = "partition" ident "{" source_block parts_block flow_block "}" ;
source_block  = "source" "{" ident "}" ;
parts_block   = "parts" "{" part { part } "}" ;
part          = ident "{" ( lambda | "otherwise" ) "}" ;
flow_block    = "flow" "{" { flow_edge } "}" ;
flow_edge     = ident "->" ident ;

let_decl      = "let" ident ( value_let | alias_let ) ;
value_let     = [ ":" type ] block ;
alias_let     = "[" ident { "," ident } "]" "{" tl_expr "}" ;
import_decl   = "import" ident ;
export_decl   = "export" ( let_decl | ident ) ;

type          = tl_expr [ "?" ] [ "!" ] ;
tl_expr       = tl_term { ( "*" | "/" ) tl_term } ;
tl_term       = tl_factor [ "^" [ "-" ] int ] ;
tl_factor     = ident [ "[" ident "]" ]
              | "(" tl_expr ")" "[" ident "]" ;
```

## Why this is LL(1)

- **`item`**: the parser peeks one token.  `unit` selects `unit_decl`,
  `store` selects `store_decl`, `registry` selects `registry_decl`, `shape`
  selects `shape_decl`, `enum` selects `enum_decl`, `view` selects
  `view_decl`, `partition` selects `partition_decl`, `let` selects
  `let_decl`, `import` selects `import_decl`, and `export` selects
  `export_decl`; the ten FIRST sets are disjoint words.
- **`partition_decl`** (ADR 0050): its three blocks come in a fixed
  order, each opened by its own word (`source`, `parts`, `flow`).  Inside
  `parts`, after a name and `{`, the word `otherwise` or a `|` (a lambda)
  decides the part's body, and the part's `}` ends it.  The braces are
  what make it LL(1): a predicate's body is an expression, and
  juxtaposition is application, so an unbraced `k.id < 500 test` would
  read the next part's name as an argument.  After a part the next token
  is a name (another part) or `}`.  A flow edge is two names around
  `->`, so edges need no separator.  `partition`, `source`, `parts`,
  `flow`, and `otherwise` are contextual keywords at these positions
  only.
- **`registry_decl`**: its body is `store_decl`'s verbatim (a mandatory
  `unit_clause`, then `attr` and `domain` blocks in any order), so the
  `store_block` loop justification below applies unchanged and no new
  decision point arises inside the braces.  The two productions differ
  only in their introducer word, which `item` has already discriminated,
  and the `conforms` bullet covers the optional clause for both.
- **`let_decl`**: after the bound name the next token decides the kind: `[`
  opens the alias parameter list (a type-level dimension alias, ADR 0026
  Decision 8) and a braced body parsed with the type grammar follows; `:`
  (an ascription) or `{` continues the value form, whose body is the
  ordinary expression-grammar `block`.  One token decides.
- **Item bodies are brace-closed.**  Every item with a body ends at a `}`
  (`import` and a re-export have none), which is what makes item boundaries independent
  of the expression grammar.  A top-level item has no terminator, so an
  unbraced expression body would let the application spine swallow the
  next item's leading keyword (`let x = 2.0 * meter let y = ...` would
  read `meter let` as an application), and every future extension of the
  expression grammar would have to be re-audited against the item-level
  FOLLOW set.  The brace closes that hazard class structurally; a `let`
  body is the same statement block a `view` hosts, with the const
  evaluator (not the grammar) enforcing what a constant may compute
  (`12-modules-and-imports.md`).
- **`import_decl`**: `import` selects it and a single module name follows.
- **`export_decl`** (`12-modules-and-imports.md`): after `export`, the
  word `let` selects the exported binding and any other identifier the
  re-export item, which has no body.  One token decides; a binding
  literally named `let` cannot be re-exported, the price of the
  keyword-free lexer.  Only a bundled module's source gives the item a
  meaning; in a program file it parses and is then rejected.
- **`view_decl`**: after the view name the next token is the word `in`
  (a part follows, ADR 0050), `:` (a `conforms` clause is present), or
  `{` (both are absent and the `block` body opens); after a `part_ref`,
  `:` or `{`.  One token decides each.  `in` is a contextual keyword at
  this position only, so a view may still be named `in`.  The body is the expression-grammar `block`
  (below), whose own `}` terminates it, so no new declaration grammar is
  needed; a view hosts an ordinary pipeline expression.
- **`enum_decl`**: `enum` selects it; the name, `{`, and the string-literal
  variants follow unambiguously.  After the name the next token is either
  `{` or the word `ordered` (ADR 0055), so one token decides; `ordered` is
  a contextual keyword at that position only and an ordinary identifier
  everywhere else.  Variants are juxtaposed with no separator,
  like the entries of an `attr` block: after a variant the next token is
  either a string (another variant) or `}` (the enum closes), so one token
  decides.  An empty `{ }` is rejected (an enum needs at least one variant).
- **`conforms`**: after a store or registry name the next token is either
  `:` (the clause is present) or `{` (it is absent).  One token decides.
- **`shape_ref`**: after the shape name, `[` opens an argument list and any
  other token (`,` or `{`) ends the reference.  One token decides.
- **`arg`**: an `ident` (a unit name) and a `string` literal are distinct
  tokens, so the argument's form is fixed by the current token.
- **`attr_name`**: a shape attribute name is an `ident` or a `template`
  token, again distinct, so one token decides.
- **`params`**: after a shape name, `[` opens the parameter list and `{`
  skips it.  One token decides.
- **`shape_decl` body**: the optional `unit_clause` is taken when the body
  opens with the `unit` keyword, and skipped otherwise.  One token decides.
- **`store_block` loop**: at each turn the next token is either `}` (end the
  store or registry body) or one of the introducers `attr` / `domain` /
  `lateness`, distinct words.  One token decides.
- **`lateness_block` holds one entry** (ADR 0037 decision 4; the block is
  meaningful only on a `registry`, which the resolver checks).  The bound
  is an `expr`, and the expression grammar applies by juxtaposition, so a
  second `ident ":"` after a bound would parse as an application argument
  of the bound; no LL(1) lookahead can end the entry instead.  Several
  contracts are therefore several blocks, merged in source order exactly
  as repeated `attr` blocks are.
- **`attr_block` cardinality marker**: after the `attr` word the next token
  is either `*` (an `attr*` block, whose attributes are bag-valued,
  ADR 0022) or `{` (a plain block).  One token decides.  The `*` is the
  ordinary `Star` operator token, so the keyword-free lexer is untouched;
  the block is conventionally written glued, `attr* { ... }`.
- **`shape_block` loop**: as `store_block`, minus `domain`; a shape body has
  only `attr` blocks, and a `domain` word in a shape body is a parse error
  (shapes carry no foreign-key resolution).
- **`field` / attribute loops**: a loop continues on `ident` (or a `template`
  name in a shape) and ends on `}`.
- **`type`**: a type is a type-level expression (`tl_expr`).  The common
  case is still a single `ident`: a primitive (`text`, `int`, `real`,
  ...), a unit reference, or a named `enum`.  Which it is, is the
  resolver's decision, not the parser's.  A dimensioned type continues
  from the identifier with `[`, `*`, `/`, or `^`
  (`temperature[real]`, `(length / time^2)[real]`; see
  `11-physical-units.md` and the subsection below).  A trailing `?` makes
  the value **optional** (it may be missing in an observed row; see ADR
  0010 and `02-stores.md`).  After the type-level expression the parser
  peeks one token and takes a single `?` if present, so the optional
  marker preserves LL(1).  The `?` is a punctuation token the lexer
  emits, and `parse_type` carries it on the `TypeExpr`; the resolver
  rejects `?` on a key field (whether a row exists is cardinality, a
  separate axis) and threads totality onto each resolved column.  Two
  adjacent `?` lex as the `??` operator (ADR 0039), so `T??` is a
  lexical rejection; it was never grammatical.  A trailing `!` after the
  optional `?` marks a value that **may have failed** (ADR 0056): one more
  single-token peek, so `T`, `T?`, `T!`, and `T?!` are the four spellings
  and `T!?` is a parse error.  The marker is accepted wherever a type is,
  and the resolver rejects it in every declared type: a failure lives only
  inside an expression, and today its one spelling in a program is the
  target of the exact cast, `cast[int!, exact]`.

No production is left-recursive, and no nullable production creates a
FIRST/FOLLOW clash, so the freeze condition in `ROADMAP.md` M0 holds for this
subset.

### Why the type grammar is LL(1)

The type-level expression grammar (`tl_expr`) is the expression grammar's
precedence-cascade idea in miniature: `*`/`/` loop over `tl_term`, `^`
is a single optional tail, and `tl_factor` splits on distinct tokens
(`ident` versus `(`).  After an `ident`, `[` opens the backing bracket
and any other token ends the factor; after a parenthesized group the `[`
is mandatory.  The exponent's optional `-` sits between `^` and `int`,
both fixed by position.  No production is left-recursive.

The continuation tokens of a `type` are `*`, `/`, `^`, `[`, and the
optional `?`.  The FOLLOW sets at every `parse_type` call site are
disjoint from them:

| type position | FOLLOW (what ends the type) | disjoint? |
| --- | --- | --- |
| a `unit` field / `attr` entry | next field `ident`/`template`, `}` | yes |
| a `let` / record-field ascription | `=` | yes |
| a lambda return ascription `\|x\| : T body` | FIRST(logic_expr): idents, literals, `-`, `(`, `\|`, `{` | yes: `-` only follows `^`, and `(` only starts a factor (after `*`, `/`, or at the head), never follows a completed factor |

The lambda-return row is the one genuinely hazardous context: the body
begins immediately after the type, so the type must not be able to
swallow a body-starting token.  It cannot: a completed `tl_expr` can only
be continued by `*`, `/`, `^`, or `[`, none of which starts an
expression (`\|>` is a distinct token from `\|`, and unary minus appears
in FIRST(logic_expr) but a bare `-` is not a type continuation).  So
`|x| : speed[real] x / s` parses the type as `speed[real]` and the body
as `x / s`.

## Notes and constraints

- **`unit` appears in two roles.**  At top level `unit Name { ... }` declares
  a unit; inside a store or shape `unit { Name }` names the tabulated unit.
  The two are never reachable from the same parser state, so there is no
  ambiguity.
- **A shape body cannot contain `domain`.**  A shape is a structural
  contract, not a store; foreign-key resolution is per-store.  The parser
  rejects a `domain` block inside a shape.
- **Clause order.**  A `store` body must begin with its `unit { U }` clause,
  followed by zero or more `attr` and `domain` blocks in any order.  Repeated
  `attr` blocks are allowed and merged by the resolver.
- **`attr` versus `attr*` declares cardinality (ADR 0022).**  A store (or
  shape) whose attributes are all in plain `attr` blocks is a `singletons`
  tabulation (the ADR 0001 discipline, `card <= 1` over the key); one whose
  attributes are all in `attr*` blocks is a `bag` (many observations per
  key, the entity-keyed form for recurring observations).  The parser
  accepts any mix; the resolver rejects a declaration that mixes the two as
  "not yet supported" (the ADR's deferred refinement).
- **A shape's unit clause is optional.**  When present it comes first, as in
  a store; when absent the shape is unit-agnostic.  A shape claimed with
  arguments (`Tabular[Person]`, `Ageable["birthdate"]`) binds its parameters
  positionally: a unit name fills a `Unit` parameter, a string literal a
  `text` parameter.  Numeric and predicate parameter kinds are rejected by
  the resolver as "not yet supported".
- **Backtick names interpolate `text` parameters.**  A shape attribute name
  may be a template such as `` `{col}_z` ``; its `{param}` holes must name
  `text` parameters, and the rendered name must be a valid identifier.
- **Brackets are for parameters, parentheses are not used here.**  Shape
  parameter lists (`Tabular[U: Unit]`) and conformance arguments
  (`Tabular[Person]`) use `[ ]`, leaving `( )` free for grouping, collections,
  and records in the expression sublanguage.  No declaration form uses `( )`.
- **`enum` is a top-level declaration.**  An enumerated type is declared once,
  `enum Name { "v1" "v2" }`, and referenced by name in a field's type.  Its
  name is a type (PascalCase by convention); its variants are **string literals**, so their
  values are explicit and may contain characters that are not valid
  identifiers (`"in-progress"`, spaces, accents), which also matches how
  categorical values are stored and matched.  Variants are compared after
  the lexer's NFC normalization, so two spellings of one variant that
  differ only in normalization are a duplicate-variant error.  `enum` is a
  keyword only in declaration position.  `enum Name ordered { ... }` makes
  the type orderable by declaration position, the first variant least
  (`06-expressions.md`, "Enumerated values").
- **`domain` is resolved.**  A unit-reference field flattens to dotted
  columns, and each `domain` entry resolves it into a `singletons` store of
  the referenced unit; the unit key-reference graph and the store `domain`
  graph must both be acyclic (`02-stores.md`, ADR 0032).

## Types in this subset

A lone identifier in type position is one of the recognized primitive
types, the name of a declared `enum`, otherwise it is read as a reference
to a unit (a compound field, ADR 0032):

| Type       | Meaning                                          |
|------------|--------------------------------------------------|
| `text`     | Unicode text, in NFC                             |
| `int`      | integer number                                   |
| `real`     | real number (dimensionless)                      |
| `bool`     | boolean                                          |
| `date`     | calendar date (ISO 8601)                         |
| `Name`     | a declared `enum`: one of its string variants    |
| `D[real]`  | a dimensioned quantity (`temperature[real]`)     |

`int` and `real` are distinct domains; an `int` widens to `real` only as
an integer literal beside a `real` or as an operand of `/`
(`06-expressions.md`, "Conversions"; ADR 0074).  Only the key-eligible
types (`text`, `int`, `bool`, `date`, `enum`) may be key fields
(ADR 0014).

A dimensioned type applies a dimension (a base dimension, an alias, or a
parenthesized `tl_expr` such as `(length / time^2)`) to a backing, `real`
today; see `11-physical-units.md` (ADR 0026).  A dimensioned column is
numeric and orderable but, like `real`, not key-eligible.

A trailing `?` (e.g. `date?`) makes any of these **optional**: the value may
be missing in an observed row (ADR 0010).  Without it the value is total
(known).  `?` is not allowed on a key field.

Precision types are a separate, later feature (a library extension of
`real`, ADR 0026 Decision 9) and are not in this subset.

## Worked example

The basic stores from `docs/language/02-stores.md` parse under this grammar:

```mensura
unit Person {
  id: text
}

unit Department {
  code: text
}

store departments {
  unit { Department }
  attr { name: text }
}

enum Status {
  "active"
  "inactive"
}

store persons : Ageable["birthdate"] {
  unit { Person }
  attr {
    birthdate: date
    last_name: text
    status:    Status
  }
}

store students : PersonRecord, Tabular[Person] {
  unit { Person }
  attr { admission: date }
}

shape PersonRecord {
  unit { Person }
  attr { admission: date }
}

shape Tabular[U: Unit] {
  unit { U }
}

shape Named {
  attr { name: text }
}

shape Ageable[date_field: text] {
  attr { `{date_field}`: date }
}
```

`students` claims the concrete-unit shape `PersonRecord` and the
unit-parameter shape `Tabular[Person]`; the resolver checks the store's unit
and `admission` attribute against the former and binds `U := Person` for the
latter.  `persons` claims `Ageable["birthdate"]`: the `text` argument
renders the templated attribute name to `birthdate`, which the store carries,
and its `status` is the named `enum Status`.
`Named` is unit-agnostic (no unit clause): any store carrying an
attribute `name: text` conforms.  `courses` and `student_grades` from
`02-stores.md` are compound (their units reference other units and they carry
`domain` blocks); they parse but are rejected by the resolver until compound
support lands.

## Expression grammar

The expression sublanguage is defined in `06-expressions.md`; this section
gives its concrete LL(1) grammar.  It is one grammar, shared by every site
that evaluates an expression (`when:`, `where:`, `@auto(...)`, and the
pipeline operations); a site adds only a context of names and an expected
result type, neither of which is syntax.

```ebnf
expr        = pipe_expr ;

pipe_expr   = logic_expr { "|>" logic_expr } ;
logic_expr  = not_expr { logic_word not_expr } ;  (* one word per chain *)
logic_word  = "or" | "and" ;
not_expr    = "not" not_expr | cmp_expr ;
cmp_expr    = glue_expr [ cmp_op glue_expr | "is" presence ] ;
cmp_op      = "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" ;
presence    = "missing" | "invalid" ;
glue_expr   = add_expr { glue_op add_expr } ;  (* one operator per chain *)
glue_op     = "??" | "!!" | "<<" | ">>" | "<:" | ":>" ;
add_expr    = mul_expr { ( "+" | "-" ) mul_expr } ;
mul_expr    = unary_expr { ( "*" | "/" ) unary_expr } ;
unary_expr  = "-" unary_expr | pow_expr ;
pow_expr    = app_expr [ "^" unary_expr ] ;
app_expr    = card_expr { card_expr } ;
card_expr   = "#" card_expr | postfix ;
postfix     = primary { "." ident } ;
primary     = number | string | ident [ "[" type_args "]" ] | combiner
            | failure | lambda | conditional | paren | block ;
failure     = "invalid" string ;
type_args   = type_arg { "," type_arg } ;
type_arg    = "." ident ":" type | type ;
combiner    = template ;
lambda      = "|" [ ident { "," ident } ] "|" [ ":" type ] logic_expr ;
conditional = "if" logic_expr "then" logic_expr "else" logic_expr ;

paren       = "(" [ record_body | collection_body ] ")" ;
record_body = field { "," field } ;
field       = "." ident [ ":" type ] "=" expr | "..." expr ;
collection_body = expr { "," expr } ;

block       = "{" [ stmt { ";" stmt } [ ";" ] ] "}" ;
stmt        = let_stmt | assert_stmt | expr ;
let_stmt    = "let" ( ident [ ":" type ] | pair_pat ) "=" expr ;
pair_pat    = "(" ident "," ident ")" ;
assert_stmt = "assert" expr ;
```

The terminals `number`, `string`, `ident`, and `template` are lexer tokens.
Boolean literals (`true`, `false`), the literals `missing` and `invalid`
(ADR 0056, Decision 9), and the word operators and statement keywords
(`or`, `and`, `not`, `in`, `is`, `let`, `assert`) are `ident` tokens
recognized by their text in the positions shown; see the reserved-words
note below.  In value position `invalid` is always followed by a
`string`, its reason (ADR 0079, Decision 1): a `failure`.  The reason is
a string literal only, never an expression, and a bare `invalid` used as
a value is a parse error asking for one.  After `is`, the same two words
`missing` and `invalid` name the test, with no string, so the position
decides which form is meant and the grammar stays LL(1).  `"|>"` is a single token
(`PipeArrow`): the lexer munches it maximally, so a lone `|` stays a `Pipe`
(a lambda bar), with the closing-bar caveat in `06-expressions.md`.

A `combiner` is a `template` token, the same backtick-quoted form the shape
attribute names use (`## Lexical basis`), read here as the *operator* it
quotes: `` `+` ``, `` `<<` ``, `` `:>` ``.  It needs no lexer work, and
because `` `or` `` and `` `and` `` are templates rather than words, quoting
them raises no reserved-word conflict.  The set of admissible operators is
closed and resolved by the checker, not the grammar, so an unknown combiner
is a typing diagnostic naming the table rather than a parse error
(ADR 0031, Decision 6).

The ordered primitives added no grammar either.  `scan`, `prescan`, and
`desc` are ordinary `ident`s applied by juxtaposition, exactly like `fold`
and `map`, so none of them is a reserved word and the M0 freeze surface
(the reserved list below, and the FIRST/FOLLOW table) is untouched.
ADR 0031 Decision 7's choice to make a scan's order key an *argument* rather
than a `by` clause is what buys that: a clause would have needed a
production, a reserved word, and a lookahead argument.  A lexicographic
order key `(a, desc b)` (ADR 0078) is the existing `paren` production's
`(a, b, ...)` form; that it orders lexicographically, and is admitted
only in key position, is the checker's business.

The type application `ident [ type_args ]` is the one bracket form in
expression position (`docs/decisions/0053-cast.md`): `cast[real] n`,
`cast[int, round] x`.  It is generic: the parser never learns the word
`cast`, and the lexer stays keyword-free.  Each bracket element is parsed
with the declaration grammar's `type`, which also reads a bare mode name
such as `round` (an `ident`); what each element means, and which heads
accept brackets at all, is the checker's decision, so `f[int] x` parses
and is rejected as a typing diagnostic.  The node is a `primary`, applied
to its operand by ordinary juxtaposition, so `x |> cast[real]` is the same
cast.  Empty brackets are a parse error.  An element may also be a field
entry `.f: T` (`docs/decisions/0057-format-and-parse.md`, decision 3):
a leading `.` decides it, since no `type` starts with `.`, so the bracket
stays LL(1).  Which heads accept field entries is again the checker's
decision; only the record form of `parse` does.

`try` (`docs/decisions/0060-undefined-and-unrepresentable.md`) adds no
grammar either: it is an ambient builtin of one argument, applied by
juxtaposition like `cast`, so `try a * b` is `(try a) * b` and the
expression it covers is written in parentheses, `try (a * b)`.

`format` (`docs/decisions/0057-format-and-parse.md`) adds none: it is an
ambient builtin applied by juxtaposition, `format "{:.2f}" x`.  Its
template is an ordinary string literal; the placeholders and specs inside
it are read by the checker, never by the lexer or the parser.  `parse`
adds none either: `parse[int!] "{}" s` is the type application above,
whose bracket holds the result type, applied to the template and the
text by juxtaposition, and its record form
`parse[.a: int!, .b: text!] "{.a} {.b}" s` holds field entries.

Punctuation (`== != < <= > >= + - * / ^ . | ( ) { } [ ] : ; ,`) the lexer
already emits, so the records, blocks, and ascriptions here need no new
tokens.  ADR 0031 adds five: `#` (free, since comments are `//`) plus
`<<`, `>>`, `<:`, and `:>`.  Those four collide with nothing, and maximal
munch settles them: the lexer has no shift tokens, no production puts a `>`
after a `:`, and none puts a `:` after a `<` (there is no generic-argument
syntax, so `<` is only ever a comparison).  ADR 0039 adds one more, `??`,
by maximal munch on `?`: two adjacent `?` are always the coalesce operator,
which collides with nothing because the optional marker is a single `?`
taken at most once, so `T??` was already unparseable and is now merely
rejected one stage earlier (by the lexer's tokenization rather than the
type grammar).  ADR 0056 adds `!` and `!!` the same way: a `!` followed by
`=` is the comparison `!=`, two adjacent `!` are the failure discharge, and
a lone `!` is the failure marker, which only the type grammar takes.
ADR 0043 adds `...`, the record spread, by maximal munch on
`.`: three adjacent dots are one token.  No `..` operator is planned, so a
bare `..` is a lex error rather than two member-access dots.  (An `NxE` measured literal
(`10x3`) was once reserved here for physical units; ADR 0026 supersedes
it.  Units need no literal form, and a measured-precision literal is
deferred with the precision library.)

`paren` covers grouping, the homogeneous collection, and records: `(e)` is
grouping, `()` the record with no fields (ADR 0082), `(a, b, ...)` a
collection of like values (the form a `flat_map` body uses to expand rows,
ADR 0015), and `(.a = x, .b = y)` a labeled record.  A `( )` is *either* a positional
collection *or* all-labeled, never mixed.  A heterogeneous sequence
`([ ... ])` is reserved.  `conditional` is the prefix
`if c then a else b` (`if`/`then`/`else` reserved in expressions).  `block` is
a statement block
(`let`/`assert` statements and an optional trailing result expression),
separated by `;`.  Records moved into `( )` means a `{ }` in expression
position is *always* a block.  What a block means is decided by its
position, not the grammar: an operation's block argument is the
operation's (`assume { complete }` is just `assume` applied to a block,
with no special grammar), a view body is the statement block of tables,
and anywhere else a block is a value standing where its result may
(`06-expressions.md`, "Blocks"; `docs/decisions/0072-value-blocks.md`).
No production changed for it.  A `let` in expression position without
braces is a parse error that asks for a block.  Field, let,
and lambda-return ascriptions reuse the declaration grammar's `type`.

### Why the expression grammar is LL(1)

- **Precedence is layered, not recovered by backtracking.**  Each level is a
  left-recursion-free loop (`{ op operand }`) or a single optional
  (`[ op operand ]`) over the next-tighter level, so the operator token at
  hand decides whether to continue.  The order is partial (ADR 0040): the
  spine runs, loosest to tightest, `|>`, the logic words `or`/`and` (one
  homogeneous level), `not`, the comparisons, `+ -`, `* /`, unary `-`, `^`,
  application, `#`, member access; the glue operators (`??` and the tacks)
  sit between the comparisons and `+ -` as one unranked level whose only
  legal chains are self-chains.
- **`not_expr`**: the ident `not` selects the prefix branch; any other token
  starts `cmp_expr`.  One token decides.
- **`cmp_expr`**: after the left operand, a comparison operator (or the ident
  `in`) opens the comparison branch and the ident `is` opens the presence
  branch; any other token ends the production, so comparisons do not chain.
  `in` and `is` are distinct idents, so one token picks the branch.  Both
  operand slots are `glue_expr`, so the level below is reachable from
  either side of a comparison; an operand that *used* its glue level bare
  is rejected by the meeting check (side condition 2 below).
- **`logic_expr`**: a loop over the two logic words, each an ident, one
  token of lookahead.  The chain commits to its first word (side
  condition 1 below): `a and b and c` folds left, and `a and b or c` is a
  parse error asking for parentheses (ADR 0040, Decision 2).
- **`glue_expr`**: a loop over six distinct tokens (`??`, `!!`, `<<`,
  `>>`, `<:`, `:>`), each one token of lookahead, none of which begins any
  other production at this point; any other token ends the loop.  The chain
  commits to its first operator (side condition 1): a self-chain keeps its
  associativity (`a ?? b ?? c` is `a ?? (b ?? c)`, a chain discharging at
  its first present value, ADR 0039; `!!` chains the same way, ADR 0056;
  each tack folds left, ADR 0031), and
  a different glue operator mid-chain is a parse error.  The operands are
  `add_expr`, so `a + b << c` reads `(a + b) << c` and a computed default
  needs no parens; against the comparisons and the logic words the level
  is unranked, and the meeting takes parentheses (ADR 0040, Decision 3).
- **`card_expr`**: `#` selects the prefix branch and recurses; any other
  token starts a `postfix`.  Placing it *inside* the application spine, with
  a `postfix` operand, is what gives `#` its two documented bindings at once:
  looser than member access (`#b.x` is `#(b.x)`, because `postfix` consumes
  the `.x`) and tighter than the comparisons (`#b > 3` is `(#b) > 3`, because
  the comparison level sits above).  It also keeps `#b` usable as an
  argument, so `f #b` is `f (#b)` with one token of lookahead
  (ADR 0031, Decision 9).
- **`pow_expr`**: `^` is right-associative because its right operand is a
  `unary_expr`.  That is also why `2^-3` is `2^(-3)`, while `-2^2` is
  `-(2^2)` (the leading `-` is a `unary_expr` wrapping the whole `pow_expr`).
- **`app_expr` (the application spine)**: the loop consumes another
  `card_expr` while the current token can start one, namely a `number`,
  `string`, `template` (a combiner), `(`, `{`, `#`, `|` (a lambda), or an
  `ident` that is *not* a reserved word (below).  It stops on any other
  operator, on `|>` (a different token from `|`), and on `)` and `,`.  A `|`
  starts a lambda argument; a `|>` never does, so a pipe always ends the
  spine and is handled by `pipe_expr`.  Note `#` is in the start set while
  `<<`/`>>`/`<:`/`:>` are not: a prefix can open an argument, an infix cannot.
- **`primary`**: `number`, `string`, `template`, and `ident` are distinct
  tokens; `(` opens a `paren`; `{` opens a `block`; `|` opens a `lambda`; the
  reserved ident `if` opens a `conditional`.  One token decides.  After an
  `ident`, a `[` opens the type arguments and any other token ends the
  `primary`; `[` never otherwise follows an operand in an expression (it
  starts no `card_expr` and is no infix operator), so the choice is one
  token.  A `template` in this position is a `combiner`; in a declaration's attribute
  position the same token is a name, but that is a different parser state, as
  with `unit`'s two roles.
- **`conditional`**: the reserved ident `if` selects it; `then` and `else`
  are reserved idents that fix the two branch boundaries, so each sub-expression
  (a `logic_expr`) is delimited by one token of lookahead.
- **`paren`**: after `(`, the next token chooses the body - `.` or `...`
  opens a `record_body` (labeled fields and spreads), anything else begins a
  `collection_body` whose first element is an expression; then `,` continues
  the collection and `)` ends a grouping.  Since an expression never starts
  with `.` or `...`, the record/collection choice is one token with a
  two-element predictor set; `()` is the record with no fields.  A record field is
  `.name [: Type] = value`; within a field the optional `:` ascription, then
  `=`, are fixed by position.  Within a `record_body`, each item is again
  chosen by its first token: `.` a labeled field, `...` a spread
  (`docs/decisions/0043-record-spread.md`).
- **`block`**: `{` opens it; each statement is dispatched on its first token
  (`let` -> `let_stmt`, `assert` -> `assert_stmt`, otherwise a result
  `expr`); `;` separates statements and `}` ends.  Within a `let_stmt`, the
  token after `let` picks the binder: an `ident` the single name, `(` a
  `pair_pat`, which destructures the pair a `split` yields
  (`docs/decisions/0047-destructuring-a-split-pair.md`).  The pattern takes
  no ascription, and `_` in it discards a side.  The grammar admits it in
  every block; the checker accepts it only in a view body, the one block a
  pair can reach.  This is the only `{ }` in
  expression position, so there is no record-versus-block ambiguity (records
  are `( )`).  As with `unit`'s two roles, a declaration body `{ ... }` is
  reached from a different parser state and never confused with a block.
- **`lambda`**: `|` opens it, an optional comma-separated ident list gives the
  parameters, a closing `|` ends them, then an optional `: Type` return
  ascription, then the body, a `logic_expr`.  The `:` after the closing `|`
  decides whether a return type is present; the `type` grammar never starts
  with `(` or `{`, so it cannot swallow the body.  The body deliberately
  excludes a top-level `|>`, so `data |> flat_map |k, r| r.x |> next g` composes as
  `(data |> flat_map (|k, r| r.x)) |> next g`; a pipe *inside* a lambda body must be
  parenthesized.  A lambda that is not the last argument of an application
  must also be parenthesized, since its body extends maximally.

### FIRST/FOLLOW verification (the M0 freeze condition)

The per-production prose above argues decidability informally; this subsection
discharges the `ROADMAP.md` M0 condition explicitly: no left recursion, disjoint
FIRST sets at every choice, and FIRST/FOLLOW disjoint at every nullable
production.

**No left recursion.**  The expression grammar is a precedence cascade:
each non-terminal references only strictly tighter levels (`pipe_expr` ->
`logic_expr` -> ... -> `primary`), and repetition is a right-iterative loop
`{ op operand }`, never as `A = A op B`.  `unary_expr = "-" unary_expr | ...`
and `not_expr = "not" not_expr | ...` recurse only after consuming a terminal
(`-`, `not`), so they are not left-recursive.  No production can derive itself
without first consuming input.

**Disjoint FIRST at each choice.**  The only productions with alternatives are
`not_expr` (`not` vs `FIRST(cmp_expr)`), `unary_expr` (`-` vs
`FIRST(pow_expr)`), `card_expr` (`#` vs `FIRST(postfix)`), `primary`,
`paren`'s body, and `stmt`.  `not`, `-`, `#`, and `if` are tokens distinct
from any value-starting token; `primary`'s six arms start with the disjoint
tokens `number` / `string` / `template` / `ident` / `|` / `{` (and `(` for
`paren`); `paren`'s body splits on `.` (record) versus everything else
(collection), and an expression never starts with `.`; `stmt` splits on the
reserved idents `let` / `assert` versus any other expression-starting token.

**FIRST/FOLLOW disjoint at each nullable or optional production.**  The nullable
points and their checks:

| nullable / optional | FIRST(optional part) | FOLLOW (what ends it) | disjoint? |
| --- | --- | --- | --- |
| `cmp_expr` tail `[ cmp_op glue_expr \| "is" presence ]` | `== != < <= > >=`, `in`, `is` | `and or \|> ) , ; } then else` | yes |
| `pow_expr` tail `[ "^" unary_expr ]` | `^` | everything looser than `^` | yes (`^` is not in FOLLOW) |
| each loop `{ op operand }` (`\|>`, the logic words, the glue operators, `+ -`, `* /`) | that level's operator token(s) | the next looser operator or a terminator | yes (operators are partitioned by level) |
| `app_expr = card_expr { card_expr }` | `number string template ident( non-reserved ) ( \| { #` | any infix operator, `\|>`, `) , then else ; }` | yes (no infix operator or terminator starts a `card_expr`) |
| `primary` type arguments `[ "[" type_args "]" ]` after an `ident` | `[` | `.`, any infix operator, `FIRST(card_expr)`, `\|> ) , then else ; }` | yes (`[` starts no `card_expr` and is no operator) |
| `lambda` params `[ ident { "," ident } ]` | `ident` | `\|` (closing bar) | yes |
| return / field / let ascription `[ ":" type ]` | `:` | lambda body start, `=`, `}` | yes (`:` is distinct) |
| `paren` body `[ record_body \| collection_body ]` | `. ...`, `FIRST(expr)` | `)` | yes (no body starts with `)`) |
| `block` body `[ stmt { ";" stmt } ]` | `FIRST(stmt)` | `}` | yes (`stmt` never starts with `}`) |

Every choice is settled by one token of lookahead and no nullable production can
be confused with what follows it, so the expression sublanguage is LL(1).

**Two parser-enforced side conditions** (ADR 0040, Decision 5) sit beside
the grammar rather than in it.  Both are single-token checks on
already-parsed structure, so neither disturbs the decidability argument:

1. **Homogeneous-chain commit.**  The `logic_expr` and `glue_expr` loops
   admit any word or operator of their level grammatically; the parser
   commits each chain to its *first* word or operator and rejects a
   different same-level one mid-chain (`a and b or c`, `a << b >> c`),
   naming both operators and the parenthesized fix.
2. **The meeting check.**  An unparenthesized `glue_expr` that consumed a
   glue operator may not be an operand of a comparison, an `is` test, or a
   logic word (`a ?? b < c`, `a ?? b is missing`, `a ?? b and c`).
   Parentheses clear the condition, since a parenthesized expression
   re-enters through `primary`.

With the declaration grammar (proven above), the whole core grammar meets
the M0 freeze condition.

### Reserved words in expressions

Combining juxtaposition application with word operators forces a small,
local exception to the lexer's keyword-freedom: inside an expression the
words `or`, `and`, `not`, `in`, `is`, `if`, `then`,
`else`, and the statement keywords `let` and `assert` are **reserved** and
cannot name a value.  `missing` and `invalid` are literals in value
position, as `true` and `false` are (ADR 0056, Decision 9), so they do not
name a value either.  This is unavoidable with one token of lookahead,
since after an operand an ident could otherwise be read either as the next
argument (juxtaposition) or as an infix operator, and only reservation
resolves the choice.  Reserving `let` and `assert` throughout expressions
(not merely in statement position) closes the statement-boundary leak: in
`{ let t = a let u = b }` the missing `;` would otherwise let the
application spine read `a let` as an application and surface a mislocated
error (or, once general application lands, a mis-typed one); with the
reservation the parser stops at `let` and reports the missing separator.
For the same reason a reserved word cannot *name* a `let` binding: a value
named `let` or `missing` could never be referenced.  The reservation is
local to the expression sublanguage; elsewhere these words remain ordinary
identifiers, as the keyword-free lexer intends.

## Forward references

- Numeric and predicate parameter kinds, and the parameter list on function
  signatures.
- Annotations (`@audited`, `@versioned`, `@auto`, `@domain`, ...).
- Precision types and any measured-precision literal (deferred with the
  precision library, ADR 0026 Decision 9; the dimensioned-type grammar is
  implemented above).
- Module-qualified names in type position (`geo.speed[real]`), and the
  `exposing` import refinement (`12-modules-and-imports.md`).
- The pipeline operations (`flat_map`, `map_bags`, `promote`/`demote`,
  joins, `split`/`union`, `unpivot`/`pivot`, `window`, `closed`,
  `last`, `dense`, `assume`) are
  specified in `07-pipelines.md`; they are builtins applied through the
  expression grammar above (record literals, blocks, juxtaposition) and add no
  new grammar.
- `view` declarations host a pipeline and are specified in
  `10-views.md` (the `view_decl` production above is their grammar).
  Transforms, which also host or feed pipelines, get their own section
  here.  The streaming operations (`window`, `closed`, `last`,
  ADR 0037; `dense`, ADR 0038) have landed as pipeline operations in the
  existing application grammar, adding no productions; their
  declaration-level half is the `lateness_block` above.  `dense`'s three
  juxtaposed arguments are the same application form every other
  operation uses: the arity is fixed, so no keyword separates them
  (ADR 0038 decision 6, which declines the two prose words an earlier
  draft's `dense w over machines from activated` would have cost).  (`registry` declarations have
  landed: the `registry_decl` production above is their grammar,
  specified in `13-registries.md`.  `device` is not coming: ADR 0005
  eliminated it in favour of roles, `auth {}`, and `registry`.)
