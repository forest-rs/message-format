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
#![doc = "Message-format runtime and optional compiler APIs."]

//! # Embed translations at build time
//!
//! For translations shipped with an application, enable `compile` on the
//! `message-format` build dependency. A build script can compile one catalog per
//! locale into Cargo's `OUT_DIR`. In the application, load the embedded bytes with
//! [`CatalogSet::from_static`] once. Call [`CatalogSet::formatter`] for each
//! request. For a single embedded catalog use [`Catalog::from_static`].
//! The application needs only the runtime, available with the default features.
//!
//! The [embedded catalog example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog)
//! uses `compiler::RustMessages` to generate a [`messages!`] declaration from
//! the source locale. Use `messages.welcome("Ada")` for strict text and
//! `messages.welcome_to("Ada", &mut sink, None)` to stream structured output.
//! You can also write the declaration yourself to control argument order.
//!
//! # Compile a message at runtime
//!
//! Enable the `compile` feature on the application dependency for this example.
//!
//! ```rust
//! # #[cfg(feature = "compile")]
//! # {
//! use message_format::Catalog;
//!
//! let catalog = Catalog::compile_str("Hello, {$name}!").unwrap();
//! let mut formatter = catalog.formatter(&"en".parse().unwrap()).unwrap();
//! let greeting = formatter.format("main", [("name", "Ada")]).unwrap();
//! assert_eq!(greeting, "Hello, \u{2068}Ada\u{2069}!");
//! # }
//! ```
//!
//! `Catalog::compile_str` assigns the ID `main` to the single message.
//! [`Formatter::format`]
//! borrows the input and returns an error if the message needs a missing argument.
//! Use [`Formatter::format_best_effort`] for best-effort output instead.
//!
//! By default the compiler isolates placeholders for bidirectional display.
//! The two controls in the greeting are invisible. If your rendering system
//! handles direction itself, set `default_bidi_isolation: false` in
//! `CompileOptions` or pass `--no-bidi-isolation` to the CLI when compiling.
//! Explicit `u:dir` annotations still apply.
//!
//! # Fall back across locales
//!
//! A [`CatalogSet`] creates a multi-catalog formatter with message-level
//! fallback. All catalogs whose locale appears in the CLDR fallback chain for
//! the requested locale are searched in order, so a message missing from a
//! more-specific catalog can still be found in a less-specific one.
//!
//! ```rust
//! # #[cfg(feature = "compile")]
//! # {
//! use message_format::{Catalog, CatalogSet, LocalizedCatalog, Locale, MessageArgs, compiler::CompileOptions};
//!
//! let fr: Locale = "fr".parse().unwrap();
//! let en: Locale = "en".parse().unwrap();
//! let fr_catalog = Catalog::compile("Salut { $name }", CompileOptions::default()).unwrap();
//! let en_catalog = Catalog::compile("Hello { $name }", CompileOptions::default()).unwrap();
//!
//! let requested: Locale = "fr-CA".parse().unwrap();
//! let catalogs = CatalogSet::new(
//!     &"en".parse().unwrap(),
//!     [LocalizedCatalog::new(fr, fr_catalog), LocalizedCatalog::new(en, en_catalog)],
//! ).unwrap();
//! let mut formatter = catalogs.formatter(&requested).unwrap();
//! let mut args = MessageArgs::new();
//! args.insert("name", "Ada");
//! assert_eq!(formatter.format_by_id("main", &args).unwrap(), "Salut \u{2068}Ada\u{2069}");
//! # }
//! ```
//!
//! # Threads
//!
//! [`Catalog`] is always `Send + Sync`. Enable `sync` to move a
//! [`Formatter`] between threads or keep one in a shared pool.
//! This opts into ICU4X's atomic reference counting and works without `std`
//! on targets with pointer-sized atomics. Formatting requires mutable access,
//! so use one formatter per worker for concurrent requests.
//!
//! # Choosing a formatting method
//!
//! Use [`Formatter::format`] for strict text or [`Formatter::format_best_effort`]
//! to keep fallback output. With a
//! reusable [`MessageArgs`] buffer, use [`Formatter::format_by_id`] for best-effort text or
//! [`Formatter::format_by_id_strict`] when a formatting diagnostic
//! should trigger your own fallback. For repeated calls, resolve the message
//! once with [`Formatter::resolve`]. If the argument names are also
//! fixed, [`Formatter::prepare`] lets you supply just the values.
//! [`Formatter::format_to`] accepts a reusable string or a custom
//! [`FormatSink`] for markup. Supply a [`DiagnosticsSink`]
//! to distinguish clean output from successful fallback rendering.
//! See the [recovery example](Formatter::format_to) for a retry
//! after a missing argument.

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

