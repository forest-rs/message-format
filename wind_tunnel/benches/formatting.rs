// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

#![allow(
    missing_docs,
    reason = "Criterion-generated benchmark entry points are private harness glue."
)]

use core::hint::black_box;
use core::str::FromStr;
use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use fixed_decimal::Decimal;
use icu_locale_core::Locale;
use message_format::compiler::compile_str;
use message_format::runtime::{
    Args, BuiltinHost, Catalog, FormatError, FormatSink, Formatter, Host, HostFn, MessageArgs,
    MessageHandle, MultiFormatter, NoopHost, Value,
    catalog::{FuncEntry, MessageEntry, build_catalog, build_catalog_with_funcs},
    vm,
};

mod selector_fixture;

trait RuntimeFormatExt<H: Host> {
    fn format_for_bench(
        &mut self,
        message: MessageHandle,
        args: &dyn Args,
    ) -> Result<String, FormatError>;
    fn format_by_id_for_bench(
        &mut self,
        message_id: &str,
        args: &dyn Args,
    ) -> Result<String, FormatError>;
    fn format_to_by_id_for_bench<S: FormatSink + ?Sized>(
        &mut self,
        message_id: &str,
        args: &dyn Args,
        sink: &mut S,
    ) -> Result<(), FormatError>;
}

impl<H: Host> RuntimeFormatExt<H> for Formatter<'_, H> {
    fn format_for_bench(
        &mut self,
        message: MessageHandle,
        args: &dyn Args,
    ) -> Result<String, FormatError> {
        let mut sink = String::new();
        self.format_to(message, args, &mut sink, None)?;
        Ok(sink)
    }

    fn format_by_id_for_bench(
        &mut self,
        message_id: &str,
        args: &dyn Args,
    ) -> Result<String, FormatError> {
        let message = self.resolve(message_id)?;
        self.format_for_bench(message, args)
    }

    fn format_to_by_id_for_bench<S: FormatSink + ?Sized>(
        &mut self,
        message_id: &str,
        args: &dyn Args,
        sink: &mut S,
    ) -> Result<(), FormatError> {
        let message = self.resolve(message_id)?;
        self.format_to(message, args, sink, None)?;
        Ok(())
    }
}

fn locale(tag: &str) -> Locale {
    tag.parse::<Locale>().expect("locale")
}

