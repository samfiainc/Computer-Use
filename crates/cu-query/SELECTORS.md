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
- [Numeric and boolean properties](#numeric-and-boolean-properties)
- [Text normalisation](#text-normalisation)
- [Combinators](#combinators)
- [State pseudo-classes](#state-pseudo-classes)
- [Structural pseudo-classes](#structural-pseudo-classes)
- [Child positions](#child-positions)
- [Ancestor queries: `:closest`](#ancestor-queries-closest)
- [Positional pseudo-classes](#positional-pseudo-classes)
- [Spatial pseudo-classes](#spatial-pseudo-classes)
- [Window scoping](#window-scoping)
- [Selector lists](#selector-lists)
- [Strings, numbers, whitespace](#strings-numbers-whitespace)
- [Errors](#errors)
- [Explaining a selector](#explaining-a-selector)
- [Using selectors from Rust](#using-selectors-from-rust)
- [Locators](#locators)
- [Fuzzy finding](#fuzzy-finding)
- [Generating selectors](#generating-selectors)
- [Hostile inputs](#hostile-inputs)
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
| `:visible-in(x, y, w, h)` | frame overlaps the rectangle (a viewport) by a positive area |
| `[width>100]` `[x<=40]` `[children=0]` | numeric properties of the frame and the tree |
| `[enabled=false]` `[focused]` `[selected=true]` | boolean properties |
| `[title="Don't save" n]` | compare after normalising whitespace, quotes, dashes and accents |
| `:first-child` `:last-child` `:only-child` | position among its siblings |
| `:nth-child(2n+1)` `:nth-last-child(1)` | 1-based position among its siblings (CSS `An+B`) |
| `:nth-child(2 of button)` | the second button among its siblings |
| `text"Name":closest(row)` | the nearest ancestor-or-self `row` of each match |
| `:in-window("Settings")` | inside a window whose title contains the text, ignoring case |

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

Case-insensitive comparisons of ASCII text use ASCII case folding and do not allocate; when
either side contains non-ASCII characters both sides are lowercased with Unicode rules, one
character at a time, with final sigma folded (`[title~="ΟΔΟΣ"]` matches "ΟΔΟΣ", "οδος" and
"ΟΔΟΣΑ"; `[title~="kelvin"]` matches "Kelvin" written with the KELVIN SIGN). cu-wait's
`TextMatch::ContainsIgnoreCase` makes exactly the same comparison.

A trailing `n` normalises both sides before comparing (see [Text normalisation](#text-normalisation));
flags combine, as separate words or run together: `[title="don't save" i n]`, `[title="don't save" in]`.

### Regular expressions

`=~` uses the [`regex-lite`](https://docs.rs/regex-lite) syntax (the familiar Perl-style subset:
classes, groups, alternation, repetition, `^` / `$`, `(?i)`; no look-around or back-references).
The match is unanchored: `[title=~"Save"]` matches `Unsaved`. Anchor with `^` and `$`.

Backslashes that are not string escapes are kept, so patterns need no doubling:
`[value=~"^\d{3}-\d{4}$"]`. Invalid patterns are rejected when the selector is parsed.

## Numeric and boolean properties

Frames, child counts and state flags are compared as numbers:

| Property | Reads |
| --- | --- |
| `x` (or `left`), `y` (or `top`) | the frame's top-left corner, in global points |
| `width` (or `w`), `height` (or `h`) | the frame's size |
| `right`, `bottom` | `x + width`, `y + height` |
| `center-x` (or `cx`), `center-y` (or `cy`) | the frame's centre |
| `children` | the number of children |
| `enabled`, `focused`, `selected` | `true` / `false` |

| Operator | Meaning |
| --- | --- |
| `=` `!=` | equal / different (`!=` is also true when the element has no frame) |
| `<` `<=` `>` `>=` | ordered comparisons |

```text
button[width>=80]                  buttons at least 80 points wide
[x<0], [y<0]                       elements starting left of or above the main display
group[children=0]                  empty groups
button[enabled=false]              same as button:disabled
checkbox[selected]                 [selected] alone means [selected=true]
```

Frame properties are false for elements without a frame (except `!=`); `[width]` alone tests
that the element has a frame. Values are plain numbers (`[width>99.5]`, `[x>=-20]`; a quoted
number is accepted too). Booleans compare only with `=` and `!=`, against `true`, `false`, `1`
or `0`. `[enabled]`, `:enabled` and `[enabled=true]` mean the same.

## Text normalisation

UI text is full of typographic detail a script writer does not type: curly apostrophes
(`Don’t Save`), non-breaking spaces (`Save As`), em dashes (`Settings — General`), ellipses
(`Save As…`), accents. The `n` flag compares text after normalising both sides:

- runs of whitespace of any kind (spaces, tabs, newlines, non-breaking and other Unicode spaces)
  become one space, and leading / trailing whitespace is dropped;
- zero-width characters (U+200B–U+200D, U+2060, U+FEFF), soft hyphens and combining marks are
  dropped;
- Latin letters lose their diacritics (`é` → `e`, `Ø` → `O`, `ß` → `ss`, `æ` → `ae`), covering
  Latin-1 and Latin Extended-A;
- curly quotes, primes and guillemets become `'` or `"`; hyphens, dashes and the minus sign
  become `-`; `…` becomes `...`.

```text
[title="Don't Save" n]             matches Don’t Save
[title="save as..." in]            matches Save As… in any case
:text("settings - general" n)      :text with normalisation (it already ignores case)
[value=~"^\d+ items$" n]           regular expressions run on the normalised text
```

Normalised comparisons of text that is already plain ASCII (single spaces, nothing to fold) do
not allocate; anything else is rewritten into a reused per-thread buffer.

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

## Child positions

`:first-child`, `:last-child`, `:only-child`, `:nth-child(An+B)` and `:nth-last-child(An+B)`
select by position among the element's siblings, exactly as in CSS: positions are **1-based**,
`An+B` matches positions `A·n + B` for n = 0, 1, 2, …, and `odd` / `even` are `2n+1` / `2n`.
The root counts as the only child of nothing.

```text
#content > :nth-child(2)           the second child of #content
row:nth-child(odd)                 rows in odd positions: 1, 3, 5, …
row:nth-child(-n+3)                the first three rows
toolbar > :last-child              the toolbar's last item
:nth-child(2 of button)            the second button among its siblings
row:nth-last-child(1 of :enabled)  the last enabled row in each list
```

With `of S` only siblings matching `S` are counted, and the element must match `S` itself:
`:nth-child(2 of button)` is "the second button among its siblings", unlike `button:nth-child(2)`,
"a button in second position". `S` is a selector list; positional pseudo-classes are not allowed
in it.

These are unrelated to `:nth(n)` (below), which numbers the matches of a whole query.

## Ancestor queries: `:closest`

`:closest(sel)` replaces each element matched so far by its nearest ancestor-or-self matching
`sel` — the DOM's `element.closest()` as a selector step. Combinators after it continue from
the ancestor:

```text
text"Name":closest(row)            the row containing the Name label
#save:closest(window)              the window the Save button is in
button:closest(group, toolbar)     the nearest group or toolbar of each button
text"Name":closest(row) checkbox   the checkbox in the Name label's row
#search:closest(*)                 #search itself: the element counts as its own ancestor
```

Unlike `row:has(text"Name")`, which also selects every row *around* the one that contains the
label, `:closest` selects only the innermost. The rest of the compound describes the elements
the search starts from, so conditions on the ancestor go inside the parentheses:
`text:closest(row:selected)` (the selected row containing a text), not
`text:closest(row):selected` (which asks for a selected text). A compound has at most one
`:closest`; chain more with a combinator. Like positional pseudo-classes it resolves against the
whole result set, so it is not allowed inside `:has(...)` or `:not(...)`.

## Positional pseudo-classes

`:nth(n)`, `:first` and `:last` pick one element out of a result set — like Playwright's `nth`,
not like CSS's `:nth-child` (which exists too; see [Child positions](#child-positions)). The set is **every match, in document order, of the selector up to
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
| `:visible-in(x, y, w, h)` | the element's frame overlaps the rectangle by a positive area (touching edges do not count) |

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
row:visible-in(0, 120, 800, 600)           rows at least partly inside a scrolled viewport
```

## Window scoping

`:in-window("text")` holds for elements inside (or being) a window whose title contains the
text, ignoring case — the usual first step of a query against an application with several
windows:

```text
button:in-window("Settings")       buttons of the Settings window
textfield:in-window("untitled")    fields in any window titled …Untitled…
```

It means the same as the descendant selector `window[title~="Settings"] button`, except that
the window itself also counts, and it costs one memoized walk up per element. Windows are elements whose role is
`AXWindow` (any spelling the role matching accepts).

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

Habits from CSS and Playwright are recognized: `:first-of-type`, `:nth-of-type()`,
`:contains()`, `:has-text()`, `:hidden`, `:checked`, `:focus`, `:parent`, `:viewport`, `.class`
and `::pseudo-element` each get an explanation of the equivalent here. (`:first-child`,
`:nth-child()` and friends are supported, with CSS semantics.)

`select_one` fails in two further ways.

**Nothing matched.** The error explains where the selector stopped matching and names the
element that came closest, with a selector for it (see [Explaining a selector](#explaining-a-selector)):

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

## Explaining a selector

`Selector::explain(&tree)` (or `Index::explain`) reports, for each comma-separated alternative,
how many elements each prefix matches, which compound and which test inside it empty the
result, and up to five **near misses**: the elements that came closest, what they have instead,
and a selector that picks each of them. It is the answer to "why doesn't this match?" in one
round trip:

```text
`window button[title="Sav"]` matches nothing
  `window` matches 2 elements
  `window button` matches 5 elements, but none of them match `[title="Sav"]`
  nearest misses:
    - AXButton "Save" #save @(780,650 90x30) at /1/2/10: title is "Save" — use `#save`
```

Near misses are ranked by the share of the failing compound's tests they pass (a wrong role
counts double: the right kind of control in the wrong state is a better guess than another kind
of control) and then by how similar their text is to the text asked for. Elements that pass
every test but sit in the wrong place are reported as failing `(position)`:

```text
`#sidebar #save` matches nothing
  `#sidebar` matches 1 element
  `#sidebar *` matches 7 elements, but none of them match `#save`
  nearest misses:
    - AXButton "Save" #save @(780,650 90x30) at /1/2/10: not where `#sidebar` puts it — use `#save`
```

Every part is also available as data (`Explanation`, `AlternativeReport`, `Failure`,
`NearMiss`), and `select_one`'s not-found error ends with the top near miss.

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

// The next snapshot: reuse the index (tables carry over when the shape is unchanged).
let index = index.update(&next_tree);

// Why does a selector match nothing?
println!("{}", index.explain(&"button[title=\"Sav\"]".parse()?));

// A durable handle for scripts and replays.
let locator = index.locator(&save.path).unwrap();
let again = locator.resolve(&later_tree);   // Option<Resolution> with a confidence
```

Every entry point accepts a `cu_core::Tree`, any `&Element` (to search a subtree; paths are
then relative to that element), or any type implementing `AsRef<Element>`.

A `Match` holds the `&Element` and its `ElementPath`: the child indices from the root, shown as
`/1/2/10` (`/` is the root) and serialized as `[1,2,10]`. Paths outlive the borrow — keep one,
take a fresh snapshot, and `path.resolve(&new_tree.root)` gives whatever now sits at that
position. To re-find an element by what it *is* rather than where it was, keep a selector
instead (see [Generating selectors](#generating-selectors)).

`Selector` implements `Serialize` / `Deserialize` as its canonical text, so selectors can sit in
JSON tool calls, configuration and recorded scripts. A malformed selector fails deserialization
with the full caret diagnostic. `Selector::ast()` exposes the typed syntax tree (`cu_query::ast`),
each node with its source span; `Selector::from_ast` compiles one built by hand.

`Selector`, `Index` and `Locator` are `Send + Sync`.

## Locators

Element ids go stale whenever the UI changes, and paths whenever something is inserted before
the element. A `Locator` is the durable handle: `Locator::capture(&tree, &path)` (or
`Index::locator`) records several independent descriptions of the element —

- a generated selector that matched exactly it (see [Generating selectors](#generating-selectors)),
- its identifier, raw role and label,
- its path, its frame and the roles of its ancestors —

and `locator.resolve(&fresh_tree)` (or `Index::resolve`) re-finds it by scoring every plausible
candidate against all of them: the selector's matches, elements with the same identifier, with
the same role and label, at the old path and among its siblings, and of the same role
overlapping the old frame. A `Resolution` carries the element and its path, a `confidence` in
`0.0..=1.0`, the strongest `strategy` that still held (`Selector`, `Identifier`,
`RoleAndLabel`, `Path`, `Frame`, `Similarity`) and the runner-up's confidence, so ambiguity is
visible. `Index::resolve_all` returns the ranked candidates.

| Change between capture and replay | Typical result |
| --- | --- |
| none | confidence 1.0, strategy `Selector` |
| elements inserted before it, window moved | about 0.85–0.9 (the selector still matches; path and frame no longer do) |
| label changed (renamed, localized), same place | about 0.4, strategy `Path` or `Frame`: confirm before acting |
| removed | no candidate, or a low-confidence neighbour |
| duplicated | two candidates with nearly equal confidence |

Rule of thumb: at least 0.9, act; 0.6 to 0.9, act if the action is harmless; below that, ask.
`Locator::from_selector` wraps a hand-written selector (its confidence is 1 divided by the
number of matches). Locators serialize to JSON with the selector as text; every field but
`selector` is optional when deserializing.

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

## Hostile inputs

A daemon runs selectors from agents against trees from arbitrary applications; neither may
crash it or stall it. The guarantees:

- **No recursion over the tree.** Traversal, `:has`, chain matching, indexing and all
  generation keep explicit stacks, so a million-deep tree is fine on a 256 KiB thread stack.
  (`cu_core::Element`'s own derived `Drop` and `Clone` do recurse; dropping a tree that deep
  is the caller's problem.) Recursion depth is bounded by the selector's nesting, which the
  parser limits to 32 levels and 256 compounds per chain.
- **No quadratic matching.** Every test is a pure function of the element it is applied to, so
  a run memoizes: `:has` steps label whole subtrees per scan (nested `:has` is linear per
  step), searches along descendant and subsequent-sibling links remember their outcome per
  start element once a run has walked more than a few times the tree size, `:nth-child(… of S)`
  counts run along sibling lists once, `:closest` and `:in-window` searches stop at elements an
  earlier search passed. Memo tables need dense node ids, so a plain walk that exceeds its step
  budget switches to an index mid-scan and resumes where it was. Spatial anchors are bucketed
  on a grid, so `row:below(row)` over 50,000 rows does not compare every pair.
- **No panics on any input.** Malformed selectors are errors with spans; numbers that overflow
  are rejected; NaN and infinite frames compare false and never index out of range.

`tests/hostile.rs` checks each of these (deep chains, wide lists, nested `:has`, many
anchors) under time limits; `tests/differential.rs` checks every evaluation path — walk,
index, forced memoization, walk-to-index fallback at arbitrary points, `matches`,
`Index::update` — against an independent reference evaluator on thousands of random trees and
selectors.

## Performance

Parsing and compiling a typical selector takes about 1 µs; do it once and reuse the `Selector`.

Matching goes right to left: the subject compound is tested against each candidate, and
ancestors or siblings are consulted only for elements that pass. Compilation turns each
compound into a flat test list: role names become precompiled atoms compared byte-wise against
the usual `AXRole` spelling first, text comparisons are pre-lowercased (and pre-normalised),
substring searches use SIMD (`memchr`), and tests run in order of cost over selectivity
(identifiers and rare state flags first, `:has` last). Regular expressions are prefiltered by
the literal substrings every match must contain, so `[title=~"^Save \d*77$"]` only runs the
regex engine on titles containing `Save ` and `77`. Child and next-sibling links are followed
directly; only descendant and subsequent-sibling links need a search, which reports how much
of the remaining search is futile (the scheme browsers use for CSS) and is memoized on large
inputs (see [Hostile inputs](#hostile-inputs)). Matching does not allocate per element;
results allocate one path each.

Without an index every query visits every element, about 5–15 ns per element for ordinary
tests: tens of microseconds for 10,000 elements. That is close to the cost of touching the
elements at all, which is why the index exists.

An `Index` is a flattened copy of the tree's structure (parent, sibling and subtree links),
built in one pass of a few nanoseconds per element. Lookup tables — by role, by subrole and
identifier, and by each lowercased word of title, description, value and identifier — are each
built the first time a query can use one. With them:

| Subject of the selector | Elements examined |
| --- | --- |
| `#id`, `[identifier="..."]` | those with that identifier — usually one |
| `"Label"`, `[title="..."]`, `[label="..." i]`, … (`=` on a text attribute) | those containing the rarest word of the text |
| `[subrole="..."]` | those with that subrole |
| `button`, any role | those with that role |
| anything else (`*`, `:focused`, `[title*=...]`) | all |

The narrowest applicable list wins, so `button[title="Save"]` examines the elements containing
the word `save`, not every button. Compounds further left narrow the search too: in
`#sidebar button` or `window[title="Settings"] > group row`, when the left compound has far
fewer candidates than the subject, only the subject's candidates inside those subtrees are
examined. Identifier and exact-label lookups take a few hundred nanoseconds regardless of tree
size.

`Index::update(next_snapshot)` rebuilds the structure and, when the shape is unchanged,
carries the built lookup tables over, patching the word index for just the elements whose text
changed: about 2.5 times cheaper than a fresh index with its tables.

Rules of thumb:

- One or two queries per snapshot: just call `select_*` on the tree.
- More, or any generated selectors, explanations, locators or fuzzy lookups: build an `Index`
  once per snapshot, and `update` it for the next one.
- Put the most selective test on the subject, or on a compound to its left: `#sidebar button`
  is faster than `button:in-window(...)`.
- `:has(> x)` examines children only; `:has(x)` may examine a whole subtree per candidate (but
  each element at most once per query).
- Positional, spatial and `:closest` pseudo-classes run their inner selector once per query,
  not once per element.

`cargo bench -p cu-query` measures a selection of selector shapes over synthetic 1k / 10k /
100k-element trees with and without the index, plus index updates, explanations, locators and
hostile shapes. Medians for the 10,000-element tree (about 2,440 each of rows, labels, fields
and buttons) on an Apple M5 Pro, with the workspace's release profile (fat LTO), measured while
other agents were compiling (load average 8–9 on 18 cores), so treat them as upper bounds:

| Query (10,000 elements) | Matches | Walk | Index |
| --- | ---: | ---: | ---: |
| `#id-4960` | 3 | 65 µs | 0.17 µs |
| `button[title="Save 4960"]` | 1 | 71 µs | 0.17 µs |
| `"Label 4960"` | 1 | 72 µs | 0.16 µs |
| `slider[title="nope"]` | 0 | 55 µs | 0.06 µs |
| `button:enabled`, first match only | 1 | 0.11 µs | 0.08 µs |
| `button:disabled` | 348 | 79 µs | 37 µs |
| `window group > row > button:enabled` | 2,090 | 161 µs | 151 µs |
| `text + textfield + button:has-action(AXPress)` | 2,438 | 229 µs | 208 µs |
| `textfield[description~="FIELD 4960"]` | 1 | 105 µs | 59 µs |
| `button[title=~"^Save \d*77$"]` | 24 | 134 µs | 82 µs |
| `row:has(> button:disabled)` | 348 | 207 µs | 94 µs |
| `window:last button:nth(3)` | 1 | 213 µs | 3.8 µs |
| `textfield:right-of("Label 4960")` | 3 | 177 µs | 52 µs |
| `group > row:nth-child(3) > button` | 244 | 89 µs | 55 µs |
| `row > :nth-last-child(1 of :enabled)` | 2,438 | 370 µs | 292 µs |
| `"Label 4960":closest(group)` | 1 | 207 µs | 52 µs |
| `button[x>=200][width<100]` | 2,438 | 135 µs | 107 µs |
| `button:in-window("window 0")` | 1,000 | 129 µs | 77 µs |
| `[title="save  4960" in]` | 1 | 115 µs | 100 µs |

On the same tree: building the index structure 65 µs (the lookup tables add about 1 ms the
first time they are needed, mostly the word index); updating an index whose tables are built
to a snapshot with 1% of values changed 0.4 ms, against 1.1 ms for a fresh index with tables;
`find_best("save 4960 button")` 0.6 ms (every button shares the word "save"); `selector_for`
1 µs; resolving a locator 8.5 µs; explaining a selector that matches nothing 2.1 ms (it runs a
query per test of the failing compound and generates a selector per near miss).

Compared with the first version of this crate on the same tree, walks are 1.5–3× faster
(identifier 110 → 65 µs, regex 810 → 134 µs), indexed regex matching 10× faster
(870 → 82 µs) and building an index 35× cheaper (2.3 ms → 65 µs, tables deferred).

Hostile shapes (20,000 elements) all stay linear: `slider button` on a 20,000-deep chain of
buttons 2.9 ms (it was quadratic, and a 100,000-deep chain overflowed the stack),
`button:has(button:has(slider))` on it 2.1 ms, `button:in-window("x")` 1.7 ms; on a list of
20,000 rows `slider ~ row` 1.2 ms, `row:below(row)` 0.8 ms, `row:nth-child(2n of row)` 1.0 ms.

## Grammar

```text
selector-list   = complex { "," complex }
complex         = compound { combinator compound }
combinator      = whitespace | ">" | "+" | "~"
compound        = ( role | "*" ) { part } | part { part }
part            = "#" hash-name | string | attribute | pseudo
attribute       = "[" attr-name [ operator value { flags } ] "]"
                | "[" prop-name [ cmp-operator prop-value ] "]"
attr-name       = "title" | "value" | "description" | "desc" | "identifier" | "id"
                | "role" | "subrole" | "label"
operator        = "=" | "!=" | "*=" | "^=" | "$=" | "~=" | "=~"
value           = string | identifier | number
flags           = identifier made of "i", "n" and "s"
prop-name       = "x" | "left" | "y" | "top" | "width" | "w" | "height" | "h" | "right"
                | "bottom" | "center-x" | "cx" | "center-y" | "cy" | "children"
                | "enabled" | "focused" | "selected"
cmp-operator    = "=" | "!=" | "<" | "<=" | ">" | ">="
prop-value      = number | string holding a number | "true" | "false"
pseudo          = ":" ( "enabled" | "disabled" | "focused" | "selected" | "visible"
                      | "actionable" | "first" | "last"
                      | "first-child" | "last-child" | "only-child" )
                | ":has-action(" ( identifier | string ) ")"
                | ":nth(" integer ")"
                | ":text(" ( string | identifier | number ) [ flags ] ")"
                | ":has(" relative { "," relative } ")"
                | ":not(" selector-list ")"
                | ":near(" complex [ "," number ] ")"
                | ( ":below(" | ":above(" | ":left-of(" | ":right-of(" ) selector-list ")"
                | ( ":within(" | ":visible-in(" ) number "," number "," number "," number ")"
                | ( ":nth-child(" | ":nth-last-child(" ) an-plus-b [ "of" selector-list ] ")"
                | ":closest(" selector-list ")"
                | ":in-window(" ( string | identifier | number ) ")"
relative        = [ ">" | "+" | "~" ] complex
an-plus-b       = "odd" | "even" | [ "+" | "-" ] integer
                | [ [ "+" | "-" ] [ integer ] ] "n" [ ( "+" | "-" ) integer ]   (spaces allowed)

role            = identifier
identifier      = ( letter | "_" ) { letter | digit | "_" | "-" }
hash-name       = ( letter | digit | "_" | "-" | "." ) { ... }
string          = '"' { character | escape } '"' | "'" { character | escape } "'"
escape          = "\\" | "\"" | "\'" | "\n" | "\r" | "\t" | "\u{" hex-digits "}"
number          = [ "-" ] digit { digit } [ "." digit { digit } ] [ "px" ]
```

The parts of a compound must be written without whitespace between them; the first whitespace
ends the compound and starts a descendant. Letters and digits in names are ASCII.
