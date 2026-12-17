// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Runtime value and argument model.

// The VM can consume the same value model with any host. Only the built-in
// host constructs every selection, direction and presentation variant.
#![cfg_attr(
    not(feature = "icu"),
    allow(dead_code, reason = "shared host value model")
)]

use alloc::{
    borrow::Cow,
    boxed::Box,
    collections::BTreeMap,
    string::{String, ToString},
    vec::Vec,
};
use core::{error::Error, fmt, num::NonZeroU8};

use crate::common::text::normalized_name;
use crate::runtime::Program;

#[cfg(any(feature = "datetime", feature = "currency"))]
use core::ops::Range;
#[cfg(feature = "currency")]
use fixed_decimal::Sign;
use fixed_decimal::{Decimal, SignDisplay};
#[cfg(feature = "datetime")]
use icu_calendar::Iso;
#[cfg(feature = "datetime")]
use icu_datetime::input::{DateTime, UtcOffset};
#[cfg(feature = "currency")]
use icu_experimental::dimension::currency::CurrencyType;
use icu_locale_core::preferences::extensions::unicode::keywords::NumberingSystem;
use icu_normalizer::ComposingNormalizer;

/// String identifier local to a [`Program`].
///
/// Look it up with [`Program::string_id`] for [`MessageArgs::insert_id`],
/// or recover its text with [`Program::string`].
pub type StrId = u32;

/// A result independent of the caller's input buffers.
///
/// Hosts may return a moved [`String`], a static string, or an input
/// converted with [`Value::into_owned`]. Catalog IDs still refer to the
/// catalog that supplied them.
pub type OwnedValue = Value<'static>;

/// A message argument or the result of evaluating an expression.
///
/// Use this type with custom hosts and runtime arguments. Application
/// formatters take catalog-independent [`message_format::Value`](crate::Value) inputs.
/// Match the operands your function accepts and report
/// [`MessageFunctionError::BadOperand`](crate::MessageFunctionError::BadOperand) for
/// unsupported values.
///
/// [`Value::from`] borrows a `&str` and takes ownership of a `String`.
/// Use [`Self::into_owned`] to keep a value beyond its input's lifetime.
///
/// `Value::Float` is used for locale-aware default interpolation paths.
/// [`Value::Number`] can also originate directly from an owned or borrowed
/// [`Decimal`] parameter. Direct decimal parameters retain
/// their sign, magnitude, and trailing zeros.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Value<'a> {
    /// No value.
    Null,
    /// Boolean scalar.
    Bool(bool),
    /// Integer scalar.
    Int(i64),
    /// Floating-point scalar.
    Float(f64),
    /// UTF-8 input borrowed for one call or stored as an owned string.
    Str(Cow<'a, str>),
    /// String resolved by the `string` function, retaining direction metadata.
    String(ResolvedString),
    /// Reference to a catalog string-pool entry.
    StrRef(StrId),
    /// Fallback expression text from the catalog string pool.
    ///
    /// This preserves the recoverable-error state of a failed declaration so
    /// the value can render its fallback while remaining ineligible for
    /// selector matching.
    Fallback(StrId),
    /// Expression fallback produced by a function-resolution failure.
    ///
    /// This distinct provenance lets later selector projection avoid
    /// re-reporting the failed function as an operand error.
    FunctionFallback(StrId),
    /// Reference to a literal slice in the catalog literal blob.
    LitRef {
        /// Offset into literal blob bytes.
        off: u32,
        /// Length in bytes.
        len: u32,
    },
    /// A number resolved by a built-in numeric function or created from a
    /// direct [`Decimal`] parameter.
    Number(ResolvedNumber),
    /// A resolved formatter value that retains its semantic source for a
    /// subsequent annotation while exposing its formatted presentation.
    Formatted(Box<ResolvedFormatted>),
    #[cfg(any(test, feature = "conformance"))]
    /// A value resolved by the test-only `test:select` function.
    ///
    /// The private payload preserves the function's selected precision across
    /// aliases and reannotations. Raw strings continue to follow ordinary
    /// string/numeric conversion rules.
    ResolvedSelect(Box<ResolvedSelect>),
}

