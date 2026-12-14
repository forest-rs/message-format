// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

#![allow(
    missing_docs,
    reason = "Criterion-generated benchmark entry points are private harness glue."
)]

use core::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use message_format::compiler::{
    CompileOptions, MessageResource, ResourceInput, SourceKind, compile_resources,
};
use message_format::runtime::Catalog;

mod catalog_fixture;
mod selector_fixture;
use catalog_fixture::{CASES, CatalogFixture};

fn build_mixed_catalog(message_count: usize) -> Vec<u8> {
    let mut input = ResourceInput::new("bench-mixed", SourceKind::Generated);
    for index in 0..message_count {
        let (id, source) = match index % 5 {
            0 => (
                format!("price_{index}"),
                format!("Total {index}: {{ $amount :number minimumFractionDigits=2 }}"),
            ),
            1 => (
                format!("greeting_{index}"),
                format!(
                    ".input {{ $tone :string }}\
                     \n.match $tone\
                     \nformal {{{{Dear colleague {index}}}}}\
                     \ncasual {{{{Hey there {index}}}}}\
                     \nfriendly {{{{Hi friend {index}}}}}\
                     \n* {{{{Hello {index}}}}}"
                ),
            ),
            2 => (
                format!("count_{index}"),
                format!(
                    ".input {{ $count :number select=plural }}\
                     \n.match $count\
                     \none {{{{{index} item}}}}\
                     \nother {{{{{index} items}}}}\
                     \n* {{{{{index} items}}}}"
                ),
            ),
            3 => (
                format!("invoice_{index}"),
                format!(
                    ".local $total = {{ $raw :number minimumFractionDigits=2 }}\
                     \n{{{{Invoice {index}: {{ $total }}}}}}"
                ),
            ),
            4 => (
                format!("status_{index}"),
                format!(
                    ".local $state = {{ $input :string }}\
                     \n.match $state\
                     \nactive {{{{Active {index}}}}}\
                     \ninactive {{{{Inactive {index}}}}}\
                     \n* {{{{Unknown {index}}}}}"
                ),
            ),
            _ => unreachable!(),
        };
        input.resources.push(MessageResource::new(id, source));
    }
    compile_resources([input], CompileOptions::default())
        .into_result()
        .expect("mixed catalog compiles")
        .bytes
}

fn bench_catalog_load(c: &mut Criterion) {
    for (name, source) in CASES {
        let mut group = c.benchmark_group(format!("load/{name}"));
        for message_count in [10_usize, 100, 1_000, 10_000] {
            let fixture = CatalogFixture::new(message_count, source);
            let bytes = fixture.checked_bytes();
            group.throughput(Throughput::Elements(
                u64::try_from(message_count).expect("message count fits in u64"),
            ));
            group.bench_function(BenchmarkId::from_parameter(message_count), |b| {
                b.iter(|| Catalog::from_bytes(black_box(&bytes)).expect("load succeeds"));
            });
            group.bench_function(BenchmarkId::new("owned", message_count), |b| {
                // Prepare an owned buffer outside the timed load, as for a file read.
                b.iter_batched(
                    || bytes.clone(),
                    |input| drop(Catalog::from_vec(input).expect("load succeeds")),
                    BatchSize::LargeInput,
                );
            });
        }
        group.finish();
    }
}

fn bench_mixed_catalog_load(c: &mut Criterion) {
    let mut group = c.benchmark_group("load/catalog_mixed");
    for message_count in [10_usize, 100, 1_000, 10_000] {
        let bytes = build_mixed_catalog(message_count);
        group.throughput(Throughput::Elements(
            u64::try_from(message_count).expect("message count fits in u64"),
        ));
        group.bench_with_input(
            BenchmarkId::from_parameter(message_count),
            &bytes,
            |b, bytes| {
                b.iter(|| Catalog::from_bytes(black_box(bytes)).expect("load succeeds"));
            },
        );
    }
    group.finish();
}

fn bench_string_id(c: &mut Criterion) {
    let mut group = c.benchmark_group("string_id");
    for count in [10, 1_000, 10_000] {
        let fixture = CatalogFixture::new(count, "Hello { $name }!");
        let catalog = Catalog::from_vec(fixture.checked_bytes()).expect("load succeeds");
        assert_eq!(catalog.string_id("msg_0"), Some(0), "first entry fixture");
        for (case, key) in [
            ("first", "msg_0"),
            ("argument", "name"),
            ("missing", "unused"),
        ] {
            assert_eq!(
                catalog.string_id(key).is_some(),
                case != "missing",
                "expected {case} lookup for {key}"
            );
            group.bench_function(BenchmarkId::new(case, count), |b| {
                b.iter(|| catalog.string_id(black_box(key)));
            });
        }
    }
    group.finish();
}

fn bench_match_load(c: &mut Criterion) {
    let mut group = c.benchmark_group("load/two_selectors");
    for &rows in selector_fixture::SIZES {
        let source = selector_fixture::build_two_selector_source(rows);
        let bytes = message_format::compiler::compile_str(&source).expect("valid match");
        // Model an embedded catalog without timing a buffer copy.
        let bytes: &'static [u8] = bytes.leak();
        group.bench_function(BenchmarkId::from_parameter(rows), |b| {
            b.iter(|| Catalog::from_static(black_box(bytes)).expect("load succeeds"));
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_match_load,
    bench_catalog_load,
    bench_mixed_catalog_load,
    bench_string_id
);
criterion_main!(benches);
