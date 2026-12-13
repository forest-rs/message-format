// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Recognize built-in option keys and overlay dynamic values on catalog defaults.
//! Function-specific formatting decisions stay with the corresponding renderer.

use super::{
    BuiltinEntry, BuiltinFn, BuiltinHostCatalogIndex, Catalog, FormatError, FunctionOptions,
    MessageFunctionError, Value, ValueDirection, bad_option, plain_text,
};
use alloc::borrow::Cow;

// Declare each spelling beside its slot. Only the call-local overlay uses
// a dense array, sized for the keys compiled into this build.
macro_rules! option_keys {
    ($($(#[$attr:meta])* $key:ident => $name:literal,)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub(super) enum BuiltinOptionKey {
            $($(#[$attr])* $key,)+
        }

        impl BuiltinOptionKey {
            const COUNT: usize = [$($(#[$attr])* Self::$key,)+].len();

            pub(super) fn parse(name: &str) -> Option<Self> {
                match name {
                    $($(#[$attr])* $name => Some(Self::$key),)+
                    _ => None,
                }
            }
        }
    };
}

// The VM handles `u:id` as expression metadata, so it needs no host slot.
option_keys! {
    UDir => "u:dir",
    MinimumFractionDigits => "minimumFractionDigits",
    MaximumFractionDigits => "maximumFractionDigits",
    SignDisplay => "signDisplay",
    Currency => "currency",
    Add => "add",
    Subtract => "subtract",
    #[cfg(any(test, feature = "conformance"))]
    Fails => "fails",
    #[cfg(any(test, feature = "conformance"))]
    DecimalPlaces => "decimalPlaces",
    Select => "select",
    Style => "style",
    Notation => "notation",
    UseGrouping => "useGrouping",
    MinimumIntegerDigits => "minimumIntegerDigits",
    DateStyle => "dateStyle",
    TimeStyle => "timeStyle",
    Year => "year",
    Month => "month",
    Day => "day",
    Hour => "hour",
    Minute => "minute",
    Second => "second",
    Weekday => "weekday",
    Era => "era",
    TimeZoneName => "timeZoneName",
    Length => "length",
    Fields => "fields",
    DateLength => "dateLength",
    Precision => "precision",
    TimePrecision => "timePrecision",
    CurrencyDisplay => "currencyDisplay",
    CurrencySign => "currencySign",
    MinimumSignificantDigits => "minimumSignificantDigits",
    MaximumSignificantDigits => "maximumSignificantDigits",
    NumberingSystem => "numberingSystem",
    FractionalSecondDigits => "fractionalSecondDigits",
    HourCycle => "hourCycle",
}

#[derive(Debug)]
pub(super) struct EffectiveOptions<'a> {
    values: [Option<&'a Value<'a>>; BuiltinOptionKey::COUNT],
    has_invalid_runtime_key: bool,
    pub(super) catalog: &'a Catalog,
}

impl<'a> EffectiveOptions<'a> {
    pub(super) fn new(
        entry: &BuiltinEntry,
        runtime: FunctionOptions<'a>,
        catalog: &'a Catalog,
        index: &'a BuiltinHostCatalogIndex,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Self {
        let base = &index.static_options[entry.options.clone()];
        // Overlay runtime values on the static ones. The last occurrence of
        // a normalized key wins, including keys containing bidi controls.
        let mut values = [None; BuiltinOptionKey::COUNT];
        for option in base {
            values[option.key as usize] = Some(&option.value);
        }
        let mut has_invalid_runtime_key = false;
        for (key_id, value) in runtime.iter() {
            let Some(name) = catalog.pool_string_opt(key_id) else {
                has_invalid_runtime_key = true;
                continue;
            };
            let Some(runtime_key) = BuiltinOptionKey::parse(name) else {
                continue;
            };
            // The VM already reports unresolved options. For resolved
            // variables, ignore just the offending literal-only option.
            if entry.func == BuiltinFn::Date
                && matches!(
                    runtime_key,
                    BuiltinOptionKey::Fields | BuiltinOptionKey::Length
                )
            {
                on_error(MessageFunctionError::BadOption);
                continue;
            }
            values[runtime_key as usize] = Some(value);
        }
        Self {
            values,
            has_invalid_runtime_key,
            catalog,
        }
    }

    pub(super) fn validate_and_resolve_direction(
        &self,
        entry: &BuiltinEntry,
        operand: &Value<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<ValueDirection, FormatError> {
        if self.has_invalid_runtime_key {
            return Err(bad_option());
        }
        validate_builtin_option_values(entry.func, self)?;
        let requested = self
            .get(BuiltinOptionKey::UDir)
            .as_deref()
            .map_or(entry.direction, ValueDirection::parse);
        let direction = requested.unwrap_or_else(|| {
            on_error(MessageFunctionError::BadOption);
            ValueDirection::Unspecified
        });
        Ok(direction.or_inherit(operand))
    }

    #[inline]
    pub(super) fn get(&self, key: BuiltinOptionKey) -> Option<Cow<'a, str>> {
        let value = self.values[key as usize]?;
        Some(match value {
            Value::StrRef(id) => Cow::Borrowed(self.catalog.pool_string_opt(*id)?),
            Value::LitRef { off, len } => Cow::Borrowed(self.catalog.literal_opt(*off, *len)?),
            _ => plain_text(self.catalog, value),
        })
    }
}

pub(super) fn has_datetime_field_options(options: &EffectiveOptions<'_>) -> bool {
    DATETIME_FIELDS
        .iter()
        .any(|&(key, _)| options.get(key).is_some())
}

fn validate_builtin_option_values(
    func: BuiltinFn,
    options: &EffectiveOptions<'_>,
) -> Result<(), FormatError> {
    use BuiltinOptionKey as Key;
    const STYLES: &[&str] = &["short", "medium", "long", "full"];
    const LENGTHS: &[&str] = &["short", "medium", "long"];
    const PRECISIONS: &[&str] = &["hour", "minute", "second"];

    let validate = |key, allowed: &[&str]| {
        if let Some(value) = options.get(key)
            && !allowed.contains(&value.as_ref())
        {
            return Err(bad_option());
        }
        Ok(())
    };
    match func {
        BuiltinFn::Date => {
            validate(Key::Style, STYLES)?;
            validate(Key::DateStyle, STYLES)?;
            validate(Key::Length, LENGTHS)?;
        }
        BuiltinFn::Time => {
            validate(Key::Style, STYLES)?;
            validate(Key::TimeStyle, STYLES)?;
            validate(Key::Precision, PRECISIONS)?;
        }
        BuiltinFn::DateTime => {
            validate(Key::Style, STYLES)?;
            validate(Key::DateStyle, STYLES)?;
            validate(Key::TimeStyle, STYLES)?;
            validate(Key::DateLength, LENGTHS)?;
            validate(Key::TimePrecision, PRECISIONS)?;
            for &(key, allowed) in DATETIME_FIELDS {
                validate(key, allowed)?;
            }
        }
        BuiltinFn::Currency => {
            validate(
                Key::CurrencyDisplay,
                &["narrowSymbol", "symbol", "name", "code", "never"],
            )?;
            validate(Key::CurrencySign, &["accounting", "standard"])?;
        }
        BuiltinFn::Number
        | BuiltinFn::Integer
        | BuiltinFn::String
        | BuiltinFn::Percent
        | BuiltinFn::Offset => {}
        #[cfg(any(test, feature = "conformance"))]
        BuiltinFn::Test(_) => {}
    }
    Ok(())
}

// The same keys select field-based formatting and exclude dateStyle/timeStyle.
const DATETIME_FIELDS: &[(BuiltinOptionKey, &[&str])] = {
    use BuiltinOptionKey as Key;
    const NUMERIC: &[&str] = &["numeric", "2-digit"];
    const TEXT: &[&str] = &["long", "short", "narrow"];
    &[
        (Key::Weekday, TEXT),
        (Key::Era, TEXT),
        (Key::Year, NUMERIC),
        (
            Key::Month,
            &["numeric", "2-digit", "long", "short", "narrow"],
        ),
        (Key::Day, NUMERIC),
        (Key::Hour, NUMERIC),
        (Key::Minute, NUMERIC),
        (Key::Second, NUMERIC),
        (Key::FractionalSecondDigits, &["1", "2", "3"]),
        (Key::HourCycle, &["h11", "h12", "h23", "h24"]),
        (
            Key::TimeZoneName,
            &[
                "long",
                "short",
                "shortOffset",
                "longOffset",
                "shortGeneric",
                "longGeneric",
            ],
        ),
    ]
};