/// Stored presentation carried by [`Value::Formatted`].
///
/// When a host receives this operand, [`Self::text`] gives the localized
/// text. For parts during rendering see [`parts::FormattedValue`](crate::parts::FormattedValue).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFormatted {
    pub(crate) source: OwnedValue,
    pub(crate) formatted: String,
    pub(crate) direction: ValueDirection,
    pub(crate) presentation: ResolvedPresentation,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ResolvedPresentation {
    Percent {
        selection: ResolvedNumber,
        layout: NumberLayout,
    },
    #[cfg(feature = "currency")]
    Currency {
        options: ResolvedCurrencyOptions,
        layout: CurrencyLayout,
    },
    #[cfg(feature = "datetime")]
    DateTime {
        operand: (DateTime<Iso>, UtcOffset),
        parts: Vec<DateTimePart>,
    },
}

/// Scientific notation and non-finite values use ASCII punctuation.
/// ICU percent patterns localize separators but preserve the digit count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumberLayout {
    Ascii,
    Localized { integer_digits: u16 },
}

/// Byte range of a semantic field within the stored text. Gaps are literals.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(feature = "datetime")]
pub(crate) struct DateTimePart {
    pub(crate) kind: super::vm::FormatFieldKind<'static>,
    pub(crate) range: Range<usize>,
}

/// Byte ranges within the stored presentation, after ICU rounds the amount.
/// The sign surrounds the entire pattern, including its currency affixes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg(feature = "currency")]
pub(crate) struct CurrencyLayout {
    pub(crate) integer: Range<usize>,
    pub(crate) fraction: Range<usize>,
    pub(crate) prefix: u16,
    pub(crate) suffix: u16,
    pub(crate) sign: Sign,
}

/// Currency options retained across annotations of a resolved currency value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "currency")]
pub(crate) struct ResolvedCurrencyOptions {
    pub(crate) code: CurrencyType,
    pub(crate) display: CurrencyDisplay,
    pub(crate) sign: CurrencySign,
    pub(crate) fraction_digits: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "currency")]
pub(crate) enum CurrencyDisplay {
    Symbol,
    NarrowSymbol,
    Code,
    Name,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(feature = "currency")]
pub(crate) enum CurrencySign {
    Standard,
    Accounting,
}

impl ResolvedFormatted {
    pub(crate) fn from_parts(
        source: OwnedValue,
        formatted: String,
        presentation: ResolvedPresentation,
    ) -> Self {
        Self {
            source,
            formatted,
            presentation,
            direction: ValueDirection::Unspecified,
        }
    }

    pub(crate) fn kind(&self) -> super::vm::FormattedValueKind {
        use super::vm::FormattedValueKind;
        match self.presentation {
            ResolvedPresentation::Percent { .. } => FormattedValueKind::Number,
            #[cfg(feature = "currency")]
            ResolvedPresentation::Currency { .. } => FormattedValueKind::Number,
            #[cfg(feature = "datetime")]
            ResolvedPresentation::DateTime { .. } => FormattedValueKind::DateTime,
        }
    }

    pub(crate) fn selection(&self) -> Option<&ResolvedNumber> {
        match &self.presentation {
            ResolvedPresentation::Percent { selection, .. } => Some(selection),
            #[cfg(any(feature = "datetime", feature = "currency"))]
            _ => None,
        }
    }

    /// Return the formatted presentation before applying `u:dir` isolation.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.formatted
    }
}