fn compile_catalog(source: &str) -> Catalog {
    let bytes = compile_str(source).expect("valid benchmark source");
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn arg_id(catalog: &Catalog, name: &str) -> u32 {
    catalog.string_id(name).expect("arg id")
}

fn message_args<'a>(catalog: &'a Catalog, entries: &[(&str, Value<'a>)]) -> MessageArgs<'a> {
    let mut args = MessageArgs::with_capacity(catalog, entries.len());
    for (name, value) in entries {
        args.insert(name, value.clone()).expect("arg name");
    }
    args
}

fn build_plain_catalog() -> Catalog {
    let strings = ["main", "name"];
    let code = vec![
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        7,
        0,
        0,
        0, // "Hello, "
        vm::Opcode::OutArg as u8,
        1,
        0,
        0,
        0, // $name
        vm::Opcode::OutSlice as u8,
        7,
        0,
        0,
        0,
        1,
        0,
        0,
        0, // "!"
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog(
        &strings,
        "Hello, !",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_select_catalog() -> Catalog {
    let strings = ["main", "kind", "formal"];
    let code = vec![
        vm::Opcode::SelectArg as u8,
        1,
        0,
        0,
        0, // selector: $kind
        vm::Opcode::CaseStr as u8,
        2,
        0,
        0,
        0, // "formal"
        19,
        0,
        0,
        0, // jump to formal output
        vm::Opcode::CaseDefault as u8,
        0,
        0,
        0,
        0, // jump to default output
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        2,
        0,
        0,
        0, // "Hi"
        vm::Opcode::Jmp as u8,
        9,
        0,
        0,
        0, // jump after formal branch
        vm::Opcode::OutSlice as u8,
        2,
        0,
        0,
        0,
        12,
        0,
        0,
        0, // "Good evening"
        vm::Opcode::SelectEnd as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog(
        &strings,
        "HiGood evening",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_call_catalog_no_opts() -> Catalog {
    let strings = ["main", "name"];
    let funcs = [
        FuncEntry {
            name_str_id: 0,
            static_options: vec![],
        },
        FuncEntry {
            name_str_id: 1,
            static_options: vec![],
        },
    ];
    let code = vec![
        vm::Opcode::LoadArg as u8,
        1,
        0,
        0,
        0, // arg $name
        vm::Opcode::CallFunc as u8,
        1,
        0,
        1,
        0, // fn=1 args=1 opts=0
        vm::Opcode::OutVal as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        "",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_call_catalog_with_opts() -> Catalog {
    let strings = ["main", "name", "style", "short", "currency", "USD"];
    let funcs = [
        FuncEntry {
            name_str_id: 0,
            static_options: vec![],
        },
        FuncEntry {
            name_str_id: 1,
            static_options: vec![],
        },
    ];
    let code = vec![
        vm::Opcode::LoadArg as u8,
        1,
        0,
        0,
        0, // arg $name
        vm::Opcode::PushConst as u8,
        2,
        0,
        0,
        0, // key "style"
        vm::Opcode::PushConst as u8,
        3,
        0,
        0,
        0, // val "short"
        vm::Opcode::PushConst as u8,
        4,
        0,
        0,
        0, // key "currency"
        vm::Opcode::PushConst as u8,
        5,
        0,
        0,
        0, // val "USD"
        vm::Opcode::CallFunc as u8,
        1,
        0,
        1,
        2, // fn=1 args=1 opts=2
        vm::Opcode::OutVal as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        "",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_many_segments_catalog() -> Catalog {
    let strings = ["main", "x"];
    let mut code = Vec::new();
    // Build a larger output with alternating literal slices and runtime value.
    for i in 0_u32..24_u32 {
        let lit_off = i * 2;
        code.push(vm::Opcode::OutSlice as u8);
        code.extend_from_slice(&lit_off.to_le_bytes());
        code.extend_from_slice(&2_u32.to_le_bytes());
        code.extend_from_slice(&[vm::Opcode::OutArg as u8, 1, 0, 0, 0]);
    }
    code.push(vm::Opcode::Halt as u8);

    let mut lits = String::new();
    for _ in 0..24 {
        lits.push_str("..");
    }
    let bytes = build_catalog(
        &strings,
        &lits,
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_repeated_local_catalog() -> Catalog {
    let strings = ["main", "value"];
    let mut code = Vec::new();
    for slot in 0_u32..16 {
        code.push(vm::Opcode::PushConst as u8);
        code.extend_from_slice(&1_u32.to_le_bytes());
        code.push(vm::Opcode::StoreLocal as u8);
        code.extend_from_slice(&slot.to_le_bytes());
        code.push(vm::Opcode::LoadLocal as u8);
        code.extend_from_slice(&slot.to_le_bytes());
        code.push(vm::Opcode::OutVal as u8);
    }
    code.push(vm::Opcode::Halt as u8);
    let bytes = build_catalog(
        &strings,
        "",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid repeated-local benchmark catalog")
}

fn build_markup_catalog() -> Catalog {
    // MARKUP_OPEN "b"(1) optc=0, OUT_SLICE "Hello "(0,6), LOAD_ARG "name"(2), OUT_VAL,
    // MARKUP_CLOSE "b"(1) optc=0, HALT
    let strings = ["main", "b", "name"];
    let code = vec![
        vm::Opcode::MarkupOpen as u8,
        1,
        0,
        0,
        0,
        0,
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        6,
        0,
        0,
        0,
        vm::Opcode::LoadArg as u8,
        2,
        0,
        0,
        0,
        vm::Opcode::OutVal as u8,
        vm::Opcode::MarkupClose as u8,
        1,
        0,
        0,
        0,
        0,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog(
        &strings,
        "Hello ",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_markup_option_literal_catalog() -> Catalog {
    // PUSH_CONST "href"(2), PUSH_CONST "https://example.com"(3),
    // MARKUP_OPEN "a"(1) optc=1, OUT_SLICE "link"(0,4), MARKUP_CLOSE "a"(1) optc=0, HALT
    let strings = ["main", "a", "href", "https://example.com"];
    let code = vec![
        vm::Opcode::PushConst as u8,
        2,
        0,
        0,
        0,
        vm::Opcode::PushConst as u8,
        3,
        0,
        0,
        0,
        vm::Opcode::MarkupOpen as u8,
        1,
        0,
        0,
        0,
        1,
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        4,
        0,
        0,
        0,
        vm::Opcode::MarkupClose as u8,
        1,
        0,
        0,
        0,
        0,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog(
        &strings,
        "link",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_markup_option_variable_catalog() -> Catalog {
    // PUSH_CONST "href"(2), LOAD_ARG "url"(3),
    // MARKUP_OPEN "a"(1) optc=1, OUT_SLICE "click"(0,5), MARKUP_CLOSE "a"(1) optc=0, HALT
    let strings = ["main", "a", "href", "url"];
    let code = vec![
        vm::Opcode::PushConst as u8,
        2,
        0,
        0,
        0,
        vm::Opcode::LoadArg as u8,
        3,
        0,
        0,
        0,
        vm::Opcode::MarkupOpen as u8,
        1,
        0,
        0,
        0,
        1,
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        5,
        0,
        0,
        0,
        vm::Opcode::MarkupClose as u8,
        1,
        0,
        0,
        0,
        0,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog(
        &strings,
        "click",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_builtin_call_catalog_no_opts() -> Catalog {
    let strings = ["main", "amount", "number"];
    let funcs = [FuncEntry {
        name_str_id: 2,
        static_options: vec![],
    }];
    let code = vec![
        vm::Opcode::LoadArg as u8,
        1,
        0,
        0,
        0, // arg $amount
        vm::Opcode::CallFunc as u8,
        0,
        0,
        1,
        0, // fn=0 ("number"), args=1, opts=0
        vm::Opcode::OutVal as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        "",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_builtin_call_catalog_with_opts() -> Catalog {
    let strings = ["main", "amount", "number", "minimumFractionDigits", "2"];
    let funcs = [FuncEntry {
        name_str_id: 2,
        static_options: vec![],
    }];
    let code = vec![
        vm::Opcode::LoadArg as u8,
        1,
        0,
        0,
        0, // arg $amount
        vm::Opcode::PushConst as u8,
        3,
        0,
        0,
        0, // key "minimumFractionDigits"
        vm::Opcode::PushConst as u8,
        4,
        0,
        0,
        0, // val "2"
        vm::Opcode::CallFunc as u8,
        0,
        0,
        1,
        1, // fn=0 ("number"), args=1, opts=1
        vm::Opcode::OutVal as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        "",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_builtin_percent_catalog_with_static_opts() -> Catalog {
    let strings = [
        "main",
        "amount",
        "number",
        "style",
        "percent",
        "minimumFractionDigits",
        "2",
    ];
    let funcs = [FuncEntry {
        name_str_id: 2,
        static_options: vec![(3, 4), (5, 6)],
    }];
    let code = vec![
        vm::Opcode::LoadArg as u8,
        1,
        0,
        0,
        0,
        vm::Opcode::CallFunc as u8,
        0,
        0,
        1,
        0,
        vm::Opcode::OutVal as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        "",
        &[MessageEntry {
            name_str_id: 0,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_icu_percent_catalog() -> Catalog {
    compile_catalog("main = { $amount :number style=percent minimumFractionDigits=1 }")
}

fn build_direct_number_catalog(function: &str) -> Catalog {
    compile_catalog(&format!("main = {{ $amount :{function} }}"))
}

fn build_icu_currency_catalog() -> Catalog {
    compile_catalog("main = { $amount :currency currency=USD }")
}

fn build_money_catalog() -> Catalog {
    compile_catalog("main = { $amount :currency currency=$currency currencyDisplay=code }")
}

fn build_icu_date_catalog() -> Catalog {
    compile_catalog("main = { $date :date style=short }")
}

fn build_icu_time_catalog() -> Catalog {
    compile_catalog("main = { $date :time style=short }")
}

fn build_icu_datetime_catalog() -> Catalog {
    compile_catalog("main = { $date :datetime }")
}

#[derive(Default)]
struct CountingSink {
    events: usize,
    bytes: usize,
    structured: bool,
    skip_number_fields: bool,
}

impl CountingSink {
    fn reset(&mut self) {
        self.events = 0;
        self.bytes = 0;
    }
}

impl FormatSink for CountingSink {
    fn wants_structured_output(&self) -> bool {
        self.structured
    }

    fn wants_number_fields(&self) -> bool {
        !self.skip_number_fields
    }

    fn literal(&mut self, value: &str) {
        self.events += 1;
        self.bytes += value.len();
    }

    fn expression(&mut self, value: &str) {
        self.events += 1;
        self.bytes += value.len();
    }

    fn expression_fmt(&mut self, args: core::fmt::Arguments<'_>) {
        self.events += 1;
        core::fmt::write(self, args).expect("counting formatted bytes is infallible");
    }

    fn expression_write(&mut self, value: &dyn message_format::runtime::ExpressionWriter) {
        self.events += 1;
        value
            .write_to(self)
            .expect("counting formatted bytes is infallible");
    }

    fn markup_open(&mut self, name: &str, options: &[message_format::runtime::FormatOption<'_>]) {
        self.events += 1;
        self.bytes += name.len();
        for option in options {
            self.bytes += option.key.len() + option.value.len();
        }
    }

    fn markup_close(&mut self, name: &str, options: &[message_format::runtime::FormatOption<'_>]) {
        self.events += 1;
        self.bytes += name.len();
        for option in options {
            self.bytes += option.key.len() + option.value.len();
        }
    }

    fn formatted_value(&mut self, value: &message_format::runtime::FormattedValue<'_>) {
        self.events += 1;
        self.bytes += value.value.len() + value.id.map_or(0, str::len);
    }
}

impl core::fmt::Write for CountingSink {
    fn write_str(&mut self, value: &str) -> core::fmt::Result {
        self.bytes += value.len();
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum NumberMode {
    Metadata,
    Text,
    Fields,
}

struct NumberSink(NumberMode, CountingSink);

impl FormatSink for NumberSink {
    fn wants_structured_output(&self) -> bool {
        true
    }
    fn literal(&mut self, _: &str) {}
    fn expression(&mut self, _: &str) {}
    fn markup_open(&mut self, _: &str, _: &[message_format::runtime::FormatOption<'_>]) {}
    fn markup_close(&mut self, _: &str, _: &[message_format::runtime::FormatOption<'_>]) {}

    fn formatted_number(&mut self, n: &message_format::runtime::FormattedNumber<'_>) {
        black_box((n.id, n.locale, n.direction));
        self.1.events += 1;
        match self.0 {
            NumberMode::Metadata => {}
            NumberMode::Text => n.write_to(&mut self.1).unwrap(),
            NumberMode::Fields => n.for_each_field(|kind, text| {
                black_box(kind);
                self.1.bytes += text.len();
            }),
        }
    }
}

fn bench_formatting(c: &mut Criterion) {
    let plain_catalog = build_plain_catalog();
    let select_catalog = build_select_catalog();
    let call_catalog_no_opts = build_call_catalog_no_opts();
    let call_catalog_with_opts = build_call_catalog_with_opts();
    let many_segments_catalog = build_many_segments_catalog();
    let repeated_local_catalog = build_repeated_local_catalog();
    let markup_catalog = build_markup_catalog();
    let markup_option_literal_catalog = build_markup_option_literal_catalog();
    let markup_option_variable_catalog = build_markup_option_variable_catalog();
    let builtin_catalog_no_opts = build_builtin_call_catalog_no_opts();
    let builtin_catalog_with_opts = build_builtin_call_catalog_with_opts();
    let builtin_percent_catalog_with_static_opts = build_builtin_percent_catalog_with_static_opts();
    let icu_percent_catalog = build_icu_percent_catalog();
    let number_catalog = build_direct_number_catalog("number");
    let integer_catalog = build_direct_number_catalog("integer");
    let percent_catalog = build_direct_number_catalog("percent");
    let icu_currency_catalog = build_icu_currency_catalog();
    let money_catalog = build_money_catalog();
    let icu_date_catalog = build_icu_date_catalog();
    let icu_time_catalog = build_icu_time_catalog();
    let icu_datetime_catalog = build_icu_datetime_catalog();

    let mut group = c.benchmark_group("runtime_formatting");

    let short_args = message_args(&plain_catalog, &[("name", Value::from("Ada"))]);
    group.throughput(Throughput::Elements(1));
    group.bench_function("plain_short_arg", |b| {
        let mut formatter = Formatter::new(&plain_catalog, NoopHost).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&short_args))
                .expect("format");
            black_box(out);
        });
    });

    for len in [16_usize, 64, 256, 1024] {
        let dynamic = "x".repeat(len);
        let args = message_args(&plain_catalog, &[("name", Value::from(dynamic))]);
        group.bench_with_input(
            BenchmarkId::new("plain_varying_arg_len", len),
            &args,
            |b, a| {
                let mut formatter = Formatter::new(&plain_catalog, NoopHost).expect("formatter");
                b.iter(|| {
                    let out = formatter
                        .format_by_id_for_bench("main", black_box(a))
                        .expect("format");
                    black_box(out);
                });
            },
        );
    }

    let formal_args = message_args(&select_catalog, &[("kind", Value::from("formal"))]);
    group.bench_function("select_formal", |b| {
        let mut formatter = Formatter::new(&select_catalog, NoopHost).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&formal_args))
                .expect("format");
            black_box(out);
        });
    });

    let default_args = message_args(&select_catalog, &[("kind", Value::from("other"))]);
    group.bench_function("select_default", |b| {
        let mut formatter = Formatter::new(&select_catalog, NoopHost).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&default_args))
                .expect("format");
            black_box(out);
        });
    });

    group.bench_function("repeated_local_storage", |b| {
        let mut formatter = Formatter::new(&repeated_local_catalog, NoopHost).expect("formatter");
        let empty_args: Vec<(u32, Value<'_>)> = Vec::new();
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&empty_args))
                .expect("format");
            black_box(out);
        });
    });

    group.finish();

    let mut call_group = c.benchmark_group("runtime_call_paths");
    call_group.throughput(Throughput::Elements(1));
    let call_args_no_opts = message_args(&call_catalog_no_opts, &[("name", Value::Int(42))]);
    let call_args_with_opts = message_args(&call_catalog_with_opts, &[("name", Value::Int(42))]);
    call_group.bench_function("call_no_opts_passthrough", |b| {
        let mut formatter = Formatter::new(
            &call_catalog_no_opts,
            HostFn(|_fn_id, args, _opts| {
                Ok(args.first().cloned().unwrap_or(Value::Null).into_owned())
            }),
        )
        .expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&call_args_no_opts))
                .expect("format");
            black_box(out);
        });
    });
    call_group.bench_function("call_with_opts_passthrough", |b| {
        let mut formatter = Formatter::new(
            &call_catalog_with_opts,
            HostFn(|_fn_id, args, _opts| {
                Ok(args.first().cloned().unwrap_or(Value::Null).into_owned())
            }),
        )
        .expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&call_args_with_opts))
                .expect("format");
            black_box(out);
        });
    });
    call_group.bench_function("call_with_opts_formatting_host", |b| {
        let mut formatter = Formatter::new(
            &call_catalog_with_opts,
            HostFn(|_fn_id, args, opts| {
                let mut out = String::new();
                if let Some(first) = args.first() {
                    out.push_str(&format!("{first:?}"));
                }
                for (key, value) in opts {
                    out.push('|');
                    out.push_str(&key.to_string());
                    out.push('=');
                    out.push_str(&format!("{value:?}"));
                }
                Ok(Value::from(out))
            }),
        )
        .expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&call_args_with_opts))
                .expect("format");
            black_box(out);
        });
    });
    call_group.finish();

    let mut lookup_group = c.benchmark_group("runtime_lookup_paths");
    lookup_group.throughput(Throughput::Elements(1));
    lookup_group.bench_function("format_by_id", |b| {
        let mut formatter = Formatter::new(&plain_catalog, NoopHost).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&short_args))
                .expect("format");
            black_box(out);
        });
    });
    lookup_group.bench_function("format_resolved_handle", |b| {
        let mut formatter = Formatter::new(&plain_catalog, NoopHost).expect("formatter");
        let message = formatter.resolve("main").expect("resolved message");
        b.iter(|| {
            let out = formatter
                .format_for_bench(message, black_box(&short_args))
                .expect("format");
            black_box(out);
        });
    });
    lookup_group.finish();

    let mut builtin_group = c.benchmark_group("runtime_builtin_paths");
    builtin_group.throughput(Throughput::Elements(1));
    let builtin_args_no_opts =
        message_args(&builtin_catalog_no_opts, &[("amount", Value::Float(42.0))]);
    let builtin_args_with_opts = message_args(
        &builtin_catalog_with_opts,
        &[("amount", Value::Float(42.0))],
    );
    let en_us = locale("en-US");
    builtin_group.bench_function("builtin_number_no_opts", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&builtin_catalog_no_opts, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&builtin_args_no_opts))
                .expect("format");
            black_box(out);
        });
    });
    builtin_group.bench_function("builtin_number_with_opts", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&builtin_catalog_with_opts, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&builtin_args_with_opts))
                .expect("format");
            black_box(out);
        });
    });
    let builtin_percent_args = message_args(
        &builtin_percent_catalog_with_static_opts,
        &[("amount", Value::Float(0.42))],
    );
    builtin_group.bench_function("builtin_number_percent_static_opts", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter =
            Formatter::new(&builtin_percent_catalog_with_static_opts, host).expect("formatter");
        assert_eq!(
            formatter
                .format_by_id_for_bench("main", &builtin_percent_args)
                .expect("format"),
            "42.00%",
            "the benchmark must exercise percent formatting with static options"
        );
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&builtin_percent_args))
                .expect("format");
            black_box(out);
        });
    });
    builtin_group.finish();

    let mut icu_group = c.benchmark_group("runtime_icu4x_paths");
    icu_group.throughput(Throughput::Elements(1));
    let icu_percent_args = message_args(&icu_percent_catalog, &[("amount", Value::Float(42.125))]);
    for (name, catalog) in [
        ("number", &number_catalog),
        ("integer", &integer_catalog),
        ("percent", &percent_catalog),
    ] {
        let args = message_args(catalog, &[("amount", Value::Int(42))]);
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = MultiFormatter::new([catalog], host).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let mut sink = CountingSink::default();
        icu_group.bench_function(format!("direct_{name}_en-US"), |b| {
            b.iter(|| {
                sink.reset();
                formatter
                    .format_to(message, black_box(&args), &mut sink, None)
                    .expect("format");
                black_box(&sink);
            });
        });
    }
    let icu_currency_args =
        message_args(&icu_currency_catalog, &[("amount", Value::Float(42.125))]);
    let money_args = message_args(
        &money_catalog,
        &[
            (
                "amount",
                Value::from(Decimal::from_str("42.125").expect("decimal")),
            ),
            ("currency", Value::from("USD")),
        ],
    );
    let icu_date_args = message_args(
        &icu_date_catalog,
        &[("date", Value::from("2024-05-01T14:30:00"))],
    );
    let icu_time_args = message_args(
        &icu_time_catalog,
        &[("date", Value::from("2024-05-01T14:30:00"))],
    );
    let icu_datetime_args = message_args(
        &icu_datetime_catalog,
        &[("date", Value::from("2024-05-01T14:30:00"))],
    );
    let fractional_datetime_args = message_args(
        &icu_datetime_catalog,
        &[("date", Value::from("2024-05-01T14:30:45.123456789"))],
    );
    {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = MultiFormatter::new([&icu_datetime_catalog], host).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let mut sink = CountingSink::default();
        icu_group.bench_function("direct_datetime_fractional_en-US", |b| {
            b.iter(|| {
                sink.reset();
                formatter
                    .format_to(
                        message,
                        black_box(&fractional_datetime_args),
                        &mut sink,
                        None,
                    )
                    .expect("format");
                black_box(&sink);
            });
        });
    }
    for (name, catalog, args) in [
        ("date", &icu_date_catalog, &icu_date_args),
        ("time", &icu_time_catalog, &icu_time_args),
        ("datetime", &icu_datetime_catalog, &icu_datetime_args),
    ] {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = MultiFormatter::new([catalog], host).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let mut sink = CountingSink::default();
        icu_group.bench_function(format!("direct_{name}_en-US"), |b| {
            b.iter(|| {
                sink.reset();
                formatter
                    .format_to(message, black_box(args), &mut sink, None)
                    .expect("format");
                black_box(&sink);
            });
        });
    }
    let ar_eg = locale("ar-EG");
    for (locale_name, locale) in [("en-US", &en_us), ("ar-EG", &ar_eg)] {
        icu_group.bench_with_input(
            BenchmarkId::new("number_percent", locale_name),
            locale,
            |b, locale| {
                let host = BuiltinHost::new(locale).expect("host");
                let mut formatter = Formatter::new(&icu_percent_catalog, host).expect("formatter");
                b.iter(|| {
                    let out = formatter
                        .format_by_id_for_bench("main", black_box(&icu_percent_args))
                        .expect("format");
                    black_box(out);
                });
            },
        );
        icu_group.bench_with_input(
            BenchmarkId::new("date_short", locale_name),
            locale,
            |b, locale| {
                let host = BuiltinHost::new(locale).expect("host");
                let mut formatter = Formatter::new(&icu_date_catalog, host).expect("formatter");
                b.iter(|| {
                    let out = formatter
                        .format_by_id_for_bench("main", black_box(&icu_date_args))
                        .expect("format");
                    black_box(out);
                });
            },
        );
    }
    icu_group.bench_function("currency_usd_en-US", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&icu_currency_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&icu_currency_args))
                .expect("format");
            black_box(out);
        });
    });
    icu_group.bench_function("money_dynamic_currency_en-US", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = MultiFormatter::new([&money_catalog], host).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let mut sink = CountingSink::default();
        b.iter(|| {
            sink.reset();
            formatter
                .format_to(message, black_box(&money_args), &mut sink, None)
                .expect("format");
            black_box(&sink);
        });
    });
    icu_group.bench_function("time_short_en-US", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&icu_time_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&icu_time_args))
                .expect("format");
            black_box(out);
        });
    });
    icu_group.bench_function("datetime_default_en-US", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&icu_datetime_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&icu_datetime_args))
                .expect("format");
            black_box(out);
        });
    });
    icu_group.finish();

    let mut select_modes = c.benchmark_group("runtime_select_modes");
    select_modes.throughput(Throughput::Elements(1));
    select_modes.bench_function("plain_string_select_formal", |b| {
        let mut formatter = Formatter::new(&select_catalog, NoopHost).expect("formatter");
        let message = formatter.resolve("main").expect("resolved message");
        b.iter(|| {
            let out = formatter
                .format_for_bench(message, black_box(&formal_args))
                .expect("format");
            black_box(out);
        });
    });
    let plural_catalog = build_plural_select_catalog();
    let plural_one = message_args(&plural_catalog, &[("count", Value::Int(1))]);
    select_modes.bench_function("builtin_plural_select_one", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&plural_catalog, host).expect("formatter");
        let message = formatter.resolve("main").expect("resolved message");
        b.iter(|| {
            let out = formatter
                .format_for_bench(message, black_box(&plural_one))
                .expect("format");
            black_box(out);
        });
    });
    select_modes.finish();

    let mut output_group = c.benchmark_group("runtime_output_assembly");
    output_group.throughput(Throughput::Elements(1));
    for len in [8_usize, 64, 256] {
        let dynamic = "z".repeat(len);
        let args = message_args(&many_segments_catalog, &[("x", Value::from(dynamic))]);
        output_group.bench_with_input(
            BenchmarkId::new("many_segments_arg_len", len),
            &args,
            |b, a| {
                let mut formatter =
                    Formatter::new(&many_segments_catalog, NoopHost).expect("formatter");
                b.iter(|| {
                    let out = formatter
                        .format_by_id_for_bench("main", black_box(a))
                        .expect("format");
                    black_box(out);
                });
            },
        );
    }
    output_group.finish();

    let mut sink_group = c.benchmark_group("runtime_sink_paths");
    sink_group.throughput(Throughput::Elements(1));
    let markup_args = message_args(&markup_catalog, &[("name", Value::from("World"))]);
    sink_group.bench_function("format_to_markup_open_close", |b| {
        let mut formatter = Formatter::new(&markup_catalog, NoopHost).expect("formatter");
        let mut sink = CountingSink::default();
        b.iter(|| {
            sink.reset();
            formatter
                .format_to_by_id_for_bench("main", black_box(&markup_args), &mut sink)
                .expect("format_to");
            black_box((sink.events, sink.bytes));
        });
    });

    sink_group.bench_function("format_to_markup_option_literal", |b| {
        let mut formatter =
            Formatter::new(&markup_option_literal_catalog, NoopHost).expect("formatter");
        let mut sink = CountingSink::default();
        let empty_args: Vec<(u32, Value<'_>)> = Vec::new();
        b.iter(|| {
            sink.reset();
            formatter
                .format_to_by_id_for_bench("main", black_box(&empty_args), &mut sink)
                .expect("format_to");
            black_box((sink.events, sink.bytes));
        });
    });

    let markup_option_args = vec![(
        arg_id(&markup_option_variable_catalog, "url"),
        Value::from("https://test.com"),
    )];
    sink_group.bench_function("format_to_markup_option_variable", |b| {
        let mut formatter =
            Formatter::new(&markup_option_variable_catalog, NoopHost).expect("formatter");
        let mut sink = CountingSink::default();
        b.iter(|| {
            sink.reset();
            formatter
                .format_to_by_id_for_bench("main", black_box(&markup_option_args), &mut sink)
                .expect("format_to");
            black_box((sink.events, sink.bytes));
        });
    });
    sink_group.finish();
}

