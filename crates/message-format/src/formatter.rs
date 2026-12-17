// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{string::String, vec::Vec};

use icu_locale_core::Locale;

use crate::{
    Catalog, FormatError, LocalizedCatalog, MessageArgs, Value,
    parts::{DiagnosticsSink, FormatSink},
    runtime,
};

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
/// Pass it to [`Formatter::format_resolved`] for text or [`Formatter::stream_to`]
/// for structured output. Both take a [`MessageArgs`] buffer.
///
/// The formatter remains available for other lookups. Reuse this binding with
/// the original formatter. If its slot refers to a different catalog or
/// translation tag, formatting returns [`runtime::Trap::InvalidCatalogIndex`]
/// before emitting output.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedMessage<'a> {
    catalog: &'a Catalog,
    translation_locale: Option<&'a Locale>,
    handle: runtime::MultiMessageHandle,
}

impl<'a> ResolvedMessage<'a> {
    /// The authored locale of the translation selected by [`Formatter::resolve`].
    ///
    /// Use this to see which translation supplied a message after fallback or
    /// alias lookup. This locale governs plural selection. Numbers and dates
    /// still use the requested presentation locale.
    ///
    /// Returns `None` for [`Catalog::formatter`] because the catalog has no
    /// language tag. Use [`LocalizedCatalog::formatter`] to supply one.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, CatalogSet, Locale, LocalizedCatalog};
    ///
    /// let en: Locale = "en".parse()?;
    /// let source = LocalizedCatalog::new(en.clone(), Catalog::compile_str("Help")?);
    /// let catalogs = CatalogSet::new(&en, [source])?;
    /// let formatter = catalogs.formatter(&"ja".parse()?)?;
    /// let message = formatter.resolve("main")?;
    /// assert_eq!(message.translation_locale(), Some(&en));
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn translation_locale(&self) -> Option<&'a Locale> {
        self.translation_locale
    }

    fn checked_handle(
        self,
        formatter: &Formatter<'_>,
    ) -> Result<runtime::MultiMessageHandle, FormatError> {
        let entry = formatter.inner.indexed_catalog_for(self.handle)?;
        // The same catalog can also be used without its translation tag.
        if !core::ptr::eq(self.catalog, entry.catalog)
            || self.translation_locale.map(core::ptr::from_ref)
                != entry.translation_locale.map(core::ptr::from_ref)
        {
            return Err(FormatError::Trap(runtime::Trap::InvalidCatalogIndex));
        }
        Ok(self.handle)
    }
}