impl Value<'_> {
    /// Move the value into independent storage, copying only borrowed text.
    #[must_use]
    pub fn into_owned(self) -> OwnedValue {
        match self {
            Self::Str(text) => Value::Str(Cow::Owned(text.into_owned())),
            Self::Null => Value::Null,
            Self::Bool(v) => Value::Bool(v),
            Self::Int(v) => Value::Int(v),
            Self::Float(v) => Value::Float(v),
            Self::String(v) => Value::String(v),
            Self::StrRef(id) => Value::StrRef(id),
            Self::Fallback(id) => Value::Fallback(id),
            Self::FunctionFallback(id) => Value::FunctionFallback(id),
            Self::LitRef { off, len } => Value::LitRef { off, len },
            Self::Number(v) => Value::Number(v),
            Self::Formatted(v) => Value::Formatted(v),
            #[cfg(any(test, feature = "conformance"))]
            Self::ResolvedSelect(v) => Value::ResolvedSelect(v),
        }
    }

    pub(crate) fn direction(&self) -> ValueDirection {
        match self {
            Self::String(value) => value.direction,
            Self::Number(value) => value.direction,
            Self::Formatted(value) => value.direction,
            _ => ValueDirection::Unspecified,
        }
    }

    pub(crate) fn is_fallback(&self) -> bool {
        matches!(self, Self::Fallback(_) | Self::FunctionFallback(_))
    }
}

/// String payload of [`Value::String`] after a `:string` annotation.
/// Read the original spelling with [`Self::text`].
///
/// Selection compares strings in Unicode Normalization Form C (NFC).
/// Formatting and [`Self::text`] preserve the original sequence of code points.
#[derive(Debug, Clone)]
pub struct ResolvedString {
    /// Raw resolved text before applying direction metadata.
    text: ResolvedStringText,
    /// Direction requested by the string function.
    pub(crate) direction: ValueDirection,
}

const INLINE_STRING_CAPACITY: usize = 24;

#[derive(Debug, Clone)]
enum ResolvedStringText {
    Inline {
        len: u8,
        bytes: [u8; INLINE_STRING_CAPACITY],
    },
    Integer {
        value: i64,
        len: u8,
        bytes: [u8; 20],
    },
    Heap(Box<str>),
}

/// Isolation requested by an annotation, independent of the semantic value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueDirection {
    /// No annotation requested isolation.
    Unspecified,
    /// Automatic direction selection.
    Auto,
    /// Left-to-right isolation.
    Ltr,
    /// Right-to-left isolation.
    Rtl,
}

impl ResolvedString {
    pub(crate) fn from_borrowed(text: &str, direction: ValueDirection) -> Self {
        let text = if text.len() <= INLINE_STRING_CAPACITY {
            let mut bytes = [0; INLINE_STRING_CAPACITY];
            bytes[..text.len()].copy_from_slice(text.as_bytes());
            ResolvedStringText::Inline {
                len: u8::try_from(text.len()).expect("inline string length fits in u8"),
                bytes,
            }
        } else {
            ResolvedStringText::Heap(text.into())
        };
        Self { text, direction }
    }

    pub(crate) fn from_owned(text: String, direction: ValueDirection) -> Self {
        if text.len() <= INLINE_STRING_CAPACITY {
            return Self::from_borrowed(&text, direction);
        }
        Self {
            text: ResolvedStringText::Heap(text.into_boxed_str()),
            direction,
        }
    }

    pub(crate) fn from_integer(text: &str, value: i64, direction: ValueDirection) -> Self {
        let mut bytes = [0; 20];
        bytes[..text.len()].copy_from_slice(text.as_bytes());
        Self {
            text: ResolvedStringText::Integer {
                value,
                len: u8::try_from(text.len()).expect("integer text length fits in u8"),
                bytes,
            },
            direction,
        }
    }

    pub(crate) fn integer_hint(&self) -> Option<i64> {
        match self.text {
            ResolvedStringText::Integer { value, .. } => Some(value),
            ResolvedStringText::Inline { .. } | ResolvedStringText::Heap(_) => None,
        }
    }

    /// Return the resolved text before applying direction metadata.
    ///
    /// Isolation controls supplied in the input remain part of the text.
    /// Controls added by the formatter are emitted separately through
    /// [`super::FormatSink::bidi_isolation`].
    #[must_use]
    pub fn text(&self) -> &str {
        match &self.text {
            ResolvedStringText::Inline { len, bytes } => {
                core::str::from_utf8(&bytes[..usize::from(*len)])
                    .expect("inline resolved strings originate from UTF-8")
            }
            ResolvedStringText::Integer { len, bytes, .. } => {
                core::str::from_utf8(&bytes[..usize::from(*len)])
                    .expect("resolved integer strings contain ASCII")
            }
            ResolvedStringText::Heap(text) => text,
        }
    }
}

