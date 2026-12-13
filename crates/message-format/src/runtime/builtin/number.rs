// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Numeric operands, plural selection, decimal and percent presentation.

use super::{
    BorrowedFields, BuiltinHost, BuiltinHostCatalogIndex, BuiltinOptionKey, Catalog, DirectOutput,
    EffectiveOptions, FormatError, FormatField, FormatFieldKind, FormatSink, IcuFormatterCache,
    ImplementationFailure, MessageFunctionError, NumberFormatOptions, NumberGrouping,
    NumberSelection, NumberValue, OwnedValue, PresentationOutput, ResolvedFormatted,
    ResolvedNumber, ResolvedPresentation, UnsupportedOperation, Value, ValueDirection, bad_operand,
    bad_option, emit_decimal, implementation_failure, numeric_source, unsupported_operation,
    value_text,
};
use crate::common::text::{SignDisplay, format_signed_string, parse_number_literal};
use crate::runtime::value::{NumberLayout, NumberNotation, NumberSignDisplay, NumberStyle};
use alloc::{
    borrow::Cow,
    boxed::Box,
    format,
    string::{String, ToString},
    vec::Vec,
};
use core::{num::NonZeroU8, str::FromStr};
use fixed_decimal::{Decimal, Sign, SignedRoundingMode, UnsignedRoundingMode};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::preferences::NumberingSystem;
use icu_decimal::{DecimalFormatter, DecimalFormatterPreferences};
use icu_experimental::dimension::percent::formatter::{
    PercentFormatter, PercentFormatterPreferences,
};
use icu_experimental::dimension::percent::options::{
    Display as PercentDisplay, PercentFormatterOptions,
};
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralRules};

pub(super) const MAX_EXACT_I64_IN_F64: i64 = 9_007_199_254_740_992;

#[derive(Debug)]
pub(super) struct CachedDecimalFormatter {
    grouping: NumberGrouping,
    numbering_system: Option<NumberingSystem>,
    formatter: DecimalFormatter,
}

#[derive(Debug)]
pub(super) struct CachedPercentFormatter {
    grouping: NumberGrouping,
    numbering_system: Option<NumberingSystem>,
    display: PercentDisplay,
    formatter: PercentFormatter<DecimalFormatter>,
}

impl BuiltinHost {
    #[inline]
    pub(super) fn write_integer(
        &mut self,
        value: i64,
        sink: &mut dyn FormatSink,
        direction: ValueDirection,
    ) -> Result<(), FormatError> {
        let formatter = cached_decimal_formatter(
            &self.locale,
            &mut self.icu_formatters,
            NumberGrouping::Auto,
            None,
        )?;
        DirectOutput(sink, direction).write(&formatter.format(&Decimal::from(value)));
        Ok(())
    }

    #[inline]
    pub(super) fn write_integer_percent(
        &mut self,
        amount: i64,
        sink: &mut dyn FormatSink,
        direction: ValueDirection,
    ) -> Result<(), FormatError> {
        let mut decimal = Decimal::from(amount);
        if amount != 0 {
            decimal.multiply_pow10(2);
        }
        let formatter = cached_percent_formatter(
            &self.locale,
            &mut self.icu_formatters,
            NumberGrouping::Auto,
            None,
            PercentDisplay::Standard,
        )?;
        DirectOutput(sink, direction).write(&formatter.format(&decimal));
        Ok(())
    }

    pub(super) fn format_percent(
        &mut self,
        value: &Value<'_>,
        options: &EffectiveOptions<'_>,
    ) -> Result<OwnedValue, FormatError> {
        let (source, selection) = resolve_percent(value, options.catalog, options)?;
        let (text, layout) = render_number_text(
            &self.locale,
            &mut self.icu_formatters,
            NumberInput::ScaledPercent(&selection),
        )?;
        Ok(Value::Formatted(Box::new(ResolvedFormatted::from_parts(
            Value::Number(source),
            text,
            ResolvedPresentation::Percent { selection, layout },
        ))))
    }
}

pub(super) fn resolve_number(
    value: &Value<'_>,
    catalog: &Catalog,
    integer_only: bool,
    options: &EffectiveOptions<'_>,
    dynamic_select: bool,
    on_error: &mut dyn FnMut(MessageFunctionError),
) -> Result<ResolvedNumber, FormatError> {
    let value = numeric_source(value);
    let (mut number, inherited_format, inherited_selection, inherited_select) = match value {
        Value::Number(number) => (
            number.value.clone(),
            number.format,
            number.selection,
            number.has_explicit_select,
        ),
        _ => (
            parse_number_value(value, catalog)?,
            NumberFormatOptions::DEFAULT,
            NumberSelection::None,
            false,
        ),
    };
    if integer_only {
        // Integer annotations intentionally discard precision inherited from a
        // preceding number annotation. The integer function itself emits no
        // fraction digits either.
        let integer_text = match &number {
            NumberValue::Integer(value) => value.to_string(),
            NumberValue::Decimal(value) => {
                truncate_decimal_text(&value.to_string()).ok_or_else(bad_operand)?
            }
            NumberValue::NonFinite(value) => value.to_string(),
        };
        number = if matches!(&number, NumberValue::NonFinite(_)) {
            NumberValue::NonFinite(integer_text.parse().map_err(|_| bad_operand())?)
        } else if let Ok(value) = integer_text.parse::<i64>() {
            NumberValue::Integer(value)
        } else {
            NumberValue::Decimal(Box::new(
                Decimal::from_str(&integer_text).map_err(|_| bad_operand())?,
            ))
        };
    }
    let format = resolve_number_format_options(inherited_format, options, integer_only)?;
    let has_explicit_select = inherited_select || options.get(BuiltinOptionKey::Select).is_some();
    let selection = if dynamic_select {
        NumberSelection::Invalid
    } else if inherited_select {
        on_error(MessageFunctionError::BadOption);
        NumberSelection::Invalid
    } else if let Some(select) = options.get(BuiltinOptionKey::Select) {
        match select.as_ref() {
            "plural" => NumberSelection::Plural,
            "ordinal" => NumberSelection::Ordinal,
            "exact" => NumberSelection::Exact,
            _ => return Err(bad_option()),
        }
    } else {
        // A number selector uses cardinal plural rules when no explicit
        // selection mode is present. Retain the mode so `call_select` can
        // project a stored value to its category without reapplying the call.
        match inherited_selection {
            NumberSelection::None => NumberSelection::Plural,
            selection => selection,
        }
    };
    Ok(ResolvedNumber::new(
        number,
        format,
        selection,
        has_explicit_select,
    ))
}

