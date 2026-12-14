// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

#![doc = "Runtime for loading and executing compiled message-format catalogs."]
//!
//! # Quick Start
//!
//! Binary wire layout for catalogs is documented in `spec/catalog-binary-format.md`
//! at the workspace root.
//!
//! Runtime/compiler error contracts are summarized in `docs/error-model.md`
//! at the workspace root.
//! VM execution invariants are documented in `docs/runtime-vm-semantics.md`
//! at the workspace root.
//!
//! Catalogs are expected to come from the compiler or prebuilt assets. The
//! examples below assume you already loaded a compiled catalog.
//!
//! ```rust,no_run
//! use message_format::runtime::{
//!     Catalog, FormatError, FormatOption, FormatSink, Formatter, MessageArgs, NoopHost,
//! };
//!
//! struct StringSink<'a>(&'a mut String);
//!
//! impl message_format::runtime::FormatSink for StringSink<'_> {
//!     fn literal(&mut self, s: &str) {
//!         self.0.push_str(s);
//!     }
//!
//!     fn expression(&mut self, s: &str) {
//!         self.0.push_str(s);
//!     }
//!
//!     fn markup_open(
//!         &mut self,
//!         _name: &str,
//!         _options: &[FormatOption<'_>],
//!     ) {}
//!
//!     fn markup_close(
//!         &mut self,
//!         _name: &str,
//!         _options: &[FormatOption<'_>],
//!     ) {}
//! }
//!
//! # fn render(catalog: &Catalog) -> Result<String, FormatError> {
//! let mut formatter = Formatter::new(catalog, NoopHost)?;
//! let message = formatter.resolve("main")?;
//! let mut args = MessageArgs::new(catalog);
//! args.insert("name", "Ada")
//!     .expect("catalog defines `name`");
//! let mut out = String::new();
//! let mut sink = StringSink(&mut out);
//! formatter.format_to(message, &args, &mut sink, None)?;
//! # Ok(out)
//! # }
//! ```
//!
//! # Structured Output and Markup
//!
//! [`Formatter::format_to`] is the advanced runtime entry point. It streams
//! events into a [`FormatSink`]. For structured output, return `true` from
//! [`FormatSink::wants_structured_output`] and inspect [`FormattedValue::fields`]
//! in [`FormatSink::formatted_value`]. Use [`FormatFieldKind`] to distinguish
//! localized digits, signs, date components and other fields.
//! Override [`FormatSink::formatted_number`] to choose per number whether
//! to read metadata, write text directly or inspect individual fields.
//!
//! The basic callbacks handle
//!
//! - literal text copied directly from the pattern
//! - expression text produced by variables, literals, and function results
//! - markup open tags with resolved options
//! - markup close tags with resolved options
//!
//! Plain string-oriented helpers can ignore markup entirely, but sinks that
//! build rich output should preserve the `markup_open` / `markup_close` events.
//! Self-closing markup is represented as an immediate open event followed by a
//! close event with the same name and options.
//!
//! Markup option values arrive as already-resolved display text via
//! [`FormatOption`]. Option keys are interned catalog strings and option values
//! are resolved from literals or variables before delivery to the sink.
//!
//! Glossary:
//!
//! - sink: a caller-provided receiver for literal text, expression text, and markup events
//! - markup event: one `markup_open` or `markup_close` callback with resolved options
//! - resolved option: a key/value pair where the value is already formatted for display
//!
//! ```rust,no_run
//! use message_format::runtime::{
//!     Catalog, FormatError, FormatOption, FormatSink, Formatter, MessageArgs, NoopHost,
//! };
//!
//! #[derive(Debug, PartialEq, Eq)]
//! enum Event {
//!     Literal(String),
//!     Expression(String),
//!     Open(String, Vec<(String, String)>),
//!     Close(String, Vec<(String, String)>),
//! }
//!
//! #[derive(Default)]
//! struct CollectingSink {
//!     events: Vec<Event>,
//! }
//!
//! impl FormatSink for CollectingSink {
//!     fn literal(&mut self, s: &str) {
//!         self.events.push(Event::Literal(s.to_string()));
//!     }
//!
//!     fn expression(&mut self, s: &str) {
//!         self.events.push(Event::Expression(s.to_string()));
//!     }
//!
//!     fn markup_open(&mut self, name: &str, options: &[FormatOption<'_>]) {
//!         self.events.push(Event::Open(
//!             name.to_string(),
//!             options
//!                 .iter()
//!                 .map(|option| (option.key.to_string(), option.value.to_string()))
//!                 .collect(),
//!         ));
//!     }
//!
//!     fn markup_close(&mut self, name: &str, options: &[FormatOption<'_>]) {
//!         self.events.push(Event::Close(
//!             name.to_string(),
//!             options
//!                 .iter()
//!                 .map(|option| (option.key.to_string(), option.value.to_string()))
//!                 .collect(),
//!         ));
//!     }
//! }
//!
//! # fn collect(catalog: &Catalog) -> Result<Vec<Event>, FormatError> {
//! let mut formatter = Formatter::new(catalog, NoopHost)?;
//! let message = formatter.resolve("main")?;
//! let mut args = MessageArgs::new(catalog);
//! args.insert("url", "https://example.com")
//!     .expect("catalog defines `url`");
//! let mut sink = CollectingSink::default();
//! let mut errors = vec![];
//! formatter.format_to(message, &args, &mut sink, Some(&mut errors))?;
//! assert!(errors.is_empty());
//! # Ok(sink.events)
//! # }
//! ```
//!
//! # Error Model
//!
//! - [`CatalogError`] is returned when catalog bytes are invalid or unsupported.
//! - [`FormatError`] is returned while resolving/formatting messages.
//! - [`HostCallError`] constrains host callbacks to unknown-function failures or
//!   typed [`MessageFunctionError`] values.
//! - [`Host::call`], [`Host::call_select`], and [`Host::project_select`] can report a
//!   recoverable function diagnostic while still returning a value.
//! - [`Host::format_default_to`] lets hosts stream default interpolation output
//!   when constructing a temporary owned string would be unnecessary.
//! - [`MessageFunctionError`] carries spec-shaped function error categories, with
//!   structured sub-enums for unsupported operations and implementation-defined
//!   host failures.
//! - [`FormatError::Decode`] wraps [`CatalogError`] values when decode errors
//!   surface through formatting APIs.
//!
//! # Schema Ownership
//!
//! The runtime owns the executable catalog schema in [`schema`]. The compiler
//! targets that shared schema when emitting binary catalogs, and the runtime
//! verifier/VM interpret the same schema when loading and executing them.
//!
//! # Migration
//!
//! Function callbacks now receive [`FunctionOptions`] instead of an option
//! slice. Use `iter` or `get` for resolved values and `was_dynamic` or
//! `was_unresolved` for variable provenance. [`HostFn`] closures use the same
//! view. Literal options remain in the catalog's function entry. Recompile
//! catalogs to enable recovery for missing input variables used as options.
//!
//! Host implementations must accept the `on_error` callback on `call` and
//! `call_select`. With ICU4X enabled, numeric built-ins return a resolved
//! numeric value internally; callers that inspect host results should render
//! values through [`Host::format_default`], or inspect the exact value with
//! the `ResolvedNumber::text` accessor. Exhaustive `Value` matches should
//! handle the numeric, resolved-test-selector, and fallback variants. Offset arithmetic can report
//! [`UnsupportedOperation::NumericMagnitude`] when checked storage limits
//! are exceeded.
//!
//! Resolved strings, numbers and formatted values retain direction across
//! annotations. Their `text` accessors exclude isolation controls added by
//! `u:dir`. Render with [`Host::format_default`] to include those controls or
//! [`Host::format_default_to`] to receive them as [`FormatSink::bidi_isolation`]
//! events alongside the formatted value.
//!
//! Catalog loading now rejects local loads without prior initialization on
//! every reachable path, and stores that skip a local slot. Exhaustive
//! [`CatalogError`] matches must handle [`CatalogError::InvalidLocalSlot`].
//!
//! Recompile catalogs to use eager string declarations and the separate
//! `CheckSelector`/`SelectLocal` instructions. Structured compiler inputs gain
//! `Part::CheckSelector` and `SelectorExpr::CheckedLocal`; exhaustive semantic
//! matches must handle these variants. The check belongs before dispatch,
//! once per source selector, including repeated uses of the same local.

