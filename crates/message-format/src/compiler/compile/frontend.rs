// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use super::*;
use crate::compiler::syntax::span::SourceContext;

mod bindings;
mod document;
mod matching;
mod pattern;
mod raw_match;

pub(super) use document::parse_single_message;
pub(crate) use matching::{BuiltinNumericSelectorMode, builtin_numeric_selector_mode};
pub(super) use pattern::lower_expression_node_to_part;

fn extract_quoted_pattern(source: &str) -> Option<&str> {
    let start = source.find("{{")?;
    let end = source.rfind("}}")?;
    (end >= start + 2).then(|| &source[start + 2..end])
}
