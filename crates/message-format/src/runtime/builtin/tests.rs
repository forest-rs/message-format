// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Host integration tests using in-memory catalogs.

use super::number::cached_decimal_formatter;
use super::*;
use crate::runtime::catalog::{FuncEntry, MessageEntry, build_catalog_with_funcs};
use crate::runtime::value::NumberLayout;
use alloc::vec;
use alloc::{
    boxed::Box,
    collections::{BTreeMap, BTreeSet},
};
use core::str::FromStr;
use fixed_decimal::Decimal;

#[test]
fn unknown_icu_field_names_survive_collection() {
    use core::fmt::Write;

    let mut collector = PartCollector::new(PartCategory::DateTime, Vec::new());
    let part = Part {
        category: "datetime",
        value: "futureField",
    };
    collector
        .with_part(part, |sink| sink.write_str("text"))
        .unwrap();
    let fields = collector.finish();
    assert_eq!(fields[0].kind.as_str(), "futureField");
    assert_eq!(fields[0].value, "text");
}

#[test]
fn nested_parts_restore_outer_labels_even_after_a_write_error() {
    use core::fmt::Write;

    let mut collector = PartCollector::new(PartCategory::DateTime, Vec::new());
    collector
        .with_part(icu_datetime::parts::SECOND, |sink| {
            sink.write_str("12")?;
            sink.with_part(icu_decimal::parts::FRACTION, |sink| {
                sink.write_str("3")?;
                let result = sink.with_part(icu_decimal::parts::INTEGER, |_| Err(fmt::Error));
                assert!(result.is_err());
                sink.write_str("4")
            })?;
            sink.write_str("5")
        })
        .unwrap();
    collector.write_str("!").unwrap();
    let fields = collector.finish();
    let labels: Vec<_> = fields
        .iter()
        .map(|field| (field.kind.as_str(), field.value.as_ref()))
        .collect();
    assert_eq!(
        labels,
        [
            ("second", "12"),
            ("fractionalSecond", "34"),
            ("second", "5"),
            ("literal", "!")
        ]
    );
}

#[derive(Default)]
struct StructuredSink {
    skip_number_fields: bool,
    kind: Option<FormattedValueKind>,
    id: Option<String>,
    direction: Option<FormatDirection>,
    locale: Option<String>,
    borrowed_locale: bool,
    value: String,
    fields: Vec<(String, String)>,
}

impl FormatSink for StructuredSink {
    fn wants_structured_output(&self) -> bool {
        true
    }

    fn wants_number_fields(&self) -> bool {
        !self.skip_number_fields
    }

    fn literal(&mut self, value: &str) {
        self.value.push_str(value);
    }

    fn expression(&mut self, value: &str) {
        self.value.push_str(value);
    }