impl PartialEq for ResolvedString {
    fn eq(&self, other: &Self) -> bool {
        self.direction == other.direction && self.text() == other.text()
    }
}

impl Eq for ResolvedString {}

#[cfg(any(test, feature = "conformance"))]
/// Inspect [`Value::ResolvedSelect`] with [`Self::text`] in `test:select` conformance tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSelect {
    text: String,
}

#[cfg(any(test, feature = "conformance"))]
impl ResolvedSelect {
    pub(crate) fn new(text: String) -> Self {
        Self { text }
    }

    /// Return the resolved selector text without applying another function.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}

/// The operand in [`Value::Number`] after a numeric annotation or decimal input.
///
/// In a custom host, call [`Self::text`] to read the number before localization.
//
// The fields stay private so hosts cannot accidentally manufacture a value
// whose options and numeric payload disagree. The runtime uses this value to
// carry an exact integer or decimal through subsequent annotations.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedNumber {
    pub(crate) value: NumberValue,
    pub(crate) format: NumberFormatOptions,
    pub(crate) direction: ValueDirection,
    pub(crate) selection: NumberSelection,
    /// Whether a `select` option was explicitly resolved for this value.
    pub(crate) has_explicit_select: bool,
    // Bare integers use automatic bidi isolation even when their magnitude
    // requires decimal storage. Applying a numeric annotation resolves it.
    pub(crate) is_integer_input: bool,
}

/// Exact numeric payload retained by [`ResolvedNumber`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NumberValue {
    /// Exact signed integer payload.
    Integer(i64),
    /// Exact finite decimal payload.
    Decimal(Box<Decimal>),
    /// A floating-point non-finite value retained for compatibility with the
    /// existing runtime rendering behavior.
    NonFinite(f64),
}

/// Parsed options needed to render a resolved number. Keeping these values
/// parsed makes default interpolation infallible after a function call has
/// validated the merged option set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NumberFormatOptions {
    pub(crate) minimum_fraction_digits: Option<u8>,
    pub(crate) maximum_fraction_digits: Option<u8>,
    pub(crate) minimum_significant_digits: Option<NonZeroU8>,
    pub(crate) maximum_significant_digits: Option<NonZeroU8>,
    pub(crate) minimum_integer_digits: Option<u8>,
    pub(crate) numbering_system: Option<NumberingSystem>,
    pub(crate) style: NumberStyle,
    pub(crate) sign_display: SignDisplay,
    pub(crate) notation: NumberNotation,
    pub(crate) grouping: NumberGrouping,
}

