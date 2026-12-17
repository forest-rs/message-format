// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! ICU4X-backed built-in function host.

#[cfg(any(
    feature = "datetime",
    feature = "currency",
    test,
    feature = "conformance"
))]
use alloc::boxed::Box;
use alloc::{borrow::Cow, format, string::String, string::ToString, vec::Vec};
use core::fmt::Write as _;
use core::{fmt, num::NonZeroU32, ops::Range};

use icu_locale::{Direction, LocaleDirectionality};
use icu_locale_core::Locale;
use icu_plurals::{PluralRuleType, PluralRules};
use writeable::{Part, PartsWrite, Writeable};

use super::inline::InlineText;
use crate::common::text::{is_bidi_control, strip_bidi_controls};
use crate::runtime::{
    catalog::Program,
    error::{
        FormatError, HostCallError, ImplementationFailure, MessageFunctionError, Trap,
        UnsupportedOperation,
    },
    value::{
        NumberFormatOptions, NumberGrouping, NumberSelection, NumberValue, OwnedValue,
        ResolvedFormatted, ResolvedNumber, ResolvedPresentation, ResolvedString, Value,
        ValueDirection,
    },
    vm::{
        ExpressionWriter, FormatDirection, FormatField, FormatFieldKind, FormatSink,
        FormattedValue, FormattedValueKind, FunctionOptions, Host, format_i64,
    },
};

#[cfg(any(test, feature = "conformance"))]
mod conformance;
#[cfg(feature = "currency")]
mod currency;
mod number;
mod options;
#[cfg(feature = "datetime")]
mod temporal;

pub use number::FormattedNumber;
use number::{
    CATEGORY_NAMES, CachedDecimalFormatter, emit_number_parts, emit_resolved_number,
    project_resolved_number, render_resolved_number, resolve_number, resolve_offset,
    resolve_percent,
};
use options::{BuiltinOptionKey, EffectiveOptions};

#[cfg(any(test, feature = "conformance"))]
use number::MAX_EXACT_I64_IN_F64;

