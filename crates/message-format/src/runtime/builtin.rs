// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! ICU4X-backed built-in function host.

#[cfg(test)]
use alloc::vec;
use alloc::{
    borrow::Cow, boxed::Box, collections::BTreeMap, format, string::String, string::ToString,
    vec::Vec,
};
use core::fmt::Write as _;
use core::str::FromStr;
use core::{fmt, num::NonZeroU8, ops::Range};

use fixed_decimal::{Decimal, Sign, SignedRoundingMode, UnsignedRoundingMode};
use icu_calendar::{Date, Iso};
use icu_datetime::fieldsets;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu_datetime::fieldsets::enums::{CompositeFieldSet, DateFieldSet};
use icu_datetime::input::{DateTime, Time, TimeZone, UtcOffset, ZonedDateTime};
use icu_datetime::options::{Alignment, Length, SubsecondDigits, TimePrecision, YearStyle};
use icu_datetime::preferences::HourCycle;
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences, NoCalendarFormatter};
use icu_decimal::options::{DecimalFormatterOptions, GroupingStrategy};
use icu_decimal::preferences::NumberingSystem;
use icu_decimal::{DecimalFormatter, DecimalFormatterPreferences};
use icu_experimental::dimension::currency::CurrencyType;
use icu_experimental::dimension::currency::formatter::{
    CurrencyFormatter, CurrencyFormatterPreferences,
};
use icu_experimental::dimension::currency::options::{CurrencyFormatterOptions, CurrencyUsage};
use icu_experimental::dimension::percent::formatter::{
    PercentFormatter, PercentFormatterPreferences,
};
use icu_experimental::dimension::percent::options::{
    Display as PercentDisplay, PercentFormatterOptions,
};
use icu_locale::{Direction, LocaleDirectionality};
use icu_locale_core::Locale;
use icu_plurals::{PluralCategory, PluralRules};
use writeable::{Part, PartsWrite, Writeable};

use crate::common::text::{
    SignDisplay, format_signed_string, is_bidi_control, parse_number_literal, strip_bidi_controls,
};
use crate::runtime::{
    catalog::Catalog,
    error::{
        FormatError, HostCallError, ImplementationFailure, MessageFunctionError, Trap,
        UnsupportedOperation,
    },
    value::{
        CurrencyDisplay, CurrencyLayout, CurrencySign, DateTimePart, NumberFormatOptions,
        NumberGrouping, NumberLayout, NumberNotation, NumberSelection, NumberSignDisplay,
        NumberStyle, NumberValue, ResolvedCurrencyOptions, ResolvedFormatted, ResolvedNumber,
        ResolvedPresentation, ResolvedSelect, ResolvedString, Value, ValueDirection,
    },
    vm::{
        ExpressionWriter, FormatDirection, FormatField, FormatFieldKind, FormatSink,
        FormattedValue, FormattedValueKind, FunctionOptions, Host, format_i64,
    },
};

const MAX_EXACT_I64_IN_F64: i64 = 9_007_199_254_740_992;

#[derive(Clone, Copy)]
enum PartCategory {
    Decimal,
    DateTime,
}

struct PartCollector<F> {
    category: PartCategory,
    semantic: FormatFieldKind<'static>,
    decimal: Option<FormatFieldKind<'static>>,
    fields: F,
}

impl<F> PartCollector<F> {
    fn new(category: PartCategory, fields: F) -> Self {
        Self {
            category,
            semantic: FormatFieldKind::LITERAL,
            decimal: None,
            fields,
        }
    }

    fn finish(self) -> F {
        self.fields
    }
}

trait FieldWriter {
    fn push_field(&mut self, kind: FormatFieldKind<'static>, value: &str) -> fmt::Result;
}

impl FieldWriter for Vec<FormatField<'static>> {
    fn push_field(&mut self, kind: FormatFieldKind<'static>, value: &str) -> fmt::Result {
        push_owned_field(self, kind, value);
        Ok(())
    }
}

impl<F: FnMut(FormatFieldKind<'static>, &str) -> fmt::Result> FieldWriter for &mut F {
    fn push_field(&mut self, kind: FormatFieldKind<'static>, value: &str) -> fmt::Result {
        self(kind, value)
    }
}

impl<F: FieldWriter> fmt::Write for PartCollector<F> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let kind = match (self.semantic, self.decimal) {
            (FormatFieldKind::SECOND, Some(FormatFieldKind::FRACTION)) => {
                FormatFieldKind::FRACTIONAL_SECOND
            }
            (FormatFieldKind::SECOND, Some(FormatFieldKind::DECIMAL)) => FormatFieldKind::LITERAL,
            _ => self.semantic,
        };
        self.fields.push_field(kind, value)
    }
}

impl<F: FieldWriter> PartsWrite for PartCollector<F> {
    type SubPartsWrite = Self;

    fn with_part(
        &mut self,
        part: Part,
        mut write: impl FnMut(&mut Self::SubPartsWrite) -> fmt::Result,
    ) -> fmt::Result {
        // Each nested callback needs only the innermost label in each category.
        let previous = (self.semantic, self.decimal);
        let kind = FormatFieldKind::new(part.value);
        match (self.category, part.category) {
            (PartCategory::Decimal, "decimal") | (PartCategory::DateTime, "datetime") => {
                self.semantic = kind;
            }
            (PartCategory::DateTime, "decimal") => self.decimal = Some(kind),
            _ => {}
        }
        let result = write(self);
        (self.semantic, self.decimal) = previous;
        result
    }
}

fn collect_icu_parts(
    value: &impl Writeable,
    category: PartCategory,
) -> Result<Vec<FormatField<'static>>, FormatError> {
    let mut collector = PartCollector::new(category, Vec::new());
    value
        .write_to_parts(&mut collector)
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
    Ok(collector.finish())
}

// Scratch text borrowed only for the duration of a structured sink callback.
// Callers can retry with owned storage before emitting any part.
struct InlineText {
    bytes: [u8; 128],
    len: usize,
}

impl InlineText {
    fn new() -> Self {
        Self {
            bytes: [0; 128],
            len: 0,
        }
    }

    fn locale<'a>(&'a mut self, locale: &'a Locale) -> Cow<'a, str> {
        if let Some(tag) = locale.writeable_borrow() {
            return Cow::Borrowed(tag);
        }
        self.len = 0;
        if locale.write_to(self).is_ok() {
            return Cow::Borrowed(self.as_str());
        }
        locale.write_to_string()
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).expect("wrote complete strings")
    }
}

impl fmt::Write for InlineText {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let end = self.len + value.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(value.as_bytes());
        self.len = end;
        Ok(())
    }
}