pub(super) fn resolve_percent(
    value: &Value<'_>,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
) -> Result<(ResolvedNumber, ResolvedNumber), FormatError> {
    let value = numeric_source(value);
    let (number, inherited_format) = match value {
        Value::Number(number) => (number.value.clone(), number.format),
        _ => (
            parse_number_value(value, catalog)?,
            NumberFormatOptions::DEFAULT,
        ),
    };
    let text = match &number {
        NumberValue::Integer(value) => value.to_string(),
        NumberValue::Decimal(value) => value.to_string(),
        NumberValue::NonFinite(value) => value.to_string(),
    };
    let scaled = match &number {
        NumberValue::NonFinite(value) => NumberValue::NonFinite(*value),
        NumberValue::Integer(_) | NumberValue::Decimal(_) => {
            parse_number_text(&multiply_decimal_by_100(&text)?)?
        }
    };

    // Percent selection applies number options after scaling. Unlike
    // `:number`, its fraction digit defaults are both zero.
    let inherited_format = NumberFormatOptions {
        minimum_fraction_digits: inherited_format.minimum_fraction_digits.or(Some(0)),
        maximum_fraction_digits: inherited_format.maximum_fraction_digits,
        minimum_integer_digits: None,
        ..inherited_format
    };
    let mut format = resolve_number_format_options(inherited_format, options, false)?;
    if format.maximum_fraction_digits.is_none() {
        format.maximum_fraction_digits = format.minimum_fraction_digits;
    }
    let source = ResolvedNumber::new(number, format, NumberSelection::Plural, false);
    let selection = ResolvedNumber::new(scaled, format, NumberSelection::Plural, false);
    Ok((source, selection))
}

pub(super) fn parse_number_value(
    value: &Value<'_>,
    catalog: &Catalog,
) -> Result<NumberValue, FormatError> {
    let value = numeric_source(value);
    if let Value::Float(value) = value
        && value.is_sign_negative()
        && *value == 0.0
    {
        return Ok(NumberValue::Decimal(Box::new(
            Decimal::from_str("-0").map_err(|_| bad_operand())?,
        )));
    }
    if let Value::Float(value) = value
        && !value.is_finite()
    {
        return Ok(NumberValue::NonFinite(*value));
    }
    if let Value::Float(value) = value
        && let Some(value) = exact_integral_float(*value)
    {
        return Ok(NumberValue::Integer(value));
    }
    match value {
        Value::Int(value) => return Ok(NumberValue::Integer(*value)),
        Value::Number(value) => return Ok(value.value.clone()),
        Value::String(value) => {
            if let Some(value) = value.integer_hint() {
                return Ok(NumberValue::Integer(value));
            }
        }
        Value::Float(value) => {
            let text = value.to_string();
            return parse_number_text(&text);
        }
        _ => {}
    }
    let text = value_text(catalog, value).ok_or_else(bad_operand)?;
    parse_number_text(text)
}

fn parse_number_text(text: &str) -> Result<NumberValue, FormatError> {
    // Parsing integers before any floating-point conversion is essential: an
    // i64 such as 9007199254740993 must remain exact.
    if text == "-0" {
        return Ok(NumberValue::Decimal(Box::new(
            Decimal::from_str(text).map_err(|_| bad_operand())?,
        )));
    }
    if let Ok(value) = text.parse::<i64>() {
        if parse_number_literal(text).is_none() {
            return Err(bad_operand());
        }
        return Ok(NumberValue::Integer(value));
    }
    if parse_number_literal(text).is_none() {
        return Err(bad_operand());
    }
    let decimal = match Decimal::from_str(text) {
        Ok(decimal) => decimal,
        Err(_) => {
            let value = text.parse::<f64>().map_err(|_| bad_operand())?;
            Decimal::from_str(&value.to_string()).map_err(|_| bad_operand())?
        }
    };
    Ok(NumberValue::Decimal(Box::new(trim_decimal_end(decimal))))
}

/// Convert an integral float to an integer only while every integer in its
/// range is exactly representable by `f64`. Larger integral floats retain the
/// existing decimal parsing path so their shortest decimal representation is
/// not changed by a narrowing conversion.
fn exact_integral_float(value: f64) -> Option<i64> {
    let limit = MAX_EXACT_I64_IN_F64 as f64;
    if (-limit..=limit).contains(&value) {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the range and round-trip checks prove this conversion is exact"
        )]
        let integer = value as i64;
        if integer as f64 != value {
            return None;
        }
        Some(integer)
    } else {
        None
    }
}