impl NumberFormatOptions {
    pub(crate) const DEFAULT: Self = Self {
        minimum_fraction_digits: None,
        maximum_fraction_digits: None,
        minimum_significant_digits: None,
        maximum_significant_digits: None,
        minimum_integer_digits: None,
        numbering_system: None,
        style: NumberStyle::Decimal,
        sign_display: SignDisplay::Auto,
        notation: NumberNotation::Standard,
        grouping: NumberGrouping::Auto,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumberStyle {
    Decimal,
    Percent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumberNotation {
    Standard,
    Scientific,
    Engineering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumberGrouping {
    Auto,
    Always,
    Never,
    Min2,
}

/// Selection provenance retained with a resolved number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NumberSelection {
    /// No selection annotation was involved.
    None,
    /// The value came from a plural selection annotation.
    Plural,
    /// The value came from an ordinal selection annotation.
    Ordinal,
    /// The value came from an exact selection annotation.
    Exact,
    /// A variable selection annotation reported `BadOption` and cannot be
    /// used to match a later selection.
    Invalid,
}

impl ResolvedNumber {
    fn decimal_input(value: Decimal) -> Self {
        Self::new(
            NumberValue::Decimal(Box::new(value)),
            NumberFormatOptions::DEFAULT,
            NumberSelection::None,
            false,
        )
    }

    pub(crate) fn new(
        value: NumberValue,
        format: NumberFormatOptions,
        selection: NumberSelection,
        has_explicit_select: bool,
    ) -> Self {
        Self {
            value,
            format,
            selection,
            has_explicit_select,
            is_integer_input: false,
            direction: ValueDirection::Unspecified,
        }
    }

    /// Return the exact finite numeric value as an ASCII decimal string.
    ///
    /// The returned text contains no locale formatting, grouping, or
    /// annotation options, and preserves a decimal payload's scale and sign.
    /// This text is distinct from the canonical serialization used by numeric
    /// exact selection. Hosts can use it when handling a [`Value::Number`]
    /// operand without depending on the runtime's private numeric payload.
    #[must_use]
    pub fn text(&self) -> String {
        match &self.value {
            NumberValue::Integer(value) => value.to_string(),
            NumberValue::Decimal(value) => value.to_string(),
            NumberValue::NonFinite(value) => value.to_string(),
        }
    }
}

/// Error from [`MessageArgs::insert`] or [`MessageArgs::push`] for a name absent from the catalog string pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgNameError {
    name: String,
}

impl ArgNameError {
    /// Returns the unknown argument name.
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for ArgNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown argument name {}", self.name)
    }
}

impl Error for ArgNameError {}

/// Convenience argument buffer that resolves `&str` names through a borrowed
/// catalog and stores the resulting [`StrId`] pairs for reuse.
///
/// The buffer can borrow text alongside its catalog. Pass a `String` by
/// value to move it into the buffer, or a `&str` to borrow it.
/// [`MessageArgs::insert`] and [`MessageArgs::push`] compare names using Unicode
/// canonical equivalence (NFC). Case and argument values are preserved.
/// Pass this buffer directly as [`Args`] to resolve alternate spellings in
/// a catalog. The raw ID pairs from [`Self::as_slice`] use exact IDs.
///
/// ```rust,no_run
/// use message_format::host::{Program, MessageArgs};
///
/// # fn build_args(catalog: &Program) -> Result<MessageArgs<'_>, message_format::host::ArgNameError> {
/// let mut args = MessageArgs::new(catalog);
/// args.insert("name", "Ada")?;
/// args.insert("count", 3_i64)?;
/// # Ok(args)
/// # }
/// ```
#[derive(Debug)]
pub struct MessageArgs<'a> {
    catalog: &'a Program,
    values: Vec<(StrId, Value<'a>)>,
}

impl<'a> MessageArgs<'a> {
    /// Creates an empty argument buffer bound to one catalog.
    pub fn new(catalog: &'a Program) -> Self {
        Self {
            catalog,
            values: Vec::new(),
        }
    }

    /// Creates an empty argument buffer with reserved capacity.
    pub fn with_capacity(catalog: &'a Program, capacity: usize) -> Self {
        Self {
            catalog,
            values: Vec::with_capacity(capacity),
        }
    }

    /// Inserts or replaces one argument by name.
    ///
    /// Returns the previous value when the same argument name was already set.
    pub fn insert(
        &mut self,
        name: &str,
        value: impl Into<Value<'a>>,
    ) -> Result<Option<Value<'a>>, ArgNameError> {
        let key = self
            .catalog
            .argument_id(name)
            .ok_or_else(|| ArgNameError { name: name.into() })?;
        Ok(self.insert_id(key, value.into()))
    }

    /// Appends one argument by name and ignores any replaced value.
    pub fn push(&mut self, name: &str, value: impl Into<Value<'a>>) -> Result<(), ArgNameError> {
        let _ = self.insert(name, value)?;
        Ok(())
    }

