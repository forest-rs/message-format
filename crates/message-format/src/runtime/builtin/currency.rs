// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Currency operands, ICU formatter reuse and field boundaries after rounding.

use super::{
    BorrowedFields, BuiltinHost, BuiltinOptionKey, EffectiveOptions, FormatError, FormatFieldKind,
    ImplementationFailure, MessageFunctionError, NumberValue, OwnedValue, PresentationOutput,
    ResolvedPresentation, Value, bad_operand, bad_option, formatted, implementation_failure,
    number::{is_number_digit, parse_number_value},
    numeric_source,
};
use crate::runtime::value::{
    CurrencyDisplay, CurrencyLayout, CurrencySign, ResolvedCurrencyOptions,
};
use alloc::{borrow::Cow, string::String};
use core::fmt;
use fixed_decimal::{Decimal, Sign};
use icu_decimal::DecimalFormatter;
use icu_experimental::dimension::currency::CurrencyType;
use icu_experimental::dimension::currency::formatter::{
    CurrencyFormatter, CurrencyFormatterPreferences,
};
use icu_experimental::dimension::currency::options::{CurrencyFormatterOptions, CurrencyUsage};
use icu_experimental::dimension::provider::currency::{
    essentials::CurrencyEssentialsV1,
    extended::CurrencyExtendedDataV1,
    fractions::{CurrencyFractions, CurrencyFractionsV1, FractionInfo},
    no_currency::CurrencyPatternsNoCurrencyV1,
    patterns::CurrencyPatternsDataV1,
    symbols::{CurrencyDecimalSymbolsV1, CurrencySymbolsV1},
};
use icu_locale_core::Locale;
use icu_provider::prelude::*;
use writeable::{Part, PartsWrite, Writeable};

#[derive(Debug)]
pub(super) struct CachedCurrencyFormatter {
    options: ResolvedCurrencyOptions,
    formatter: CurrencyFormatter<DecimalFormatter>,
}

#[inline]
pub(super) fn resolve(
    host: &mut BuiltinHost,
    value: &Value<'_>,
    options: &EffectiveOptions<'_>,
    on_error: &mut dyn FnMut(MessageFunctionError),
) -> Result<OwnedValue, FormatError> {
    let mut output = CurrencyOutput::default();
    let currency = render(host, value, options, &mut output, on_error)?;
    Ok(formatted(
        value,
        output.text,
        ResolvedPresentation::Currency {
            options: currency,
            layout: output.layout,
        },
    ))
}

#[inline]
pub(super) fn render(
    host: &mut BuiltinHost,
    value: &Value<'_>,
    options: &EffectiveOptions<'_>,
    output: &mut impl PresentationOutput,
    on_error: &mut dyn FnMut(MessageFunctionError),
) -> Result<ResolvedCurrencyOptions, FormatError> {
    let (number, resolved) = resolve_currency(value, options, on_error)?;
    let formatter =
        cached_currency_formatter(&host.locale, &mut host.icu_formatters.currency, resolved)?;
    output.write(&formatter.format_fixed_decimal(&number));
    Ok(resolved)
}

fn resolve_currency<'a>(
    value: &'a Value<'a>,
    options: &EffectiveOptions<'_>,
    on_error: &mut dyn FnMut(MessageFunctionError),
) -> Result<(Cow<'a, Decimal>, ResolvedCurrencyOptions), FormatError> {
    let inherited = match value {
        Value::Formatted(value) => match &value.presentation {
            ResolvedPresentation::Currency { options, .. } => Some(options),
            _ => None,
        },
        _ => None,
    };
    let currency = match options.get(BuiltinOptionKey::Currency) {
        Some(code) => {
            let code = code.parse::<CurrencyType>().map_err(|_| bad_option())?;
            if inherited.is_some_and(|options| options.code != code) {
                return Err(bad_option());
            }
            code
        }
        None => inherited
            .map(|options| options.code)
            .ok_or_else(bad_operand)?,
    };
    let display = match options.get(BuiltinOptionKey::CurrencyDisplay).as_deref() {
        Some("narrowSymbol") => CurrencyDisplay::NarrowSymbol,
        Some("code") => CurrencyDisplay::Code,
        Some("name") => CurrencyDisplay::Name,
        Some("never") => CurrencyDisplay::Never,
        Some("symbol") => CurrencyDisplay::Symbol,
        None => inherited.map_or(CurrencyDisplay::Symbol, |options| options.display),
        Some(_) => return Err(bad_option()),
    };
    let sign = match options.get(BuiltinOptionKey::CurrencySign).as_deref() {
        Some("accounting") => CurrencySign::Accounting,
        Some("standard") => CurrencySign::Standard,
        None => inherited.map_or(CurrencySign::Standard, |options| options.sign),
        Some(_) => return Err(bad_option()),
    };
    let mut fraction_digits = inherited.and_then(|options| options.fraction_digits);
    if let Some(digits) = options.get(BuiltinOptionKey::FractionDigits) {
        match digits.as_bytes() {
            b"auto" => fraction_digits = None,
            [d @ b'0'..=b'9'] => fraction_digits = Some(d - b'0'),
            [a @ b'1'..=b'9', b @ b'0'..=b'9'] => {
                fraction_digits = Some((a - b'0') * 10 + (b - b'0'));
            }
            _ => on_error(MessageFunctionError::BadOption),
        }
    }
    let number: Cow<'a, Decimal> = match numeric_source(value) {
        Value::Number(number) => match &number.value {
            NumberValue::Integer(value) => Cow::Owned(Decimal::from(*value)),
            NumberValue::Decimal(value) => Cow::Borrowed(value.as_ref()),
            NumberValue::NonFinite(_) => return Err(bad_operand()),
        },
        value => match parse_number_value(value, options.catalog)? {
            NumberValue::Integer(value) => Cow::Owned(Decimal::from(value)),
            NumberValue::Decimal(value) => Cow::Owned(*value),
            NumberValue::NonFinite(_) => return Err(bad_operand()),
        },
    };
    Ok((
        number,
        ResolvedCurrencyOptions {
            code: currency,
            display,
            sign,
            fraction_digits,
        },
    ))
}