// Record boundaries while ICU writes, then borrow fields from the finished text.
fn emit_decimal(
    formatted: &impl Writeable,
    emit: impl FnOnce(&str, &[FormatField<'_>]),
) -> Result<(), FormatError> {
    // A signed i64 with 19 digits and eight Indian grouping separators
    // takes 18 fields. Allow four UTF-8 bytes per digit and separator.
    const CAPACITY: usize = 18;
    let mut text = InlineText::new();
    let mut fields = [EMPTY_FIELD; CAPACITY];
    let mut ends = [0; CAPACITY];
    let mut count = 0;
    let mut record = |kind, value: &str| {
        if value.is_empty() {
            return Ok(());
        }
        text.write_str(value)?;
        if count == 0 || fields[count - 1].kind != kind {
            fields.get_mut(count).ok_or(fmt::Error)?.kind = kind;
            count += 1;
        }
        ends[count - 1] = text.len;
        Ok(())
    };
    let mut collector = PartCollector::new(PartCategory::Decimal, &mut record);
    if formatted.write_to_parts(&mut collector).is_err() {
        // No sink event has escaped. Retry without limits for long output.
        let fields = collect_icu_parts(formatted, PartCategory::Decimal)?;
        emit(&formatted.write_to_string(), &fields);
        return Ok(());
    }
    let text = text.as_str();
    let fields = &mut fields[..count];
    let mut start = 0;
    for (i, field) in fields.iter_mut().enumerate() {
        let end = ends[i];
        field.value = Cow::Borrowed(&text[start..end]);
        start = end;
    }
    emit(text, fields);
    Ok(())
}

fn bad_operand() -> FormatError {
    FormatError::Function(MessageFunctionError::BadOperand)
}

fn bad_option() -> FormatError {
    FormatError::Function(MessageFunctionError::BadOption)
}

fn unsupported_operation(operation: UnsupportedOperation) -> FormatError {
    FormatError::Function(MessageFunctionError::UnsupportedOperation(operation))
}

fn implementation_failure(failure: ImplementationFailure) -> FormatError {
    FormatError::Function(MessageFunctionError::Implementation(failure))
}

fn into_host_call_error(error: FormatError) -> HostCallError {
    debug_assert!(
        matches!(
            error,
            FormatError::Function(_) | FormatError::UnknownFunction { .. }
        ),
        "builtin host must only surface function-shaped errors: {error:?}"
    );
    match error {
        FormatError::Function(error) => HostCallError::Function(error),
        FormatError::UnknownFunction { fn_id } => HostCallError::UnknownFunction { fn_id },
        // Keep a defensive fallback in release builds until the helper return
        // types are narrowed enough to make this structurally impossible.
        _ => HostCallError::Function(MessageFunctionError::Implementation(
            ImplementationFailure::Host,
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuiltinFn {
    String,
    Number,
    Integer,
    Percent,
    Currency,
    Offset,
    TestSelect,
    TestFunction,
    TestFormat,
    Date,
    Time,
    DateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuiltinOptionKey {
    UDir,
    UId,
    MinimumFractionDigits,
    MaximumFractionDigits,
    SignDisplay,
    Currency,
    Add,
    Subtract,
    Fails,
    DecimalPlaces,
    Select,
    Style,
    Notation,
    UseGrouping,
    MinimumIntegerDigits,
    DateStyle,
    TimeStyle,
    Year,
    Month,
    Day,
    Hour,
    Minute,
    Second,
    Weekday,
    Era,
    TimeZoneName,
    Length,
    Fields,
    DateLength,
    Precision,
    TimePrecision,
    CurrencyDisplay,
    CurrencySign,
    MinimumSignificantDigits,
    MaximumSignificantDigits,
    NumberingSystem,
    FractionalSecondDigits,
    HourCycle, // Keep last for BUILTIN_OPTION_KEY_COUNT.
}

// Only the temporary runtime lookup table needs a slot for every key.
const BUILTIN_OPTION_KEY_COUNT: usize = BuiltinOptionKey::HourCycle as usize + 1;

#[derive(Debug)]
struct StaticOption {
    key: BuiltinOptionKey,
    value: Value,
}

#[derive(Debug, PartialEq, Eq)]
struct BuiltinEntry {
    func: BuiltinFn,
    options: Range<usize>,
    select_mode: BuiltinSelectMode,
    // None preserves an invalid literal until the call can report bad-option.
    direction: Option<ValueDirection>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BuiltinSelectMode {
    None,
    Exact,
    Plural,
    Ordinal,
}

#[derive(Debug, Default)]
struct IcuFormatterCache {
    decimal: Option<CachedDecimalFormatter>,
    percent: Option<CachedPercentFormatter>,
    currency: Option<CachedCurrencyFormatter>,
    date: DateFormatterCache,
    time: TimeFormatterCache,
    datetime: DateTimeFormatterCache,
}

#[derive(Debug)]
struct CachedDecimalFormatter {
    grouping: NumberGrouping,
    numbering_system: Option<NumberingSystem>,
    formatter: DecimalFormatter,
}

#[derive(Debug)]
struct CachedPercentFormatter {
    grouping: NumberGrouping,
    numbering_system: Option<NumberingSystem>,
    display: PercentDisplay,
    formatter: PercentFormatter<DecimalFormatter>,
}

#[derive(Debug)]
struct CachedCurrencyFormatter {
    currency: CurrencyType,
    display: CurrencyDisplay,
    sign: CurrencySign,
    formatter: CurrencyFormatter<DecimalFormatter>,
}

trait PresentationOutput {
    fn write(&mut self, value: &impl Writeable);
}

impl PresentationOutput for String {
    fn write(&mut self, value: &impl Writeable) {
        value.write_to(self).expect("writing to String cannot fail");
    }
}

struct DirectOutput<'a>(&'a mut dyn FormatSink, ValueDirection);

struct IcuExpression<'a, W>(&'a W);

impl<W: Writeable> ExpressionWriter for IcuExpression<'_, W> {
    fn write_to(&self, output: &mut dyn fmt::Write) -> fmt::Result {
        self.0.write_to(output)
    }

    fn write_to_string(&self, output: &mut String) -> fmt::Result {
        self.0.write_to(output)
    }
}

impl PresentationOutput for DirectOutput<'_> {
    fn write(&mut self, value: &impl Writeable) {
        // Open the isolate only after ICU has successfully prepared the value.
        self.1
            .emit(self.0, |sink| sink.expression_write(&IcuExpression(value)));
    }
}

#[derive(Debug, Default)]
struct DateFormatterCache {
    short: Option<DateTimeFormatter<fieldsets::YMD>>,
    medium: Option<DateTimeFormatter<fieldsets::YMD>>,
    long: Option<DateTimeFormatter<fieldsets::YMD>>,
}

#[derive(Debug, Default)]
struct TimeFormatterCache {
    hour: Option<NoCalendarFormatter<fieldsets::T>>,
    minute: Option<NoCalendarFormatter<fieldsets::T>>,
    second: Option<NoCalendarFormatter<fieldsets::T>>,
}

#[derive(Debug, Default)]
struct DateTimeFormatterCache {
    short: TimeStyleDateTimeFormatterCache,
    medium: TimeStyleDateTimeFormatterCache,
    long: TimeStyleDateTimeFormatterCache,
    fields: Option<CachedFieldDateTimeFormatter>,
}

#[derive(Debug)]
struct CachedFieldDateTimeFormatter {
    field_set: CompositeFieldSet,
    hour_cycle: Option<HourCycle>,
    formatter: DateTimeFormatter<CompositeFieldSet>,
}

#[derive(Debug, Default)]
struct TimeStyleDateTimeFormatterCache {
    hour: Option<DateTimeFormatter<fieldsets::YMDT>>,
    minute: Option<DateTimeFormatter<fieldsets::YMDT>>,
    second: Option<DateTimeFormatter<fieldsets::YMDT>>,
}

/// Pre-parsed catalog data needed by the built-in host.
#[derive(Debug)]
pub struct BuiltinHostCatalogIndex {
    by_id: Vec<Option<BuiltinEntry>>,
    // Each entry indexes its own contiguous slice of the catalog's options.
    static_options: Vec<StaticOption>,
    option_keys_by_str_id: BTreeMap<u32, BuiltinOptionKey>,
    /// Cached string pool IDs for plural category names, indexed by `category_index()`.
    category_pool_ids: [Option<u32>; 6],
}

impl BuiltinHostCatalogIndex {
    fn new(catalog: &Catalog) -> Result<Self, FormatError> {
        let mut by_id = Vec::with_capacity(catalog.func_count());
        let mut option_keys_by_str_id = BTreeMap::new();
        for idx in 0..catalog.string_count() {
            let str_id =
                u32::try_from(idx).map_err(|_| FormatError::Trap(Trap::StringIdOverflow))?;
            let name = catalog
                .string(str_id)
                .map_err(|_| FormatError::Trap(Trap::InvalidStringId))?;
            if let Some(option_key) = parse_builtin_option_key(name) {
                option_keys_by_str_id.insert(str_id, option_key);
            }
        }

        let mut static_options = Vec::new();
        for idx in 0..catalog.func_count() {
            let fn_id =
                u16::try_from(idx).map_err(|_| FormatError::Trap(Trap::FunctionIdOverflow))?;
            let entry = catalog
                .func(fn_id)
                .ok_or(FormatError::Trap(Trap::InvalidFunctionIndex))?;
            let func_name = catalog
                .string(entry.name_str_id)
                .map_err(|_| FormatError::Trap(Trap::InvalidFunctionNameStringId))?;
            let Some(builtin) = (match func_name {
                "string" => Some(BuiltinFn::String),
                "number" => Some(BuiltinFn::Number),
                "integer" => Some(BuiltinFn::Integer),
                "percent" => Some(BuiltinFn::Percent),
                "currency" => Some(BuiltinFn::Currency),
                "offset" => Some(BuiltinFn::Offset),
                "test:select" => Some(BuiltinFn::TestSelect),
                "test:function" => Some(BuiltinFn::TestFunction),
                "test:format" => Some(BuiltinFn::TestFormat),
                "date" => Some(BuiltinFn::Date),
                "time" => Some(BuiltinFn::Time),
                "datetime" => Some(BuiltinFn::DateTime),
                _ => None,
            }) else {
                by_id.push(None);
                continue;
            };
            let start = static_options.len();
            let mut direction = Some(ValueDirection::Unspecified);
            for &(key_str_id, value_str_id) in &entry.static_options {
                let key = catalog
                    .string(key_str_id)
                    .map_err(|_| FormatError::Trap(Trap::InvalidOptionKeyStringId))?;
                let value = catalog
                    .string(value_str_id)
                    .map_err(|_| FormatError::Trap(Trap::InvalidOptionValueStringId))?;
                let key = if key.chars().any(is_bidi_control) {
                    Cow::Owned(strip_bidi_controls(key))
                } else {
                    Cow::Borrowed(key)
                };
                let Some(key) = parse_builtin_option_key(&key) else {
                    continue;
                };
                let normalized = value
                    .chars()
                    .any(is_bidi_control)
                    .then(|| strip_bidi_controls(value));
                if key == BuiltinOptionKey::UDir {
                    direction = ValueDirection::parse(normalized.as_deref().unwrap_or(value));
                    continue;
                }
                let value = normalized.map_or(Value::StrRef(value_str_id), Value::Str);
                static_options.push(StaticOption { key, value });
            }
            let options = start..static_options.len();
            let select_mode =
                parse_static_select_mode(builtin, &static_options[options.clone()], catalog);
            by_id.push(Some(BuiltinEntry {
                func: builtin,
                options,
                select_mode,
                direction,
            }));
        }

        // Pre-cache plural category string pool IDs for zero-alloc selection.
        let mut category_pool_ids = [None; 6];
        for (i, name) in CATEGORY_NAMES.iter().enumerate() {
            category_pool_ids[i] = catalog.string_id(name);
        }

        Ok(Self {
            by_id,
            static_options,
            option_keys_by_str_id,
            category_pool_ids,
        })
    }
}

/// Built-in host implementation for a subset of MF2 default functions.
///
/// # Direction and isolation
///
/// Use `u:dir=ltr`, `rtl` or `auto` to isolate the output of a string, number,
/// percent, currency, date or time expression. For example,
/// `{$price :currency currency=USD u:dir=ltr}` keeps the formatted amount
/// together in right-to-left text. A later annotation inherits the direction
/// unless it overrides it. An invalid direction reports
/// [`MessageFunctionError::BadOption`] and leaves the inherited direction intact.
///
/// [`Host::format_default`] includes the controls in its returned string.
/// Structured sinks receive them through [`FormatSink::bidi_isolation`],
/// separately from the value and its fields. Selection uses the original data.
///
/// # Currency amounts
///
/// Supply a currency code when annotating a number, for example
/// `{$price :currency currency=USD}`. Later `:currency` annotations on the
/// resolved amount can change its display and inherit the code. A conflicting
/// code produces [`MessageFunctionError::BadOption`] and expression fallback.
/// Codes are case-insensitive. Convert the amount before passing it to
/// the formatter if a different currency is required.
///
/// Structured fields describe the displayed amount after currency rounding.
/// For example, in English, `{999.999 :currency currency=USD}` produces
/// `$1,000.00` with a grouping separator and a two-digit fraction. A sink
/// can inspect these fields on each use of the stored value without parsing
/// the localized string or formatting the original amount again.
///
/// # Date and time operands
///
/// A structured sink receives fields from the original rendering, including
/// localized punctuation and fractional seconds. Repeating a stored value
/// reuses that presentation. A new annotation such as `{$date :time}` uses
/// the original operand, even when the stored text shows only the date.
///
/// `:date`, `:time` and `:datetime` accept `YYYY-MM-DD` or a date followed by
/// `T` and `HH:MM`, with optional seconds and a fractional second. Examples
/// include `2024-05-01` and `2024-05-01T14:30:45.123+07:00`. Date-only
/// input uses midnight. Fractional digits beyond nanoseconds are truncated.
///
/// With `:date`, choose `fields=weekday`, `day-weekday`, `month-day`,
/// `month-day-weekday`, `year-month-day` (default), or `year-month-day-weekday`.
/// For example, `{|2024-05-01| :date fields=weekday length=long}` produces
/// “Wednesday” in English. Length can be `short`, `medium` (default), or `long`.
/// Both options require literals. A variable reports
/// [`MessageFunctionError::BadOption`] and only that option is ignored.
///
/// An optional `Z` or `±HH:MM` suffix specifies the offset for zone display.
/// The formatter preserves local clock fields and uses zero offset if omitted.
/// All three functions validate the entire input, including fields they do
/// not display. Malformed operands produce [`MessageFunctionError::BadOperand`]
/// and expression fallback.
#[derive(Debug)]
pub struct BuiltinHost {
    locale: Locale,
    direction: Option<FormatDirection>,
    cardinal_rules: PluralRules,
    ordinal_rules: PluralRules,
    icu_formatters: IcuFormatterCache,
}

impl BuiltinHost {
    /// Build a host for a given locale.
    ///
    /// Returns:
    /// - `FormatError::Trap(Trap::UnsupportedLocale)` when ICU plural rules are unavailable.
    pub fn new(locale: &Locale) -> Result<Self, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let cardinal_rules = PluralRules::try_new_cardinal(locale.into())
            .map_err(|_| FormatError::Trap(Trap::UnsupportedLocale))?;
        let ordinal_rules = PluralRules::try_new_ordinal(locale.into())
            .map_err(|_| FormatError::Trap(Trap::UnsupportedLocale))?;
        let direction = match LocaleDirectionality::new_common().get(&locale.id) {
            Some(Direction::LeftToRight) => Some(FormatDirection::LeftToRight),
            Some(Direction::RightToLeft) => Some(FormatDirection::RightToLeft),
            _ => None,
        };

        Ok(Self {
            locale: locale.clone(),
            direction,
            cardinal_rules,
            ordinal_rules,
            icu_formatters: IcuFormatterCache::default(),
        })
    }

    fn default_text<'a>(&mut self, catalog: &Catalog, value: &'a Value) -> Option<Cow<'a, str>> {
        match value {
            Value::String(value) => Some(Cow::Borrowed(value.text())),
            Value::Formatted(value) => Some(Cow::Borrowed(value.text())),
            Value::Int(_) | Value::Float(_) => {
                let number = ResolvedNumber::new(
                    parse_number_value(value, catalog).ok()?,
                    NumberFormatOptions::DEFAULT,
                    NumberSelection::None,
                    false,
                );
                render_resolved_number(&self.locale, &mut self.icu_formatters, &number)
                    .ok()
                    .map(Cow::Owned)
            }
            Value::Number(number) => {
                render_resolved_number(&self.locale, &mut self.icu_formatters, number)
                    .ok()
                    .map(Cow::Owned)
            }
            _ => None,
        }
    }

    fn write_integer(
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

    fn apply(
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        locale: &Locale,
        icu_formatters: &mut IcuFormatterCache,
        entry: &BuiltinEntry,
        args: &[Value],
        opts: FunctionOptions<'_>,
        selecting: bool,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, FormatError> {
        let Some(raw_arg) = args.first() else {
            return Err(bad_operand());
        };
        if matches!(raw_arg, Value::FunctionFallback(_)) {
            return Err(bad_operand());
        }
        let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
        let direction = options.validate_and_resolve_direction(entry, raw_arg, on_error)?;

        let mut result = match entry.func {
            BuiltinFn::String => Ok(Value::String(format_string(catalog, raw_arg, direction))),
            BuiltinFn::Number | BuiltinFn::Integer => {
                let integer_only = entry.func == BuiltinFn::Integer;
                if opts.iter().any(|(key_id, _)| {
                    index.option_keys_by_str_id.get(&key_id) == Some(&BuiltinOptionKey::Select)
                }) && !index.option_keys_by_str_id.iter().any(|(key_id, key)| {
                    *key == BuiltinOptionKey::Select && opts.was_unresolved(*key_id)
                }) {
                    on_error(MessageFunctionError::BadOption);
                }
                let resolved = resolve_number(raw_arg, catalog, integer_only, &options, on_error)?;
                Ok(Value::Number(resolved))
            }
            BuiltinFn::Percent => {
                let (source, selection) = resolve_percent(raw_arg, catalog, &options)?;
                let (text, layout) = render_number_text(
                    locale,
                    icu_formatters,
                    NumberInput::ScaledPercent(&selection),
                )?;
                Ok(Value::Formatted(Box::new(ResolvedFormatted::from_parts(
                    Value::Number(source),
                    text,
                    ResolvedPresentation::Percent { selection, layout },
                ))))
            }
            BuiltinFn::Currency => {
                let mut output = CurrencyOutput::default();
                let currency = render_currency(
                    raw_arg,
                    catalog,
                    locale,
                    &mut icu_formatters.currency,
                    &options,
                    &mut output,
                )?;
                let source = match raw_arg {
                    Value::Formatted(value) => value.source.clone(),
                    value => value.clone(),
                };
                Ok(Value::Formatted(Box::new(ResolvedFormatted::from_parts(
                    source,
                    output.text,
                    ResolvedPresentation::Currency {
                        options: currency,
                        layout: output.layout,
                    },
                ))))
            }
            BuiltinFn::Offset => Ok(Value::Number(resolve_offset(raw_arg, catalog, &options)?)),
            BuiltinFn::TestSelect => Ok(Value::ResolvedSelect(Box::new(ResolvedSelect::new(
                format_test_select(raw_arg, catalog, &options, selecting)?,
            )))),
            BuiltinFn::TestFunction => format_test_function(raw_arg, catalog, &options),
            BuiltinFn::TestFormat if selecting => {
                Err(implementation_failure(ImplementationFailure::TestFormat))
            }
            BuiltinFn::TestFormat => Ok(Value::ResolvedSelect(Box::new(ResolvedSelect::new(
                format_test_select(raw_arg, catalog, &options, false)?,
            )))),
            BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime => {
                let mut output = DateTimeOutput::new(entry.func, opts.needs_fields());
                let operand = resolve_temporal_operand(entry.func, raw_arg, catalog, &options)?;
                render_temporal(
                    entry.func,
                    operand,
                    &options,
                    locale,
                    icu_formatters,
                    &mut output,
                )?;
                Ok(resolved_datetime(raw_arg, output, operand))
            }
        }?;
        match &mut result {
            Value::Number(number) => number.direction = direction,
            Value::Formatted(value) => value.direction = direction,
            _ => {}
        }
        Ok(result)
    }
}

/// Build a locale fallback candidate chain using CLDR-aware locale fallback.
///
/// Uses ICU4X [`LocaleFallbacker`](icu_locale::fallback::LocaleFallbacker) with
/// compiled CLDR data for language-priority fallback. This produces
/// linguistically correct chains — e.g. `pt-MZ` → `pt-PT` → `pt` → `und`
/// (rather than naive subtag truncation which would skip `pt-PT`).
#[must_use]
pub fn locale_fallback_candidates(locale: &Locale) -> Vec<Locale> {
    use icu_locale::fallback::LocaleFallbacker;

    let fallbacker = LocaleFallbacker::new();
    let mut iter = fallbacker
        .for_config(icu_locale::fallback::LocaleFallbackConfig::default())
        .fallback_for(locale.into());

    let mut out = Vec::new();
    loop {
        out.push(iter.get().into_locale());
        if iter.get().is_unknown() {
            break;
        }
        iter.step();
    }
    out
}

impl Host for BuiltinHost {
    type CatalogIndex = BuiltinHostCatalogIndex;

    fn index(&mut self, catalog: &Catalog) -> Result<BuiltinHostCatalogIndex, FormatError> {
        BuiltinHostCatalogIndex::new(catalog)
    }

    fn function_is_known(
        &self,
        _catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
    ) -> Option<bool> {
        Some(
            index
                .by_id
                .get(usize::from(fn_id))
                .is_some_and(Option::is_some),
        )
    }

    fn unresolved_operand_error(
        &self,
        _catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
    ) -> Option<MessageFunctionError> {
        let entry = index.by_id.get(usize::from(fn_id))?.as_ref()?;
        (entry.func != BuiltinFn::String).then_some(MessageFunctionError::BadOperand)
    }

    fn call(
        &mut self,
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        args: &[Value],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, HostCallError> {
        let Some(entry) = index.by_id.get(usize::from(fn_id)).and_then(Option::as_ref) else {
            return Err(HostCallError::UnknownFunction { fn_id });
        };
        if !opts.has_raw_options()
            && entry.options.is_empty()
            && let Some(direction) = entry.direction
        {
            match (entry.func, args.first()) {
                (BuiltinFn::Number | BuiltinFn::Integer, Some(Value::Int(value))) => {
                    let mut number = ResolvedNumber::new(
                        NumberValue::Integer(*value),
                        NumberFormatOptions::DEFAULT,
                        NumberSelection::Plural,
                        false,
                    );
                    number.direction = direction;
                    return Ok(Value::Number(number));
                }
                (BuiltinFn::String, Some(operand))
                    if !matches!(operand, Value::FunctionFallback(_)) =>
                {
                    let direction = direction.or_inherit(operand);
                    return Ok(Value::String(format_string(catalog, operand, direction)));
                }
                _ => {}
            }
        }
        Self::apply(
            catalog,
            index,
            &self.locale,
            &mut self.icu_formatters,
            entry,
            args,
            opts,
            false,
            on_error,
        )
        .map_err(into_host_call_error)
    }

    fn call_to(
        &mut self,
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        args: &[Value],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
        sink: &mut dyn FormatSink,
    ) -> Result<Option<Value>, HostCallError> {
        let Some(entry) = index.by_id.get(usize::from(fn_id)).and_then(Option::as_ref) else {
            return Err(HostCallError::UnknownFunction { fn_id });
        };
        if !opts.has_raw_options()
            && entry.options.is_empty()
            && let Some(direction) = entry.direction
            && let Some(Value::Int(amount)) = args.first()
        {
            if matches!(entry.func, BuiltinFn::Number | BuiltinFn::Integer) {
                self.write_integer(*amount, sink, direction)
                    .map_err(into_host_call_error)?;
                return Ok(None);
            }
            if entry.func == BuiltinFn::Percent {
                let mut decimal = Decimal::from(*amount);
                if *amount != 0 {
                    decimal.multiply_pow10(2);
                }
                let formatter = cached_percent_formatter(
                    &self.locale,
                    &mut self.icu_formatters,
                    NumberGrouping::Auto,
                    None,
                    PercentDisplay::Standard,
                )
                .map_err(into_host_call_error)?;
                DirectOutput(sink, direction).write(&formatter.format(&decimal));
                return Ok(None);
            }
        }
        if !matches!(
            entry.func,
            BuiltinFn::Currency | BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime
        ) {
            return self
                .call(catalog, index, fn_id, args, opts, on_error)
                .map(Some);
        }
        let Some(raw_arg) = args.first() else {
            return Err(into_host_call_error(bad_operand()));
        };
        if matches!(raw_arg, Value::FunctionFallback(_)) {
            return Err(into_host_call_error(bad_operand()));
        }
        let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
        let direction = options
            .validate_and_resolve_direction(entry, raw_arg, on_error)
            .map_err(into_host_call_error)?;
        let mut output = DirectOutput(sink, direction);
        match entry.func {
            BuiltinFn::Currency => {
                render_currency(
                    raw_arg,
                    catalog,
                    &self.locale,
                    &mut self.icu_formatters.currency,
                    &options,
                    &mut output,
                )
                .map_err(into_host_call_error)?;
            }
            BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime => {
                let operand = resolve_temporal_operand(entry.func, raw_arg, catalog, &options)
                    .map_err(into_host_call_error)?;
                render_temporal(
                    entry.func,
                    operand,
                    &options,
                    &self.locale,
                    &mut self.icu_formatters,
                    &mut output,
                )
                .map_err(into_host_call_error)?;
            }
            _ => unreachable!("direct output only handles rendering functions"),
        }
        Ok(None)
    }

    fn call_select(
        &mut self,
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        args: &[Value],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, HostCallError> {
        let Some(entry) = index.by_id.get(usize::from(fn_id)).and_then(Option::as_ref) else {
            return Err(HostCallError::UnknownFunction { fn_id });
        };
        if !opts.has_raw_options()
            && matches!(entry.func, BuiltinFn::Number | BuiltinFn::Integer)
            && entry.direction.is_some()
            && index.static_options[entry.options.clone()]
                .iter()
                .all(|option| option.key == BuiltinOptionKey::Select)
            && let Some(Value::Int(value)) = args.first()
        {
            let rules = match entry.select_mode {
                BuiltinSelectMode::Plural => Some(&self.cardinal_rules),
                BuiltinSelectMode::Ordinal => Some(&self.ordinal_rules),
                BuiltinSelectMode::None | BuiltinSelectMode::Exact => None,
            };
            if let Some(rules) = rules {
                let category = rules.category_for(*value);
                return Ok(
                    index.category_pool_ids[category_index(category)].map_or_else(
                        || Value::Str(category_name(category).to_string()),
                        Value::StrRef,
                    ),
                );
            }
        }
        if opts.has_raw_options()
            && index
                .option_keys_by_str_id
                .iter()
                .any(|(key_id, key)| *key == BuiltinOptionKey::Select && opts.was_dynamic(*key_id))
        {
            if !index.option_keys_by_str_id.iter().any(|(key_id, key)| {
                *key == BuiltinOptionKey::Select && opts.was_unresolved(*key_id)
            }) {
                on_error(MessageFunctionError::BadOption);
            }
            return Ok(Value::Null);
        }
        if entry.func == BuiltinFn::Percent {
            let Some(raw_arg) = args.first() else {
                return Err(into_host_call_error(bad_operand()));
            };
            let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
            options
                .validate_and_resolve_direction(entry, raw_arg, on_error)
                .map_err(into_host_call_error)?;
            let (_, number) =
                resolve_percent(raw_arg, catalog, &options).map_err(into_host_call_error)?;
            return project_resolved_number(self, index, &number).map_err(into_host_call_error);
        }
        if matches!(
            entry.func,
            BuiltinFn::Currency | BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime
        ) {
            return Ok(Value::Null);
        }
        if matches!(
            entry.func,
            BuiltinFn::Number | BuiltinFn::Integer | BuiltinFn::Offset
        ) {
            let resolved = Self::apply(
                catalog,
                index,
                &self.locale,
                &mut self.icu_formatters,
                entry,
                args,
                opts,
                true,
                on_error,
            )
            .map_err(into_host_call_error)?;
            let Value::Number(number) = resolved else {
                return Ok(resolved);
            };
            return project_resolved_number(self, index, &number).map_err(into_host_call_error);
        }
        Self::apply(
            catalog,
            index,
            &self.locale,
            &mut self.icu_formatters,
            entry,
            args,
            opts,
            true,
            on_error,
        )
        .map_err(into_host_call_error)
    }

    fn project_select(
        &mut self,
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        value: &Value,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, HostCallError> {
        let Some(entry) = index.by_id.get(usize::from(fn_id)).and_then(Option::as_ref) else {
            return Err(HostCallError::UnknownFunction { fn_id });
        };
        if entry.func == BuiltinFn::Percent
            && let Value::Formatted(value) = value
            && let Some(number) = value.selection()
        {
            return project_resolved_number(self, index, number).map_err(into_host_call_error);
        }
        if matches!(
            entry.func,
            BuiltinFn::Number | BuiltinFn::Integer | BuiltinFn::Offset
        ) {
            if value.is_fallback() {
                return Ok(Value::Null);
            }
            if let Value::Number(number) = value {
                return match number.selection {
                    NumberSelection::Exact
                    | NumberSelection::Plural
                    | NumberSelection::Ordinal
                    | NumberSelection::Invalid => {
                        project_resolved_number(self, index, number).map_err(into_host_call_error)
                    }
                    NumberSelection::None => self.call_select(
                        catalog,
                        index,
                        fn_id,
                        core::slice::from_ref(value),
                        FunctionOptions::new(&[]),
                        on_error,
                    ),
                };
            }
        }
        self.call_select(
            catalog,
            index,
            fn_id,
            core::slice::from_ref(value),
            FunctionOptions::new(&[]),
            on_error,
        )
    }

    fn format_default(
        &mut self,
        catalog: &Catalog,
        _index: &BuiltinHostCatalogIndex,
        value: &Value,
    ) -> Option<String> {
        let text = self.default_text(catalog, value)?;
        let direction = value.direction();
        if direction == ValueDirection::Unspecified {
            return Some(text.into_owned());
        }
        let mut output = String::with_capacity(text.len() + "\u{2068}\u{2069}".len());
        direction.emit(&mut output, |out| out.push_str(&text));
        Some(output)
    }

    fn format_default_to(
        &mut self,
        catalog: &Catalog,
        _index: &BuiltinHostCatalogIndex,
        value: &Value,
        sink: &mut dyn FormatSink,
    ) -> bool {
        if sink.wants_structured_output() {
            let mut tag = InlineText::new();
            let mut emit = |kind, text: &str, fields: &[FormatField<'_>], direction| {
                value.direction().emit_part(
                    sink,
                    FormattedValue {
                        kind,
                        value: Cow::Borrowed(text),
                        locale: Some(tag.locale(&self.locale)),
                        id: None,
                        direction,
                        fields,
                    },
                );
            };
            match value {
                Value::String(text) => {
                    emit(FormattedValueKind::String, text.text(), &[], None);
                    return true;
                }
                Value::Formatted(value) => {
                    emit_resolved_parts(value, |fields| {
                        emit(value.kind(), value.text(), fields, self.direction);
                    });
                    return true;
                }
                Value::Number(number) => {
                    return emit_resolved_number(
                        &self.locale,
                        &mut self.icu_formatters,
                        number,
                        |text, fields| {
                            emit(FormattedValueKind::Number, text, fields, self.direction);
                        },
                    )
                    .is_ok();
                }
                _ => {}
            }
        }
        if let Value::Int(value) = value {
            return self
                .write_integer(*value, sink, ValueDirection::Unspecified)
                .is_ok();
        }
        if let Value::Number(number) = value
            && number.format == NumberFormatOptions::DEFAULT
            && let NumberValue::Integer(value) = number.value
        {
            return self.write_integer(value, sink, number.direction).is_ok();
        }
        let Some(formatted) = self.default_text(catalog, value) else {
            return false;
        };
        value
            .direction()
            .emit(sink, |sink| sink.expression(&formatted));
        true
    }
}

fn plain_text<'a>(catalog: &'a Catalog, value: &'a Value) -> Cow<'a, str> {
    // Keep text-backed values borrowed here so string-formatting paths only
    // allocate once for the final result instead of cloning into a temporary.
    match value {
        Value::Null => Cow::Borrowed(""),
        Value::Bool(v) => Cow::Owned(v.to_string()),
        Value::Int(v) => Cow::Owned(v.to_string()),
        Value::Float(v) => Cow::Owned(v.to_string()),
        Value::Str(v) => Cow::Borrowed(v.as_str()),
        Value::String(v) => Cow::Borrowed(v.text()),
        Value::StrRef(id) => catalog
            .pool_string_opt(*id)
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Owned(id.to_string())),
        Value::Fallback(id) => catalog
            .pool_string_opt(*id)
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Owned(id.to_string())),
        Value::FunctionFallback(id) => catalog
            .pool_string_opt(*id)
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Owned(id.to_string())),
        Value::LitRef { off, len } => catalog
            .literal_opt(*off, *len)
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Owned(format!("{off}:{len}"))),
        Value::Number(number) => Cow::Owned(number.text()),
        Value::Formatted(value) => Cow::Borrowed(value.text()),
        Value::ResolvedSelect(value) => Cow::Borrowed(value.text()),
    }
}

impl ValueDirection {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "inherit" => Some(Self::Unspecified),
            "ltr" => Some(Self::Ltr),
            "rtl" => Some(Self::Rtl),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    fn or_inherit(self, operand: &Value) -> Self {
        match self {
            Self::Unspecified => operand.direction(),
            direction => direction,
        }
    }
}

fn parse_static_select_mode(
    builtin: BuiltinFn,
    options: &[StaticOption],
    catalog: &Catalog,
) -> BuiltinSelectMode {
    if !matches!(builtin, BuiltinFn::Number | BuiltinFn::Integer) {
        return BuiltinSelectMode::None;
    }
    let select = options
        .iter()
        .rev()
        .find(|option| option.key == BuiltinOptionKey::Select);
    match select
        .map(|option| plain_text(catalog, &option.value))
        .as_deref()
    {
        Some("plural") => BuiltinSelectMode::Plural,
        Some("ordinal") => BuiltinSelectMode::Ordinal,
        Some("exact") => BuiltinSelectMode::Exact,
        _ => BuiltinSelectMode::None,
    }
}

fn format_string(catalog: &Catalog, value: &Value, direction: ValueDirection) -> ResolvedString {
    if let Value::Int(value) = value {
        let text = format_i64(*value);
        return ResolvedString::from_integer(text.as_str(), *value, direction);
    }
    let text = plain_text(catalog, value);
    match text {
        Cow::Borrowed(text) => ResolvedString::from_borrowed(text, direction),
        Cow::Owned(text) => ResolvedString::from_owned(text, direction),
    }
}

fn value_text<'a>(catalog: &'a Catalog, value: &'a Value) -> Option<&'a str> {
    match value {
        Value::Str(value) => Some(value),
        Value::StrRef(id) => catalog.pool_string_opt(*id),
        Value::LitRef { off, len } => catalog.literal_opt(*off, *len),
        Value::ResolvedSelect(value) => Some(value.text()),
        Value::String(value) => Some(value.text()),
        Value::Formatted(value) => value_text(catalog, &value.source),
        Value::Fallback(_) | Value::FunctionFallback(_) => None,
        _ => None,
    }
}

fn resolved_datetime(
    value: &Value,
    output: DateTimeOutput,
    operand: (DateTime<Iso>, UtcOffset),
) -> Value {
    let source = match value {
        Value::Formatted(value) => value.source.clone(),
        value => value.clone(),
    };
    Value::Formatted(Box::new(ResolvedFormatted::from_parts(
        source,
        output.text,
        ResolvedPresentation::DateTime {
            operand,
            parts: output.parts,
        },
    )))
}

fn resolve_number(
    value: &Value,
    catalog: &Catalog,
    integer_only: bool,
    options: &EffectiveOptions<'_>,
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
    let selection = if inherited_select {
        if !options.has_runtime(BuiltinOptionKey::Select) {
            on_error(MessageFunctionError::BadOption);
        }
        NumberSelection::Invalid
    } else if options.has_runtime(BuiltinOptionKey::Select) {
        // The caller reports this option error before resolving the value.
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

fn resolve_percent(
    value: &Value,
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

fn parse_number_value(value: &Value, catalog: &Catalog) -> Result<NumberValue, FormatError> {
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

fn emit_resolved_parts(value: &ResolvedFormatted, emit: impl FnOnce(&[FormatField<'_>])) {
    match &value.presentation {
        ResolvedPresentation::DateTime { parts, .. } => {
            let mut fields = BorrowedFields::new();
            let mut start = 0;
            for part in parts {
                fields.push(
                    FormatFieldKind::LITERAL,
                    &value.text()[start..part.range.start],
                );
                fields.push(part.kind, &value.text()[part.range.clone()]);
                start = part.range.end;
            }
            fields.push(FormatFieldKind::LITERAL, &value.text()[start..]);
            emit(fields.as_slice());
        }
        ResolvedPresentation::Currency { options, layout } => {
            emit(currency_parts(value.text(), options.display, layout).as_slice());
        }
        ResolvedPresentation::Percent { layout, .. } => {
            emit_number_parts(value.text(), *layout, emit);
        }
    }
}

fn render_resolved_number(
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

fn emit_resolved_number(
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

fn cached_decimal_formatter<'a>(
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

fn is_number_digit(ch: char) -> bool {
    // The hanidec numbering system also uses ideographs outside Unicode's
    // decimal digit categories.
    ch.is_numeric()
        || matches!(
            ch,
            '一' | '二' | '三' | '四' | '五' | '六' | '七' | '八' | '九'
        )
}

const EMPTY_FIELD: FormatField<'static> = FormatField {
    kind: FormatFieldKind::LITERAL,
    value: Cow::Borrowed(""),
};

// A 19-digit amount with three-digit grouping, a currency symbol and
// decimal and fraction fields fits inline. Longer presentations use a Vec.
const INLINE_FIELDS: usize = 16;

struct BorrowedFields<'a> {
    inline: [FormatField<'a>; INLINE_FIELDS],
    len: usize,
    heap: Vec<FormatField<'a>>,
}

impl<'a> BorrowedFields<'a> {
    fn new() -> Self {
        Self {
            inline: [EMPTY_FIELD; INLINE_FIELDS],
            len: 0,
            heap: Vec::new(),
        }
    }

    #[inline]
    fn push(&mut self, kind: FormatFieldKind<'static>, value: &'a str) {
        if value.is_empty() {
            return;
        }
        let field = FormatField {
            kind,
            value: Cow::Borrowed(value),
        };
        if self.len < self.inline.len() {
            self.inline[self.len] = field;
            self.len += 1;
        } else {
            self.push_overflow(field);
        }
    }

    #[cold]
    fn push_overflow(&mut self, field: FormatField<'a>) {
        if self.heap.is_empty() {
            self.heap.reserve(self.len * 2);
            self.heap.extend_from_slice(&self.inline);
        }
        self.heap.push(field);
    }

    fn as_slice(&self) -> &[FormatField<'a>] {
        if self.heap.is_empty() {
            &self.inline[..self.len]
        } else {
            &self.heap
        }
    }
}

fn emit_number_parts(value: &str, layout: NumberLayout, emit: impl FnOnce(&[FormatField<'_>])) {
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

fn project_resolved_number(
    host: &BuiltinHost,
    index: &BuiltinHostCatalogIndex,
    number: &ResolvedNumber,
) -> Result<Value, FormatError> {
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
                Ok(Value::Str(category_name(category).to_string()))
            }
        }
        NumberSelection::Invalid => Ok(Value::Null),
    }
}

const CATEGORY_NAMES: [&str; 6] = ["zero", "one", "two", "few", "many", "other"];
const MAX_FRACTION_DIGITS: usize = 20;
const MAX_INTEGER_DIGITS: usize = 21;

fn category_index(category: PluralCategory) -> usize {
    match category {
        PluralCategory::Zero => 0,
        PluralCategory::One => 1,
        PluralCategory::Two => 2,
        PluralCategory::Few => 3,
        PluralCategory::Many => 4,
        PluralCategory::Other => 5,
    }
}

fn category_name(category: PluralCategory) -> &'static str {
    CATEGORY_NAMES[category_index(category)]
}

fn parse_builtin_option_key(value: &str) -> Option<BuiltinOptionKey> {
    Some(match value {
        "u:dir" => BuiltinOptionKey::UDir,
        "u:id" => BuiltinOptionKey::UId,
        "minimumFractionDigits" => BuiltinOptionKey::MinimumFractionDigits,
        "maximumFractionDigits" => BuiltinOptionKey::MaximumFractionDigits,
        "minimumSignificantDigits" => BuiltinOptionKey::MinimumSignificantDigits,
        "maximumSignificantDigits" => BuiltinOptionKey::MaximumSignificantDigits,
        "numberingSystem" => BuiltinOptionKey::NumberingSystem,
        "fractionalSecondDigits" => BuiltinOptionKey::FractionalSecondDigits,
        "hourCycle" => BuiltinOptionKey::HourCycle,
        "signDisplay" => BuiltinOptionKey::SignDisplay,
        "currency" => BuiltinOptionKey::Currency,
        "add" => BuiltinOptionKey::Add,
        "subtract" => BuiltinOptionKey::Subtract,
        "fails" => BuiltinOptionKey::Fails,
        "decimalPlaces" => BuiltinOptionKey::DecimalPlaces,
        "select" => BuiltinOptionKey::Select,
        "style" => BuiltinOptionKey::Style,
        "notation" => BuiltinOptionKey::Notation,
        "useGrouping" => BuiltinOptionKey::UseGrouping,
        "minimumIntegerDigits" => BuiltinOptionKey::MinimumIntegerDigits,
        "dateStyle" => BuiltinOptionKey::DateStyle,
        "timeStyle" => BuiltinOptionKey::TimeStyle,
        "year" => BuiltinOptionKey::Year,
        "month" => BuiltinOptionKey::Month,
        "day" => BuiltinOptionKey::Day,
        "hour" => BuiltinOptionKey::Hour,
        "minute" => BuiltinOptionKey::Minute,
        "second" => BuiltinOptionKey::Second,
        "weekday" => BuiltinOptionKey::Weekday,
        "era" => BuiltinOptionKey::Era,
        "timeZoneName" => BuiltinOptionKey::TimeZoneName,
        "length" => BuiltinOptionKey::Length,
        "fields" => BuiltinOptionKey::Fields,
        "dateLength" => BuiltinOptionKey::DateLength,
        "precision" => BuiltinOptionKey::Precision,
        "timePrecision" => BuiltinOptionKey::TimePrecision,
        "currencyDisplay" => BuiltinOptionKey::CurrencyDisplay,
        "currencySign" => BuiltinOptionKey::CurrencySign,
        _ => return None,
    })
}

fn validate_builtin_option_values(
    func: BuiltinFn,
    options: &EffectiveOptions<'_>,
) -> Result<(), FormatError> {
    match func {
        BuiltinFn::Number | BuiltinFn::Integer => {}
        BuiltinFn::Date => {
            validate_enum_option(
                options,
                BuiltinOptionKey::Style,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::DateStyle,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::Length,
                &["short", "medium", "long"],
            )?;
        }
        BuiltinFn::Time => {
            validate_enum_option(
                options,
                BuiltinOptionKey::Style,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::TimeStyle,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::Precision,
                &["hour", "minute", "second"],
            )?;
        }
        BuiltinFn::DateTime => {
            validate_enum_option(
                options,
                BuiltinOptionKey::Style,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::DateStyle,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::TimeStyle,
                &["short", "medium", "long", "full"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::DateLength,
                &["short", "medium", "long"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::TimePrecision,
                &["hour", "minute", "second"],
            )?;
            validate_datetime_field_option_values(options)?;
        }
        BuiltinFn::Currency => {
            validate_enum_option(
                options,
                BuiltinOptionKey::CurrencyDisplay,
                &["narrowSymbol", "symbol", "name", "code", "never"],
            )?;
            validate_enum_option(
                options,
                BuiltinOptionKey::CurrencySign,
                &["accounting", "standard"],
            )?;
        }
        BuiltinFn::String
        | BuiltinFn::Percent
        | BuiltinFn::Offset
        | BuiltinFn::TestSelect
        | BuiltinFn::TestFunction
        | BuiltinFn::TestFormat => {}
    }
    Ok(())
}

fn validate_enum_option(
    options: &EffectiveOptions<'_>,
    key: BuiltinOptionKey,
    allowed: &[&str],
) -> Result<(), FormatError> {
    if key == BuiltinOptionKey::Select && options.has_runtime(key) {
        return Ok(());
    }
    let Some(value) = options.get(key) else {
        return Ok(());
    };
    if allowed.iter().any(|candidate| *candidate == value) {
        return Ok(());
    }
    Err(bad_option())
}

fn validate_datetime_field_option_values(
    options: &EffectiveOptions<'_>,
) -> Result<(), FormatError> {
    validate_enum_option(
        options,
        BuiltinOptionKey::Weekday,
        &["long", "short", "narrow"],
    )?;
    validate_enum_option(options, BuiltinOptionKey::Era, &["long", "short", "narrow"])?;
    validate_enum_option(options, BuiltinOptionKey::Year, &["numeric", "2-digit"])?;
    validate_enum_option(
        options,
        BuiltinOptionKey::Month,
        &["numeric", "2-digit", "long", "short", "narrow"],
    )?;
    for key in [
        BuiltinOptionKey::Day,
        BuiltinOptionKey::Hour,
        BuiltinOptionKey::Minute,
        BuiltinOptionKey::Second,
    ] {
        validate_enum_option(options, key, &["numeric", "2-digit"])?;
    }
    validate_enum_option(
        options,
        BuiltinOptionKey::FractionalSecondDigits,
        &["1", "2", "3"],
    )?;
    validate_enum_option(
        options,
        BuiltinOptionKey::HourCycle,
        &["h11", "h12", "h23", "h24"],
    )?;
    validate_enum_option(
        options,
        BuiltinOptionKey::TimeZoneName,
        &[
            "long",
            "short",
            "shortOffset",
            "longOffset",
            "shortGeneric",
            "longGeneric",
        ],
    )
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

fn numeric_operand(value: &Value, catalog: &Catalog) -> Result<f64, FormatError> {
    let value = numeric_source(value);
    match value {
        Value::Int(v) => exact_i64_to_f64(*v),
        Value::Float(v) => Ok(*v),
        Value::Number(number) => number.text().parse::<f64>().map_err(|_| bad_operand()),
        _ => value_text(catalog, value)
            .and_then(parse_number_literal)
            .ok_or_else(bad_operand),
    }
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

#[inline]
fn render_currency(
    value: &Value,
    catalog: &Catalog,
    locale: &Locale,
    cache: &mut Option<CachedCurrencyFormatter>,
    options: &EffectiveOptions<'_>,
    output: &mut impl PresentationOutput,
) -> Result<ResolvedCurrencyOptions, FormatError> {
    let (number, resolved) = resolve_currency(value, catalog, options)?;
    let formatter = cached_currency_formatter(locale, cache, &resolved)?;
    output.write(&formatter.format_fixed_decimal(&number));
    Ok(resolved)
}

fn resolve_currency<'a>(
    value: &'a Value,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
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
    let number: Cow<'a, Decimal> = match numeric_source(value) {
        Value::Number(number) => match &number.value {
            NumberValue::Integer(value) => Cow::Owned(Decimal::from(*value)),
            NumberValue::Decimal(value) => Cow::Borrowed(value.as_ref()),
            NumberValue::NonFinite(_) => return Err(bad_operand()),
        },
        value => match parse_number_value(value, catalog)? {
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
        },
    ))
}

fn cached_currency_formatter<'a>(
    locale: &Locale,
    cache: &'a mut Option<CachedCurrencyFormatter>,
    options: &ResolvedCurrencyOptions,
) -> Result<&'a CurrencyFormatter<DecimalFormatter>, FormatError> {
    if !cache.as_ref().is_some_and(|cached| {
        cached.currency == options.code
            && cached.display == options.display
            && cached.sign == options.sign
    }) {
        let usage = match options.sign {
            CurrencySign::Standard => CurrencyUsage::Standard,
            CurrencySign::Accounting => CurrencyUsage::Accounting,
        };
        let prefs = CurrencyFormatterPreferences::from(locale);
        let formatter_options = CurrencyFormatterOptions::from(usage);
        let formatter = match options.display {
            CurrencyDisplay::Symbol => {
                CurrencyFormatter::try_new_symbol(prefs, options.code, formatter_options)
            }
            CurrencyDisplay::NarrowSymbol => {
                CurrencyFormatter::try_new_symbol_narrow(prefs, options.code, formatter_options)
            }
            CurrencyDisplay::Code => {
                CurrencyFormatter::try_new_code(prefs, options.code, formatter_options)
            }
            CurrencyDisplay::Name => CurrencyFormatter::try_new_name(prefs, options.code),
            CurrencyDisplay::Never => {
                CurrencyFormatter::try_new_no_currency(prefs, options.code, formatter_options)
            }
        }
        .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
        *cache = Some(CachedCurrencyFormatter {
            currency: options.code,
            display: options.display,
            sign: options.sign,
            formatter,
        });
    }
    Ok(&cache
        .as_ref()
        .expect("currency formatter initialized")
        .formatter)
}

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

fn currency_parts<'a>(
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

fn push_owned_field(
    fields: &mut Vec<FormatField<'static>>,
    kind: FormatFieldKind<'static>,
    value: &str,
) {
    if value.is_empty() {
        return;
    }
    if let Some(last) = fields.last_mut()
        && last.kind == kind
    {
        last.value.to_mut().push_str(value);
    } else {
        fields.push(FormatField {
            kind,
            value: Cow::Owned(value.to_string()),
        });
    }
}

fn numeric_source(mut value: &Value) -> &Value {
    while let Value::Formatted(formatted) = value {
        value = &formatted.source;
    }
    value
}

fn resolve_offset(
    value: &Value,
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

fn format_test_select(
    value: &Value,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
    selecting: bool,
) -> Result<String, FormatError> {
    if selecting
        && options
            .get(BuiltinOptionKey::Fails)
            .is_some_and(|it| it == "select")
    {
        return Err(implementation_failure(ImplementationFailure::TestSelect));
    }
    // Preserve only an explicitly resolved test-select value. Raw strings
    // still follow the ordinary numeric conversion path below.
    if options.get(BuiltinOptionKey::DecimalPlaces).is_none()
        && let Value::ResolvedSelect(value) = value
    {
        return Ok(value.text().to_string());
    }
    let number = numeric_operand(value, catalog)?;
    if let Some(raw) = options.get(BuiltinOptionKey::DecimalPlaces) {
        let dp = raw.parse::<usize>().map_err(|_| bad_option())?;
        if dp > 3 {
            return Err(bad_option());
        }
        Ok(format!("{number:.dp$}"))
    } else {
        Ok(number.to_string())
    }
}

fn format_test_function(
    value: &Value,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
) -> Result<Value, FormatError> {
    if options
        .get(BuiltinOptionKey::Fails)
        .is_some_and(|it| it == "format")
    {
        if numeric_operand(value, catalog).is_ok() {
            return Err(bad_option());
        }
        return Err(bad_operand());
    }
    Ok(Value::Str(plain_text(catalog, value).into_owned()))
}

#[derive(Debug)]
struct EffectiveOptions<'a> {
    values: [Option<&'a Value>; BUILTIN_OPTION_KEY_COUNT],
    runtime_options: FunctionOptions<'a>,
    has_invalid_runtime_key: bool,
    catalog: &'a Catalog,
    option_keys_by_str_id: &'a BTreeMap<u32, BuiltinOptionKey>,
}

impl<'a> EffectiveOptions<'a> {
    fn has_runtime(&self, key: BuiltinOptionKey) -> bool {
        if !self.runtime_options.has_raw_options() {
            return false;
        }
        self.option_keys_by_str_id
            .iter()
            .any(|(id, candidate)| *candidate == key && self.runtime_options.was_dynamic(*id))
    }

    fn new(
        entry: &BuiltinEntry,
        runtime: FunctionOptions<'a>,
        catalog: &'a Catalog,
        index: &'a BuiltinHostCatalogIndex,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Self {
        let base = &index.static_options[entry.options.clone()];
        let option_keys_by_str_id = &index.option_keys_by_str_id;
        // Overlay runtime values on the static ones. The last occurrence of
        // a normalized key wins, including keys containing bidi controls.
        let mut values = [None; BUILTIN_OPTION_KEY_COUNT];
        for option in base {
            values[option.key as usize] = Some(&option.value);
        }
        let mut has_invalid_runtime_key = false;
        for (key_id, value) in runtime.iter() {
            if catalog.pool_string_opt(key_id).is_none() {
                has_invalid_runtime_key = true;
                continue;
            }
            let Some(runtime_key) = option_keys_by_str_id.get(&key_id) else {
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
            values[*runtime_key as usize] = Some(value);
        }
        Self {
            values,
            runtime_options: runtime,
            has_invalid_runtime_key,
            catalog,
            option_keys_by_str_id,
        }
    }

    fn validate_and_resolve_direction(
        &self,
        entry: &BuiltinEntry,
        operand: &Value,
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

    fn get(&self, key: BuiltinOptionKey) -> Option<Cow<'a, str>> {
        let value = self.values[key as usize]?;
        Some(match value {
            Value::StrRef(id) => Cow::Borrowed(self.catalog.pool_string_opt(*id)?),
            Value::LitRef { off, len } => Cow::Borrowed(self.catalog.literal_opt(*off, *len)?),
            _ => plain_text(self.catalog, value),
        })
    }
}

/// TR35 §15: dateStyle/timeStyle and field options (year, month, etc.) are
/// mutually exclusive for :datetime. Supplying both is a bad-option error.
fn validate_datetime_style_field_exclusivity(
    options: &EffectiveOptions<'_>,
) -> Result<(), FormatError> {
    let has_style = options.get(BuiltinOptionKey::DateStyle).is_some()
        || options.get(BuiltinOptionKey::TimeStyle).is_some();
    let has_field = options.get(BuiltinOptionKey::Year).is_some()
        || options.get(BuiltinOptionKey::Month).is_some()
        || options.get(BuiltinOptionKey::Day).is_some()
        || options.get(BuiltinOptionKey::Hour).is_some()
        || options.get(BuiltinOptionKey::Minute).is_some()
        || options.get(BuiltinOptionKey::Second).is_some()
        || options.get(BuiltinOptionKey::Weekday).is_some()
        || options.get(BuiltinOptionKey::Era).is_some()
        || options.get(BuiltinOptionKey::TimeZoneName).is_some()
        || options
            .get(BuiltinOptionKey::FractionalSecondDigits)
            .is_some()
        || options.get(BuiltinOptionKey::HourCycle).is_some();
    if has_style && has_field {
        return Err(bad_option());
    }
    Ok(())
}

fn has_datetime_field_options(options: &EffectiveOptions<'_>) -> bool {
    [
        BuiltinOptionKey::Year,
        BuiltinOptionKey::Month,
        BuiltinOptionKey::Day,
        BuiltinOptionKey::Hour,
        BuiltinOptionKey::Minute,
        BuiltinOptionKey::Second,
        BuiltinOptionKey::Weekday,
        BuiltinOptionKey::Era,
        BuiltinOptionKey::FractionalSecondDigits,
        BuiltinOptionKey::HourCycle,
        BuiltinOptionKey::TimeZoneName,
    ]
    .into_iter()
    .any(|key| options.get(key).is_some())
}

fn resolve_datetime_field_set(
    options: &EffectiveOptions<'_>,
) -> Result<(CompositeFieldSet, Option<HourCycle>), FormatError> {
    let year = options.get(BuiltinOptionKey::Year);
    let month = options.get(BuiltinOptionKey::Month);
    let day = options.get(BuiltinOptionKey::Day);
    let weekday = options.get(BuiltinOptionKey::Weekday);
    let era = options.get(BuiltinOptionKey::Era);
    let hour = options.get(BuiltinOptionKey::Hour);
    let minute = options.get(BuiltinOptionKey::Minute);
    let second = options.get(BuiltinOptionKey::Second);
    let date_fields = match (
        year.is_some(),
        month.is_some(),
        day.is_some(),
        weekday.is_some(),
    ) {
        (false, false, false, false) => None,
        (false, false, true, false) => Some(DateFields::D),
        (false, true, true, false) => Some(DateFields::MD),
        (true, true, true, false) => Some(DateFields::YMD),
        (false, false, true, true) => Some(DateFields::DE),
        (false, true, true, true) => Some(DateFields::MDE),
        (true, true, true, true) => Some(DateFields::YMDE),
        (false, false, false, true) => Some(DateFields::E),
        (false, true, false, false) => Some(DateFields::M),
        (true, true, false, false) => Some(DateFields::YM),
        (true, false, false, false) => Some(DateFields::Y),
        _ => {
            return Err(unsupported_operation(
                UnsupportedOperation::DateTimeFormattingForLocale,
            ));
        }
    };

    if era.is_some() && year.is_none() {
        return Err(unsupported_operation(
            UnsupportedOperation::DateTimeFormattingForLocale,
        ));
    }

    let fractional_digits = match options
        .get(BuiltinOptionKey::FractionalSecondDigits)
        .as_deref()
    {
        None => None,
        Some("1") => Some(SubsecondDigits::S1),
        Some("2") => Some(SubsecondDigits::S2),
        Some("3") => Some(SubsecondDigits::S3),
        Some(_) => return Err(bad_option()),
    };
    let time_precision = if let Some(digits) = fractional_digits {
        Some(TimePrecision::Subsecond(digits))
    } else if second.is_some() {
        Some(TimePrecision::Second)
    } else if minute.is_some() {
        Some(TimePrecision::Minute)
    } else if hour.is_some() {
        Some(TimePrecision::Hour)
    } else {
        None
    };

    if date_fields.is_none()
        && time_precision.is_none()
        && options.get(BuiltinOptionKey::TimeZoneName).is_none()
    {
        return Err(bad_option());
    }

    let requested_values = [
        year.as_deref(),
        month.as_deref(),
        day.as_deref(),
        weekday.as_deref(),
        era.as_deref(),
        hour.as_deref(),
        minute.as_deref(),
        second.as_deref(),
    ];
    let length = if requested_values.contains(&Some("long")) {
        Length::Long
    } else if requested_values.contains(&Some("short")) {
        Length::Medium
    } else {
        Length::Short
    };
    let alignment = requested_values
        .contains(&Some("2-digit"))
        .then_some(Alignment::Column);
    let year_style = if era.is_some() {
        Some(YearStyle::WithEra)
    } else if year.as_deref() == Some("numeric") {
        Some(YearStyle::Full)
    } else {
        None
    };
    let hour_cycle = match options.get(BuiltinOptionKey::HourCycle).as_deref() {
        None => None,
        Some("h11") => Some(HourCycle::H11),
        Some("h12") => Some(HourCycle::H12),
        Some("h23") => Some(HourCycle::H23),
        Some("h24") => {
            return Err(unsupported_operation(
                UnsupportedOperation::DateTimeFormattingForLocale,
            ));
        }
        Some(_) => return Err(bad_option()),
    };
    let zone_style = match options.get(BuiltinOptionKey::TimeZoneName).as_deref() {
        None => None,
        Some("long") => Some(ZoneStyle::SpecificLong),
        Some("short") => Some(ZoneStyle::SpecificShort),
        Some("shortOffset") => Some(ZoneStyle::LocalizedOffsetShort),
        Some("longOffset") => Some(ZoneStyle::LocalizedOffsetLong),
        Some("shortGeneric") => Some(ZoneStyle::GenericShort),
        Some("longGeneric") => Some(ZoneStyle::GenericLong),
        Some(_) => return Err(bad_option()),
    };

    let mut builder = FieldSetBuilder::new();
    builder.date_fields = date_fields;
    builder.time_precision = time_precision;
    builder.length = Some(length);
    builder.alignment = alignment;
    builder.year_style = year_style;
    builder.zone_style = zone_style;
    let field_set = builder
        .build_composite()
        .map_err(|_| unsupported_operation(UnsupportedOperation::DateTimeFormattingForLocale))?;
    Ok((field_set, hour_cycle))
}

fn resolve_temporal_operand(
    function: BuiltinFn,
    value: &Value,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
) -> Result<(DateTime<Iso>, UtcOffset), FormatError> {
    if function == BuiltinFn::DateTime {
        validate_datetime_style_field_exclusivity(options)?;
    }
    if let Value::Formatted(value) = value
        && let ResolvedPresentation::DateTime { operand, .. } = value.presentation
    {
        return Ok(operand);
    }
    parse_iso_datetime(value_text(catalog, value).ok_or_else(bad_operand)?)
}

/// Parses a complete date or local timestamp with an optional UTC offset.
fn parse_iso_datetime(text: &str) -> Result<(DateTime<Iso>, UtcOffset), FormatError> {
    let (date, time) = text
        .split_once('T')
        .map_or((text, None), |(date, time)| (date, Some(time)));
    let (year, month_day) = date.split_once('-').ok_or_else(bad_operand)?;
    let (month, day) = month_day.split_once('-').ok_or_else(bad_operand)?;
    let date = Date::try_new_iso(
        parse_iso_component(year, 4)?,
        parse_iso_component(month, 2)?,
        parse_iso_component(day, 2)?,
    )
    .map_err(|_| bad_operand())?;

    let Some(time) = time else {
        return Ok((
            DateTime {
                date,
                time: Time::start_of_day(),
            },
            UtcOffset::zero(),
        ));
    };
    let (time, offset) = match time.find(['+', '-', 'Z']) {
        Some(position) => {
            let (time, offset) = time.split_at(position);
            if !matches!(offset.as_bytes(), [b'Z'] | [b'+' | b'-', _, _, b':', _, _]) {
                return Err(bad_operand());
            }
            let offset = UtcOffset::try_from_str(offset).map_err(|_| bad_operand())?;
            (time, offset)
        }
        None => (time, UtcOffset::zero()),
    };

    let (hour, minute_second) = time.split_once(':').ok_or_else(bad_operand)?;
    let (minute, second) = minute_second
        .split_once(':')
        .map_or((minute_second, None), |(minute, second)| {
            (minute, Some(second))
        });
    let (second, nanosecond) = second.map_or(Ok((0, 0)), parse_seconds_component)?;
    let time = Time::try_new(
        parse_iso_component(hour, 2)?,
        parse_iso_component(minute, 2)?,
        second,
        nanosecond,
    )
    .map_err(|_| bad_operand())?;
    Ok((DateTime { date, time }, offset))
}

fn parse_iso_component<T: FromStr>(value: &str, width: usize) -> Result<T, FormatError> {
    if value.len() != width || !value.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err(bad_operand());
    }
    value.parse().map_err(|_| bad_operand())
}

fn parse_seconds_component(value: &str) -> Result<(u8, u32), FormatError> {
    let (seconds, fraction) = match value.split_once('.') {
        Some((_, "")) => return Err(bad_operand()),
        Some(parts) => parts,
        None => (value, ""),
    };
    let second = parse_iso_component(seconds, 2)?;
    if !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return Err(bad_operand());
    }
    let mut nanosecond = 0;
    let mut digits = 0;
    for digit in fraction.bytes().take(9) {
        nanosecond = nanosecond * 10 + u32::from(digit - b'0');
        digits += 1;
    }
    for _ in digits..9 {
        nanosecond *= 10;
    }
    Ok((second, nanosecond))
}

/// Resolve the date length, defaulting to `medium`.
fn resolve_date_style(options: &EffectiveOptions<'_>, datetime: bool) -> Length {
    let current_key = if datetime {
        BuiltinOptionKey::DateLength
    } else {
        BuiltinOptionKey::Length
    };
    let style_str = options
        .get(current_key)
        .or_else(|| options.get(BuiltinOptionKey::DateStyle))
        .or_else(|| options.get(BuiltinOptionKey::Style));
    match style_str.as_deref() {
        Some("short") => Length::Short,
        Some("long") | Some("full") => Length::Long,
        _ => Length::Medium,
    }
}

#[derive(Clone, Copy)]
enum TimePrecisionBucket {
    Hour,
    Minute,
    Second,
}

/// Resolve the current precision option, accepting the former style aliases.
fn resolve_time_precision(options: &EffectiveOptions<'_>, datetime: bool) -> TimePrecisionBucket {
    let current_key = if datetime {
        BuiltinOptionKey::TimePrecision
    } else {
        BuiltinOptionKey::Precision
    };
    let precision = options.get(current_key);
    match precision.as_deref() {
        Some("hour") => return TimePrecisionBucket::Hour,
        Some("second") => return TimePrecisionBucket::Second,
        Some("minute") => return TimePrecisionBucket::Minute,
        _ => {}
    }

    let former_style = options
        .get(BuiltinOptionKey::TimeStyle)
        .or_else(|| options.get(BuiltinOptionKey::Style));
    match former_style.as_deref() {
        Some("medium" | "long" | "full") => TimePrecisionBucket::Second,
        _ => TimePrecisionBucket::Minute,
    }
}

impl DateFormatterCache {
    fn slot_mut(&mut self, style: Length) -> &mut Option<DateTimeFormatter<fieldsets::YMD>> {
        match style_bucket(style) {
            StyleBucket::Short => &mut self.short,
            StyleBucket::Medium => &mut self.medium,
            StyleBucket::Long => &mut self.long,
        }
    }
}

impl TimeFormatterCache {
    fn slot_mut(
        &mut self,
        precision: TimePrecisionBucket,
    ) -> &mut Option<NoCalendarFormatter<fieldsets::T>> {
        match precision {
            TimePrecisionBucket::Hour => &mut self.hour,
            TimePrecisionBucket::Minute => &mut self.minute,
            TimePrecisionBucket::Second => &mut self.second,
        }
    }
}

impl DateTimeFormatterCache {
    fn slot_mut(
        &mut self,
        date_style: Length,
        time_precision: TimePrecisionBucket,
    ) -> &mut Option<DateTimeFormatter<fieldsets::YMDT>> {
        let time_slots = match style_bucket(date_style) {
            StyleBucket::Short => &mut self.short,
            StyleBucket::Medium => &mut self.medium,
            StyleBucket::Long => &mut self.long,
        };
        match time_precision {
            TimePrecisionBucket::Hour => &mut time_slots.hour,
            TimePrecisionBucket::Minute => &mut time_slots.minute,
            TimePrecisionBucket::Second => &mut time_slots.second,
        }
    }
}

struct DateTimeOutput {
    text: String,
    parts: Vec<DateTimePart>,
    field_capacity: Option<usize>,
}

impl DateTimeOutput {
    fn new(function: BuiltinFn, structured: bool) -> Self {
        // Reserve for a typical year, month and day or hour and minute.
        // Wait until ICU writes so invalid operands allocate no field storage.
        let field_capacity = structured.then_some(match function {
            BuiltinFn::Date => 3,
            BuiltinFn::Time => 2,
            _ => 6,
        });
        Self {
            text: String::new(),
            parts: Vec::new(),
            field_capacity,
        }
    }
}

impl PresentationOutput for DateTimeOutput {
    fn write(&mut self, value: &impl Writeable) {
        if let Some(capacity) = self.field_capacity {
            self.parts.reserve_exact(capacity);
            value
                .write_to_parts(&mut PartCollector::new(PartCategory::DateTime, self))
                .expect("writing to String cannot fail");
        } else {
            self.text.write(value);
        }
    }
}

impl FieldWriter for &mut DateTimeOutput {
    fn push_field(&mut self, kind: FormatFieldKind<'static>, value: &str) -> fmt::Result {
        let start = self.text.len();
        self.text.push_str(value);
        if !value.is_empty() && kind != FormatFieldKind::LITERAL {
            let end = self.text.len();
            if let Some(last) = self.parts.last_mut()
                && last.kind == kind
                && last.range.end == start
            {
                last.range.end = end;
            } else {
                self.parts.push(DateTimePart {
                    kind,
                    range: start..end,
                });
            }
        }
        Ok(())
    }
}

fn render_temporal(
    function: BuiltinFn,
    (datetime, offset): (DateTime<Iso>, UtcOffset),
    options: &EffectiveOptions<'_>,
    locale: &Locale,
    cache: &mut IcuFormatterCache,
    output: &mut impl PresentationOutput,
) -> Result<(), FormatError> {
    let (field_set, hour_cycle) = match function {
        BuiltinFn::Date => {
            let length = resolve_date_style(options, false);
            let fields = match options.get(BuiltinOptionKey::Fields).as_deref() {
                None | Some("year-month-day") => {
                    let formatter = cached_date_formatter(locale, &mut cache.date, length)?;
                    output.write(&formatter.format(&datetime.date));
                    return Ok(());
                }
                Some("weekday") => DateFieldSet::E(fieldsets::E::for_length(length)),
                Some("day-weekday") => DateFieldSet::DE(fieldsets::DE::for_length(length)),
                Some("month-day") => DateFieldSet::MD(fieldsets::MD::for_length(length)),
                Some("month-day-weekday") => DateFieldSet::MDE(fieldsets::MDE::for_length(length)),
                Some("year-month-day-weekday") => {
                    DateFieldSet::YMDE(fieldsets::YMDE::for_length(length))
                }
                Some(_) => return Err(bad_option()),
            };
            (CompositeFieldSet::Date(fields), None)
        }
        BuiltinFn::Time => {
            let precision = resolve_time_precision(options, false);
            let formatter = cached_time_formatter(locale, &mut cache.time, precision)?;
            output.write(&formatter.format(&datetime.time));
            return Ok(());
        }
        BuiltinFn::DateTime if has_datetime_field_options(options) => {
            resolve_datetime_field_set(options)?
        }
        BuiltinFn::DateTime => {
            let style = resolve_date_style(options, true);
            let precision = resolve_time_precision(options, true);
            let formatter =
                cached_datetime_formatter(locale, &mut cache.datetime, style, precision)?;
            output.write(&formatter.format(&datetime));
            return Ok(());
        }
        _ => unreachable!("date or time built-in"),
    };
    let formatter =
        cached_datetime_fields_formatter(locale, &mut cache.datetime, field_set, hour_cycle)?;
    let zone = TimeZone::UNKNOWN
        .with_offset(Some(offset))
        .at_date_time(datetime);
    output.write(&formatter.format(&ZonedDateTime {
        date: datetime.date,
        time: datetime.time,
        zone,
    }));
    Ok(())
}

fn cached_date_formatter<'a>(
    locale: &Locale,
    cache: &'a mut DateFormatterCache,
    style: Length,
) -> Result<&'a DateTimeFormatter<fieldsets::YMD>, FormatError> {
    let slot = cache.slot_mut(style);
    if slot.is_none() {
        *slot = Some(
            DateTimeFormatter::try_new(locale.clone().into(), date_field_set(style)).map_err(
                |_| unsupported_operation(UnsupportedOperation::DateFormattingForLocale),
            )?,
        );
    }
    Ok(slot.as_ref().expect("date formatter initialized"))
}

fn cached_time_formatter<'a>(
    locale: &Locale,
    cache: &'a mut TimeFormatterCache,
    precision: TimePrecisionBucket,
) -> Result<&'a NoCalendarFormatter<fieldsets::T>, FormatError> {
    let slot = cache.slot_mut(precision);
    if slot.is_none() {
        *slot = Some(
            NoCalendarFormatter::try_new(locale.clone().into(), time_field_set(precision))
                .map_err(|_| {
                    unsupported_operation(UnsupportedOperation::TimeFormattingForLocale)
                })?,
        );
    }
    Ok(slot.as_ref().expect("time formatter initialized"))
}

fn cached_datetime_formatter<'a>(
    locale: &Locale,
    cache: &'a mut DateTimeFormatterCache,
    date_style: Length,
    time_precision: TimePrecisionBucket,
) -> Result<&'a DateTimeFormatter<fieldsets::YMDT>, FormatError> {
    let slot = cache.slot_mut(date_style, time_precision);
    if slot.is_none() {
        *slot = Some(
            DateTimeFormatter::try_new(
                locale.clone().into(),
                datetime_field_set(date_style, time_precision),
            )
            .map_err(|_| {
                unsupported_operation(UnsupportedOperation::DateTimeFormattingForLocale)
            })?,
        );
    }
    Ok(slot.as_ref().expect("datetime formatter initialized"))
}

fn cached_datetime_fields_formatter<'a>(
    locale: &Locale,
    cache: &'a mut DateTimeFormatterCache,
    field_set: CompositeFieldSet,
    hour_cycle: Option<HourCycle>,
) -> Result<&'a DateTimeFormatter<CompositeFieldSet>, FormatError> {
    if !cache
        .fields
        .as_ref()
        .is_some_and(|cached| cached.field_set == field_set && cached.hour_cycle == hour_cycle)
    {
        let mut preferences = DateTimeFormatterPreferences::from(locale);
        preferences.hour_cycle = hour_cycle;
        let formatter = DateTimeFormatter::try_new(preferences, field_set).map_err(|_| {
            unsupported_operation(UnsupportedOperation::DateTimeFormattingForLocale)
        })?;
        cache.fields = Some(CachedFieldDateTimeFormatter {
            field_set,
            hour_cycle,
            formatter,
        });
    }
    Ok(&cache
        .fields
        .as_ref()
        .expect("datetime field formatter initialized")
        .formatter)
}