    /// Inserts or replaces one argument by its exact string ID.
    ///
    /// When looking up a value, an exact ID takes precedence over any
    /// canonically equivalent name.
    pub fn insert_id(&mut self, key: StrId, value: Value<'a>) -> Option<Value<'a>> {
        if let Some((_, existing)) = self.values.iter_mut().find(|(id, _)| *id == key) {
            return Some(core::mem::replace(existing, value));
        }
        self.values.push((key, value));
        None
    }

    /// Removes all buffered arguments without releasing the backing allocation.
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// Returns the buffered `(StrId, Value<'a>)` pairs as a slice.
    pub fn as_slice(&self) -> &[(StrId, Value<'a>)] {
        self.values.as_slice()
    }

    /// Consumes the buffer. Borrowed strings still refer to their input.
    pub fn into_vec(self) -> Vec<(StrId, Value<'a>)> {
        self.values
    }
}

impl Program {
    // Resolve all canonically equivalent spellings to the same pool entry.
    pub(crate) fn argument_id(&self, name: &str) -> Option<StrId> {
        let normalized = normalized_name(name);
        if let Some(id) = self.string_id(&normalized) {
            return Some(id);
        }
        // The compiler preserves the original spelling of source variables.
        let nfc = ComposingNormalizer::new_nfc();
        (0..self.string_count()).find_map(|index| {
            let id = StrId::try_from(index).ok()?;
            let candidate = self.pool_string_opt(id)?;
            (!candidate.is_ascii() && nfc.normalize_iter(candidate.chars()).eq(normalized.chars()))
                .then_some(id)
        })
    }

    // Compare just the supplied names when an exact ID misses. This also
    // covers different spellings of one variable within the same message.
    pub(crate) fn equivalent_argument<'a>(
        &self,
        key: StrId,
        mut values: impl Iterator<Item = (StrId, &'a Value<'a>)>,
    ) -> Option<&'a Value<'a>> {
        let name = self.pool_string_opt(key)?;
        let ascii = name.is_ascii();
        let nfc = ComposingNormalizer::new_nfc();
        values.find_map(|(id, value)| {
            let candidate = self.pool_string_opt(id)?;
            if ascii && candidate.is_ascii() {
                return None;
            }
            nfc.normalize_iter(name.chars())
                .eq(nfc.normalize_iter(candidate.chars()))
                .then_some(value)
        })
    }
}

/// Argument lookup interface keyed by catalog string-pool id.
///
/// Resolve argument names to [`StrId`] once from a [`Program`]
/// and reuse those ids across formatting calls.
pub trait Args {
    /// Returns a borrowed value for a given argument ID. Any text in the
    /// value only needs to live as long as this borrow.
    fn get_ref(&self, key: StrId) -> Option<&Value<'_>>;
}

impl Args for [(StrId, Value<'_>)] {
    fn get_ref(&self, key: StrId) -> Option<&Value<'_>> {
        self.iter()
            .find_map(|(id, value)| (*id == key).then_some(value))
    }
}

impl Args for Vec<(StrId, Value<'_>)> {
    fn get_ref(&self, key: StrId) -> Option<&Value<'_>> {
        Args::get_ref(self.as_slice(), key)
    }
}

impl Args for BTreeMap<StrId, Value<'_>> {
    fn get_ref(&self, key: StrId) -> Option<&Value<'_>> {
        self.get(&key)
    }
}

impl<const N: usize> Args for [(StrId, Value<'_>); N] {
    fn get_ref(&self, key: StrId) -> Option<&Value<'_>> {
        Args::get_ref(self.as_slice(), key)
    }
}

impl Args for MessageArgs<'_> {
    fn get_ref(&self, key: StrId) -> Option<&Value<'_>> {
        if let Some(value) = Args::get_ref(self.values.as_slice(), key) {
            return Some(value);
        }
        self.catalog
            .equivalent_argument(key, self.values.iter().map(|(id, value)| (*id, value)))
    }
}

impl From<String> for Value<'_> {
    fn from(value: String) -> Self {
        Self::Str(Cow::Owned(value))
    }
}

impl<'a, 's: 'a> From<&'s str> for Value<'a> {
    fn from(value: &'s str) -> Self {
        Self::Str(Cow::Borrowed(value))
    }
}

impl From<bool> for Value<'_> {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

