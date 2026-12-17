// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{string::String, vec::Vec};

use icu_locale_core::Locale;

use crate::{Catalog, DiagnosticsSink, FormatError, FormatSink, MessageArgs, Value, runtime};

mod prepared;
pub use prepared::PreparedMessage;

#[derive(Default)]
struct FirstDiagnostic(Option<FormatError>);

impl DiagnosticsSink for FirstDiagnostic {
    fn record(&mut self, error: FormatError) {
        self.0.get_or_insert(error);
    }
}

fn strict_text(
    render: impl FnOnce(&mut String, &mut FirstDiagnostic) -> Result<(), FormatError>,
) -> Result<String, FormatError> {
    let mut out = String::new();
    let mut first = FirstDiagnostic::default();
    render(&mut out, &mut first)?;
    first.0.map_or(Ok(out), Err)
}

/// A message selected by [`Formatter::resolve`], borrowing the matched catalog.
///
/// The formatter remains available for other lookups. Reuse this binding with
/// the original formatter. If its slot refers to a different catalog, formatting
/// returns [`runtime::Trap::InvalidCatalogIndex`] before emitting output.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedMessage<'a> {
    catalog: &'a Catalog,
    handle: runtime::MultiMessageHandle,
}

impl ResolvedMessage<'_> {
    fn checked_handle(
        self,
        formatter: &Formatter<'_>,
    ) -> Result<runtime::MultiMessageHandle, FormatError> {
        let catalog = formatter.inner.catalog_for(self.handle)?;
        if !core::ptr::eq(self.catalog, catalog) {
            return Err(FormatError::Trap(runtime::Trap::InvalidCatalogIndex));
        }
        Ok(self.handle)
    }
}

/// Reusable formatter that resolves messages across one or more catalogs.
///
/// When multiple catalogs are provided, messages are resolved by searching
/// catalogs in the order they were given. This enables message-level fallback:
/// if a message is missing from the primary catalog, it can be found in a
/// secondary one without duplicating messages at compile time.
///
/// Arguments are automatically resolved against the catalog that owns the
/// matched message, so string-pool ids stay consistent.
///
/// Enable the `sync` feature for `Send + Sync`. Formatting still requires
/// exclusive access. Each thread can borrow the same [`Catalog`] without
/// enabling this feature if it constructs its own formatter.
#[derive(Debug)]
pub struct Formatter<'a> {
    inner: runtime::MultiFormatter<'a, alloc::boxed::Box<runtime::BuiltinHost>>,
}

impl<'a> Formatter<'a> {
    /// Borrow decoded catalogs for one requested locale.
    ///
    /// During construction, `lookup` receives each locale in CLDR fallback
    /// order, including `und`. Return `None` to skip a locale. Each message
    /// uses the first catalog containing its ID. If supplied, `fallback` is
    /// searched last unless lookup already returned that same catalog.
    ///
    /// Only the catalogs are borrowed. Reuse the formatter across calls.
    /// Numbers and dates follow the requested locale's fallback chain even
    /// when a message comes from the application's fallback catalog.
    /// Use [`crate::CatalogSet::formatter`] for the usual source fallback.
    ///
    /// # Errors
    ///
    /// Returns [`runtime::Trap::MissingLocaleCatalog`] inside
    /// [`FormatError::Trap`] if no catalog is available. Host
    /// creation and catalog indexing errors are propagated.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, Locale, MessageArgs, Formatter};
    ///
    /// let fr: Locale = "fr".parse().unwrap();
    /// let french = Catalog::compile_str("Bonjour !").unwrap();
    /// let source = Catalog::compile_str("Hello!").unwrap();
    /// let mut fmt = Formatter::from_lookup(
    ///     &"fr-CA".parse().unwrap(),
    ///     |tag| (*tag == fr).then_some(&french),
    ///     Some(&source),
    /// ).unwrap();
    /// assert_eq!(fmt.format_by_id("main", &MessageArgs::new()).unwrap(), "Bonjour !");
    /// # }
    /// ```
    pub fn from_lookup(
        locale: &Locale,
        mut lookup: impl FnMut(&Locale) -> Option<&'a Catalog>,
        mut fallback: Option<&'a Catalog>,
    ) -> Result<Self, FormatError> {
        // ICU resolves data independently for each function. Use the first
        // CLDR candidate even if its translations come from a parent.
        let mut catalogs = Vec::new();
        let mut first = None;
        for candidate in runtime::fallback_locales(locale) {
            if let Some(catalog) = lookup(&candidate) {
                if fallback.is_some_and(|source| core::ptr::eq(source, catalog)) {
                    fallback = None;
                }
                catalogs.push(catalog);
            }
            first.get_or_insert(candidate);
        }
        catalogs.extend(fallback);
        if catalogs.is_empty() {
            return Err(FormatError::Trap(runtime::Trap::MissingLocaleCatalog));
        }
        Self::new(catalogs, first.as_ref().unwrap_or(locale))
    }

