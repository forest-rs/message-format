// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Resource/container model layered above the core MF2 message compiler.
//!
//! MF2 standardizes single-message syntax and runtime semantics, but not an
//! application catalog container format for sets of named messages. Adapter
//! crates parse concrete resource formats and translate them into these shared
//! model types before handing them to the compiler.

use alloc::{string::String, vec::Vec};
use core::ops::Range;

use crate::compiler::semantic::{DetachedSourceSpan, SourceKind};

/// One named MF2 message body extracted from a resource container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageResource {
    /// Stable message id assigned by the container format.
    pub id: String,
    /// MF2 source for one message body.
    pub source: String,
    /// Optional location within the resource/container source.
    pub origin: Option<ResourceSpan>,
    /// Optional upstream/original provenance supplied by the container.
    pub upstream_origin: Option<DetachedSourceSpan>,
}

impl MessageResource {
    /// Create one named MF2 message resource with no origin metadata.
    #[must_use]
    pub fn new(id: impl Into<String>, source: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            source: source.into(),
            origin: None,
            upstream_origin: None,
        }
    }

    /// Attach optional origin metadata for this resource entry.
    #[must_use]
    pub fn origin(mut self, origin: ResourceSpan) -> Self {
        self.origin = Some(origin);
        self
    }

    /// Attach optional upstream/original provenance for this resource entry.
    #[must_use]
    pub fn upstream_origin(mut self, origin: DetachedSourceSpan) -> Self {
        self.upstream_origin = Some(origin);
        self
    }
}

/// A byte range within one resource container, before compiler registration.
///
/// Convert a half-open byte range with [`ResourceSpan::from`] to leave line
/// and column unset until [`ResourceInput::locate_origins`] processes the batch.
/// For an individual diagnostic use [`ResourceSpan::from_source`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceSpan {
    /// Start byte offset in the container source.
    pub byte_start: usize,
    /// End byte offset in the container source.
    pub byte_end: usize,
    /// Optional 1-based line number.
    pub line: Option<usize>,
    /// Optional 1-based column number.
    pub column: Option<usize>,
}

impl From<Range<usize>> for ResourceSpan {
    fn from(range: Range<usize>) -> Self {
        Self {
            byte_start: range.start,
            byte_end: range.end,
            line: None,
            column: None,
        }
    }
}

impl ResourceSpan {
    /// Locate a single byte range, for example a parser error, in its container.
    ///
    /// See [`ResourceInput::locate_origins`] for the coordinate convention
    /// and a more efficient way to locate a whole document.
    #[must_use]
    pub fn from_source(source: &str, range: Range<usize>) -> Self {
        let mut span = Self::from(range);
        locate_spans(source, [&mut span]);
        span
    }
}

/// One logical resource/container source contributing named MF2 message bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceInput {
    /// Human-facing display name or path for the container source.
    pub name: String,
    /// Logical source kind for provenance.
    pub kind: SourceKind,
    /// Named MF2 message bodies extracted from the container.
    pub resources: Vec<MessageResource>,
}

impl ResourceInput {
    /// Create an empty resource input with explicit source metadata.
    #[must_use]
    pub fn new(name: impl Into<String>, kind: SourceKind) -> Self {
        Self {
            name: name.into(),
            kind,
            resources: Vec::new(),
        }
    }

    /// Push one named message resource.
    #[must_use]
    pub fn resource(mut self, resource: MessageResource) -> Self {
        self.resources.push(resource);
        self
    }

    /// Push one named MF2 message body.
    #[must_use]
    pub fn message(self, id: impl Into<String>, source: impl Into<String>) -> Self {
        self.resource(MessageResource::new(id, source))
    }

    /// Compute the line and column of each message origin in the original
    /// container text, leaving resource order and upstream origins intact.
    ///
    /// Set each origin with [`ResourceSpan::from`] and the parser's byte range.
    /// Lines and columns start at one. A newline (`\n`) starts a new line and
    /// each Unicode scalar value occupies one column. Invalid start offsets
    /// have no line or column. End offsets are preserved without validation.
    ///
    /// Origins in source order need no extra storage. For out-of-order
    /// inputs this may sort a temporary list of references to the origins.
    pub fn locate_origins(&mut self, source: &str) {
        let count = self.resources.len();
        let ordered = self
            .resources
            .iter()
            .filter_map(|m| m.origin.as_ref())
            .is_sorted_by_key(|span| span.byte_start);
        let spans = self.resources.iter_mut().filter_map(|m| m.origin.as_mut());
        if ordered {
            locate_spans(source, spans);
        } else if count <= 4 {
            // For a handful of entries, avoid allocating a sort buffer.
            for span in spans {
                locate_spans(source, [span]);
            }
        } else {
            let mut sorted = Vec::with_capacity(count);
            sorted.extend(spans);
            sorted.sort_unstable_by_key(|span| span.byte_start);
            locate_spans(source, sorted);
        }
    }
}

// The caller supplies spans in ascending order of byte offset.
fn locate_spans<'a>(source: &str, spans: impl IntoIterator<Item = &'a mut ResourceSpan>) {
    let (mut offset, mut line, mut column) = (0, 1, 1);
    for span in spans {
        let Some(prefix) = source.get(offset..span.byte_start) else {
            span.line = None;
            span.column = None;
            continue;
        };
        for ch in prefix.chars() {
            if ch == '\n' {
                line += 1;
                column = 1;
            } else {
                column += 1;
            }
        }
        span.line = Some(line);
        span.column = Some(column);
        offset = span.byte_start;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locate_origins_preserves_order_and_skips_invalid_starts() {
        let mut input = ResourceInput::new("generated", SourceKind::Generated);
        for start in [9, 1, 0, 7, 9, 77] {
            input = input.resource(MessageResource::new("id", "").origin((start..start).into()));
        }
        input = input.message("no-origin", "");
        input.locate_origins("🙂a\r\néx");
        let actual = input
            .resources
            .iter()
            .filter_map(|m| m.origin.as_ref())
            .map(|s| (s.byte_start, s.line, s.column))
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            [
                (9, Some(2), Some(2)),
                (1, None, None),
                (0, Some(1), Some(1)),
                (7, Some(2), Some(1)),
                (9, Some(2), Some(2)),
                (77, None, None),
            ]
        );
        assert!(input.resources[6].origin.is_none());
    }

    #[test]
    fn resource_input_builder_collects_named_messages() {
        let input = ResourceInput::new("generated", SourceKind::Generated)
            .message("hello", "Hello")
            .resource(MessageResource::new("bye", "Bye"));

        assert_eq!(input.name, "generated");
        assert_eq!(input.resources.len(), 2);
        assert_eq!(input.resources[0].id, "hello");
        assert_eq!(input.resources[1].id, "bye");
    }
}
