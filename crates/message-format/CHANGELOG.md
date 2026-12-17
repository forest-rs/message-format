<!-- Instructions

This changelog follows the patterns described here: <https://keepachangelog.com/en/>.

Subheadings to categorize changes are `added, changed, deprecated, removed, fixed, security`.

-->

# Changelog

The latest release notes for `message-format` are for [0.1.0](#010-2026-12-14).

## [Unreleased]

### Added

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
- Import `FormatSink`, `DiagnosticsSink` and structured output types from
  `message_format::parts`.
- Add a catch-all arm when matching `CompileError`, `CatalogError`,
  `FormatError`, `MessageFunctionError` or `UnsupportedOperation`.
  These enums are now non-exhaustive so new diagnostics can be added
  in compatible releases.
- When `percent` is disabled, `style=percent` reports
  `UnsupportedOperation::PercentStyle` during rendering. Include this case
  when matching `UnsupportedOperation`. Invalid styles still report `BadOption`.
- Use `Value::from(42)` and `Value::from("Ada")` for mixed application
  arguments. Replace matches on `Value::Str` with `value.as_str()`.
  Keep `runtime::Value` for custom hosts and runtime argument buffers.
  Application formatters no longer accept catalog offsets or VM results.
- Use `format(id, pairs)` for the former `format_named_strict` and
  `format_best_effort(id, pairs)` for `format_named`. With a `MessageArgs`
  buffer, replace `format_by_id_strict` with `format_args` and `format_by_id`
  with `format_args_best_effort`.
- Rename application calls to `Formatter::format_to` and
  `PreparedMessage::format_to` to `stream_to`. Streaming reports recoverable
  errors through the optional diagnostics sink and can leave partial output
  on fatal errors. Low-level `runtime` formatters keep `format_to`.
- For resolved messages, replace `format_strict` with `format_resolved` and
  `format` with `format_resolved_best_effort`.
  `Formatter::resolve` returns a `ResolvedMessage` borrowing the catalog.
  It rejects a different catalog at the same slot.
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

[Unreleased]: https://github.com/forest-rs/message-format/compare/message-format-0.1.0...HEAD
[0.1.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.1.0

[MSRV]: https://github.com/forest-rs/message-format#minimum-supported-rust-version
