// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

// LINEBENDER LINT SET - lib.rs - v4
// See https://linebender.org/wiki/canonical-lints/
// These lints shouldn't apply to examples or tests.
#![cfg_attr(not(test), warn(unused_crate_dependencies))]
// These lints shouldn't apply to examples.
#![warn(clippy::print_stdout, clippy::print_stderr)]
// Targeting e.g. 32-bit means structs containing usize can give false positives for 64-bit.
#![cfg_attr(target_pointer_width = "64", warn(clippy::trivially_copy_pass_by_ref))]
// END LINEBENDER LINT SET
#![cfg_attr(docsrs, feature(doc_cfg))]
#![no_std]
//! Compile Unicode `MessageFormat` 2 (MF2) translations into catalogs and format them in Rust.
//!
#![cfg_attr(feature = "icu", doc = include_str!("formatting.md"))]

//! # Features
//!
//! Default builds include `std`, `icu` (localized formatting, plural rules and
//! locale fallback), `percent`, `currency` and `datetime`. Disable defaults for a
//! `no_std` catalog loader and VM with custom hosts. The `compile` feature
//! can emit catalogs independently of the formatting functions installed
//! in the target application. Locale identifiers and NFC normalization
//! remain available in every build.
//!
//! The three optional function features each enable `icu`. Without a function,
//! strict formatting reports [`FormatError::UnknownFunction`] and best-effort
//! formatting uses the expression fallback. The `percent` feature also enables
//! `:number style=percent`. Without it, that option reports
//! [`UnsupportedOperation::PercentStyle`] during rendering. Use `sync` to
//! move formatters between threads.

extern crate alloc;
#[cfg(feature = "std")]
extern crate std;

pub use icu_locale_core::Locale;
// The dependency selects ICU4X's thread-safe data representation.
#[cfg(feature = "sync")]
use icu_provider as _;

pub mod runtime;

#[cfg(feature = "compile")]
#[cfg_attr(docsrs, doc(cfg(feature = "compile")))]
pub mod compiler;

#[cfg(feature = "icu")]
mod accessors;
#[doc(hidden)]
pub use alloc::string::String as __String;
#[cfg(feature = "icu")]
mod args;
mod catalog;
#[cfg(feature = "compile")]
mod catalog_compile;
mod common;
mod value;
pub use value::{OwnedValue, Value};
#[cfg(feature = "icu")]
mod formatter;
#[cfg(feature = "icu")]
pub use args::{MessageArgs, NO_ARGS};
pub use catalog::{CatalogSet, CatalogSetError, LocalizedCatalog};
#[cfg(feature = "icu")]
pub use formatter::{Formatter, PreparedMessage, ResolvedMessage};
#[doc(inline)]
pub use runtime::{
    Catalog, CatalogError, DiagnosticsSink, FormatDirection, FormatError, FormatField,
    FormatFieldKind, FormatOption, FormatSink, FormattedValue, FormattedValueKind, MarkupKind,
    MessageFunctionError, UnsupportedOperation,
};
#[cfg(feature = "icu")]
#[doc(inline)]
pub use runtime::{FormattedNumber, locale_fallback_candidates};

#[cfg(all(test, feature = "sync"))]
#[test]
fn sync_enables_thread_safe_formatters() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<runtime::BuiltinHost>();
    assert_send_sync::<Formatter<'static>>();
}

#[cfg(all(test, feature = "icu"))]
mod tests {
    #[cfg(feature = "compile")]
    use super::runtime::{FormatError, Trap};
    #[cfg(feature = "compile")]
    use super::*;
    #[cfg(all(feature = "compile", feature = "std"))]
    use alloc::format;
    #[cfg(feature = "compile")]
    use alloc::string::String;
    #[cfg(all(feature = "compile", feature = "std"))]
    use core::sync::atomic::{AtomicU32, Ordering};

    #[cfg(all(feature = "compile", feature = "std"))]
    static TEMP_FILE_COUNTER: AtomicU32 = AtomicU32::new(0);

