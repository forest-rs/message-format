// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Compile MF2 source to portable catalog bytes.
//!
//! Use [`compile_str`] for one message or [`CatalogBuilder`] for named messages.
//! The compiler works independently of the formatting features enabled in
//! the application. A build script can enable just `compile` and `std`.
//!
//! ```
//! use message_format::compiler::{CatalogBuilder, ResourceInput, SourceKind};
//!
//! let input = ResourceInput::new("labels", SourceKind::Generated)
//!     .message("cart.title", "Shopping cart")
//!     .message("cart.welcome", "Welcome, {$name}!");
//! let mut builder = CatalogBuilder::new();
//! builder.add_resource_input(input)?;
//! let bytes = builder.compile_bytes()?;
//! # assert!(message_format::Catalog::from_vec(message_format::locale!("en"), bytes)?.contains("cart.title"));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! The JSON and TOML adapters produce [`ResourceInput`] with source locations.
//! Check translations with [`CatalogBuilder::check_inputs`] for exact parity
//! or [`CatalogBuilder::unexpected_arguments`] for partial translations.
//! Use [`RustMessages`] to generate typed methods before consuming the
//! builders with `write_catalogs` (requires `std`).
//!
//! # Error Model
//!
//! The compiler reports failures as [`CompileError`]. Most parse/lowering
//! variants include line/column plus optional `expected`/`found` details.
//!
//! For a detailed cross-module error model, see
//! `docs/error-model.md` at the workspace root.
//!
//! ## Diagnostic Rendering
//!
//! [`CompileError::render_with_source`] can render a snippet with a caret:
//!
//! ```rust
//! use message_format::compiler::compile_str;
//!
//! let err = compile_str("{ $name : }").expect_err("must fail");
//! let rendered = err.render_with_source("{ $name : }");
//! assert!(rendered.contains("error:"));
//! assert!(rendered.contains("^"));
//! ```
//!
//! ## Structured Inputs
//!
//! Non-text producers can build compiler-semantic messages directly and
//! compile them through [`CatalogBuilder`]:
//!
//! ```rust
//! use message_format::compiler::{CatalogBuilder, SourceKind, SourceSpan};
//! use message_format::compiler::semantic::{Message, SelectExpr, SelectorExpr, Part};
//!
//! let mut builder = CatalogBuilder::new();
//! let source_id = builder
//!     .register_source("generated", SourceKind::Generated)
//!     .expect("source id");
//! builder.add_message(
//!     Message::builder("main")
//!         .origin(SourceSpan {
//!             source_id,
//!             byte_start: 0,
//!             byte_end: 32,
//!             line: Some(1),
//!             column: Some(1),
//!         })
//!         .select(
//!             SelectExpr::builder(SelectorExpr::var("kind"))
//!                 .arm("formal", vec![Part::text("Good evening")])
//!                 .default(vec![Part::text("Hi")])
//!                 .build(),
//!         )
//!         .build(),
//! )
//! .expect("message");
//! let compiled = builder.compile().into_result().expect("compiled");
//! assert!(!compiled.bytes.is_empty());
//! ```
//!
//! ## Function Manifests
//!
//! Function manifests let the compiler validate custom function names, call
//! sites, operands, and option shapes without linking executable host code.
//! They are TOML files consumed today by the compiler and CLI for validation.
//!
//! ```toml
//! [functions."app:link"]
//! format = true
//! operand = "string"
//!
//! [functions."app:link".options.href]
//! value = "either"
//! required = true
//! ```
//!
//! ## Executable Schema Ownership
//!
//! The compiler owns source parsing, semantic analysis, lowering, and catalog
//! emission. The executable catalog schema it targets lives in
//! [`host::bytecode`](crate::host::bytecode), which is also used by the runtime
//! verifier and VM.

pub use compile::{
    BuildError, BuildErrorContext, CatalogBuilder, CompileError, CompileInput, CompileOptions,
    CompileReport, CompiledCatalog, DiagnosticContext, DiagnosticSeverity, InputMismatch,
    LiteralDeduplication, LiteralStats, MessageSource, SourceMap, UnexpectedArgument, compile,
    compile_inputs, compile_inputs_with_manifest, compile_resources,
    compile_resources_with_manifest, compile_str, compile_with_manifest,
};
pub use emit::{escape_fragment, escape_text};
pub use manifest::{
    FunctionManifest, FunctionOperandKind, FunctionOptionSchema, FunctionOptionValueKind,
    FunctionSchema, FunctionSelectorKeyKind, ManifestParseError,
};
pub use resource::{MessageResource, ResourceInput, ResourceSpan};
pub use rust::{RustMessageError, RustMessages};
pub use semantic::{DetachedSourceSpan, SourceId, SourceInfo, SourceKind, SourceSpan};

mod compile;
#[cfg(feature = "std")]
mod embed;
mod emit;
#[cfg(feature = "std")]
pub use embed::write_catalogs;
mod manifest;
mod resource;
mod rust;

/// Semantic representation used between frontend analysis and bytecode lowering.
pub mod semantic;

/// Legacy alias for the compiler semantic representation.
pub mod ir;

mod syntax;

#[cfg(test)]
mod test_support;
