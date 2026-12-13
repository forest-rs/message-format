// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! ICU4X-backed built-in function host.

#[cfg(test)]
use alloc::vec;
use alloc::{borrow::Cow, boxed::Box, format, string::String, string::ToString, vec::Vec};
use core::fmt::Write as _;
#[cfg(test)]
use core::str::FromStr;
use core::{fmt, ops::Range};

#[cfg(test)]
use fixed_decimal::Decimal;
use icu_locale::{Direction, LocaleDirectionality};
use icu_locale_core::Locale;
use icu_plurals::PluralRules;
use writeable::{Part, PartsWrite, Writeable};

use crate::common::text::{is_bidi_control, strip_bidi_controls};
use crate::runtime::{
    catalog::Catalog,
    error::{
        FormatError, HostCallError, ImplementationFailure, MessageFunctionError, Trap,
        UnsupportedOperation,
    },
    value::{
        NumberFormatOptions, NumberGrouping, NumberSelection, NumberValue, ResolvedFormatted,
        ResolvedNumber, ResolvedPresentation, ResolvedString, Value, ValueDirection,
    },
    vm::{
        ExpressionWriter, FormatDirection, FormatField, FormatFieldKind, FormatSink,
        FormattedValue, FormattedValueKind, FunctionOptions, Host, format_i64,
    },
};

#[cfg(any(test, feature = "conformance"))]
mod conformance;
mod currency;
mod number;
mod options;
mod temporal;

use number::{
    CATEGORY_NAMES, CachedDecimalFormatter, CachedPercentFormatter, category_index, category_name,
    emit_number_parts, emit_resolved_number, project_resolved_number, render_resolved_number,
    resolve_number, resolve_offset, resolve_percent,
};
use options::{BuiltinOptionKey, EffectiveOptions};

#[cfg(any(test, feature = "conformance"))]
use number::MAX_EXACT_I64_IN_F64;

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
    #[cfg(any(test, feature = "conformance"))]
    Test(conformance::TestFn),
    Date,
    Time,
    DateTime,
}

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
    currency: Option<currency::CachedCurrencyFormatter>,
    date: temporal::DateFormatterCache,
    time: temporal::TimeFormatterCache,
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

/// Pre-parsed catalog data needed by the built-in host.
#[derive(Debug)]
pub struct BuiltinHostCatalogIndex {
    by_id: Vec<Option<BuiltinEntry>>,
    // Each entry indexes its own contiguous slice of the catalog's options.
    static_options: Vec<StaticOption>,
    /// Cached string pool IDs for plural category names, indexed by `category_index()`.
    category_pool_ids: [Option<u32>; 6],
}

impl BuiltinHostCatalogIndex {
    fn entry(&self, fn_id: u16) -> Result<&BuiltinEntry, HostCallError> {
        self.by_id
            .get(usize::from(fn_id))
            .and_then(Option::as_ref)
            .ok_or(HostCallError::UnknownFunction { fn_id })
    }

    fn new(catalog: &Catalog, host: &BuiltinHost) -> Result<Self, FormatError> {
        let mut by_id = Vec::with_capacity(catalog.func_count());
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
    #[cfg(any(test, feature = "conformance"))]
    conformance: bool,
}

impl BuiltinHost {
    /// Build a host for a given locale.
    ///
    /// The WG suite's `test:*` functions remain unknown to this host even if
    /// another workspace dependency enables the `conformance` feature.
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

    fn lookup(&self, name: &str) -> Option<BuiltinFn> {
        match name {
            "string" => Some(BuiltinFn::String),
            "number" => Some(BuiltinFn::Number),
            "integer" => Some(BuiltinFn::Integer),
            "percent" => Some(BuiltinFn::Percent),
            "currency" => Some(BuiltinFn::Currency),
            "offset" => Some(BuiltinFn::Offset),
            "date" => Some(BuiltinFn::Date),
            "time" => Some(BuiltinFn::Time),
            "datetime" => Some(BuiltinFn::DateTime),
            #[cfg(any(test, feature = "conformance"))]
            _ if self.conformance => conformance::TestFn::parse(name).map(BuiltinFn::Test),
            _ => None,
        }
    }

