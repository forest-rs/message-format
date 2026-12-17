// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Input text may borrow the application. Results must survive those borrows.

#![cfg(all(feature = "compile", feature = "icu"))]

use std::borrow::Cow;

use message_format::{
    Catalog, MessageArgs, OwnedValue, Value,
    runtime::{self, Formatter, FunctionOptions, HostFn},
};

fn assert_borrowed(value: &runtime::Value<'_>, expected: &str) {
    let runtime::Value::Str(Cow::Borrowed(text)) = value else {
        panic!("expected a borrowed string");
    };
    assert!(
        std::ptr::eq(*text, expected),
        "value must point into the caller buffer"
    );
}

#[test]
fn host_receives_original_operand_and_dynamic_option() {
    let catalog = runtime::Catalog::compile_str("{$name :custom title=$title}").unwrap();
    let name = String::from("Ada");
    let title = String::from("Countess");
    let title_id = catalog.string_id("title").unwrap();
    let host = HostFn(
        |_, values: &[runtime::Value<'_>], options: FunctionOptions<'_>| {
            assert_borrowed(&values[0], &name);
            assert_borrowed(options.get(title_id).unwrap(), &title);
            Ok(values[0].clone().into_owned())
        },
    );
    let mut formatter = Formatter::new(&catalog, host).unwrap();
    let message = formatter.resolve("main").unwrap();
    let mut args = runtime::MessageArgs::new(&catalog);
    args.push("name", name.as_str()).unwrap();
    args.push("title", title.as_str()).unwrap();
    let mut out = String::new();
    formatter.format_to(message, &args, &mut out, None).unwrap();
    assert_eq!(out, format!("\u{2068}{name}\u{2069}"));
}

#[test]
fn input_and_formatter_lifetimes_are_independent() {
    let catalog = Catalog::compile_str(
        message_format::locale!("en"),
        ".input {$kind :string} .match $kind formal {{Hello {$name}}} * {{Hi {$name}}}",
    )
    .unwrap();
    let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    let message = fmt.prepare("main", ["kind", "name"]).unwrap();
    for (kind, expected) in [
        ("formal", "Hello \u{2068}Ada\u{2069}"),
        ("casual", "Hi \u{2068}Ada\u{2069}"),
    ] {
        let kind = String::from(kind);
        let name = String::from("Ada");
        let mut args = MessageArgs::new();
        args.push("kind", kind.as_str());
        args.push("name", name.as_str());
        assert!(std::ptr::eq(
            args.as_slice()[1].1.as_str().unwrap(),
            name.as_str()
        ));
        assert_eq!(fmt.format_args("main", &args).unwrap(), expected);
        let values = [kind.as_str().into(), name.as_str().into()];
        assert_eq!(message.format(&mut fmt, &values).unwrap(), expected);
    }
}

#[test]
fn retaining_text_copies_only_when_borrowed() {
    let retained: OwnedValue = {
        let text = String::from("Grace");
        Value::from(text.as_str()).into_owned()
    };
    assert_eq!(retained, Value::from("Grace"));

    let text = String::from("Ada");
    let original = text.as_ptr();
    let result = Value::from(text).into_owned();
    assert_eq!(result.as_str().unwrap().as_ptr(), original);
}

#[test]
fn owned_values_can_share_a_buffer_with_short_lived_input() {
    let catalog = Catalog::compile_str(message_format::locale!("en"), "{$name} {$number}").unwrap();
    let mut fmt = catalog.formatter(&"en".parse().unwrap()).unwrap();
    for number in [1, 2] {
        let text = String::from("Ada");
        let mut args = MessageArgs::new();
        let owned: OwnedValue = i64::from(number).into();
        args.push("number", owned);
        args.push("name", text.as_str());
        assert_eq!(
            fmt.format_args("main", &args).unwrap(),
            format!("\u{2068}Ada\u{2069} \u{2068}{number}\u{2069}")
        );
    }
}