#[derive(Clone, Copy)]
enum StyleBucket {
    Short,
    Medium,
    Long,
}

fn style_bucket(style: Length) -> StyleBucket {
    match style {
        Length::Short => StyleBucket::Short,
        Length::Long => StyleBucket::Long,
        _ => StyleBucket::Medium,
    }
}

fn date_field_set(style: Length) -> fieldsets::YMD {
    match style_bucket(style) {
        StyleBucket::Short => fieldsets::YMD::short(),
        StyleBucket::Medium => fieldsets::YMD::medium(),
        StyleBucket::Long => fieldsets::YMD::long(),
    }
}

fn icu_time_precision(precision: TimePrecisionBucket) -> TimePrecision {
    match precision {
        TimePrecisionBucket::Hour => TimePrecision::Hour,
        TimePrecisionBucket::Minute => TimePrecision::Minute,
        TimePrecisionBucket::Second => TimePrecision::Second,
    }
}

fn time_field_set(precision: TimePrecisionBucket) -> fieldsets::T {
    fieldsets::T::short().with_time_precision(icu_time_precision(precision))
}

fn datetime_field_set(date_style: Length, time_precision: TimePrecisionBucket) -> fieldsets::YMDT {
    date_field_set(date_style).with_time(icu_time_precision(time_precision))
}

