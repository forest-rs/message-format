// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{string::String, vec::Vec};

use icu_locale_core::Locale;

use crate::{
    Arguments, Catalog, FormatError,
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
/// Call [`Self::format`] for text or [`Self::stream_to`] for structured output.
/// Both accept the same [`Arguments`] as [`Formatter::format`].
///
/// Reuse the binding with the original formatter. A different presentation
/// locale works if the same catalog still wins lookup at the same position.
/// Otherwise rendering returns [`FormatError::IncompatibleFormatter`] before
/// emitting output. Resolve the ID again when changing fallback chains.
#[derive(Debug, Clone, Copy)]
pub struct ResolvedMessage<'a> {
    catalog: &'a Catalog,
    handle: runtime::MessageHandle,
    name: runtime::StrId,
}

impl<'a> ResolvedMessage<'a> {
    /// The authored locale of the translation selected by [`Formatter::resolve`].
    ///
    /// Use this to see which translation supplied a message after fallback or
    /// alias lookup. This locale governs plural selection. Numbers and dates
    /// still use the requested presentation locale.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, CatalogSet, Locale};
    ///
    /// let en: Locale = "en".parse()?;
    /// let source = Catalog::compile_str(en.clone(), "Help")?;
    /// let catalogs = CatalogSet::new(&en, [source])?;
    /// let formatter = catalogs.formatter(&"ja".parse()?)?;
    /// let message = formatter.resolve("main")?;
    /// assert_eq!(message.translation_locale(), &en);
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn translation_locale(&self) -> &'a Locale {
        self.catalog.locale()
    }

    fn checked_handle(
        self,
        formatter: &Formatter<'_>,
    ) -> Result<runtime::MessageHandle, FormatError> {
        formatter
            .inner
            .check_binding(self.handle, self.catalog.program(), self.name)?;
        Ok(self.handle)
    }
}

/// Reusable formatter that resolves messages across one or more catalogs.
///
/// Create one with [`Catalog::formatter`] for one locale or
/// [`CatalogSet::formatter`](crate::CatalogSet::formatter) for per-message translation fallback.
///
/// Use [`Self::format`] with name/value pairs or a
/// reusable [`MessageArgs`](crate::MessageArgs) buffer. For repeated calls,
/// [`Self::resolve`] caches the message lookup and [`Self::prepare`] also
/// binds the argument names.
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
    inner: runtime::Engine<'a, alloc::boxed::Box<runtime::BuiltinHost>, &'a Catalog>,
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
    /// The returned [`Catalog`] supplies the plural rules, even if
    /// lookup maps a candidate to an alias. Numbers and dates use the full
    /// requested locale, including Unicode extensions.
    /// Use [`CatalogSet::formatter`](crate::CatalogSet::formatter) for the usual source fallback.
    ///
    /// # Errors
    ///
    /// Returns [`host::Trap::MissingLocaleCatalog`](crate::host::Trap::MissingLocaleCatalog) inside
    /// [`FormatError::Trap`] if no catalog is available. Host
    /// creation and catalog indexing errors are propagated.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, Formatter, Locale, NO_ARGS};
    ///
    /// let fr: Locale = "fr".parse().unwrap();
    /// let french = Catalog::compile_str(fr.clone(), "Bonjour !").unwrap();
    /// let source = Catalog::compile_str("en".parse().unwrap(), "Hello!").unwrap();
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
        mut lookup: impl FnMut(&Locale) -> Option<&'a Catalog>,
        mut fallback: Option<&'a Catalog>,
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
        Self::new(catalogs, locale)
    }

    pub(crate) fn new(
        catalogs: impl IntoIterator<Item = &'a Catalog>,
        locale: &Locale,
    ) -> Result<Self, FormatError> {
        let host = alloc::boxed::Box::new(runtime::BuiltinHost::new(locale)?);
        let inner = runtime::Engine::new_with_index(catalogs, host, |host, entry| {
            Ok(runtime::IndexedCatalog {
                catalog: entry.program(),
                index: host.index_translation(entry.program(), entry.locale())?,
                translation: entry,
            })
        })?;
        Ok(Self { inner })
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
    /// let catalog = Catalog::compile_str(message_format::locale!("en"), "{$n :number} {$name :app:initials}")?;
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
    /// handle across repeated calls to skip lookup in the matched catalog.
    /// Fallback bindings still check earlier catalogs for overrides.
    /// To also bind the argument names once, use [`Self::prepare`].
    /// Inspect [`ResolvedMessage::translation_locale`] to see which translation
    /// supplied this message.
    pub fn resolve(&self, message_id: &str) -> Result<ResolvedMessage<'a>, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let (handle, name) = self.inner.resolve(message_id)?;
        let entry = self.inner.indexed_catalog_for(handle)?;
        Ok(ResolvedMessage {
            catalog: entry.translation,
            handle,
            name,
        })
    }

    /// Like [`Self::format`], keeping fallback text on recoverable errors.
    ///
    /// For example, a missing argument renders as a placeholder. Unknown
    /// message IDs and fatal execution errors still return an error.
    pub fn format_best_effort(
        &mut self,
        message_id: &str,
        args: impl Arguments,
    ) -> Result<String, FormatError> {
        let mut out = String::new();
        self.stream_to(message_id, args, &mut out, None)?;
        Ok(out)
    }

    /// Format a message by ID with named [`Arguments`].
    ///
    /// Pass an array, iterator or borrowed [`MessageArgs`](crate::MessageArgs) buffer.
    /// For mixed types, convert values to [`Value`](crate::Value).
    /// Extra names are ignored. The last occurrence of a name wins, including
    /// canonically equivalent Unicode spellings. The first diagnostic discards
    /// partial text and becomes an error. To keep fallback text, use
    /// [`Self::format_best_effort`].
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, FormatError};
    /// let catalog = Catalog::compile_str(message_format::locale!("en"), "Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// assert_eq!(fmt.format("main", [("name", "Ada")]).unwrap(), "Hello \u{2068}Ada\u{2069}!");
    /// assert_eq!(fmt.format("main", [("other", "Ada")]), Err(FormatError::MissingArg("name".into())));
    /// # }
    /// ```
    pub fn format(
        &mut self,
        message_id: &str,
        args: impl Arguments,
    ) -> Result<String, FormatError> {
        strict_text(|out, first| self.stream_to(message_id, args, out, Some(first)))
    }

    /// Stream a message by ID, keeping placeholders on recoverable errors.
    ///
    /// Pass a [`DiagnosticsSink`] to capture those errors. A fatal error may
    /// leave partial output. See [`parts`](crate::parts) for structured output and
    /// [`ResolvedMessage::stream_to`] for an example with diagnostics.
    pub fn stream_to<S: FormatSink + ?Sized>(
        &mut self,
        message_id: &str,
        args: impl Arguments,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        let message = self.resolve(message_id)?;
        message.stream_bound(self, args, sink, diagnostics)
    }
}

