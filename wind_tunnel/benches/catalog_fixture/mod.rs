// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use message_format::compiler::{CompileInput, CompileOptions, SourceKind, compile_inputs};
use message_format::runtime::Catalog;

pub(super) const CASES: [(&str, &str); 2] = [
    ("catalog_simple", "Hello { $name }!"),
    (
        "catalog_functions",
        "Total: { $amount :number minimumFractionDigits=2 }",
    ),
];

pub(super) struct CatalogFixture {
    ids: Vec<String>,
    source: &'static str,
}

impl CatalogFixture {
    pub(super) fn new(count: usize, source: &'static str) -> Self {
        let ids = (0..count).map(|index| format!("msg_{index}")).collect();
        Self { ids, source }
    }

    pub(super) fn compile(&self) -> Vec<u8> {
        let inputs = self.ids.iter().map(|id| CompileInput {
            name: "wind_tunnel",
            message_id: id,
            source: self.source,
            kind: SourceKind::Generated,
        });
        compile_inputs(inputs, CompileOptions::default())
            .into_result()
            .expect("catalog compiles")
            .bytes
    }

    // Check throughput outside the timed loop. A multiline MF2 source
    // still counts as a single message.
    pub(super) fn checked_bytes(&self) -> Vec<u8> {
        let bytes = self.compile();
        let catalog = Catalog::from_bytes(&bytes).expect("catalog loads");
        assert_eq!(
            catalog.messages().len(),
            self.ids.len(),
            "expected one message per input"
        );
        bytes
    }
}