/// Build a catalog for plural selection:
///
///     .input {$count :number select=plural}
///     .match $count
///     one {{one item}}
///     * {{many items}}
fn build_plural_select_catalog() -> Catalog {
    // String pool: 0="count", 1="few", 2="main", 3="many", 4="number", 5="one",
    //              6="other", 7="plural", 8="select", 9="two", 10="zero"
    let strings = [
        "count", "few", "main", "many", "number", "one", "other", "plural", "select", "two", "zero",
    ];
    let literals = "one itemmany items";
    // fn_id=0 is "number" (str_id=4) with static option select=plural (str_id=8 -> str_id=7)
    let funcs = [FuncEntry {
        name_str_id: 4,
        static_options: vec![(8, 7)],
    }];
    // Bytecode:
    //   pc  0: LOAD_ARG "count" (str_id=0)       (5 bytes)
    //   pc  5: CALL_SELECT fn=0 args=1 opts=0     (5 bytes)
    //   pc 10: SELECT_BEGIN                        (1 byte)
    //   pc 11: CASE_STR "one" (str_id=5) +5       (9 bytes) -> pc 25
    //   pc 20: CASE_DEFAULT +14                    (5 bytes) -> pc 39
    //   pc 25: OUT_SLICE 0,8 "one item"            (9 bytes)
    //   pc 34: JMP +9                              (5 bytes) -> pc 48
    //   pc 39: OUT_SLICE 8,10 "many items"         (9 bytes)
    //   pc 48: SELECT_END                          (1 byte)
    //   pc 49: HALT                                (1 byte)
    let code = vec![
        vm::Opcode::LoadArg as u8,
        0,
        0,
        0,
        0,
        vm::Opcode::CallSelect as u8,
        0,
        0,
        1,
        0,
        vm::Opcode::SelectBegin as u8,
        vm::Opcode::CaseStr as u8,
        5,
        0,
        0,
        0,
        5,
        0,
        0,
        0,
        vm::Opcode::CaseDefault as u8,
        14,
        0,
        0,
        0,
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        8,
        0,
        0,
        0,
        vm::Opcode::Jmp as u8,
        9,
        0,
        0,
        0,
        vm::Opcode::OutSlice as u8,
        8,
        0,
        0,
        0,
        10,
        0,
        0,
        0,
        vm::Opcode::SelectEnd as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        literals,
        &[MessageEntry {
            name_str_id: 2,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

/// Build a catalog for ordinal selection with more cases:
///
///     .input {$pos :number select=ordinal}
///     .match $pos
///     one {{1st}}
///     two {{2nd}}
///     few {{3rd}}
///     * {{Nth}}
fn build_ordinal_select_catalog() -> Catalog {
    // String pool: 0="few", 1="main", 2="many", 3="number", 4="one",
    //              5="ordinal", 6="other", 7="pos", 8="select", 9="two", 10="zero"
    let strings = [
        "few", "main", "many", "number", "one", "ordinal", "other", "pos", "select", "two", "zero",
    ];
    let literals = "1st2nd3rdNth";
    // fn_id=0 is "number" (str_id=3) with static option select=ordinal (str_id=8 -> str_id=5)
    let funcs = [FuncEntry {
        name_str_id: 3,
        static_options: vec![(8, 5)],
    }];
    // Bytecode layout:
    //   pc  0: LOAD_ARG "pos" (str_id=7)           (5)
    //   pc  5: CALL_SELECT fn=0 args=1 opts=0      (5)
    //   pc 10: SELECT_BEGIN                         (1)
    //   pc 11: CASE_STR "one" (str_id=4) +23       (9) -> pc 43
    //   pc 20: CASE_STR "two" (str_id=9) +28       (9) -> pc 57
    //   pc 29: CASE_STR "few" (str_id=0) +33       (9) -> pc 71
    //   pc 38: CASE_DEFAULT +42                     (5) -> pc 85
    //   pc 43: OUT_SLICE 0,3 "1st"                  (9)
    //   pc 52: JMP +37                              (5) -> pc 94
    //   pc 57: OUT_SLICE 3,3 "2nd"                  (9)
    //   pc 66: JMP +23                              (5) -> pc 94
    //   pc 71: OUT_SLICE 6,3 "3rd"                  (9)
    //   pc 80: JMP +9                               (5) -> pc 94
    //   pc 85: OUT_SLICE 9,3 "Nth"                  (9)
    //   pc 94: SELECT_END                           (1)
    //   pc 95: HALT                                 (1)
    let code = vec![
        vm::Opcode::LoadArg as u8,
        7,
        0,
        0,
        0,
        vm::Opcode::CallSelect as u8,
        0,
        0,
        1,
        0,
        vm::Opcode::SelectBegin as u8,
        vm::Opcode::CaseStr as u8,
        4,
        0,
        0,
        0,
        23,
        0,
        0,
        0, // "one" -> pc 43
        vm::Opcode::CaseStr as u8,
        9,
        0,
        0,
        0,
        28,
        0,
        0,
        0, // "two" -> pc 57
        vm::Opcode::CaseStr as u8,
        0,
        0,
        0,
        0,
        33,
        0,
        0,
        0, // "few" -> pc 71
        vm::Opcode::CaseDefault as u8,
        42,
        0,
        0,
        0, // -> pc 85
        // "1st"
        vm::Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        3,
        0,
        0,
        0,
        vm::Opcode::Jmp as u8,
        37,
        0,
        0,
        0,
        // "2nd"
        vm::Opcode::OutSlice as u8,
        3,
        0,
        0,
        0,
        3,
        0,
        0,
        0,
        vm::Opcode::Jmp as u8,
        23,
        0,
        0,
        0,
        // "3rd"
        vm::Opcode::OutSlice as u8,
        6,
        0,
        0,
        0,
        3,
        0,
        0,
        0,
        vm::Opcode::Jmp as u8,
        9,
        0,
        0,
        0,
        // "Nth"
        vm::Opcode::OutSlice as u8,
        9,
        0,
        0,
        0,
        3,
        0,
        0,
        0,
        vm::Opcode::SelectEnd as u8,
        vm::Opcode::Halt as u8,
    ];
    let bytes = build_catalog_with_funcs(
        &strings,
        literals,
        &[MessageEntry {
            name_str_id: 1,
            entry_pc: 0,
        }],
        &code,
        &funcs,
    );
    Catalog::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn bench_plural_ordinal(c: &mut Criterion) {
    let plural_catalog = build_plural_select_catalog();
    let ordinal_catalog = build_ordinal_select_catalog();
    let en_us = locale("en-US");

    let mut group = c.benchmark_group("runtime_plural_ordinal");
    group.throughput(Throughput::Elements(1));

    // Plural: hit "one" case (first case)
    let args_one = vec![(arg_id(&plural_catalog, "count"), Value::Int(1))];
    group.bench_function("plural_one", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&plural_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&args_one))
                .expect("format");
            black_box(out);
        });
    });

    // Plural: hit default "other" case
    let args_many = vec![(arg_id(&plural_catalog, "count"), Value::Int(5))];
    group.bench_function("plural_other", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&plural_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&args_many))
                .expect("format");
            black_box(out);
        });
    });

    // Ordinal: hit "one" case (1st — first case)
    let args_1st = vec![(arg_id(&ordinal_catalog, "pos"), Value::Int(1))];
    group.bench_function("ordinal_one", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&ordinal_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&args_1st))
                .expect("format");
            black_box(out);
        });
    });

    // Ordinal: hit "few" case (3rd — third case)
    let args_3rd = vec![(arg_id(&ordinal_catalog, "pos"), Value::Int(3))];
    group.bench_function("ordinal_few", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&ordinal_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&args_3rd))
                .expect("format");
            black_box(out);
        });
    });

    // Ordinal: hit default "other" case (5th — falls through all cases)
    let args_5th = vec![(arg_id(&ordinal_catalog, "pos"), Value::Int(5))];
    group.bench_function("ordinal_other", |b| {
        let host = BuiltinHost::new(&en_us).expect("host");
        let mut formatter = Formatter::new(&ordinal_catalog, host).expect("formatter");
        b.iter(|| {
            let out = formatter
                .format_by_id_for_bench("main", black_box(&args_5th))
                .expect("format");
            black_box(out);
        });
    });

    group.finish();
}