impl ResolvedMessage<'_> {
    /// Format this message, rejecting incomplete output.
    ///
    /// Arguments are bound to the catalog that supplied the message.
    /// Use [`Self::format_best_effort`] to keep fallback text.
    pub fn format(
        &self,
        formatter: &mut Formatter<'_>,
        args: impl Arguments,
    ) -> Result<String, FormatError> {
        strict_text(|out, first| self.stream_to(formatter, args, out, Some(first)))
    }

    /// Like [`Self::format`], keeping fallback text on recoverable errors.
    pub fn format_best_effort(
        &self,
        formatter: &mut Formatter<'_>,
        args: impl Arguments,
    ) -> Result<String, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let mut out = String::new();
        self.stream_to(formatter, args, &mut out, None)?;
        Ok(out)
    }

    /// Stream a resolved message to a [`FormatSink`], keeping fallback text
    /// on recoverable errors. Use [`Self::format`] for strict text.
    ///
    /// Use the formatter that resolved this message. Names are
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
    /// let catalog = Catalog::compile_str(message_format::locale!("en"), "Hello {$name}!").unwrap();
    /// let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    /// let message = fmt.resolve("main").unwrap();
    /// let mut args = MessageArgs::new();
    /// let mut out = String::new();
    /// let mut errors = Vec::new();
    ///
    /// message.stream_to(&mut fmt, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello \u{2068}{$name}\u{2069}!");
    /// assert!(matches!(errors.as_slice(), [FormatError::MissingArg(name)] if name == "name"));
    ///
    /// args.insert("name", "Ada");
    /// out.clear();
    /// errors.clear();
    /// message.stream_to(&mut fmt, &args, &mut out, Some(&mut errors)).unwrap();
    /// assert_eq!(out, "Hello \u{2068}Ada\u{2069}!");
    /// assert!(errors.is_empty());
    /// # }
    /// ```
    pub fn stream_to<S: FormatSink + ?Sized>(
        &self,
        formatter: &mut Formatter<'_>,
        args: impl Arguments,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        self.checked_handle(formatter)?;
        self.stream_bound(formatter, args, sink, diagnostics)
    }

    // Fresh lookups already established which catalog wins.
    fn stream_bound<S: FormatSink + ?Sized>(
        &self,
        formatter: &mut Formatter<'_>,
        args: impl Arguments,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        args.with_bound(self.catalog.program(), |values| {
            formatter
                .inner
                .stream_to(self.handle, values, sink, diagnostics)
        })
    }
}

