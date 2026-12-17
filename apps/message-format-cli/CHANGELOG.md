<!-- Instructions

This changelog follows the patterns described here: <https://keepachangelog.com/en/>.

Subheadings to categorize changes are `added, changed, deprecated, removed, fixed, security`.

-->

# Changelog

The latest release notes for `message-format-cli` are for [0.2.0](#020-2026-12-17).

## [Unreleased]

## [0.2.0][] (2026-12-17)

### Changed

- Compile resources without pulling in ICU formatting data.

## [0.1.0][] (2026-12-14)

This release has an [MSRV][] of 1.88.

This is the initial release.

### Added

- Install the `message-format-cli` executable with
  `cargo install message-format-cli --locked`.
- Compile one or more TOML, flat JSON or Chrome-style JSON resources into a
  binary catalog with `message-format-cli compile`. Choose the resource
  format with `--input-format`.
- Validate messages without writing a catalog with `--check`. Supply a
  function manifest with `--functions` to check custom function calls.
- Write a source map with `--source-map` and inspect literal storage with
  `--literal-stats`. Use `--no-bidi-isolation` when the application handles
  bidirectional isolation itself.

[Unreleased]: https://github.com/forest-rs/message-format/compare/message-format-0.2.0...HEAD
[0.2.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.2.0
[0.1.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.1.0

[MSRV]: https://github.com/forest-rs/message-format#minimum-supported-rust-version