#[derive(Clone, Copy)]
enum PartCategory {
    Decimal,
    #[cfg(feature = "datetime")]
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
            (PartCategory::Decimal, "decimal") => self.semantic = kind,
            #[cfg(feature = "datetime")]
            (PartCategory::DateTime, "datetime") => {
                self.semantic = kind;
            }
            #[cfg(feature = "datetime")]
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

// ICU writes individual digits. Buffer just the current run, so the
// caller can consume a field without materializing the complete amount.
fn visit_decimal(
    formatted: &icu_decimal::FormattedDecimal<'_>,
    mut visit: impl FnMut(FormatFieldKind<'_>, &str),
) {
    let mut text = InlineText::new();
    let mut overflow = String::new();
    let mut current = FormatFieldKind::LITERAL;
    let mut flush = |kind, text: &InlineText, overflow: &str| {
        if !overflow.is_empty() {
            visit(kind, overflow);
        } else if text.len != 0 {
            visit(kind, text.as_str());
        }
    };
    let mut record = |kind, value: &str| {
        if kind != current {
            flush(current, &text, &overflow);
            overflow.clear();
            text.len = 0;
            current = kind;
        }
        if !overflow.is_empty() {
            overflow.push_str(value);
        } else if text.write_str(value).is_err() {
            overflow.push_str(text.as_str());
            overflow.push_str(value);
        }
        Ok(())
    };
    let mut collector = PartCollector::new(PartCategory::Decimal, &mut record);
    formatted
        .write_to_parts(&mut collector)
        .expect("unbounded field buffer");
    flush(current, &text, &overflow);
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
        FormatError::UnknownFunction { fn_id, .. } => HostCallError::UnknownFunction { fn_id },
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
    #[cfg(any(test, feature = "conformance"))]
    Test(conformance::TestFn),
    Date,
    Time,
    DateTime,
}

#[derive(Debug)]
struct StaticOption {
    key: BuiltinOptionKey,
    value: OwnedValue,
}

#[derive(Debug, PartialEq, Eq)]
struct BuiltinEntry {
    func: BuiltinFn,
    options: Range<usize>,
    // The only cases where an integer can skip general option resolution.
    integer_plural: Option<PluralRuleType>,
    // None preserves an invalid literal until the call can report bad-option.
    direction: Option<ValueDirection>,
}

#[derive(Debug, Default)]
struct IcuFormatterCache {
    decimal: Option<CachedDecimalFormatter>,
    #[cfg(feature = "percent")]
    percent: Option<number::CachedPercentFormatter>,
    #[cfg(feature = "currency")]
    currency: Option<currency::CachedCurrencyFormatter>,
    #[cfg(feature = "datetime")]
    date: temporal::DateFormatterCache,
    #[cfg(feature = "datetime")]
    time: temporal::TimeFormatterCache,
    #[cfg(feature = "datetime")]
    datetime: temporal::DateTimeFormatterCache,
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

/// Catalog data returned by [`BuiltinHost`]'s [`Host::index`] implementation.
///
/// If your host delegates calls to [`BuiltinHost`], keep this index alongside
/// your own and pass it back for calls from the same catalog.
#[derive(Debug)]
pub struct BuiltinHostCatalogIndex {
    by_id: Vec<Option<BuiltinEntry>>,
    // Untagged catalogs use the host locale. Tagged translations can have
    // different grammar while sharing all presentation formatters.
    translation: Option<usize>,
    // Each entry indexes its own contiguous slice of the catalog's options.
    static_options: Vec<StaticOption>,
    // Store one-based IDs so a missing category takes no extra space.
    // The pool count is a u32, so even the last ID fits after adding one.
    category_pool_ids: [Option<NonZeroU32>; CATEGORY_NAMES.len()],
}

impl BuiltinHostCatalogIndex {
    fn entry(&self, fn_id: u16) -> Result<&BuiltinEntry, HostCallError> {
        self.by_id
            .get(usize::from(fn_id))
            .and_then(Option::as_ref)
            .ok_or(HostCallError::UnknownFunction { fn_id })
    }

    fn new(catalog: &Program, host: &BuiltinHost) -> Result<Self, FormatError> {
        let mut by_id = Vec::with_capacity(catalog.func_count());
        let mut has_numeric_selector = false;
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
            let Some(builtin) = host.lookup(func_name) else {
                by_id.push(None);
                continue;
            };
            has_numeric_selector |= matches!(
                builtin,
                BuiltinFn::Number | BuiltinFn::Integer | BuiltinFn::Offset | BuiltinFn::Percent
            );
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
                let Some(key) = BuiltinOptionKey::parse(&key) else {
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
                let value = normalized.map_or(Value::StrRef(value_str_id), Value::from);
                static_options.push(StaticOption { key, value });
            }
            let options = start..static_options.len();
            let integer_plural =
                integer_plural_rule(builtin, &static_options[options.clone()], catalog);
            by_id.push(Some(BuiltinEntry {
                func: builtin,
                options,
                integer_plural,
                direction,
            }));
        }

        Ok(Self {
            by_id,
            translation: None,
            static_options,
            category_pool_ids: if has_numeric_selector {
                CATEGORY_NAMES.map(|name| NonZeroU32::new(catalog.string_id(name)? + 1))
            } else {
                [None; CATEGORY_NAMES.len()]
            },
        })
    }
}

/// Built-in host implementation for a subset of MF2 default functions.
///
/// Pass [`Self::new`]'s result to [`host::Executor::new`](crate::host::Executor::new) to use
/// these functions with runtime arguments. The host locale controls both
/// plural selection and presentation, even when
/// [`host::Executor::from_catalogs`](crate::host::Executor::from_catalogs)
/// searches several catalogs. For translations in different languages use
/// [`CatalogSet::formatter`](crate::CatalogSet::formatter) to select plurals
/// in each message's language.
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
/// # Structured output
///
/// Bare strings, literal expressions and `:string` annotations report
/// the formatting locale to structured sinks. The locale describes the
/// formatting context. The direction of the text remains unknown unless
/// supplied explicitly.
///
/// For integer and floating-point arguments, `{$n}` and `{$n :number}`
/// both deliver a [number](FormattedValueKind::Number) to structured
/// sinks. The fields in [`FormattedValue::fields`] describe the localized
/// text, including the sign and grouping separators. A bare string such
/// as `"123"` stays text unless explicitly annotated.
///
/// # Digit counts
///
/// Digit counts use one or two ASCII digits without leading zeros. Fraction
/// counts accept 0–20, minimum integer digits 0–21 and significant digits
/// 1–21. An invalid count reports [`MessageFunctionError::BadOption`] and
/// leaves the inherited or default count in effect. For example, formatting
/// `{4.2 :number minimumFractionDigits=foo}` in English still produces
/// `4.2`. Strict formatting returns the diagnostic. A minimum greater than
/// the maximum remains an error for the whole expression.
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
/// Use `fractionDigits=0` to round to whole units or `fractionDigits=3`
/// to show three decimal places. The setting is inherited by later currency
/// annotations. Use `fractionDigits=auto` to restore the currency's normal
/// precision. Each annotation rounds the original amount. Invalid digit
/// counts (anything outside `0` through `99`, including leading zeros) report
/// [`MessageFunctionError::BadOption`] and leave the precision unchanged.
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
    plurals: PluralCache,
    translations: Vec<(Locale, PluralCache)>,
    icu_formatters: IcuFormatterCache,
    #[cfg(any(test, feature = "conformance"))]
    conformance: bool,
}

#[derive(Debug, Default)]
struct PluralCache {
    cardinal: Option<PluralRules>,
    ordinal: Option<PluralRules>,
}

impl BuiltinHost {
    /// Build a host for a given locale.
    ///
    /// The WG suite's `test:*` functions remain unknown to this host even if
    /// another workspace dependency enables the `conformance` feature.
    ///
    /// Cardinal and ordinal rules load independently on first selection.
    /// Formatting a number or matching an exact value needs neither. If ICU
    /// cannot supply the rules, selection reports [`ImplementationFailure::Host`]
    /// through [`MessageFunctionError::Implementation`]. Construction does
    /// not validate plural data.
    pub fn new(locale: &Locale) -> Result<Self, FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let direction = match LocaleDirectionality::new_common().get(&locale.id) {
            Some(Direction::LeftToRight) => Some(FormatDirection::LeftToRight),
            Some(Direction::RightToLeft) => Some(FormatDirection::RightToLeft),
            _ => None,
        };

