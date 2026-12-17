// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Supply custom functions or run verified messages without ICU.
//!
//! For localized application messages, start with [`Catalog`](crate::Catalog). Use
//! [`Program`] here when the [`Host`] controls function behavior and locale
//! policy. If you already loaded translations with [`include_catalogs!`](crate::include_catalogs!),
//! borrow [`Catalog::program`](crate::Catalog::program) from the selected catalog. The executor
//! searches only the programs you supply, in order. It does not inherit a
//! catalog set's locale fallback or per-translation plural rules.
//!
//! Use [`HostFn`] for a simple callback or implement [`Host`] to build a
//! function index once per program. [`NoopHost`] supports plain interpolation.
//! Bind the host to one program with [`Executor::new`] or search several in
//! priority order with [`Executor::from_catalogs`].
//!
//! ```
//! # #[cfg(feature = "compile")]
//! # {
//! use message_format::host::{Executor, HostFn, Program, Value};
//!
//! let program = Program::compile_str("Status: {:app:status}")?;
//! let host = HostFn(|_, _, _| Ok(Value::from("ready")));
//! let mut executor = Executor::new(&program, host)?;
//! let message = executor.resolve("main")?;
//! let mut text = String::new();
//! let mut errors = Vec::new();
//! executor.stream_to(message, &[], &mut text, Some(&mut errors))?;
//! assert!(errors.is_empty());
//! assert!(text.contains("ready"));
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! ## Combining custom and built-in functions
//!
//! The [custom host example](https://github.com/forest-rs/message-format/blob/main/wind_tunnel/examples/custom_host.rs)
//! implements `:app:ticket` alongside `:number`. It looks up the function name
//! with [`Program::func`] and [`Program::string`], delegates other calls to
//! `BuiltinHost` (`icu`), and collects diagnostics for invalid ticket IDs.
//! Run it with `cargo run -p wind_tunnel --example custom_host`.
//!
//! Delegate both [`Host::call`] and [`Host::format_default_to`]. The former
//! resolves a number and the latter renders it with locale-specific digits
//! and grouping. For built-in selectors, also forward [`Host::call_select`]
//! and [`Host::project_select`].
//!
//! Argument and function IDs belong to one program. Use [`Executor::args_for`]
//! with the resolved [`MessageHandle`] to bind arguments in the right pool.
//! [`FunctionOptions::get`] reads a resolved option and
//! [`FunctionOptions::was_unresolved`] distinguishes an unresolved variable.
//! Callbacks may borrow input text but must return an [`OwnedValue`].
//!
//! [`Executor::stream_to`] sends events to a [`parts::FormatSink`](crate::parts::FormatSink).
//! Pass a diagnostics sink to keep recoverable errors alongside the output.
//! A fatal [`FormatError`](crate::FormatError) stops execution.

#[cfg(any(test, feature = "conformance"))]
#[doc(inline)]
pub use crate::runtime::ResolvedSelect;
#[doc(inline)]
pub use crate::runtime::{
    ArgNameError, Args, Executor, FunctionOptions, Host, HostCallError, HostFn,
    ImplementationFailure, MessageArgs, MessageHandle, NoopHost, OwnedValue, Program,
    ResolvedFormatted, ResolvedNumber, ResolvedString, StrId, Trap, Value, vm::FunctionOptionsIter,
};
#[cfg(feature = "icu")]
#[doc(inline)]
pub use crate::runtime::{BuiltinHost, BuiltinHostCatalogIndex};

pub mod bytecode {
    //! Inspect a [`super::Program`] or assemble catalog bytes for tooling.
    //!
    //! Use [`decode`] on [`super::Program::code`] at the entry point in a
    //! [`MessageEntry`]. Load assembled bytes through [`super::Program::from_vec`]
    //! to verify them before execution.

    #[doc(inline)]
    pub use crate::runtime::{
        catalog::{build_catalog, build_catalog_with_funcs, sort_messages},
        schema::{Decoded, FlowKind, FuncEntry, MessageEntry, Opcode, decode},
    };
}
