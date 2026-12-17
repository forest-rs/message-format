// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shared verifier, host implementation and execution machinery.

#[cfg(feature = "icu")]
pub(crate) use builtin::fallback_locales;
#[cfg(feature = "icu")]
pub use builtin::{
    BuiltinHost, BuiltinHostCatalogIndex, FormattedNumber, locale_fallback_candidates,
};
mod inline;
pub use catalog::Program;
pub use error::{
    CatalogError, FormatError, HostCallError, ImplementationFailure, MessageFunctionError, Trap,
    UnsupportedOperation,
};
#[cfg(feature = "icu")]
pub(crate) use formatter::{Engine, IndexedCatalog};
pub use formatter::{Executor, MessageHandle};
#[cfg(any(test, feature = "conformance"))]
pub use value::ResolvedSelect;
pub use value::{ArgNameError, Args, MessageArgs, OwnedValue, ResolvedString, StrId, Value};
pub use value::{ResolvedFormatted, ResolvedNumber};
pub use vm::{
    DiagnosticsSink, ExpressionWriter, FormatDirection, FormatField, FormatFieldKind, FormatOption,
    FormatSink, FormattedValue, FormattedValueKind, FunctionOptions, Host, HostFn, MarkupKind,
    NoopHost,
};

/// Catalog decoding and verification.
pub(crate) mod catalog;

/// Shared executable catalog schema used by both compiler and runtime.
pub(crate) mod schema;

/// Runtime errors.
mod error;

/// High-level formatting wrappers.
mod formatter;

/// Runtime value model and argument adapters.
mod value;

/// Bytecode execution engine.
pub(crate) mod vm;

/// ICU4X-backed built-in host functions.
#[cfg(feature = "icu")]
mod builtin;