    pub(crate) fn new(
        catalogs: impl IntoIterator<Item = &'a Catalog>,
        locale: &Locale,
    ) -> Result<Self, FormatError> {
        let host = runtime::BuiltinHost::new(locale)?;
        Ok(Self {
            inner: runtime::MultiFormatter::new(catalogs, host.into())?,
        })
    }

    /// Set the VM fuel budget per format operation. Each instruction costs one
    /// unit, plus one per key compared within a literal match table.
    pub fn set_fuel(&mut self, fuel: Option<u64>) {
        self.inner.set_fuel(fuel);
    }

    /// Resolve a message id to a reusable handle.
    ///
    /// Searches catalogs in the order they were provided and returns a handle
    /// to the first catalog that contains the message. Reuse the returned
    /// handle across repeated formatting calls to avoid per-call lookup.
    /// To also bind the argument names once, use [`Self::prepare`].
    /// See [`ResolvedMessage`] for the catalog lifetime and reuse rules.
    pub fn resolve(&self, message_id: &str) -> Result<ResolvedMessage<'a>, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let handle = self.inner.resolve(message_id)?;
        Ok(ResolvedMessage {
            catalog: self.inner.catalog_for(handle)?,
            handle,
        })
    }

    /// Format one message from a previously resolved handle.
    ///
    /// Arguments are resolved against the catalog that owns the matched
    /// message. Recoverable diagnostics from fallback rendering are ignored
    /// here. Use [`Self::format_resolved_strict`] to reject them or [`Self::format_to`]
    /// to preserve markup.
    pub fn format_resolved(
        &mut self,
        message: ResolvedMessage<'_>,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let mut out = String::new();
        self.format_to(message, args, &mut out, None)?;
        Ok(out)
    }

    /// Render a resolved message only if formatting produces no diagnostics.
    ///
    /// Uses the same message lookup and markup flattening as [`Self::format_resolved`].
    /// Extra arguments are ignored. A fatal error takes precedence over any
    /// earlier recoverable diagnostics. Otherwise, the first diagnostic is
    /// returned as an error and the partial output is discarded.
    /// Use [`Self::format_to`] to collect every diagnostic and the output.
    pub fn format_resolved_strict(
        &mut self,
        message: ResolvedMessage<'_>,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        strict_text(|out, first| self.format_to(message, args, out, Some(first)))
    }

    /// Append a resolved message to a [`String`] or stream it to a
    /// [`FormatSink`] that preserves markup.
    ///
    /// Use a handle from [`Self::resolve`] on this formatter. Names are
    /// bound against the catalog that supplies the message, including when
    /// the message comes from a fallback locale.
    ///
    /// Missing arguments and other recoverable errors can produce fallback
    /// text and `Ok(())`. Supply a `Vec<FormatError>` or a custom
    /// [`DiagnosticsSink`] to inspect them.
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
    /// use message_format::{Catalog, MessageArgs, FormatError};
    ///
    /// let catalog = Catalog::compile_str("Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// let message = fmt.resolve("main").unwrap();
    /// let mut args = MessageArgs::new();
    /// let mut out = String::new();
    /// let mut errors = Vec::new();
    ///
    /// fmt.format_to(message, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello \u{2068}{$name}\u{2069}!");
    /// assert!(matches!(errors.as_slice(), [FormatError::MissingArg(name)] if name == "name"));
    ///
    /// args.insert("name", "Ada");
    /// out.clear();
    /// errors.clear();
    /// fmt.format_to(message, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello \u{2068}Ada\u{2069}!");
    /// assert!(errors.is_empty());
    /// # }
    /// ```
    pub fn format_to<S: FormatSink + ?Sized>(
        &mut self,
        message: ResolvedMessage<'_>,
        args: &MessageArgs<'_>,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        let handle = message.checked_handle(self)?;
        let resolved = args.resolve(message.catalog);
        self.inner.format_to(handle, &resolved, sink, diagnostics)
    }

    /// Format a message from name/value pairs, borrowing names for this call.
    ///
    /// Accepts arrays and iterators. The last occurrence of a name wins,
    /// including canonically equivalent Unicode spellings. Extra names are
    /// ignored. For mixed types, convert values to [`Value`].
    ///
    /// Like [`Self::format_by_id`], this returns best-effort text. Use
    /// [`Self::format`] to reject incomplete output or
    /// [`Self::prepare`] to bind the same message and names across calls.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, Value};
    ///
    /// let catalog = Catalog::compile_str("{$name}: {$count}").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// let pairs = [("name", Value::from("Ada")), ("count", Value::from(3_i64))];
    /// assert_eq!(fmt.format_best_effort("main", pairs).unwrap(), "\u{2068}Ada\u{2069}: \u{2068}3\u{2069}");
    /// # }
    /// ```
    pub fn format_best_effort<'v>(
        &mut self,
        message_id: &str,
        args: impl IntoIterator<Item = (&'v str, impl Into<Value<'v>>)>,
    ) -> Result<String, FormatError> {
        let mut out = String::new();
        self.render_named(message_id, args, &mut out, None)?;
        Ok(out)
    }

    /// Format a message by ID with borrowed name/value pairs.
    ///
    /// Pass an array or iterator. For mixed types convert each argument to
    /// [`crate::Value`]. Locale fallback still applies. The first diagnostic
    /// discards partial text and becomes an error. To keep fallback text,
    /// use [`Self::format_best_effort`].
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, FormatError};
    /// let catalog = Catalog::compile_str("Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// assert_eq!(fmt.format("main", [("name", "Ada")]).unwrap(), "Hello \u{2068}Ada\u{2069}!");
    /// assert_eq!(fmt.format("main", [("other", "Ada")]), Err(FormatError::MissingArg("name".into())));
    /// # }
    /// ```
    pub fn format<'v>(
        &mut self,
        message_id: &str,
        args: impl IntoIterator<Item = (&'v str, impl Into<Value<'v>>)>,
    ) -> Result<String, FormatError> {
        strict_text(|out, first| self.render_named(message_id, args, out, Some(first)))
    }

    fn render_named<'v>(
        &mut self,
        message_id: &str,
        args: impl IntoIterator<Item = (&'v str, impl Into<Value<'v>>)>,
        out: &mut String,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        let message = self.resolve(message_id)?;
        crate::args::with_named(message.catalog, args, |values| {
            self.inner
                .format_to(message.handle, values, out, diagnostics)
        })
    }

    /// Format one message by id.
    ///
    /// Recoverable diagnostics from fallback rendering are ignored in this
    /// convenience API. Use [`Self::format_by_id_strict`] to reject them or
    /// [`Self::format_to`] to preserve markup.
    pub fn format_by_id(
        &mut self,
        message_id: &str,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let message = self.resolve(message_id)?;
        self.format_resolved(message, args)
    }

    /// Render by ID, returning the first formatting diagnostic as an error.
    ///
    /// Locale fallback still applies. Use this when your application has its
    /// own fallback text for incomplete output. See [`Self::format_resolved_strict`]
    /// for error precedence and [`Self::format_by_id`] for best-effort text.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, MessageArgs, FormatError};
    ///
    /// let catalog = Catalog::compile_str("Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// let args = MessageArgs::new();
    /// assert_eq!(fmt.format_by_id("main", &args).unwrap(), "Hello \u{2068}{$name}\u{2069}!");
    /// assert_eq!(fmt.format_by_id_strict("main", &args),
    ///            Err(FormatError::MissingArg("name".into())));
    /// # }
    /// ```
    pub fn format_by_id_strict(
        &mut self,
        message_id: &str,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        let message = self.resolve(message_id)?;
        self.format_resolved_strict(message, args)
    }
}