fn bench_runtime_compiled_declarations(c: &mut Criterion) {
    let mut group = c.benchmark_group("runtime_compiled_declarations");

    let string_select_catalog =
        compile_catalog(".input {$kind :string} .match $kind formal {{yes}} * {{no}}");
    let string_select_args =
        message_args(&string_select_catalog, &[("kind", Value::from("formal"))]);
    let string_select_host = BuiltinHost::new(&locale("en-US")).expect("host");
    let mut string_select_formatter =
        Formatter::new(&string_select_catalog, string_select_host).expect("formatter");
    let string_select_message = string_select_formatter
        .resolve("main")
        .expect("resolved message");
    group.bench_function("bare_string_input_select", |b| {
        b.iter(|| {
            let out = string_select_formatter
                .format_for_bench(string_select_message, black_box(&string_select_args))
                .expect("format");
            black_box(out);
        });
    });

    let numeric_keyword_catalog =
        compile_catalog(".input {$n :number} .match $n one {{one}} * {{other}}");
    let numeric_keyword_args = message_args(&numeric_keyword_catalog, &[("n", Value::Int(1))]);
    let numeric_keyword_host = BuiltinHost::new(&locale("en-US")).expect("host");
    let mut numeric_keyword_formatter =
        Formatter::new(&numeric_keyword_catalog, numeric_keyword_host).expect("formatter");
    let numeric_keyword_message = numeric_keyword_formatter
        .resolve("main")
        .expect("resolved message");
    group.bench_function("numeric_keyword_select", |b| {
        b.iter(|| {
            let out = numeric_keyword_formatter
                .format_for_bench(numeric_keyword_message, black_box(&numeric_keyword_args))
                .expect("format");
            black_box(out);
        });
    });

    let number_catalog =
        compile_catalog(".input {$n :number} .local $x = {$n :number} {{a={$x} b={$x} c={$x}}}");
    let number_entries = [("n", Value::Int(21))];
    let number_args = message_args(&number_catalog, &number_entries);
    let number_host = BuiltinHost::new(&locale("en-US")).expect("host");
    let mut number_formatter = Formatter::new(&number_catalog, number_host).expect("formatter");
    let number_message = number_formatter.resolve("main").expect("resolved message");
    assert_eq!(
        number_formatter
            .format_for_bench(number_message, &number_args)
            .expect("format"),
        "a=21 b=21 c=21",
        "the benchmark must format all three uses of the numeric declaration"
    );
    group.bench_function("number_declaration_reused_three_places", |b| {
        b.iter(|| {
            let out = number_formatter
                .format_for_bench(number_message, black_box(&number_args))
                .expect("format");
            black_box(out);
        });
    });

    for (label, option) in [
        ("no_id", ""),
        ("static_id", " u:id=title"),
        ("dynamic_id", " u:id=$key"),
    ] {
        let source = ".local $s = {hello :stringOPTION} .local $t = {$s :string u:dir=inherit} {{{$s}{$t}{$t}}}"
            .replace("OPTION", option);
        let catalog = compile_catalog(&source);
        let args = catalog
            .string_id("key")
            .map(|key| (key, Value::from("title")))
            .into_iter()
            .collect::<Vec<_>>();
        let host = BuiltinHost::new(&locale("en-US")).expect("host");
        let mut formatter = Formatter::new(&catalog, host).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let mut sink = CountingSink {
            structured: true,
            ..CountingSink::default()
        };
        formatter
            .format_to(message, &args, &mut sink, None)
            .expect("format");
        assert_eq!(
            sink.bytes,
            3 * ("\u{2068}hello\u{2069}".len() + if option.is_empty() { 0 } else { "title".len() }),
            "three strings and their inherited IDs"
        );
        group.bench_function(format!("structured_string_{label}"), |b| {
            b.iter(|| {
                sink.reset();
                formatter
                    .format_to(message, black_box(&args), &mut sink, None)
                    .expect("format");
                black_box((sink.events, sink.bytes));
            });
        });
    }

    let catalog = compile_catalog("{$n}");
    let args = [(arg_id(&catalog, "n"), Value::Int(-12345))];
    let host = BuiltinHost::new(&locale("en-US")).expect("host");
    let mut formatter = Formatter::new(&catalog, host).expect("formatter");
    let message = formatter.resolve("main").expect("message");
    for (label, skip_number_fields) in [("whole", true), ("fields", false)] {
        let mut sink = CountingSink {
            structured: true,
            skip_number_fields,
            ..CountingSink::default()
        };
        group.bench_function(format!("structured_bare_number_{label}"), |b| {
            b.iter(|| {
                sink.reset();
                formatter
                    .format_to(message, black_box(&args), &mut sink, None)
                    .expect("format");
                black_box((sink.events, sink.bytes));
            });
        });
    }

    for (label, mode) in [
        ("metadata", NumberMode::Metadata),
        ("write", NumberMode::Text),
        ("visit", NumberMode::Fields),
    ] {
        let mut sink = NumberSink(mode, CountingSink::default());
        formatter
            .format_to(message, &args, &mut sink, None)
            .unwrap();
        assert_eq!(sink.1.events, 1, "one numeric event per placeholder");
        assert_eq!(
            sink.1.bytes,
            if matches!(mode, NumberMode::Metadata) {
                0
            } else {
                "-12,345".len()
            },
            "only text and field consumers render the number",
        );
        group.bench_function(format!("structured_bare_number_{label}"), |b| {
            b.iter(|| {
                sink.1.reset();
                formatter
                    .format_to(message, black_box(&args), &mut sink, None)
                    .expect("format");
                black_box((sink.1.events, sink.1.bytes));
            });
        });
    }

    for (label, expression, rendered) in [
        ("number", "21 :number", "21"),
        ("grouped_integer", "12345 :number", "12,345"),
        ("grouped_decimal", "12345.67 :number", "12,345.67"),
        ("percent", "0.5 :percent", "50%"),
        ("currency", "12345 :currency currency=USD", "$12,345.00"),
        ("date", "|2026-11-04| :date", "Nov 4, 2026"),
        (
            "fractional_seconds",
            "|2026-11-04T12:34:56.789| :datetime hour=numeric minute=2-digit second=2-digit fractionalSecondDigits=2 hourCycle=h23",
            "12:34:56.78",
        ),
    ] {
        let source =
            ".local $n = {EXPR u:id=item} {{a={$n} b={$n} c={$n}}}".replace("EXPR", expression);
        let catalog = compile_catalog(&source);
        let host = BuiltinHost::new(&locale("en-US")).expect("host");
        let mut formatter = Formatter::new(&catalog, host).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let mut sink = CountingSink {
            structured: true,
            ..CountingSink::default()
        };
        formatter
            .format_to(message, &[], &mut sink, None)
            .expect("format");
        assert_eq!(
            sink.bytes,
            "a= b= c=".len() + 3 * (rendered.len() + "item".len()),
            "the sink must receive all three formatted values and their IDs"
        );
        group.bench_function(format!("structured_{label}_id_reused_three_places"), |b| {
            b.iter(|| {
                sink.reset();
                formatter
                    .format_to(message, black_box(&[]), &mut sink, None)
                    .expect("format");
                black_box((sink.events, sink.bytes));
            });
        });
    }

    let chain_catalog =
        compile_catalog(".input {$x :string} .local $n = {$x :number} {{value={$n}}}");
    let chain_entries = [("x", Value::Int(21))];
    let chain_args = message_args(&chain_catalog, &chain_entries);
    let chain_host = BuiltinHost::new(&locale("en-US")).expect("host");
    let mut chain_formatter = Formatter::new(&chain_catalog, chain_host).expect("formatter");
    let chain_message = chain_formatter.resolve("main").expect("resolved message");
    assert_eq!(
        chain_formatter
            .format_for_bench(chain_message, &chain_args)
            .expect("format"),
        "value=21",
        "the string declaration must supply raw text to the numeric annotation"
    );
    group.bench_function("string_to_number_chain", |b| {
        b.iter(|| {
            let out = chain_formatter
                .format_for_bench(chain_message, black_box(&chain_args))
                .expect("format");
            black_box(out);
        });
    });

    let selector_catalog = compile_catalog(
        ".input {$a :number} .input {$b :number}\n.match $a $b\n1 1 {{exact}}\none one {{category}}\n* * {{fallback}}",
    );
    let selector_entries = [("a", Value::Int(1)), ("b", Value::Int(21))];
    let selector_args = message_args(&selector_catalog, &selector_entries);
    let selector_host = BuiltinHost::new(&locale("ru")).expect("host");
    let mut selector_formatter =
        Formatter::new(&selector_catalog, selector_host).expect("formatter");
    let selector_message = selector_formatter
        .resolve("main")
        .expect("resolved message");
    assert_eq!(
        selector_formatter
            .format_for_bench(selector_message, &selector_args)
            .expect("format"),
        "category",
        "rejecting the exact variant must retry the plural category"
    );
    group.bench_function("numeric_exact_rejected_then_category", |b| {
        b.iter(|| {
            let out = selector_formatter
                .format_for_bench(selector_message, black_box(&selector_args))
                .expect("format");
            black_box(out);
        });
    });

    group.finish();
}

