// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Shared byte-offset → line/column mapping and snippet utilities.

use alloc::{format, string::String};

/// Convert a byte index into a 1-based character column within `source`.
///
/// The entire `source` slice is treated as a single line; use [`byte_to_line_col`]
/// when line information is also needed.
pub(crate) fn char_column(source: &str, byte_idx: usize) -> usize {
    let safe = byte_idx.min(source.len());
    source[..safe].chars().count() + 1
}

/// Convert a byte index into 1-based `(line, column)` coordinates.
pub(crate) fn byte_to_line_col(source: &str, byte_idx: usize) -> (usize, usize) {
    SourceContext::START.location(source, byte_idx)
}

/// A known location in the source, measured in Unicode scalar values.
/// Copy it for independent lookups or advance it for a sequence of spans.
#[derive(Clone, Copy)]
pub(crate) struct SourceContext {
    offset: usize,
    line: usize,
    column: usize,
}

impl SourceContext {
    pub(crate) const START: Self = Self {
        offset: 0,
        line: 1,
        column: 1,
    };

    pub(crate) fn position(self) -> (usize, usize) {
        (self.line, self.column)
    }

    /// Resolve offsets relative to a slice beginning here.
    pub(crate) fn for_subslice(self) -> Self {
        Self { offset: 0, ..self }
    }

    /// Advance from the last lookup, restarting when dispatch order goes
    /// backwards. An invalid byte boundary leaves the cursor untouched.
    pub(crate) fn advance_to(&mut self, source: &str, target: usize) -> Option<(usize, usize)> {
        let mut next = if target < self.offset {
            Self::START
        } else {
            *self
        };
        for ch in source.get(next.offset..target)?.chars() {
            if ch == '\n' {
                next.line += 1;
                next.column = 1;
            } else {
                next.column += 1;
            }
        }
        next.offset = target;
        *self = next;
        Some(next.position())
    }

    pub(crate) fn location(mut self, source: &str, byte_idx: usize) -> (usize, usize) {
        self.advance_to(source, byte_idx.min(source.len()))
            .expect("syntax span starts at a character boundary")
    }
}

/// Produce a debug-formatted snippet, truncated to 24 characters.
pub(crate) fn quoted_snippet(value: &str) -> String {
    let value = value.trim();
    let Some((end, _)) = value.char_indices().nth(24) else {
        return format!("{value:?}");
    };
    let prefix = &value[..end];
    let shortened = format!("{prefix}...");
    format!("{shortened:?}")
}

#[cfg(test)]
mod tests {
    use super::{SourceContext, quoted_snippet};

    #[test]
    fn source_positions_can_revisit_earlier_match_keys() {
        let mut cursor = SourceContext::START;
        let source = "é b\na c";
        assert_eq!(cursor.advance_to(source, 7), Some((2, 3)));
        assert_eq!(cursor.advance_to(source, 3), Some((1, 3)));
        assert_eq!(cursor.advance_to(source, 1), None);
        assert_eq!(cursor.position(), (1, 3));
    }

    #[test]
    fn snippets_count_characters_without_splitting_utf8() {
        let name = "12345678901234567890123é";
        assert_eq!(quoted_snippet(name), r#""12345678901234567890123é""#);
        assert_eq!(
            quoted_snippet("12345678901234567890123éx"),
            r#""12345678901234567890123é...""#
        );
    }
}
