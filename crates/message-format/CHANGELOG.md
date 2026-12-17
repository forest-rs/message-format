<!-- Instructions

This changelog follows the patterns described here: <https://keepachangelog.com/en/>.

Subheadings to categorize changes are `added, changed, deprecated, removed, fixed, security`.

-->

# Changelog

The latest release notes for `message-format` are for [0.2.0](#020-2026-12-17).

## [Unreleased]

## [0.2.0][] (2026-12-17)

### Added

- Import `message_format::Decimal` for exact decimal arguments without
  selecting a matching version of `fixed_decimal` yourself.
- Pass `usize` and `u64` directly to application formatters, including
  `items.len()`. Values above `i64::MAX` stay exact and follow locale
  grouping. Pass identifiers as strings for ungrouped text.
- Inspect `ResolvedMessage::translation_locale()` to see which translation
  supplied a message after fallback.
- Use `formatter.format(id, NO_ARGS)` for messages without arguments.
- Check the active catalogs for missing function names before rendering
  with `Formatter::unsupported_functions`.
- Generate an embedded translation set with `compiler::write_catalogs`
  (`compile` and `std`) and load it with `include_catalogs!`.

### Behavior changes

These calls can still compile and produce different results.

- `PreparedMessage::format` now returns an error for incomplete output.
  Use `format_best_effort` to keep placeholders.
- `CatalogSet::formatter` selects plurals in the language of each matched
  translation. An English fallback for a Japanese request now says `1 item`
  instead of `1 items`.
- Numbers and dates use the requested locale even during fallback. Unicode
  preferences now survive lookup, so `en-u-nu-arab` renders 1234 as `١,٢٣٤`.

### Migrating from 0.1

- `FormatError::UnknownFunction { name, fn_id }` now includes the function
  name without the leading colon. Match `{ name, .. }` for diagnostics.
  The numeric ID is local to the catalog that supplied the message.
- Default features still provide all built-ins. If you disabled defaults,
  enable `icu` for the application formatter, then add `datetime`, `currency`
  and `percent` as needed. Build scripts and resource adapters can compile
  catalogs with just `compile`. The catalog wire format is unchanged.
- Import `Formatter`, `Value`, `OwnedValue`, errors and
  `locale_fallback_candidates` from the crate root. `MessageFormatter` is now
  `Formatter`. Use `catalog.formatter(&locale)` for a single catalog.
- For custom functions, replace `runtime::Catalog` with `host::Program`
  and `runtime::Formatter` with `host::Executor`. Use `Executor::from_catalogs`
  for the old `MultiFormatter::new` and `host::MessageHandle` for both.
  For loaded translations, replace `&entry.catalog` with `entry.program()`
  to borrow the verified program for a custom host.
  The VM is private. Catalog inspection and assembly live in `host::bytecode`.
- Import `FormatSink`, `DiagnosticsSink` and structured output types from
  `message_format::parts`.
- Add a catch-all arm when matching `CompileError`, `CatalogError`,
  `FormatError`, `MessageFunctionError` or `UnsupportedOperation`. The same
  applies to `host::{Trap, HostCallError, ImplementationFailure, Value}` and
  `parts::FormattedValueKind`. This lets features and compatible releases
  add variants without breaking callers.
- When `percent` is disabled, `style=percent` reports
  `UnsupportedOperation::PercentStyle` during rendering. Include this case
  when matching `UnsupportedOperation`. Invalid styles still report `BadOption`.
- Use `Value::from(42)` and `Value::from("Ada")` for mixed application
  arguments. Replace matches on `Value::Str` with `value.as_str()`.
  Use `host::Value` for custom hosts and runtime argument buffers.
  Application formatters no longer accept catalog offsets or VM results.
- Use `formatter.format(id, args)` for strict text and
  `formatter.format_best_effort(id, args)` for placeholders. Both accept
  name/value pairs or a borrowed `MessageArgs` buffer, replacing the
  `format_named` and `format_by_id` families.
- For a resolved message, call `message.format(&mut formatter, args)`
  or `message.format_best_effort(&mut formatter, args)`. The binding
  borrows the selected translation. Resolve or prepare it again after changing
  fallback chains. A different winning catalog or slot now returns
  `FormatError::IncompatibleFormatter(id)` before any output.
- Replace `format_to` with `stream_to` on `host::Executor` and application
  types. Call it on
  the formatter with an ID or on a resolved or prepared message with
  `&mut formatter`. Streaming reports recoverable errors through an optional
  diagnostics sink and can leave partial output on fatal errors.
- Rename `PreparedMessage::format_strict` to `format`. Generated text methods
  remain strict.
- Replace `CatalogBundle::new(entries, &requested)` with
  `let set = CatalogSet::new(&source, entries)?;` followed by
  `set.formatter(&requested)?`. Keep the set alive while formatting.
  It requires a source translation and rejects duplicate locales.
  For fallible loaders, fetch the catalogs first and use
  `Formatter::from_lookup` to borrow them without an implicit source.
  `CatalogBundle::from_lookup` and `LookupError` have been removed.
- Pass the translation language first when compiling or loading a catalog,
  as in `Catalog::compile_str(locale!("en"), source)?`. The reader's locale
  still goes to `catalog.formatter(&requested)`. This also replaces
  `LocalizedCatalog::new`. Use `catalog.locale()` to read its language.
- `CatalogSet::get`, `source` and `Formatter::from_lookup` now use
  `&Catalog` directly. For multi-message builds use `compiler::CatalogBuilder`
  and load its bytes with `Catalog::from_vec`.
- Use `Catalog::message_ids` and `Catalog::contains` for coverage checks.

## [0.1.0][] (2026-12-14)

This release has an [MSRV][] of 1.88.

This is the initial release.

### Added

- Compile MessageFormat 2 messages into binary catalogs with the `compile`
  feature. Load verified catalogs from embedded bytes or owned buffers.
- Format numbers, currencies, percentages, dates and times with ICU4X.
  Select variants by plural category or exact value and isolate placeholders
  for bidirectional display by default.
- Load translations once with `CatalogSet`. Fall back to a parent locale or
  the source catalog when a translation omits a message.
- Generate typed Rust methods from a source catalog with `RustMessages` in
  `build.rs`, or declare them with `messages!`. Both text and streaming
  methods reuse the same prepared binding.
- Format strict or best-effort text, or stream markup, localized values and
  individual number fields to a `FormatSink`. Collect recoverable errors
  separately with a `DiagnosticsSink`.
- Check message IDs and input names across translations. Validate custom
  function calls against a manifest and implement functions with a host.
- Use the runtime and compiler with `no_std` and allocation. Enable `sync`
  to move formatters between threads.

[Unreleased]: https://github.com/forest-rs/message-format/compare/message-format-0.2.0...HEAD
[0.2.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.2.0
[0.1.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.1.0

[MSRV]: https://github.com/forest-rs/message-format#minimum-supported-rust-version