/// Reusable formatter that resolves messages across one or more catalogs.
///
/// Create one with [`Catalog::formatter`] for one locale or
/// [`crate::CatalogSet::formatter`] for per-message translation fallback.
///
/// Use [`Self::format`] with name/value pairs or [`Self::format_args`] with a
/// reusable [`MessageArgs`] buffer. For repeated calls, [`Self::resolve`] caches
/// the message lookup and [`Self::prepare`] also binds the argument names.
///
/// Each message uses the first catalog that contains its ID. This locale
/// fallback applies to all methods. String methods return the first diagnostic
/// as an error unless their name ends in `_best_effort`. Fatal errors always
/// take precedence. Use [`Self::stream_to`] to keep both output and diagnostics.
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
    /// The returned [`LocalizedCatalog`] supplies the plural rules, even if
    /// lookup maps a candidate to an alias. Numbers and dates use the full
    /// requested locale, including Unicode extensions.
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
    /// use message_format::{Catalog, Formatter, Locale, LocalizedCatalog, NO_ARGS};
    ///
    /// let fr: Locale = "fr".parse().unwrap();
    /// let french = LocalizedCatalog::new(fr.clone(), Catalog::compile_str("Bonjour !").unwrap());
    /// let source = LocalizedCatalog::new("en".parse().unwrap(), Catalog::compile_str("Hello!").unwrap());
    /// let mut fmt = Formatter::from_lookup(
    ///     &"fr-CA".parse().unwrap(),
    ///     |tag| (*tag == fr).then_some(&french),
    ///     Some(&source),
    /// ).unwrap();
    /// assert_eq!(fmt.format("main", NO_ARGS).unwrap(), "Bonjour !");
    /// # }
    /// ```
    pub fn from_lookup(
        locale: &Locale,
        mut lookup: impl FnMut(&Locale) -> Option<&'a LocalizedCatalog>,
        mut fallback: Option<&'a LocalizedCatalog>,
    ) -> Result<Self, FormatError> {
        // Fallback candidates are translation keys. The original locale
        // carries presentation preferences that lookup can discard.
        let mut catalogs = Vec::new();
        for candidate in runtime::fallback_locales(locale) {
            if let Some(catalog) = lookup(&candidate) {
                if fallback.is_some_and(|source| core::ptr::eq(source, catalog)) {
                    fallback = None;
                }
                catalogs.push(catalog);
            }
        }
        catalogs.extend(fallback);
        if catalogs.is_empty() {
            return Err(FormatError::Trap(runtime::Trap::MissingLocaleCatalog));
        }
        Self::localized(catalogs, locale)
    }

    pub(crate) fn localized(
        catalogs: impl IntoIterator<Item = &'a LocalizedCatalog>,
        locale: &Locale,
    ) -> Result<Self, FormatError> {
        let host = alloc::boxed::Box::new(runtime::BuiltinHost::new(locale)?);
        let inner = runtime::MultiFormatter::new_with_index(catalogs, host, |host, entry| {
            Ok(runtime::IndexedCatalog {
                catalog: &entry.catalog,
                index: host.index_translation(&entry.catalog, &entry.locale)?,
                translation_locale: Some(&entry.locale),
            })
        })?;
        Ok(Self { inner })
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

    /// List functions referenced by the bound catalogs but unavailable in this build.
    ///
    /// Check this once after loading translations to report all missing functions
    /// before rendering. Names are sorted, unique and omit the leading colon,
    /// just like [`FormatError::UnknownFunction`]. An empty list means every
    /// function name is registered.
    ///
    /// This inspects every function table in the locale fallback chain, including
    /// shadowed messages and unselected variants. It does not evaluate expressions
    /// or check arguments or options. For example, `:number` is registered even
    /// when `style=percent` is unavailable. To check a single translation in
    /// isolation, build the formatter with [`Catalog::formatter`].
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::Catalog;
    ///
    /// let catalog = Catalog::compile_str("{$n :number} {$name :app:initials}")?;
    /// let formatter = catalog.formatter(&"en".parse()?)?;
    /// assert_eq!(formatter.unsupported_functions(), ["app:initials"]);
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn unsupported_functions(&self) -> Vec<&'a str> {
        self.inner.unsupported_functions()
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
    /// Inspect [`ResolvedMessage::translation_locale`] to see which translation
    /// supplied this message.
    pub fn resolve(&self, message_id: &str) -> Result<ResolvedMessage<'a>, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let handle = self.inner.resolve(message_id)?;
        let entry = self.inner.indexed_catalog_for(handle)?;
        Ok(ResolvedMessage {
            catalog: entry.catalog,
            translation_locale: entry.translation_locale,
            handle,
        })
    }

    /// Format a message from [`Self::resolve`], rejecting incomplete output.
    ///
    /// Arguments are bound to the catalog that supplied the message.
    /// Use [`Self::format_resolved_best_effort`] to keep fallback text.
    pub fn format_resolved(
        &mut self,
        message: ResolvedMessage<'_>,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        strict_text(|out, first| self.stream_to(message, args, out, Some(first)))
    }

    /// Like [`Self::format_resolved`], keeping fallback text on recoverable errors.
    pub fn format_resolved_best_effort(
        &mut self,
        message: ResolvedMessage<'_>,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let mut out = String::new();
        self.stream_to(message, args, &mut out, None)?;
        Ok(out)
    }

    /// Stream a resolved message to a [`FormatSink`], keeping fallback text
    /// on recoverable errors. Use [`Self::format_resolved`] for strict text.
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
    /// fmt.stream_to(message, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello \u{2068}{$name}\u{2069}!");
    /// assert!(matches!(errors.as_slice(), [FormatError::MissingArg(name)] if name == "name"));
    ///
    /// args.insert("name", "Ada");
    /// out.clear();
    /// errors.clear();
    /// fmt.stream_to(message, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello \u{2068}Ada\u{2069}!");
    /// assert!(errors.is_empty());
    /// # }
    /// ```
    pub fn stream_to<S: FormatSink + ?Sized>(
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

    /// Like [`Self::format`], keeping fallback text on recoverable errors.
    ///
    /// For example, a missing argument renders as a placeholder. Unknown
    /// message IDs and fatal execution errors still return an error.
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
    /// Pass an array or iterator. For mixed types, convert values to [`Value`].
    /// Extra names are ignored. The last occurrence of a name wins, including
    /// canonically equivalent Unicode spellings. The first diagnostic discards
    /// partial text and becomes an error. To keep fallback text, use
    /// [`Self::format_best_effort`].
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

    /// Like [`Self::format`], borrowing a reusable [`MessageArgs`] buffer.
    ///
    /// Pass an empty buffer for a message without inputs. Use
    /// [`Self::format_args_best_effort`] to keep fallback text.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, MessageArgs, FormatError};
    ///
    /// let catalog = Catalog::compile_str("Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// let args = MessageArgs::new();
    /// assert_eq!(fmt.format_args_best_effort("main", &args).unwrap(), "Hello \u{2068}{$name}\u{2069}!");
    /// assert_eq!(fmt.format_args("main", &args),
    ///            Err(FormatError::MissingArg("name".into())));
    /// # }
    /// ```
    pub fn format_args(
        &mut self,
        message_id: &str,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        let message = self.resolve(message_id)?;
        self.format_resolved(message, args)
    }

    /// Like [`Self::format_args`], keeping fallback text on recoverable errors.
    pub fn format_args_best_effort(
        &mut self,
        message_id: &str,
        args: &MessageArgs<'_>,
    ) -> Result<String, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let message = self.resolve(message_id)?;
        self.format_resolved_best_effort(message, args)
    }
}