fn resolve_number_format_options(
    inherited: NumberFormatOptions,
    options: &EffectiveOptions<'_>,
    integer_only: bool,
) -> Result<NumberFormatOptions, FormatError> {
    let minimum_fraction_digits = parse_digit_option_or_inherited(
        options,
        BuiltinOptionKey::MinimumFractionDigits,
        inherited.minimum_fraction_digits,
        MAX_FRACTION_DIGITS,
    )?;
    let maximum_fraction_digits = parse_digit_option_or_inherited(
        options,
        BuiltinOptionKey::MaximumFractionDigits,
        inherited.maximum_fraction_digits,
        MAX_FRACTION_DIGITS,
    )?;
    // `:integer` ignores fraction formatting, but it must still validate
    // explicitly supplied fraction options to preserve the function's error
    // contract before discarding their resolved values below.
    validate_digit_range(minimum_fraction_digits, maximum_fraction_digits)?;
    let minimum_integer_digits = parse_digit_option_or_inherited(
        options,
        BuiltinOptionKey::MinimumIntegerDigits,
        inherited.minimum_integer_digits,
        MAX_INTEGER_DIGITS,
    )?;
    let minimum_significant_digits = parse_significant_digit_option_or_inherited(
        options,
        BuiltinOptionKey::MinimumSignificantDigits,
        inherited.minimum_significant_digits,
    )?;
    let maximum_significant_digits = parse_significant_digit_option_or_inherited(
        options,
        BuiltinOptionKey::MaximumSignificantDigits,
        inherited.maximum_significant_digits,
    )?;
    validate_digit_range(minimum_significant_digits, maximum_significant_digits)?;
    let sign_display = match options.get(BuiltinOptionKey::SignDisplay).as_deref() {
        None => inherited.sign_display,
        Some("auto") => NumberSignDisplay::Auto,
        Some("always") => NumberSignDisplay::Always,
        Some("exceptZero") => NumberSignDisplay::ExceptZero,
        Some("negative") => NumberSignDisplay::Negative,
        Some("never") => NumberSignDisplay::Never,
        Some(_) => return Err(bad_option()),
    };
    let notation = match options.get(BuiltinOptionKey::Notation).as_deref() {
        None => inherited.notation,
        Some("standard") => NumberNotation::Standard,
        Some("scientific") => NumberNotation::Scientific,
        Some("engineering") => NumberNotation::Engineering,
        Some(_) => return Err(bad_option()),
    };
    let grouping = match options.get(BuiltinOptionKey::UseGrouping).as_deref() {
        None => inherited.grouping,
        Some("auto") => NumberGrouping::Auto,
        Some("always") => NumberGrouping::Always,
        Some("never") => NumberGrouping::Never,
        Some("min2") => NumberGrouping::Min2,
        Some(_) => return Err(bad_option()),
    };
    let numbering_system = options
        .get(BuiltinOptionKey::NumberingSystem)
        .map(|value| {
            icu_locale_core::extensions::unicode::Value::from_str(&value)
                .map_err(|_| bad_option())
                .and_then(|value| NumberingSystem::try_from(value).map_err(|_| bad_option()))
        })
        .transpose()?
        .or(inherited.numbering_system);
    let style = match options.get(BuiltinOptionKey::Style).as_deref() {
        None => inherited.style,
        Some("decimal") => NumberStyle::Decimal,
        Some("percent") => NumberStyle::Percent,
        Some(_) => return Err(bad_option()),
    };
    Ok(NumberFormatOptions {
        minimum_fraction_digits: if integer_only {
            None
        } else {
            minimum_fraction_digits
        },
        maximum_fraction_digits: if integer_only {
            None
        } else {
            maximum_fraction_digits
        },
        minimum_significant_digits: if integer_only {
            None
        } else {
            minimum_significant_digits
        },
        maximum_significant_digits,
        minimum_integer_digits,
        numbering_system,
        style,
        sign_display,
        notation,
        grouping,
    })
}

fn parse_digit_option_or_inherited(
    options: &EffectiveOptions<'_>,
    key: BuiltinOptionKey,
    inherited: Option<u8>,
    max: usize,
) -> Result<Option<u8>, FormatError> {
    if let Some(value) = options.get(key) {
        let value = value.parse::<usize>().map_err(|_| bad_option())?;
        if value > max {
            return Err(bad_option());
        }
        return u8::try_from(value).map(Some).map_err(|_| bad_option());
    }
    Ok(inherited)
}

fn parse_significant_digit_option_or_inherited(
    options: &EffectiveOptions<'_>,
    key: BuiltinOptionKey,
    inherited: Option<NonZeroU8>,
) -> Result<Option<NonZeroU8>, FormatError> {
    let Some(value) = options.get(key) else {
        return Ok(inherited);
    };
    let value = value.parse::<NonZeroU8>().map_err(|_| bad_option())?;
    if value.get() > 21 {
        return Err(bad_option());
    }
    Ok(Some(value))
}

pub(super) fn render_resolved_number(
    locale: &Locale,
    cache: &mut IcuFormatterCache,
    number: &ResolvedNumber,
) -> Result<String, FormatError> {
    render_number_text(locale, cache, NumberInput::Operand(number)).map(|(text, _)| text)
}

fn render_number_text(
    locale: &Locale,
    cache: &mut IcuFormatterCache,
    input: NumberInput<'_>,
) -> Result<(String, NumberLayout), FormatError> {
    match prepare_number(locale, cache, input)? {
        PreparedNumber::Text(text, layout) => Ok((text, layout)),
        PreparedNumber::Decimal(decimal, formatter) => {
            let text = formatter.format(&decimal).to_string();
            Ok((text, localized_layout(&decimal)))
        }
    }
}

