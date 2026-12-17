<!-- Instructions

This changelog follows the patterns described here: <https://keepachangelog.com/en/>.

Subheadings to categorize changes are `added, changed, deprecated, removed, fixed, security`.

-->

# Changelog

The latest release notes for `message-format-resource-toml` are for [0.2.0](#020-2026-12-17).

## [Unreleased]

## [0.2.0][] (2026-12-17)

### Changed

- Compile resources without enabling ICU formatting on the compiler dependency.

## [0.1.0][] (2026-12-14)

This release has an [MSRV][] of 1.88.

This is the initial release.

### Added

- Read MessageFormat 2 strings from a TOML `[messages]` table with
  `parse_resource_toml`. Use quoted keys for IDs containing dots.
- Mix string entries with tables that contain a `value` string and optional
  metadata such as a translator description.
- Pass the resulting `ResourceInput` to the compiler. Each message retains
  the location of its original TOML value, including delimiters and escapes,
  for source maps and diagnostics.

[Unreleased]: https://github.com/forest-rs/message-format/compare/message-format-0.2.0...HEAD
[0.2.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.2.0
[0.1.0]: https://github.com/forest-rs/message-format/releases/tag/message-format-0.1.0

[MSRV]: https://github.com/forest-rs/message-format#minimum-supported-rust-version
