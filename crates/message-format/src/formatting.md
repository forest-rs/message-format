# Embed translations at build time

For translations shipped with an application, enable `compile` on the
`message-format` build dependency. A build script can compile one catalog per
locale into Cargo's `OUT_DIR`. In the application, load the embedded bytes with
[`CatalogSet::from_static`] once. Call [`CatalogSet::formatter`] for each
request. For a single embedded catalog use [`Catalog::from_static`].
The application needs only the runtime, available with the default features.

The [embedded catalog example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog)
uses `compiler::RustMessages` to generate a [`messages!`] declaration from
the source locale. Use `messages.welcome("Ada")` for strict text and
`messages.welcome_to("Ada", &mut sink, None)` to stream structured output.
You can also write the declaration yourself to control argument order.

# Compile a message at runtime

Enable the `compile` feature on the application dependency for this example.

```rust
# #[cfg(all(feature = "compile", feature = "icu"))]
# {
use message_format::Catalog;

let catalog = Catalog::compile_str("Hello, {$name}!").unwrap();
let mut formatter = catalog.formatter(&"en".parse().unwrap()).unwrap();
let greeting = formatter.format("main", [("name", "Ada")]).unwrap();
assert_eq!(greeting, "Hello, \u{2068}Ada\u{2069}!");
# }
```

`Catalog::compile_str` assigns the ID `main` to the single message.
[`Formatter::format`]
borrows the input and returns an error if the message needs a missing argument.
Use [`Formatter::format_best_effort`] for best-effort output instead.

By default the compiler isolates placeholders for bidirectional display.
The two controls in the greeting are invisible. If your rendering system
handles direction itself, set `default_bidi_isolation: false` in
`CompileOptions` or pass `--no-bidi-isolation` to the CLI when compiling.
Explicit `u:dir` annotations still apply.

# Fall back across locales

A [`CatalogSet`] creates a multi-catalog formatter with message-level
fallback. All catalogs whose locale appears in the CLDR fallback chain for
the requested locale are searched in order, so a message missing from a
more-specific catalog can still be found in a less-specific one.

```rust
# #[cfg(all(feature = "compile", feature = "icu"))]
# {
use message_format::{Catalog, CatalogSet, LocalizedCatalog, Locale, MessageArgs, compiler::CompileOptions};

let fr: Locale = "fr".parse().unwrap();
let en: Locale = "en".parse().unwrap();
let fr_catalog = Catalog::compile("Salut { $name }", CompileOptions::default()).unwrap();
let en_catalog = Catalog::compile("Hello { $name }", CompileOptions::default()).unwrap();

let requested: Locale = "fr-CA".parse().unwrap();
let catalogs = CatalogSet::new(
    &"en".parse().unwrap(),
    [LocalizedCatalog::new(fr, fr_catalog), LocalizedCatalog::new(en, en_catalog)],
).unwrap();
let mut formatter = catalogs.formatter(&requested).unwrap();
let mut args = MessageArgs::new();
args.insert("name", "Ada");
assert_eq!(formatter.format_by_id("main", &args).unwrap(), "Salut \u{2068}Ada\u{2069}");
# }
```

# Threads

[`Catalog`] is always `Send + Sync`. Enable `sync` to move a
[`Formatter`] between threads or keep one in a shared pool.
This opts into ICU4X's atomic reference counting and works without `std`
on targets with pointer-sized atomics. Formatting requires mutable access,
so use one formatter per worker for concurrent requests.

# Choosing a formatting method

Use [`Formatter::format`] for strict text or [`Formatter::format_best_effort`]
to keep fallback output. With a
reusable [`MessageArgs`] buffer, use [`Formatter::format_by_id`] for best-effort text or
[`Formatter::format_by_id_strict`] when a formatting diagnostic
should trigger your own fallback. For repeated calls, resolve the message
once with [`Formatter::resolve`]. If the argument names are also
fixed, [`Formatter::prepare`] lets you supply just the values.
[`Formatter::format_to`] accepts a reusable string or a custom
[`FormatSink`] for markup. Supply a [`DiagnosticsSink`]
to distinguish clean output from successful fallback rendering.
See the [recovery example](Formatter::format_to) for a retry
after a missing argument.