pub(super) fn emit_resolved_number(
    locale: &Locale,
    cache: &mut IcuFormatterCache,
    number: &ResolvedNumber,
    emit: impl FnOnce(&str, &[FormatField<'_>]),
) -> Result<(), FormatError> {
    match prepare_number(locale, cache, NumberInput::Operand(number))? {
        PreparedNumber::Text(text, layout) => {
            emit_number_parts(&text, layout, |fields| emit(&text, fields));
            Ok(())
        }
        PreparedNumber::Decimal(decimal, formatter) => {
            emit_decimal(&formatter.format(&decimal), emit)
        }
    }
}

enum PreparedNumber<'a> {
    Text(String, NumberLayout),
    Decimal(Cow<'a, Decimal>, &'a DecimalFormatter),
}

fn localized_layout(decimal: &Decimal) -> NumberLayout {
    NumberLayout::Localized {
        integer_digits: decimal.magnitude_range().end().unsigned_abs() + 1,
    }
}

enum NumberInput<'a> {
    /// A numeric operand, including `:number style=percent`.
    Operand(&'a ResolvedNumber),
    /// The exact scaled amount already computed for `:percent` selection.
    ScaledPercent(&'a ResolvedNumber),
}

fn prepare_number<'a>(
    locale: &Locale,
    cache: &'a mut IcuFormatterCache,
    input: NumberInput<'a>,
) -> Result<PreparedNumber<'a>, FormatError> {
    let (number, style) = match input {
        NumberInput::Operand(number) => (number, number.format.style),
        NumberInput::ScaledPercent(number) => (number, NumberStyle::Percent),
    };
    let format = number.format;
    let sign = match format.sign_display {
        NumberSignDisplay::Auto => SignDisplay::Auto,
        NumberSignDisplay::Always => SignDisplay::Always,
        NumberSignDisplay::ExceptZero => SignDisplay::ExceptZero,
        NumberSignDisplay::Negative => SignDisplay::Negative,
        NumberSignDisplay::Never => SignDisplay::Never,
    };
    let ascii = |text| {
        let mut rendered = format_signed_string(sign, text);
        if style == NumberStyle::Percent {
            rendered.push('%');
        }
        PreparedNumber::Text(rendered, NumberLayout::Ascii)
    };
    if let NumberValue::NonFinite(value) = number.value {
        return Ok(ascii(value.to_string()));
    }

    // Grouping and numbering system affect ICU presentation only.
    let presentation_only = NumberFormatOptions {
        grouping: format.grouping,
        numbering_system: format.numbering_system,
        ..NumberFormatOptions::DEFAULT
    };
    if style == NumberStyle::Decimal && format == presentation_only {
        let decimal = match &number.value {
            NumberValue::Integer(value) => Cow::Owned(Decimal::from(*value)),
            NumberValue::Decimal(value) => Cow::Borrowed(value.as_ref()),
            NumberValue::NonFinite(_) => unreachable!("handled above"),
        };
        let formatter =
            cached_decimal_formatter(locale, cache, format.grouping, format.numbering_system)?;
        return Ok(PreparedNumber::Decimal(decimal, formatter));
    }
    let mut text = number.text();
    if style == NumberStyle::Percent && matches!(input, NumberInput::Operand(_)) {
        text = multiply_decimal_by_100(&text)?;
    }
    let significant =
        format.minimum_significant_digits.is_some() || format.maximum_significant_digits.is_some();
    if significant {
        let mut decimal = Decimal::from_str(&text)
            .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
        apply_significant_digits(&mut decimal, format);
        text = decimal.to_string();
    }
    if matches!(
        format.notation,
        NumberNotation::Scientific | NumberNotation::Engineering
    ) {
        return Ok(ascii(format_scientific_text(
            &text,
            format.minimum_significant_digits.is_some(),
            format.notation == NumberNotation::Engineering,
        )));
    }
    if !significant {
        text = format_int_or_decimal_with_min_fraction_digits(
            text,
            format.minimum_fraction_digits.map_or(0, usize::from),
        );
        text = apply_maximum_fraction_digits(text, format.maximum_fraction_digits.map(usize::from));
    }
    let text = format_signed_string(sign, text);
    let text = apply_minimum_integer_digits(text, format.minimum_integer_digits.map(usize::from));
    let mut decimal = Decimal::from_str(&text)
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
    if style == NumberStyle::Percent {
        let display = if decimal.sign() == Sign::Positive {
            // The localized percent pattern supplies the plus sign.
            decimal.set_sign(Sign::None);
            PercentDisplay::ExplicitSign
        } else {
            PercentDisplay::Standard
        };
        let formatted = cached_percent_formatter(
            locale,
            cache,
            format.grouping,
            format.numbering_system,
            display,
        )?
        .format(&decimal)
        .to_string();
        return Ok(PreparedNumber::Text(formatted, localized_layout(&decimal)));
    }
    let formatter =
        cached_decimal_formatter(locale, cache, format.grouping, format.numbering_system)?;
    Ok(PreparedNumber::Decimal(Cow::Owned(decimal), formatter))
}

pub(super) fn cached_decimal_formatter<'a>(
    locale: &Locale,
    cache: &'a mut IcuFormatterCache,
    grouping: NumberGrouping,
    numbering_system: Option<NumberingSystem>,
) -> Result<&'a DecimalFormatter, FormatError> {
    if !cache.decimal.as_ref().is_some_and(|cached| {
        cached.grouping == grouping && cached.numbering_system == numbering_system
    }) {
        let grouping_strategy = match grouping {
            NumberGrouping::Auto => GroupingStrategy::Auto,
            NumberGrouping::Always => GroupingStrategy::Always,
            NumberGrouping::Never => GroupingStrategy::Never,
            NumberGrouping::Min2 => GroupingStrategy::Min2,
        };
        let mut preferences = DecimalFormatterPreferences::from(locale);
        preferences.numbering_system = numbering_system;
        let formatter = DecimalFormatter::try_new(
            preferences,
            DecimalFormatterOptions::from(grouping_strategy),
        )
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
        cache.decimal = Some(CachedDecimalFormatter {
            grouping,
            numbering_system,
            formatter,
        });
    }
    Ok(&cache
        .decimal
        .as_ref()
        .expect("decimal formatter initialized")
        .formatter)
}

fn cached_percent_formatter<'a>(
    locale: &Locale,
    cache: &'a mut IcuFormatterCache,
    grouping: NumberGrouping,
    numbering_system: Option<NumberingSystem>,
    display: PercentDisplay,
) -> Result<&'a PercentFormatter<DecimalFormatter>, FormatError> {
    if !cache.percent.as_ref().is_some_and(|cached| {
        cached.grouping == grouping
            && cached.numbering_system == numbering_system
            && cached.display == display
    }) {
        let grouping_strategy = match grouping {
            NumberGrouping::Auto => GroupingStrategy::Auto,
            NumberGrouping::Always => GroupingStrategy::Always,
            NumberGrouping::Never => GroupingStrategy::Never,
            NumberGrouping::Min2 => GroupingStrategy::Min2,
        };
        let mut decimal_preferences = DecimalFormatterPreferences::from(locale);
        decimal_preferences.numbering_system = numbering_system;
        let decimal_formatter = DecimalFormatter::try_new(
            decimal_preferences,
            DecimalFormatterOptions::from(grouping_strategy),
        )
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
        let mut percent_preferences = PercentFormatterPreferences::from(locale);
        percent_preferences.numbering_system = numbering_system;
        let formatter = PercentFormatter::try_new_with_decimal_formatter(
            percent_preferences,
            decimal_formatter,
            PercentFormatterOptions::from(display),
        )
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
        cache.percent = Some(CachedPercentFormatter {
            grouping,
            numbering_system,
            display,
            formatter,
        });
    }
    Ok(&cache
        .percent
        .as_ref()
        .expect("percent formatter initialized")
        .formatter)
}

pub(super) fn is_number_digit(ch: char) -> bool {
    // The hanidec numbering system also uses ideographs outside Unicode's
    // decimal digit categories.
    ch.is_numeric()
        || matches!(
            ch,
            '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九'
        )
}