#[cfg(all(test, feature = "compile"))]
mod tests {
    use super::*;
    use crate::MessageArgs;
    use runtime::Trap;

    #[test]
    fn check_all_bound_catalogs_without_rendering_or_changing_fallback() {
        let primary =
            Catalog::compile_str(crate::locale!("en"), "{$x :z} {$y :z option=1}").unwrap();
        let fallback = Catalog::compile_str(
            crate::locale!("fr"),
            "{$x :z} {$x :app:missing} {$n :number}",
        )
        .unwrap();
        let locale: Locale = "en".parse().unwrap();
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
        message
            .stream_to(&mut formatter, &args, &mut text, Some(&mut errors))
            .unwrap();
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().all(
            |error| matches!(error, FormatError::UnknownFunction { name, .. } if name == names[1])
        ));
        assert_eq!(formatter.format_best_effort("main", &args).unwrap(), text);
    }

    #[test]
    fn streaming_by_id_and_resolved_pairs_use_the_same_bindings() {
        let catalog = Catalog::compile_str(crate::locale!("en"), "Hello {$name}").unwrap();
        let mut fmt = catalog.formatter(catalog.locale()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let pairs = [("name", "Ada")];
        let mut text = String::new();
        fmt.stream_to("main", pairs, &mut text, None).unwrap();
        assert_eq!(message.format(&mut fmt, pairs).unwrap(), text);
        let mut args = MessageArgs::new();
        args.insert("name", "Ada");
        assert_eq!(fmt.format("main", &args).unwrap(), text);
        let mut errors = Vec::new();
        fmt.stream_to("main", crate::NO_ARGS, &mut text, Some(&mut errors))
            .unwrap();
        assert_eq!(errors, [FormatError::MissingArg("name".into())]);
    }

    #[test]
    fn named_pairs_preserve_last_value_across_inline_and_large_inputs() {
        let catalog =
            Catalog::compile_str(crate::locale!("en"), "{$cafe\u{301}} {$K} {$café}").unwrap();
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
        let catalog = Catalog::compile_str(crate::locale!("en"), "{$a} {$b}").unwrap();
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
        let first = Catalog::compile_str(crate::locale!("en"), "First").unwrap();
        let second = Catalog::compile_str(crate::locale!("en"), "Second").unwrap();
        let locale = "en".parse().unwrap();
        let message = first.formatter(&locale).unwrap().resolve("main").unwrap();
        let mut other = second.formatter(&locale).unwrap();
        let mut out = String::from("prefix");
        assert_eq!(
            message.stream_to(&mut other, &MessageArgs::new(), &mut out, None),
            Err(FormatError::IncompatibleFormatter("main".into()))
        );
        assert_eq!(out, "prefix");
    }

    #[test]
    fn shared_fallback_does_not_hide_a_better_translation() {
        use crate::{
            NO_ARGS,
            compiler::{CatalogBuilder, ResourceInput, SourceKind},
            locale,
        };

        // The compiler can share code between IDs. Only "help" is overridden.
        let mut builder = CatalogBuilder::new();
        builder
            .add_resource_input(
                ResourceInput::new("source", SourceKind::Generated)
                    .message("help", "Help")
                    .message("other", "Help"),
            )
            .unwrap();
        let source = Catalog::from_vec(locale!("en"), builder.compile_bytes().unwrap()).unwrap();
        let french = Catalog::compile_str(locale!("fr"), "Bonjour").unwrap();
        let mut builder = CatalogBuilder::new();
        builder
            .add_resource_input(
                ResourceInput::new("translation", SourceKind::Generated).message("help", "Hilfe"),
            )
            .unwrap();
        let german = Catalog::from_vec(locale!("de"), builder.compile_bytes().unwrap()).unwrap();
        let mut fr = Formatter::new([&french, &source], french.locale()).unwrap();
        let mut de = Formatter::new([&german, &source], german.locale()).unwrap();
        let help = fr.resolve("help").unwrap();
        let prepared = fr.prepare("help", []).unwrap();
        assert_eq!(help.format(&mut fr, NO_ARGS).unwrap(), "Help");
        assert_eq!(de.format("help", NO_ARGS).unwrap(), "Hilfe");
        assert_eq!(
            fr.resolve("other")
                .unwrap()
                .format(&mut de, NO_ARGS)
                .unwrap(),
            "Help"
        );

        let mut out = String::from("prefix");
        let mut errors = Vec::new();
        let result = help.stream_to(&mut de, NO_ARGS, &mut out, Some(&mut errors));
        let mismatch = FormatError::IncompatibleFormatter("help".into());
        assert_eq!(result, Err(mismatch.clone()));
        assert_eq!(out, "prefix");
        assert!(errors.is_empty());
        assert_eq!(
            prepared.format_best_effort(&mut de, &[]),
            Err(mismatch.clone())
        );
        let mut single = source.formatter(source.locale()).unwrap();
        assert_eq!(help.format(&mut single, NO_ARGS), Err(mismatch));
    }

    #[test]
    fn bindings_preserve_the_language_across_presentation_locales() {
        let english = Catalog::compile_str(
            crate::locale!("en"),
            ".input {$n :number} .match $n one {{one}} * {{other}}",
        )
        .unwrap();
        let ja = "ja".parse().unwrap();
        let tagged = english.formatter(&ja).unwrap();
        let message = tagged.resolve("main").unwrap();
        let prepared = tagged.prepare("main", ["n"]).unwrap();
        let mut args = MessageArgs::new();
        args.insert("n", 1);

        assert_eq!(message.translation_locale(), english.locale());
        let mut reader = english.formatter(&ja).unwrap();
        assert_eq!(prepared.format(&mut reader, &[1.into()]).unwrap(), "one");

        let mut german = english.formatter(&"de".parse().unwrap()).unwrap();
        assert_eq!(message.format(&mut german, &args).unwrap(), "one");
    }

    #[test]
    fn strict_formatting_reports_the_first_diagnostic_and_allows_retry() {
        let catalog = Catalog::compile_str(crate::locale!("en"), "{$first} {$last}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let mut args = MessageArgs::new();
        assert_eq!(
            message.format(&mut fmt, &args),
            Err(FormatError::MissingArg("first".into()))
        );
        assert_eq!(
            message.format_best_effort(&mut fmt, &args).unwrap(),
            "\u{2068}{$first}\u{2069} \u{2068}{$last}\u{2069}"
        );
        args.push("first", "Ada");
        args.push("last", "Lovelace");
        args.push("unused", true);
        assert_eq!(
            message.format(&mut fmt, &args).unwrap(),
            "\u{2068}Ada\u{2069} \u{2068}Lovelace\u{2069}"
        );
        assert_eq!(
            fmt.format("unknown", &args),
            Err(FormatError::UnknownMessageId("unknown".into()))
        );
    }

    #[test]
    fn all_string_methods_use_the_same_recovery_policy() {
        let catalog = Catalog::compile_str(crate::locale!("en"), "Hello {$name}").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let resolved = fmt.resolve("main").unwrap();
        let prepared = fmt.prepare("main", []).unwrap();
        let args = MessageArgs::new();
        let pairs = [("extra", 1)];

        for result in [
            fmt.format("main", pairs),
            fmt.format("main", &args),
            resolved.format(&mut fmt, &args),
            prepared.format(&mut fmt, &[]),
        ] {
            assert_eq!(result, Err(FormatError::MissingArg("name".into())));
        }
        for result in [
            fmt.format_best_effort("main", pairs),
            fmt.format_best_effort("main", &args),
            resolved.format_best_effort(&mut fmt, &args),
            prepared.format_best_effort(&mut fmt, &[]),
        ] {
            assert_eq!(result.unwrap(), "Hello \u{2068}{$name}\u{2069}");
        }
    }

    #[test]
    fn fatal_error_takes_precedence_over_a_recoverable_diagnostic() {
        let catalog = Catalog::compile_str(crate::locale!("en"), "{$missing} remainder").unwrap();
        let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
        let message = fmt.resolve("main").unwrap();
        let args = MessageArgs::new();
        fmt.set_fuel(Some(1));
        let mut errors = Vec::new();
        let fatal = message.stream_to(&mut fmt, &args, &mut String::new(), Some(&mut errors));
        assert_eq!(errors, [FormatError::MissingArg("missing".into())]);
        assert_eq!(fatal, Err(FormatError::Trap(Trap::FuelExhausted)));
        assert_eq!(
            message.format(&mut fmt, &args),
            Err(FormatError::Trap(Trap::FuelExhausted))
        );
    }
}
