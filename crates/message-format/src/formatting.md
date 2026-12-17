# Format a message

Enable `compile` alongside the default features to start from MF2 text.

```rust
# #[cfg(feature = "compile")]
# {
use message_format::{Catalog, locale};

let catalog = Catalog::compile_str(locale!("en"), "Hello, {$name}!")?;
let mut formatter = catalog.formatter(catalog.locale())?;
let text = formatter.format("main", [("name", "Ada")])?;

assert_eq!(text, "Hello, \u{2068}Ada\u{2069}!");
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

A [`Catalog`] holds messages in one language. Use [`locale!`] for a fixed
language or parse a tag into a [`Locale`] at run time. A [`Formatter`] borrows
the catalog and keeps presentation data between calls. `compile_str` gives a single message the ID `main`.
The invisible characters around Ada isolate the name for bidirectional
display. Set `CompileOptions::default_bidi_isolation` to `false` if your
renderer already handles isolation.

## Supply arguments and handle errors

[`Formatter::format`] returns an error if a required argument is missing.
Use [`Formatter::format_best_effort`] to keep a visible placeholder.
Both return [`FormatError::UnknownMessageId`] for an unknown ID.
The same convention applies to buffers, resolved messages and prepared
messages. Choose the method ending in `_best_effort` to keep fallback text.

Pass strings or numbers directly. For mixed types, use [`Value`].
For exact decimal inputs, parse text such as `"1.00"` into a [`Decimal`]
to preserve trailing zeros for formatting and plural selection.
For messages without arguments, use [`NO_ARGS`] as in
`formatter.format("help.title", NO_ARGS)?`.

```rust
# #[cfg(feature = "compile")]
# {
use message_format::{Catalog, FormatError, Value, locale};

let catalog = Catalog::compile_str(locale!("en"), "{$name} ordered {$count :number} items.")?;
let mut formatter = catalog.formatter(catalog.locale())?;
let args = [("name", Value::from("Ada")), ("count", Value::from(1200))];
assert!(formatter.format("main", args)?.contains("1,200"));

let missing = [("name", "Ada")];
assert_eq!(formatter.format("main", missing), Err(FormatError::MissingArg("count".into())));
assert!(formatter.format_best_effort("main", missing)?.contains("{$count}"));
# }
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Ship translations with an application

The [embedded example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog)
compiles JSON translations in `build.rs` with `compiler::write_catalogs`
(`compile` and `std`). The application needs only the formatter features.

```ignore
let catalogs = message_format::include_catalogs!("cart")?;
let mut formatter = catalogs.formatter(&"fr-CA".parse()?)?;
let greeting = formatter.format("welcome", [("name", "Ada")])?;
```

Load the [`CatalogSet`] once. Each [`CatalogSet::formatter`] searches for
each message in the requested locale, its CLDR parents and finally the
source translation. Plural rules follow the translation that supplied each
message. Numbers and dates use the full requested locale. For example,
an English fallback shown in German can say `1.234 items`, and the same
fallback shown in Japanese still says `1 item`. To check which translation
supplied a message, call [`Formatter::resolve`] and inspect
[`ResolvedMessage::translation_locale`].

When accepting an override catalog, call [`Formatter::unsupported_functions`]
to check which function names this build cannot resolve before rendering.

Share catalogs across threads and create a formatter per worker. Enable
`sync` to move a formatter between threads. Each call needs mutable access.

## Other entry points

| When you need | Use |
| --- | --- |
| One embedded catalog | [`Catalog::from_static`] |
| A reusable argument buffer | [`MessageArgs`] and [`Formatter::format`] |
| Repeated calls with the same argument names | [`Formatter::prepare`] |
| Typed methods generated from a catalog | `compiler::RustMessages` and [`messages!`] |
| Markup, number fields or diagnostics alongside text | [`Formatter::stream_to`] and the [`parts`] module |
| Custom functions or a custom host | [`host`] |