pub(super) fn emit_number_parts(
    value: &str,
    layout: NumberLayout,
    emit: impl FnOnce(&[FormatField<'_>]),
) {
    let mut integer_digits = 0_u16;
    let mut fields = BorrowedFields::new();
    let mut start = 0;
    let mut current = None;
    let mut fraction = false;
    let mut exponent = false;
    for (index, ch) in value.char_indices() {
        let kind = if is_number_digit(ch) {
            if exponent {
                FormatFieldKind::EXPONENT_INTEGER
            } else if fraction {
                FormatFieldKind::FRACTION
            } else {
                integer_digits += 1;
                FormatFieldKind::INTEGER
            }
        } else {
            match ch {
                '+' | '＋' => {
                    if exponent {
                        FormatFieldKind::EXPONENT_PLUS_SIGN
                    } else {
                        FormatFieldKind::PLUS_SIGN
                    }
                }
                '-' | '−' => {
                    if exponent {
                        FormatFieldKind::EXPONENT_MINUS_SIGN
                    } else {
                        FormatFieldKind::MINUS_SIGN
                    }
                }
                'e' | 'E' | 'Ｅ' => {
                    exponent = true;
                    fraction = false;
                    FormatFieldKind::EXPONENT_SEPARATOR
                }
                '.' if layout == NumberLayout::Ascii => {
                    fraction = true;
                    FormatFieldKind::DECIMAL
                }
                '%' | '\u{66a}' => FormatFieldKind::PERCENT_SIGN,
                // Group and decimal separators occur between digits. A space
                // before the percent sign can be the same character as a
                // grouping separator, but it belongs to the pattern.
                _ if current == Some(FormatFieldKind::INTEGER)
                    && value[index + ch.len_utf8()..].starts_with(is_number_digit) =>
                {
                    if matches!(layout, NumberLayout::Localized { integer_digits: total } if integer_digits == total)
                    {
                        fraction = true;
                        FormatFieldKind::DECIMAL
                    } else {
                        FormatFieldKind::GROUP
                    }
                }
                _ if ch.is_alphabetic() && value.contains("NaN") => FormatFieldKind::NAN,
                '∞' => FormatFieldKind::INFINITY,
                _ if ch.is_alphabetic() && value.contains("inf") => FormatFieldKind::INFINITY,
                _ => FormatFieldKind::LITERAL,
            }
        };
        if let Some(previous) = current
            && previous != kind
        {
            fields.push(previous, &value[start..index]);
            start = index;
        }
        current = Some(kind);
    }
    if let Some(kind) = current {
        fields.push(kind, &value[start..]);
    }
    emit(fields.as_slice());
}

fn format_scientific_text(value: &str, preserve_trailing_zeros: bool, engineering: bool) -> String {
    let (sign, unsigned) = if let Some(value) = value.strip_prefix('-') {
        ("-", value)
    } else if let Some(value) = value.strip_prefix('+') {
        ("+", value)
    } else {
        ("", value)
    };
    let (integer, fraction) = unsigned.split_once('.').unwrap_or((unsigned, ""));
    let digits = format!("{integer}{fraction}");
    let leading = digits.len() - digits.trim_start_matches('0').len();
    if leading == digits.len() {
        return format!("{sign}0E0");
    }
    let significant = &digits[leading..];
    let scientific_exponent = integer.len().cast_signed() - leading.cast_signed() - 1;
    let exponent = if engineering {
        scientific_exponent.div_euclid(3) * 3
    } else {
        scientific_exponent
    };
    let integer_digits = usize::try_from(scientific_exponent - exponent + 1)
        .expect("engineering mantissa has one to three integer digits");
    let mut padded = significant.to_string();
    if padded.len() < integer_digits {
        padded.push_str(&"0".repeat(integer_digits - padded.len()));
    }
    let mut mantissa = padded[..integer_digits].to_string();
    let rest = if preserve_trailing_zeros {
        &padded[integer_digits..]
    } else {
        padded[integer_digits..].trim_end_matches('0')
    };
    if !rest.is_empty() {
        mantissa.push('.');
        mantissa.push_str(rest);
    }
    format!("{sign}{mantissa}E{exponent}")
}

fn format_int_or_decimal_with_min_fraction_digits(mut text: String, minimum: usize) -> String {
    let current = text
        .split_once('.')
        .map_or(0, |(_, fraction)| fraction.len());
    if current >= minimum {
        return text;
    }
    if current == 0 {
        text.push('.');
    }
    for _ in current..minimum {
        text.push('0');
    }
    text
}

/// Compute the category for a resolved number using the precision that was
/// validated and retained on the value. This is intentionally separate from
/// `plural_category`: stored values must be selectable without reapplying
/// their function or resolving options a second time.
fn resolved_plural_category(
    number: &ResolvedNumber,
    rules: &PluralRules,
) -> Result<PluralCategory, FormatError> {
    let minimum_significant_digits = number.format.minimum_significant_digits;
    let maximum_significant_digits = number.format.maximum_significant_digits;
    if minimum_significant_digits.is_some() || maximum_significant_digits.is_some() {
        let mut decimal = match &number.value {
            NumberValue::Integer(value) => Decimal::from(*value),
            NumberValue::Decimal(value) => value.as_ref().clone(),
            NumberValue::NonFinite(_) => return Err(bad_operand()),
        };
        apply_significant_digits(&mut decimal, number.format);
        return Ok(rules.category_for(&decimal));
    }
    let minimum_fraction_digits = number.format.minimum_fraction_digits;
    let maximum_fraction_digits = number.format.maximum_fraction_digits;
    validate_digit_range(minimum_fraction_digits, maximum_fraction_digits)?;
    if minimum_fraction_digits.is_none() && maximum_fraction_digits.is_none() {
        return match &number.value {
            NumberValue::Integer(value) => Ok(rules.category_for(*value)),
            NumberValue::Decimal(value) => Ok(rules.category_for(value.as_ref())),
            NumberValue::NonFinite(_) => Err(bad_operand()),
        };
    }
    let mut decimal = match &number.value {
        NumberValue::Integer(value) => Decimal::from(*value),
        NumberValue::Decimal(value) => value.as_ref().clone(),
        NumberValue::NonFinite(_) => return Err(bad_operand()),
    };

    if let Some(minimum) = minimum_fraction_digits {
        let minimum = -i16::from(minimum);
        if *decimal.magnitude_range().start() > minimum {
            decimal.pad_end(minimum);
        }
    }
    if let Some(maximum) = maximum_fraction_digits {
        let maximum = i16::from(maximum);
        let current_fraction_digits = decimal
            .magnitude_range()
            .start()
            .checked_neg()
            .unwrap_or(i16::MAX)
            .max(0);
        if current_fraction_digits > maximum {
            decimal.round_with_mode(
                -maximum,
                SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfExpand),
            );
        }
    }
    Ok(rules.category_for(&decimal))
}

fn apply_significant_digits(decimal: &mut Decimal, format: NumberFormatOptions) {
    if let Some(maximum) = format.maximum_significant_digits {
        let position = decimal
            .nonzero_magnitude_start()
            .saturating_sub(i16::from(maximum.get()) - 1);
        decimal.round_with_mode(
            position,
            SignedRoundingMode::Unsigned(UnsignedRoundingMode::HalfExpand),
        );
    }
    if let Some(minimum) = format.minimum_significant_digits {
        let position = decimal
            .nonzero_magnitude_start()
            .saturating_sub(i16::from(minimum.get()) - 1);
        decimal.pad_end(position);
    }
}

pub(super) fn project_resolved_number(
    host: &BuiltinHost,
    index: &BuiltinHostCatalogIndex,
    number: &ResolvedNumber,
) -> Result<OwnedValue, FormatError> {
    match number.selection {
        NumberSelection::Exact | NumberSelection::None => Ok(Value::Number(number.clone())),
        NumberSelection::Plural | NumberSelection::Ordinal => {
            let rules = if number.selection == NumberSelection::Ordinal {
                &host.ordinal_rules
            } else {
                &host.cardinal_rules
            };
            let category = resolved_plural_category(number, rules)?;
            if let Some(str_id) = index.category_pool_ids[category_index(category)] {
                Ok(Value::StrRef(str_id))
            } else {
                Ok(Value::from(category_name(category).to_string()))
            }
        }
        NumberSelection::Invalid => Ok(Value::Null),
    }
}

pub(super) const CATEGORY_NAMES: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];
const MAX_FRACTION_DIGITS: usize = 20;
const MAX_INTEGER_DIGITS: usize = 21;