        Ok(Self {
            locale: locale.clone(),
            direction,
            plurals: PluralCache::default(),
            translations: Vec::new(),
            icu_formatters: IcuFormatterCache::default(),
            #[cfg(any(test, feature = "conformance"))]
            conformance: false,
        })
    }

    #[cfg(any(test, feature = "conformance"))]
    /// Build a host for the `MessageFormat` working group's test fixtures.
    ///
    /// The `conformance` feature exposes this constructor. It adds
    /// `test:select`, `test:function` and `test:format` to the standard
    /// functions. Use [`Self::new`] for application catalogs.
    pub fn for_conformance(locale: &Locale) -> Result<Self, FormatError> {
        let mut host = Self::new(locale)?;
        host.conformance = true;
        Ok(host)
    }

    pub(crate) fn index_translation(
        &mut self,
        catalog: &Program,
        locale: &Locale,
    ) -> Result<BuiltinHostCatalogIndex, FormatError> {
        let mut index = self.index(catalog)?;
        if locale.id != self.locale.id {
            index.translation = Some(self.translations.len());
            self.translations
                .push((locale.clone(), PluralCache::default()));
        }
        Ok(index)
    }

    #[inline]
    fn plural_rules(
        &mut self,
        index: &BuiltinHostCatalogIndex,
        kind: PluralRuleType,
    ) -> Result<&PluralRules, FormatError> {
        let (locale, cache) = match index.translation {
            Some(slot) => {
                let (locale, cache) = &mut self.translations[slot];
                (&*locale, cache)
            }
            None => (&self.locale, &mut self.plurals),
        };
        let slot = if kind == PluralRuleType::Ordinal {
            &mut cache.ordinal
        } else {
            &mut cache.cardinal
        };
        match slot {
            Some(rules) => Ok(rules),
            None => {
                let rules = PluralRules::try_new(locale.into(), kind.into())
                    .map_err(|_| implementation_failure(ImplementationFailure::Host))?;
                Ok(slot.insert(rules))
            }
        }
    }