// Hold message lookup and argument construction outside timing. Name binding,
// repeated argument reads and the returned String are part of each call.
fn bench_named_arguments(c: &mut Criterion) {
    let mut group = c.benchmark_group("named_arguments");
    for (label, count, repetitions) in [
        ("single", 1, 1),
        ("repeated", 1, 16),
        ("eight", 8, 1),
        ("many_repeated", 16, 8),
    ] {
        let mut args = message_format::MessageArgs::with_capacity(count);
        let mut pattern = String::from("Hello ");
        for index in 0..count {
            args.insert(format!("name{index}"), "Grace");
            pattern.push_str(&format!("{{ $name{index} }}!"));
        }
        let catalog =
            message_format::Catalog::compile_str(locale("en"), &pattern.repeat(repetitions))
                .unwrap();
        let mut formatter = catalog.formatter(&locale("en-US")).unwrap();
        let handle = formatter.resolve("main").unwrap();
        assert_eq!(
            formatter
                .format_resolved_best_effort(handle, &args)
                .unwrap(),
            format!("Hello {}", "\u{2068}Grace\u{2069}!".repeat(count)).repeat(repetitions),
            "all placeholders must resolve for {label}"
        );
        group.bench_function(label, |b| {
            b.iter(|| {
                formatter
                    .format_resolved_best_effort(handle, black_box(&args))
                    .unwrap()
            });
        });
    }
    group.finish();
}

