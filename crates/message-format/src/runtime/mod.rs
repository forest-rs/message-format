// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Custom hosts, catalog inspection and bytecode execution.
//!
//! For ordinary formatting use `message_format::Catalog` and the crate-root
//! `Formatter`. Use this module to implement [`Host`] or provide your own
//! functions. Here [`Formatter`] binds one catalog to a host, and
//! [`MessageArgs`] binds arguments to that specific catalog.
//!
//! # Run a catalog with a host
//!
//! Use a `String` sink for plain text. A formatter binds its host and
//! argument IDs to one verified catalog. Reuse them across calls.
//! This example expects a message called `main` with a `name` argument.
//!
//! ```rust,no_run
//! use message_format::runtime::{Catalog, FormatError, Formatter, MessageArgs, NoopHost};
//!
//! # fn render(catalog: &Catalog) -> Result<String, FormatError> {
//! let mut formatter = Formatter::new(catalog, NoopHost)?;
//! let message = formatter.resolve("main")?;
//! let mut args = MessageArgs::new(catalog);
//! args.insert("name", "Ada")
//!     .expect("catalog defines `name`");
//! let mut out = String::new();
//! formatter.format_to(message, &args, &mut out, None)?;
//! # Ok(out)
//! # }
//! ```
//!
//! See the [catalog format](https://github.com/forest-rs/message-format/blob/main/spec/catalog-binary-format.md),
//! [error model](https://github.com/forest-rs/message-format/blob/main/docs/error-model.md)
//! and [VM semantics](https://github.com/forest-rs/message-format/blob/main/docs/runtime-vm-semantics.md)
//! for details of loading, validation and execution.
//!
//! # Structured Output and Markup
//!
//! [`Formatter::format_to`] is the advanced runtime entry point. It streams
//! events into a [`FormatSink`]. For structured output, return `true` from
//! [`FormatSink::wants_structured_output`] and inspect [`FormattedValue::fields`]
//! in [`FormatSink::formatted_value`]. Use [`FormatFieldKind`] to distinguish
//! localized digits, signs, date components and other fields.
//! Override `FormatSink::formatted_number` to choose per number whether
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
//! [`FormatOption`] values are display text and may borrow from the caller.
//! Read them during the callback and copy only what you need to keep.
//! Override [`FormatSink::markup`] to distinguish standalone tags and
//! receive the resolved `u:id` directly.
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
//! # Host values
//!
//! Use [`FunctionOptions::get`] for resolved options and
//! [`FunctionOptions::was_unresolved`] to check variable provenance.
//! [`ResolvedNumber::text`] returns the exact number before localization.
//! Render values with [`Host::format_default_to`] to receive isolation
//! controls as [`FormatSink::bidi_isolation`] events.

#[cfg(feature = "icu")]
pub(crate) use builtin::fallback_locales;
#[cfg(feature = "icu")]
pub use builtin::{
    BuiltinHost, BuiltinHostCatalogIndex, FormattedNumber, locale_fallback_candidates,
};
mod inline;
pub use catalog::Catalog;
pub use error::{
    CatalogError, FormatError, HostCallError, ImplementationFailure, MessageFunctionError, Trap,
    UnsupportedOperation,
};
#[cfg(feature = "icu")]
pub(crate) use formatter::IndexedCatalog;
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
#[cfg(feature = "icu")]
mod builtin;