    fn markup_open(&mut self, _name: &str, _options: &[crate::runtime::FormatOption<'_>]) {}

    fn markup_close(&mut self, _name: &str, _options: &[crate::runtime::FormatOption<'_>]) {}

    fn formatted_value(&mut self, value: &FormattedValue<'_>) {
        self.kind = Some(value.kind);
        self.id = value.id.map(ToString::to_string);
        self.direction = value.direction;
        self.locale = value.locale.as_deref().map(ToString::to_string);
        self.borrowed_locale = matches!(value.locale, Some(Cow::Borrowed(_)));
        self.value.push_str(&value.value);
        self.fields.extend(
            value
                .fields
                .iter()
                .map(|field| (field.kind.to_string(), field.value.to_string())),
        );
    }
}

struct TestBuiltinHost {
    catalog: Program,
    index: BuiltinHostCatalogIndex,
    host: BuiltinHost,
}

impl TestBuiltinHost {
    fn call(
        &mut self,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
    ) -> Result<OwnedValue, HostCallError> {
        Host::call(
            &mut self.host,
            &self.catalog,
            &self.index,
            fn_id,
            args,
            opts,
            &mut |_| {},
        )
    }

    fn call_select(
        &mut self,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
    ) -> Result<OwnedValue, HostCallError> {
        Host::call_select(
            &mut self.host,
            &self.catalog,
            &self.index,
            fn_id,
            args,
            opts,
            &mut |_| {},
        )
    }

    fn project_select(
        &mut self,
        fn_id: u16,
        value: &Value<'_>,
    ) -> Result<OwnedValue, HostCallError> {
        Host::project_select(
            &mut self.host,
            &self.catalog,
            &self.index,
            fn_id,
            value,
            &mut |_| {},
        )
    }

    fn structured(&mut self, value: &Value<'_>) -> StructuredSink {
        let mut sink = StructuredSink::default();
        assert!(Host::format_default_to(
            &mut self.host,
            &self.catalog,
            &self.index,
            value,
            &mut sink,
        ));
        sink
    }
}

fn decode_spec_option_value(value: &str) -> String {
    let Some(inner) = value.strip_prefix('|').and_then(|it| it.strip_suffix('|')) else {
        return value.to_string();
    };
    let mut out = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Build a `BuiltinHost` from function spec strings (e.g. `"number minimumFractionDigits=2"`)
/// and extra string pool entries. The first string is always the message name.
/// Function spec strings are parsed into FUNC chunk entries; remaining strings
/// (non-function) are added to the string pool for runtime option resolution.
fn builtin_host_with_funcs(func_specs: &[&str], extra_strings: &[&str]) -> TestBuiltinHost {
    builtin_host_with_catalog_parts(func_specs, extra_strings, "")
}

fn builtin_host_with_catalog_parts(
    func_specs: &[&str],
    extra_strings: &[&str],
    literals: &str,
) -> TestBuiltinHost {
    // Collect all unique strings needed for the string pool.
    let mut pool = BTreeSet::new();
    pool.insert(String::from("msg"));
    for extra in extra_strings {
        pool.insert((*extra).to_string());
    }

    // Parse function specs and collect their component strings.
    let mut parsed_funcs = Vec::new();
    for spec in func_specs {
        let mut parts = spec.split_whitespace();
        let name = parts.next().unwrap();
        pool.insert(name.to_string());
        let mut opts = Vec::new();
        for token in parts {
            if let Some((key, value)) = token.split_once('=') {
                pool.insert(key.to_string());
                let value = decode_spec_option_value(value);
                pool.insert(value.clone());
                opts.push((key, value));
            }
        }
        parsed_funcs.push((name, opts));
    }

    let strings: Vec<String> = pool.into_iter().collect();
    let string_map: BTreeMap<&str, u32> = strings
        .iter()
        .enumerate()
        .map(|(i, s)| {
            (
                s.as_str(),
                u32::try_from(i).expect("string map index must fit into u32"),
            )
        })
        .collect();

    let func_entries: Vec<FuncEntry> = parsed_funcs
        .iter()
        .map(|(name, opts)| FuncEntry {
            name_str_id: string_map[name],
            static_options: opts
                .iter()
                .map(|(k, v)| (string_map[k], string_map[v.as_str()]))
                .collect(),
        })
        .collect();

    let bytes = build_catalog_with_funcs(
        &strings.iter().map(String::as_str).collect::<Vec<_>>(),
        literals,
        &[MessageEntry {
            name_str_id: string_map["msg"],
            entry_pc: 0,
        }],
        &[crate::runtime::schema::Opcode::Halt as u8],
        &func_entries,
    );
    let catalog = Program::from_vec(bytes).expect("valid catalog");
    let locale = Locale::from_str("en-US").expect("locale");
    let mut host = BuiltinHost::new(&locale).expect("host");
    let index = host.index(&catalog).expect("index");
    TestBuiltinHost {
        catalog,
        index,
        host,
    }
}

fn builtin_host(func_specs: &[&str]) -> TestBuiltinHost {
    builtin_host_with_funcs(func_specs, &[])
}

fn assert_function_error(err: HostCallError, expected: MessageFunctionError) {
    assert_eq!(err, HostCallError::Function(expected));
}

fn assert_selector_result(catalog: &Program, result: Value<'_>, expected: &str) {
    match result {
        Value::StrRef(id) => {
            let value = catalog.string(id).expect("category in pool");
            assert_eq!(value, expected);
        }
        Value::Str(value) => assert_eq!(value, expected),
        other => panic!("unexpected selector result: {other:?}"),
    }
}

fn assert_number_rendered(host: &mut TestBuiltinHost, value: Value<'_>, expected: &str) {
    assert!(
        matches!(value, Value::Number(_)),
        "expected resolved number"
    );
    let rendered = host
        .host
        .format_default(&host.catalog, &host.index, &value)
        .expect("resolved number renders");
    assert_eq!(rendered, expected);
}

fn assert_string_resolved(value: Value<'_>, expected_text: &str) {
    match value {
        Value::String(value) => assert_eq!(value.text(), expected_text),
        other => panic!("expected resolved string, got {other:?}"),
    }
}

#[test]
fn direct_percent_matches_resolved_output() {
    let mut host = builtin_host(&["percent"]);
    for amount in [i64::MIN, -42, -1, 0, 1, 42, i64::MAX] {
        let args = [Value::Int(amount)];
        let mut direct = String::new();
        let result = Host::call_to(
            &mut host.host,
            &host.catalog,
            &host.index,
            0,
            &args,
            FunctionOptions::new(&[]),
            &mut |_| {},
            &mut direct,
        )
        .expect("direct percent");
        assert!(result.is_none());
        let resolved = host
            .call(0, &args, FunctionOptions::new(&[]))
            .expect("resolved percent");
        assert_eq!(
            direct,
            host.host
                .format_default(&host.catalog, &host.index, &resolved)
                .unwrap()
        );
    }
}

#[test]
fn direct_integer_number_calls_match_resolved_output() {
    for function in ["number", "integer"] {
        let mut host = builtin_host(&[function]);
        for amount in [i64::MIN, -42, 0, 42, i64::MAX] {
            let args = [Value::Int(amount)];
            let mut direct = String::new();
            let result = Host::call_to(
                &mut host.host,
                &host.catalog,
                &host.index,
                0,
                &args,
                FunctionOptions::new(&[]),
                &mut |_| {},
                &mut direct,
            )
            .expect("direct number");
            assert!(result.is_none(), "{function}");
            let resolved = host
                .call(0, &args, FunctionOptions::new(&[]))
                .expect("resolved number");
            assert_eq!(
                direct,
                host.host
                    .format_default(&host.catalog, &host.index, &resolved)
                    .unwrap(),
                "{function}: {amount}"
            );
        }
    }
}

#[test]
fn date_fields_select_the_requested_calendar_components() {
    let mut host = builtin_host(&[
        "date fields=weekday length=long",
        "date fields=day-weekday length=long",
        "date fields=month-day length=long",
        "date fields=month-day-weekday length=long",
        "date fields=year-month-day length=long",
        "date fields=year-month-day-weekday length=long",
        "date length=long",
    ]);
    let input = [Value::from("2024-05-01")];
    let mut dates = Vec::new();
    for (id, expected) in [
        (0, "Wednesday"),
        (1, "1 Wednesday"),
        (2, "May 1"),
        (3, "Wednesday, May 1"),
        (4, "May 1, 2024"),
        (5, "Wednesday, May 1, 2024"),
        (6, "May 1, 2024"),
    ] {
        let value = host
            .call(id, &input, FunctionOptions::new(&[]))
            .expect("date");
        assert_eq!(plain_text(&host.catalog, &value), expected, "id={id}");
        dates.push(value);
    }
    // Revisit the first date after the cache has seen other field sets.
    let sink = host.structured(&dates[0]);
    assert_eq!(
        sink.fields,
        [("weekday".to_string(), "Wednesday".to_string())]
    );
}

#[cfg(feature = "compile")]
#[test]
fn whole_number_events_retain_metadata_and_leave_date_fields_alone() {
    for src in [
        "{$n}",
        "{$n :number u:id=amount}",
        ".local $v = {$n :currency currency=EUR u:id=amount} {{{$v}{$v}}}",
        "{$n :percent u:id=amount}",
        "{$n :number notation=scientific u:id=amount}",
        "{|2026-11-04| :date u:id=day}",
    ] {
        let catalog = Program::compile_str(src).unwrap();
        let host = BuiltinHost::new(&"fr-FR".parse().unwrap()).unwrap();
        let mut formatter = crate::runtime::Executor::new(&catalog, host).unwrap();
        let message = formatter.resolve("main").unwrap();
        let args: Vec<_> = catalog
            .string_id("n")
            .map(|id| (id, Value::Float(-12345.5)))
            .into_iter()
            .collect();
        let mut full = StructuredSink::default();
        let mut whole = StructuredSink {
            skip_number_fields: true,
            ..Default::default()
        };
        formatter
            .format_to(message, &args, &mut full, None)
            .unwrap();
        formatter
            .format_to(message, &args, &mut whole, None)
            .unwrap();
        assert!(!full.fields.is_empty(), "{src}");
        assert_eq!(whole.kind, full.kind, "{src}");
        assert_eq!(whole.value, full.value, "{src}");
        assert_eq!(whole.locale, full.locale, "{src}");
        assert_eq!(whole.direction, full.direction, "{src}");
        assert_eq!(whole.id, full.id, "{src}");
        if full.kind == Some(FormattedValueKind::DateTime) {
            assert_eq!(whole.fields, full.fields);
        } else {
            assert!(whole.fields.is_empty(), "{src}");
        }
    }
}

#[cfg(feature = "compile")]
#[test]
fn structured_numbers_can_choose_a_presentation_per_occurrence() {
    #[derive(Default)]
    struct Amounts {
        text: String,
        ids: Vec<String>,
        fields: Vec<(String, String)>,
    }
    impl FormatSink for Amounts {
        fn wants_structured_output(&self) -> bool {
            true
        }
        fn literal(&mut self, s: &str) {
            self.text.push_str(s);
        }
        fn expression(&mut self, s: &str) {
            self.text.push_str(s);
        }
        fn markup_open(&mut self, _: &str, _: &[crate::parts::FormatOption<'_>]) {}
        fn markup_close(&mut self, _: &str, _: &[crate::parts::FormatOption<'_>]) {}
        fn formatted_number(&mut self, number: &FormattedNumber<'_>) {
            if number.id.is_some() {
                assert_eq!(number.locale, "en-US");
            }
            self.ids.push(number.id.unwrap_or_default().to_string());
            match number.id {
                Some("skip") => assert_eq!(number.direction, Some(FormatDirection::RightToLeft)),
                Some("text") => number.write_to(&mut self.text).unwrap(),
                _ => number.for_each_field(|kind, text| {
                    self.fields.push((kind.to_string(), text.to_string()));
                    self.text.push_str(text);
                }),
            }
        }
    }

    let catalog = Program::compile_str(
        ".local $v = {$n :number u:id=text} {{{$n :integer u:id=skip u:dir=rtl}{$v}{$n}}}",
    )
    .unwrap();
    let host = BuiltinHost::new(&"en-US".parse().unwrap()).unwrap();
    let mut fmt = crate::runtime::Executor::new(&catalog, host).unwrap();
    let args = [(catalog.string_id("n").unwrap(), Value::Int(12345))];
    let mut sink = Amounts::default();
    fmt.format_to(fmt.resolve("main").unwrap(), &args, &mut sink, None)
        .unwrap();
    assert_eq!(sink.ids, ["skip", "text", ""]);
    assert_eq!(sink.text, "\u{2067}\u{2069}12,345\u{2068}12,345\u{2069}");
    assert_eq!(
        sink.fields,
        [
            ("integer".to_string(), "12".to_string()),
            ("group".to_string(), ",".to_string()),
            ("integer".to_string(), "345".to_string()),
        ]
    );

    for src in [
        "{$n :currency currency=USD}",
        "{$n :percent}",
        "{$n :number notation=scientific}",
        "{$n :number minimumFractionDigits=2}",
    ] {
        let catalog = Program::compile_str(src).unwrap();
        let host = BuiltinHost::new(&"fr-FR".parse().unwrap()).unwrap();
        let mut formatter = crate::runtime::Executor::new(&catalog, host).unwrap();
        let message = formatter.resolve("main").unwrap();
        let args = [(catalog.string_id("n").unwrap(), Value::Float(-12345.5))];
        let mut full = StructuredSink::default();
        let mut streamed = Amounts::default();
        formatter
            .format_to(message, &args, &mut full, None)
            .unwrap();
        formatter
            .format_to(message, &args, &mut streamed, None)
            .unwrap();
        assert_eq!(streamed.ids, [""]);
        assert_eq!(streamed.text, full.value, "{src}");
        assert_eq!(streamed.fields, full.fields, "{src}");
    }
}

#[cfg(feature = "compile")]
#[test]
fn reused_dates_keep_their_fields_and_original_time() {
    let catalog = Program::compile_str(
        ".local $d = {|2026-11-04T12:34:56| :date} {{{$d} / {$d :time} / {$d}}}",
    )
    .unwrap();
    let host = BuiltinHost::new(&"en".parse().unwrap()).unwrap();
    let mut formatter = crate::runtime::Executor::new(&catalog, host).unwrap();
    let message = formatter.resolve("main").unwrap();
    let mut plain = String::new();
    formatter.format_to(message, &[], &mut plain, None).unwrap();
    let mut sink = StructuredSink::default();
    formatter.format_to(message, &[], &mut sink, None).unwrap();
    assert_eq!(sink.value, plain);
    let fields: Vec<_> = sink
        .fields
        .iter()
        .filter(|(kind, _)| kind != "literal")
        .map(|(kind, text)| (kind.as_str(), text.as_str()))
        .collect();
    assert_eq!(
        fields,
        [
            ("month", "Nov"),
            ("day", "4"),
            ("year", "2026"),
            ("hour", "12"),
            ("minute", "34"),
            ("dayPeriod", "PM"),
            ("month", "Nov"),
            ("day", "4"),
            ("year", "2026"),
        ]
    );
}

#[test]
fn reannotated_date_preserves_the_original_fraction_and_offset() {
    let mut host = builtin_host(&[
        "date",
        "datetime hour=2-digit minute=2-digit second=2-digit fractionalSecondDigits=3 hourCycle=h23 timeZoneName=longOffset",
    ]);
    let input = Value::from("2026-11-04T12:34:56.789+05:30");
    let date = host.call(0, &[input], FunctionOptions::new(&[])).unwrap();
    let timestamp = host.call(1, &[date], FunctionOptions::new(&[])).unwrap();
    let sink = host.structured(&timestamp);
    assert_eq!(sink.value, "12:34:56.789 GMT+05:30");
    assert!(
        sink.fields
            .iter()
            .any(|(kind, text)| kind == "fractionalSecond" && text == "789")
    );
    assert!(
        sink.fields
            .iter()
            .any(|(kind, text)| kind == "timeZoneName" && text == "GMT+05:30")
    );
}

#[test]
fn direct_datetime_functions_match_resolved_output() {
    for (function, input) in [
        ("date", "2024-05-01T14:30:00"),
        ("date length=long", "2024-05-01T14:30:00"),
        ("date fields=month-day-weekday length=short", "2024-05-01"),
        ("time", "2024-05-01T14:30:00"),
        ("time", "2024-05-01"),
        ("datetime", "2024-05-01T14:30:00"),
        (
            "datetime year=numeric month=2-digit day=2-digit",
            "2024-05-01T14:30:00",
        ),
    ] {
        let mut host = builtin_host(&[function]);
        let args = [Value::from(input)];
        let mut direct = String::new();
        let result = Host::call_to(
            &mut host.host,
            &host.catalog,
            &host.index,
            0,
            &args,
            FunctionOptions::new(&[]),
            &mut |_| {},
            &mut direct,
        )
        .expect("direct datetime");
        assert!(result.is_none(), "{function}");
        let resolved = host
            .call(0, &args, FunctionOptions::new(&[]))
            .expect("resolved datetime");
        assert_eq!(
            direct,
            host.host
                .format_default(&host.catalog, &host.index, &resolved)
                .unwrap(),
            "{function}"
        );
    }
}

#[test]
fn stored_currency_borrows_the_rounded_presentation() {
    let mut host = builtin_host(&["currency currency=USD currencySign=accounting"]);
    let value = host
        .call(0, &[Value::from("-999.999")], FunctionOptions::new(&[]))
        .unwrap();
    let Value::Formatted(value) = value else {
        panic!("expected currency")
    };
    assert_eq!(value.text(), "($1,000.00)");
    emit_resolved_parts(&value, |fields| {
        let parts: Vec<_> = fields
            .iter()
            .map(|field| {
                let Cow::Borrowed(text) = field.value else {
                    panic!("currency field should borrow")
                };
                (field.kind, text)
            })
            .collect();
        assert_eq!(
            parts,
            [
                (FormatFieldKind::LITERAL, "("),
                (FormatFieldKind::CURRENCY, "$"),
                (FormatFieldKind::INTEGER, "1"),
                (FormatFieldKind::GROUP, ","),
                (FormatFieldKind::INTEGER, "000"),
                (FormatFieldKind::DECIMAL, "."),
                (FormatFieldKind::FRACTION, "00"),
                (FormatFieldKind::LITERAL, ")"),
            ]
        );
    });
}

#[test]
fn currency_preserves_localized_signs_and_zero_fraction_currencies() {
    let mut host = builtin_host(&["currency currency=JPY"]);
    host.host = BuiltinHost::new(&"ar-EG".parse().unwrap()).unwrap();
    let value = host
        .call(0, &[Value::from("-12345.67")], FunctionOptions::new(&[]))
        .unwrap();
    let sink = host.structured(&value);
    let fields: Vec<_> = sink
        .fields
        .iter()
        .map(|(kind, text)| (kind.as_str(), text.as_str()))
        .collect();
    assert_eq!(fields[0], ("minusSign", "\u{61c}-"));
    assert_eq!(fields[1], ("literal", "\u{200f}"));
    assert_eq!(fields[3], ("group", "٬"));
    assert_eq!(fields[4], ("integer", "٣٤٦"));
    assert!(
        !fields
            .iter()
            .any(|(kind, _)| matches!(*kind, "decimal" | "fraction"))
    );
}

#[test]
fn currency_precision_uses_the_original_amount_and_resets_to_currency_defaults() {
    let mut host = builtin_host(&[
        "currency currency=EUR fractionDigits=0",
        "currency",
        "currency fractionDigits=3",
        "currency fractionDigits=auto",
    ]);
    let amount = host
        .call(0, &[Value::from("999.9945")], FunctionOptions::new(&[]))
        .unwrap();
    let integer = host.structured(&amount);
    assert_eq!(integer.value, "€1,000");
    assert!(!integer.fields.iter().any(|(kind, _)| kind == "fraction"));
    for (id, expected) in [
        (1, "€1,000"),
        (2, "€999.995"),
        (3, "€999.99"),
        (1, "€1,000"),
    ] {
        let result = host
            .call(
                id,
                core::slice::from_ref(&amount),
                FunctionOptions::new(&[]),
            )
            .unwrap();
        assert_eq!(host.structured(&result).value, expected);
    }
}

#[test]
fn currency_precision_controls_plural_selection_and_accepts_dynamic_digits() {
    let mut host = builtin_host_with_funcs(
        &["currency currency=USD currencyDisplay=name"],
        &["fractionDigits"],
    );
    let digits = host.catalog.string_id("fractionDigits").unwrap();
    for (value, expected) in [(0, "1 US dollar"), (2, "1.00 US dollars")] {
        let result = host
            .call(
                0,
                &[Value::Int(1)],
                FunctionOptions::new(&[(digits, Value::Int(value))]),
            )
            .unwrap();
        assert_eq!(host.structured(&result).value, expected);
    }
    for invalid in ["-1", "+1", "01", "1.5", "bogus", "100"] {
        let mut errors = Vec::new();
        let result = Host::call(
            &mut host.host,
            &host.catalog,
            &host.index,
            0,
            &[Value::Int(1)],
            FunctionOptions::new(&[(digits, Value::from(invalid))]),
            &mut |error| errors.push(error),
        )
        .unwrap();
        assert_eq!(errors, [MessageFunctionError::BadOption]);
        assert_eq!(host.structured(&result).value, "1.00 US dollars");
    }
}

#[test]
fn direct_currency_matches_resolved_output() {
    #[derive(Default)]
    struct ExpressionEvents(Vec<String>);

    // An existing sink with no writer override still receives one complete
    // expression, even when ICU writes signs, separators, and digits apart.
    impl FormatSink for ExpressionEvents {
        fn literal(&mut self, _: &str) {
            panic!("currency must be an expression");
        }
        fn expression(&mut self, value: &str) {
            self.0.push(value.into());
        }
        fn markup_open(&mut self, _: &str, _: &[crate::runtime::FormatOption<'_>]) {}
        fn markup_close(&mut self, _: &str, _: &[crate::runtime::FormatOption<'_>]) {}
    }

    for tag in ["en-US", "sv", "ar-EG"] {
        for function in [
            "currency currency=USD currencyDisplay=code",
            "currency currency=EUR currencyDisplay=symbol",
            "currency currency=USD currencyDisplay=narrowSymbol",
            "currency currency=USD currencyDisplay=name",
            "currency currency=EUR currencyDisplay=never",
            "currency currency=USD currencySign=accounting",
            "currency currency=JPY currencyDisplay=code",
            "currency currency=JPY fractionDigits=3",
            "currency currency=USD fractionDigits=0 currencySign=accounting",
        ] {
            let mut host = builtin_host(&[function]);
            host.host = BuiltinHost::new(&tag.parse().expect("locale")).expect("host");
            for amount in ["12345.67", "-42.50", "0.00", "0.005"] {
                let args = [Value::from(Decimal::from_str(amount).expect("decimal"))];
                let mut direct = String::new();
                let mut events = ExpressionEvents::default();
                for sink in [&mut direct as &mut dyn FormatSink, &mut events] {
                    let result = Host::call_to(
                        &mut host.host,
                        &host.catalog,
                        &host.index,
                        0,
                        &args,
                        FunctionOptions::new(&[]),
                        &mut |error| panic!("unexpected diagnostic: {error:?}"),
                        sink,
                    )
                    .expect("direct currency");
                    assert!(result.is_none(), "{tag}: {function}");
                }
                assert_eq!(events.0, [direct.clone()], "one complete expression");
                let resolved = host
                    .call(0, &args, FunctionOptions::new(&[]))
                    .expect("resolved currency");
                assert_eq!(
                    direct,
                    host.host
                        .format_default(&host.catalog, &host.index, &resolved)
                        .unwrap(),
                    "{tag}: {function}: {amount}"
                );
            }
        }
    }
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "builtin host must only surface function-shaped errors")]
fn into_host_call_error_rejects_unexpected_runtime_errors_in_debug() {
    let _ = into_host_call_error(FormatError::MissingArg("value".to_string()));
}

#[cfg(not(debug_assertions))]
#[test]
fn into_host_call_error_collapses_unexpected_runtime_errors_in_release() {
    let err = into_host_call_error(FormatError::MissingArg("value".to_string()));
    assert_function_error(
        err,
        MessageFunctionError::Implementation(ImplementationFailure::Host),
    );
}

#[test]
fn builtin_host_maps_number_function() {
    let host = builtin_host(&["number"]);
    assert_eq!(host.index.by_id.len(), 1);
}

#[test]
fn test_functions_require_an_explicit_conformance_host() {
    let ordinary = builtin_host(&[
        "test:select",
        "test:function",
        "test:format",
        "test:undefined",
    ]);
    let mut suite = BuiltinHost::for_conformance(&ordinary.host.locale).unwrap();
    let index = suite.index(&ordinary.catalog).unwrap();
    for id in 0..4 {
        assert_eq!(
            ordinary
                .host
                .function_is_known(&ordinary.catalog, &ordinary.index, id),
            Some(false)
        );
        assert_eq!(
            suite.function_is_known(&ordinary.catalog, &index, id),
            Some(id < 3)
        );
    }
}

#[test]
fn test_select_preserves_only_explicitly_resolved_precision() {
    let mut host = builtin_host(&["test:select decimalPlaces=1", "test:select"]);
    host.host = BuiltinHost::for_conformance(&host.host.locale).unwrap();
    host.index = host.host.index(&host.catalog).unwrap();
    let resolved = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("resolved selector");
    let Value::ResolvedSelect(value) = &resolved else {
        panic!("test:select must return a resolved selector");
    };
    assert_eq!(value.text(), "1.0");

    let aliased = host
        .call(
            1,
            core::slice::from_ref(&resolved),
            FunctionOptions::new(&[]),
        )
        .expect("aliased selector");
    let Value::ResolvedSelect(value) = &aliased else {
        panic!("test:select must return a resolved selector");
    };
    assert_eq!(value.text(), "1.0");

    let raw = host
        .call(1, &[Value::from("1.0")], FunctionOptions::new(&[]))
        .expect("raw selector");
    let Value::ResolvedSelect(value) = &raw else {
        panic!("test:select must return a resolved selector");
    };
    assert_eq!(value.text(), "1");
}

#[test]
fn structured_parts_borrow_short_locale_tags_and_preserve_long_extensions() {
    let mut host = builtin_host(&["string", "number", "date"]);
    let long = format!("en-US-x{}", "-abcdefgh".repeat(16));
    for tag in [
        "en",
        "en-US",
        "zh-Hant-TW",
        "fr-CA-u-nu-latn",
        long.as_str(),
    ] {
        host.host = BuiltinHost::new(&tag.parse().expect("locale")).expect("host");
        for (id, input) in [
            (0, Value::from("hello")),
            (1, Value::Int(42)),
            (2, Value::from("2026-06-01")),
        ] {
            let value = host
                .call(id, &[input], FunctionOptions::new(&[]))
                .expect("resolved");
            let part = host.structured(&value);
            assert_eq!(part.locale.as_deref(), Some(tag));
            if tag != long {
                assert!(part.borrowed_locale, "{tag}");
            }
        }
    }
}

#[test]
fn formatted_values_retain_their_source_for_reannotation() {
    let mut host = builtin_host(&[
        "datetime dateLength=long timePrecision=second",
        "date",
        "percent",
        "currency currency=EUR",
        "currency",
    ]);
    let datetime = host
        .call(
            0,
            &[Value::from("2006-01-02T15:04:06")],
            FunctionOptions::new(&[]),
        )
        .expect("datetime resolves");
    host.call(1, &[datetime], FunctionOptions::new(&[]))
        .expect("datetime can be reannotated as a date");

    let percent = host
        .call(2, &[Value::Float(0.01)], FunctionOptions::new(&[]))
        .expect("percent resolves");
    host.call(2, &[percent], FunctionOptions::new(&[]))
        .expect("percent can be reannotated");

    let currency = host
        .call(3, &[Value::Int(42)], FunctionOptions::new(&[]))
        .expect("currency resolves");
    host.call(4, &[currency], FunctionOptions::new(&[]))
        .expect("currency inherits its required option");
}

#[test]
fn resolved_number_exposes_exact_text_without_formatting_options() {
    let mut host = builtin_host(&["number minimumFractionDigits=2 useGrouping=always"]);
    let out = host
        .call(
            0,
            &[Value::Int(9_007_199_254_740_993)],
            FunctionOptions::new(&[]),
        )
        .expect("resolved");
    let Value::Number(number) = out else {
        panic!("number function must return a resolved number");
    };
    assert_eq!(number.text(), "9007199254740993");
    assert_eq!(
        host.host
            .format_default(&host.catalog, &host.index, &Value::Number(number)),
        Some("9,007,199,254,740,993.00".to_string())
    );
}

#[test]
fn dynamic_select_reports_error_and_marks_resolved_number_unselectable() {
    let mut host = builtin_host_with_funcs(&["number"], &["select", "exact"]);
    let select_id = host.catalog.string_id("select").expect("select in pool");
    let mut errors = Vec::new();
    let out = Host::call(
        &mut host.host,
        &host.catalog,
        &host.index,
        0,
        &[Value::Int(1)],
        FunctionOptions::new(&[(select_id, Value::from("exact"))]),
        &mut |error| errors.push(error),
    )
    .expect("formatting remains available");
    assert_eq!(errors, vec![MessageFunctionError::BadOption]);
    let Value::Number(number) = out else {
        panic!("number function must return a resolved number");
    };
    assert_eq!(number.selection, NumberSelection::Invalid);
}

#[test]
fn unresolved_select_disables_selection_without_a_second_error() {
    let TestBuiltinHost {
        mut host,
        catalog,
        index,
    } = builtin_host(&["number select=plural"]);
    let key = catalog.string_id("select").unwrap();
    let raw = [(key, Value::Fallback(key))];
    let options = FunctionOptions::new(&raw);
    let args = [Value::Int(1)];
    let mut unexpected = |error| panic!("duplicate diagnostic: {error:?}");
    let value = host
        .call(&catalog, &index, 0, &args, options, &mut unexpected)
        .unwrap();
    let Value::Number(number) = value else {
        panic!("expected a resolved number");
    };
    assert_eq!(number.selection, NumberSelection::Invalid);
    let selected = host
        .call_select(&catalog, &index, 0, &args, options, &mut unexpected)
        .unwrap();
    assert_eq!(selected, Value::Null);
}

#[test]
fn static_select_keeps_selection_provenance_on_resolved_number() {
    let mut host = builtin_host(&["number select=plural"]);
    let out = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("formatting remains available");
    let Value::Number(number) = out else {
        panic!("number function must return a resolved number");
    };
    assert_eq!(number.selection, NumberSelection::Plural);
}

#[test]
fn inherited_select_reports_error_on_reannotation() {
    let mut host = builtin_host(&["number select=plural", "number"]);
    let first = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("first annotation");
    let mut errors = Vec::new();
    let second = Host::call(
        &mut host.host,
        &host.catalog,
        &host.index,
        1,
        &[first],
        FunctionOptions::new(&[]),
        &mut |error| errors.push(error),
    )
    .expect("formatting remains available");
    assert_eq!(errors, vec![MessageFunctionError::BadOption]);
    let Value::Number(number) = second else {
        panic!("number function must return a resolved number");
    };
    assert_eq!(number.selection, NumberSelection::Invalid);
}

#[test]
fn call_select_does_not_recover_invalid_stored_selection() {
    let mut host =
        builtin_host_with_funcs(&["number", "number select=plural"], &["select", "exact"]);
    let select_id = host.catalog.string_id("select").expect("select in pool");
    let mut errors = Vec::new();
    let stored = Host::call(
        &mut host.host,
        &host.catalog,
        &host.index,
        0,
        &[Value::Int(1)],
        FunctionOptions::new(&[(select_id, Value::from("exact"))]),
        &mut |error| errors.push(error),
    )
    .expect("formatting remains available");
    assert_eq!(errors, vec![MessageFunctionError::BadOption]);
    let selected = host
        .call_select(1, &[stored], FunctionOptions::new(&[]))
        .expect("invalid selection uses default");
    assert_eq!(selected, Value::Null);
}

#[test]
fn project_select_uses_valid_mode_from_stored_number() {
    let mut host = builtin_host(&["number select=plural", "number"]);
    let stored = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("stored number");
    let selected = host.project_select(0, &stored).expect("stored selection");
    assert_selector_result(&host.catalog, selected, "one");
}

#[test]
fn reannotation_validates_inherited_fraction_options() {
    let mut host = builtin_host(&[
        "number minimumFractionDigits=3",
        "number maximumFractionDigits=2",
    ]);
    let resolved = host
        .call(0, &[Value::Float(4.2)], FunctionOptions::new(&[]))
        .expect("first annotation");
    let err = host
        .call(1, &[resolved], FunctionOptions::new(&[]))
        .expect_err("merged options must be validated");
    assert_function_error(err, MessageFunctionError::BadOption);
}

#[test]
fn builtin_host_applies_number_minimum_fraction_digits() {
    let mut host = builtin_host(&["number minimumFractionDigits=2"]);
    let out = host
        .call(0, &[Value::from("4.2")], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "4.20");
}

#[test]
fn invalid_digit_counts_report_bad_option_and_keep_the_number() {
    for (function, expected) in [
        ("number minimumFractionDigits=foo", "4.2"),
        ("integer minimumFractionDigits=foo", "4"),
        ("number minimumFractionDigits=21", "4.2"),
        ("number minimumIntegerDigits=22", "4.2"),
        ("number maximumFractionDigits=01", "4.2"),
        ("number minimumSignificantDigits=0", "4.2"),
        ("number maximumSignificantDigits=22", "4.2"),
        ("number minimumIntegerDigits=+3 signDisplay=always", "+4.2"),
        ("percent minimumFractionDigits=foo", "420%"),
        ("offset add=2 minimumFractionDigits=foo", "6.2"),
    ] {
        let mut host = builtin_host(&[function]);
        let mut errors = Vec::new();
        let out = Host::call(
            &mut host.host,
            &host.catalog,
            &host.index,
            0,
            &[Value::from("4.2")],
            FunctionOptions::new(&[]),
            &mut |error| errors.push(error),
        )
        .expect("valid operand");
        assert_eq!(errors, [MessageFunctionError::BadOption], "{function}");
        assert_eq!(
            host.host
                .format_default(&host.catalog, &host.index, &out)
                .unwrap(),
            expected,
            "{function}"
        );
    }
}

#[test]
fn builtin_host_rejects_invalid_sign_display_literal() {
    let mut host = builtin_host(&["number signDisplay=bogus"]);
    let err = host
        .call(0, &[Value::Int(5)], FunctionOptions::new(&[]))
        .expect_err("must fail");
    assert_function_error(err, MessageFunctionError::BadOption);
}

#[test]
fn percent_paths_reject_invalid_sign_display_literal() {
    for function in [
        "number style=percent signDisplay=bogus",
        "percent signDisplay=bogus",
    ] {
        let mut host = builtin_host(&[function]);
        let err = host
            .call(0, &[Value::Int(5)], FunctionOptions::new(&[]))
            .expect_err("must fail");
        assert_function_error(err, MessageFunctionError::BadOption);
    }
}

#[test]
fn builtin_host_rejects_invalid_use_grouping_literal() {
    let mut host = builtin_host(&["number useGrouping=bogus"]);
    let err = host
        .call(0, &[Value::Int(5)], FunctionOptions::new(&[]))
        .expect_err("must fail");
    assert_function_error(err, MessageFunctionError::BadOption);
}

#[test]
fn builtin_host_formats_integral_float_minimum_fraction_digits() {
    let mut host = builtin_host(&["number minimumFractionDigits=3"]);
    let out = host
        .call(0, &[Value::Float(42.0)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "42.000");
}

#[test]
fn builtin_host_keeps_exact_integral_float_payloads_integer() {
    let mut host = builtin_host(&["number"]);
    for (input, expected) in [
        (MAX_EXACT_I64_IN_F64 as f64, MAX_EXACT_I64_IN_F64),
        (-(MAX_EXACT_I64_IN_F64 as f64), -MAX_EXACT_I64_IN_F64),
    ] {
        let out = host
            .call(0, &[Value::Float(input)], FunctionOptions::new(&[]))
            .expect("formatted");
        let Value::Number(number) = out else {
            panic!("expected resolved number");
        };
        assert_eq!(number.value, NumberValue::Integer(expected));
    }
}

#[test]
fn builtin_host_keeps_fractional_and_large_integral_float_decimals() {
    let mut host = builtin_host(&["number"]);
    let fractional = host
        .call(0, &[Value::Float(4.25)], FunctionOptions::new(&[]))
        .expect("formatted");
    let Value::Number(number) = fractional else {
        panic!("expected resolved number");
    };
    assert!(matches!(number.value, NumberValue::Decimal(_)));

    let large = host
        .call(0, &[Value::Float(1e23)], FunctionOptions::new(&[]))
        .expect("formatted");
    let Value::Number(number) = large else {
        panic!("expected resolved number");
    };
    assert!(matches!(number.value, NumberValue::Decimal(_)));
    assert_eq!(number.text(), "100000000000000000000000");
}

#[test]
fn builtin_host_formats_large_integer_minimum_fraction_digits_exactly() {
    let mut host = builtin_host(&["number minimumFractionDigits=2"]);
    let out = host
        .call(0, &[Value::Int(i64::MAX)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "9,223,372,036,854,775,807.00");
}

#[test]
fn resolved_numbers_use_locale_decimal_symbols() {
    let locale = Locale::from_str("fr-FR").expect("locale");
    let number = ResolvedNumber::new(
        NumberValue::Integer(1_234),
        NumberFormatOptions::DEFAULT,
        NumberSelection::None,
        false,
    );
    assert_eq!(
        render_resolved_number(&locale, &mut IcuFormatterCache::default(), &number)
            .expect("formatted"),
        "1\u{202f}234"
    );
}

#[test]
fn unmodified_decimals_preserve_sign_scale_and_grouping() {
    let locale = Locale::from_str("fr-FR").expect("locale");
    let mut cache = IcuFormatterCache::default();
    let decimal = |text| NumberValue::Decimal(Box::new(Decimal::from_str(text).unwrap()));
    for (value, expected) in [
        (decimal("-0.00"), "-0,00"),
        (decimal("12345.6700"), "12\u{202f}345,6700"),
        (
            NumberValue::Integer(i64::MIN),
            "-9\u{202f}223\u{202f}372\u{202f}036\u{202f}854\u{202f}775\u{202f}808",
        ),
    ] {
        let number = ResolvedNumber::new(
            value,
            NumberFormatOptions::DEFAULT,
            NumberSelection::None,
            false,
        );
        assert_eq!(
            render_resolved_number(&locale, &mut cache, &number).unwrap(),
            expected
        );
        emit_resolved_number(&locale, &mut cache, &number, |source| {
            let number = FormattedNumber::new("fr-FR", None, source);
            let mut text = String::new();
            number.write_to(&mut text).unwrap();
            assert_eq!(text, expected);
            let mut joined = String::new();
            number.for_each_field(|_, s| joined.push_str(s));
            assert_eq!(joined, text);
        })
        .unwrap();
    }
}

#[test]
fn structured_decimal_fields_borrow_multibyte_output() {
    let locale = Locale::from_str("fr-FR").unwrap();
    let mut cache = IcuFormatterCache::default();
    let formatter =
        cached_decimal_formatter(&locale, &mut cache, NumberGrouping::Auto, None).unwrap();
    let value = Decimal::from_str("-12345.60").unwrap();
    emit_decimal(&formatter.format(&value), |text, fields| {
        assert_eq!(text, "-12\u{202f}345,60");
        let mut rest = text;
        for field in fields {
            let Cow::Borrowed(part) = field.value else {
                panic!("short fields should borrow")
            };
            assert_eq!(part.as_ptr(), rest.as_ptr());
            rest = rest.strip_prefix(part).unwrap();
        }
        assert!(rest.is_empty());
        assert_eq!(fields[2].kind, FormatFieldKind::GROUP);
        assert_eq!(fields[2].value, "\u{202f}");
    })
    .unwrap();
}

#[test]
fn structured_decimals_preserve_all_fields_past_inline_capacity() {
    let locale = Locale::from_str("en").unwrap();
    let mut cache = IcuFormatterCache::default();
    // Exhaust field slots with grouping, then bytes without grouping.
    for (digits, grouping) in [(48, NumberGrouping::Auto), (150, NumberGrouping::Never)] {
        let value = Decimal::from_str(&"1".repeat(digits)).unwrap();
        let formatter = cached_decimal_formatter(&locale, &mut cache, grouping, None).unwrap();
        let formatted = formatter.format(&value);
        let expected = collect_icu_parts(&formatted, PartCategory::Decimal).unwrap();
        emit_decimal(&formatted, |text, fields| {
            assert_eq!(text, formatted.to_string());
            assert_eq!(fields, expected);
        })
        .unwrap();
        let mut seen = vec![];
        visit_decimal(&formatted, |kind, text| {
            seen.push((kind.to_string(), text.to_string()));
        });
        assert_eq!(
            seen,
            expected
                .iter()
                .map(|field| (field.kind.to_string(), field.value.to_string()))
                .collect::<Vec<_>>()
        );
        let expected = formatted.to_string();
        let number = ResolvedNumber::new(
            NumberValue::Decimal(Box::new(value)),
            NumberFormatOptions {
                grouping,
                ..NumberFormatOptions::DEFAULT
            },
            NumberSelection::None,
            false,
        );
        emit_resolved_number(&locale, &mut cache, &number, |source| {
            let number = FormattedNumber::new("en", None, source);
            number.present(false, |v| {
                assert_eq!(v.value, expected);
                assert!(v.fields.is_empty());
            });
        })
        .unwrap();
    }
}

#[test]
fn builtin_host_applies_maximum_fraction_digits_rounding() {
    let mut host = builtin_host(&["number maximumFractionDigits=2"]);
    let out = host
        .call(0, &[Value::Float(4.256)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "4.26");
}

#[test]
fn builtin_host_rejects_invalid_min_then_max_fraction_digit_range() {
    let mut host = builtin_host(&["number minimumFractionDigits=4 maximumFractionDigits=2"]);
    let err = host
        .call(0, &[Value::Float(4.2)], FunctionOptions::new(&[]))
        .expect_err("must fail");
    assert_function_error(err, MessageFunctionError::BadOption);
}

#[test]
fn builtin_host_preserves_negative_zero_fraction_formatting() {
    let mut host = builtin_host(&["number minimumFractionDigits=2"]);
    let out = host
        .call(0, &[Value::Float(-0.0)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "-0.00");
}

#[test]
fn builtin_host_preserves_negative_zero_string_sign() {
    let mut host = builtin_host(&["number"]);
    let out = host
        .call(0, &[Value::from("-0")], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "-0");
}

#[test]
fn builtin_host_preserves_nonfinite_number_rendering() {
    let mut host = builtin_host(&["number"]);
    let infinity = host
        .call(0, &[Value::Float(f64::INFINITY)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, infinity, "inf");

    let mut offset = builtin_host(&["offset add=1"]);
    let infinity = offset
        .call(0, &[Value::Float(f64::INFINITY)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut offset, infinity, "inf");
}

#[test]
fn runtime_option_overrides_static_option() {
    let mut host = builtin_host_with_funcs(
        &["number minimumFractionDigits=2"],
        &["minimumFractionDigits", "3"],
    );
    let mfd_str_id = host
        .catalog
        .string_id("minimumFractionDigits")
        .expect("minimumFractionDigits in pool");
    let out = host
        .call(
            0,
            &[Value::Float(4.2)],
            FunctionOptions::new(&[(mfd_str_id, Value::from("3"))]),
        )
        .expect("formatted");
    assert_number_rendered(&mut host, out, "4.200");
}

#[test]
fn unknown_runtime_option_key_is_ignored() {
    let mut host = builtin_host_with_funcs(&["number minimumFractionDigits=2"], &["mystery", "7"]);
    let mystery_str_id = host.catalog.string_id("mystery").expect("mystery in pool");
    let out = host
        .call(
            0,
            &[Value::Float(4.2)],
            FunctionOptions::new(&[(mystery_str_id, Value::from("7"))]),
        )
        .expect("formatted");
    assert_number_rendered(&mut host, out, "4.20");
}

#[test]
fn runtime_option_key_out_of_range_is_error() {
    let mut host = builtin_host(&["number minimumFractionDigits=2"]);
    let err = host
        .call(
            0,
            &[Value::Float(4.2)],
            FunctionOptions::new(&[(99, Value::from("3"))]),
        )
        .expect_err("must fail");
    assert_function_error(err, MessageFunctionError::BadOption);
}

#[test]
fn string_u_dir_wraps_text_with_expected_isolates() {
    let cases = [
        (
            "string u:dir=ltr",
            "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}",
        ),
        ("string u:dir=rtl", "hello"),
        (
            "string u:dir=auto",
            "\u{05E9}\u{05DC}\u{05D5}\u{05DD} world",
        ),
    ];
    for (func, input) in cases {
        let mut host = builtin_host(&[func]);
        let out = host
            .call(0, &[Value::from(input)], FunctionOptions::new(&[]))
            .expect("formatted");
        assert_string_resolved(out, input);
    }
}

#[test]
fn string_u_dir_ignores_bidi_controls_in_option_value() {
    let mut host = builtin_host(&["string u:dir=|\u{2067}rtl\u{2069}|"]);
    let out = host
        .call(0, &[Value::from("abc")], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_string_resolved(out, "abc");
}

#[test]
fn normalized_options_are_scoped_to_one_function_and_last_wins() {
    let mut host = builtin_host(&[
        "number minimumFractionDigits=1 \u{2068}minimumFractionDigits\u{2069}=\u{200e}3",
        "number",
        "number minimumFractionDigits=2",
    ]);
    for (id, expected) in [(0, "4.200"), (1, "4.2"), (2, "4.20")] {
        let out = host
            .call(id, &[Value::Float(4.2)], FunctionOptions::new(&[]))
            .expect("formatted");
        assert_number_rendered(&mut host, out, expected);
    }
}

#[test]
fn number_option_key_with_bidi_controls_is_recognized() {
    let mut host = builtin_host(&["number \u{2068}minimumFractionDigits\u{2069}=2"]);
    let out = host
        .call(0, &[Value::Float(4.2)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "4.20");
}

#[test]
fn runtime_direction_replaces_an_invalid_literal_before_validation() {
    let mut host = builtin_host(&["number u:dir=up"]);
    let key = host.catalog.string_id("u:dir").unwrap();
    let mut errors = Vec::new();
    let mut render = |opts| {
        let value = Host::call(
            &mut host.host,
            &host.catalog,
            &host.index,
            0,
            &[Value::Int(1234)],
            opts,
            &mut |error| errors.push(error),
        )
        .unwrap();
        host.structured(&value).value
    };
    let runtime = [(key, Value::Str("rtl".into()))];
    assert_eq!(
        render(FunctionOptions::new(&runtime)),
        "\u{2067}1,234\u{2069}"
    );
    assert_eq!(render(FunctionOptions::new(&[])), "1,234");
    assert_eq!(errors, [MessageFunctionError::BadOption]);
}

#[test]
fn direction_survives_reannotation_without_entering_the_payload() {
    let mut host = builtin_host(&[
        "number u:dir=rtl",
        "number minimumFractionDigits=2 u:dir=inherit",
        "currency currency=USD",
        "currency u:dir=ltr",
    ]);
    let mut value = Value::Int(1234);
    for (id, text, opening) in [
        (0, "1,234", "\u{2067}"),
        (1, "1,234.00", "\u{2067}"),
        (2, "$1,234.00", "\u{2067}"),
        (3, "$1,234.00", "\u{2066}"),
    ] {
        value = host.call(id, &[value], FunctionOptions::new(&[])).unwrap();
        match &value {
            Value::Number(number) => assert_eq!(number.text(), "1234"),
            Value::Formatted(formatted) => assert_eq!(formatted.text(), text),
            _ => panic!("expected a number or currency"),
        }
        let expected = format!("{opening}{text}\u{2069}");
        assert_eq!(
            host.host
                .format_default(&host.catalog, &host.index, &value)
                .unwrap(),
            expected
        );
        assert_eq!(host.structured(&value).value, expected);
    }
}

#[test]
fn string_direction_preserves_input_controls_in_every_output_mode() {
    let mut host = builtin_host(&["string u:dir=rtl"]);
    for text in [
        "world",
        "\u{2066}world\u{2069}",
        "\u{2066}a\u{2069} + \u{2066}b\u{2069}",
    ] {
        let value = host
            .call(0, &[Value::Str(text.into())], FunctionOptions::new(&[]))
            .expect("resolved");
        let expected = format!("\u{2067}{text}\u{2069}");
        let mut plain = String::new();
        assert!(
            host.host
                .format_default_to(&host.catalog, &host.index, &value, &mut plain)
        );
        assert_eq!(plain, expected);
        assert_eq!(host.structured(&value).value, expected);
        assert_eq!(
            host.host
                .format_default(&host.catalog, &host.index, &value)
                .as_deref(),
            Some(expected.as_str())
        );
        assert_string_resolved(value, text);
    }
}

#[test]
fn builtin_host_resolves_string_pool_refs_before_formatting() {
    let mut host = builtin_host_with_funcs(&["string", "number"], &["hello", "42.5"]);
    let hello_id = host.catalog.string_id("hello").expect("hello in pool");
    let number_id = host.catalog.string_id("42.5").expect("number in pool");

    let string_out = host
        .call(0, &[Value::StrRef(hello_id)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_string_resolved(string_out, "hello");

    let number_out = host
        .call(1, &[Value::StrRef(number_id)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, number_out, "42.5");
}

#[test]
fn builtin_host_resolves_literal_refs_before_formatting() {
    let mut host = builtin_host_with_catalog_parts(&["string", "number"], &[], "hello42.5");

    let string_out = host
        .call(
            0,
            &[Value::LitRef { off: 0, len: 5 }],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    assert_string_resolved(string_out, "hello");

    let number_out = host
        .call(
            1,
            &[Value::LitRef { off: 5, len: 4 }],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    assert_number_rendered(&mut host, number_out, "42.5");
}

#[test]
fn number_select_plural_returns_cardinal_category() {
    let mut host = builtin_host(&["number select=plural"]);
    let one = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("formatted");
    let other = host
        .call(0, &[Value::Int(2)], FunctionOptions::new(&[]))
        .expect("formatted");
    let one_category = host.project_select(0, &one).expect("selected");
    let other_category = host.project_select(0, &other).expect("selected");
    assert_selector_result(&host.catalog, one_category, "one");
    assert_selector_result(&host.catalog, other_category, "other");
    assert_number_rendered(&mut host, one, "1");
    assert_number_rendered(&mut host, other, "2");
}

#[test]
fn number_select_ordinal_returns_ordinal_category() {
    let mut host = builtin_host(&["number select=ordinal"]);
    let one = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("formatted");
    let two = host
        .call(0, &[Value::Int(2)], FunctionOptions::new(&[]))
        .expect("formatted");
    let few = host
        .call(0, &[Value::Int(3)], FunctionOptions::new(&[]))
        .expect("formatted");
    let other = host
        .call(0, &[Value::Int(11)], FunctionOptions::new(&[]))
        .expect("formatted");
    let two_category = host.project_select(0, &two).expect("selected");
    assert_selector_result(&host.catalog, two_category, "two");
    assert_number_rendered(&mut host, one, "1");
    assert_number_rendered(&mut host, two, "2");
    assert_number_rendered(&mut host, few, "3");
    assert_number_rendered(&mut host, other, "11");
}

#[test]
fn plural_rules_load_only_for_the_requested_selection() {
    let mut host = builtin_host(&["number", "integer select=exact", "integer select=ordinal"]);
    let args = &[Value::Int(2)];
    let opts = FunctionOptions::new(&[]);
    let stored = host.call(0, args, opts).unwrap();
    let exact = host.call_select(1, args, opts).unwrap();
    assert!(matches!(exact, Value::Number(_)));
    assert!(host.host.plurals.cardinal.is_none());
    assert!(host.host.plurals.ordinal.is_none());

    let ordinal = host.call_select(2, args, opts).unwrap();
    assert_selector_result(&host.catalog, ordinal, "two");
    assert!(host.host.plurals.ordinal.is_some());
    assert!(host.host.plurals.cardinal.is_none());

    let cardinal = host.project_select(0, &stored).unwrap();
    assert_selector_result(&host.catalog, cardinal, "other");
    assert!(host.host.plurals.cardinal.is_some());
    let direct = host.call_select(0, args, opts).unwrap();
    assert_selector_result(&host.catalog, direct, "other");
}

#[test]
fn only_numeric_selectors_cache_plural_category_ids() {
    let strings = builtin_host_with_funcs(&["string"], &["one"]);
    assert!(strings.index.category_pool_ids.iter().all(Option::is_none));

    let mut host = builtin_host_with_funcs(&["number select=plural"], &["one"]);
    let out = host
        .call_select(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert!(matches!(out, Value::StrRef(id) if Some(id) == host.catalog.string_id("one")));
}

#[test]
fn integer_call_select_resolves_string_operand_before_projection() {
    let mut host = builtin_host(&["integer"]);
    let out = host
        .call_select(0, &[Value::from("1.5")], FunctionOptions::new(&[]))
        .expect("selected");
    assert_selector_result(&host.catalog, out, "one");
}

#[test]
fn offset_call_select_applies_adjustment_before_projection() {
    let mut host = builtin_host(&["offset add=1"]);
    let out = host
        .call_select(0, &[Value::from("0")], FunctionOptions::new(&[]))
        .expect("selected");
    assert_selector_result(&host.catalog, out, "one");

    let decimal = Decimal::from_str("0.0").expect("decimal");
    let out = host
        .call_select(0, &[Value::from(decimal)], FunctionOptions::new(&[]))
        .expect("selected");
    assert_selector_result(&host.catalog, out, "one");
}

#[test]
fn number_call_select_runtime_override_still_uses_dynamic_select() {
    let mut host = builtin_host_with_funcs(&["number select=plural"], &["select", "ordinal"]);
    let select_id = host.catalog.string_id("select").expect("select in pool");
    let mut errors = Vec::new();
    let out = Host::call_select(
        &mut host.host,
        &host.catalog,
        &host.index,
        0,
        &[Value::Int(2)],
        FunctionOptions::new(&[(select_id, Value::from("ordinal"))]),
        &mut |error| errors.push(error),
    )
    .expect("formatted");
    assert_eq!(out, Value::Null);
    assert_eq!(errors, vec![MessageFunctionError::BadOption]);
}

#[test]
fn number_call_select_rejects_invalid_runtime_select_override() {
    let mut host = builtin_host_with_funcs(&["number select=plural"], &["select", "bogus"]);
    let select_id = host.catalog.string_id("select").expect("select in pool");
    let mut errors = Vec::new();
    let out = Host::call_select(
        &mut host.host,
        &host.catalog,
        &host.index,
        0,
        &[Value::Int(1)],
        FunctionOptions::new(&[(select_id, Value::from("bogus"))]),
        &mut |error| errors.push(error),
    )
    .expect("selector fallback");
    assert_eq!(out, Value::Null);
    assert_eq!(errors, vec![MessageFunctionError::BadOption]);
}

#[test]
fn number_call_select_with_fraction_digit_options_uses_dynamic_path() {
    let mut host = builtin_host(&["number select=plural minimumFractionDigits=1"]);
    let out = host
        .call_select(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_selector_result(&host.catalog, out, "other");
}

#[test]
fn number_select_exact_returns_formatted_number() {
    let mut host = builtin_host(&["number select=exact"]);
    let out = host
        .call(0, &[Value::Int(42)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "42");
}

#[test]
fn integer_select_plural_returns_cardinal_category() {
    let mut host = builtin_host(&["integer select=plural"]);
    let one = host
        .call(0, &[Value::Int(1)], FunctionOptions::new(&[]))
        .expect("formatted");
    let other = host
        .call(0, &[Value::Int(2)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, one, "1");
    assert_number_rendered(&mut host, other, "2");
}

#[test]
fn number_without_select_returns_formatted_number() {
    let mut host = builtin_host(&["number"]);
    let out = host
        .call(0, &[Value::Int(42)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "42");
}

#[test]
fn explicit_percent_sign_is_applied_once_by_the_locale_pattern() {
    let mut host = builtin_host(&[
        "percent signDisplay=always",
        "number style=percent signDisplay=always",
    ]);
    for id in [0, 1] {
        for (input, expected) in [(0.5, "+50%"), (-0.5, "-50%"), (0.0, "+0%")] {
            let value = host
                .call(id, &[Value::Float(input)], FunctionOptions::new(&[]))
                .unwrap();
            assert_eq!(
                host.host
                    .format_default(&host.catalog, &host.index, &value)
                    .unwrap(),
                expected
            );
            assert_eq!(host.structured(&value).value, expected);
        }
    }
}

#[test]
fn number_style_percent_multiplies_by_100() {
    let mut host = builtin_host(&["number style=percent"]);
    let out = host
        .call(0, &[Value::Float(0.5)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "50%");
}

#[test]
fn number_style_percent_preserves_large_integer_precision() {
    let mut host = builtin_host(&["number style=percent"]);
    let out = host
        .call(0, &[Value::Int(i64::MAX)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "922,337,203,685,477,580,700%");
}

#[test]
fn number_style_percent_with_fraction_digits() {
    let mut host = builtin_host(&["number style=percent minimumFractionDigits=1"]);
    let out = host
        .call(0, &[Value::Float(0.123)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "12.3%");
}

#[test]
fn number_style_percent_composes_number_options() {
    let mut host = builtin_host(&[
        "number style=percent maximumFractionDigits=1 useGrouping=never",
        "number style=percent minimumIntegerDigits=4",
        "number style=percent minimumSignificantDigits=4",
        "number style=percent numberingSystem=arab",
    ]);

    let cases = [
        (0, Value::Float(12.3456), "1234.6%"),
        (1, Value::Float(0.5), "0,050%"),
        (2, Value::Float(0.5), "50.00%"),
        (3, Value::Float(0.5), "٥٠%"),
    ];
    for (fn_id, input, expected) in cases {
        let out = host
            .call(fn_id, &[input], FunctionOptions::new(&[]))
            .expect("formatted");
        assert_number_rendered(&mut host, out, expected);
    }
}

#[test]
fn number_style_percent_is_inherited_and_can_be_reset() {
    let mut host = builtin_host(&["number style=percent", "number", "number style=decimal"]);
    let percent = host
        .call(0, &[Value::Float(0.5)], FunctionOptions::new(&[]))
        .expect("percent");
    let inherited = host
        .call(
            1,
            core::slice::from_ref(&percent),
            FunctionOptions::new(&[]),
        )
        .expect("inherited");
    assert_number_rendered(&mut host, inherited, "50%");
    let decimal = host
        .call(2, &[percent], FunctionOptions::new(&[]))
        .expect("reset");
    assert_number_rendered(&mut host, decimal, "0.5");
}

#[test]
fn integer_style_percent_formats_the_resolved_integer() {
    let mut host = builtin_host(&["integer style=percent"]);
    let out = host
        .call(0, &[Value::Float(0.42)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert_number_rendered(&mut host, out, "0%");
}

#[test]
fn builtin_host_caches_icu_formatters_after_first_use() {
    let mut currency_host = builtin_host(&["currency currency=USD"]);
    assert!(currency_host.host.icu_formatters.currency.is_none());
    let _ = currency_host
        .call(0, &[Value::Int(42)], FunctionOptions::new(&[]))
        .expect("formatted");
    assert!(currency_host.host.icu_formatters.currency.is_some());

    let mut date_host = builtin_host(&["date style=short"]);
    assert!(date_host.host.icu_formatters.date.short.is_none());
    let _ = date_host
        .call(0, &[Value::from("2024-05-01")], FunctionOptions::new(&[]))
        .expect("formatted");
    assert!(date_host.host.icu_formatters.date.short.is_some());

    let mut time_host = builtin_host(&["time style=short"]);
    assert!(time_host.host.icu_formatters.time.minute.is_none());
    let _ = time_host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:00")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    assert!(time_host.host.icu_formatters.time.minute.is_some());

    let mut datetime_host = builtin_host(&["datetime"]);
    assert!(
        datetime_host
            .host
            .icu_formatters
            .datetime
            .medium
            .minute
            .is_none()
    );
    let _ = datetime_host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:00")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    assert!(
        datetime_host
            .host
            .icu_formatters
            .datetime
            .medium
            .minute
            .is_some()
    );
}

#[test]
fn offset_rejects_large_integer_that_exceeds_checked_range() {
    let mut host = builtin_host(&["offset add=1"]);
    let err = host
        .call(0, &[Value::Int(i64::MAX)], FunctionOptions::new(&[]))
        .expect("i128 range");
    assert_number_rendered(&mut host, err, "9,223,372,036,854,775,808");

    let mut huge = builtin_host(&["offset add=1"]);
    let err = huge
        .call(
            0,
            &[Value::from("99999999999999999999999999999999999999999")],
            FunctionOptions::new(&[]),
        )
        .expect_err("must exceed checked range");
    assert_function_error(
        err,
        MessageFunctionError::UnsupportedOperation(UnsupportedOperation::NumericMagnitude),
    );
}

#[test]
fn offset_rejects_missing_or_non_integer_adjustments() {
    let mut missing = builtin_host(&["offset"]);
    let err = missing
        .call(0, &[Value::Int(4)], FunctionOptions::new(&[]))
        .expect_err("missing adjustment must fail");
    assert_function_error(err, MessageFunctionError::BadOption);

    let mut fractional = builtin_host(&["offset add=1.5"]);
    let err = fractional
        .call(0, &[Value::Int(4)], FunctionOptions::new(&[]))
        .expect_err("fractional adjustment must fail");
    assert_function_error(err, MessageFunctionError::BadOption);

    let mut invalid = builtin_host(&["offset add=bogus"]);
    let err = invalid
        .call(0, &[Value::Int(4)], FunctionOptions::new(&[]))
        .expect_err("invalid adjustment must fail");
    assert_function_error(err, MessageFunctionError::BadOption);
}

#[test]
fn datetime_time_style_changes_output_and_cache_slot() {
    let mut short_host = builtin_host(&["datetime dateStyle=short timeStyle=short"]);
    let short = short_host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:45")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");

    let mut long_host = builtin_host(&["datetime dateStyle=short timeStyle=long"]);
    let long = long_host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:45")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");

    assert_ne!(short, long);
    assert!(
        short_host
            .host
            .icu_formatters
            .datetime
            .short
            .minute
            .is_some()
    );
    assert!(
        long_host
            .host
            .icu_formatters
            .datetime
            .short
            .second
            .is_some()
    );
}

#[test]
fn structured_builtin_values_expose_reconstructable_semantic_fields() {
    let mut host = builtin_host(&[
        "number minimumFractionDigits=2",
        "percent",
        "currency currency=USD",
        "datetime year=numeric month=long day=numeric",
        "datetime hour=2-digit minute=2-digit second=2-digit fractionalSecondDigits=2 hourCycle=h23",
    ]);
    let values = [
        host.call(0, &[Value::from("12345.67")], FunctionOptions::new(&[]))
            .expect("number"),
        host.call(1, &[Value::from("0.42")], FunctionOptions::new(&[]))
            .expect("percent"),
        host.call(2, &[Value::from("12345.67")], FunctionOptions::new(&[]))
            .expect("currency"),
        host.call(
            3,
            &[Value::from("2024-05-01T14:30:45")],
            FunctionOptions::new(&[]),
        )
        .expect("datetime"),
        host.call(
            4,
            &[Value::from("2024-05-01T14:30:45.123")],
            FunctionOptions::new(&[]),
        )
        .expect("datetime fraction"),
    ];

    let expected = [
        (
            FormattedValueKind::Number,
            &["integer", "group", "decimal", "fraction"][..],
        ),
        (FormattedValueKind::Number, &["integer", "percentSign"][..]),
        (
            FormattedValueKind::Number,
            &["currency", "integer", "group", "decimal", "fraction"][..],
        ),
        (FormattedValueKind::DateTime, &["month", "day", "year"][..]),
        (
            FormattedValueKind::DateTime,
            &["hour", "minute", "second", "fractionalSecond"][..],
        ),
    ];

    for (value, (kind, required_fields)) in values.iter().zip(expected) {
        let sink = host.structured(value);
        assert_eq!(sink.kind, Some(kind));
        let reconstructed: String = sink
            .fields
            .iter()
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(reconstructed, sink.value);
        for required in required_fields {
            assert!(
                sink.fields.iter().any(|(actual, _)| actual == required),
                "missing {required:?} in {:?}",
                sink.fields,
            );
        }
    }
}

#[test]
fn long_percent_preserves_fields_beyond_inline_capacity() {
    let text = format!("1{}.50%", ",000".repeat(20));
    emit_number_parts(
        &text,
        NumberLayout::Localized { integer_digits: 61 },
        |fields| {
            assert_eq!(fields.len(), 44);
            assert_eq!(fields.last().unwrap().kind, FormatFieldKind::PERCENT_SIGN);
            let mut rest = text.as_str();
            for field in fields {
                let Cow::Borrowed(part) = field.value else {
                    panic!("overflow fields should still borrow");
                };
                rest = rest.strip_prefix(part).unwrap();
            }
            assert!(rest.is_empty());
        },
    );
}

#[test]
fn percent_fields_borrow_the_displayed_precision() {
    let mut host = builtin_host(&["percent minimumFractionDigits=2"]);
    let resolved = host
        .call(0, &[Value::Float(0.5)], FunctionOptions::new(&[]))
        .unwrap();
    let Value::Formatted(value) = resolved else {
        panic!("expected a resolved percent");
    };
    emit_resolved_parts(&value, |fields| {
        assert!(
            fields
                .iter()
                .all(|field| matches!(field.value, Cow::Borrowed(_)))
        );
        let parts: Vec<_> = fields
            .iter()
            .map(|field| (field.kind, field.value.as_ref()))
            .collect();
        assert_eq!(
            parts,
            [
                (FormatFieldKind::INTEGER, "50"),
                (FormatFieldKind::DECIMAL, "."),
                (FormatFieldKind::FRACTION, "00"),
                (FormatFieldKind::PERCENT_SIGN, "%"),
            ]
        );
    });
}

#[test]
fn percent_distinguishes_grouping_from_suffix_spacing() {
    let mut host = builtin_host(&[
        "percent minimumFractionDigits=2",
        "number style=percent minimumFractionDigits=2",
    ]);
    host.host = BuiltinHost::new(&"ru-RU".parse().unwrap()).unwrap();
    for id in [0, 1] {
        let value = host
            .call(id, &[Value::Float(12.34)], FunctionOptions::new(&[]))
            .unwrap();
        let sink = host.structured(&value);
        let fields: Vec<_> = sink
            .fields
            .iter()
            .map(|(kind, text)| (kind.as_str(), text.as_str()))
            .collect();
        assert_eq!(
            fields,
            [
                ("integer", "1"),
                ("group", "\u{a0}"),
                ("integer", "234"),
                ("decimal", ","),
                ("fraction", "00"),
                ("literal", "\u{a0}"),
                ("percentSign", "%"),
            ]
        );
    }
}

#[test]
fn percent_counts_han_decimal_digits_across_grouping() {
    let mut host = builtin_host(&["percent numberingSystem=hanidec minimumFractionDigits=1"]);
    let value = host
        .call(0, &[Value::Float(12.345)], FunctionOptions::new(&[]))
        .unwrap();
    let sink = host.structured(&value);
    assert_eq!(sink.value, "一,二三四.五%");
    assert_eq!(sink.fields[0].0, "integer");
    assert_eq!(sink.fields[1].0, "group");
    assert_eq!(sink.fields[3].0, "decimal");
    assert_eq!(sink.fields[4].0, "fraction");
}

#[test]
fn datetime_field_options_control_the_dynamic_formatter() {
    let input = Value::from("2024-05-01T14:30:45.123");
    let cases = [
        ("datetime year=numeric", "2024"),
        ("datetime month=long day=numeric", "May 1"),
        ("datetime weekday=long", "Wednesday"),
        (
            "datetime hour=2-digit minute=2-digit hourCycle=h23",
            "14:30",
        ),
    ];
    for (function, expected) in cases {
        let mut host = builtin_host(&[function]);
        let value = host
            .call(0, core::slice::from_ref(&input), FunctionOptions::new(&[]))
            .expect("formatted");
        let Value::Formatted(value) = value else {
            panic!("datetime must produce a resolved formatted value");
        };
        assert_eq!(value.text(), expected, "function={function}");
        assert!(host.host.icu_formatters.datetime.fields.is_some());
    }
}

#[test]
fn datetime_fractional_second_digits_are_rendered() {
    let mut host = builtin_host(&[
        "datetime hour=numeric minute=2-digit second=2-digit fractionalSecondDigits=2 hourCycle=h23",
    ]);
    let value = host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:45.123")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    let Value::Formatted(value) = value else {
        panic!("datetime must produce a resolved formatted value");
    };
    assert_eq!(value.text(), "14:30:45.12");
    emit_resolved_parts(&value, |fields| {
        let mut rest = value.text();
        for field in fields {
            let Cow::Borrowed(text) = field.value else {
                panic!("date fields should borrow")
            };
            assert_eq!(text.as_ptr(), rest.as_ptr());
            rest = rest.strip_prefix(text).unwrap();
        }
        assert!(rest.is_empty());
        assert_eq!(fields[4].kind, FormatFieldKind::SECOND);
        assert_eq!(fields[5].kind, FormatFieldKind::LITERAL);
        assert_eq!(fields[5].value, ".");
        assert_eq!(fields[6].kind, FormatFieldKind::FRACTIONAL_SECOND);
        assert_eq!(fields[6].value, "12");
    });
}

#[test]
fn datetime_rejects_invalid_or_unsupported_field_requests() {
    let input = [Value::from("2024-05-01T14:30:45")];
    let mut invalid = builtin_host(&["datetime month=huge"]);
    let error = invalid
        .call(0, &input, FunctionOptions::new(&[]))
        .expect_err("invalid field value");
    assert_function_error(error, MessageFunctionError::BadOption);

    for function in [
        "datetime dateStyle=short year=numeric",
        "datetime year=numeric day=numeric",
        "datetime hour=numeric hourCycle=h24",
    ] {
        let mut host = builtin_host(&[function]);
        let error = host
            .call(0, &input, FunctionOptions::new(&[]))
            .expect_err("unsupported field request");
        assert!(matches!(
            error,
            HostCallError::Function(
                MessageFunctionError::BadOption
                    | MessageFunctionError::UnsupportedOperation(
                        UnsupportedOperation::DateTimeFormattingForLocale
                    )
            )
        ));
    }
}

#[test]
fn datetime_time_zone_name_uses_the_operand_offset() {
    let mut host = builtin_host(&[
        "datetime hour=2-digit minute=2-digit hourCycle=h23 timeZoneName=longOffset",
    ]);
    let value = host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:45+07:00")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    let Value::Formatted(formatted) = &value else {
        panic!("datetime must produce a resolved formatted value");
    };
    assert!(formatted.text().contains("14:30"));
    assert!(
        formatted.text().contains("GMT+07:00"),
        "{}",
        formatted.text()
    );

    let sink = host.structured(&value);
    let reconstructed: String = sink.fields.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(reconstructed, formatted.text());
    assert!(
        sink.fields
            .iter()
            .any(|(kind, text)| kind == "timeZoneName" && text == "GMT+07:00")
    );
}

#[test]
fn datetime_functions_reject_malformed_operands() {
    for function in [
        "date",
        "time",
        "datetime",
        "datetime hour=2-digit minute=2-digit timeZoneName=longOffset",
    ] {
        let mut host = builtin_host(&[function]);
        for input in [
            "2024-05-01T14:bad",
            "2024-05-01T256:30",
            "2024-05-01T1:30",
            "2024-05-01T14:3",
            "2024-05-01T14:30:5",
            "2024-05-01T",
            "2024-05-01T14",
            "2024-05-01T14:30:45:59",
            "2024-05-01T14:30:45.",
            "2024-05-01-02",
            "2024-05-01Z",
            "2024-02-30",
            "2024-05-01T24:30",
            "2024-05-01T14:60",
            "2024-05-01T14:30:61",
            "2024-05-01T14:30Zjunk",
            "2024-05-01T14:30ZZ",
            "2024-05-01T14:30+garbage",
            "2024-05-01T14:30+04:60",
            "2024-05-01T14:30+18:01",
            "2024-05-01T14:30+04:30Z",
            "2024-05-01T14:30+2147483647:00",
        ] {
            let args = [Value::from(input)];
            let result = host.call(0, &args, FunctionOptions::new(&[]));
            assert!(
                matches!(
                    result,
                    Err(HostCallError::Function(MessageFunctionError::BadOperand))
                ),
                "{function} {input} resolved: {result:?}"
            );
            let mut output = String::new();
            let result = Host::call_to(
                &mut host.host,
                &host.catalog,
                &host.index,
                0,
                &args,
                FunctionOptions::new(&[]),
                &mut |_| {},
                &mut output,
            );
            assert!(
                matches!(
                    result,
                    Err(HostCallError::Function(MessageFunctionError::BadOperand))
                ),
                "{function} {input} direct: {result:?}"
            );
            assert!(output.is_empty(), "{function} {input}: {output:?}");
        }
    }
}

#[test]
fn time_formatting_keeps_hour_and_minute_for_datetime_without_seconds() {
    let mut host = builtin_host(&["time timeStyle=short"]);
    let without_seconds = host
        .call(
            0,
            &[Value::from("2024-05-01T14:30")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    let with_seconds = host
        .call(
            0,
            &[Value::from("2024-05-01T14:30:00")],
            FunctionOptions::new(&[]),
        )
        .expect("formatted");
    let Value::Formatted(without_seconds) = without_seconds else {
        panic!("time must produce a resolved formatted value");
    };
    let Value::Formatted(with_seconds) = with_seconds else {
        panic!("time must produce a resolved formatted value");
    };
    assert_eq!(without_seconds.text(), with_seconds.text());
}