#[cfg(all(test, feature = "compile"))]
mod tests {
    use super::*;
    use runtime::Trap;

    #[test]
    fn check_all_bound_catalogs_without_rendering_or_changing_fallback() {
        let primary = Catalog::compile_str("{$x :z} {$y :z option=1}").unwrap();
        let fallback = Catalog::compile_str("{$x :z} {$x :app:missing} {$n :number}").unwrap();
        let locale: Locale = "en".parse().unwrap();
        let primary = LocalizedCatalog::new(locale.clone(), primary);
        let fallback = LocalizedCatalog::new("fr".parse().unwrap(), fallback);
        let mut formatter = Formatter::from_lookup(
            &locale,
            |tag| (*tag == locale).then_some(&primary),
            Some(&fallback),
        )
        .unwrap();
        let names = formatter.unsupported_functions();
        assert_eq!(names, ["app:missing", "z"]);
        let message = formatter.resolve("main").unwrap();
        let mut args = MessageArgs::new();
        args.push("x", 1);
        args.push("y", 2);
        let mut errors = Vec::new();
        let mut text = String::new();
        formatter
            .stream_to(message, &args, &mut text, Some(&mut errors))
            .unwrap();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(
            |error| matches!(error, FormatError::UnknownFunction { name, .. } if name == names[1])
        ));
        assert_eq!(
            formatter.format_args_best_effort("main", &args).unwrap(),
            text
        );
    }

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
            other.stream_to(message, &MessageArgs::new(), &mut out, None),
            Err(FormatError::Trap(Trap::InvalidCatalogIndex))
        );
        assert_eq!(out, "prefix");
    }

    #[test]
    fn binding_preserves_the_translation_tag_when_the_catalog_is_shared() {
        let english = LocalizedCatalog::new(
            "en".parse().unwrap(),
            Catalog::compile_str(".input {$n :number} .match $n one {{one}} * {{other}}").unwrap(),
        );
        let ja = "ja".parse().unwrap();
        let tagged = english.formatter(&ja).unwrap();
        let message = tagged.resolve("main").unwrap();
        let prepared = tagged.prepare("main", ["n"]).unwrap();
        let mut args = MessageArgs::new();
        args.insert("n", 1);

        let mut untagged = english.catalog.formatter(&ja).unwrap();
        assert_eq!(untagged.format_args("main", &args).unwrap(), "other");
        assert_eq!(
            untagged.format_resolved(message, &args),
            Err(FormatError::Trap(Trap::InvalidCatalogIndex))
        );
        assert_eq!(
            prepared.format(&mut untagged, &[1.into()]),
            Err(FormatError::Trap(Trap::InvalidCatalogIndex))
        );

        let mut german = english.formatter(&"de".parse().unwrap()).unwrap();
        assert_eq!(german.format_resolved(message, &args).unwrap(), "one");
    }

    #[test]
    fn strict_formatting_reports_the_first_diagnostic_and_allows_retry() {
        let catalog = Catalog::compile_str("{$first} {$last}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let mut args = MessageArgs::new();
        assert_eq!(
            fmt.format_resolved(message, &args),
            Err(FormatError::MissingArg("first".into()))
        );
        assert_eq!(
            fmt.format_resolved_best_effort(message, &args).unwrap(),
            "\u{2068}{$first}\u{2069} \u{2068}{$last}\u{2069}"
        );
        args.push("first", "Ada");
        args.push("last", "Lovelace");
        args.push("unused", true);
        assert_eq!(
            fmt.format_resolved(message, &args).unwrap(),
            "\u{2068}Ada\u{2069} \u{2068}Lovelace\u{2069}"
        );
        assert_eq!(
            fmt.format_args("unknown", &args),
            Err(FormatError::UnknownMessageId("unknown".into()))
        );
    }

    #[test]
    fn all_string_methods_use_the_same_recovery_policy() {
        let catalog = Catalog::compile_str("Hello {$name}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let resolved = fmt.resolve("main").unwrap();
        let prepared = fmt.prepare("main", []).unwrap();
        let args = MessageArgs::new();
        let pairs = [("extra", 1)];

        for result in [
            fmt.format("main", pairs),
            fmt.format_args("main", &args),
            fmt.format_resolved(resolved, &args),
            prepared.format(&mut fmt, &[]),
        ] {
            assert_eq!(result, Err(FormatError::MissingArg("name".into())));
        }
        for result in [
            fmt.format_best_effort("main", pairs),
            fmt.format_args_best_effort("main", &args),
            fmt.format_resolved_best_effort(resolved, &args),
            prepared.format_best_effort(&mut fmt, &[]),
        ] {
            assert_eq!(result.unwrap(), "Hello \u{2068}{$name}\u{2069}");
        }
    }

    #[test]
    fn fatal_error_takes_precedence_over_a_recoverable_diagnostic() {
        let catalog = Catalog::compile_str("{$missing} remainder").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let args = MessageArgs::new();
        fmt.set_fuel(Some(1));
        let mut errors = Vec::new();
        let fatal = fmt.stream_to(message, &args, &mut String::new(), Some(&mut errors));
        assert_eq!(errors, [FormatError::MissingArg("missing".into())]);
        assert_eq!(fatal, Err(FormatError::Trap(Trap::FuelExhausted)));
        assert_eq!(
            fmt.format_resolved(message, &args),
            Err(FormatError::Trap(Trap::FuelExhausted))
        );
    }
}
