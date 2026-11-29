# Selector reference

`cu-query` selectors find accessibility elements the way CSS selectors find DOM nodes:

```text
window[title~="Settings"] button[title="Save"]:enabled
```

"An enabled button titled exactly `Save`, somewhere inside a window whose title contains
`settings` (any case)."

A selector describes an element by its **role**, its **attributes**, its **state**, and its
**position** relative to other elements — in the tree (`a > b`) or on screen (`:below(a)`).

- [Quick reference](#quick-reference)
- [Roles](#roles)
- [Identifier and label shorthands](#identifier-and-label-shorthands)
- [Attribute tests](#attribute-tests)
- [Combinators](#combinators)
- [State pseudo-classes](#state-pseudo-classes)
- [Structural pseudo-classes](#structural-pseudo-classes)
- [Positional pseudo-classes](#positional-pseudo-classes)
- [Spatial pseudo-classes](#spatial-pseudo-classes)
- [Selector lists](#selector-lists)
- [Strings, numbers, whitespace](#strings-numbers-whitespace)
- [Errors](#errors)
- [Using selectors from Rust](#using-selectors-from-rust)
- [Fuzzy finding](#fuzzy-finding)
- [Generating selectors](#generating-selectors)
- [Performance](#performance)
- [Grammar](#grammar)

## Quick reference

| Selector | Matches |
| --- | --- |
| `button`, `AXButton`, `Button` | elements with role `AXButton` |
| `*` | any element |
| `#save` | identifier is exactly `save` |
| `"Save"` | label (title, else description, else value) is exactly `Save` |
| `button"Save"` | a button labelled `Save` |
| `[title]` | has a non-empty title |
| `[title="Save"]` | title equals `Save` |
| `[title!="Save"]` | title differs from `Save`, or there is no title |
| `[title*="av"]` | title contains `av` |
| `[title^="Sa"]` | title starts with `Sa` |
| `[title$="ve"]` | title ends with `ve` |
| `[title~="save"]` | title contains `save`, ignoring case |
| `[title=~"^Save( As)?$"]` | title matches the regular expression |
| `[title="save" i]` | any operator, ignoring case |
| `a b` | `b` anywhere inside `a` |
| `a > b` | `b` a direct child of `a` |
| `a + b` | `b` the sibling right after `a` |
| `a ~ b` | `b` any later sibling of `a` |
| `a, b` | anything matching `a` or `b` |
| `:enabled` `:disabled` | enabled state |
| `:focused` `:selected` | keyboard focus / selection |
| `:visible` | has a frame with positive width and height |
| `:actionable` | enabled and supports at least one action |
| `:has-action(AXPress)` | supports that action |
| `:text("save")` | title, value or description contains the text, ignoring case |
| `:has(sel)` | has a descendant matching `sel` (`:has(> sel)`: a child) |
| `:not(sel)` | does not match `sel` |
| `:nth(n)` `:first` `:last` | the n-th (0-based) / first / last match so far |
| `:near(sel, px)` | within `px` points of an element matching `sel` |
| `:below(sel)` `:above(sel)` | under / over such an element, horizontally aligned with it |
| `:left-of(sel)` `:right-of(sel)` | beside such an element, vertically aligned with it |
| `:within(x, y, w, h)` | frame lies entirely inside the rectangle |

## Roles

A bare name selects by role. The `AX` prefix is optional, case is ignored, and `-` / `_` may
separate words, so `AXTextField`, `textfield`, `TextField` and `text-field` are the same selector.
Roles in the tree are compared the same way, so backends that report `Button` or `button`
instead of `AXButton` work unchanged.

Any role can be written by dropping `AX` and lowercasing (`AXWebArea` → `webarea`,
`AXDisclosureTriangle` → `disclosuretriangle`). A few friendlier aliases exist as well:

| Alias | Role |
| --- | --- |
| `app` | `AXApplication` |
| `btn` | `AXButton` |
| `check` | `AXCheckBox` |
| `combo` | `AXComboBox` |
| `disclosure` | `AXDisclosureTriangle` |
| `dropdown`, `popup`, `select` | `AXPopUpButton` |
| `field`, `input`, `textbox` | `AXTextField` |
| `img` | `AXImage` |
| `label`, `text` | `AXStaticText` |
| `progress`, `progressbar` | `AXProgressIndicator` |
| `radio` | `AXRadioButton` |
| `scroll` | `AXScrollArea` |
| `spinner` | `AXBusyIndicator` |
| `stepper` | `AXIncrementor` |
| `tabs` | `AXTabGroup` |
| `tree` | `AXOutline` |
| `web` | `AXWebArea` |

Role names are not validated — applications invent roles — so a misspelled role simply matches
nothing. `select_one` notices this and says so (see [Errors](#errors)).

To match the raw role string exactly, with no aliasing or case folding, use the attribute form:
`[role="AXButton"]`. This is also the only way to select roles that are not identifiers
(`[role="Custom Role"]`). Subroles are attributes too: `[subrole="AXCloseButton"]`.

`*` matches any role. It is implied when a compound starts with something else: `#save` is
`*#save`, `:focused` is `*:focused`.

## Identifier and label shorthands

`#name` matches the element whose `AXIdentifier` is exactly `name`. Identifiers are assigned by
developers and are the most stable thing to select on. The shorthand accepts letters, digits,
`_`, `-` and `.`; anything else needs the attribute form: `[identifier="_NS:42"]`.

`"text"` (or `'text'`) matches the element whose **label** is exactly `text`. The label is what
`Element::label()` returns: the title if there is one, otherwise the description, otherwise the
value. It is case-sensitive and must match the whole label; for looser matching use
`:text("...")` or `[label~="..."]`.

Shorthands attach directly to a role, and a space changes the meaning, exactly as in CSS:

```text
button"Save"      a button labelled Save
button "Save"     anything labelled Save inside a button
```

## Attribute tests

`[attribute operator value]`, where the attribute is one of:

| Attribute | Reads |
| --- | --- |
| `title` | `AXTitle` |
| `value` | `AXValue`, as text |
| `description` (or `desc`) | `AXDescription` |
| `identifier` (or `id`) | `AXIdentifier` |
| `role` | the raw role string, e.g. `AXButton` |
| `subrole` | `AXSubrole` |
| `label` | title, else description, else value (first non-empty) |

and the operator is one of:

| Operator | Meaning |
| --- | --- |
| `=` | equals |
| `!=` | does not equal — also true when the attribute is absent |
| `*=` | contains |
| `^=` | starts with |
| `$=` | ends with |
| `~=` | contains, ignoring case |
| `=~` | matches a regular expression |

All operators except `!=` are false when the element does not have the attribute. `[title]` on
its own tests that the attribute is present and not empty.

Values are quoted strings; a single word or number may be left unquoted (`[value=1]`,
`[title=Save]`). A trailing `i` makes any comparison ignore case: `[title="save" i]`,
`[title^="sa" i]`, `[title=~"^save" i]`.

Case-insensitive comparisons of ASCII text use ASCII case folding and do not allocate; when the
search text contains non-ASCII characters both sides are lowercased with full Unicode rules.

### Regular expressions

`=~` uses the [`regex-lite`](https://docs.rs/regex-lite) syntax (the familiar Perl-style subset:
classes, groups, alternation, repetition, `^` / `$`, `(?i)`; no look-around or back-references).
The match is unanchored: `[title=~"Save"]` matches `Unsaved`. Anchor with `^` and `$`.

Backslashes that are not string escapes are kept, so patterns need no doubling:
`[value=~"^\d{3}-\d{4}$"]`. Invalid patterns are rejected when the selector is parsed.

## Combinators

| Form | Name | Meaning |
| --- | --- | --- |
| `a b` | descendant | `b` is inside `a`, at any depth |
| `a > b` | child | `b` is a direct child of `a` |
| `a + b` | next sibling | `b` immediately follows `a` under the same parent |
| `a ~ b` | subsequent sibling | `b` follows `a` (not necessarily immediately) under the same parent |

Combinators chain left to right, and the rightmost compound — the **subject** — is what gets
selected: `window > toolbar button` selects buttons.

```text
#toolbar > button             the toolbar's own buttons, not ones nested deeper
text"Name" + textfield        the field right after the "Name" label
row:selected ~ row            every row after the selected one
```

## State pseudo-classes

| Pseudo-class | True when |
| --- | --- |
| `:enabled` | the element is enabled |
| `:disabled` | the element is not enabled |
| `:focused` | the element has keyboard focus |
| `:selected` | the element is selected |
| `:visible` | the element has a frame with positive width and height |
| `:actionable` | the element is enabled and supports at least one accessibility action |
| `:has-action(name)` | the element supports the named action |
| `:text("...")` | the title, value or description contains the text, ignoring case |

`:has-action` takes an action name with or without the `AX` prefix, in any case:
`:has-action(AXPress)`, `:has-action(press)`, `:has-action("AXShowMenu")`.

`:visible` only looks at the element's own frame. Whether a tree contains off-screen elements at
all is decided when the tree is captured (`TreeOptions::visible_only`).

`:text` searches all three text attributes, unlike `"..."` and `[label...]`, which look at the
first non-empty one. It is the right tool when you do not know whether an application put a
string in the title or the value.

## Structural pseudo-classes

### `:has(selector)`

True when the element has a descendant matching the selector. The argument may start with a
combinator to say how it relates to the element, and may be a comma-separated list:

```text
row:has(checkbox)                rows containing a checkbox at any depth
group:has(> button)              groups with a button as a direct child
text:has(+ textfield)            labels immediately followed by a field
window:has(textarea, webarea)    windows containing either
```

### `:not(selector)`

True when the element does not match any selector in the list. The argument may be a full
selector with combinators, matched against the element as its subject:

```text
button:not(:enabled)             disabled buttons
button:not(#save, #cancel)       buttons other than those two
button:not(#toolbar *)           buttons that are not inside the toolbar
window:not(:has(textarea))       windows without a text area
```

`:has` and `:not` nest up to 32 levels deep.

## Positional pseudo-classes

`:nth(n)`, `:first` and `:last` pick one element out of a result set — like Playwright's `nth`,
not like CSS's `:nth-child`. The set is **every match, in document order, of the selector up to
and including the compound the pseudo-class is attached to**:

```text
button:nth(2)                the third button in the tree
button:enabled:first         the first enabled button
window button:last           the last button that is inside any window
window:first button          buttons inside the first window
window:first button:last     the last button inside the first window
```

Indices are 0-based. Negative indices count from the end: `:nth(-1)` is `:last`, `:nth(-2)` the
one before it. An index out of range matches nothing.

The position is taken after all other tests of the compound, wherever it is written:
`button:nth(1):enabled` and `button:enabled:nth(1)` are both "the second enabled button".

A compound may carry one positional pseudo-class. They are not allowed inside `:has(...)` or
`:not(...)`, where "the result set so far" has no useful meaning; filter first and take the
position outside: `button:not(:disabled):first`. They are allowed inside spatial arguments:
`:below(button:first)`.

Because a list is a union of independent selectors, `button:first, button:last` selects two
elements.

## Spatial pseudo-classes

These compare frames, in global points with the origin at the top-left of the main display and
`y` growing downward. Elements without a visible frame never match and are never used as anchors.

| Pseudo-class | True when |
| --- | --- |
| `:near(sel, px)` | the gap between the element's frame and the frame of some element matching `sel` is at most `px` points (default 50) |
| `:below(sel)` | the element starts at or under the bottom edge of such an element, and overlaps it horizontally |
| `:above(sel)` | the element ends at or over the top edge of such an element, and overlaps it horizontally |
| `:left-of(sel)` | the element ends at or before the left edge of such an element, and overlaps it vertically |
| `:right-of(sel)` | the element starts at or after the right edge of such an element, and overlaps it vertically |
| `:within(x, y, w, h)` | the element's frame lies entirely inside the rectangle |

The alignment requirement is deliberate and differs from Playwright, where `below` means
"anywhere lower on the page". In a form, `textfield:right-of("Name")` should be the field on the
`Name` row, not every field further right; requiring the two frames to share some vertical
extent gives exactly that. Edges may overlap by up to one point, which absorbs the rounding and
shared borders common in real layouts.

`:near` measures the shortest distance between the two rectangles (zero if they touch or
overlap), so a container is "near" everything inside it. Combine it with a role to say what you
are looking for: `checkbox:near("Notifications")`. The distance may carry a `px` suffix:
`:near(#avatar, 20px)`.

An element is never its own anchor: `checkbox:below(checkbox)` is "a checkbox under another
checkbox".

The anchor selector is evaluated against the whole tree, once per query, independently of the
element being tested. `:below`, `:above`, `:left-of` and `:right-of` take a selector list;
`:near` takes a single selector, because its comma introduces the distance.

```text
textfield:right-of("Name")                 the field on the Name row
button:below(text"Danger zone")            buttons under that heading
checkbox:near("Send analytics", 10)        the box next to that label
button:within(0, 0, 1280, 60)              buttons in the top 60 points of the screen
```

## Selector lists

`a, b` matches every element matching `a` or `b`. Results are in document order and each element
appears once, however many alternatives it matches.

## Strings, numbers, whitespace

Strings use `"double"` or `'single'` quotes. Escapes: `\\`, `\"`, `\'`, `\n`, `\r`, `\t` and
`\u{hex}` (1–6 hex digits). A backslash before any other character is kept as written, which
keeps regular expressions readable.

Numbers are decimal, optionally negative, optionally fractional: `0`, `-1`, `12.5`. `px` may
follow a number.

Whitespace between two compounds is the descendant combinator; elsewhere (around `>`, `+`, `~`,
`,`, inside brackets and parentheses) it is ignored. Newlines and tabs count as whitespace, so
long selectors can be wrapped.

Role, attribute and pseudo-class names are case-insensitive. Identifiers, labels and attribute
values are case-sensitive unless an operator or flag says otherwise.

The canonical form printed by `Display` normalizes spacing and quoting (`a>b` → `a > b`,
`[title=Save]` → `[title="Save"]`) and always parses back to an equal selector.

## Errors

Parse errors carry the byte span of the problem, a message, and — whenever the parser can tell
what was meant — a suggestion. `Display` draws a caret under the offending columns:

```text
unknown pseudo-class `:enabeld` (column 7)
  button:enabeld
        ^^^^^^^^
  help: did you mean `:enabled`?
```

```text
unknown attribute `name` (column 8)
  button[name="Save"]
         ^^^^
  help: did you mean `label`?
```

```text
positional pseudo-classes cannot be used inside `:not(...)` (column 12)
  button:not(:first)
             ^^^^^^
  help: apply the position outside it, e.g. `button:not(:disabled):first`
```

Habits from CSS and Playwright are recognized: `:first-child`, `:nth-child()`, `:contains()`,
`:has-text()`, `:hidden`, `:checked`, `:focus`, `.class` and `::pseudo-element` each get an
explanation of the equivalent here.

`select_one` fails in two further ways.

**Nothing matched.** The error explains where the selector stopped matching:

```text
no element matches `buton` (no element has role `buton`; did you mean `button`?)
no element matches `window button[title="Nope"]` (`window button` matches 5 element(s), but none of them match `[title="Nope"]`; nearest: `#save` (title is "Save"))
no element matches `#toolbar > text` (`#toolbar` matches 1 element(s), but `#toolbar > text` matches none; nearest: `statictext[value="General"]` (not where `#toolbar >` puts it))
```

**Several elements matched.** The error lists the first five, each with a selector that picks
exactly that one:

```text
`button` is ambiguous: it matches 5 elements
  - AXButton "Back" @(110,105 30x30) at /1/0/0 — use `button[title="Back"]`
  - AXButton "Forward" @(145,105 30x30) (disabled) at /1/0/1 — use `button[title="Forward"]`
  - AXButton "Cancel" #cancel @(680,650 90x30) at /1/2/9 — use `#cancel`
  - AXButton "Save" #save @(780,650 90x30) at /1/2/10 — use `#save`
  - AXButton "Save" @(60,300 80x30) at /2/1 — use `window[title="Untitled"] button[title="Save"]`
```

Both `ParseError` and `QueryError` convert into `cu_core::Error` (`InvalidArgument` /
`NotFound`), so frontends can use `?`.

## Using selectors from Rust

```rust
use cu_query::{select_one, Index, Selector};

// One-off: parse and walk.
let save = select_one(&tree, r#"window[title~="Settings"] button[title="Save"]:enabled"#)?;
println!("{} at {}", save.element.role, save.path);

// Reusable: parse once (also via `str::parse` or serde), run anywhere.
let buttons: Selector = "window button:enabled".parse()?;
let all = buttons.select_all(&tree);      // Vec<Match>, document order
let first = buttons.select_first(&tree);  // Option<Match>, stops at the first hit
let n = buttons.count(&tree);
let is_button = buttons.matches(&tree, &save.path);

// Many queries against one snapshot: build an index once.
let index = Index::new(&tree);
let all = index.select_all(&buttons);
let one = index.select_one(&"#save".parse()?)?;
```

Every entry point accepts a `cu_core::Tree` or any `&Element` (to search a subtree; paths are
then relative to that element).

A `Match` holds the `&Element` and its `ElementPath`: the child indices from the root, shown as
`/1/2/10` (`/` is the root) and serialized as `[1,2,10]`. Paths outlive the borrow — keep one,
take a fresh snapshot, and `path.resolve(&new_tree.root)` gives whatever now sits at that
position. To re-find an element by what it *is* rather than where it was, keep a selector
instead (see [Generating selectors](#generating-selectors)).

`Selector` implements `Serialize` / `Deserialize` as its canonical text, so selectors can sit in
JSON tool calls, configuration and recorded scripts. A malformed selector fails deserialization
with the full caret diagnostic. `Selector::ast()` exposes the typed syntax tree (`cu_query::ast`),
each node with its source span; `Selector::from_ast` compiles one built by hand.

`Selector` and `Index` are `Send + Sync`.

## Fuzzy finding

When the target is named loosely — by a language model or a person — rank instead of match:

```rust
use cu_query::find_best;

for candidate in find_best(&tree, "save button") {
    println!("{:.2} {} at {}", candidate.score, candidate.element.role, candidate.path);
}
```

`find_best(tree, query)` returns up to 10 candidates scoring at least 0.3, best first, each with
the element, its path, a score in `0.0..=1.0` and whether a role word matched. An empty result
means nothing plausible exists. `find_best_with` takes a `FuzzyOptions { limit, min_score }`,
and `Index::find_best` reuses an existing index.

How a query is read:

1. It is lowercased and split into words; filler (`the`, `a`, `labeled`, `named`, …) is dropped.
2. Words naming a kind of control become **role hints**. Role names and aliases work (`button`,
   `text field`, `checkbox`, `pop up button`, `menu item`), as do spoken forms: `field` / `input`
   / `box` (text fields, text areas, combo boxes, search and secure fields), `dropdown`, `tab`,
   `toggle` / `switch`, `icon` / `picture`, `dialog`, `panel`, `password`. Plurals are accepted.
   Subroles count: "password field" finds an `AXSecureTextField`.
3. The remaining words are compared with each element's title, description, value and (at a
   small discount) identifier. A word scores 1.0 for an exact word match, 0.9 as a prefix
   (`sav` → `save`), 0.75 as a substring, and 0.8 / 0.65 for one / two typos (`cancle`,
   `setings`); typos must keep the first letter. Elements with many unrelated words score
   slightly lower, so `Save` beats `Save As…` for "save".
4. The final score is 70% label and 30% role when the query has both. A query that is only a
   role ("button") scores every element of that role 0.6. Disabled elements are scaled by 0.9
   and elements without a visible frame by 0.85.

Role words that are really part of a label are handled: "close window" finds the button titled
`Close Window` rather than a window, and "close tab button" prefers `Close Tab` over other
`Close …` buttons.

A score of 1.0 means the role matched and a label matched word for word. Treat the top
candidate as the answer when it clearly leads; when the first two scores are close, ask or
disambiguate — the candidates carry everything needed to do so.

## Generating selectors

`selector_for(tree, &path)` (or `Index::selector_for`) writes the shortest stable selector that
matches exactly the element at `path`. It tries, in order, and returns the first that is unique:

1. the identifier — `#save`, then `button#save`;
2. role and label — `button[title="Save"]`, `image[description="Avatar"]`, and for static text
   `statictext[value="Name"]`. Values of other controls are content, not names, and are not used;
3. the role alone, when the tree has only one such element — `menubar`;
4. any of the above inside the nearest ancestor that itself has a unique selector —
   `window[title="Untitled"] button[title="Save"]`;
5. position among those matches — `#content textfield:nth(1)`, `outline row:first`;
6. position in the whole tree — `button:nth(17)`.

Every result is verified against the tree before being returned, so it always selects exactly
the requested element, and its text parses back to an equal selector. Roles are written in
their short form (`button`); roles that cannot be (`Custom Role`, or `AXText`, whose short form
is an alias for something else) use `[role="..."]`. Labels that are blank or longer than 80
bytes are skipped.

Earlier strategies survive UI changes better than later ones: an identifier survives almost
anything, a label survives layout changes but not localization, a position survives neither
insertions nor reordering. Record the generated selector for replay and treat a positional one
as a hint that the application gives automation little to hold on to.

## Performance

Parsing and compiling a typical selector takes 1–2 µs; do it once and reuse the `Selector`.

Matching goes right to left: the subject compound is tested against each candidate, and
ancestors or siblings are consulted only for elements that pass. Tests within a compound run
cheapest first (state flags, then string comparisons, then regular expressions, spatial tests,
`:not`, `:has`). Matching does not allocate per element; results allocate one path each.

Chains of combinators do not backtrack exponentially: a failed search reports how much of the
remaining search is futile (the scheme browsers use for CSS), so `a b c d e f` costs at most
one walk up the ancestors per compound.

Without an index every query visits every element, which costs roughly 10–60 ns per element for
ordinary tests — tens of microseconds for a 1,000-element tree, a few hundred microseconds for
10,000 — and more when every element runs a regular expression or a `:has`.

An `Index` is a flattened copy of the tree's structure (parent, sibling and subtree links) plus
lookup tables by role, subrole, identifier and by each lowercased word of title, description,
value and identifier. Building it is a single pass at roughly 150–250 ns per element (about
2 ms for 10,000 elements). With it:

| Subject of the selector | Elements examined |
| --- | --- |
| `#id`, `[identifier="..."]` | those with that identifier — usually one |
| `"Label"`, `[title="..."]`, `[label="..." i]`, … (`=` on a text attribute) | those containing the rarest word of the text |
| `[subrole="..."]` | those with that subrole |
| `button`, any role | those with that role |
| anything else (`*`, `:focused`, `[title*=...]`) | all |

The narrowest applicable list wins, so `button[title="Save"]` examines the elements containing
the word `save`, not every button. Only the subject compound narrows the search; ancestors are
then checked through parent links. Identifier and exact-label lookups therefore take a few
hundred nanoseconds regardless of tree size.

Rules of thumb:

- One or two queries per snapshot: just call `select_*` on the tree.
- More, or any generated selectors or fuzzy lookups: build an `Index` once per snapshot.
- Put the most selective test on the subject: `window #save` is faster than relying on
  `window:has(#save)`.
- `:has(> x)` examines children only; `:has(x)` may examine a whole subtree per candidate.
- Positional and spatial pseudo-classes run their inner selector once per query, not once per
  element.

`cargo bench -p cu-query` measures a dozen selector shapes over synthetic 1k / 10k / 100k-element
trees with and without the index. Indicative medians for the 10,000-element tree (about 2,440
each of rows, labels, fields and buttons) on an Apple M5 Pro — taken while the machine was busy with
other builds, so treat them as upper bounds:

| Query (10,000 elements) | Matches | Walk | Index |
| --- | ---: | ---: | ---: |
| `#id-4960` | 3 | 110 µs | 0.2 µs |
| `button[title="Save 4960"]` | 1 | 210 µs | 0.3 µs |
| `"Label 4960"` | 1 | 180 µs | 0.2 µs |
| `slider[title="nope"]` | 0 | 115 µs | 0.05 µs |
| `button:enabled`, first match only | 1 | 0.2 µs | 0.1 µs |
| `button:disabled` | 348 | 165 µs | 41 µs |
| `window group > row > button:enabled` | 2,090 | 560 µs | 140 µs |
| `text + textfield + button:has-action(AXPress)` | 2,438 | 390 µs | 250 µs |
| `row:has(> button:disabled)` | 348 | 750 µs | 200 µs |
| `window:last button:nth(3)` | 1 | 450 µs | 105 µs |
| `textfield:right-of("Label 4960")` | 3 | 615 µs | 44 µs |
| `button[title=~"^Save \d*77$"]` | 24 | 810 µs | 870 µs |

On the same tree: building the index 2.3 ms, `find_best("save 4960 button")` through the index
0.9 ms (every button shares the word "save"), `selector_for` through the index about 1 µs, and
parsing `window[title~="Settings"] button[title="Save"]:enabled` 1.5 µs.

## Grammar

```text
selector-list   = complex { "," complex }
complex         = compound { combinator compound }
combinator      = whitespace | ">" | "+" | "~"
compound        = ( role | "*" ) { part } | part { part }
part            = "#" hash-name | string | attribute | pseudo
attribute       = "[" attr-name [ operator value [ "i" | "s" ] ] "]"
attr-name       = "title" | "value" | "description" | "desc" | "identifier" | "id"
                | "role" | "subrole" | "label"
operator        = "=" | "!=" | "*=" | "^=" | "$=" | "~=" | "=~"
value           = string | identifier | number
pseudo          = ":" ( "enabled" | "disabled" | "focused" | "selected" | "visible"
                      | "actionable" | "first" | "last" )
                | ":has-action(" ( identifier | string ) ")"
                | ":nth(" integer ")"
                | ":text(" ( string | identifier | number ) ")"
                | ":has(" relative { "," relative } ")"
                | ":not(" selector-list ")"
                | ":near(" complex [ "," number ] ")"
                | ( ":below(" | ":above(" | ":left-of(" | ":right-of(" ) selector-list ")"
                | ":within(" number "," number "," number "," number ")"
relative        = [ ">" | "+" | "~" ] complex

role            = identifier
identifier      = ( letter | "_" ) { letter | digit | "_" | "-" }
hash-name       = ( letter | digit | "_" | "-" | "." ) { ... }
string          = '"' { character | escape } '"' | "'" { character | escape } "'"
escape          = "\\" | "\"" | "\'" | "\n" | "\r" | "\t" | "\u{" hex-digits "}"
number          = [ "-" ] digit { digit } [ "." digit { digit } ] [ "px" ]
```

The parts of a compound must be written without whitespace between them; the first whitespace
ends the compound and starts a descendant. Letters and digits in names are ASCII.
