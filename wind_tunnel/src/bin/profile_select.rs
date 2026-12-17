// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Long-running select workloads intended for external profilers (`sample`, etc.).
//!
//! Usage:
//! `cargo run --release -p wind_tunnel --bin profile_select -- plain`
//! `cargo run --release -p wind_tunnel --bin profile_select -- builtin-plural`
//! `cargo run --release -p wind_tunnel --bin profile_select -- builtin-number`
//! `cargo run --release -p wind_tunnel --bin profile_select -- builtin-datetime`
//!
//! Optional env var:
//! `ITERS` (default: 300000000)

use std::{env, hint::black_box};

use icu_locale_core::Locale;
use message_format::compiler::compile_str;
use message_format::host::{
    BuiltinHost, Executor, MessageArgs, Program, Value,
    bytecode::{FuncEntry, MessageEntry, Opcode, build_catalog, build_catalog_with_funcs},
};

fn locale(tag: &str) -> Locale {
    tag.parse::<Locale>().expect("locale")
}

fn compile_catalog(source: &str) -> Program {
    let bytes = compile_str(source).expect("valid profiling source");
    Program::from_bytes(&bytes).expect("valid profiling catalog")
}

fn build_plain_select_catalog() -> Program {
    let strings = ["main", "kind", "formal"];
    let code = vec![
        Opcode::LoadArg as u8,
        1,
        0,
        0,
        0, // selector: $kind
        Opcode::SelectBegin as u8,
        Opcode::CaseStr as u8,
        2,
        0,
        0,
        0, // "formal"
        5,
        0,
        0,
        0, // jump to formal output
        Opcode::CaseDefault as u8,
        9,
        0,
        0,
        0, // jump to default output
        Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        2,
        0,
        0,
        0, // "Hi"
        Opcode::Jmp as u8,
        9,
        0,
        0,
        0, // jump after formal branch
        Opcode::OutSlice as u8,
        2,
        0,
        0,
        0,
        12,
        0,
        0,
        0, // "Good evening"
        Opcode::SelectEnd as u8,
        Opcode::Halt as u8,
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
    Program::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_plural_select_catalog() -> Program {
    let strings = [
        "count", "few", "main", "many", "number", "one", "other", "plural", "select", "two", "zero",
    ];
    let literals = "one itemmany items";
    let funcs = [FuncEntry {
        name_str_id: 4,
        static_options: vec![(8, 7)],
    }];
    let code = vec![
        Opcode::LoadArg as u8,
        0,
        0,
        0,
        0,
        Opcode::CallSelect as u8,
        0,
        0,
        1,
        0,
        Opcode::SelectBegin as u8,
        Opcode::CaseStr as u8,
        5,
        0,
        0,
        0,
        5,
        0,
        0,
        0,
        Opcode::CaseDefault as u8,
        14,
        0,
        0,
        0,
        Opcode::OutSlice as u8,
        0,
        0,
        0,
        0,
        8,
        0,
        0,
        0,
        Opcode::Jmp as u8,
        9,
        0,
        0,
        0,
        Opcode::OutSlice as u8,
        8,
        0,
        0,
        0,
        10,
        0,
        0,
        0,
        Opcode::SelectEnd as u8,
        Opcode::Halt as u8,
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
    Program::from_bytes(&bytes).expect("valid benchmark catalog")
}

fn build_number_percent_catalog() -> Program {
    compile_catalog("main = { $amount :number style=percent minimumFractionDigits=1 }")
}

fn build_datetime_catalog() -> Program {
    compile_catalog("main = { $date :datetime }")
}

fn message_args<'a>(catalog: &'a Program, entries: &[(&str, Value<'a>)]) -> MessageArgs<'a> {
    let mut args = MessageArgs::with_capacity(catalog, entries.len());
    for (name, value) in entries {
        args.insert(name, value.clone()).expect("arg name");
    }
    args
}

fn main() {
    let mode = env::args().nth(1).unwrap_or_else(|| "plain".to_string());
    let iters: u64 = env::var("ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300_000_000);

    match mode.as_str() {
        "plain" => {
            let catalog = build_plain_select_catalog();
            let mut formatter =
                Executor::new(&catalog, message_format::host::NoopHost).expect("formatter");
            let message = formatter.resolve("main").expect("resolved message");
            let args = message_args(&catalog, &[("kind", Value::from("formal"))]);
            let mut checksum = 0_usize;
            let mut out = String::new();
            for _ in 0..iters {
                out.clear();
                let mut sink = String::new();
                formatter
                    .format_to(message, &args, &mut sink, None)
                    .expect("format");
                checksum = checksum.wrapping_add(black_box(out.len()));
            }
            println!("mode=plain checksum={checksum}");
        }
        "builtin-plural" => {
            let catalog = build_plural_select_catalog();
            let locale = locale("en-US");
            let host = BuiltinHost::new(&locale).expect("host");
            let mut formatter = Executor::new(&catalog, host).expect("formatter");
            let message = formatter.resolve("main").expect("resolved message");
            let args = message_args(&catalog, &[("count", Value::Int(1))]);
            let mut checksum = 0_usize;
            let mut out = String::new();
            for _ in 0..iters {
                out.clear();
                let mut sink = String::new();
                formatter
                    .format_to(message, &args, &mut sink, None)
                    .expect("format");
                checksum = checksum.wrapping_add(black_box(out.len()));
            }
            println!("mode=builtin-plural checksum={checksum}");
        }
        "builtin-number" => {
            let catalog = build_number_percent_catalog();
            let locale = locale("en-US");
            let host = BuiltinHost::new(&locale).expect("host");
            let mut formatter = Executor::new(&catalog, host).expect("formatter");
            let message = formatter.resolve("main").expect("resolved message");
            let args = message_args(&catalog, &[("amount", Value::Float(42.125))]);
            let mut checksum = 0_usize;
            let mut out = String::new();
            for _ in 0..iters {
                out.clear();
                let mut sink = String::new();
                formatter
                    .format_to(message, &args, &mut sink, None)
                    .expect("format");
                checksum = checksum.wrapping_add(black_box(out.len()));
            }
            println!("mode=builtin-number checksum={checksum}");
        }
        "builtin-datetime" => {
            let catalog = build_datetime_catalog();
            let locale = locale("en-US");
            let host = BuiltinHost::new(&locale).expect("host");
            let mut formatter = Executor::new(&catalog, host).expect("formatter");
            let message = formatter.resolve("main").expect("resolved message");
            let args = message_args(&catalog, &[("date", Value::from("2024-05-01T14:30:00"))]);
            let mut checksum = 0_usize;
            let mut out = String::new();
            for _ in 0..iters {
                out.clear();
                let mut sink = String::new();
                formatter
                    .format_to(message, &args, &mut sink, None)
                    .expect("format");
                checksum = checksum.wrapping_add(black_box(out.len()));
            }
            println!("mode=builtin-datetime checksum={checksum}");
        }
        other => panic!("unknown mode: {other}"),
    }
}