    fn default_text<'a>(&mut self, catalog: &Catalog, value: &'a Value) -> Option<Cow<'a, str>> {
        match value {
            Value::String(value) => Some(Cow::Borrowed(value.text())),
            Value::Formatted(value) => Some(Cow::Borrowed(value.text())),
            Value::Int(_) | Value::Float(_) => {
                let number = ResolvedNumber::new(
                    number::parse_number_value(value, catalog).ok()?,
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

    fn resolve(
        &mut self,
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        entry: &BuiltinEntry,
        args: &[Value],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, HostCallError> {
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
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        entry: &BuiltinEntry,
        args: &[Value],
        opts: FunctionOptions<'_>,
        selecting: bool,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, FormatError> {
        let raw_arg = operand(args)?;
        let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
        let direction = options.validate_and_resolve_direction(entry, raw_arg, on_error)?;

        let mut result = match entry.func {
            BuiltinFn::String => Value::String(format_string(catalog, raw_arg, direction)),
            BuiltinFn::Number | BuiltinFn::Integer => {
                let integer_only = entry.func == BuiltinFn::Integer;
                // call_select already rejected dynamic selection before dispatch.
                let dynamic_select = !selecting && reject_dynamic_select(catalog, opts, on_error);
                let resolved = resolve_number(
                    raw_arg,
                    catalog,
                    integer_only,
                    &options,
                    dynamic_select,
                    on_error,
                )?;
                Value::Number(resolved)
            }
            BuiltinFn::Percent => self.format_percent(raw_arg, &options)?,
            BuiltinFn::Currency => currency::resolve(self, raw_arg, &options)?,
            BuiltinFn::Offset => Value::Number(resolve_offset(raw_arg, catalog, &options)?),
            #[cfg(any(test, feature = "conformance"))]
            BuiltinFn::Test(function) => function.apply(raw_arg, &options, selecting)?,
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
        BuiltinHostCatalogIndex::new(catalog, self)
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
        let entry = index.entry(fn_id)?;
        self.resolve(catalog, index, entry, args, opts, on_error)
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
        let entry = index.entry(fn_id)?;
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
                self.write_integer_percent(*amount, sink, direction)
                    .map_err(into_host_call_error)?;
                return Ok(None);
            }
        }
        if !matches!(
            entry.func,
            BuiltinFn::Currency | BuiltinFn::Date | BuiltinFn::Time | BuiltinFn::DateTime
        ) {
            return self
                .resolve(catalog, index, entry, args, opts, on_error)
                .map(Some);
        }
        let raw_arg = operand(args).map_err(into_host_call_error)?;
        let options = EffectiveOptions::new(entry, opts, catalog, index, on_error);
        let direction = options
            .validate_and_resolve_direction(entry, raw_arg, on_error)
            .map_err(into_host_call_error)?;
        let mut output = DirectOutput(sink, direction);
        if entry.func == BuiltinFn::Currency {
            currency::render(self, raw_arg, &options, &mut output).map_err(into_host_call_error)?;
        } else {
            temporal::render(self, entry.func, raw_arg, &options, &mut output)
                .map_err(into_host_call_error)?;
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
        let entry = index.entry(fn_id)?;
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
                resolve_percent(raw_arg, catalog, &options).map_err(into_host_call_error)?;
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
        catalog: &Catalog,
        index: &BuiltinHostCatalogIndex,
        fn_id: u16,
        value: &Value,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<Value, HostCallError> {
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
        #[cfg(any(test, feature = "conformance"))]
        Value::ResolvedSelect(value) => Some(value.text()),
        Value::String(value) => Some(value.text()),
        Value::Formatted(value) => value_text(catalog, &value.source),
        Value::Fallback(_) | Value::FunctionFallback(_) => None,
        _ => None,
    }
}

fn operand(args: &[Value]) -> Result<&Value, FormatError> {
    match args.first() {
        None | Some(Value::FunctionFallback(_)) => Err(bad_operand()),
        Some(value) => Ok(value),
    }
}

/// Retain the original operand when reannotating a stored presentation.
fn formatted(value: &Value, text: String, presentation: ResolvedPresentation) -> Value {
    let source = match value {
        Value::Formatted(value) => &value.source,
        value => value,
    };
    Value::Formatted(Box::new(ResolvedFormatted::from_parts(
        source.clone(),
        text,
        presentation,
    )))
}

// `select` must be literal. The VM already reports an unresolved option,
// but it still disables selection even though it is absent from iter().
fn reject_dynamic_select(
    catalog: &Catalog,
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

fn numeric_source(mut value: &Value) -> &Value {
    while let Value::Formatted(formatted) = value {
        value = &formatted.source;
    }
    value
}

#[cfg(test)]
mod tests {
    use super::number::cached_decimal_formatter;
    use super::*;
    use crate::runtime::value::NumberLayout;
    use crate::runtime::{
        catalog::{FuncEntry, MessageEntry, build_catalog_with_funcs},
        vm,
    };
    use alloc::{
        boxed::Box,
        collections::{BTreeMap, BTreeSet},
    };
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
    fn test_functions_require_an_explicit_conformance_host() {
        let ordinary = builtin_host(&[
            "test:select",
            "test:function",
            "test:format",
            "test:undefined",
        ]);
        let mut suite = BuiltinHost::for_conformance(&ordinary.host.locale).unwrap();
        let index = suite.index(ordinary.catalog).unwrap();
        for id in 0..4 {
            assert_eq!(
                ordinary
                    .host
                    .function_is_known(ordinary.catalog, &ordinary.index, id),
                Some(false)
            );
            assert_eq!(
                suite.function_is_known(ordinary.catalog, &index, id),
                Some(id < 3)
            );
        }
    }

    #[test]
    fn test_select_preserves_only_explicitly_resolved_precision() {
        let mut host = builtin_host(&["test:select decimalPlaces=1", "test:select"]);
        host.host = BuiltinHost::for_conformance(&host.host.locale).unwrap();
        host.index = host.host.index(host.catalog).unwrap();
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
            .call(catalog, &index, 0, &args, options, &mut unexpected)
            .unwrap();
        let Value::Number(number) = value else {
            panic!("expected a resolved number");
        };
        assert_eq!(number.selection, NumberSelection::Invalid);
        let selected = host
            .call_select(catalog, &index, 0, &args, options, &mut unexpected)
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
}