impl From<i64> for Value<'_> {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}

impl From<f64> for Value<'_> {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}

impl Value<'_> {
    pub(crate) fn unsigned(value: u64) -> Self {
        if let Ok(value) = i64::try_from(value) {
            return Self::Int(value);
        }
        let mut number = ResolvedNumber::decimal_input(Decimal::from(value));
        number.is_integer_input = true;
        Self::Number(number)
    }
}

impl From<Decimal> for Value<'_> {
    fn from(value: Decimal) -> Self {
        Self::Number(ResolvedNumber::decimal_input(value))
    }
}

impl From<&Decimal> for Value<'_> {
    fn from(value: &Decimal) -> Self {
        Self::from(value.clone())
    }
}

#[cfg(test)]
mod tests {
    use core::str::FromStr;

    use fixed_decimal::Decimal;

    use super::ValueDirection;
    use super::{ArgNameError, MessageArgs, ResolvedString, ResolvedStringText, Value};
    use crate::runtime::catalog::{MessageEntry, build_catalog};
    use alloc::{format, string::ToString};

    fn test_catalog() -> crate::runtime::Program {
        crate::runtime::Program::from_bytes(&build_catalog(
            &["main"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &[0x20, 0, 0, 0, 0, 0],
        ))
        .expect("catalog")
    }

    #[test]
    fn message_args_resolves_and_replaces_values() {
        let catalog = test_catalog();
        let mut args = MessageArgs::new(&catalog);

        assert!(args.insert("main", "hello").expect("insert").is_none());
        let replaced = args
            .insert("main", "bye")
            .expect("replace")
            .expect("old value");

        assert_eq!(replaced, Value::from("hello"));
        assert_eq!(args.as_slice().len(), 1);
    }

    #[test]
    fn message_args_reports_unknown_names() {
        let catalog = test_catalog();
        let mut args = MessageArgs::new(&catalog);

        let err = args.insert("missing", Value::Null).unwrap_err();
        assert_eq!(
            err,
            ArgNameError {
                name: "missing".to_string()
            }
        );
        assert_eq!(err.name(), "missing");
    }

    #[test]
    fn integer_string_provenance_does_not_affect_equality() {
        for value in [i64::MIN, i64::MAX] {
            let text = value.to_string();
            let hinted = ResolvedString::from_integer(&text, value, ValueDirection::Unspecified);
            let ordinary = ResolvedString::from_borrowed(&text, ValueDirection::Unspecified);
            assert_eq!(hinted, ordinary);
            assert_eq!(hinted.integer_hint(), Some(value));
        }
    }

    #[test]
    fn resolved_string_inline_boundary_counts_utf8_bytes() {
        let inline = "é".repeat(12);
        let heap = format!("{inline}a");
        let inline = ResolvedString::from_borrowed(&inline, ValueDirection::Unspecified);
        let heap = ResolvedString::from_borrowed(&heap, ValueDirection::Unspecified);

        assert!(matches!(inline.text, ResolvedStringText::Inline { .. }));
        assert!(matches!(heap.text, ResolvedStringText::Heap(_)));
        assert_eq!(inline.text(), "éééééééééééé");
        assert_eq!(heap.text(), "ééééééééééééa");
    }

    #[test]
    fn decimal_conversions_preserve_exact_text() {
        for text in ["1.00", "-0.00", "-12345678901234567890.0100"] {
            let decimal = Decimal::from_str(text).expect("decimal");
            let owned = Value::from(decimal.clone());
            let borrowed = Value::from(&decimal);

            let Value::Number(owned) = owned else {
                panic!("decimal must use the resolved number carrier");
            };
            let Value::Number(borrowed) = borrowed else {
                panic!("decimal reference must use the resolved number carrier");
            };
            assert_eq!(owned.text(), text);
            assert_eq!(borrowed.text(), text);
            assert_eq!(owned.format, super::NumberFormatOptions::DEFAULT);
            assert_eq!(owned.selection, super::NumberSelection::None);
            assert!(!owned.has_explicit_select);
        }
    }
}