    fn lookup(&self, name: &str) -> Option<BuiltinFn> {
        match name {
            "string" => Some(BuiltinFn::String),
            "number" => Some(BuiltinFn::Number),
            "integer" => Some(BuiltinFn::Integer),
            "percent" if cfg!(feature = "percent") => Some(BuiltinFn::Percent),
            "currency" if cfg!(feature = "currency") => Some(BuiltinFn::Currency),
            "offset" => Some(BuiltinFn::Offset),
            "date" if cfg!(feature = "datetime") => Some(BuiltinFn::Date),
            "time" if cfg!(feature = "datetime") => Some(BuiltinFn::Time),
            "datetime" if cfg!(feature = "datetime") => Some(BuiltinFn::DateTime),
            #[cfg(any(test, feature = "conformance"))]
            _ if self.conformance => conformance::TestFn::parse(name).map(BuiltinFn::Test),
            _ => None,
        }
    }

    fn default_text<'a>(
        &mut self,
        catalog: &Program,
        value: &'a Value<'a>,
    ) -> Option<Cow<'a, str>> {
        match value {
            Value::String(value) => Some(Cow::Borrowed(value.text())),
            Value::Formatted(value) => Some(Cow::Borrowed(value.text())),
            _ => {
                let number = default_number(catalog, value)?;
                render_resolved_number(&self.locale, &mut self.icu_formatters, &number)
                    .ok()
                    .map(Cow::Owned)
            }
        }
    }

    fn resolve(
        &mut self,
        catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        entry: &BuiltinEntry,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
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
        self.apply(catalog, index, entry, args, opts, false, on_error)
            .map_err(into_host_call_error)
    }

    fn apply(
        &mut self,
        catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        entry: &BuiltinEntry,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        selecting: bool,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, FormatError> {
        let raw_arg = operand(args)?;
        let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
        let direction = options.validate_and_resolve_direction(entry, raw_arg, on_error)?;

        let mut result = match entry.func {
            BuiltinFn::String => Value::String(format_string(catalog, raw_arg, direction)),
            BuiltinFn::Number | BuiltinFn::Integer => {
                let integer_only = entry.func == BuiltinFn::Integer;
                // call_select already rejected dynamic selection before dispatch.
                let dynamic_select = !selecting && reject_dynamic_select(catalog, opts, on_error);
                let resolved =
                    resolve_number(raw_arg, integer_only, &options, dynamic_select, on_error)?;
                Value::Number(resolved)
            }
            BuiltinFn::Percent => self.format_percent(raw_arg, &options, on_error)?,
            #[cfg(feature = "currency")]
            BuiltinFn::Currency => currency::resolve(self, raw_arg, &options, on_error)?,
            #[cfg(not(feature = "currency"))]
            BuiltinFn::Currency => unreachable!("currency is not registered"),
            #[cfg(not(feature = "datetime"))]
            BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime => {
                unreachable!("datetime is not registered")
            }
            BuiltinFn::Offset => Value::Number(resolve_offset(raw_arg, &options, on_error)?),
            #[cfg(any(test, feature = "conformance"))]
            BuiltinFn::Test(function) => function.apply(raw_arg, &options, selecting)?,
            #[cfg(feature = "datetime")]
            BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime => {
                temporal::resolve(self, entry.func, raw_arg, &options, opts.needs_fields())?
            }
        };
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
    fallback_locales(locale).collect()
}

pub(crate) fn fallback_locales(locale: &Locale) -> impl Iterator<Item = Locale> {
    use icu_locale::fallback::LocaleFallbacker;

    let fallbacker = LocaleFallbacker::new();
    let mut iter = fallbacker
        .for_config(icu_locale::fallback::LocaleFallbackConfig::default())
        .fallback_for(locale.into());

    let mut first = true;
    core::iter::from_fn(move || {
        if !first {
            if iter.get().is_unknown() {
                return None;
            }
            iter.step();
        }
        first = false;
        Some(iter.get().into_locale())
    })
}

impl Host for BuiltinHost {
    type CatalogIndex = BuiltinHostCatalogIndex;

    fn locale(&self) -> Option<&Locale> {
        Some(&self.locale)
    }

    fn locale_direction(&self) -> Option<FormatDirection> {
        self.direction
    }

    fn index(&mut self, catalog: &Program) -> Result<BuiltinHostCatalogIndex, FormatError> {
        BuiltinHostCatalogIndex::new(catalog, self)
    }

    fn function_is_known(
        &self,
        _catalog: &Program,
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
        _catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
    ) -> Option<MessageFunctionError> {
        let entry = index.by_id.get(usize::from(fn_id))?.as_ref()?;
        (entry.func != BuiltinFn::String).then_some(MessageFunctionError::BadOperand)
    }

    fn call(
        &mut self,
        catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        let entry = index.entry(fn_id)?;
        self.resolve(catalog, index, entry, args, opts, on_error)
    }

    fn call_to(
        &mut self,
        catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
        sink: &mut dyn FormatSink,
    ) -> Result<Option<OwnedValue>, HostCallError> {
        let entry = index.entry(fn_id)?;
        if !opts.has_raw_options()
            && entry.options.is_empty()
            && let Some(direction) = entry.direction
            && let Some(Value::Int(amount)) = args.first()
        {
            match entry.func {
                BuiltinFn::Number | BuiltinFn::Integer => {
                    self.write_integer(*amount, sink, direction, false)
                        .map_err(into_host_call_error)?;
                    return Ok(None);
                }
                #[cfg(feature = "percent")]
                BuiltinFn::Percent => {
                    self.write_integer_percent(*amount, sink, direction)
                        .map_err(into_host_call_error)?;
                    return Ok(None);
                }
                _ => {}
            }
        }
        #[cfg(any(feature = "currency", feature = "datetime"))]
        if matches!(
            entry.func,
            BuiltinFn::Currency | BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime
        ) {
            let raw_arg = operand(args).map_err(into_host_call_error)?;
            let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
            let direction = options
                .validate_and_resolve_direction(entry, raw_arg, on_error)
                .map_err(into_host_call_error)?;
            let mut output = DirectOutput(sink, direction);
            match entry.func {
                #[cfg(feature = "currency")]
                BuiltinFn::Currency => {
                    currency::render(self, raw_arg, &options, &mut output, on_error).map(|_| ())
                }
                #[cfg(feature = "datetime")]
                BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime => {
                    temporal::render(self, entry.func, raw_arg, &options, &mut output).map(|_| ())
                }
                _ => unreachable!("direct presentation function"),
            }
            .map_err(into_host_call_error)?;
            return Ok(None);
        }
        self.resolve(catalog, index, entry, args, opts, on_error)
            .map(Some)
    }

    fn call_select(
        &mut self,
        catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        let entry = index.entry(fn_id)?;
        if let Some(kind) = entry.integer_plural
            && entry.direction.is_some()
            && !opts.has_raw_options()
            && let Some(Value::Int(value)) = args.first()
        {
            let rules = self
                .plural_rules(index, kind)
                .map_err(into_host_call_error)?;
            return Ok(index.category_value(rules.category_for(*value)));
        }
        if reject_dynamic_select(catalog, opts, on_error) {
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
                resolve_percent(raw_arg, &options, on_error).map_err(into_host_call_error)?;
            return project_resolved_number(self, index, &number).map_err(into_host_call_error);
        }
        if matches!(
            entry.func,
            BuiltinFn::Currency | BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime
        ) {
            return Ok(Value::Null);
        }
        let resolved = self
            .apply(catalog, index, entry, args, opts, true, on_error)
            .map_err(into_host_call_error)?;
        match resolved {
            Value::Number(number) => {
                project_resolved_number(self, index, &number).map_err(into_host_call_error)
            }
            other => Ok(other),
        }
    }

    fn project_select(
        &mut self,
        catalog: &Program,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        value: &Value<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        let entry = index.entry(fn_id)?;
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
        catalog: &Program,
        _index: &BuiltinHostCatalogIndex,
        value: &Value<'_>,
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
        catalog: &Program,
        _index: &BuiltinHostCatalogIndex,
        value: &Value<'_>,
        sink: &mut dyn FormatSink,
    ) -> bool {
        let structured = sink.wants_structured_output();
        let direction = value.direction();
        let integer = match value {
            Value::Int(n) => Some(*n),
            Value::Number(n) if n.format == NumberFormatOptions::DEFAULT => match n.value {
                NumberValue::Integer(n) => Some(n),
                _ => None,
            },
            _ => None,
        };
        if let Some(n) = integer {
            return self.write_integer(n, sink, direction, structured).is_ok();
        }
        if structured {
            let mut tag = InlineText::new();
            let mut emit = |kind, text: &str, fields: &[FormatField<'_>], locale_direction| {
                direction.emit_part(
                    sink,
                    FormattedValue {
                        kind,
                        value: Cow::Borrowed(text),
                        locale: Some(tag.locale(&self.locale)),
                        id: None,
                        direction: locale_direction,
                        fields,
                    },
                );
            };
            match value {
                Value::String(v) => emit(FormattedValueKind::String, v.text(), &[], None),
                Value::Formatted(v) if v.kind() == FormattedValueKind::Number => {
                    number::NumberSource::Stored(v).emit(
                        &self.locale,
                        self.direction,
                        direction,
                        sink,
                    );
                }
                Value::Formatted(v) => emit_resolved_parts(v, |fields| {
                    emit(v.kind(), v.text(), fields, self.direction);
                }),
                _ => {
                    let Some(number) = default_number(catalog, value) else {
                        return false;
                    };
                    return emit_resolved_number(
                        &self.locale,
                        &mut self.icu_formatters,
                        &number,
                        |source| {
                            source.emit(&self.locale, self.direction, direction, sink);
                        },
                    )
                    .is_ok();
                }
            }
            return true;
        }
        let Some(formatted) = self.default_text(catalog, value) else {
            return false;
        };
        direction.emit(sink, |sink| sink.expression(&formatted));
        true
    }
}

fn default_number<'a>(catalog: &Program, value: &'a Value<'_>) -> Option<Cow<'a, ResolvedNumber>> {
    match value {
        Value::Number(number) => Some(Cow::Borrowed(number)),
        Value::Int(_) | Value::Float(_) => Some(Cow::Owned(ResolvedNumber::new(
            number::parse_number_value(value, catalog).ok()?,
            NumberFormatOptions::DEFAULT,
            NumberSelection::None,
            false,
        ))),
        _ => None,
    }
}

fn plain_text<'a>(catalog: &'a Program, value: &'a Value<'a>) -> Cow<'a, str> {
    // Keep text-backed values borrowed here so string-formatting paths only
    // allocate once for the final result instead of cloning into a temporary.
    match value {
        Value::Null => Cow::Borrowed(""),
        Value::Bool(v) => Cow::Owned(v.to_string()),
        Value::Int(v) => Cow::Owned(v.to_string()),
        Value::Float(v) => Cow::Owned(v.to_string()),
        Value::Str(v) => Cow::Borrowed(v.as_ref()),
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
        #[cfg(any(test, feature = "conformance"))]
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

    fn or_inherit(self, operand: &Value<'_>) -> Self {
        match self {
            Self::Unspecified => operand.direction(),
            direction => direction,
        }
    }
}

