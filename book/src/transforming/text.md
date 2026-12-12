# Functions on text

Case mapping, trimming, substring tests, lengths, and joining live in the
bundled `unicode` module, so a program that uses them says
`import unicode`.

```mensura
{{#include ../examples/text-functions.mensura}}
```

| function | takes | gives |
| --- | --- | --- |
| `unicode.lower s`, `unicode.upper s` | a `text` | a `text` |
| `unicode.trim s` | a `text` | the `text` without spaces at either end |
| `unicode.contains needle s` | two `text`s | a `bool` |
| `unicode.starts_with prefix s`, `unicode.ends_with suffix s` | two `text`s | a `bool` |
| `unicode.byte_length s` | a `text` | an `int`, its size in UTF-8 bytes |
| `unicode.code_points s` | a `text` | an `int`, its number of code points |
| `unicode.join sep a b` | three `text`s | `a`, then `sep`, then `b` |

## Joining texts

`unicode.join ":" r.sensor r.label` is `"s1:inlet"` for a sensor `s1` and a
label `inlet`.  The separator comes first, so `unicode.join ", "` is a
function of two texts, which is what `fold_by` folds with to list a whole
bag in an order: see
[Folding in order](views.md#folding-in-order-fold_by).  A fixed number of
values of other types is easier with
[`format`](format.md).  There is no `++` operator.

## The same answer everywhere

Case mapping does not depend on the machine's language settings: it is
Unicode's own mapping, at the Unicode version the toolchain pins.
`unicode.upper "straße"` is `"STRASSE"` on every machine.  `unicode.trim`
removes every kind of Unicode space, including the non-breaking one.

## Which length

There is no single `length`, because a text's length depends on what you
count.  `"é"` is two bytes in UTF-8 and one code point;
`unicode.byte_length` counts the first and `unicode.code_points` the second.
Text is held in composed form, so an accented letter typed either way counts
the same.  A few letters have no composed form and stay a base letter plus a
mark: those count as two code points, and `unicode.contains` can find the
base letter alone.

There are no regular expressions.