mod accessors;
#[doc(hidden)]
pub use alloc::string::String as __String;
mod args;
mod catalog;
#[cfg(feature = "compile")]
mod catalog_compile;
mod common;
mod formatter;
pub use args::MessageArgs;
pub use catalog::{CatalogSet, CatalogSetError, LocalizedCatalog};
pub use formatter::{Formatter, PreparedMessage};
pub use runtime::{
    Catalog, CatalogError, DiagnosticsSink, FormatDirection, FormatError, FormatField,
    FormatFieldKind, FormatOption, FormatSink, FormattedNumber, FormattedValue, FormattedValueKind,
    MarkupKind, MultiMessageHandle as ResolvedMessage, OwnedValue, Value,
    locale_fallback_candidates,
};

#[cfg(all(test, feature = "sync"))]
#[test]
fn sync_enables_thread_safe_formatters() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<runtime::BuiltinHost>();
    assert_send_sync::<Formatter<'static>>();
}

#[cfg(test)]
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
            .format_by_id("main", &args)
            .expect("format direct");
        let out_str = fmt_str
            .format_by_id("main", &args)
            .expect("format compile_str");
        let out_file = fmt_file.format_by_id("main", &args).expect("format file");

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
            formatter.format_by_id("main", &args).expect("format"),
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
            formatter.format_by_id("main", &args).expect("format"),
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
            formatter.format_by_id("main", &args).expect("format"),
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
            formatter.format_by_id("main", &args).expect("format"),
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
        let mut visited = alloc::vec::Vec::new();
        let mut fmt = Formatter::from_lookup(
            &requested,
            |tag| {
                visited.push(tag.clone());
                if *tag == pt.locale {
                    Some(&pt.catalog)
                } else {
                    (*tag == root).then_some(&und)
                }
            },
            Some(&source),
        )
        .unwrap();
        assert_eq!(visited, locale_fallback_candidates(&requested));
        let mut args = MessageArgs::new();
        assert_eq!(fmt.format_by_id("main", &args).unwrap(), "Olá");
        assert_eq!(fmt.format_by_id("help", &args).unwrap(), "Help");
        args.insert("who", "Ada");
        assert_eq!(
            fmt.format_by_id("bye", &args).unwrap(),
            "Bye \u{2068}Ada\u{2069}"
        );
    }

    #[cfg(feature = "compile")]
    #[test]
    fn source_fallback_uses_requested_plural_rules() {
        let source =
            Catalog::compile_str(".input {$n :number} .match $n one {{singular}} * {{other}}")
                .unwrap();
        let mut args = MessageArgs::new();
        args.insert("n", 1);
        for (tag, expected) in [
            ("en-US", "singular"),
            ("ja-JP", "other"),
            ("und", "other"),
            ("qaa", "other"),
        ] {
            let mut fmt =
                Formatter::from_lookup(&locale(tag), |_| None, Some(&source)).expect("formatter");
            assert_eq!(
                fmt.format_by_id_strict("main", &args).unwrap(),
                expected,
                "{tag}"
            );
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn borrowed_lookup_keeps_requested_number_format_on_source_fallback() {
        let source = Catalog::compile_str("Price {$amount :number}").unwrap();
        let mut fmt = Formatter::from_lookup(&locale("de-DE"), |_| None, Some(&source)).unwrap();
        let mut args = MessageArgs::new();
        args.insert("amount", 12345_i64);
        assert_eq!(fmt.format_by_id("main", &args).unwrap(), "Price 12.345");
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
            formatter.format_by_id("greeting", &args).expect("format"),
            "Olá"
        );
        // "farewell" not in pt-PT, falls back to pt (second catalog)
        assert_eq!(
            formatter.format_by_id("farewell", &args).expect("format"),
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
            formatter.format_by_id("farewell", &args).expect("format"),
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
            .format_to(welcome, &args, &mut rich, Some(&mut errors))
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
            .format_to(welcome, &args, &mut text, Some(&mut errors))
            .unwrap();
        assert_eq!(text, "FR: Bonjour \u{2068}Ada\u{2069} \u{2068}!\u{2069}");
        assert!(errors.is_empty());
    }

    #[cfg(feature = "compile")]
    fn compile_and_format(source: &str, args: &MessageArgs<'_>) -> String {
        let catalog = Catalog::compile_str(source).expect("compile");
        let mut formatter = catalog.formatter(&locale("en-US")).expect("formatter");
        formatter.format_by_id("main", args).expect("format")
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

        let result = formatter.format_by_id("main", &args).expect("format");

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
            formatter.format_by_id("main", &args).expect("format"),
            "\u{2068}1,000\u{2069}"
        );
    }
}