fn exact_i64_to_f64(value: i64) -> Result<f64, FormatError> {
    // Math-heavy builtin paths still use f64 internally. Reject integers that
    // would lose precision instead of silently rounding through the cast.
    if value.unsigned_abs() <= MAX_EXACT_I64_IN_F64 as u64 {
        Ok(value as f64)
    } else {
        Err(bad_operand())
    }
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
    use crate::runtime::{
        catalog::{FuncEntry, MessageEntry, build_catalog_with_funcs},
        vm,
    };
    use alloc::{boxed::Box, collections::BTreeSet};
    use core::ops::{Deref, DerefMut};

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
        kind: Option<FormattedValueKind>,
        locale: Option<String>,
        borrowed_locale: bool,
        value: String,
        fields: Vec<(String, String)>,
    }

    impl FormatSink for StructuredSink {
        fn wants_structured_output(&self) -> bool {
            true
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
        catalog: &'static Catalog,
        index: BuiltinHostCatalogIndex,
        host: BuiltinHost,
    }

    impl TestBuiltinHost {
        fn call(
            &mut self,
            fn_id: u16,
            args: &[Value],
            opts: FunctionOptions<'_>,
        ) -> Result<Value, HostCallError> {
            Host::call(
                &mut self.host,
                self.catalog,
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
            args: &[Value],
            opts: FunctionOptions<'_>,
        ) -> Result<Value, HostCallError> {
            Host::call_select(
                &mut self.host,
                self.catalog,
                &self.index,
                fn_id,
                args,
                opts,
                &mut |_| {},
            )
        }

        fn project_select(&mut self, fn_id: u16, value: &Value) -> Result<Value, HostCallError> {
            Host::project_select(
                &mut self.host,
                self.catalog,
                &self.index,
                fn_id,
                value,
                &mut |_| {},
            )
        }

        fn structured(&mut self, value: &Value) -> StructuredSink {
            let mut sink = StructuredSink::default();
            assert!(Host::format_default_to(
                &mut self.host,
                self.catalog,
                &self.index,
                value,
                &mut sink,
            ));
            sink
        }
    }

    impl Deref for TestBuiltinHost {
        type Target = BuiltinHost;

        fn deref(&self) -> &Self::Target {
            &self.host
        }
    }

    impl DerefMut for TestBuiltinHost {
        fn deref_mut(&mut self) -> &mut Self::Target {
            &mut self.host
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
            &[vm::Opcode::Halt as u8],
            &func_entries,
        );
        let boxed_catalog = Box::new(Catalog::from_bytes(&bytes).expect("valid catalog"));
        let catalog: &'static Catalog = Box::leak(boxed_catalog);
        let locale = Locale::from_str("en-US").expect("locale");
        let mut host = BuiltinHost::new(&locale).expect("host");
        let index = host.index(catalog).expect("index");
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

    fn assert_selector_result(catalog: &Catalog, result: Value, expected: &str) {
        match result {
            Value::StrRef(id) => {
                let value = catalog.string(id).expect("category in pool");
                assert_eq!(value, expected);
            }
            Value::Str(value) => assert_eq!(value, expected),
            other => panic!("unexpected selector result: {other:?}"),
        }
    }

    fn assert_number_rendered(host: &mut TestBuiltinHost, value: Value, expected: &str) {
        assert!(
            matches!(value, Value::Number(_)),
            "expected resolved number"
        );
        let rendered = host
            .host
            .format_default(host.catalog, &host.index, &value)
            .expect("resolved number renders");
        assert_eq!(rendered, expected);
    }

    fn assert_string_resolved(value: Value, expected_text: &str) {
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
                host.catalog,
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
                    .format_default(host.catalog, &host.index, &resolved)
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
                    host.catalog,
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
                        .format_default(host.catalog, &host.index, &resolved)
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
        let input = [Value::Str("2024-05-01".to_string())];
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
            assert_eq!(plain_text(host.catalog, &value), expected, "id={id}");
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
    fn reused_dates_keep_their_fields_and_original_time() {
        let catalog = Catalog::compile_str(
            ".local $d = {|2026-11-04T12:34:56| :date} {{{$d} / {$d :time} / {$d}}}",
        )
        .unwrap();
        let host = BuiltinHost::new(&"en".parse().unwrap()).unwrap();
        let mut formatter = crate::runtime::Formatter::new(&catalog, host).unwrap();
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
            let args = [Value::Str(input.to_string())];
            let mut direct = String::new();
            let result = Host::call_to(
                &mut host.host,
                host.catalog,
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
                    .format_default(host.catalog, &host.index, &resolved)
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
                            host.catalog,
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
                            .format_default(host.catalog, &host.index, &resolved)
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
    fn test_select_preserves_only_explicitly_resolved_precision() {
        let mut host = builtin_host(&["test:select decimalPlaces=1", "test:select"]);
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
            .call(
                1,
                &[Value::Str("1.0".to_string())],
                FunctionOptions::new(&[]),
            )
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
                &[Value::Str("2006-01-02T15:04:06".to_string())],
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
                .format_default(host.catalog, &host.index, &Value::Number(number)),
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
            host.catalog,
            &host.index,
            0,
            &[Value::Int(1)],
            FunctionOptions::new(&[(select_id, Value::Str("exact".to_string()))]),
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
            host.catalog,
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
            host.catalog,
            &host.index,
            0,
            &[Value::Int(1)],
            FunctionOptions::new(&[(select_id, Value::Str("exact".to_string()))]),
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
        assert_selector_result(host.catalog, selected, "one");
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
            .call(
                0,
                &[Value::Str("4.2".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");
        assert_number_rendered(&mut host, out, "4.20");
    }

    #[test]
    fn builtin_host_rejects_bad_minimum_fraction_digits() {
        for function in [
            "number minimumFractionDigits=foo",
            "integer minimumFractionDigits=foo",
        ] {
            let mut host = builtin_host(&[function]);
            let err = host
                .call(
                    0,
                    &[Value::Str("4.2".to_string())],
                    FunctionOptions::new(&[]),
                )
                .expect_err("must fail");
            assert_function_error(err, MessageFunctionError::BadOption);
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
        assert_eq!(number_text(&number.value), "100000000000000000000000");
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
            emit_resolved_number(&locale, &mut cache, &number, |text, fields| {
                assert_eq!(text, expected);
                assert_eq!(
                    fields
                        .iter()
                        .map(|field| field.value.as_ref())
                        .collect::<String>(),
                    text
                );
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
    fn builtin_host_rejects_out_of_range_digit_options() {
        let mut host = builtin_host(&["number minimumFractionDigits=21"]);
        let err = host
            .call(0, &[Value::Float(4.2)], FunctionOptions::new(&[]))
            .expect_err("must fail");
        assert_function_error(err, MessageFunctionError::BadOption);

        let mut host = builtin_host(&["number minimumIntegerDigits=22"]);
        let err = host
            .call(0, &[Value::Int(42)], FunctionOptions::new(&[]))
            .expect_err("must fail");
        assert_function_error(err, MessageFunctionError::BadOption);
    }

    #[test]
    fn builtin_host_rejects_minimum_fraction_digits_greater_than_maximum() {
        let mut host = builtin_host(&["number minimumFractionDigits=3 maximumFractionDigits=2"]);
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
            .call(
                0,
                &[Value::Str("-0".to_string())],
                FunctionOptions::new(&[]),
            )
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
                FunctionOptions::new(&[(mfd_str_id, Value::Str("3".to_string()))]),
            )
            .expect("formatted");
        assert_number_rendered(&mut host, out, "4.200");
    }

    #[test]
    fn unknown_runtime_option_key_is_ignored() {
        let mut host =
            builtin_host_with_funcs(&["number minimumFractionDigits=2"], &["mystery", "7"]);
        let mystery_str_id = host.catalog.string_id("mystery").expect("mystery in pool");
        let out = host
            .call(
                0,
                &[Value::Float(4.2)],
                FunctionOptions::new(&[(mystery_str_id, Value::Str("7".to_string()))]),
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
                FunctionOptions::new(&[(99, Value::Str("3".to_string()))]),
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
                .call(
                    0,
                    &[Value::Str(input.to_string())],
                    FunctionOptions::new(&[]),
                )
                .expect("formatted");
            assert_string_resolved(out, input);
        }
    }

    #[test]
    fn string_u_dir_ignores_bidi_controls_in_option_value() {
        let mut host = builtin_host(&["string u:dir=|\u{2067}rtl\u{2069}|"]);
        let out = host
            .call(
                0,
                &[Value::Str("abc".to_string())],
                FunctionOptions::new(&[]),
            )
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
                host.catalog,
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
                    .format_default(host.catalog, &host.index, &value)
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
                    .format_default_to(host.catalog, &host.index, &value, &mut plain)
            );
            assert_eq!(plain, expected);
            assert_eq!(host.structured(&value).value, expected);
            assert_eq!(
                host.host
                    .format_default(host.catalog, &host.index, &value)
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
        assert_selector_result(host.catalog, one_category, "one");
        assert_selector_result(host.catalog, other_category, "other");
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
        assert_selector_result(host.catalog, two_category, "two");
        assert_number_rendered(&mut host, one, "1");
        assert_number_rendered(&mut host, two, "2");
        assert_number_rendered(&mut host, few, "3");
        assert_number_rendered(&mut host, other, "11");
    }

    #[test]
    fn number_call_select_static_plural_returns_pool_ref() {
        let mut host = builtin_host(&["number select=plural"]);
        let out = host
            .call_select(0, &[Value::Int(1)], FunctionOptions::new(&[]))
            .expect("formatted");
        assert_selector_result(host.catalog, out, "one");
    }

    #[test]
    fn integer_call_select_resolves_string_operand_before_projection() {
        let mut host = builtin_host(&["integer"]);
        let out = host
            .call_select(
                0,
                &[Value::Str("1.5".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("selected");
        assert_selector_result(host.catalog, out, "one");
    }

    #[test]
    fn offset_call_select_applies_adjustment_before_projection() {
        let mut host = builtin_host(&["offset add=1"]);
        let out = host
            .call_select(0, &[Value::Str("0".to_string())], FunctionOptions::new(&[]))
            .expect("selected");
        assert_selector_result(host.catalog, out, "one");

        let decimal = Decimal::from_str("0.0").expect("decimal");
        let out = host
            .call_select(0, &[Value::from(decimal)], FunctionOptions::new(&[]))
            .expect("selected");
        assert_selector_result(host.catalog, out, "one");
    }

    #[test]
    fn number_call_select_runtime_override_still_uses_dynamic_select() {
        let mut host = builtin_host_with_funcs(&["number select=plural"], &["select", "ordinal"]);
        let select_id = host.catalog.string_id("select").expect("select in pool");
        let mut errors = Vec::new();
        let out = Host::call_select(
            &mut host.host,
            host.catalog,
            &host.index,
            0,
            &[Value::Int(2)],
            FunctionOptions::new(&[(select_id, Value::Str("ordinal".to_string()))]),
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
            host.catalog,
            &host.index,
            0,
            &[Value::Int(1)],
            FunctionOptions::new(&[(select_id, Value::Str("bogus".to_string()))]),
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
        assert_selector_result(host.catalog, out, "other");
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
                        .format_default(host.catalog, &host.index, &value)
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
        assert!(currency_host.icu_formatters.currency.is_none());
        let _ = currency_host
            .call(0, &[Value::Int(42)], FunctionOptions::new(&[]))
            .expect("formatted");
        assert!(currency_host.icu_formatters.currency.is_some());

        let mut date_host = builtin_host(&["date style=short"]);
        assert!(date_host.icu_formatters.date.short.is_none());
        let _ = date_host
            .call(
                0,
                &[Value::Str("2024-05-01".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");
        assert!(date_host.icu_formatters.date.short.is_some());

        let mut time_host = builtin_host(&["time style=short"]);
        assert!(time_host.icu_formatters.time.minute.is_none());
        let _ = time_host
            .call(
                0,
                &[Value::Str("2024-05-01T14:30:00".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");
        assert!(time_host.icu_formatters.time.minute.is_some());

        let mut datetime_host = builtin_host(&["datetime"]);
        assert!(
            datetime_host
                .icu_formatters
                .datetime
                .medium
                .minute
                .is_none()
        );
        let _ = datetime_host
            .call(
                0,
                &[Value::Str("2024-05-01T14:30:00".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");
        assert!(
            datetime_host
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
                &[Value::Str(
                    "99999999999999999999999999999999999999999".to_string(),
                )],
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
                &[Value::Str("2024-05-01T14:30:45".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");

        let mut long_host = builtin_host(&["datetime dateStyle=short timeStyle=long"]);
        let long = long_host
            .call(
                0,
                &[Value::Str("2024-05-01T14:30:45".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");

        assert_ne!(short, long);
        assert!(short_host.icu_formatters.datetime.short.minute.is_some());
        assert!(long_host.icu_formatters.datetime.short.second.is_some());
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
            host.call(
                0,
                &[Value::Str("12345.67".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("number"),
            host.call(
                1,
                &[Value::Str("0.42".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("percent"),
            host.call(
                2,
                &[Value::Str("12345.67".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("currency"),
            host.call(
                3,
                &[Value::Str("2024-05-01T14:30:45".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("datetime"),
            host.call(
                4,
                &[Value::Str("2024-05-01T14:30:45.123".to_string())],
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
    fn datetime_field_options_control_the_dynamic_formatter() {
        let input = Value::Str("2024-05-01T14:30:45.123".to_string());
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
            assert!(host.icu_formatters.datetime.fields.is_some());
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
                &[Value::Str("2024-05-01T14:30:45.123".to_string())],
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
        let input = [Value::Str("2024-05-01T14:30:45".to_string())];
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
                &[Value::Str("2024-05-01T14:30:45+07:00".to_string())],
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
                let args = [Value::Str(input.to_string())];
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
                    host.catalog,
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
    fn parse_iso_datetime_preserves_fractional_seconds() {
        let (datetime, _) = parse_iso_datetime("2024-05-01T14:30:45.123").expect("parsed");
        assert_eq!(datetime.date, Date::try_new_iso(2024, 5, 1).expect("date"));
        assert_eq!(
            datetime.time,
            Time::try_new(14, 30, 45, 123_000_000).expect("time")
        );
        assert_eq!(parse_seconds_component("45.1"), Ok((45, 100_000_000)));
        assert_eq!(
            parse_seconds_component("45.1234567899"),
            Ok((45, 123_456_789))
        );
        assert!(parse_seconds_component("45.123456789x").is_err());
    }

    #[test]
    fn parse_iso_datetime_supports_omitted_components_and_offsets() {
        for (input, time, offset_seconds) in [
            ("2024-02-29", Time::start_of_day(), 0),
            ("2024-02-29T14:30Z", Time::try_new(14, 30, 0, 0).unwrap(), 0),
            (
                "2024-02-29T14:30+05:30",
                Time::try_new(14, 30, 0, 0).unwrap(),
                19_800,
            ),
            (
                "2024-02-29T14:30:00.1-03:30",
                Time::try_new(14, 30, 0, 100_000_000).unwrap(),
                -12_600,
            ),
        ] {
            let (datetime, offset) = parse_iso_datetime(input).expect("parsed");
            assert_eq!(datetime.date, Date::try_new_iso(2024, 2, 29).unwrap());
            assert_eq!(datetime.time, time, "{input}");
            assert_eq!(offset.to_seconds(), offset_seconds, "{input}");
        }
    }

    #[test]
    fn time_formatting_keeps_hour_and_minute_for_datetime_without_seconds() {
        let mut host = builtin_host(&["time timeStyle=short"]);
        let without_seconds = host
            .call(
                0,
                &[Value::Str("2024-05-01T14:30".to_string())],
                FunctionOptions::new(&[]),
            )
            .expect("formatted");
        let with_seconds = host
            .call(
                0,
                &[Value::Str("2024-05-01T14:30:00".to_string())],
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