pub use builtin::BuiltinHost;
pub use builtin::BuiltinHostCatalogIndex;
pub use builtin::FormattedNumber;
pub(crate) use builtin::fallback_locales;
pub use builtin::locale_fallback_candidates;
pub use catalog::Catalog;
pub use error::{
    CatalogError, FormatError, HostCallError, ImplementationFailure, MessageFunctionError, Trap,
    UnsupportedOperation,
};
pub use formatter::{Formatter, MultiFormatter, MultiMessageHandle};
pub use schema::{FuncEntry, MessageEntry, Opcode};
#[cfg(any(test, feature = "conformance"))]
pub use value::ResolvedSelect;
pub use value::{ArgNameError, Args, MessageArgs, OwnedValue, ResolvedString, StrId, Value};
pub use value::{ResolvedFormatted, ResolvedNumber};
pub use vm::{
    DiagnosticsSink, ExpressionWriter, FormatDirection, FormatField, FormatFieldKind, FormatOption,
    FormatSink, FormattedValue, FormattedValueKind, FunctionOptions, Host, HostFn, MarkupKind,
    MessageHandle, NoopHost,
};

/// Catalog decoding and verification.
pub mod catalog;

/// Shared executable catalog schema used by both compiler and runtime.
pub mod schema;

/// Runtime errors.
mod error;

/// High-level formatting wrappers.
mod formatter;

/// Runtime value model and argument adapters.
mod value;

/// Bytecode execution engine.
pub mod vm;

/// ICU4X-backed built-in host functions.
mod builtin;
