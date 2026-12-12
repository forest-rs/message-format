// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::string::String;

use icu_locale_core::Locale;

use crate::{MessageArgs, runtime};

/// Reusable formatter that resolves messages across one or more catalogs.
///
/// When multiple catalogs are provided, messages are resolved by searching
/// catalogs in the order they were given. This enables message-level fallback:
/// if a message is missing from the primary catalog, it can be found in a
/// secondary one without duplicating messages at compile time.
///
/// Arguments are automatically resolved against the catalog that owns the
/// matched message, so string-pool ids stay consistent.
#[derive(Debug)]
pub struct MessageFormatter<'a> {
    inner: runtime::MultiFormatter<'a, alloc::boxed::Box<runtime::BuiltinHost>>,
}

impl<'a> MessageFormatter<'a> {
    pub(crate) fn new(
        catalogs: impl IntoIterator<Item = &'a runtime::Catalog>,
        candidates: &[Locale],
    ) -> Result<Self, runtime::FormatError> {
        let mut last_err = None;
        for candidate in candidates {
            match runtime::BuiltinHost::new(candidate) {
                Ok(host) => {
                    return Ok(Self {
                        inner: runtime::MultiFormatter::new(catalogs, host.into())?,
                    });
                }
                Err(err) => last_err = Some(err),
            }
        }
        Err(last_err.unwrap_or(runtime::FormatError::Trap(runtime::Trap::UnsupportedLocale)))
    }

    /// Set the maximum number of VM instructions per format operation.
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.inner.set_fuel(fuel);
    }

    /// Resolve a message id to a reusable handle.
    ///
    /// Searches catalogs in the order they were provided and returns a handle
    /// to the first catalog that contains the message. Reuse the returned
    /// handle across repeated formatting calls to avoid per-call lookup.
    /// Use it only with the formatter that returned it. Handles store a
    /// catalog slot and entry point and cannot detect a different formatter.
    pub fn resolve(
        &self,
        message_id: &str,
    ) -> Result<runtime::MultiMessageHandle, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        self.inner.resolve(message_id)
    }

    /// Format one message from a previously resolved handle.
    ///
    /// Arguments are resolved against the catalog that owns the matched
    /// message. Recoverable diagnostics from fallback rendering are ignored
    /// in this convenience API. Markup is flattened away; use
    /// [`Self::format_to`] for structured output.
    pub fn format(
        &mut self,
        message: runtime::MultiMessageHandle,
        args: &MessageArgs,
    ) -> Result<String, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let mut out = String::new();
        self.format_to(message, args, &mut out, None)?;
        Ok(out)
    }

    /// Append a resolved message to a [`String`] or stream it to a
    /// [`FormatSink`](runtime::FormatSink) that preserves markup.
    ///
    /// Use a handle from [`Self::resolve`] on this formatter. Names are
    /// bound against the catalog that supplies the message, including when
    /// the message comes from a fallback locale.
    ///
    /// Missing arguments and other recoverable errors can produce fallback
    /// text and `Ok(())`. Supply a `Vec<FormatError>` or a custom
    /// [`DiagnosticsSink`](runtime::DiagnosticsSink) to inspect them.
    /// Passing `None` discards these diagnostics. Neither sink is cleared.
    ///
    /// # Errors
    ///
    /// A fatal execution error stops formatting. Events already delivered
    /// to either sink remain visible, so discard partial output before retrying.
    ///
    /// # Example
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, MessageArgs, runtime::FormatError};
    ///
    /// let catalog = Catalog::compile_str("Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter_for_locale(&"en".parse().unwrap()).unwrap();
    /// let message = fmt.resolve("main").unwrap();
    /// let mut args = MessageArgs::new();
    /// let mut out = String::new();
    /// let mut errors = Vec::new();
    ///
    /// fmt.format_to(message, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello {$name}!");
    /// assert!(matches!(errors.as_slice(), [FormatError::MissingArg(name)] if name == "name"));
    ///
    /// args.insert("name", "Ada");
    /// out.clear();
    /// errors.clear();
    /// fmt.format_to(message, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello Ada!");
    /// assert!(errors.is_empty());
    /// # }
    /// ```
    pub fn format_to<S: runtime::FormatSink + ?Sized>(
        &mut self,
        message: runtime::MultiMessageHandle,
        args: &MessageArgs,
        sink: &mut S,
        diagnostics: Option<&mut dyn runtime::DiagnosticsSink>,
    ) -> Result<(), runtime::FormatError> {
        let catalog = self.inner.catalog_for(message)?;
        let resolved = args.resolve(catalog);
        self.inner.format_to(message, &resolved, sink, diagnostics)
    }

    /// Format one message by id.
    ///
    /// Recoverable diagnostics from fallback rendering are ignored in this
    /// convenience API. Markup is flattened away; use
    /// [`Self::format_to`] for structured output.
    pub fn format_by_id(
        &mut self,
        message_id: &str,
        args: &MessageArgs,
    ) -> Result<String, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let message = self.resolve(message_id)?;
        self.format(message, args)
    }
}