fn bench_changing_arguments(c: &mut Criterion) {
    let mut group = c.benchmark_group("changing_arguments");
    let catalog = message_format::Catalog::compile_str(locale("en"), "{$name} ({$code})").unwrap();
    let en = locale("en");
    let mut formatter = catalog.formatter(&en).unwrap();
    let message = formatter.resolve("main").unwrap();
    let inputs = || [black_box("Grace"), black_box("G7")];
    let values = || inputs().map(message_format::Value::from);
    let expected = "\u{2068}Grace\u{2069} (\u{2068}G7\u{2069})";
    let mut named = || {
        let mut args = message_format::MessageArgs::with_capacity(2);
        let [name, code] = values();
        args.push("name", name);
        args.push("code", code);
        formatter.format_resolved(message, &args).unwrap()
    };
    assert_eq!(named(), expected, "named arguments must render both values");
    group.bench_function("named", |b| b.iter(&mut named));

    let mut pairs = || {
        let [name, code] = values();
        formatter
            .format("main", [("name", name), ("code", code)])
            .unwrap()
    };
    assert_eq!(pairs(), expected, "borrowed pairs must render both values");
    group.bench_function("borrowed_pairs", |b| b.iter(&mut pairs));

    let catalog = Catalog::compile_str("{$name} ({$code})").unwrap();
    let mut runtime = Formatter::new(&catalog, BuiltinHost::new(&en).unwrap()).unwrap();
    let handle = runtime.resolve("main").unwrap();
    let [name_id, code_id] = ["name", "code"].map(|name| arg_id(&catalog, name));
    let mut manual = || {
        let [name, code] = inputs().map(Value::from);
        let mut out = String::new();
        let mut diagnostics = Vec::new();
        runtime
            .format_to(
                handle,
                &[(name_id, name), (code_id, code)],
                &mut out,
                Some(&mut diagnostics),
            )
            .unwrap();
        assert!(
            diagnostics.is_empty(),
            "manual bindings must resolve cleanly"
        );
        out
    };
    assert_eq!(
        manual(),
        expected,
        "manual arguments must render both values"
    );
    group.bench_function("manual_ids", |b| b.iter(&mut manual));

    let heading = formatter.prepare("main", ["name", "code"]).unwrap();
    let mut prepared = || heading.format(&mut formatter, &values()).unwrap();
    assert_eq!(
        prepared(),
        expected,
        "prepared arguments must render both values"
    );
    group.bench_function("prepared", |b| b.iter(&mut prepared));
    group.finish();
}