fn integer_plural_rule(
    builtin: BuiltinFn,
    options: &[StaticOption],
    catalog: &Program,
) -> Option<PluralRuleType> {
    if !matches!(builtin, BuiltinFn::Number | BuiltinFn::Integer) {
        return None;
    }
    match options {
        [] => Some(PluralRuleType::Cardinal),
        [option] if option.key == BuiltinOptionKey::Select => {
            match plain_text(catalog, &option.value).as_ref() {
                "plural" => Some(PluralRuleType::Cardinal),
                "ordinal" => Some(PluralRuleType::Ordinal),
                _ => None,
            }
        }
        _ => None,
    }
}

fn format_string(
    catalog: &Program,
    value: &Value<'_>,
    direction: ValueDirection,
) -> ResolvedString {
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

fn value_text<'a>(catalog: &'a Program, value: &'a Value<'a>) -> Option<&'a str> {
    match value {
        Value::Str(value) => Some(value),
        Value::StrRef(id) => catalog.pool_string_opt(*id),
        Value::LitRef { off, len } => catalog.literal_opt(*off, *len),
        #[cfg(any(test, feature = "conformance"))]
        Value::ResolvedSelect(value) => Some(value.text()),
        Value::String(value) => Some(value.text()),
        Value::Formatted(value) => value_text(catalog, &value.source),
        Value::Fallback(_) | Value::FunctionFallback(_) => None,
        _ => None,
    }
}

