<!-- Instructions

This changelog follows the patterns described here: <https://keepachangelog.com/en/>.

Subheadings to categorize changes are `added, changed, deprecated, removed, fixed, security`.

-->

# Changelog

The latest release notes for `message-format-resource-json` are for [0.2.0](#020-2026-12-17).

## [Unreleased]

## [0.2.0][] (2026-12-17)

### Changed

- Compile resources without enabling ICU formatting on the compiler dependency.

## [0.1.0][] (2026-12-14)

This release has an [MSRV][] of 1.88.

This is the initial release.

### Added

- Read a flat JSON object of message IDs and MessageFormat 2 strings with
  `parse_flat_json_resource`.
- Read the `message` field of each entry in a Chrome-style `messages.json`
  file with `parse_chrome_json_resource`. Write placeholders in MessageFormat 2
  syntax. Chrome placeholder substitutions are not expanded.
- Pass the resulting `ResourceInput` to the compiler. Each message retains
  the location of its quoted JSON value for source maps and diagnostics.

[Unreleased]: https://github.com/forest-rs/message-format/compare/message-format-0.2.0...HEAD
[0.2.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.2.0
[0.1.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.1.0

[MSRV]: https://github.com/forest-rs/message-format#minimum-supported-rust-version
