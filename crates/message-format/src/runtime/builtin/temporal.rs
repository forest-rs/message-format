// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! ISO operands, calendar fields and ICU formatters for date, time and datetime.

use super::{
    BuiltinFn, BuiltinHost, BuiltinOptionKey, Catalog, EffectiveOptions, FieldWriter, FormatError,
    FormatFieldKind, OwnedValue, PartCategory, PartCollector, PresentationOutput,
    ResolvedPresentation, UnsupportedOperation, Value, bad_operand, bad_option, formatted,
    options::has_datetime_field_options, unsupported_operation, value_text,
};
use crate::runtime::value::DateTimePart;
use alloc::{string::String, vec::Vec};
use core::{fmt, str::FromStr};
use icu_calendar::{Date, Iso};
use icu_datetime::fieldsets;
use icu_datetime::fieldsets::builder::{DateFields, FieldSetBuilder, ZoneStyle};
use icu_datetime::fieldsets::enums::{CompositeFieldSet, DateFieldSet};
use icu_datetime::input::{DateTime, Time, TimeZone, UtcOffset, ZonedDateTime};
use icu_datetime::options::{Alignment, Length, SubsecondDigits, TimePrecision, YearStyle};
use icu_datetime::preferences::HourCycle;
use icu_datetime::{DateTimeFormatter, DateTimeFormatterPreferences, NoCalendarFormatter};
use icu_locale_core::Locale;
use writeable::Writeable;

#[derive(Debug, Default)]
pub(super) struct DateFormatterCache {
    pub(super) short: Option<DateTimeFormatter<fieldsets::YMD>>,
    medium: Option<DateTimeFormatter<fieldsets::YMD>>,
    long: Option<DateTimeFormatter<fieldsets::YMD>>,
}

#[derive(Debug, Default)]
pub(super) struct TimeFormatterCache {
    hour: Option<NoCalendarFormatter<fieldsets::T>>,
    pub(super) minute: Option<NoCalendarFormatter<fieldsets::T>>,
    second: Option<NoCalendarFormatter<fieldsets::T>>,
}

#[derive(Debug, Default)]
pub(super) struct DateTimeFormatterCache {
    pub(super) short: TimeStyleDateTimeFormatterCache,
    pub(super) medium: TimeStyleDateTimeFormatterCache,
    long: TimeStyleDateTimeFormatterCache,
    pub(super) fields: Option<CachedFieldDateTimeFormatter>,
}

#[derive(Debug)]
pub(super) struct CachedFieldDateTimeFormatter {
    field_set: CompositeFieldSet,
    hour_cycle: Option<HourCycle>,
    formatter: DateTimeFormatter<CompositeFieldSet>,
}

#[derive(Debug, Default)]
pub(super) struct TimeStyleDateTimeFormatterCache {
    hour: Option<DateTimeFormatter<fieldsets::YMDT>>,
    pub(super) minute: Option<DateTimeFormatter<fieldsets::YMDT>>,
    pub(super) second: Option<DateTimeFormatter<fieldsets::YMDT>>,
}

#[inline]
pub(super) fn resolve(
    host: &mut BuiltinHost,
    function: BuiltinFn,
    value: &Value<'_>,
    options: &EffectiveOptions<'_>,
    structured: bool,
) -> Result<OwnedValue, FormatError> {
    let mut output = DateTimeOutput::new(function, structured);
    let operand = render(host, function, value, options, &mut output)?;
    Ok(formatted(
        value,
        output.text,
        ResolvedPresentation::DateTime {
            operand,
            parts: output.parts,
        },
    ))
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
    value: &Value<'_>,
    catalog: &Catalog,
    options: &EffectiveOptions<'_>,
) -> Result<(DateTime<Iso>, UtcOffset), FormatError> {
    // TR35 §15 excludes field options when a date or time style is given.
    if function == BuiltinFn::DateTime
        && (options.get(BuiltinOptionKey::DateStyle).is_some()
            || options.get(BuiltinOptionKey::TimeStyle).is_some())
        && has_datetime_field_options(options)
    {
        return Err(bad_option());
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

pub(super) fn render(
    host: &mut BuiltinHost,
    function: BuiltinFn,
    value: &Value<'_>,
    options: &EffectiveOptions<'_>,
    output: &mut impl PresentationOutput,
) -> Result<(DateTime<Iso>, UtcOffset), FormatError> {
    let (datetime, offset) = resolve_temporal_operand(function, value, options.catalog, options)?;
    let locale = &host.locale;
    let cache = &mut host.icu_formatters;
    let (field_set, hour_cycle) = match function {
        BuiltinFn::Date => {
            let length = resolve_date_style(options, false);
            let fields = match options.get(BuiltinOptionKey::Fields).as_deref() {
                None | Some("year-month-day") => {
                    let formatter = cached_date_formatter(locale, &mut cache.date, length)?;
                    output.write(&formatter.format(&datetime.date));
                    return Ok((datetime, offset));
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
            return Ok((datetime, offset));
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
            return Ok((datetime, offset));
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
    Ok((datetime, offset))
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
        preferences.hour_cycle = hour_cycle.or(preferences.hour_cycle);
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

#[cfg(test)]
mod tests {
    use super::*;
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
}