#[cfg(all(test, feature = "compile"))]
mod tests {
    use super::*;
    use runtime::Trap;

    #[test]
    fn named_pairs_preserve_last_value_across_inline_and_large_inputs() {
        let catalog = Catalog::compile_str("{$cafe\u{301}} {$K} {$café}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        for extra in 0..=5 {
            let tag = String::from("café");
            let value = String::from("last");
            let pairs = [("cafe\u{301}", "first"), ("K", "middle")]
                .into_iter()
                .chain(core::iter::repeat_n(("extra", "unused"), extra))
                .chain([(tag.as_str(), value.as_str())]);
            assert_eq!(
                fmt.format("main", pairs).unwrap(),
                "\u{2068}last\u{2069} \u{2068}middle\u{2069} \u{2068}last\u{2069}"
            );
        }
    }

    #[test]
    fn named_pairs_stop_at_the_first_end_and_preserve_error_policy() {
        let catalog = Catalog::compile_str("{$a} {$b}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let mut input = [Some(("a", "A")), None, Some(("b", "B"))].into_iter();
        let pairs = core::iter::from_fn(|| input.next().flatten());
        assert_eq!(
            fmt.format_best_effort("main", pairs).unwrap(),
            "\u{2068}A\u{2069} \u{2068}{$b}\u{2069}"
        );
        assert_eq!(input.next(), Some(Some(("b", "B"))));
        assert_eq!(
            fmt.format("main", [("a", "A")]),
            Err(FormatError::MissingArg("b".into()))
        );
        assert!(matches!(
            fmt.format_best_effort("missing", [("a", "A")]),
            Err(FormatError::UnknownMessageId(_))
        ));
    }

    #[test]
    fn resolved_messages_reject_unrelated_catalogs_in_the_same_slot() {
        let first = Catalog::compile_str("First").unwrap();
        let second = Catalog::compile_str("Second").unwrap();
        let locale = "en".parse().unwrap();
        let message = first.formatter(&locale).unwrap().resolve("main").unwrap();
        let mut other = second.formatter(&locale).unwrap();
        let mut out = String::from("prefix");
        assert_eq!(
            other.format_to(message, &MessageArgs::new(), &mut out, None),
            Err(FormatError::Trap(Trap::InvalidCatalogIndex))
        );
        assert_eq!(out, "prefix");
    }

    #[test]
    fn strict_formatting_reports_the_first_diagnostic_and_allows_retry() {
        let catalog = Catalog::compile_str("{$first} {$last}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let mut args = MessageArgs::new();
        assert_eq!(
            fmt.format_resolved_strict(message, &args),
            Err(FormatError::MissingArg("first".into()))
        );
        assert_eq!(
            fmt.format_resolved(message, &args).unwrap(),
            "\u{2068}{$first}\u{2069} \u{2068}{$last}\u{2069}"
        );
        args.push("first", "Ada");
        args.push("last", "Lovelace");
        args.push("unused", true);
        assert_eq!(
            fmt.format_resolved_strict(message, &args).unwrap(),
            "\u{2068}Ada\u{2069} \u{2068}Lovelace\u{2069}"
        );
        assert_eq!(
            fmt.format_by_id_strict("unknown", &args),
            Err(FormatError::UnknownMessageId("unknown".into()))
        );
    }

    #[test]
    fn fatal_error_takes_precedence_over_a_recoverable_diagnostic() {
        let catalog = Catalog::compile_str("{$missing} remainder").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let args = MessageArgs::new();
        fmt.set_fuel(Some(1));
        let mut errors = Vec::new();
        let fatal = fmt.format_to(message, &args, &mut String::new(), Some(&mut errors));
        assert_eq!(errors, [FormatError::MissingArg("missing".into())]);
        assert_eq!(fatal, Err(FormatError::Trap(Trap::FuelExhausted)));
        assert_eq!(
            fmt.format_resolved_strict(message, &args),
            Err(FormatError::Trap(Trap::FuelExhausted))
        );
    }
}