    #[cfg(all(feature = "compile", feature = "std"))]
    fn unique_temp_path(prefix: &str) -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(".");
        let counter = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
        path.push(format!("{prefix}_{counter}.mf2"));
        path
    }

    #[cfg(feature = "compile")]
    fn locale(tag: &str) -> Locale {
        tag.parse::<Locale>().expect("locale")
    }

    #[cfg(feature = "compile")]
    fn localized(tag: &str, source: &str) -> LocalizedCatalog {
        LocalizedCatalog::new(
            locale(tag),
            Catalog::compile_str(source).unwrap_or_else(|e| panic!("compile {tag}: {e:?}")),
        )
    }

    #[cfg(all(feature = "compile", feature = "std"))]
    #[test]
    fn compile_entry_points_preserve_simple_whitespace() {
        let source = "  hello  ";
        let catalog_direct =
            Catalog::compile(source, compiler::CompileOptions::default()).expect("compile");
        let compiled_str = compiler::compile_str(source).expect("compile_str");
        let catalog_str = Catalog::from_bytes(&compiled_str).expect("from bytes");

        let path = unique_temp_path("mf2_whitespace");
        std::fs::write(&path, source).expect("write temp source");
        let catalog_file = Catalog::compile_file(&path).expect("compile_file");
        std::fs::remove_file(&path).expect("remove temp source");

        let mut fmt_direct = catalog_direct.formatter(&locale("en-US")).expect("fmt");
        let mut fmt_str = catalog_str.formatter(&locale("en-US")).expect("fmt");
        let mut fmt_file = catalog_file.formatter(&locale("en-US")).expect("fmt");
        let args = MessageArgs::new();
        let out_direct = fmt_direct
            .format_args("main", &args)
            .expect("format direct");
        let out_str = fmt_str
            .format_args("main", &args)
            .expect("format compile_str");
        let out_file = fmt_file.format_args("main", &args).expect("format file");

        assert_eq!(out_direct, "  hello  ");
        assert_eq!(out_str, "  hello  ");
        assert_eq!(out_file, "  hello  ");
    }

    #[cfg(all(feature = "compile", feature = "std"))]
    #[test]
    fn compile_file_missing_path_returns_io_error() {
        let path = unique_temp_path("mf2_missing_compile_file_test_should_not_exist");
        let _ = std::fs::remove_file(&path);
        let err = Catalog::compile_file(&path).unwrap_err();
        match err {
            compiler::CompileError::IoError { path: got, source } => {
                assert_eq!(got, path);
                assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
            }
            other => panic!("expected IoError, got: {other:?}"),
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn compile_resources_merges_named_message_bodies() {
        let (catalog, source_map) = Catalog::compile_resources(
            [compiler::ResourceInput::new(
                "app.toml",
                compiler::SourceKind::Other(String::from("resource-toml")),
            )
            .message("hello", "Hello")
            .message("bye", "Bye")],
            compiler::CompileOptions::default(),
        )
        .expect("compile");

        assert_eq!(source_map.sources.len(), 1);
        assert!(catalog.resolve("hello").is_ok());
        assert!(catalog.resolve("bye").is_ok());
    }

    #[cfg(feature = "compile")]
    #[test]
    fn compile_with_manifest_validates_custom_functions() {
        let mut manifest = compiler::FunctionManifest::new();
        manifest.insert(compiler::FunctionSchema::new("custom:format").allow_format());

        let err = Catalog::compile_with_manifest(
            "{ $value :custom:missing }",
            compiler::CompileOptions::default(),
            &manifest,
        )
        .expect_err("must fail");

        match err {
            compiler::CompileError::UnknownFunction { function, .. } => {
                assert_eq!(function, "custom:missing");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_lookup_falls_back_to_parent_locale_catalog() {
        let catalogs = CatalogSet::new(
            &locale("en"),
            [
                localized("fr", "Salut { $name }"),
                localized("en", "Hello { $name }"),
            ],
        )
        .expect("catalog set");
        let mut formatter = catalogs
            .formatter(&locale("fr-CA"))
            .expect("lookup formatter");

        let mut args = MessageArgs::new();
        args.insert("name", "Ada");
        assert_eq!(
            formatter.format_args("main", &args).expect("format"),
            "Salut \u{2068}Ada\u{2069}"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_returns_exact_match_when_available() {
        let catalogs = CatalogSet::new(
            &locale("en"),
            [localized("en", "Hello"), localized("fr", "Bonjour")],
        )
        .expect("catalog set");
        let mut formatter = catalogs.formatter(&locale("fr")).expect("formatter");
        let args = MessageArgs::new();
        assert_eq!(
            formatter.format_args("main", &args).expect("format"),
            "Bonjour"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_formatter_resolves_named_args_against_active_catalog() {
        let catalogs = CatalogSet::new(
            &locale("en"),
            [
                localized("en", "Hello { $name }"),
                localized("fr", "Salut { $given } { $name }"),
            ],
        )
        .expect("catalog set");
        let mut formatter = catalogs
            .formatter(&locale("en-AU"))
            .expect("lookup formatter");

        let mut args = MessageArgs::new();
        args.insert("name", "Ada");

        assert_eq!(
            formatter.format_args("main", &args).expect("format"),
            "Hello \u{2068}Ada\u{2069}"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn empty_set_reports_missing_source() {
        let err = CatalogSet::new(&locale("en"), []).expect_err("must fail");
        assert_eq!(err, CatalogSetError::MissingSource("en".into()));
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_lookup_uses_cldr_parent_locale() {
        // pt-MZ has CLDR parent pt-PT, not pt (naive truncation would skip pt-PT)
        let catalogs = CatalogSet::new(
            &locale("pt"),
            [
                localized("pt-PT", "Olá { $name }"),
                localized("pt", "Oi { $name }"),
            ],
        )
        .expect("catalog set");
        let mut formatter = catalogs
            .formatter(&locale("pt-MZ"))
            .expect("lookup formatter");

        let mut args = MessageArgs::new();
        args.insert("name", "Ada");
        assert_eq!(
            formatter.format_args("main", &args).expect("format"),
            "Olá \u{2068}Ada\u{2069}"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_requires_an_authored_source() {
        let err =
            CatalogSet::new(&locale("en-US"), [localized("fr", "Bonjour")]).expect_err("must fail");
        assert_eq!(err, CatalogSetError::MissingSource("en-US".into()));
    }

    #[cfg(feature = "compile")]
    fn compile_messages(messages: &[(&str, &str)]) -> Catalog {
        let (catalog, _) = Catalog::compile_inputs(
            messages.iter().map(|(id, source)| compiler::CompileInput {
                name: id,
                message_id: id,
                source,
                kind: compiler::SourceKind::MessageFormat,
            }),
            compiler::CompileOptions::default(),
        )
        .expect("compile");
        catalog
    }

    #[cfg(feature = "compile")]
    #[test]
    fn borrowed_lookup_searches_real_und_before_the_application_fallback() {
        let pt = localized("pt-PT", "Olá");
        let und = compile_messages(&[("main", "Hello"), ("help", "Help")]);
        let source = compile_messages(&[("help", "Fallback"), ("bye", "Bye {$who}")]);
        let requested = locale("pt-MZ");
        let root = locale("und");
        let und = LocalizedCatalog::new(root.clone(), und);
        let source = LocalizedCatalog::new(locale("en"), source);
        let mut visited = alloc::vec::Vec::new();
        let mut fmt = Formatter::from_lookup(
            &requested,
            |tag| {
                visited.push(tag.clone());
                if *tag == pt.locale {
                    Some(&pt)
                } else {
                    (*tag == root).then_some(&und)
                }
            },
            Some(&source),
        )
        .unwrap();
        assert_eq!(visited, locale_fallback_candidates(&requested));
        for (id, expected) in [
            ("main", &pt.locale),
            ("help", &und.locale),
            ("bye", &source.locale),
        ] {
            let message = fmt.resolve(id).unwrap();
            assert_eq!(message.translation_locale(), Some(expected));
        }
        let mut args = MessageArgs::new();
        assert_eq!(fmt.format_args("main", &args).unwrap(), "Olá");
        assert_eq!(fmt.format_args("help", &args).unwrap(), "Help");
        args.insert("who", "Ada");
        assert_eq!(
            fmt.format_args("bye", &args).unwrap(),
            "Bye \u{2068}Ada\u{2069}"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn source_fallback_uses_english_grammar_and_requested_presentation() {
        let source = localized(
            "en",
            ".input {$n :number} .match $n one {{{$n} item}} * {{{$n} items}}",
        );
        let set = CatalogSet::new(&locale("en"), [source]).unwrap();
        for (tag, n, expected) in [
            ("en", 1, "1 item"),
            ("ja-JP", 1, "1 item"),
            ("fr", 0, "0 items"),
            ("de", 1234, "1.234 items"),
        ] {
            let mut fmt = set.formatter(&locale(tag)).unwrap();
            assert_eq!(fmt.format("main", [("n", n)]).unwrap(), expected, "{tag}");
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn alias_uses_the_returned_translation_language() {
        let english = localized(
            "en",
            ".input {$n :number} .match $n one {{one}} * {{other}}",
        );
        let requested = locale("ja");
        let mut fmt = Formatter::from_lookup(
            &requested,
            |tag| (*tag == requested).then_some(&english),
            None,
        )
        .unwrap();
        assert_eq!(fmt.format("main", [("n", 1)]).unwrap(), "one");
        assert_eq!(
            fmt.resolve("main").unwrap().translation_locale(),
            Some(&english.locale)
        );
        let mut direct = english.formatter(&requested).unwrap();
        assert_eq!(direct.format("main", [("n", 1)]).unwrap(), "one");
    }

    #[cfg(feature = "compile")]
    #[test]
    fn translation_locale_borrows_the_authored_tag_even_when_it_matches_the_request() {
        let english = localized("en", "Help");
        let message = english
            .formatter(&english.locale)
            .unwrap()
            .resolve("main")
            .unwrap();
        assert!(core::ptr::eq(
            message.translation_locale().unwrap(),
            &english.locale
        ));

        let untagged = english.catalog.formatter(&english.locale).unwrap();
        assert_eq!(untagged.resolve("main").unwrap().translation_locale(), None);
    }

    #[cfg(feature = "compile")]
    #[test]
    fn plural_rules_follow_each_message_in_the_same_formatter() {
        let cardinal = ".input {$n :number} .match $n one {{one}} * {{other}}";
        let ordinal = ".input {$n :number select=ordinal} .match $n two {{two}} * {{other}}";
        let set = CatalogSet::new(
            &locale("en"),
            [
                LocalizedCatalog::new(
                    locale("en"),
                    compile_messages(&[("source", cardinal), ("rank", ordinal)]),
                ),
                LocalizedCatalog::new(
                    locale("fr"),
                    compile_messages(&[("local", cardinal), ("rang", ordinal)]),
                ),
            ],
        )
        .unwrap();
        let mut fmt = set.formatter(&locale("fr-CA")).unwrap();
        let source = fmt.prepare("source", ["n"]).unwrap();
        let rank = fmt.resolve("rank").unwrap();
        let mut args = MessageArgs::new();
        args.insert("n", 2);
        for _ in 0..2 {
            assert_eq!(fmt.format("local", [("n", 0)]).unwrap(), "one");
            assert_eq!(source.format(&mut fmt, &[0.into()]).unwrap(), "other");
            assert_eq!(fmt.format("rang", [("n", 2)]).unwrap(), "other");
            assert_eq!(fmt.format_resolved(rank, &args).unwrap(), "two");
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn locale_extensions_control_number_presentation_across_fallback() {
        let set = CatalogSet::new(&locale("en"), [localized("en", "{$n :number}")]).unwrap();
        for (tag, expected) in [("en-u-nu-arab", "١,٢٣٤"), ("ar-EG-u-nu-latn", "1,234")] {
            let locale = locale(tag);
            for mut fmt in [
                set.formatter(&locale).unwrap(),
                set.source().catalog.formatter(&locale).unwrap(),
            ] {
                let text = fmt.format("main", [("n", 1234)]).unwrap();
                assert_eq!(
                    text.trim_matches(['\u{2067}', '\u{2069}']),
                    expected,
                    "{tag}"
                );
            }
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn explicit_options_override_locale_preferences_for_one_expression() {
        let catalog =
            Catalog::compile_str("{$n :number} {$n :number numberingSystem=latn} {$n :number}")
                .unwrap();
        let mut fmt = catalog.formatter(&locale("en-u-nu-arab")).unwrap();
        assert_eq!(
            fmt.format("main", [("n", 1234)]).unwrap(),
            "١,٢٣٤ 1,234 ١,٢٣٤"
        );
    }

    #[cfg(all(feature = "compile", feature = "percent"))]
    #[test]
    fn percent_keeps_locale_numbering_system() {
        let catalog = Catalog::compile_str("{$n :percent} {$n :number style=percent}").unwrap();
        let mut fmt = catalog.formatter(&locale("en-u-nu-arab")).unwrap();
        assert_eq!(
            fmt.format("main", [("n", 1)])
                .unwrap()
                .matches("١٠٠")
                .count(),
            2
        );
    }

    #[cfg(all(feature = "compile", feature = "datetime"))]
    #[test]
    fn datetime_fields_keep_locale_hour_cycle_unless_overridden() {
        let catalog = Catalog::compile_str(
            "{$t :datetime hour=2-digit minute=2-digit} {$t :datetime hour=2-digit minute=2-digit hourCycle=h12}"
        ).unwrap();
        let mut fmt = catalog.formatter(&locale("en-US-u-hc-h23")).unwrap();
        let text = fmt.format("main", [("t", "2026-01-01T15:45:00")]).unwrap();
        assert!(text.starts_with("15:45 ") && text.ends_with("PM"), "{text}");
    }

    #[cfg(feature = "compile")]
    #[test]
    fn borrowed_lookup_keeps_requested_number_format_on_source_fallback() {
        let source = localized("en", "Price {$amount :number}");
        let mut fmt = Formatter::from_lookup(&locale("de-DE"), |_| None, Some(&source)).unwrap();
        let mut args = MessageArgs::new();
        args.insert("amount", 12345_i64);
        assert_eq!(fmt.format_args("main", &args).unwrap(), "Price 12.345");
        assert_eq!(
            Formatter::from_lookup(&locale("de-DE"), |_| None, None).unwrap_err(),
            FormatError::Trap(Trap::MissingLocaleCatalog)
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_message_level_fallback_across_catalogs() {
        // pt-MZ CLDR chain: pt-MZ → pt-PT → pt → und
        let catalogs = CatalogSet::new(
            &locale("pt"),
            [
                // pt-PT only has "greeting"
                LocalizedCatalog::new(locale("pt-PT"), compile_messages(&[("greeting", "Olá")])),
                // pt has both "greeting" and "farewell"
                LocalizedCatalog::new(
                    locale("pt"),
                    compile_messages(&[("greeting", "Oi"), ("farewell", "Tchau")]),
                ),
            ],
        )
        .expect("catalog set");
        let mut formatter = catalogs
            .formatter(&locale("pt-MZ"))
            .expect("lookup formatter");
        let args = MessageArgs::new();

        // "greeting" found in pt-PT (first catalog in chain)
        assert_eq!(
            formatter.format_args("greeting", &args).expect("format"),
            "Olá"
        );
        // "farewell" not in pt-PT, falls back to pt (second catalog)
        assert_eq!(
            formatter.format_args("farewell", &args).expect("format"),
            "Tchau"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_fallback_resolves_args_against_matched_catalog() {
        let catalogs = CatalogSet::new(
            &locale("pt"),
            [
                // pt-PT has "greeting" (literal only — "recipient" is NOT interned)
                LocalizedCatalog::new(locale("pt-PT"), compile_messages(&[("greeting", "Olá")])),
                // pt has "farewell" which uses $recipient (interned in pt's string pool)
                LocalizedCatalog::new(
                    locale("pt"),
                    compile_messages(&[("farewell", "Adeus { $recipient }")]),
                ),
            ],
        )
        .expect("catalog set");
        let mut formatter = catalogs
            .formatter(&locale("pt-MZ"))
            .expect("lookup formatter");
        let mut args = MessageArgs::new();
        args.insert("recipient", "Ada");

        // If args resolved against pt-PT (bug), "recipient" would not be
        // interned and silently dropped, producing fallback "{$recipient}".
        assert_eq!(
            formatter.format_args("farewell", &args).expect("format"),
            "Adeus \u{2068}Ada\u{2069}"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn set_streams_markup_and_diagnostics_from_the_matched_catalog() {
        #[derive(Default)]
        struct RichText(String);
        impl FormatSink for RichText {
            fn literal(&mut self, text: &str) {
                self.0.push_str(text);
            }
            fn expression(&mut self, text: &str) {
                self.0.push_str(text);
            }
            fn markup_open(&mut self, name: &str, _: &[FormatOption<'_>]) {
                self.0.push_str(&alloc::format!("<{name}>"));
            }
            fn markup_close(&mut self, name: &str, _: &[FormatOption<'_>]) {
                self.0.push_str(&alloc::format!("</{name}>"));
            }
        }
        let catalogs = CatalogSet::new(
            &locale("fr"),
            [
                LocalizedCatalog::new(locale("fr-CA"), compile_messages(&[("bye", "Salut")])),
                LocalizedCatalog::new(
                    locale("fr"),
                    compile_messages(&[("welcome", "Bonjour {#b}{$name}{/b} {$extra}")]),
                ),
            ],
        )
        .unwrap();
        let mut formatter = catalogs.formatter(&locale("fr-CA")).unwrap();
        let welcome = formatter.resolve("welcome").unwrap();
        let mut args = MessageArgs::new();
        args.insert("name", "Ada");
        let mut rich = RichText::default();
        let mut errors = alloc::vec::Vec::new();
        formatter
            .stream_to(welcome, &args, &mut rich, Some(&mut errors))
            .unwrap();
        assert_eq!(
            rich.0,
            "Bonjour <b>\u{2068}Ada\u{2069}</b> \u{2068}{$extra}\u{2069}"
        );
        assert_eq!(errors, [FormatError::MissingArg("extra".into())]);

        args.insert("extra", "!");
        let mut text = String::from("FR: ");
        errors.clear();
        formatter
            .stream_to(welcome, &args, &mut text, Some(&mut errors))
            .unwrap();
        assert_eq!(text, "FR: Bonjour \u{2068}Ada\u{2069} \u{2068}!\u{2069}");
        assert!(errors.is_empty());
    }

    #[cfg(feature = "compile")]
    #[test]
    fn target_features_control_builtin_registration() {
        for (source, name, enabled) in [
            ("{$v :number}", "number", true),
            ("{$v :percent}", "percent", cfg!(feature = "percent")),
            (
                "{$v :currency currency=USD}",
                "currency",
                cfg!(feature = "currency"),
            ),
            ("{|2024-05-01| :date}", "date", cfg!(feature = "datetime")),
            ("{$v :vendor:unknown}", "vendor:unknown", false),
        ] {
            let catalog = Catalog::compile_str(source).unwrap();
            let mut formatter = catalog.formatter(&locale("en")).unwrap();
            let unsupported = formatter.unsupported_functions();
            if enabled {
                assert!(unsupported.is_empty());
            } else {
                assert_eq!(unsupported, [name]);
            }
            let result = formatter.format("main", [("v", 42_i64)]);
            if enabled {
                assert!(result.is_ok(), "{source}: {result:?}");
            } else {
                let error = result.unwrap_err();
                assert_eq!(
                    error,
                    FormatError::UnknownFunction {
                        name: name.into(),
                        fn_id: 0
                    }
                );
                assert_eq!(
                    alloc::format!("{error}"),
                    alloc::format!("unknown function :{name}")
                );
                assert!(
                    formatter
                        .format_best_effort("main", [("v", 42_i64)])
                        .unwrap()
                        .contains('{')
                );
            }
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn percent_style_requires_a_feature_even_when_number_is_available() {
        let catalog = Catalog::compile_str("{$n :number style=percent}").unwrap();
        let mut formatter = catalog.formatter(&locale("en")).unwrap();
        assert!(formatter.unsupported_functions().is_empty());
        let args = [("n", 1250)];
        let result = formatter.format("main", args);
        if cfg!(feature = "percent") {
            assert_eq!(result.unwrap(), "125,000%");
        } else {
            let error = result.unwrap_err();
            assert_eq!(
                error,
                FormatError::Function(MessageFunctionError::UnsupportedOperation(
                    UnsupportedOperation::PercentStyle,
                ))
            );
            assert!(
                alloc::format!("{error}")
                    .contains("style=percent requires the `percent` Cargo feature")
            );
            assert!(
                formatter
                    .format_best_effort("main", args)
                    .unwrap()
                    .contains("{$n}")
            );
        }
        let invalid = Catalog::compile_str("{$n :number style=$style}").unwrap();
        let mut formatter = invalid.formatter(&locale("en")).unwrap();
        let args = [("n", Value::from(1)), ("style", Value::from("typo"))];
        assert_eq!(
            formatter.format("main", args),
            Err(FormatError::Function(MessageFunctionError::BadOption))
        );
    }

    #[cfg(feature = "compile")]
    fn compile_and_format(source: &str, args: &MessageArgs<'_>) -> String {
        let catalog = Catalog::compile_str(source).expect("compile");
        let mut formatter = catalog.formatter(&locale("en-US")).expect("formatter");
        formatter.format_args("main", args).expect("format")
    }

    #[cfg(feature = "compile")]
    #[test]
    fn compile_integer_large_float_uses_shortest_representation() {
        let args = MessageArgs::new();
        assert_eq!(
            compile_and_format("{1e23 :integer}", &args),
            "100,000,000,000,000,000,000,000"
        );
        assert_eq!(
            compile_and_format("{1e24 :integer}", &args),
            "1,000,000,000,000,000,000,000,000"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn compile_number_large_float_uses_shortest_representation() {
        let args = MessageArgs::new();
        assert_eq!(
            compile_and_format("{1e23 :number}", &args),
            "100,000,000,000,000,000,000,000"
        );
        assert_eq!(
            compile_and_format("{1e24 :number}", &args),
            "1,000,000,000,000,000,000,000,000"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn compile_number_negative_zero_sign_display() {
        let args = MessageArgs::new();
        assert_eq!(
            compile_and_format("{-0.0 :number signDisplay=always}", &args),
            "-0"
        );
        assert_eq!(
            compile_and_format("{-0.0 :number signDisplay=never}", &args),
            "0"
        );
        assert_eq!(
            compile_and_format("{-0.0 :number signDisplay=auto}", &args),
            "-0"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn compile_offset_large_negative_sign_display_never() {
        let args = MessageArgs::new();
        assert_eq!(
            compile_and_format("{-1e23 :offset subtract=1 signDisplay=never}", &args),
            "100,000,000,000,000,000,000,001"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn formatter_host_locale_independent_of_catalog() {
        // Bare numeric expressions use the formatter host's locale even
        // though the catalog itself has no locale.
        let catalog = Catalog::compile_str("{ $n }").expect("compile");

        let mut formatter = catalog.formatter(&locale("fr")).expect("formatter");

        let mut args = MessageArgs::new();
        args.insert("n", 1_000_000.5);

        let result = formatter.format_args("main", &args).expect("format");

        assert_eq!(result, "\u{2068}1\u{202f}000\u{202f}000,5\u{2069}");
    }

    #[cfg(feature = "compile")]
    #[test]
    fn bare_integer_interpolation_uses_locale_grouping() {
        let catalog = Catalog::compile_str("{ $n }").expect("compile");
        let mut formatter = catalog.formatter(&locale("en-US")).expect("formatter");
        let mut args = MessageArgs::new();
        args.insert("n", 1_000_i64);

        assert_eq!(
            formatter.format_args("main", &args).expect("format"),
            "\u{2068}1,000\u{2069}"
        );
    }
}