pub(super) fn category_index(category: PluralCategory) -> usize {
    match category {
        PluralCategory::Zero => 0,
        PluralCategory::One => 1,
        PluralCategory::Two => 2,
        PluralCategory::Few => 3,
        PluralCategory::Many => 4,
        PluralCategory::Other => 5,
    }
}

pub(super) fn category_name(category: PluralCategory) -> &'static str {
    CATEGORY_NAMES[category_index(category)]
}

fn validate_digit_range<T: Ord>(min: Option<T>, max: Option<T>) -> Result<(), FormatError> {
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Err(bad_option());
    }
    Ok(())
}

fn apply_maximum_fraction_digits(value: String, max: Option<usize>) -> String {
    let Some(max) = max else {
        return value;
    };
    let Some(dot_pos) = value.find('.') else {
        return value;
    };
    let frac_start = dot_pos + 1;
    let frac_len = value[frac_start..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .count();
    if frac_len <= max {
        return value;
    }
    let numeric_end = frac_start + frac_len;
    let suffix = &value[numeric_end..];
    let numeric = &value[..numeric_end];
    let rounded = round_decimal_numeric_text(numeric, max).unwrap_or_else(|| numeric.to_string());
    format!("{rounded}{suffix}")
}

fn round_decimal_numeric_text(value: &str, max_fraction_digits: usize) -> Option<String> {
    let (sign, rest) = if let Some(stripped) = value.strip_prefix('-') {
        ("-", stripped)
    } else if let Some(stripped) = value.strip_prefix('+') {
        ("+", stripped)
    } else {
        ("", value)
    };
    let (integer, fraction) = rest.split_once('.')?;
    if !integer.chars().all(|ch| ch.is_ascii_digit())
        || !fraction.chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    if fraction.len() <= max_fraction_digits {
        return Some(value.to_string());
    }

    let mut integer_digits = integer.as_bytes().to_vec();
    let mut kept_fraction = fraction.as_bytes()[..max_fraction_digits].to_vec();
    let round_up = fraction.as_bytes()[max_fraction_digits] >= b'5';
    if round_up && (max_fraction_digits == 0 || !carry_fraction_digits(&mut kept_fraction)) {
        carry_integer_digits(&mut integer_digits);
    }

    let mut out = String::with_capacity(value.len() + 1);
    out.push_str(sign);
    for digit in integer_digits {
        out.push(char::from(digit));
    }
    if max_fraction_digits > 0 {
        out.push('.');
        for digit in kept_fraction {
            out.push(char::from(digit));
        }
    }
    Some(out)
}

fn carry_fraction_digits(digits: &mut [u8]) -> bool {
    for digit in digits.iter_mut().rev() {
        if *digit == b'9' {
            *digit = b'0';
            continue;
        }
        *digit += 1;
        return true;
    }
    false
}

fn carry_integer_digits(digits: &mut Vec<u8>) {
    for digit in digits.iter_mut().rev() {
        if *digit == b'9' {
            *digit = b'0';
            continue;
        }
        *digit += 1;
        return;
    }
    digits.insert(0, b'1');
}

#[cfg(test)]
fn format_scientific(value: f64) -> String {
    if !value.is_finite() {
        return value.to_string();
    }
    if value == 0.0 {
        return "0E0".to_string();
    }
    // Use scientific formatting to avoid lossy float->int casts when deriving exponent.
    let scientific = format!("{value:e}");
    let (mantissa_raw, exponent_raw) = scientific
        .split_once('e')
        .expect("scientific formatting must contain exponent separator");
    let exp = exponent_raw
        .parse::<i32>()
        .expect("scientific exponent must parse as i32");
    let raw = mantissa_raw.to_string();
    let trimmed = if raw.contains('.') {
        raw.trim_end_matches('0').trim_end_matches('.')
    } else {
        &raw
    };
    format!("{trimmed}E{exp}")
}

fn apply_minimum_integer_digits(value: String, min: Option<usize>) -> String {
    let Some(min) = min else {
        return value;
    };
    let (sign, rest) = if let Some(stripped) = value.strip_prefix('-') {
        ("-", stripped)
    } else if let Some(stripped) = value.strip_prefix('+') {
        ("+", stripped)
    } else {
        ("", value.as_str())
    };
    let (integer, suffix) = rest.split_once('.').map_or((rest, ""), |(i, f)| (i, f));
    let int_len = integer.len();
    if int_len >= min {
        return value;
    }
    let padding = min - int_len;
    let mut out = String::with_capacity(value.len() + padding);
    out.push_str(sign);
    for _ in 0..padding {
        out.push('0');
    }
    out.push_str(integer);
    if !suffix.is_empty() {
        out.push('.');
        out.push_str(suffix);
    }
    out
}

fn multiply_decimal_by_100(value: &str) -> Result<String, FormatError> {
    let (negative, value) = if let Some(value) = value.strip_prefix('-') {
        (true, value)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    let (integer, fraction) = value.split_once('.').unwrap_or((value, ""));
    if integer.is_empty()
        || !integer.chars().all(|ch| ch.is_ascii_digit())
        || !fraction.chars().all(|ch| ch.is_ascii_digit())
    {
        return Err(bad_operand());
    }
    let digits = format!("{integer}{fraction}");
    let decimal_pos = integer.len().checked_add(2).ok_or_else(bad_operand)?;
    let mut out = if decimal_pos >= digits.len() {
        format!("{digits}{}", "0".repeat(decimal_pos - digits.len()))
    } else {
        let split = decimal_pos;
        format!("{}.{}", &digits[..split], &digits[split..])
    };
    while out.contains('.') && out.ends_with('0') {
        out.pop();
    }
    if out.ends_with('.') {
        out.pop();
    }
    let integer_end = out.find('.').unwrap_or(out.len());
    let leading = out[..integer_end]
        .bytes()
        .take_while(|digit| *digit == b'0')
        .count();
    if leading >= integer_end {
        out.replace_range(..integer_end, "0");
    } else if leading > 0 {
        out.replace_range(..leading, "");
    }
    if negative && out != "0" {
        out.insert(0, '-');
    }
    Ok(out)
}

pub(super) fn resolve_offset(
    value: &Value<'_>,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
) -> Result<ResolvedNumber, FormatError> {
    let value = numeric_source(value);
    let (mut number, inherited_format, inherited_selection, has_explicit_select) = match value {
        Value::Number(number) => (
            number.value.clone(),
            number.format,
            number.selection,
            number.has_explicit_select,
        ),
        _ => (
            parse_number_value(value, catalog)?,
            NumberFormatOptions::DEFAULT,
            NumberSelection::Plural,
            false,
        ),
    };
    let selection = match inherited_selection {
        NumberSelection::None => NumberSelection::Plural,
        selection => selection,
    };
    let add = options
        .get(BuiltinOptionKey::Add)
        .map(|raw| parse_integer_adjustment(&raw).ok_or_else(bad_option))
        .transpose()?;
    let subtract = options
        .get(BuiltinOptionKey::Subtract)
        .map(|raw| parse_integer_adjustment(&raw).ok_or_else(bad_option))
        .transpose()?;

    if add.is_none() && subtract.is_none() {
        return Err(bad_option());
    }
    if add.is_some() && subtract.is_some() {
        return Err(bad_option());
    }
    let adjustment = add
        .map(|value| (value, false))
        .or_else(|| subtract.map(|value| (value, true)));
    if let Some((adjustment, subtract)) = adjustment {
        number = checked_offset(number, adjustment, subtract)?;
    }
    let format = resolve_number_format_options(inherited_format, options, false)?;
    Ok(ResolvedNumber::new(
        number,
        format,
        selection,
        has_explicit_select,
    ))
}

#[cfg(test)]
fn number_text(value: &NumberValue) -> String {
    match value {
        NumberValue::Integer(value) => value.to_string(),
        NumberValue::Decimal(value) => value.to_string(),
        NumberValue::NonFinite(value) => value.to_string(),
    }
}

fn parse_integer_adjustment(value: &str) -> Option<i64> {
    parse_number_literal(value)?;
    value.parse::<i64>().ok()
}

fn trim_decimal_end(mut value: Decimal) -> Decimal {
    value.absolute = value.absolute.trimmed_end();
    value
}

fn checked_offset(
    number: NumberValue,
    adjustment: i64,
    subtract: bool,
) -> Result<NumberValue, FormatError> {
    let (signed, scale) = match number {
        NumberValue::Integer(value) => (i128::from(value), 0_u32),
        NumberValue::Decimal(value) => decimal_scaled_integer(&value)?,
        NumberValue::NonFinite(value) => return Ok(NumberValue::NonFinite(value)),
    };
    if scale > 38 {
        return Err(unsupported_operation(
            UnsupportedOperation::NumericMagnitude,
        ));
    }
    let factor = 10_i128
        .checked_pow(scale)
        .ok_or_else(|| unsupported_operation(UnsupportedOperation::NumericMagnitude))?;
    let adjustment = i128::from(adjustment)
        .checked_mul(factor)
        .ok_or_else(|| unsupported_operation(UnsupportedOperation::NumericMagnitude))?;
    let result = if subtract {
        signed
            .checked_sub(adjustment)
            .ok_or_else(|| unsupported_operation(UnsupportedOperation::NumericMagnitude))?
    } else {
        signed
            .checked_add(adjustment)
            .ok_or_else(|| unsupported_operation(UnsupportedOperation::NumericMagnitude))?
    };
    if scale == 0
        && let Ok(integer) = i64::try_from(result)
    {
        return Ok(NumberValue::Integer(integer));
    }
    let mut decimal = Decimal::from(result);
    decimal.multiply_pow10(
        -i16::try_from(scale)
            .map_err(|_| unsupported_operation(UnsupportedOperation::NumericMagnitude))?,
    );
    Ok(NumberValue::Decimal(Box::new(trim_decimal_end(decimal))))
}

fn decimal_scaled_integer(value: &Decimal) -> Result<(i128, u32), FormatError> {
    let range = value.absolute.magnitude_range();
    let lower = (*range.start()).min(0);
    let upper = (*range.end()).max(0);
    let scale = u32::try_from(lower.checked_neg().unwrap_or(i16::MAX))
        .map_err(|_| unsupported_operation(UnsupportedOperation::NumericMagnitude))?;
    let mut magnitude = 0_i128;
    for position in (lower..=upper).rev() {
        magnitude = magnitude
            .checked_mul(10)
            .and_then(|accumulator| {
                accumulator.checked_add(i128::from(value.absolute.digit_at(position)))
            })
            .ok_or_else(|| unsupported_operation(UnsupportedOperation::NumericMagnitude))?;
    }
    let signed = if value.sign() == Sign::Negative {
        magnitude
            .checked_neg()
            .ok_or_else(|| unsupported_operation(UnsupportedOperation::NumericMagnitude))?
    } else {
        magnitude
    };
    Ok((signed, scale))
}

fn truncate_decimal_text(value: &str) -> Option<String> {
    if value.contains('e') || value.contains('E') {
        return None;
    }
    let (sign, rest) = if let Some(stripped) = value.strip_prefix('-') {
        ("-", stripped)
    } else {
        ("", value)
    };
    let integer = rest.split('.').next()?;
    if integer.is_empty() || !integer.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some(format!("{sign}{integer}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn structured_percent_uses_locale_decimal_separator() {
        let locale = Locale::from_str("de-DE").expect("locale");
        let mut format = NumberFormatOptions::DEFAULT;
        format.style = NumberStyle::Percent;
        format.minimum_fraction_digits = Some(3);
        format.maximum_fraction_digits = Some(3);
        let number = ResolvedNumber::new(
            parse_number_text("0.42").expect("number"),
            format,
            NumberSelection::None,
            false,
        );
        emit_resolved_number(
            &locale,
            &mut IcuFormatterCache::default(),
            &number,
            |text, fields| {
                assert_eq!(text, "42,000 %");
                assert!(
                    fields
                        .iter()
                        .any(|field| field.kind == FormatFieldKind::DECIMAL && field.value == ",")
                );
                assert!(
                    !fields
                        .iter()
                        .any(|field| field.kind == FormatFieldKind::GROUP)
                );
            },
        )
        .expect("formatted");
    }

    #[test]
    fn scientific_notation_handles_non_finite_values_without_panicking() {
        assert_eq!(format_scientific(f64::NAN), "NaN");
        assert_eq!(format_scientific(f64::INFINITY), "inf");
        assert_eq!(format_scientific(f64::NEG_INFINITY), "-inf");
    }

    #[test]
    fn maximum_fraction_digits_rounding_does_not_corrupt_large_integer_parts() {
        assert_eq!(
            apply_maximum_fraction_digits("9007199254740993.256".to_string(), Some(2)),
            "9007199254740993.26"
        );
    }

    fn resolved_plural_category_via_text(
        number: &ResolvedNumber,
        rules: &PluralRules,
    ) -> Result<PluralCategory, FormatError> {
        let minimum = number.format.minimum_fraction_digits;
        let maximum = number.format.maximum_fraction_digits;
        validate_digit_range(minimum, maximum)?;
        let text = minimum.map_or_else(
            || number.text(),
            |minimum| {
                format_int_or_decimal_with_min_fraction_digits(number.text(), usize::from(minimum))
            },
        );
        let text = apply_maximum_fraction_digits(text, maximum.map(usize::from));
        let decimal = Decimal::from_str(&text).map_err(|_| bad_operand())?;
        Ok(rules.category_for(&decimal))
    }

    #[test]
    fn resolved_plural_category_decimal_path_matches_text_reference() {
        let cases = [
            ("1.25", None, Some(1)),
            ("-1.25", None, Some(1)),
            ("9.995", None, Some(2)),
            ("-9.995", None, Some(2)),
            ("1.5", None, Some(0)),
            ("-1.5", None, Some(0)),
            ("1.2", Some(2), Some(2)),
            ("-0", Some(2), Some(2)),
            ("1.2300", Some(2), Some(4)),
            ("1.2300", Some(2), Some(3)),
        ];

        for locale_name in ["en", "ru"] {
            let locale = locale_name.parse().expect("locale");
            let host = BuiltinHost::new(&locale).expect("host");
            for (text, minimum, maximum) in cases {
                let number = ResolvedNumber::new(
                    NumberValue::Decimal(Box::new(Decimal::from_str(text).expect("decimal"))),
                    NumberFormatOptions {
                        minimum_fraction_digits: minimum,
                        maximum_fraction_digits: maximum,
                        ..NumberFormatOptions::DEFAULT
                    },
                    NumberSelection::Plural,
                    true,
                );
                assert_eq!(
                    resolved_plural_category(&number, &host.cardinal_rules),
                    resolved_plural_category_via_text(&number, &host.cardinal_rules),
                    "locale={locale_name} value={text} min={minimum:?} max={maximum:?}"
                );
            }

            let integer = ResolvedNumber::new(
                NumberValue::Integer(1),
                NumberFormatOptions {
                    maximum_fraction_digits: Some(2),
                    ..NumberFormatOptions::DEFAULT
                },
                NumberSelection::Plural,
                true,
            );
            assert_eq!(
                resolved_plural_category(&integer, &host.cardinal_rules),
                resolved_plural_category_via_text(&integer, &host.cardinal_rules),
                "locale={locale_name} integer"
            );
        }
    }

    #[test]
    fn offset_uses_checked_decimal_scaling_without_f64_rounding() {
        assert_eq!(
            number_text(
                &checked_offset(NumberValue::Integer(9_007_199_254_740_993), 1, false,)
                    .expect("sum")
            ),
            "9007199254740994"
        );
        assert_eq!(
            number_text(
                &checked_offset(
                    NumberValue::Decimal(Box::new(Decimal::from_str("0.5").expect("decimal"))),
                    1,
                    false,
                )
                .expect("sum")
            ),
            "1.5"
        );
        assert_eq!(
            number_text(&checked_offset(NumberValue::Integer(i64::MAX), 1, false).expect("sum")),
            "9223372036854775808"
        );
    }

    #[test]
    fn percent_resolved_decimal_shifts_without_f64_rounding() {
        assert_eq!(multiply_decimal_by_100("0.5").expect("percent"), "50");
        assert_eq!(multiply_decimal_by_100("0.123").expect("percent"), "12.3");
        assert_eq!(
            multiply_decimal_by_100("-1.234").expect("percent"),
            "-123.4"
        );
        assert_eq!(
            multiply_decimal_by_100("9007199254740993").expect("percent"),
            "900719925474099300"
        );
    }
}
