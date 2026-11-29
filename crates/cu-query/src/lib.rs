//! Selector language for finding accessibility elements — what CSS selectors and Playwright
//! locators are for the DOM, for [`cu_core::Element`] trees.
//!
//! ```
//! use cu_core::mock::MockComputer;
//! use cu_core::{Accessibility, TreeOptions};
//! use cu_query::{find_best, select_one, selector_for, Index, Selector};
//!
//! let tree = MockComputer::new().tree(&TreeOptions::default()).unwrap();
//!
//! // One-off queries parse the selector and walk the tree.
//! let ok = select_one(&tree, r#"window[title~="mock"] button[title="OK"]:enabled"#).unwrap();
//! assert_eq!(ok.element.title.as_deref(), Some("OK"));
//!
//! // Results carry an index path that can be stored and re-resolved later.
//! assert_eq!(ok.path.to_string(), "/0/1");
//! assert!(std::ptr::eq(ok.path.resolve(&tree.root).unwrap(), ok.element));
//!
//! // For many queries against one snapshot, parse selectors once and build an index.
//! let index = Index::new(&tree);
//! let field: Selector = "textfield:above(button)".parse().unwrap();
//! assert_eq!(index.select_all(&field).len(), 1);
//!
//! // Loose descriptions are ranked rather than matched.
//! assert_eq!(find_best(&tree, "ok button")[0].element.title.as_deref(), Some("OK"));
//!
//! // And any element can be turned back into a selector that finds exactly it.
//! assert_eq!(selector_for(&tree, &ok.path).unwrap().to_string(), r#"button[title="OK"]"#);
//!
//! // A selector that matches nothing explains itself, naming the closest elements.
//! let typo: Selector = r#"button[title="Ok"]"#.parse().unwrap();
//! let why = index.explain(&typo);
//! assert_eq!(why.alternatives[0].near_misses[0].actual, [r#"title is "OK""#]);
//!
//! // A locator re-finds an element in later snapshots, with a confidence.
//! let locator = index.locator(&ok.path).unwrap();
//! assert!(locator.resolve(&tree).unwrap().confidence > 0.95);
//! ```
//!
//! The language is documented in `SELECTORS.md` next to this crate's manifest. In brief:
//! role names (`button`, `AXButton`, aliases like `input`), `*`, `#identifier`, `"Label"`,
//! attribute tests (`[title^="Sa"]`, `[title="don't save" in]`), properties (`[width>100]`,
//! `[enabled=false]`), pseudo-classes (`:enabled`, `:has(...)`, `:nth(2)`, `:nth-child(2n+1)`,
//! `:closest(row)`, `:in-window("Settings")`, `:below(...)`, `:visible-in(x, y, w, h)`), the
//! combinators ` `, `>`, `+`, `~`, and `,` for alternatives.
//!
//! Matching never recurses over the tree and memoizes per element, so hostile trees (a million
//! levels deep) and hostile selectors (nested `:has`, long sibling chains, spatial tests over
//! every element) stay linear and cannot overflow the stack.
//!
//! Everything here is pure computation over snapshots: no platform calls, no I/O.

pub mod ast;
mod error;
mod eval;
mod explain;
mod fuzzy;
mod generate;
mod index;
mod lexer;
mod literal;
mod locator;
mod parser;
mod path;
mod program;
mod roles;
mod selector;
mod spatial;
mod text;

pub use error::{CandidateSummary, ParseError, QueryError, Span};
#[doc(hidden)]
pub use eval::set_memo_threshold_for_tests;
pub use explain::{AlternativeReport, Explanation, Failure, NearMiss, StepReport};
pub use fuzzy::{find_best, find_best_with, Candidate, FuzzyOptions};
pub use generate::selector_for;
pub use index::Index;
pub use locator::{Locator, Resolution, Strategy};
pub use parser::parse;
pub use path::{AsRoot, ElementPath, Match};
pub use selector::{describe, matches, select_all, select_first, select_one, Selector};
