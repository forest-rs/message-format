// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Run with `cargo run -p wind_tunnel --example custom_host`.
//! Render a support ticket ID verbatim alongside a localized download count.

use message_format::host::{
    BuiltinHost, BuiltinHostCatalogIndex, Executor, FunctionOptions, Host, HostCallError,
    OwnedValue, Program, Value,
};
use message_format::parts::{FormatDirection, FormatSink};
use message_format::{Catalog, FormatError, Locale, MessageFunctionError, locale};

struct SupportHost(BuiltinHost);

impl Host for SupportHost {
    type CatalogIndex = BuiltinHostCatalogIndex;

    fn locale(&self) -> Option<&Locale> {
        self.0.locale()
    }

    fn locale_direction(&self) -> Option<FormatDirection> {
        self.0.locale_direction()
    }

    fn index(&mut self, program: &Program) -> Result<Self::CatalogIndex, FormatError> {
        self.0.index(program)
    }

    // Resolving :number produces a numeric value. Delegate its presentation
    // too, so the reader sees grouping separators and localized digits.
    fn format_default_to(
        &mut self,
        program: &Program,
        index: &Self::CatalogIndex,
        value: &Value<'_>,
        sink: &mut dyn FormatSink,
    ) -> bool {
        self.0.format_default_to(program, index, value, sink)
    }

    fn call(
        &mut self,
        program: &Program,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        options: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        // IDs vary between translations. Dispatch by the authored function name.
        let function = program
            .func(fn_id)
            .ok_or(HostCallError::UnknownFunction { fn_id })?;
        if program.string(function.name_str_id).ok() == Some("app:ticket") {
            return match args {
                [Value::Int(id)] if *id > 0 => Ok(Value::from(format!("SUP-{id}"))),
                _ => Err(MessageFunctionError::BadOperand.into()),
            };
        }
        self.0.call(program, index, fn_id, args, options, on_error)
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let catalog = Catalog::compile_str(
        locale!("en"),
        "{$ticket :app:ticket} has {$count :number} downloads",
    )?;
    let host = SupportHost(BuiltinHost::new(catalog.locale())?);
    let mut executor = Executor::new(catalog.program(), host)?;
    let message = executor.resolve("main")?;
    let mut args = executor.args_for(message)?;
    args.insert("count", 1250_i64)?;

    for ticket in [1250_i64, -1] {
        args.insert("ticket", ticket)?;
        let mut text = String::new();
        let mut diagnostics = Vec::new();
        executor.stream_to(message, &args, &mut text, Some(&mut diagnostics))?;
        println!("{text}");
        for diagnostic in &diagnostics {
            eprintln!("{diagnostic}");
        }
        assert!(
            text.contains("1,250"),
            "the count should use English grouping"
        );
        if ticket > 0 {
            assert!(
                text.contains("SUP-1250"),
                "ticket IDs should stay ungrouped"
            );
            assert!(
                diagnostics.is_empty(),
                "valid ticket reported {diagnostics:?}"
            );
        } else {
            assert!(
                text.contains("{$ticket}"),
                "the invalid ticket should leave a placeholder"
            );
            assert_eq!(
                diagnostics,
                [FormatError::Function(MessageFunctionError::BadOperand)],
                "the host should report the invalid ticket"
            );
        }
    }
    Ok(())
}

#[test]
fn custom_and_builtin_expressions_share_a_program() {
    main().unwrap();
}
