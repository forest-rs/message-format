# message-format

Compile MessageFormat 2 translations into binary catalogs and format them in Rust.

## Format a single message

Enable the compiler for messages you receive at runtime.

```toml
[dependencies]
message-format = { version = "0.1", features = ["compile"] }
```

```rust
use message_format::Catalog;

let catalog = Catalog::compile_str("Hello, {$name}!").unwrap();
let mut formatter = catalog.formatter(&"en".parse().unwrap()).unwrap();
let greeting = formatter.format("main", [("name", "Ada")]).unwrap();
assert_eq!(greeting, "Hello, \u{2068}Ada\u{2069}!");
```

`compile_str` names the message `main`. The two invisible Unicode controls
isolate the name for bidirectional display. Reuse the formatter across calls.
Use `format_best_effort` for best-effort output if a missing argument should render
as a placeholder.

## Embed translations in an application

Run the [embedded catalog example](https://github.com/forest-rs/message-format/tree/main/examples/embedded-catalog) from the workspace root.

```sh
cargo run -p embedded-catalog
```

The application requests Canadian French. It prints `Allô Ada !` from the
regional catalog and finds `Aide` and `Articles : 42` in the French source catalog.

```rust,ignore
let formatter = catalogs.formatter(&"fr-CA".parse()?)?;
let mut messages = Messages::new(formatter);
let greeting = messages.welcome("Ada")?;
let mut label = String::new();
messages.items_to(42, &mut label, None)?;
```

The [build script](https://github.com/forest-rs/message-format/blob/main/examples/embedded-catalog/build.rs)
generates the Rust methods from the French source catalog.

```rust,ignore
use message_format::compiler::RustMessages;

let helpers = RustMessages::new("Messages")
    .strip_prefix("cart.")
    .argument_type("count", "i64")
    .generate(&parent)?;
fs::write(out.join("messages.rs"), helpers)?;
```

Use `include!(concat!(env!("OUT_DIR"), "/messages.rs"));` in the application.
Arguments default to `&str` in alphabetical order by normalized name. The
`messages!` macro binds each message on first use. The text method rejects
incomplete output. Its `_to` companion reuses the same binding to stream
to a string or a structured `FormatSink` with optional diagnostics.

For full control over parameter order and types, write a `messages!`
declaration by hand and check it with `parent.check_inputs(Messages::INPUTS)?`.

The example's `build.rs` tracks two JSON files and compiles each to a separate
`.mfcat` file in Cargo's `OUT_DIR`. The application embeds those bytes with
`include_bytes!` and verifies them once with `CatalogSet::from_static`. Each
formatter borrows its catalogs from the set. Only the build
script needs the `compile` feature and the JSON adapter.

The build script calls `regional.unexpected_arguments(&parent)` before
compilation. For example, changing `$name` to `$user` in the regional greeting
fails the build and reports both message locations. Regional translations may
omit arguments or whole messages. The check compares argument names only for
message IDs present in both catalogs.

To check what the application depends on, run
`cargo tree -p embedded-catalog -e normal,features`.

## Choosing features

Defaults include all built-ins and `std`. With `default-features = false`,
choose `compile` for build scripts or `icu` for localized numbers, plurals
and text. Add `currency`, `percent` or `datetime` as needed. Each enables
`icu` and works with `no_std` and allocation. Without these features the
VM accepts custom hosts and still normalizes names.

## Minimum supported Rust version

The four published crates require Rust 1.88 or later.

## Changelogs

- [`message-format`](https://github.com/forest-rs/message-format/blob/main/crates/message-format/CHANGELOG.md)
- [`message-format-resource-json`](https://github.com/forest-rs/message-format/blob/main/crates/message-format-resource-json/CHANGELOG.md)
- [`message-format-resource-toml`](https://github.com/forest-rs/message-format/blob/main/crates/message-format-resource-toml/CHANGELOG.md)
- [`message-format-cli`](https://github.com/forest-rs/message-format/blob/main/apps/message-format-cli/CHANGELOG.md)

## Workspace

- `message-format`: `no_std` core crate containing a runtime (`message_format::runtime`) for loading verified catalogs and formatting messages, plus an optional compiler (`message_format::compiler`, behind the `compile` feature) for compiling source text to binary catalog bytes.
- `message-format-resource-json`: JSON resource adapters over the compiler resource model.
- `message-format-resource-toml`: TOML resource adapter over the compiler resource model.
- `message-format-conformance`: conformance harness for fixtures and golden tests.
- `apps/message-format-cli`: CLI for compiling explicit resource-adapter inputs into one binary catalog.

## CLI

Validate a resource container without writing a catalog:

```sh
cargo run -p message-format-cli -- compile --check \
  --input-format resource-toml \
  messages/app.toml
```

Validate custom functions with a host-agnostic manifest:

```sh
cargo run -p message-format-cli -- compile --check \
  --input-format resource-toml \
  --functions functions.toml \
  messages/app.toml
```

Minimal manifest example:

```toml
[functions.string]
format = true
select = true

[functions."app:link"]
format = true
operand = "string"

[functions."app:link".options.href]
value = "either"
required = true
```

Compile a project-owned TOML resource container:

```sh
cargo run -p message-format-cli -- compile \
  --input-format resource-toml \
  -o app.mfcat \
  messages/app.toml
```

Compile a flat JSON resource catalog:

```sh
cargo run -p message-format-cli -- compile \
  --input-format json-flat \
  -o app.mfcat \
  messages/app.json
```

Compile a Chrome-style `messages.json` resource catalog:

```sh
cargo run -p message-format-cli -- compile \
  --input-format json-chrome \
  -o app.mfcat \
  messages/app.messages.json
```

For a single raw MF2 message string, use the compiler module directly
(`message_format::compiler::compile_str` with the `compile` feature, or
`message_format::Catalog::compile_str`). The CLI operates on explicit
resource/container formats rather than guessing message ids from raw MF2 text.

## Specs

- `spec/catalog-binary-format.md`: current binary catalog wire layout and compatibility intent.
- `spec/default-semantics.md`: strict default behavior for missing args, unknown functions, and select defaults.

## Docs

- `docs/architecture-boundaries.md`: module ownership boundaries and pipeline invariants.
- `docs/error-model.md`: compile/load/format error contracts across modules.
- `docs/runtime-vm-semantics.md`: VM execution invariants and host/error contracts.
- `CONTRIBUTING.md`: contributor workflow, gates, and commit conventions.