fn cached_currency_formatter<'a>(
    locale: &Locale,
    cache: &'a mut Option<CachedCurrencyFormatter>,
    options: ResolvedCurrencyOptions,
) -> Result<&'a CurrencyFormatter<DecimalFormatter>, FormatError> {
    if !cache
        .as_ref()
        .is_some_and(|cached| cached.options == options)
    {
        let data = CurrencyData(options.fraction_digits);
        let usage = match options.sign {
            CurrencySign::Standard => CurrencyUsage::Standard,
            CurrencySign::Accounting => CurrencyUsage::Accounting,
        };
        let prefs = CurrencyFormatterPreferences::from(locale);
        let opts = CurrencyFormatterOptions::from(usage);
        let code = options.code;
        let formatter = match options.display {
            CurrencyDisplay::Symbol => {
                CurrencyFormatter::try_new_symbol_unstable(&data, prefs, code, opts)
            }
            CurrencyDisplay::NarrowSymbol => {
                CurrencyFormatter::try_new_symbol_narrow_unstable(&data, prefs, code, opts)
            }
            CurrencyDisplay::Code => {
                CurrencyFormatter::try_new_code_unstable(&data, prefs, code, opts)
            }
            CurrencyDisplay::Name => CurrencyFormatter::try_new_name_unstable(&data, prefs, code),
            CurrencyDisplay::Never => {
                CurrencyFormatter::try_new_no_currency_unstable(&data, prefs, code, opts)
            }
        }
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
        *cache = Some(CachedCurrencyFormatter { options, formatter });
    }
    Ok(&cache
        .as_ref()
        .expect("currency formatter initialized")
        .formatter)
}

// ICU4X reads precision from its provider, before rounding and selecting
// plural forms of currency names. Override only that singleton for this
// formatter so all patterns, symbols and locale fallback still come from ICU.
struct CurrencyData(Option<u8>);

impl DataProvider<CurrencyFractionsV1> for CurrencyData {
    fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<CurrencyFractionsV1>, DataError> {
        let Some(digits) = self.0 else {
            return icu_experimental::provider::Baked.load(req);
        };
        Ok(DataResponse {
            metadata: DataResponseMetadata::default(),
            payload: DataPayload::from_owned(CurrencyFractions {
                #[allow(
                    clippy::default_trait_access,
                    reason = "ZeroMap is internal to ICU's data model"
                )]
                fractions: Default::default(),
                default: FractionInfo {
                    digits,
                    ..Default::default()
                },
            }),
        })
    }
}

macro_rules! delegate {
    ($provider:path, $($marker:path),+ $(,)?) => {$(
        impl DataProvider<$marker> for CurrencyData {
            fn load(&self, req: DataRequest<'_>) -> Result<DataResponse<$marker>, DataError> {
                $provider.load(req)
            }
        }
    )+};
}

delegate!(
    icu_experimental::provider::Baked,
    CurrencyEssentialsV1,
    CurrencySymbolsV1,
    CurrencyDecimalSymbolsV1,
    CurrencyPatternsNoCurrencyV1,
    CurrencyExtendedDataV1,
    CurrencyPatternsDataV1,
);
delegate!(
    icu_decimal::provider::Baked,
    icu_decimal::provider::DecimalSymbolsV1,
    icu_decimal::provider::DecimalDigitsV1,
);
delegate!(
    icu_plurals::provider::Baked,
    icu_plurals::provider::PluralsCardinalV1
);