fn bench_match_rows(c: &mut Criterion) {
    let mut group = c.benchmark_group("format/two_selectors");
    for &rows in selector_fixture::SIZES {
        let catalog = compile_catalog(&selector_fixture::build_two_selector_source(rows));
        let mut formatter = Formatter::new(&catalog, NoopHost).expect("formatter");
        let message = formatter.resolve("main").expect("message");
        let last = rows - 2;
        for (case, x, y, expected) in [
            ("first", 0, 0, "hello"),
            ("last", last, last, "hello"),
            ("miss", rows, rows, "fallback"),
            ("second_miss", last, rows, "fallback"),
        ] {
            let args = [
                (arg_id(&catalog, "x"), Value::from(format!("k{x}"))),
                (arg_id(&catalog, "y"), Value::from(format!("v{y}"))),
            ];
            let mut text = formatter.format_for_bench(message, &args).expect("format");
            assert_eq!(text, expected, "{case} in a {rows}-row match");
            let mut run = || {
                text.clear();
                formatter
                    .format_to(message, black_box(&args), &mut text, None)
                    .expect("format");
                black_box(&text);
            };
            group.bench_function(BenchmarkId::new(case, rows), |b| b.iter(&mut run));
        }
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_match_rows,
    bench_named_arguments,
    bench_changing_arguments,
    bench_formatting,
    bench_plural_ordinal,
    bench_runtime_compiled_declarations
);
criterion_main!(benches);
