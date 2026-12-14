// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

pub(super) const SIZES: &[usize] = &[8, 64, 256];

pub(super) fn build_two_selector_source(row_count: usize) -> String {
    let mut source = String::from(".input {$x :string}\n.input {$y :string}\n.match $x $y\n");
    // Distinct prefixes force a separate second-level dispatch for each row.
    for index in 0..row_count - 1 {
        source.push_str(&format!("k{index} v{index} {{{{hello}}}}\n"));
    }
    source.push_str("* * {{fallback}}");
    source
}