#[derive(Default)]
struct CurrencyOutput {
    text: String,
    layout: CurrencyLayout,
}

impl PresentationOutput for CurrencyOutput {
    fn write(&mut self, value: &impl Writeable) {
        value
            .write_to_parts(self)
            .expect("writing to String cannot fail");
    }
}

impl fmt::Write for CurrencyOutput {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        self.text.push_str(value);
        Ok(())
    }

    fn write_char(&mut self, ch: char) -> fmt::Result {
        self.text.push(ch);
        Ok(())
    }
}

impl PartsWrite for CurrencyOutput {
    type SubPartsWrite = Self;

    fn with_part(
        &mut self,
        part: Part,
        mut write: impl FnMut(&mut Self) -> fmt::Result,
    ) -> fmt::Result {
        use icu_decimal::parts;
        let start = self.text.len();
        write(self)?;
        let end = self.text.len();
        match part {
            parts::INTEGER => {
                self.layout.integer = start..end;
                self.layout.fraction = end..end;
            }
            parts::FRACTION => self.layout.fraction = start..end,
            parts::MINUS_SIGN | parts::PLUS_SIGN => {
                self.layout.sign = if part == parts::MINUS_SIGN {
                    Sign::Negative
                } else {
                    Sign::Positive
                };
                // Only ICU's compiled sign pattern contributes these bytes.
                let len = u16::try_from(end - start).expect("ICU sign affix fits in u16");
                if start == 0 {
                    self.layout.prefix = len;
                } else {
                    self.layout.suffix = len;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub(super) fn parts<'a>(
    text: &'a str,
    display: CurrencyDisplay,
    layout: &CurrencyLayout,
) -> BorrowedFields<'a> {
    let mut fields = BorrowedFields::new();
    let sign = match layout.sign {
        Sign::Positive => FormatFieldKind::PLUS_SIGN,
        Sign::Negative => FormatFieldKind::MINUS_SIGN,
        Sign::None => FormatFieldKind::LITERAL,
    };
    let prefix = usize::from(layout.prefix);
    let suffix = text.len() - usize::from(layout.suffix);
    fields.push(sign, &text[..prefix]);
    currency_affix(&mut fields, &text[prefix..layout.integer.start], display);
    field_runs(&mut fields, &text[layout.integer.clone()], |ch| {
        if is_number_digit(ch) {
            FormatFieldKind::INTEGER
        } else {
            FormatFieldKind::GROUP
        }
    });
    fields.push(
        FormatFieldKind::DECIMAL,
        &text[layout.integer.end..layout.fraction.start],
    );
    fields.push(FormatFieldKind::FRACTION, &text[layout.fraction.clone()]);
    currency_affix(&mut fields, &text[layout.fraction.end..suffix], display);
    fields.push(sign, &text[suffix..]);
    fields
}

fn currency_affix<'a>(fields: &mut BorrowedFields<'a>, value: &'a str, display: CurrencyDisplay) {
    if value.is_empty() {
        return;
    }
    if display == CurrencyDisplay::Never {
        fields.push(FormatFieldKind::LITERAL, value);
        return;
    }
    if display == CurrencyDisplay::Name {
        let start = value.len() - value.trim_start().len();
        let end = value.trim_end().len().max(start);
        fields.push(FormatFieldKind::LITERAL, &value[..start]);
        fields.push(FormatFieldKind::CURRENCY, &value[start..end]);
        fields.push(FormatFieldKind::LITERAL, &value[end..]);
        return;
    }
    field_runs(fields, value, |ch| match ch {
        '+' | '＋' => FormatFieldKind::PLUS_SIGN,
        '-' | '−' => FormatFieldKind::MINUS_SIGN,
        '(' | ')' | '\u{200e}' | '\u{200f}' | '\u{2066}' | '\u{2067}' | '\u{2068}' | '\u{2069}' => {
            FormatFieldKind::LITERAL
        }
        _ if ch.is_whitespace() => FormatFieldKind::LITERAL,
        _ => FormatFieldKind::CURRENCY,
    });
}

fn field_runs<'a>(
    fields: &mut BorrowedFields<'a>,
    value: &'a str,
    classify: impl Fn(char) -> FormatFieldKind<'static>,
) {
    let mut start = 0;
    let mut current = FormatFieldKind::LITERAL;
    for (index, ch) in value.char_indices() {
        let kind = classify(ch);
        if current != kind {
            fields.push(current, &value[start..index]);
            start = index;
            current = kind;
        }
    }
    fields.push(current, &value[start..]);
}
