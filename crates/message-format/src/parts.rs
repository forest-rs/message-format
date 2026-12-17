// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Render rich text, inspect localized fields and collect diagnostics.
//!
//! Implement [`FormatSink`] to receive events in display order. A `String`
//! already implements the trait if you only need text and diagnostics.
#![cfg_attr(
    feature = "icu",
    doc = "Pass the sink to [`Formatter::stream_to`](crate::Formatter::stream_to) or [`PreparedMessage::stream_to`](crate::PreparedMessage::stream_to)."
)]
//!
//! - **Rich text** — Handle literals and expressions separately. Override
//!   [`FormatSink::markup`] to distinguish paired and standalone tags and
//!   read their resolved [options](FormatOption).
//! - **Styled values** — Return `true` from [`FormatSink::wants_structured_output`].
//!   Each [`FormattedValue`] carries the complete expression text. Its
//!   [fields](FormattedValue::fields) let you style digits, currency symbols
//!   or date components. See [`FormatField`] for a working example.
//! - **Diagnostics** — Streaming keeps placeholders for recoverable errors.
//!   Pass a `Vec<FormatError>` or implement [`DiagnosticsSink`] to record them.
//!   Fatal errors can leave partial output in the sink.
//!
//! Event data can borrow temporary storage. Copy only what you need to keep.

#[cfg(feature = "icu")]
#[doc(inline)]
pub use crate::runtime::FormattedNumber;
#[doc(inline)]
pub use crate::runtime::{
    DiagnosticsSink, ExpressionWriter, FormatDirection, FormatField, FormatFieldKind, FormatOption,
    FormatSink, FormattedValue, FormattedValueKind, MarkupKind,
};
