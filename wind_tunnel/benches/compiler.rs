// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

#![allow(
    missing_docs,
    reason = "Criterion-generated benchmark entry points are private harness glue."
)]

use core::hint::black_box;

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use message_format::compiler::compile_str;
use message_format_resource_json::{JsonProfile, parse_json_resource};
use message_format_resource_toml::parse_resource_toml;

mod catalog_fixture;
use catalog_fixture::{CASES, CatalogFixture};

fn build_raw_match_source(variant_count: usize) -> String {
    let mut source = String::from(".input {$count :number}\n.match $count\n");
    for index in 0..variant_count {
        source.push(' ');
        source.push_str(&index.to_string());
        source.push_str(" {{");
        source.push_str("variant ");
        source.push_str(&index.to_string());
        source.push_str("}}\n");
    }
    source.push_str(" * {{fallback}}\n");
    source
}

fn build_two_selector_source(row_count: usize) -> String {
    let mut source = String::from(".input {$x :string}\n.input {$y :string}\n.match $x $y\n");
    // Distinct prefixes force a separate second-level dispatch for each row.
    for index in 0..row_count - 1 {
        source.push_str(&format!("k{index} v{index} {{{{hello}}}}\n"));
    }
    source.push_str("* * {{fallback}}");
    source
}

fn build_raw_message_declarations_source(local_count: usize) -> String {
    let mut source = String::new();
    source.push_str(".input {$name}\n");
    for index in 0..local_count {
        source.push_str(".local $alias_");
        source.push_str(&index.to_string());
        source.push_str(" = {$name}\n");
    }
    source.push_str("{{Hello {$alias_");
    source.push_str(&local_count.saturating_sub(1).to_string());
    source.push_str("}!}}\n");
    source
}

fn bench_catalog_compile(c: &mut Criterion) {
    for (name, source) in CASES {
        let mut group = c.benchmark_group(format!("compile/{name}"));
        for message_count in [10_usize, 100, 1_000, 10_000] {
            let fixture = CatalogFixture::new(message_count, source);
            fixture.checked_bytes();
            group.throughput(Throughput::Elements(
                u64::try_from(message_count).expect("message count fits in u64"),
            ));
            group.bench_function(BenchmarkId::from_parameter(message_count), |b| {
                b.iter(|| black_box(&fixture).compile());
            });
        }
        group.finish();
    }
}

fn bench_single_message(
    c: &mut Criterion,
    name: &str,
    sizes: &[usize],
    build: fn(usize) -> String,
) {
    let mut group = c.benchmark_group(format!("compile/{name}"));
    for &size in sizes {
        let source = build(size);
        group.throughput(Throughput::Elements(
            u64::try_from(size).expect("size fits in u64"),
        ));
        group.bench_with_input(BenchmarkId::from_parameter(size), &source, |b, source| {
            b.iter(|| compile_str(black_box(source)).expect("compile succeeds"));
        });
    }
    group.finish();
}

fn bench_message_compile(c: &mut Criterion) {
    bench_single_message(c, "raw_match", &[8, 64, 256], build_raw_match_source);
    bench_single_message(c, "two_selectors", &[8, 64, 256], build_two_selector_source);
    bench_single_message(
        c,
        "raw_message_declarations",
        &[4, 32, 128],
        build_raw_message_declarations_source,
    );
}

// Measure container parsing separately from MF2 compilation. Numeric suffixes
// make source order differ from lexicographic key order in the larger files.
fn bench_json_resource(c: &mut Criterion) {
    let mut group = c.benchmark_group("parse/json");
    for count in [8_u64, 1_000, 5_000] {
        group.throughput(Throughput::Elements(count));
        for (name, profile, value) in [
            ("flat", JsonProfile::Flat, r#""Bienvenue {$name}""#),
            (
                "chrome",
                JsonProfile::Chrome,
                r#"{"message":"Bienvenue {$name}"}"#,
            ),
        ] {
            let mut source = String::from("{");
            for index in 0..count {
                if index != 0 {
                    source.push_str(",\n");
                }
                source.push_str(&format!(r#""key{index}":{value}"#));
            }
            source.push('}');
            group.bench_function(BenchmarkId::new(name, count), |b| {
                b.iter(|| {
                    parse_json_resource("messages.json", black_box(&source), profile)
                        .expect("valid messages")
                });
            });
        }
    }
    group.finish();
}

fn bench_toml_resource(c: &mut Criterion) {
    use std::fmt::Write;

    let mut group = c.benchmark_group("parse/toml");
    for count in [8_u64, 1_000, 5_000] {
        group.throughput(Throughput::Elements(count));
        for (name, structured) in [("inline", false), ("structured", true)] {
            let mut source = String::from("[messages]\n");
            for index in 0..count {
                if structured {
                    writeln!(
                        source,
                        "[messages.key{index}]\nvalue = \"Bienvenue {{$name}}\""
                    )
                    .unwrap();
                } else {
                    writeln!(source, "key{index} = \"Bienvenue {{$name}}\"").unwrap();
                }
            }
            group.bench_function(BenchmarkId::new(name, count), |b| {
                b.iter(|| {
                    parse_resource_toml("messages.toml", black_box(&source))
                        .expect("valid messages")
                });
            });
        }
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_catalog_compile,
    bench_message_compile,
    bench_json_resource,
    bench_toml_resource
);
criterion_main!(benches);
