# message-format

Compile MessageFormat 2 translations into binary catalogs and format them in Rust.

## Format a single message

This example uses the unreleased API. Enable the compiler for messages you receive at runtime.

```toml
[dependencies]
message-format = { git = "https://github.com/forest-rs/message-format", features = ["compile"] }
```

```rust
use message_format::{Catalog, locale};

let catalog = Catalog::compile_str(locale!("en"), "Hello, {$name}!").unwrap();
let mut formatter = catalog.formatter(catalog.locale()).unwrap();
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
let catalogs = message_format::include_catalogs!("cart")?;
let formatter = catalogs.formatter(&"fr-CA".parse()?)?;
let mut messages = Messages::new(formatter);
let greeting = messages.welcome("Ada")?;
let mut label = String::new();
messages.items_to(42, &mut label, None)?;
```

The [build script](https://github.com/forest-rs/message-format/blob/main/examples/embedded-catalog/build.rs)
uses `RustMessages` to generate typed methods from the source translation.
It checks for unexpected arguments in the regional translation, then calls
`compiler::write_catalogs` to embed both catalogs. Only the build script
needs `compile`, `std` and the JSON adapter. The application loads the set
once and borrows it for each request.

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