fn operand<'a>(args: &'a [Value<'a>]) -> Result<&'a Value<'a>, FormatError> {
    match args.first() {
        None | Some(Value::FunctionFallback(_)) => Err(bad_operand()),
        Some(value) => Ok(value),
    }
}

/// Retain the original operand when reannotating a stored presentation.
#[cfg(any(feature = "datetime", feature = "currency"))]
fn formatted(value: &Value<'_>, text: String, presentation: ResolvedPresentation) -> OwnedValue {
    let source = match value {
        Value::Formatted(value) => &value.source,
        value => value,
    };
    Value::Formatted(Box::new(ResolvedFormatted::from_parts(
        source.clone().into_owned(),
        text,
        presentation,
    )))
}

// `select` must be literal. The VM already reports an unresolved option,
// but it still disables selection even though it is absent from iter().
fn reject_dynamic_select(
    catalog: &Program,
    options: FunctionOptions<'_>,
    on_error: &mut dyn FnMut(MessageFunctionError),
) -> bool {
    let mut supplied = false;
    for (id, value) in options.raw() {
        if catalog.pool_string_opt(id) == Some("select") {
            if value.is_fallback() {
                return true;
            }
            supplied = true;
        }
    }
    if supplied {
        on_error(MessageFunctionError::BadOption);
    }
    supplied
}

fn emit_resolved_parts(value: &ResolvedFormatted, emit: impl FnOnce(&[FormatField<'_>])) {
    match &value.presentation {
        #[cfg(feature = "datetime")]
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
        #[cfg(feature = "currency")]
        ResolvedPresentation::Currency { options, layout } => {
            emit(currency::parts(value.text(), options.display, layout).as_slice());
        }
        ResolvedPresentation::Percent { layout, .. } => {
            emit_number_parts(value.text(), *layout, emit);
        }
    }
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

fn numeric_source<'a>(mut value: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Formatted(formatted) = value {
        value = &formatted.source;
    }
    value
}

#[cfg(test)]
#[cfg(all(feature = "datetime", feature = "currency", feature = "percent"))]
mod tests;
