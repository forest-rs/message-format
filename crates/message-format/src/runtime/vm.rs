// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Bytecode VM.

use alloc::{
    borrow::Cow,
    boxed::Box,
    string::{String, ToString},
    vec::Vec,
};
use core::fmt;
use core::str;

#[cfg(feature = "icu")]
use super::FormattedNumber;
use fixed_decimal::{Decimal, Sign};
use icu_normalizer::ComposingNormalizer;

use crate::common::text::parse_number_literal_parts;
pub use crate::runtime::schema::{Decoded, FlowKind, Opcode, decode};
use crate::runtime::value::{NumberSelection, NumberValue, ResolvedNumber};
use crate::runtime::{
    catalog::{Catalog, read_i32},
    error::{FormatError, HostCallError, MessageFunctionError, Trap},
    schema::{CaseTable, decode_opcode_and_next_pc},
    value::{Args, OwnedValue, ResolvedString, StrId, Value, ValueDirection},
};

#[derive(Debug)]
pub(super) struct StoredValue {
    value: StoredValueSource,
    id: Option<PartId>,
}

// Both the pool and the append-only value stack live for the whole
// formatting call. An inherited u:id can point straight to its source.
#[derive(Debug, Clone, Copy)]
enum PartId {
    Catalog(StrId),
    Stored(usize),
}

// The only IDs that need scratch space are numeric. Reuse the buffer for
// different IDs and the rendered text for repeated uses of the same value.
#[derive(Default)]
struct PartIdBuffer {
    index: Option<usize>,
    text: String,
}

impl PartIdBuffer {
    fn resolve<'a>(
        &'a mut self,
        id: PartId,
        catalog: &'a Catalog,
        values: &'a [StoredValue],
        args: &'a dyn Args,
    ) -> Option<&'a str> {
        let index = match id {
            PartId::Catalog(key) => return catalog.pool_string_opt(key),
            PartId::Stored(index) => index,
        };
        if self.index != Some(index) {
            let value = values.get(index)?.value(args)?;
            let view = ValueView::from_value(value, catalog)?;
            if let Some(text) = view.display_into(&mut self.text) {
                return Some(text);
            }
            self.index = Some(index);
        }
        Some(&self.text)
    }
}

#[derive(Debug)]
enum StoredValueSource {
    Owned(OwnedValue),
    Argument(StrId),
}

impl StoredValue {
    fn value<'a>(&'a self, args: &'a dyn Args) -> Option<&'a Value<'a>> {
        match &self.value {
            StoredValueSource::Owned(value) => Some(value),
            StoredValueSource::Argument(key) => args.get_ref(*key),
        }
    }
}

fn store_value(values: &mut Vec<StoredValue>, value: OwnedValue) -> usize {
    store_value_with_id(values, value, None)
}

fn store_value_with_id(
    values: &mut Vec<StoredValue>,
    value: OwnedValue,
    id: Option<PartId>,
) -> usize {
    let index = values.len();
    values.push(StoredValue {
        value: StoredValueSource::Owned(value),
        id,
    });
    index
}

fn store_argument(values: &mut Vec<StoredValue>, key: StrId) -> usize {
    let index = values.len();
    values.push(StoredValue {
        value: StoredValueSource::Argument(key),
        id: None,
    });
    index
}

fn stored(values: &[StoredValue], id: usize) -> Result<&StoredValue, FormatError> {
    values
        .get(id)
        .ok_or(FormatError::Trap(Trap::InvalidValueIndex))
}

fn stored_value<'a>(
    values: &'a [StoredValue],
    args: &'a dyn Args,
    id: usize,
) -> Result<&'a Value<'a>, FormatError> {
    stored(values, id)?
        .value(args)
        .ok_or(FormatError::Trap(Trap::InvalidValueIndex))
}

/// Resolved message handle for repeated formatting.
///
/// Get one from [`crate::runtime::Formatter::resolve`].
/// Pass it to [`crate::runtime::Formatter::format_to`] with the same catalog.
///
/// A handle identifies executable code within its catalog. Different message
/// IDs can resolve to equal handles when they share a program. Keep the
/// original message ID for diagnostics or source lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessageHandle {
    pub(crate) entry_pc: u32,
}

/// Options passed to [`Host::call`] for a single function invocation.
///
/// Use [`Catalog::string_id`] to find the key for [`Self::get`].
/// Fallback-valued options are retained privately
/// for provenance but are omitted from [`Self::iter`] and [`Self::get`].
#[derive(Clone, Copy)]
pub struct FunctionOptions<'a>(OptionSource<'a>);

#[derive(Clone, Copy)]
enum OptionSource<'a> {
    Direct(&'a [(u32, Value<'a>)]),
    Stored {
        options: &'a [(u32, usize)],
        values: &'a [StoredValue],
        args: &'a dyn Args,
        #[cfg(feature = "datetime")]
        structured: bool,
    },
}

impl<'a> FunctionOptions<'a> {
    /// Construct an option view from variable-valued runtime pairs.
    ///
    /// Every supplied key is dynamic, including keys whose values are
    /// fallbacks. Literal options are stored separately in the catalog's
    /// function entry.
    #[must_use]
    pub fn new(raw: &'a [(u32, Value<'a>)]) -> Self {
        Self(OptionSource::Direct(raw))
    }

    fn from_stored(
        options: &'a [(u32, usize)],
        values: &'a [StoredValue],
        args: &'a dyn Args,
        _structured: bool,
    ) -> Self {
        Self(OptionSource::Stored {
            options,
            values,
            args,
            #[cfg(feature = "datetime")]
            structured: _structured,
        })
    }

    // Only the VM knows when a call is exclusively for plain text. Direct
    // callers can send the resolved value to a structured sink later.
    #[cfg(feature = "datetime")]
    pub(crate) fn needs_fields(self) -> bool {
        !matches!(
            self.0,
            OptionSource::Stored {
                structured: false,
                ..
            }
        )
    }

    fn raw_len(self) -> usize {
        match self.0 {
            OptionSource::Direct(raw) => raw.len(),
            OptionSource::Stored { options, .. } => options.len(),
        }
    }

    fn raw_at(self, index: usize) -> Option<(u32, &'a Value<'a>)> {
        match self.0 {
            OptionSource::Direct(raw) => raw.get(index).map(|(key, value)| (*key, value)),
            OptionSource::Stored {
                options,
                values,
                args,
                ..
            } => {
                let (key, id) = *options.get(index)?;
                Some((key, values.get(id)?.value(args)?))
            }
        }
    }

    /// Iterate over resolved, non-fallback options.
    pub fn iter(self) -> FunctionOptionsIter<'a> {
        FunctionOptionsIter {
            options: self,
            index: 0,
        }
    }

    /// Whether the view contains no resolved option values.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.iter().next().is_none()
    }

    /// Number of resolved, non-fallback options.
    #[must_use]
    pub fn len(self) -> usize {
        self.iter().count()
    }

    /// Return a resolved option by key.
    #[must_use]
    pub fn get(self, key: u32) -> Option<&'a Value<'a>> {
        self.iter()
            .find_map(|(candidate, value)| (candidate == key).then_some(value))
    }

    /// Include unresolved options when checking how a key was supplied.
    pub(super) fn raw(self) -> impl Iterator<Item = (u32, &'a Value<'a>)> {
        (0..self.raw_len()).filter_map(move |index| self.raw_at(index))
    }

    /// Whether this call supplied a runtime option with `key`.
    #[must_use]
    pub fn was_dynamic(self, key: u32) -> bool {
        self.raw().any(|(candidate, _)| candidate == key)
    }

    /// Whether the runtime option with `key` resolved to a fallback.
    #[must_use]
    pub fn was_unresolved(self, key: u32) -> bool {
        self.raw()
            .any(|(candidate, value)| candidate == key && value.is_fallback())
    }

    #[cfg(feature = "icu")]
    pub(crate) fn has_raw_options(self) -> bool {
        self.raw_len() != 0
    }
}

impl fmt::Debug for FunctionOptions<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.raw()).finish()
    }
}

/// Key and value pairs returned by [`FunctionOptions::iter`].
#[derive(Debug)]
pub struct FunctionOptionsIter<'a> {
    options: FunctionOptions<'a>,
    index: usize,
}

impl<'a> Iterator for FunctionOptionsIter<'a> {
    type Item = (u32, &'a Value<'a>);

    fn next(&mut self) -> Option<Self::Item> {
        while let Some((key, value)) = self.options.raw_at(self.index) {
            self.index += 1;
            if !value.is_fallback() {
                return Some((key, value));
            }
        }
        None
    }
}

impl<'a> IntoIterator for FunctionOptions<'a> {
    type Item = (u32, &'a Value<'a>);
    type IntoIter = FunctionOptionsIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl MessageHandle {
    /// Resolve a message id directly from a catalog.
    pub fn from_catalog(catalog: &Catalog, message_id: &str) -> Result<Self, FormatError> {
        let entry_pc = catalog
            .message_pc(message_id)
            .ok_or_else(|| FormatError::UnknownMessageId(message_id.to_string()))?;
        Ok(Self { entry_pc })
    }
}

/// Host callback interface for function calls.
///
/// Implement this trait to provide function behavior for [`Opcode::CallFunc`].
/// The VM also consults [`Host::format_default_to`] for plain interpolation output.
///
/// Operands and dynamic options can borrow caller text during a callback.
/// Return an [`OwnedValue`] so that storing a result cannot retain an input
/// borrow. To return an input unchanged, use `value.clone().into_owned()`.
pub trait Host {
    /// Catalog-specific data computed once and reused across format calls.
    type CatalogIndex;

    /// Formatting locale for structured string expressions, if known.
    ///
    /// A bare string or literal expression uses this locale for its
    /// [`FormattedValue::locale`] metadata. It implies no text direction.
    /// Hosts that do not supply a locale leave the field empty.
    fn locale(&self) -> Option<&crate::Locale> {
        None
    }

    /// Direction shared by the message and locale-formatted output, when known.
    ///
    /// Default isolation leaves left-to-right numbers and dates in a
    /// left-to-right message alone. It isolates right-to-left output and
    /// uses first-strong isolation when this returns `None`. Raw text has
    /// unknown direction regardless of locale. Explicit `u:dir` takes priority.
    fn locale_direction(&self) -> Option<FormatDirection> {
        None
    }

    /// Pre-compute catalog-specific data for this host.
    ///
    /// Called once by [`Formatter::new`](crate::runtime::Formatter::new) and stored for the lifetime of the
    /// formatter.  Implementations that do not need catalog data should use
    /// `type CatalogIndex = ();` and return `Ok(())`.
    fn index(&mut self, catalog: &Catalog) -> Result<Self::CatalogIndex, FormatError>;

    /// Report whether `fn_id` names a function provided by this host.
    ///
    /// Returning `None` means that availability can only be determined by
    /// calling the function. The VM uses a definite `Some(false)` to report an
    /// unknown function even when operand failure prevents the call itself.
    fn function_is_known(
        &self,
        _catalog: &Catalog,
        _index: &Self::CatalogIndex,
        _fn_id: u16,
    ) -> Option<bool> {
        None
    }

    /// Return the diagnostic produced when a known function cannot be called
    /// because its operand was unresolved.
    ///
    /// The default preserves custom-host behavior that can only determine
    /// operand validity by entering [`Host::call`].
    fn unresolved_operand_error(
        &self,
        _catalog: &Catalog,
        _index: &Self::CatalogIndex,
        _fn_id: u16,
    ) -> Option<MessageFunctionError> {
        None
    }

    /// Call function id with positional args and `(key, value)` options.
    ///
    /// Recoverable function diagnostics are reported through `on_error`; a
    /// host may still return a value when formatting can continue.
    fn call(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError>;

    /// Call a function whose result is immediately interpolated.
    ///
    /// The default returns the resolved value for the VM to format. Hosts may
    /// instead write one expression to `sink` and return `None`, avoiding an
    /// owned intermediate value. The VM only uses this path for unstructured
    /// output; values retained by declarations and selectors still use
    /// [`Host::call`].
    fn call_to(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
        _sink: &mut dyn FormatSink,
    ) -> Result<Option<OwnedValue>, HostCallError> {
        self.call(catalog, index, fn_id, args, opts, on_error)
            .map(Some)
    }

    /// Call function id for selection (e.g. plural/ordinal category).
    ///
    /// The default delegates to [`call`](Host::call). Hosts may override this
    /// to return `Value::StrRef` for known categories, avoiding allocation.
    /// Recoverable diagnostics are reported through `on_error`.
    /// Returning [`Value::Null`] disables matching and makes the VM select the
    /// default arm; this is useful when a recoverable option error leaves a
    /// value suitable for formatting but not for selection.
    fn call_select(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        self.call(catalog, index, fn_id, args, opts, on_error)
    }

    /// Project an already resolved and prechecked declaration value for
    /// keyword selection.
    ///
    /// The default delegates to [`Host::call_select`] with one argument and
    /// no dynamic options. Hosts may override this to bypass ordinary call
    /// setup when the value retains everything needed for selection.
    fn project_select(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        value: &Value<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        self.call_select(
            catalog,
            index,
            fn_id,
            core::slice::from_ref(value),
            FunctionOptions::new(&[]),
            on_error,
        )
    }

    /// Optionally format a value for default interpolation.
    ///
    /// Return `Some(String)` to override how this value is rendered by `{ $var }`.
    fn format_default(
        &mut self,
        _catalog: &Catalog,
        _index: &Self::CatalogIndex,
        _value: &Value<'_>,
    ) -> Option<String> {
        None
    }

    /// Write a host-specific default interpolation directly to `sink`.
    ///
    /// The default preserves [`Host::format_default`] behavior. Return `true`
    /// after handling the value and writing any output; return `false`
    /// without writing when the VM should use its built-in rendering. Hosts
    /// can override this entry point to avoid allocating an owned string.
    fn format_default_to(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        value: &Value<'_>,
        sink: &mut dyn FormatSink,
    ) -> bool {
        let Some(formatted) = self.format_default(catalog, index, value) else {
            return false;
        };
        sink.expression(&formatted);
        true
    }
}

/// Delegating implementation for boxed hosts
impl<H: Host + ?Sized> Host for Box<H> {
    type CatalogIndex = H::CatalogIndex;

    fn locale(&self) -> Option<&crate::Locale> {
        H::locale(self)
    }

    fn locale_direction(&self) -> Option<FormatDirection> {
        H::locale_direction(self)
    }

    fn index(&mut self, catalog: &Catalog) -> Result<Self::CatalogIndex, FormatError> {
        H::index(self, catalog)
    }

    fn function_is_known(
        &self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
    ) -> Option<bool> {
        H::function_is_known(self, catalog, index, fn_id)
    }

    fn unresolved_operand_error(
        &self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
    ) -> Option<MessageFunctionError> {
        H::unresolved_operand_error(self, catalog, index, fn_id)
    }

    fn call(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        H::call(self, catalog, index, fn_id, args, opts, on_error)
    }

    fn call_to(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
        sink: &mut dyn FormatSink,
    ) -> Result<Option<OwnedValue>, HostCallError> {
        H::call_to(self, catalog, index, fn_id, args, opts, on_error, sink)
    }

    fn call_select(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        H::call_select(self, catalog, index, fn_id, args, opts, on_error)
    }

    fn project_select(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        fn_id: u16,
        value: &Value<'_>,
        on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        H::project_select(self, catalog, index, fn_id, value, on_error)
    }

    fn format_default(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        value: &Value<'_>,
    ) -> Option<String> {
        H::format_default(self, catalog, index, value)
    }

    fn format_default_to(
        &mut self,
        catalog: &Catalog,
        index: &Self::CatalogIndex,
        value: &Value<'_>,
        sink: &mut dyn FormatSink,
    ) -> bool {
        H::format_default_to(self, catalog, index, value, sink)
    }
}

/// Pass to [`crate::runtime::Formatter::new`] to render text, arguments and
/// markup without registering functions. Function calls report
/// [`FormatError::UnknownFunction`].
#[derive(Debug, Default)]
pub struct NoopHost;

impl Host for NoopHost {
    type CatalogIndex = ();

    fn index(&mut self, _catalog: &Catalog) -> Result<(), FormatError> {
        Ok(())
    }

    fn function_is_known(
        &self,
        _catalog: &Catalog,
        _index: &Self::CatalogIndex,
        _fn_id: u16,
    ) -> Option<bool> {
        Some(false)
    }

    fn call(
        &mut self,
        _catalog: &Catalog,
        _index: &(),
        fn_id: u16,
        _args: &[Value<'_>],
        _opts: FunctionOptions<'_>,
        _on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        Err(HostCallError::UnknownFunction { fn_id })
    }
}

/// Wrapper that turns a closure into a [`Host`] with no catalog index.
///
/// Pass to [`crate::runtime::Formatter::new`] for a host that only needs [`Host::call`].
#[expect(missing_debug_implementations, reason = "Can't Debug an FnMut")]
pub struct HostFn<F>(pub F)
where
    F: FnMut(u16, &[Value<'_>], FunctionOptions<'_>) -> Result<OwnedValue, HostCallError>;

impl<F> Host for HostFn<F>
where
    F: FnMut(u16, &[Value<'_>], FunctionOptions<'_>) -> Result<OwnedValue, HostCallError>,
{
    type CatalogIndex = ();

    fn index(&mut self, _catalog: &Catalog) -> Result<(), FormatError> {
        Ok(())
    }

    fn call(
        &mut self,
        _catalog: &Catalog,
        _index: &(),
        fn_id: u16,
        args: &[Value<'_>],
        opts: FunctionOptions<'_>,
        _on_error: &mut dyn FnMut(MessageFunctionError),
    ) -> Result<OwnedValue, HostCallError> {
        (self.0)(fn_id, args, opts)
    }
}

/// A complete expression passed to [`FormatSink::expression_write`].
///
/// Call [`Self::write_to`] to append it directly to a text buffer.
///
/// This object-safe interface lets a host supply an existing formatter without
/// routing it through [`fmt::Arguments`]. Writers must produce identical text
/// for both destinations and propagate destination errors. They must succeed
/// when writing to an infallible string destination.
pub trait ExpressionWriter {
    /// Write all chunks of this expression into a general text destination.
    fn write_to(&self, output: &mut dyn fmt::Write) -> fmt::Result;

    /// Write into a concrete string destination.
    ///
    /// The default delegates to [`Self::write_to`]. Formatters with generic
    /// writer implementations may override this to avoid dynamic dispatch on
    /// each chunk written into the string.
    fn write_to_string(&self, output: &mut String) -> fmt::Result {
        self.write_to(output)
    }
}

/// Sink for structured formatting output.
///
#[cfg_attr(
    feature = "icu",
    doc = "Pass a sink to [`crate::Formatter::stream_to`] with named arguments or [`crate::PreparedMessage::stream_to`] with positional values."
)]
/// With a custom host, use [`crate::runtime::Formatter::format_to`].
///
/// Return `true` from [`Self::wants_structured_output`] and override
/// [`Self::formatted_value`] to inspect localized fields. See [`FormatField`]
/// for a working example.
///
/// Event ordering matches message execution order. String-oriented sinks usually
/// concatenate [`Self::literal`] and [`Self::expression`] and either ignore or
/// reinterpret markup callbacks. Rich sinks should preserve
/// [`Self::markup_open`] / [`Self::markup_close`] boundaries and associated
/// [`FormatOption`] values.
///
/// A `String` sink appends literal and expression text and ignores markup.
/// Collect recoverable errors separately with a [`DiagnosticsSink`].
pub trait FormatSink {
    /// Whether this sink wants semantic formatting events.
    ///
    /// The default keeps ordinary string formatting on its allocation-free
    /// path. Rich sinks should return `true` and implement the semantic
    /// callbacks below. Keep this preference consistent throughout a
    /// formatting call so declarations can retain fields for later use.
    fn wants_structured_output(&self) -> bool {
        false
    }

    /// Whether a structured sink needs the individual fields of a number.
    ///
    /// Return `false` to style or identify a whole amount without collecting
    /// digits, separators or currency symbols separately. The built-in host
    /// still delivers the complete text, locale, direction and any ID through
    /// [`Self::formatted_value`], with an empty [`FormattedValue::fields`].
    /// This applies to numbers, percentages and currencies. Date and time
    /// fields are unaffected. Forwarding sinks should delegate this method.
    ///
    /// Defaults to `true`. Only consulted for structured output.
    fn wants_number_fields(&self) -> bool {
        true
    }

    /// Literal text from the message pattern.
    fn literal(&mut self, s: &str);
    /// Expression output (variable interpolation, literal expressions, function results).
    fn expression(&mut self, s: &str);

    /// Formatted expression output that may be written directly to the sink.
    ///
    /// The default preserves the single-expression callback contract by
    /// materializing the formatted text before calling [`Self::expression`].
    /// Sinks that can consume [`fmt::Arguments`] directly may override this to
    /// avoid the temporary string.
    fn expression_fmt(&mut self, args: fmt::Arguments<'_>) {
        self.expression(&alloc::fmt::format(args));
    }

    /// Write one complete expression through a formatter-independent writer.
    ///
    /// Invoke one of `value`'s writing methods exactly once. It may emit multiple
    /// chunks, including no chunks for an empty expression; they all belong to
    /// this one expression. The writer is consumed synchronously.
    ///
    /// The default materializes the complete text, then calls
    /// [`Self::expression`] once. Text sinks may override this to write directly
    /// into their output, using [`ExpressionWriter::write_to_string`] for a
    /// concrete string or [`ExpressionWriter::write_to`] for other destinations.
    /// Forwarding sinks should delegate this method to their wrapped sink.
    ///
    /// ICU built-ins use this method instead of [`Self::expression_fmt`]. Sinks
    /// that override only `expression_fmt` retain correct output through this
    /// default, but should also override this method to preserve direct writing
    /// and any instrumentation specific to their formatting hook. Structured
    /// output still uses [`Self::formatted_value`] with its existing metadata.
    ///
    /// # Panics
    ///
    /// The default panics if the writer fails with its infallible string
    /// destination.
    fn expression_write(&mut self, value: &dyn ExpressionWriter) {
        let mut output = String::new();
        value
            .write_to_string(&mut output)
            .expect("writing to String cannot fail");
        self.expression(&output);
    }
    /// Markup open tag with options.
    ///
    /// Self-closing markup is reported as `markup_open` immediately followed by
    /// `markup_close`.
    fn markup_open(&mut self, name: &str, options: &[FormatOption<'_>]);
    /// Markup close tag with options.
    fn markup_close(&mut self, name: &str, options: &[FormatOption<'_>]);

    /// A number, percentage or currency from the built-in host.
    ///
    /// Structured sinks can choose a presentation for each occurrence. For
    /// example, inspect [`FormattedNumber::id`] to style just the currency
    /// field of a total and write other amounts directly to a text buffer.
    /// Forwarding sinks should delegate this callback to preserve that choice.
    ///
    /// By default, calls [`Self::formatted_value`] once, including individual
    /// fields unless [`Self::wants_number_fields`] returns `false`.
    #[cfg(feature = "icu")]
    fn formatted_number(&mut self, number: &FormattedNumber<'_>) {
        number.present(self.wants_number_fields(), |value| {
            self.formatted_value(value);
        });
    }

    /// Receive one [`FormattedValue`] when [`Self::wants_structured_output`] is enabled.
    ///
    /// The default forwards [`FormattedValue::value`] to [`Self::expression`].
    /// Override this to inspect [`FormattedValue::fields`] or [`FormattedValue::id`].
    fn formatted_value(&mut self, value: &FormattedValue<'_>) {
        self.expression(&value.value);
    }

    /// One bidi isolation control surrounding a [`FormattedValue`].
    fn bidi_isolation(&mut self, value: &str) {
        self.expression(value);
    }

    /// A recoverable expression fallback.
    fn fallback(&mut self, _source: &str, rendered: &str) {
        self.expression(rendered);
    }

    /// A markup boundary with retained semantic metadata.
    fn markup(
        &mut self,
        kind: MarkupKind,
        name: &str,
        _id: Option<&str>,
        options: &[FormatOption<'_>],
    ) {
        match kind {
            MarkupKind::Open => self.markup_open(name, options),
            MarkupKind::Close => self.markup_close(name, options),
            MarkupKind::Standalone => {
                self.markup_open(name, options);
                self.markup_close(name, options);
            }
        }
    }
}

/// The type of expression output in [`FormattedValue::kind`].
///
/// Match it in [`FormatSink::formatted_value`] to style a whole number or
/// date. To distinguish parts within that value, use [`FormatFieldKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormattedValueKind {
    /// A string value.
    String,
    /// A localized number value.
    Number,
    /// A localized date or time value.
    DateTime,
}

/// Text direction reported in [`FormattedValue::direction`].
///
/// Use it when laying out an expression in a bidirectional paragraph.
/// The surrounding controls arrive through [`FormatSink::bidi_isolation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatDirection {
    /// Left-to-right text.
    LeftToRight,
    /// Right-to-left text.
    RightToLeft,
}

/// The label in [`FormatField::kind`] for a part of a [`FormattedValue`].
///
/// Match the constants to style individual pieces of a localized value.
/// The set of names is open. Custom hosts and future ICU versions can supply
/// other names, preserved exactly by [`Self::as_str`].
///
/// ```
/// use message_format::parts::{FormatField, FormatFieldKind};
///
/// fn emphasize(field: &FormatField<'_>) -> bool {
///     matches!(field.kind, FormatFieldKind::INTEGER | FormatFieldKind::FRACTION)
/// }
///
/// let amount = FormatField { kind: FormatFieldKind::INTEGER, value: "42".into() };
/// assert!(emphasize(&amount));
/// assert_eq!(amount.kind.as_str(), "integer");
///
/// let name = String::from("custom:tax");
/// let tax = FormatField { kind: FormatFieldKind::new(&name), value: "VAT".into() };
/// assert!(!emphasize(&tax));
/// assert_eq!(tax.kind.as_str(), "custom:tax");
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FormatFieldKind<'a>(&'a str);

impl<'a> FormatFieldKind<'a> {
    /// Borrow a field name, including any host-defined name.
    #[must_use]
    pub const fn new(name: &'a str) -> Self {
        Self(name)
    }

    /// Return the original label for serialization or display.
    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }

    /// Text between semantic fields, such as date punctuation.
    pub const LITERAL: Self = Self("literal");

    /// Integer digits between grouping separators.
    pub const INTEGER: Self = Self("integer");
    /// Fraction digits after the decimal separator.
    pub const FRACTION: Self = Self("fraction");
    /// Decimal separator.
    pub const DECIMAL: Self = Self("decimal");
    /// Digit grouping separator.
    pub const GROUP: Self = Self("group");
    /// Positive sign.
    pub const PLUS_SIGN: Self = Self("plusSign");
    /// Negative sign.
    pub const MINUS_SIGN: Self = Self("minusSign");
    /// Currency symbol, code or name.
    pub const CURRENCY: Self = Self("currency");
    /// Percent sign.
    pub const PERCENT_SIGN: Self = Self("percentSign");
    /// Separator between a mantissa and its exponent.
    pub const EXPONENT_SEPARATOR: Self = Self("exponentSeparator");
    /// Positive exponent sign.
    pub const EXPONENT_PLUS_SIGN: Self = Self("exponentPlusSign");
    /// Negative exponent sign.
    pub const EXPONENT_MINUS_SIGN: Self = Self("exponentMinusSign");
    /// Exponent digits.
    pub const EXPONENT_INTEGER: Self = Self("exponentInteger");
    /// NaN representation.
    pub const NAN: Self = Self("nan");
    /// Infinity representation.
    pub const INFINITY: Self = Self("infinity");

    /// Calendar era.
    pub const ERA: Self = Self("era");
    /// Calendar year.
    pub const YEAR: Self = Self("year");
    /// Gregorian year associated with a non-Gregorian calendar year.
    pub const RELATED_YEAR: Self = Self("relatedYear");
    /// Name of a year in a cyclic calendar.
    pub const YEAR_NAME: Self = Self("yearName");
    /// Year counted across era boundaries.
    pub const EXTENDED_YEAR: Self = Self("extendedYear");
    /// Month name or number.
    pub const MONTH: Self = Self("month");
    /// Day of the month.
    pub const DAY: Self = Self("day");
    /// Julian day number.
    pub const JULIAN_DAY: Self = Self("julianDay");
    /// Day of the week.
    pub const WEEKDAY: Self = Self("weekday");
    /// Day period, such as AM or PM.
    pub const DAY_PERIOD: Self = Self("dayPeriod");
    /// Hour of the day.
    pub const HOUR: Self = Self("hour");
    /// Minute of the hour.
    pub const MINUTE: Self = Self("minute");
    /// Whole seconds.
    pub const SECOND: Self = Self("second");
    /// Digits of a fractional second.
    pub const FRACTIONAL_SECOND: Self = Self("fractionalSecond");
    /// Time zone name or offset.
    pub const TIME_ZONE_NAME: Self = Self("timeZoneName");
}

impl fmt::Display for FormatFieldKind<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// One part of a [`FormattedValue`], such as a currency symbol or a month.
///
/// In [`FormatSink::formatted_value`], iterate over [`FormattedValue::fields`]
/// in display order. Match [`Self::kind`] to style a part without parsing
/// localized text. A kind can repeat, as in the two groups of digits in
/// `1,234`. If there are no fields, use [`FormattedValue::value`] directly.
///
/// Return `true` from [`FormatSink::wants_structured_output`] and keep the
/// default [`FormatSink::wants_number_fields`] to receive numeric fields.
///
/// This example uses `compile` and `icu` to collect integer digits as the
/// formatter streams them to a [`FormatSink`].
///
/// ```
/// # #[cfg(all(feature = "icu", feature = "compile"))]
/// # {
/// use message_format::{
///     Catalog, MessageArgs, parts::{FormatFieldKind, FormatOption, FormatSink, FormattedValue},
/// };
///
/// struct Digits(Vec<String>);
///
/// impl FormatSink for Digits {
///     fn wants_structured_output(&self) -> bool { true }
///     fn formatted_value(&mut self, value: &FormattedValue<'_>) {
///         for field in value.fields {
///             if field.kind == FormatFieldKind::INTEGER {
///                 self.0.push(field.value.to_string());
///             }
///         }
///     }
///     fn literal(&mut self, _: &str) {}
///     fn expression(&mut self, _: &str) {}
///     fn markup_open(&mut self, _: &str, _: &[FormatOption<'_>]) {}
///     fn markup_close(&mut self, _: &str, _: &[FormatOption<'_>]) {}
/// }
///
/// let catalog = Catalog::compile_str(message_format::locale!("en"), "{$n :number}")?;
/// let mut formatter = catalog.formatter(&"en".parse()?)?;
/// let message = formatter.resolve("main")?;
/// let mut args = MessageArgs::new();
/// args.insert("n", 1234);
/// let mut digits = Digits(Vec::new());
/// message.stream_to(&mut formatter, &args, &mut digits, None)?;
/// assert_eq!(digits.0, ["1", "234"]);
/// # }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatField<'a> {
    /// Semantic role, such as [`FormatFieldKind::INTEGER`].
    pub kind: FormatFieldKind<'a>,
    /// Rendered field text. This can borrow from the complete value during
    /// the sink callback. Copy only the fields you need to retain.
    pub value: Cow<'a, str>,
}

/// One rendered expression delivered to [`FormatSink::formatted_value`].
///
/// Enable [`FormatSink::wants_structured_output`] to receive it. Use
/// [`Self::value`] for the complete text or [`Self::fields`] for individual
/// parts. Data can borrow temporary storage for the duration of the callback.
#[cfg_attr(
    feature = "icu",
    doc = "The default [`FormatSink::formatted_number`] forwards numbers here."
)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedValue<'a> {
    /// Semantic value kind.
    pub kind: FormattedValueKind,
    /// Complete rendered value, excluding bidi isolation controls.
    pub value: Cow<'a, str>,
    /// Resolved locale, when the formatter supplies one. The tag may borrow
    /// temporary storage. Copy it if you need it after the sink callback.
    pub locale: Option<Cow<'a, str>>,
    /// User-provided `u:id`, when present. Reannotating a value inherits
    /// its ID unless the new annotation supplies one. Copy the borrowed ID
    /// if the sink needs to retain it after the callback.
    pub id: Option<&'a str>,
    /// Resolved direction, when known from an explicit option or locale.
    /// An explicit `u:dir=auto` leaves the direction unknown.
    pub direction: Option<FormatDirection>,
    /// Parts in display order. See [`FormatField`] for an example. A sink can skip
    /// numeric fields with [`FormatSink::wants_number_fields`].
    pub fields: &'a [FormatField<'a>],
}

/// Identifies the tag passed to [`FormatSink::markup`].
///
/// Match [`Self::Standalone`] to handle a self-closing tag as a single event.
/// The default handler emits an opening and a closing tag for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkupKind {
    /// Opening markup.
    Open,
    /// Closing markup.
    Close,
    /// Self-closing markup.
    Standalone,
}

impl FormatSink for String {
    fn literal(&mut self, s: &str) {
        self.push_str(s);
    }

    fn expression(&mut self, s: &str) {
        self.push_str(s);
    }

    fn expression_fmt(&mut self, args: fmt::Arguments<'_>) {
        fmt::write(self, args).expect("writing to a string is infallible");
    }

    fn expression_write(&mut self, value: &dyn ExpressionWriter) {
        value
            .write_to_string(self)
            .expect("writing to a string is infallible");
    }

    fn markup_open(&mut self, _name: &str, _options: &[FormatOption<'_>]) {}

    fn markup_close(&mut self, _name: &str, _options: &[FormatOption<'_>]) {}
}

struct SinkForward<'a, S: FormatSink + ?Sized> {
    sink: &'a mut S,
    id: Option<&'a str>,
    direct_direction: ValueDirection,
}

impl<'a, S: FormatSink + ?Sized> SinkForward<'a, S> {
    fn new(sink: &'a mut S) -> Self {
        Self {
            sink,
            id: None,
            direct_direction: ValueDirection::Unspecified,
        }
    }

    fn identified(sink: &'a mut S, id: &'a str) -> Self {
        Self {
            id: Some(id),
            ..Self::new(sink)
        }
    }
}

impl<S: FormatSink + ?Sized> FormatSink for SinkForward<'_, S> {
    fn wants_structured_output(&self) -> bool {
        self.sink.wants_structured_output()
    }
    fn wants_number_fields(&self) -> bool {
        self.sink.wants_number_fields()
    }
    fn literal(&mut self, s: &str) {
        self.sink.literal(s);
    }

    fn expression(&mut self, value: &str) {
        if let Some(id) = self.id
            && self.sink.wants_structured_output()
        {
            self.sink.formatted_value(&FormattedValue {
                kind: FormattedValueKind::String,
                value: Cow::Borrowed(value),
                locale: None,
                id: Some(id),
                direction: None,
                fields: &[],
            });
        } else {
            self.direct_direction
                .emit(self.sink, |sink| sink.expression(value));
        }
    }

    fn expression_fmt(&mut self, args: fmt::Arguments<'_>) {
        self.direct_direction
            .emit(self.sink, |sink| sink.expression_fmt(args));
    }

    fn expression_write(&mut self, value: &dyn ExpressionWriter) {
        self.direct_direction
            .emit(self.sink, |sink| sink.expression_write(value));
    }

    fn markup_open(&mut self, name: &str, options: &[FormatOption<'_>]) {
        self.sink.markup_open(name, options);
    }

    fn markup_close(&mut self, name: &str, options: &[FormatOption<'_>]) {
        self.sink.markup_close(name, options);
    }

    #[cfg(feature = "icu")]
    fn formatted_number(&mut self, number: &FormattedNumber<'_>) {
        if let Some(id) = self.id {
            self.sink.formatted_number(&number.with_id(id));
        } else {
            self.direct_direction
                .emit(self.sink, |sink| sink.formatted_number(number));
        }
    }

    fn formatted_value(&mut self, value: &FormattedValue<'_>) {
        if let Some(id) = self.id {
            self.sink.formatted_value(&FormattedValue {
                kind: value.kind,
                value: Cow::Borrowed(value.value.as_ref()),
                locale: value.locale.as_deref().map(Cow::Borrowed),
                id: Some(id),
                direction: value.direction,
                fields: value.fields,
            });
        } else {
            self.direct_direction
                .emit(self.sink, |sink| sink.formatted_value(value));
        }
    }

    fn bidi_isolation(&mut self, value: &str) {
        // The host is already emitting explicit direction controls.
        self.direct_direction = ValueDirection::Unspecified;
        self.sink.bidi_isolation(value);
    }

    fn fallback(&mut self, source: &str, rendered: &str) {
        self.direct_direction
            .emit(self.sink, |sink| sink.fallback(source, rendered));
    }

    fn markup(
        &mut self,
        kind: MarkupKind,
        name: &str,
        id: Option<&str>,
        options: &[FormatOption<'_>],
    ) {
        self.sink.markup(kind, name, id, options);
    }
}

/// A resolved option on a markup tag, such as the target of a link.
///
/// Read the options slice in [`FormatSink::markup`], [`FormatSink::markup_open`]
/// or [`FormatSink::markup_close`]. Match [`Self::key`] to find an option.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatOption<'a> {
    /// Option key.
    pub key: &'a str,
    /// Option value rendered for sink consumption.
    ///
    /// Text can borrow from the catalog or caller for this callback.
    /// Copy only the values the sink needs to retain.
    pub value: Cow<'a, str>,
}

/// Sink for runtime error diagnostics.
///
/// Pass `Some(&mut errors)` with a `Vec<FormatError>` to collect recoverable
/// [`FormatError`] events alongside the output of a [`FormatSink`]. Implement
/// [`Self::record`] to process each diagnostic as it arrives.
#[cfg_attr(
    feature = "icu",
    doc = "See [`crate::Formatter::stream_to`] for an example."
)]
pub trait DiagnosticsSink {
    /// Record an error into the diagnostics sink.
    fn record(&mut self, error: FormatError);
}

impl DiagnosticsSink for Vec<FormatError> {
    fn record(&mut self, error: FormatError) {
        self.push(error);
    }
}

enum SelectorValue<'a> {
    Borrowed(&'a Value<'a>),
    EmptyString,
    Invalid,
    Local(usize),
    Stored(usize),
}

#[derive(Default)]
struct ExprState {
    fallback_id: Option<StrId>,
    // A missing operand skips the call, even without diagnostics. Compiled
    // expressions have one operand, but bytecode calls can have several.
    missing_operand: Option<StrId>,
    additional_operands: Vec<StrId>,
    missing_options: Vec<StrId>,
}

struct CaseSelector<'a> {
    view: Option<ValueView<'a>>,
    str_id: Option<StrId>,
    match_as_string: bool,
}

impl SelectorValue<'_> {
    // Consecutive CaseStr instructions cannot mutate locals or stored values.
    // Borrow once for the run, then release the view before executing an arm.
    fn resolve<'a>(
        &'a self,
        values: &'a [StoredValue],
        args: &'a dyn Args,
        locals: &[usize],
        catalog: &'a Catalog,
    ) -> Result<CaseSelector<'a>, FormatError> {
        let value = match self {
            Self::Borrowed(value) => Some(*value),
            Self::EmptyString | Self::Invalid => None,
            Self::Local(slot) => {
                let Some(&id) = locals.get(*slot) else {
                    return Err(FormatError::Trap(Trap::InvalidLocalSlot));
                };
                Some(stored_value(values, args, id)?)
            }
            Self::Stored(id) => Some(stored_value(values, args, *id)?),
        };
        let view = match value {
            Some(Value::Formatted(formatted)) => Some(
                formatted
                    .selection()
                    .map_or_else(|| ValueView::Formatted(formatted.text()), ValueView::Number),
            ),
            Some(value) => ValueView::from_value(value, catalog),
            None if matches!(self, Self::EmptyString) => Some(ValueView::ExactText("")),
            None => None,
        };
        Ok(CaseSelector {
            view,
            str_id: match value {
                Some(Value::StrRef(id)) => Some(*id),
                _ => None,
            },
            match_as_string: matches!(self, Self::Borrowed(_)),
        })
    }
}

impl CaseSelector<'_> {
    #[inline]
    fn matches(&self, catalog: &Catalog, id: StrId) -> Result<bool, FormatError> {
        if self.str_id == Some(id) {
            return Ok(true);
        }
        let key = catalog
            .string(id)
            .map_err(|_| FormatError::Trap(Trap::InvalidCaseStringId))?;
        Ok(match self.view {
            Some(view) if self.match_as_string => view.matches_string_case(key),
            Some(view) => view.matches_case(key),
            None => false,
        })
    }

    fn match_table(
        &self,
        table: CaseTable<'_>,
        catalog: &Catalog,
        values: &[StoredValue],
        args: &dyn Args,
        locals: &[usize],
        fuel: &mut Option<u64>,
    ) -> Result<(u32, u32), FormatError> {
        let fallback = table.primary.len();
        for (row, &key) in table.primary.iter().enumerate() {
            consume_fuel(fuel)?;
            if !self.matches(catalog, u16::from_le_bytes(key).into())? {
                continue;
            }
            // A primary hit commits to its branch. Its children can only
            // inherit the shared fallback, never retry a later primary key.
            let start = table.slots.len() * row;
            for (&slot, &key) in table.slots.iter().zip(&table.secondary[start..]) {
                consume_fuel(fuel)?;
                let local = SelectorValue::Local(u16::from_le_bytes(slot).into());
                if !local
                    .resolve(values, args, locals, catalog)?
                    .matches(catalog, u16::from_le_bytes(key).into())?
                {
                    return Ok(CaseTable::literal(table.literals[fallback]));
                }
            }
            return Ok(CaseTable::literal(table.literals[row]));
        }
        Ok(CaseTable::literal(table.literals[fallback]))
    }
}

fn consume_fuel(fuel: &mut Option<u64>) -> Result<(), FormatError> {
    if let Some(remaining) = fuel {
        if *remaining == 0 {
            return Err(FormatError::Trap(Trap::FuelExhausted));
        }
        *remaining -= 1;
    }
    Ok(())
}

impl ExprState {
    fn report_operands(
        &mut self,
        catalog: &Catalog,
        diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    ) {
        let Some(first) = self.missing_operand.take() else {
            return;
        };
        record_missing_arg(diagnostics, catalog, first);
        for id in self.additional_operands.drain(..) {
            record_missing_arg(diagnostics, catalog, id);
        }
    }

    fn take_fallback(&mut self, catalog: &Catalog) -> Result<OwnedValue, FormatError> {
        match self.fallback_id.take() {
            Some(id) => Ok(Value::Fallback(checked_fallback_id(catalog, id)?)),
            None => Ok(Value::Null),
        }
    }

    fn finish_declaration(
        &mut self,
        value_id: usize,
        values: &mut Vec<StoredValue>,
        args: &dyn Args,
        catalog: &Catalog,
        diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    ) -> Result<usize, FormatError> {
        let value = stored_value(values, args, value_id)?;
        let failed = self.missing_operand.is_some() || value.is_fallback();
        self.report_operands(catalog, diagnostics);
        let Some(id) = self.fallback_id.take().filter(|_| failed) else {
            return Ok(value_id);
        };
        let id = checked_fallback_id(catalog, id)?;
        let fallback = if matches!(value, Value::FunctionFallback(_)) {
            Value::FunctionFallback(id)
        } else {
            Value::Fallback(id)
        };
        Ok(store_value(values, fallback))
    }
}

#[derive(Default)]
pub(super) struct VmState {
    pub(super) fuel: Option<u64>,
    pub(super) values: Vec<StoredValue>,
    pub(super) stack: Vec<usize>,
    pub(super) locals: Vec<usize>,
    call_args: Vec<OwnedValue>,
    call_options: Vec<(u32, usize)>,
}

impl VmState {
    pub(super) fn run<H: Host, S: FormatSink + ?Sized>(
        &mut self,
        catalog: &Catalog,
        host: &mut H,
        index: &H::CatalogIndex,
        entry_pc: u32,
        args: &dyn Args,
        sink: &mut S,
        diagnostics: Option<&mut dyn DiagnosticsSink>,
    ) -> Result<(), FormatError> {
        let result = run_bytecode(
            self,
            catalog,
            host,
            index,
            entry_pc,
            args,
            sink,
            diagnostics,
        );
        // Drop values even on a trap, retaining the buffers for the next message.
        self.values.clear();
        self.stack.clear();
        self.locals.clear();
        self.call_args.clear();
        self.call_options.clear();
        result
    }
}

fn run_bytecode<H: Host, S: FormatSink + ?Sized>(
    state: &mut VmState,
    catalog: &Catalog,
    host: &mut H,
    index: &H::CatalogIndex,
    entry_pc: u32,
    args: &dyn Args,
    sink: &mut S,
    mut diagnostics: Option<&mut dyn DiagnosticsSink>,
) -> Result<(), FormatError> {
    let VmState {
        fuel,
        values,
        stack,
        locals,
        call_args,
        call_options,
    } = state;
    let code = catalog.code();
    let mut pc = entry_pc;
    values.clear();
    stack.clear();
    locals.clear();
    let mut selector: Option<SelectorValue<'_>> = None;
    let mut expr_state = ExprState::default();
    let mut remaining_fuel = *fuel;
    let mut direct_call_output = false;
    let mut rendered_id = PartIdBuffer::default();

    loop {
        consume_fuel(&mut remaining_fuel)?;
        let (base, opcode, next_pc) = decode_opcode_and_next_pc(code, pc)?;

        match opcode {
            Opcode::Halt => break,
            Opcode::OutSliceHalt | Opcode::OutSliceJump => {
                let offset = read_u32(code, base + 1)?;
                emit_literal_slice(sink, catalog, offset, u32::from(code[base + 5]));
                if opcode == Opcode::OutSliceHalt {
                    break;
                }
                pc = apply_rel_jump(pc, next_pc, read_i32(code, base + 6)?)?;
                continue;
            }
            Opcode::Jmp | Opcode::CaseDefault => {
                pc = apply_rel_jump(pc, next_pc, read_i32(code, base + 1)?)?;
                continue;
            }
            Opcode::JmpIfFalse => {
                let value = stack.pop().ok_or(FormatError::StackUnderflow)?;
                if is_falsey(stored_value(values, args, value)?, catalog) {
                    pc = apply_rel_jump(pc, next_pc, read_i32(code, base + 1)?)?;
                    continue;
                }
            }
            Opcode::PushConst => {
                let id = read_u32(code, base + 1)?;
                if id as usize >= catalog.string_count() {
                    return Err(FormatError::Trap(Trap::InvalidConstStringId));
                }
                stack.push(store_value(values, Value::StrRef(id)));
            }
            Opcode::LoadArg | Opcode::LoadOptionArg => {
                let id = read_u32(code, base + 1)?;
                let value = if args.get_ref(id).is_some() {
                    store_argument(values, id)
                } else if opcode == Opcode::LoadOptionArg {
                    if diagnostics.is_some() {
                        expr_state.missing_options.push(id);
                    }
                    let fallback = checked_fallback_id(catalog, read_u32(code, base + 5)?)?;
                    store_value(values, Value::Fallback(fallback))
                } else {
                    if expr_state.missing_operand.is_none() {
                        expr_state.missing_operand = Some(id);
                    } else if diagnostics.is_some() {
                        expr_state.additional_operands.push(id);
                    }
                    store_value(values, Value::Null)
                };
                stack.push(value);
            }
            Opcode::StoreLocal => {
                let slot = local_slot(code, base)?;
                let value = stack.pop().ok_or(FormatError::StackUnderflow)?;
                let value = expr_state.finish_declaration(
                    value,
                    values,
                    args,
                    catalog,
                    &mut diagnostics,
                )?;
                if slot == locals.len() {
                    locals.push(value);
                } else if let Some(existing) = locals.get_mut(slot) {
                    *existing = value;
                } else {
                    return Err(FormatError::Trap(Trap::InvalidLocalSlot));
                }
            }
            Opcode::LoadLocal => {
                let slot = local_slot(code, base)?;
                if locals.get(slot).is_none() {
                    return Err(FormatError::Trap(Trap::InvalidLocalSlot));
                }
                stack.push(locals[slot]);
            }
            Opcode::CheckSelector => {
                let slot = local_slot(code, base)?;
                let value = locals
                    .get(slot)
                    .ok_or(FormatError::Trap(Trap::InvalidLocalSlot))?;
                check_selector_value(stored_value(values, args, *value)?, &mut diagnostics);
            }
            Opcode::ResolveString => {
                let value = stack.pop().ok_or(FormatError::StackUnderflow)?;
                let resolved = resolve_optionless_string(
                    stored_value(values, args, value)?,
                    catalog,
                    &mut diagnostics,
                    &mut expr_state,
                )?;
                let id = stored(values, value)?.id;
                stack.push(store_value_with_id(values, resolved, id));
            }
            Opcode::OutLit
            | Opcode::OutSlice
            | Opcode::OutExpr
            | Opcode::OutVal
            | Opcode::OutArg
            | Opcode::OutArgIsolated
            | Opcode::OutValIsolated
            | Opcode::OutExprIsolated => {
                if direct_call_output {
                    direct_call_output = false;
                } else {
                    handle_output_instruction(
                        sink,
                        host,
                        index,
                        values,
                        stack,
                        &mut rendered_id,
                        catalog,
                        args,
                        &mut diagnostics,
                        opcode,
                        base,
                    )?;
                }
            }
            Opcode::JmpIfLocalMiss => {
                let slot = usize::from(read_u16(code, base + 1)?);
                let key = u32::from(read_u16(code, base + 3)?);
                let local = SelectorValue::Local(slot);
                if !local
                    .resolve(values, args, locals, catalog)?
                    .matches(catalog, key)?
                {
                    pc = apply_rel_jump(pc, next_pc, read_i32(code, base + 5)?)?;
                    continue;
                }
            }
            Opcode::CaseTable => {
                let Some(selector) = selector.as_ref() else {
                    return Err(FormatError::Trap(Trap::CaseStringWithoutSelector));
                };
                let cases = selector.resolve(values, args, locals, catalog)?;
                let table = CaseTable::from_instruction(&code[base..next_pc as usize]);
                let (offset, len) =
                    cases.match_table(table, catalog, values, args, locals, &mut remaining_fuel)?;
                emit_literal_slice(sink, catalog, offset, len);
            }
            Opcode::CaseStr => {
                let Some(selector) = selector.as_ref() else {
                    return Err(FormatError::Trap(Trap::CaseStringWithoutSelector));
                };
                let cases = selector.resolve(values, args, locals, catalog)?;
                let mut next = next_pc;
                loop {
                    let case_id = read_u32(code, pc as usize + 1)?;
                    if cases.matches(catalog, case_id)? {
                        pc = apply_rel_jump(pc, next, read_i32(code, pc as usize + 5)?)?;
                        break;
                    }
                    pc = next;
                    if code.get(pc as usize) != Some(&(Opcode::CaseStr as u8)) {
                        break;
                    }
                    consume_fuel(&mut remaining_fuel)?;
                    next = decode_opcode_and_next_pc(code, pc)?.2;
                }
                continue;
            }
            Opcode::SelectArg
            | Opcode::SelectStringArg
            | Opcode::SelectBegin
            | Opcode::SelectLocal
            | Opcode::SelectEnd => {
                selector = handle_select_instruction(
                    args,
                    values,
                    stack,
                    locals,
                    catalog,
                    &mut diagnostics,
                    opcode,
                    base,
                    code,
                )?;
            }
            Opcode::ExprFallback => {
                expr_state.fallback_id = Some(read_u32(code, base + 1)?);
            }
            Opcode::CallFunc | Opcode::CallSelect => {
                let structured_output = sink.wants_structured_output();
                let mut forwarded = SinkForward::new(sink);
                let writes_directly = if opcode == Opcode::CallFunc && !structured_output {
                    match decode_opcode_and_next_pc(code, next_pc)?.1 {
                        Opcode::OutVal => true,
                        Opcode::OutValIsolated => {
                            // Apply isolation only when the host actually writes.
                            // Returned values and failures use the normal output path.
                            forwarded.direct_direction =
                                ValueDirection::for_locale(host.locale_direction());
                            true
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                direct_call_output = handle_call_opcode(
                    host,
                    index,
                    values,
                    stack,
                    catalog,
                    opcode,
                    base,
                    code,
                    call_args,
                    call_options,
                    args,
                    &mut diagnostics,
                    &mut expr_state,
                    structured_output,
                    writes_directly.then_some(&mut forwarded),
                )?;
            }
            Opcode::ProjectSelect => {
                handle_project_select(
                    host,
                    index,
                    values,
                    stack,
                    catalog,
                    args,
                    base,
                    code,
                    &mut diagnostics,
                )?;
            }
            Opcode::MarkupOpen | Opcode::MarkupClose | Opcode::MarkupStandalone => {
                handle_markup_instruction(
                    sink,
                    values,
                    stack,
                    catalog,
                    opcode,
                    base,
                    args,
                    &mut diagnostics,
                )?;
            }
        }

        pc = next_pc;
    }

    Ok(())
}

fn local_slot(code: &[u8], base: usize) -> Result<usize, FormatError> {
    usize::try_from(read_u32(code, base + 1)?)
        .map_err(|_| FormatError::Trap(Trap::InvalidLocalSlot))
}

fn record_diagnostic(diagnostics: &mut Option<&mut dyn DiagnosticsSink>, error: FormatError) {
    if let Some(sink) = diagnostics.as_deref_mut() {
        sink.record(error);
    }
}

fn check_selector_value(value: &Value<'_>, diagnostics: &mut Option<&mut dyn DiagnosticsSink>) {
    if matches!(value, Value::Number(number) if number.selection == NumberSelection::Invalid) {
        // The declaration already reported the option error. The local
        // selector contributes only its own selector diagnostic.
        record_bad_selector(diagnostics, None);
    }
    if value.is_fallback() {
        record_bad_selector(diagnostics, None);
    }
}

fn handle_output_instruction<H: Host, S>(
    sink: &mut S,
    host: &mut H,
    index: &H::CatalogIndex,
    values: &[StoredValue],
    stack: &mut Vec<usize>,
    rendered_id: &mut PartIdBuffer,
    catalog: &Catalog,
    args: &dyn Args,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    opcode: Opcode,
    base: usize,
) -> Result<(), FormatError>
where
    S: FormatSink + ?Sized,
{
    match opcode {
        Opcode::OutLit => {
            let id = read_u32(catalog.code(), base + 1)?;
            emit_pool_literal(sink, catalog, id);
        }
        Opcode::OutSlice => {
            let off = read_u32(catalog.code(), base + 1)?;
            let len = read_u32(catalog.code(), base + 5)?;
            emit_literal_slice(sink, catalog, off, len);
        }
        Opcode::OutExpr | Opcode::OutExprIsolated => {
            let off = read_u32(catalog.code(), base + 1)?;
            let len = read_u32(catalog.code(), base + 5)?;
            with_isolation(sink, opcode == Opcode::OutExprIsolated, |sink| {
                if let Some(text) = catalog.literal_opt(off, len) {
                    emit_string_expression(sink, text, host);
                }
            });
        }
        Opcode::OutVal | Opcode::OutValIsolated => {
            let value = stack.pop().ok_or(FormatError::StackUnderflow)?;
            let value = stored(values, value)?;
            emit_output_value(
                sink,
                host,
                index,
                catalog,
                value
                    .value(args)
                    .ok_or(FormatError::Trap(Trap::InvalidValueIndex))?,
                value
                    .id
                    .and_then(|id| rendered_id.resolve(id, catalog, values, args)),
                opcode == Opcode::OutValIsolated,
            );
        }
        Opcode::OutArg | Opcode::OutArgIsolated => {
            let key_id = read_u32(catalog.code(), base + 1)?;
            let isolate = opcode == Opcode::OutArgIsolated;
            if let Some(value) = args.get_ref(key_id) {
                emit_output_value(sink, host, index, catalog, value, None, isolate);
            } else {
                record_missing_arg(diagnostics, catalog, key_id);
                with_isolation(sink, isolate, |sink| {
                    emit_missing_arg(sink, catalog, key_id);
                });
            }
        }
        _ => return Err(FormatError::Trap(Trap::InvalidOutputOpcode)),
    }

    Ok(())
}

fn handle_select_instruction<'a>(
    args: &'a dyn Args,
    values: &[StoredValue],
    stack: &mut Vec<usize>,
    locals: &[usize],
    catalog: &'a Catalog,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    opcode: Opcode,
    base: usize,
    code: &[u8],
) -> Result<Option<SelectorValue<'a>>, FormatError> {
    match opcode {
        Opcode::SelectArg => {
            let key_id = read_u32(code, base + 1)?;
            Ok(Some(load_selector_value(
                args,
                catalog,
                key_id,
                diagnostics,
            )))
        }
        Opcode::SelectStringArg => {
            let key_id = read_u32(code, base + 1)?;
            Ok(Some(load_string_selector_value(
                args,
                catalog,
                key_id,
                diagnostics,
            )))
        }
        Opcode::SelectLocal => {
            let slot = local_slot(code, base)?;
            if locals.get(slot).is_none() {
                return Err(FormatError::Trap(Trap::InvalidLocalSlot));
            }
            Ok(Some(SelectorValue::Local(slot)))
        }
        Opcode::SelectBegin => {
            let value = stack.pop().ok_or(FormatError::StackUnderflow)?;
            check_selector_value(stored_value(values, args, value)?, diagnostics);
            Ok(Some(SelectorValue::Stored(value)))
        }
        Opcode::SelectEnd => Ok(None),
        _ => Err(FormatError::Trap(Trap::InvalidSelectorOpcode)),
    }
}

fn load_selector_value<'a>(
    args: &'a dyn Args,
    catalog: &'a Catalog,
    key_id: StrId,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
) -> SelectorValue<'a> {
    if let Some(value) = args.get_ref(key_id) {
        SelectorValue::Borrowed(value)
    } else {
        record_missing_arg(diagnostics, catalog, key_id);
        record_bad_selector(diagnostics, None);
        SelectorValue::Invalid
    }
}

fn load_string_selector_value<'a>(
    args: &'a dyn Args,
    catalog: &'a Catalog,
    key_id: StrId,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
) -> SelectorValue<'a> {
    if let Some(value) = args.get_ref(key_id) {
        if matches!(value, Value::Null) {
            // The optionless string function resolves a present null value to
            // empty text. Keep a missing argument distinct: it remains an
            // invalid selector and records `MissingArg` below.
            SelectorValue::EmptyString
        } else {
            SelectorValue::Borrowed(value)
        }
    } else {
        record_missing_arg(diagnostics, catalog, key_id);
        SelectorValue::Invalid
    }
}

fn resolve_optionless_string(
    value: &Value<'_>,
    catalog: &Catalog,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    expr_state: &mut ExprState,
) -> Result<OwnedValue, FormatError> {
    let function_fallback = matches!(value, Value::FunctionFallback(_));
    if expr_state.missing_operand.is_some() || value.is_fallback() {
        expr_state.report_operands(catalog, diagnostics);
        if function_fallback {
            record_diagnostic(
                diagnostics,
                FormatError::Function(MessageFunctionError::BadOperand),
            );
        }
        return expr_state.take_fallback(catalog);
    }

    let resolved = if let Value::String(value) = value {
        value.clone()
    } else if let Value::Int(value) = value {
        let text = format_i64(*value);
        ResolvedString::from_integer(text.as_str(), *value, ValueDirection::Unspecified)
    } else {
        match ValueView::from_value(value, catalog).map(ValueView::format_display) {
            Some(Cow::Borrowed(text)) => ResolvedString::from_borrowed(text, value.direction()),
            Some(Cow::Owned(text)) => ResolvedString::from_owned(text, value.direction()),
            None => ResolvedString::from_borrowed("", value.direction()),
        }
    };
    expr_state.fallback_id = None;
    Ok(Value::String(resolved))
}

fn decode_call_args(
    values: &[StoredValue],
    args: &dyn Args,
    stack: &mut Vec<usize>,
    arg_count: usize,
    call_args: &mut Vec<OwnedValue>,
) -> Result<(), FormatError> {
    call_args.clear();
    for _ in 0..arg_count {
        call_args.push(
            stored_value(
                values,
                args,
                stack.pop().ok_or(FormatError::StackUnderflow)?,
            )?
            .clone()
            .into_owned(),
        );
    }
    call_args.reverse();

    Ok(())
}

fn decode_call_option_pairs(
    values: &[StoredValue],
    args: &dyn Args,
    stack: &mut Vec<usize>,
    catalog: &Catalog,
    optc: usize,
    options: &mut Vec<(u32, usize)>,
) -> Result<(), FormatError> {
    options.clear();
    for _ in 0..optc {
        let value_id = stack.pop().ok_or(FormatError::StackUnderflow)?;
        stored_value(values, args, value_id)?;
        let key_id = resolve_call_option_key(
            stored_value(
                values,
                args,
                stack.pop().ok_or(FormatError::StackUnderflow)?,
            )?,
            catalog,
        )?;
        options.push((key_id, value_id));
    }
    options.reverse();
    Ok(())
}

fn resolve_call_option_key(key: &Value<'_>, catalog: &Catalog) -> Result<u32, FormatError> {
    match key {
        Value::Int(id) if *id >= 0 => {
            u32::try_from(*id).map_err(|_| FormatError::Trap(Trap::CallOptionKeyOutOfRange))
        }
        Value::StrRef(id) => Ok(*id),
        Value::Str(name) => catalog
            .string_id(name)
            .ok_or(FormatError::Trap(Trap::CallOptionKeyUnknown)),
        _ => Err(FormatError::Trap(Trap::CallOptionKeyWrongType)),
    }
}

fn handle_call_opcode<H: Host>(
    host: &mut H,
    index: &H::CatalogIndex,
    values: &mut Vec<StoredValue>,
    stack: &mut Vec<usize>,
    catalog: &Catalog,
    opcode: Opcode,
    base: usize,
    code: &[u8],
    call_args: &mut Vec<OwnedValue>,
    call_options: &mut Vec<(u32, usize)>,
    args: &dyn Args,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    expr_state: &mut ExprState,
    structured_output: bool,
    direct_sink: Option<&mut dyn FormatSink>,
) -> Result<bool, FormatError> {
    let fn_id = read_u16(code, base + 1)?;
    let arg_count = code[base + 3] as usize;
    let optc = code[base + 4] as usize;

    decode_call_option_pairs(values, args, stack, catalog, optc, call_options)?;
    let inherited_id = if structured_output && arg_count > 0 {
        let first_arg = stack
            .len()
            .checked_sub(arg_count)
            .and_then(|index| stack.get(index))
            .ok_or(FormatError::StackUnderflow)?;
        stored(values, *first_arg)?.id
    } else {
        None
    };
    let operands = if arg_count == 1 {
        let arg = stack.pop().ok_or(FormatError::StackUnderflow)?;
        core::slice::from_ref(stored_value(values, args, arg)?)
    } else {
        decode_call_args(values, args, stack, arg_count, call_args)?;
        call_args.as_slice()
    };
    let result = handle_call_instruction(
        host,
        index,
        opcode,
        fn_id,
        operands,
        FunctionOptions::from_stored(call_options, values, args, structured_output),
        catalog,
        diagnostics,
        expr_state,
        direct_sink,
    )?;
    let Some(result) = result else {
        return Ok(true);
    };
    let id = if structured_output
        && opcode == Opcode::CallFunc
        && !matches!(
            result,
            Value::Null | Value::Fallback(_) | Value::FunctionFallback(_)
        ) {
        resolved_call_id(fn_id, call_options, catalog, values, args).or(inherited_id)
    } else {
        None
    };
    stack.push(store_value_with_id(values, result, id));
    Ok(false)
}

fn handle_project_select<H: Host>(
    host: &mut H,
    index: &H::CatalogIndex,
    values: &mut Vec<StoredValue>,
    stack: &mut Vec<usize>,
    catalog: &Catalog,
    args: &dyn Args,
    base: usize,
    code: &[u8],
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
) -> Result<(), FormatError> {
    let fn_id = read_u16(code, base + 1)?;
    let value_id = stack.pop().ok_or(FormatError::StackUnderflow)?;
    let value = stored_value(values, args, value_id)?;
    if value.is_fallback()
        || matches!(value, Value::Number(number) if number.selection == NumberSelection::Invalid)
    {
        stack.push(store_value(values, Value::Null));
        return Ok(());
    }
    let mut on_error = |error| record_diagnostic(diagnostics, FormatError::Function(error));
    let result = match host.project_select(catalog, index, fn_id, value, &mut on_error) {
        Ok(result) => {
            if matches!(result, Value::Null) {
                record_bad_selector(diagnostics, None);
            }
            result
        }
        Err(_error) => {
            // `ProjectSelect` follows an explicit selector check. The
            // projection contributes the selector failure, while the host's
            // implementation detail must not surface as a second diagnostic.
            record_bad_selector(diagnostics, None);
            Value::Null
        }
    };
    stack.push(store_value(values, result));
    Ok(())
}

fn handle_markup_instruction<S>(
    sink: &mut S,
    values: &[StoredValue],
    stack: &mut Vec<usize>,
    catalog: &Catalog,
    opcode: Opcode,
    base: usize,
    args: &dyn Args,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
) -> Result<(), FormatError>
where
    S: FormatSink + ?Sized,
{
    let code = catalog.code();
    let name_id = read_u32(code, base + 1)?;
    let optc = code[base + 5] as usize;
    let mut pop = || {
        let slot = stack.pop().ok_or(FormatError::StackUnderflow)?;
        stored_value(values, args, slot)
    };
    // Keep an ID and one attribute inline. Fill from the end
    // as options come off the stack, preserving source order without a copy.
    const EMPTY: FormatOption<'static> = FormatOption {
        key: "",
        value: Cow::Borrowed(""),
    };
    let mut inline = [EMPTY; 2];
    let mut heap;
    let options = if optc <= inline.len() {
        &mut inline[..optc]
    } else {
        heap = alloc::vec![EMPTY; optc];
        &mut heap[..]
    };
    let mut start = optc;
    let mut invalid_direction = false;
    for _ in 0..optc {
        let value = pop()?;
        let id = match pop()? {
            Value::Int(id) if *id >= 0 => u32::try_from(*id)
                .map_err(|_| FormatError::Trap(Trap::MarkupOptionKeyOutOfRange))?,
            Value::StrRef(id) => *id,
            _ => return Err(FormatError::Trap(Trap::MarkupOptionKeyWrongType)),
        };
        let Some(key) = catalog.pool_string_opt(id) else {
            continue;
        };
        if key == "u:dir" {
            invalid_direction = true;
            continue;
        }
        start -= 1;
        options[start] = FormatOption {
            key,
            value: format_value_display(value, catalog),
        };
    }
    if let Some(name) = catalog.pool_string_opt(name_id) {
        if invalid_direction {
            record_diagnostic(
                diagnostics,
                FormatError::Function(MessageFunctionError::BadOption),
            );
        }
        let options = &options[start..];
        let id = options
            .iter()
            .find(|o| o.key == "u:id")
            .map(|o| o.value.as_ref());
        let kind = match opcode {
            Opcode::MarkupOpen => MarkupKind::Open,
            Opcode::MarkupClose => MarkupKind::Close,
            Opcode::MarkupStandalone => MarkupKind::Standalone,
            _ => unreachable!("only markup instructions reach this handler"),
        };
        sink.markup(kind, name, id, options);
    }
    Ok(())
}

fn handle_call_instruction<H: Host>(
    host: &mut H,
    index: &H::CatalogIndex,
    opcode: Opcode,
    fn_id: u16,
    call_args: &[Value<'_>],
    call_options: FunctionOptions<'_>,
    catalog: &Catalog,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    expr_state: &mut ExprState,
    direct_sink: Option<&mut dyn FormatSink>,
) -> Result<Option<OwnedValue>, FormatError> {
    // If a missing variable was loaded as an operand for this function call,
    // skip the call and use the expression fallback (e.g. `{$varname}`) per
    // TR35 §16.
    // A fallback can be propagated from a previously resolved local without
    // leaving a pending error in this expression. Such an operand still
    // short-circuits function resolution per MF2 formatting §16.1.
    let has_pending_operand_error = expr_state.missing_operand.is_some();
    let has_propagated_fallback = matches!(call_args.first(), Some(Value::Fallback(_)));
    if has_pending_operand_error || has_propagated_fallback {
        // Option resolution is not reached when operand resolution fails.
        // Discard deferred option diagnostics so they cannot leak into a
        // later expression.
        expr_state.missing_options.clear();
        expr_state.report_operands(catalog, diagnostics);
        if diagnostics.is_some() {
            if host.function_is_known(catalog, index, fn_id) == Some(false) {
                record_diagnostic(diagnostics, unknown_function(catalog, fn_id));
            } else if let Some(error) = host.unresolved_operand_error(catalog, index, fn_id) {
                record_diagnostic(diagnostics, FormatError::Function(error));
            }
            if opcode == Opcode::CallSelect && has_pending_operand_error {
                record_bad_selector(diagnostics, None);
            }
        }
        if opcode == Opcode::CallSelect {
            expr_state.fallback_id = None;
            Ok(Some(Value::Null))
        } else {
            Ok(Some(expr_state.take_fallback(catalog)?))
        }
    } else {
        handle_resolved_call(
            host,
            index,
            opcode,
            fn_id,
            call_args,
            call_options,
            catalog,
            diagnostics,
            expr_state,
            direct_sink,
        )
    }
}

fn resolved_call_id(
    fn_id: u16,
    options: &[(StrId, usize)],
    catalog: &Catalog,
    values: &[StoredValue],
    args: &dyn Args,
) -> Option<PartId> {
    for &(key, index) in options.iter().rev() {
        if catalog.pool_string_opt(key) == Some("u:id") {
            let value = values.get(index)?.value(args)?;
            if value.is_fallback() {
                return None;
            }
            // An invalid external string reference must not replace an inherited ID.
            ValueView::from_value(value, catalog)?;
            return Some(PartId::Stored(index));
        }
    }
    catalog
        .func(fn_id)?
        .static_options
        .iter()
        .find_map(|&(key, id)| {
            (catalog.pool_string_opt(key) == Some("u:id")).then_some(PartId::Catalog(id))
        })
}

fn handle_resolved_call<H: Host>(
    host: &mut H,
    index: &H::CatalogIndex,
    opcode: Opcode,
    fn_id: u16,
    call_args: &[Value<'_>],
    call_options: FunctionOptions<'_>,
    catalog: &Catalog,
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    expr_state: &mut ExprState,
    direct_sink: Option<&mut dyn FormatSink>,
) -> Result<Option<OwnedValue>, FormatError> {
    for id in expr_state.missing_options.drain(..) {
        record_missing_arg(diagnostics, catalog, id);
    }
    for index in 0..call_options.raw_len() {
        let Some((_, value)) = call_options.raw_at(index) else {
            continue;
        };
        if value.is_fallback() {
            record_diagnostic(
                diagnostics,
                FormatError::Function(MessageFunctionError::BadOption),
            );
        }
    }

    let mut on_error = |error| record_diagnostic(diagnostics, FormatError::Function(error));
    let call_result = if opcode == Opcode::CallSelect {
        host.call_select(
            catalog,
            index,
            fn_id,
            call_args,
            call_options,
            &mut on_error,
        )
        .map(Some)
    } else if let Some(sink) = direct_sink {
        host.call_to(
            catalog,
            index,
            fn_id,
            call_args,
            call_options,
            &mut on_error,
            sink,
        )
    } else {
        host.call(
            catalog,
            index,
            fn_id,
            call_args,
            call_options,
            &mut on_error,
        )
        .map(Some)
    };

    match call_result {
        Ok(result) => {
            expr_state.fallback_id = None;
            if opcode == Opcode::CallSelect && matches!(result, Some(Value::Null)) {
                // `Null` is the explicit host contract for an unselectable
                // result. The callback has already reported the function
                // diagnostic; this records the selector failure so the VM
                // takes the default arm without inventing a second option
                // error.
                record_bad_selector(diagnostics, None);
            }
            Ok(result)
        }
        Err(err) => {
            let err = match err {
                HostCallError::UnknownFunction { .. } => unknown_function(catalog, fn_id),
                HostCallError::Function(error) => FormatError::Function(error),
            };
            if opcode == Opcode::CallSelect {
                record_diagnostic(diagnostics, into_bad_selector(err));
                expr_state.fallback_id = None;
                Ok(Some(Value::Null))
            } else if let Some(id) = expr_state.fallback_id.take() {
                record_diagnostic(diagnostics, err);
                Ok(Some(Value::FunctionFallback(checked_fallback_id(
                    catalog, id,
                )?)))
            } else {
                Err(err)
            }
        }
    }
}

// Resolve the instruction's ID in the catalog that supplied the message.
// Host callbacks only need to signal that the function is unavailable.
fn unknown_function(catalog: &Catalog, fn_id: u16) -> FormatError {
    let Some(entry) = catalog.func(fn_id) else {
        return FormatError::Trap(Trap::InvalidFunctionIndex);
    };
    let Ok(name) = catalog.string(entry.name_str_id) else {
        return FormatError::Trap(Trap::InvalidFunctionNameStringId);
    };
    FormatError::UnknownFunction {
        name: name.into(),
        fn_id,
    }
}

fn checked_fallback_id(catalog: &Catalog, id: StrId) -> Result<StrId, FormatError> {
    catalog
        .string(id)
        .map_err(|_| FormatError::Trap(Trap::InvalidFallbackStringId))?;
    Ok(id)
}

fn apply_rel_jump(pc: u32, next_pc: u32, rel32: i32) -> Result<u32, FormatError> {
    let target = i64::from(next_pc) + i64::from(rel32);
    if target < 0 {
        return Err(FormatError::BadPc { pc });
    }
    u32::try_from(target).map_err(|_| FormatError::BadPc { pc })
}

fn emit_pool_literal<S: FormatSink + ?Sized>(sink: &mut S, catalog: &Catalog, id: u32) {
    if let Some(text) = catalog.pool_string_opt(id) {
        sink.literal(text);
    }
}

fn emit_literal_slice<S: FormatSink + ?Sized>(sink: &mut S, catalog: &Catalog, off: u32, len: u32) {
    if let Some(text) = catalog.literal_opt(off, len) {
        sink.literal(text);
    }
}

#[derive(Clone, Copy)]
enum ValueView<'a> {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(&'a str),
    ExactText(&'a str),
    Fallback(&'a str),
    #[cfg(any(test, feature = "conformance"))]
    ResolvedSelect(&'a str),
    Formatted(&'a str),
    Number(&'a ResolvedNumber),
}

impl<'a> ValueView<'a> {
    fn from_value(value: &'a Value<'a>, catalog: &'a Catalog) -> Option<Self> {
        match value {
            Value::Null => Some(Self::Null),
            Value::Bool(v) => Some(Self::Bool(*v)),
            Value::Int(v) => Some(Self::Int(*v)),
            Value::Float(v) => Some(Self::Float(*v)),
            Value::Str(v) => Some(Self::Text(v)),
            Value::String(v) => Some(Self::ExactText(v.text())),
            Value::StrRef(id) => catalog.pool_string_opt(*id).map(Self::Text),
            Value::Fallback(id) => catalog.pool_string_opt(*id).map(Self::Fallback),
            Value::FunctionFallback(id) => catalog.pool_string_opt(*id).map(Self::Fallback),
            Value::LitRef { off, len } => catalog.literal_opt(*off, *len).map(Self::Text),
            #[cfg(any(test, feature = "conformance"))]
            Value::ResolvedSelect(value) => Some(Self::ResolvedSelect(value.text())),
            Value::Formatted(value) => Some(Self::Formatted(value.text())),
            Value::Number(value) => Some(Self::Number(value)),
        }
    }

    fn emit_expression<S: FormatSink + ?Sized>(self, sink: &mut S, host: &impl Host) {
        match self {
            Self::Null => {}
            Self::Bool(v) => sink.expression(if v { "true" } else { "false" }),
            Self::Int(v) => {
                let rendered = format_i64(v);
                sink.expression(rendered.as_str());
            }
            Self::Float(v) => sink.expression(&v.to_string()),
            Self::Text(v) | Self::ExactText(v) => emit_string_expression(sink, v, host),
            Self::Fallback(v) => emit_fallback(sink, v),
            #[cfg(any(test, feature = "conformance"))]
            Self::ResolvedSelect(v) => sink.expression(v),
            Self::Formatted(v) => sink.expression(v),
            Self::Number(v) => match &v.value {
                NumberValue::Integer(value) => {
                    let rendered = format_i64(*value);
                    sink.expression(rendered.as_str());
                }
                NumberValue::Decimal(value) => sink.expression(&value.to_string()),
                NumberValue::NonFinite(value) => sink.expression(&value.to_string()),
            },
        }
    }

    // Return borrowed text when possible. For numbers, replace the contents
    // of the caller's scratch string and leave its allocation available for reuse.
    fn display_into(self, text: &mut String) -> Option<&'a str> {
        use core::fmt::Write;
        let number: &dyn fmt::Display = match self {
            Self::Null => return Some(""),
            Self::Bool(v) => return Some(if v { "true" } else { "false" }),
            Self::Text(v) | Self::ExactText(v) | Self::Fallback(v) | Self::Formatted(v) => {
                return Some(v);
            }
            #[cfg(any(test, feature = "conformance"))]
            Self::ResolvedSelect(v) => return Some(v),
            Self::Int(ref v) => v,
            Self::Float(ref v) => v,
            Self::Number(v) => match &v.value {
                NumberValue::Integer(v) => v,
                NumberValue::Decimal(v) => v,
                NumberValue::NonFinite(v) => v,
            },
        };
        text.clear();
        write!(text, "{number}").expect("writing to a string is infallible");
        None
    }

    fn format_display(self) -> Cow<'a, str> {
        let mut text = String::new();
        match self.display_into(&mut text) {
            Some(borrowed) => Cow::Borrowed(borrowed),
            None => Cow::Owned(text),
        }
    }

    fn matches_case(self, case: &str) -> bool {
        match self {
            Self::Null | Self::Fallback(_) | Self::Formatted(_) => false,
            Self::Bool(value) => (if value { "true" } else { "false" }) == case,
            Self::Int(value) => int_matches_case(value, case),
            Self::Float(value) => string_value_matches_case(&value.to_string(), case),
            Self::Text(value) => string_value_matches_case(value, case),
            Self::ExactText(value) => string_key_match(value, case),
            #[cfg(any(test, feature = "conformance"))]
            Self::ResolvedSelect(value) => value == case,
            Self::Number(number) if number.selection == NumberSelection::Invalid => false,
            Self::Number(number) => match &number.value {
                NumberValue::Decimal(value) => decimal_matches_canonical_case(value.as_ref(), case),
                _ => resolved_number_text_matches_case(number, case),
            },
        }
    }

    fn matches_string_case(self, case: &str) -> bool {
        match self {
            Self::Float(value) => display_matches_case(&value, case),
            Self::Text(value) => string_key_match(value, case),
            Self::Formatted(value) => value == case,
            Self::Number(value) => resolved_number_text_matches_case(value, case),
            _ => self.matches_case(case),
        }
    }

    fn is_falsey(self) -> bool {
        match self {
            Self::Null => true,
            Self::Bool(v) => !v,
            Self::Int(v) => v == 0,
            Self::Float(v) => v == 0.0,
            Self::Text(v) => v.is_empty(),
            Self::ExactText(v) => v.is_empty(),
            Self::Fallback(v) => v.is_empty(),
            #[cfg(any(test, feature = "conformance"))]
            Self::ResolvedSelect(v) => v == "0",
            Self::Formatted(v) => v.is_empty(),
            Self::Number(v) => match &v.value {
                NumberValue::Integer(value) => *value == 0,
                NumberValue::Decimal(value) => value.is_zero(),
                NumberValue::NonFinite(value) => *value == 0.0,
            },
        }
    }
}

fn emit_string_expression<S: FormatSink + ?Sized>(sink: &mut S, value: &str, host: &impl Host) {
    if sink.wants_structured_output() {
        let mut tag = super::inline::InlineText::new();
        sink.formatted_value(&FormattedValue {
            kind: FormattedValueKind::String,
            value: Cow::Borrowed(value),
            locale: host.locale().map(|locale| tag.locale(locale)),
            id: None,
            direction: None,
            fields: &[],
        });
    } else {
        sink.expression(value);
    }
}

fn emit_fallback<S: FormatSink + ?Sized>(sink: &mut S, rendered: &str) {
    let source = rendered
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or(rendered);
    sink.fallback(source, rendered);
}

fn resolved_number_text_matches_case(number: &ResolvedNumber, case: &str) -> bool {
    match &number.value {
        NumberValue::Integer(value) => int_matches_case(*value, case),
        NumberValue::Decimal(value) => display_matches_case(value.as_ref(), case),
        NumberValue::NonFinite(value) => display_matches_case(value, case),
    }
}

/// Allocation-free view of a canonical numeric selector key.
///
/// The digits stay borrowed from the catalog string. Nonzero bounds are
/// expressed in the same base-10 magnitudes used by [`Decimal`], so matching
/// only needs a digit walk when the bounds and sign already agree.
struct CanonicalDecimalCase<'a> {
    integer_digits: &'a [u8],
    fraction_digits: &'a [u8],
    negative: bool,
    nonzero_bounds: Option<(i16, i16)>,
}

impl<'a> CanonicalDecimalCase<'a> {
    fn parse(case: &'a str) -> Option<Self> {
        let parts = parse_number_literal_parts(case)?;

        // Exact numeric selection uses one canonical plain-decimal spelling.
        // The shared parser already rejects a leading plus and redundant
        // integer leading zeros. Exponents and fractional trailing zeros are
        // valid MF2 syntax, but they are not canonical exact keys.
        if !parts.exponent_digits.is_empty()
            || parts
                .fraction_digits
                .last()
                .is_some_and(|digit| *digit == b'0')
        {
            return None;
        }

        let mut first_nonzero = None;
        let mut last_nonzero = None;
        for (index, byte) in parts
            .integer_digits
            .iter()
            .chain(parts.fraction_digits)
            .copied()
            .enumerate()
        {
            if byte != b'0' {
                first_nonzero.get_or_insert(index);
                last_nonzero = Some(index);
            }
        }

        let nonzero_bounds = match (first_nonzero, last_nonzero) {
            (Some(first), Some(last)) => {
                let integer_digits = i64::try_from(parts.integer_digits.len()).ok()?;
                let first = i64::try_from(first).ok()?;
                let last = i64::try_from(last).ok()?;
                let high = integer_digits.checked_sub(1)?.checked_sub(first)?;
                let low = integer_digits.checked_sub(1)?.checked_sub(last)?;
                Some((i16::try_from(high).ok()?, i16::try_from(low).ok()?))
            }
            // Signed zero and zero with an explicit fractional part are not
            // canonical. The only canonical zero key is exactly `0`.
            (None, None) if !parts.negative && parts.fraction_digits.is_empty() => None,
            (None, None) => return None,
            _ => return None,
        };

        Some(Self {
            integer_digits: parts.integer_digits,
            fraction_digits: parts.fraction_digits,
            negative: parts.negative,
            nonzero_bounds,
        })
    }

    fn digit_at(&self, magnitude: i16) -> u8 {
        let Ok(integer_digit_count) = i64::try_from(self.integer_digits.len()) else {
            return 0;
        };
        let Some(ordinal) = integer_digit_count
            .checked_sub(1)
            .and_then(|value| value.checked_sub(i64::from(magnitude)))
            .and_then(|value| usize::try_from(value).ok())
        else {
            return 0;
        };
        if ordinal < self.integer_digits.len() {
            self.integer_digits[ordinal] - b'0'
        } else {
            self.fraction_digits
                .get(ordinal - self.integer_digits.len())
                .copied()
                .map_or(0, |byte| byte - b'0')
        }
    }
}

fn decimal_matches_canonical_case(value: &Decimal, case: &str) -> bool {
    let Some(case) = CanonicalDecimalCase::parse(case) else {
        return false;
    };
    let value_is_zero = value.is_zero();
    if value_is_zero || case.nonzero_bounds.is_none() {
        return value_is_zero && case.nonzero_bounds.is_none();
    }

    if (value.sign() == Sign::Negative) != case.negative {
        return false;
    }

    let value = &value.absolute;
    let high = value.nonzero_magnitude_start();
    let low = value.nonzero_magnitude_end();

    case.nonzero_bounds == Some((high, low))
        && (low..=high).all(|magnitude| value.digit_at(magnitude) == case.digit_at(magnitude))
}

fn display_matches_case(value: &impl fmt::Display, case: &str) -> bool {
    struct CompareWriter<'a> {
        expected: &'a [u8],
        position: usize,
        equal: bool,
    }

    impl fmt::Write for CompareWriter<'_> {
        fn write_str(&mut self, value: &str) -> fmt::Result {
            let end = self.position.saturating_add(value.len());
            if self.expected.get(self.position..end) != Some(value.as_bytes()) {
                self.equal = false;
            }
            self.position = end;
            Ok(())
        }
    }

    let mut writer = CompareWriter {
        expected: case.as_bytes(),
        position: 0,
        equal: true,
    };
    let _ = fmt::write(&mut writer, format_args!("{value}"));
    writer.equal && writer.position == writer.expected.len()
}

fn emit_value_ref<S: FormatSink + ?Sized>(
    sink: &mut S,
    catalog: &Catalog,
    value: &Value<'_>,
    host: &impl Host,
) {
    if sink.wants_structured_output() {
        let part = match value {
            Value::String(text) => Some((FormattedValueKind::String, Cow::Borrowed(text.text()))),
            Value::Formatted(value) => Some((value.kind(), Cow::Borrowed(value.text()))),
            Value::Number(number) => Some((FormattedValueKind::Number, Cow::Owned(number.text()))),
            _ => None,
        };
        if let Some((kind, text)) = part {
            value.direction().emit_part(
                sink,
                FormattedValue {
                    kind,
                    value: text,
                    locale: None,
                    id: None,
                    direction: None,
                    fields: &[],
                },
            );
            return;
        }
    }
    if let Value::String(text) = value {
        text.direction
            .emit(sink, |sink| sink.expression(text.text()));
    } else if let Some(view) = ValueView::from_value(value, catalog) {
        value
            .direction()
            .emit(sink, |sink| view.emit_expression(sink, host));
    }
}

impl ValueDirection {
    fn for_locale(direction: Option<FormatDirection>) -> Self {
        match direction {
            Some(FormatDirection::LeftToRight) => Self::Unspecified,
            Some(FormatDirection::RightToLeft) => Self::Rtl,
            None => Self::Auto,
        }
    }

    pub(crate) fn emit_part<S: FormatSink + ?Sized>(
        self,
        sink: &mut S,
        mut value: FormattedValue<'_>,
    ) {
        value.direction = self.resolve_direction(value.direction);
        self.emit(sink, |sink| sink.formatted_value(&value));
    }

    pub(super) fn resolve_direction(
        self,
        default: Option<FormatDirection>,
    ) -> Option<FormatDirection> {
        match self {
            Self::Unspecified => default,
            Self::Auto => None,
            Self::Ltr => Some(FormatDirection::LeftToRight),
            Self::Rtl => Some(FormatDirection::RightToLeft),
        }
    }

    pub(crate) fn emit<S: FormatSink + ?Sized>(self, sink: &mut S, emit: impl FnOnce(&mut S)) {
        let opening = match self {
            Self::Unspecified => return emit(sink),
            Self::Auto => "\u{2068}",
            Self::Ltr => "\u{2066}",
            Self::Rtl => "\u{2067}",
        };
        sink.bidi_isolation(opening);
        emit(sink);
        sink.bidi_isolation("\u{2069}");
    }
}

fn with_isolation<S: FormatSink + ?Sized>(sink: &mut S, isolate: bool, emit: impl FnOnce(&mut S)) {
    if isolate {
        ValueDirection::Auto.emit(sink, emit);
    } else {
        emit(sink);
    }
}

fn emit_output_value<H: Host, S: FormatSink + ?Sized>(
    sink: &mut S,
    host: &mut H,
    index: &H::CatalogIndex,
    catalog: &Catalog,
    value: &Value<'_>,
    id: Option<&str>,
    isolate: bool,
) {
    // Explicit isolation is emitted along with the formatted value.
    let direction = if !isolate || value.direction() != ValueDirection::Unspecified {
        ValueDirection::Unspecified
    } else if matches!(value, Value::Formatted(_))
        || matches!(value, Value::Number(n) if !n.is_integer_input)
    {
        ValueDirection::for_locale(host.locale_direction())
    } else {
        ValueDirection::Auto
    };
    direction.emit(sink, |sink| {
        let mut forwarded = match id {
            Some(id) => SinkForward::identified(sink, id),
            None => SinkForward::new(sink),
        };
        if !host.format_default_to(catalog, index, value, &mut forwarded) {
            emit_value_ref(&mut forwarded, catalog, value, host);
        }
    });
}

fn emit_missing_arg<S: FormatSink + ?Sized>(sink: &mut S, catalog: &Catalog, key_id: StrId) {
    let key = argument_name(catalog, key_id);
    let mut fallback = String::with_capacity(key.len() + 3);
    fallback.push_str("{$");
    fallback.push_str(key);
    fallback.push('}');
    sink.fallback(&fallback[1..fallback.len() - 1], &fallback);
}

fn format_value_display<'a>(value: &'a Value<'a>, catalog: &'a Catalog) -> Cow<'a, str> {
    ValueView::from_value(value, catalog).map_or(Cow::Borrowed(""), ValueView::format_display)
}

// MF2 keys are already NFC. Compare unchanged text first, then stream the
// selector through NFC on a non-ASCII miss. Never rewrite the displayed value.
#[inline]
fn string_key_match(value: &str, key: &str) -> bool {
    value == key
        || (!value.is_ascii()
            && ComposingNormalizer::new_nfc()
                .normalize_iter(value.chars())
                .eq(key.chars()))
}

fn string_value_matches_case(value: &str, case: &str) -> bool {
    let matches = |value: &str| {
        value == case || truncated_numeric_match(value, case) || percent_one_match(value, case)
    };
    if matches(value) {
        return true;
    }
    // Only retry when removing an isolation control actually changes the text.
    const ISOLATES: [char; 4] = ['\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}'];
    if value.is_ascii() || !value.contains(ISOLATES) {
        return false;
    }
    let stripped: String = value.chars().filter(|ch| !ISOLATES.contains(ch)).collect();
    matches(&stripped)
}

pub(crate) struct IntText {
    buf: [u8; 20],
    start: usize,
}

impl IntText {
    pub(crate) fn as_str(&self) -> &str {
        str::from_utf8(&self.buf[self.start..]).expect("integer formatting is ASCII")
    }
}

pub(crate) fn format_i64(value: i64) -> IntText {
    // Render integers into a fixed stack buffer so direct interpolation and
    // selector matching do not allocate in the VM hot path.
    let mut buf = [0_u8; 20];
    let mut pos = buf.len();
    let mut n = value.unsigned_abs();

    loop {
        pos -= 1;
        buf[pos] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }

    if value < 0 {
        pos -= 1;
        buf[pos] = b'-';
    }

    IntText { buf, start: pos }
}

fn int_matches_case(value: i64, case: &str) -> bool {
    format_i64(value).as_str() == case
}

fn percent_one_match(value: &str, case: &str) -> bool {
    if case != "one" {
        return false;
    }
    let Some(number) = value.strip_suffix('%') else {
        return false;
    };
    let Ok(parsed) = number.parse::<f64>() else {
        return false;
    };
    parsed == 1.0
}

fn truncated_numeric_match(value: &str, case: &str) -> bool {
    let digits = case.strip_prefix('-').unwrap_or(case);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let value = value.trim();
    let value = if case.starts_with('-') {
        value
    } else {
        value.strip_prefix('+').unwrap_or(value)
    };
    let integer = value.split_once('.').map_or(value, |(integer, _)| integer);
    integer == case && !value.contains(['e', 'E'])
}

fn is_falsey(value: &Value<'_>, catalog: &Catalog) -> bool {
    ValueView::from_value(value, catalog).is_none_or(ValueView::is_falsey)
}

fn argument_name(catalog: &Catalog, id: StrId) -> &str {
    catalog.string(id).unwrap_or("<invalid-id>")
}

fn record_missing_arg(
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    catalog: &Catalog,
    key_id: StrId,
) {
    if let Some(sink) = diagnostics {
        sink.record(FormatError::MissingArg(
            argument_name(catalog, key_id).to_string(),
        ));
    }
}

fn record_bad_selector(
    diagnostics: &mut Option<&mut dyn DiagnosticsSink>,
    source: Option<FormatError>,
) {
    record_diagnostic(
        diagnostics,
        FormatError::BadSelector {
            source: source.map(Box::new),
        },
    );
}

fn into_bad_selector(error: FormatError) -> FormatError {
    match error {
        bad_selector @ FormatError::BadSelector { .. } => bad_selector,
        source => FormatError::BadSelector {
            source: Some(Box::new(source)),
        },
    }
}

fn read_u16(bytes: &[u8], pos: usize) -> Result<u16, FormatError> {
    let Some(raw) = bytes.get(pos..pos + 2) else {
        return Err(FormatError::BadPc {
            pc: bad_pc_from_pos(pos)?,
        });
    };
    Ok(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(bytes: &[u8], pos: usize) -> Result<u32, FormatError> {
    let Some(raw) = bytes.get(pos..pos + 4) else {
        return Err(FormatError::BadPc {
            pc: bad_pc_from_pos(pos)?,
        });
    };
    Ok(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn bad_pc_from_pos(pos: usize) -> Result<u32, FormatError> {
    u32::try_from(pos).map_err(|_| FormatError::Trap(Trap::ProgramCounterOverflow))
}

#[cfg(test)]
mod tests {
    use alloc::{format, string::String, vec, vec::Vec};
    use core::str::FromStr;

    use super::*;

    fn canonical_decimal_reference(value: &Decimal) -> String {
        if value.is_zero() {
            return String::from("0");
        }

        let mut value = value.clone();
        value.absolute.trim_start();
        value.absolute.trim_end();
        if value.sign == Sign::Positive {
            value.sign = Sign::None;
        }
        value.to_string()
    }

    #[test]
    fn canonical_decimal_case_comparison_matches_allocating_reference() {
        let mut values = [
            "-10000.5000",
            "-100",
            "-1.050",
            "-0.00",
            "0",
            "+0.000",
            "0.0001",
            "0.5",
            "1",
            "+1.000",
            "1.05",
            "42.00",
            "100",
            "000123456789012345678901234567890.01000000000000000000",
        ]
        .map(|text| Decimal::from_str(text).expect("test value must be a decimal"))
        .to_vec();
        let mut large = Decimal::from(1);
        large.multiply_pow10(1_000);
        values.push(large);
        let mut small = Decimal::from(-1);
        small.multiply_pow10(-1_000);
        values.push(small);

        let mut cases = vec![
            String::from("0"),
            String::from("-0"),
            String::from("0.0"),
            String::from("-0.00"),
            String::from("1"),
            String::from("1.0"),
            String::from("1.00"),
            String::from("1e0"),
            String::from("1E+0"),
            String::from("0.0001"),
            String::from("0.00010"),
            String::from("-1.05"),
            String::from("-1.050"),
            String::from("100"),
            String::from("1e2"),
            String::from("123456789012345678901234567890.01"),
        ];
        cases.extend(values.iter().map(canonical_decimal_reference));

        for value in &values {
            let reference = canonical_decimal_reference(value);
            for case in &cases {
                assert_eq!(
                    decimal_matches_canonical_case(value, case),
                    case == &reference,
                    "allocation-free comparison diverged for {value} and {case} (canonical {reference})"
                );
            }
        }

        let one = Decimal::from(1);
        for invalid in [
            "+1", "01", "-01", ".1", "1.", "1e", "1e+", "1e1e1", "NaN", "∞",
        ] {
            assert!(
                !decimal_matches_canonical_case(&one, invalid),
                "invalid MF2 numeric key {invalid} must not match"
            );
        }
    }

    #[test]
    fn canonical_decimal_case_rejects_equivalent_noncanonical_spellings() {
        for (value, canonical, noncanonical) in [
            ("1.00", "1", &["1.0", "1.00", "1e0"][..]),
            ("1.2300", "1.23", &["1.2300", "123e-2"][..]),
            ("-0.00", "0", &["-0", "0.0", "-0.00", "0e0"][..]),
            ("+42.0", "42", &["+42", "42.0", "420e-1"][..]),
        ] {
            let value = Decimal::from_str(value).expect("test value must be a decimal");
            assert!(decimal_matches_canonical_case(&value, canonical));
            for case in noncanonical {
                assert!(
                    !decimal_matches_canonical_case(&value, case),
                    "noncanonical key {case} matched {value}"
                );
            }
        }
    }

    #[test]
    fn integer_case_comparison_uses_canonical_stack_text() {
        for (value, canonical, noncanonical) in [
            (1, "1", &["1.0", "1e0", "+1"][..]),
            (0, "0", &["-0", "0.0", "0e0"][..]),
            (
                i64::MAX,
                "9223372036854775807",
                &["9223372036854775807.0"][..],
            ),
            (
                i64::MIN,
                "-9223372036854775808",
                &["-9223372036854775808e0"][..],
            ),
        ] {
            assert!(int_matches_case(value, canonical));
            for case in noncanonical {
                assert!(!int_matches_case(value, case));
            }
        }
    }

    #[test]
    fn host_remains_object_safe() {
        let mut host = NoopHost;
        let _host: &mut dyn Host<CatalogIndex = ()> = &mut host;
    }
    use crate::runtime::Formatter;
    use crate::runtime::catalog::{
        FuncEntry, MessageEntry, build_catalog, build_catalog_with_funcs,
    };
    use crate::runtime::error::{CatalogError, ImplementationFailure, MessageFunctionError};
    use crate::runtime::schema::TestOps;
    use crate::runtime::value::{NumberFormatOptions, NumberSelection, NumberValue};

    #[test]
    fn invalid_execution_value_indices_have_their_own_trap() {
        let args: [(u32, Value<'_>); 0] = [];
        assert_eq!(
            stored_value(&[], &args, 0).expect_err("empty arena must reject an index"),
            FormatError::Trap(Trap::InvalidValueIndex)
        );
    }

    #[test]
    fn project_select_uses_the_prechecked_host_path() {
        #[derive(Default)]
        struct ProjectionHost;

        impl Host for ProjectionHost {
            type CatalogIndex = ();

            fn index(&mut self, _catalog: &Catalog) -> Result<Self::CatalogIndex, FormatError> {
                Ok(())
            }

            fn call(
                &mut self,
                _catalog: &Catalog,
                _index: &Self::CatalogIndex,
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                panic!("stored projection must not use the ordinary call path")
            }

            fn project_select(
                &mut self,
                _catalog: &Catalog,
                _index: &Self::CatalogIndex,
                _fn_id: u16,
                value: &Value<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                assert_eq!(value, &Value::Int(1));
                Ok(Value::StrRef(2))
            }
        }

        let code = TestOps::new()
            .load_arg(1)
            .project_select(0)
            .select_begin()
            .case_str(2, "hit")
            .case_default("other")
            .label("hit")
            .out_slice(0, 3)
            .jmp("end")
            .label("other")
            .out_slice(3, 5)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "value", "one"], "hitother", &code);
        let mut formatter = Formatter::new(&catalog, ProjectionHost).expect("host");
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id(
                "main",
                &[(arg_id(&catalog, "value"), Value::Int(1))],
                &mut sink,
            )
            .expect("formatted");
        assert_eq!(sink, "hit");
        assert!(errors.is_empty());
    }

    #[test]
    fn default_project_select_delegates_with_the_stored_value() {
        #[derive(Default)]
        struct DefaultProjectionHost;

        impl Host for DefaultProjectionHost {
            type CatalogIndex = ();

            fn index(&mut self, _catalog: &Catalog) -> Result<Self::CatalogIndex, FormatError> {
                Ok(())
            }

            fn call(
                &mut self,
                _catalog: &Catalog,
                _index: &Self::CatalogIndex,
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                panic!("projection should delegate to call_select")
            }

            fn call_select(
                &mut self,
                _catalog: &Catalog,
                _index: &Self::CatalogIndex,
                fn_id: u16,
                args: &[Value<'_>],
                opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                assert_eq!(fn_id, 0);
                assert_eq!(args, &[Value::Int(1)]);
                assert!(opts.is_empty());
                Ok(Value::StrRef(2))
            }
        }

        let code = TestOps::new()
            .load_arg(1)
            .project_select(0)
            .select_begin()
            .case_str(2, "hit")
            .case_default("other")
            .label("hit")
            .out_slice(0, 3)
            .jmp("end")
            .label("other")
            .out_slice(3, 5)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "value", "one"], "hitother", &code);
        let mut formatter = Formatter::new(&catalog, DefaultProjectionHost).expect("host");
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id(
                "main",
                &[(arg_id(&catalog, "value"), Value::Int(1))],
                &mut sink,
            )
            .expect("formatted");
        assert_eq!(sink, "hit");
        assert!(errors.is_empty());
    }

    fn catalog_for_test(strings: &[&str], literals: &str, code: &[u8]) -> Catalog {
        let bytes = if let Some(func_count) = max_function_id(code).map(|id| usize::from(id) + 1) {
            let funcs = (0..func_count)
                .map(|_| FuncEntry {
                    // Tests that only care about call mechanics do not need
                    // distinct function names; reusing pool string 0 keeps the
                    // handcrafted catalog fixture small while satisfying the
                    // verifier's function-table invariant.
                    name_str_id: 0,
                    static_options: vec![],
                })
                .collect::<Vec<_>>();
            build_catalog_with_funcs(
                strings,
                literals,
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                code,
                &funcs,
            )
        } else {
            build_catalog(
                strings,
                literals,
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                code,
            )
        };
        Catalog::from_bytes(&bytes).expect("valid catalog")
    }

    fn max_function_id(code: &[u8]) -> Option<u16> {
        let mut pc = 0_u32;
        let mut max_fn_id = None;
        while (pc as usize) < code.len() {
            let decoded = decode(code, pc).expect("well-formed test bytecode");
            if matches!(
                decoded.opcode,
                Opcode::CallFunc | Opcode::CallSelect | Opcode::ProjectSelect
            ) {
                let fn_id = u16::from_le_bytes([code[pc as usize + 1], code[pc as usize + 2]]);
                max_fn_id = Some(max_fn_id.map_or(fn_id, |current: u16| current.max(fn_id)));
            }
            pc = decoded.next_pc;
        }
        max_fn_id
    }

    fn formatter_noop(catalog: &Catalog) -> Formatter<'_, NoopHost> {
        Formatter::new(catalog, NoopHost).expect("noop host")
    }

    fn arg_id(catalog: &Catalog, name: &str) -> u32 {
        catalog.string_id(name).expect("arg id")
    }

    #[test]
    fn function_options_filter_values_but_preserve_provenance() {
        let raw = vec![(1, Value::Fallback(2)), (3, Value::Int(4))];
        let options = FunctionOptions::new(&raw);
        assert!(!options.is_empty());
        assert_eq!(options.len(), 1);
        assert_eq!(options.get(1), None);
        assert_eq!(options.get(3), Some(&Value::Int(4)));
        assert!(options.was_dynamic(1));
        assert!(options.was_unresolved(1));
        assert!(options.was_dynamic(3));

        let all_fallback = FunctionOptions::new(&[(1, Value::Fallback(2))]);
        assert!(all_fallback.is_empty());
        assert_eq!(all_fallback.len(), 0);
        assert_eq!(all_fallback.get(1), None);
        assert!(all_fallback.was_dynamic(1));
        assert!(all_fallback.was_unresolved(1));
    }

    trait FormatterTestExt<H: Host> {
        fn format_by_id_for_test(
            &mut self,
            message_id: &str,
            args: &dyn Args,
        ) -> Result<String, FormatError>;
        fn format_to_for_test_by_id(
            &mut self,
            message_id: &str,
            args: &dyn Args,
            sink: &mut dyn FormatSink,
        ) -> Result<Vec<FormatError>, FormatError>;
    }

    impl<H: Host> FormatterTestExt<H> for Formatter<'_, H> {
        fn format_by_id_for_test(
            &mut self,
            message_id: &str,
            args: &dyn Args,
        ) -> Result<String, FormatError> {
            let message = self.resolve(message_id)?;
            let mut sink = String::new();
            self.format_to(message, args, &mut sink, None)?;
            Ok(sink)
        }

        fn format_to_for_test_by_id(
            &mut self,
            message_id: &str,
            args: &dyn Args,
            sink: &mut dyn FormatSink,
        ) -> Result<Vec<FormatError>, FormatError> {
            let message = self.resolve(message_id)?;
            let mut errors = vec![];
            self.format_to(message, args, sink, Some(&mut errors))?;
            Ok(errors)
        }
    }

    #[test]
    fn executes_literal_and_arg() {
        let code = TestOps::new()
            .out_slice(0, 6)
            .out_arg(1)
            .out_slice(6, 1)
            .halt()
            .build();
        let catalog = catalog_for_test(&["hello", "name"], "Hello !", &code);
        let mut formatter = formatter_noop(&catalog);
        let args = vec![(arg_id(&catalog, "name"), Value::from("World"))];
        let out = formatter
            .format_by_id_for_test("hello", &args)
            .expect("formatted");
        assert_eq!(out, "Hello World!");
    }

    #[test]
    fn missing_arg_renders_fallback() {
        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let out = formatter
            .format_by_id_for_test("main", &[])
            .expect("formatted");
        assert_eq!(out, "{$name}");
    }

    #[test]
    fn local_store_load_round_trip_and_replace() {
        let code = TestOps::new()
            .push_const(1)
            .store_local(0)
            .push_const(2)
            .store_local(0)
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "first", "second"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let out = formatter
            .format_by_id_for_test("main", &[])
            .expect("formatted");
        assert_eq!(out, "second");
    }

    #[test]
    fn local_slots_are_fresh_for_each_invocation() {
        let first_code = TestOps::new().push_const(1).store_local(0).halt().build();
        let second_entry = u32::try_from(first_code.len()).expect("code length fits u32");
        let mut code = first_code;
        code.extend_from_slice(&TestOps::new().load_local(0).out_val().halt().build());
        let catalog_bytes = build_catalog(
            &["first", "second", "stored"],
            "",
            &[
                MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                },
                MessageEntry {
                    name_str_id: 1,
                    entry_pc: second_entry,
                },
            ],
            &code,
        );
        assert_eq!(
            Catalog::from_bytes(&catalog_bytes).expect_err("uninitialized local must reject"),
            CatalogError::InvalidLocalSlot {
                pc: second_entry,
                slot: 0,
            }
        );
    }

    #[test]
    fn invalid_local_slots_are_rejected_without_resizing() {
        for slot in [0, u32::MAX] {
            let code = TestOps::new().load_local(slot).out_val().halt().build();
            let bytes = build_catalog(
                &["main"],
                "",
                &[MessageEntry {
                    name_str_id: 0,
                    entry_pc: 0,
                }],
                &code,
            );
            assert_eq!(
                Catalog::from_bytes(&bytes).expect_err("invalid local must reject"),
                CatalogError::InvalidLocalSlot { pc: 0, slot }
            );
        }

        let code = TestOps::new()
            .push_const(0)
            .store_local(u32::MAX)
            .halt()
            .build();
        let bytes = build_catalog(
            &["main", "value"],
            "",
            &[MessageEntry {
                name_str_id: 0,
                entry_pc: 0,
            }],
            &code,
        );
        assert_eq!(
            Catalog::from_bytes(&bytes).expect_err("huge store must reject"),
            CatalogError::InvalidLocalSlot {
                pc: 5,
                slot: u32::MAX,
            }
        );
    }

    #[test]
    fn missing_arg_direct_interpolation_records_diagnostic() {
        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "{$name}");
        assert_eq!(errors, vec![FormatError::MissingArg("name".to_string())]);
    }

    #[test]
    fn local_binding_finalizes_missing_arg_fallback_and_diagnostic() {
        let code = TestOps::new()
            .load_arg(1)
            .expr_fallback(2)
            .store_local(0)
            .load_local(0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "missing", "{$missing}"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "{$missing}");
        assert_eq!(errors, vec![FormatError::MissingArg("missing".to_string())]);
    }

    #[test]
    fn fallback_local_is_not_a_selector_and_reports_bad_selector() {
        let code = TestOps::new()
            .load_arg(1)
            .expr_fallback(2)
            .store_local(0)
            .load_local(0)
            .select_begin()
            .case_str(3, "hit")
            .case_default("other")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("other")
            .out_slice(1, 5)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "missing", "{$missing}", "hit"], "Xother", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "other");
        assert_eq!(
            errors,
            vec![
                FormatError::MissingArg("missing".to_string()),
                FormatError::BadSelector { source: None },
            ]
        );
    }

    #[test]
    fn missing_arg_in_function_call_records_diagnostic_and_uses_expr_fallback() {
        let code = TestOps::new()
            .load_arg(1)
            .expr_fallback(2)
            .call_func(9, 1, 0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "name", "{$name}"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "{$name}");
        assert_eq!(
            errors,
            vec![
                FormatError::MissingArg("name".to_string()),
                FormatError::UnknownFunction {
                    name: "main".into(),
                    fn_id: 9
                },
            ]
        );
    }

    #[test]
    fn missing_operands_are_reported_in_load_order() {
        let code = TestOps::new()
            .load_arg(1)
            .load_arg(2)
            .expr_fallback(3)
            .call_func(9, 2, 0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "a", "b", "{$a}"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .unwrap();
        assert_eq!(sink, "{$a}");
        assert_eq!(
            errors,
            vec![
                FormatError::MissingArg("a".to_string()),
                FormatError::MissingArg("b".to_string()),
                FormatError::UnknownFunction {
                    name: "main".into(),
                    fn_id: 9
                },
            ]
        );
    }

    #[cfg(feature = "compile")]
    #[cfg(feature = "icu")]
    #[test]
    fn failed_operand_suppresses_only_its_own_option_diagnostics() {
        use crate::runtime::BuiltinHost;
        let catalog = Catalog::compile_str(
            "{$x :number minimumFractionDigits=$skip} {$n :number minimumFractionDigits=$digits}",
        )
        .unwrap();
        let host = BuiltinHost::new(&"en".parse().unwrap()).unwrap();
        let mut formatter = Formatter::new(&catalog, host).unwrap();
        let args = [(catalog.string_id("n").unwrap(), Value::Int(42))];
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &args, &mut sink)
            .unwrap();
        assert_eq!(sink, "\u{2068}{$x}\u{2069} 42");
        assert_eq!(
            errors,
            vec![
                FormatError::MissingArg("x".to_string()),
                FormatError::Function(MessageFunctionError::BadOperand),
                FormatError::MissingArg("digits".to_string()),
                FormatError::Function(MessageFunctionError::BadOption),
            ]
        );
        assert_eq!(
            formatter.format_by_id_for_test("main", &args).unwrap(),
            sink
        );
    }

    #[test]
    fn propagated_local_fallback_skips_reannotation() {
        let code = TestOps::new()
            .load_arg(1)
            .expr_fallback(2)
            .store_local(0)
            .load_local(0)
            .expr_fallback(3)
            .call_func(0, 1, 0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "missing", "{$missing}", "{$a}"], "", &code);
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_, _, _| panic!("fallback operand must not call the host")),
        )
        .expect("host");
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "{$a}");
        assert_eq!(errors, vec![FormatError::MissingArg("missing".to_string())]);
    }

    #[test]
    fn propagated_fallback_skips_nested_call_after_option_operands() {
        let code = TestOps::new()
            .load_arg(1)
            .expr_fallback(2)
            .store_local(0)
            .load_local(0)
            .push_const(4)
            .push_const(5)
            .expr_fallback(3)
            .call_func(0, 1, 1)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(
            &[
                "main",
                "missing",
                "{$missing}",
                "{$outer}",
                "option",
                "value",
            ],
            "",
            &code,
        );
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_, _, _| panic!("propagated fallback must not call the host")),
        )
        .expect("host");
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "{$outer}");
        assert_eq!(errors, vec![FormatError::MissingArg("missing".to_string())]);

        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_, _, _| panic!("propagated fallback must not call the host")),
        )
        .expect("host");
        assert_eq!(
            formatter
                .format_by_id_for_test("main", &[])
                .expect("formatted"),
            "{$outer}"
        );
    }

    #[test]
    fn expr_fallback_uses_strref_when_catalog_string_exists() {
        let catalog = catalog_for_test(&["main", "{$name}"], "", &[Opcode::Halt as u8]);
        let mut state = ExprState {
            fallback_id: Some(1),
            ..ExprState::default()
        };
        let value = state.take_fallback(&catalog).expect("fallback");
        assert_eq!(state.fallback_id, None);

        assert_eq!(value, Value::Fallback(1));
    }

    #[test]
    fn missing_selector_records_diagnostic_and_uses_default_arm() {
        let code = TestOps::new()
            .select_arg(1)
            .case_str(2, "hit")
            .case_default("default")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("default")
            .out_slice(1, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "sel", "hit"], "HD", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "D");
        assert_eq!(
            errors,
            vec![
                FormatError::MissingArg("sel".to_string()),
                FormatError::BadSelector { source: None },
            ]
        );
    }

    #[test]
    fn checked_local_selector_reports_fallback_once() {
        let code = TestOps::new()
            .load_arg(1)
            .expr_fallback(3)
            .store_local(0)
            .check_selector(0)
            .select_local(0)
            .case_str(2, "hit")
            .case_default("fallback")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("fallback")
            .out_slice(1, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "missing", "hit", "{$missing}"], "HF", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .expect("formatted");
        assert_eq!(sink, "F");
        assert_eq!(
            errors,
            vec![
                FormatError::MissingArg("missing".to_string()),
                FormatError::BadSelector { source: None },
            ]
        );
    }

    #[test]
    fn invalid_stored_number_selection_does_not_match_and_reports_once() {
        let code = TestOps::new()
            .load_arg(1)
            .store_local(0)
            .load_local(0)
            .select_begin()
            .case_str(2, "hit")
            .case_default("other")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("other")
            .out_slice(1, 5)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "value", "1", "other"], "Xother", &code);
        let mut formatter = formatter_noop(&catalog);
        let value = Value::Number(ResolvedNumber::new(
            NumberValue::Integer(1),
            NumberFormatOptions::DEFAULT,
            NumberSelection::Invalid,
            true,
        ));
        let args = vec![(arg_id(&catalog, "value"), value)];
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &args, &mut sink)
            .expect("formatted");
        assert_eq!(sink, "other");
        assert_eq!(errors, vec![FormatError::BadSelector { source: None }]);
    }

    #[test]
    fn selector_call_error_records_bad_selector_and_uses_default_arm() {
        #[derive(Default)]
        struct FailingSelectHost;

        impl Host for FailingSelectHost {
            type CatalogIndex = ();
            fn index(&mut self, _catalog: &Catalog) -> Result<(), FormatError> {
                Ok(())
            }
            fn call(
                &mut self,
                _catalog: &Catalog,
                _index: &(),
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                panic!("call_select opcode must not dispatch to call()")
            }

            fn call_select(
                &mut self,
                _catalog: &Catalog,
                _index: &(),
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                Err(HostCallError::Function(MessageFunctionError::BadOperand))
            }
        }

        let code = TestOps::new()
            .load_arg(1)
            .call_select(0, 1, 0)
            .select_begin()
            .case_str(2, "hit")
            .case_default("default")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("default")
            .out_slice(1, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "sel", "hit"], "HD", &code);
        let mut formatter = Formatter::new(&catalog, FailingSelectHost).expect("host");
        let args = vec![(arg_id(&catalog, "sel"), Value::Int(1))];
        let mut sink = String::new();
        let errors = formatter
            .format_to_for_test_by_id("main", &args, &mut sink)
            .expect("formatted");
        assert_eq!(sink, "D");
        assert_eq!(
            errors,
            vec![FormatError::BadSelector {
                source: Some(Box::new(FormatError::Function(
                    MessageFunctionError::BadOperand,
                ))),
            }]
        );
    }

    #[test]
    fn legacy_load_arg_select_begin_sequence_still_formats() {
        let code = TestOps::new()
            .load_arg(1)
            .select_begin()
            .case_str(2, "hit")
            .case_default("default")
            .label("hit")
            .out_slice(0, 1)
            .jmp("end")
            .label("default")
            .out_slice(1, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "sel", "hit"], "HD", &code);
        let mut formatter = formatter_noop(&catalog);
        let args = vec![(arg_id(&catalog, "sel"), Value::from("hit"))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "H");
    }

    #[test]
    fn unknown_function_is_error_by_default() {
        let code = TestOps::new().call_func(7, 0, 0).out_val().halt().build();
        let catalog = catalog_for_test(&["main"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let err = formatter
            .format_by_id_for_test("main", &[])
            .expect_err("must fail");
        assert_eq!(
            err,
            FormatError::UnknownFunction {
                name: "main".into(),
                fn_id: 7
            }
        );
    }

    #[test]
    fn call_func_preserves_option_count() {
        let code = TestOps::new()
            .push_const(1)
            .push_const(2)
            .call_func(1, 0, 1)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "k", "v"], "", &code);
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_fn_id, _args, opts| Ok(Value::from(opts.len().to_string()))),
        )
        .expect("host");
        let out = formatter
            .format_by_id_for_test("main", &[])
            .expect("formatted");
        assert_eq!(out, "1");
    }

    #[test]
    fn format_handle_matches_by_id() {
        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let handle = formatter.resolve("main").expect("resolved");
        let args = vec![(arg_id(&catalog, "name"), Value::from("Ada"))];
        let direct = formatter
            .format_by_id_for_test("main", &args)
            .expect("format");
        let mut sink = String::new();
        formatter
            .format_to(handle, &args, &mut sink, None)
            .expect("format");
        let resolved = sink;
        assert_eq!(direct, resolved);
    }

    #[test]
    fn out_arg_uses_borrowed_lookup_when_available() {
        struct RefOnlyArgs {
            value: OwnedValue,
        }

        impl Args for RefOnlyArgs {
            fn get_ref(&self, key: u32) -> Option<&Value<'_>> {
                (key == 1).then_some(&self.value)
            }
        }

        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let args = RefOnlyArgs {
            value: Value::from("Ada"),
        };
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "Ada");
    }

    #[test]
    fn string_value_matches_case_ignores_outer_isolates_for_rtl_text() {
        assert!(string_value_matches_case("\u{2067}שלום\u{2069}", "שלום"));
        assert!(string_value_matches_case("\u{2066}مرحبا\u{2069}", "مرحبا"));
    }

    #[test]
    fn string_value_matches_case_ignores_nested_isolates() {
        assert!(string_value_matches_case(
            "\u{2068}אב\u{2067}ג\u{2069}ד\u{2069}",
            "אבגד"
        ));
        assert!(string_value_matches_case(
            "\u{2068}ab\u{2067}cd\u{2069}ef\u{2069}",
            "abcdef"
        ));
    }

    #[test]
    fn string_value_matches_case_does_not_strip_non_isolate_bidi_marks() {
        assert!(!string_value_matches_case("\u{200F}abc", "abc"));
        assert!(!string_value_matches_case("\u{200E}שלום", "שלום"));
    }

    #[test]
    fn int_case_matching_handles_negative_numbers_without_string_roundtrip() {
        assert!(int_matches_case(-42, "-42"));
        assert!(!int_matches_case(-42, "42"));
    }

    #[test]
    fn float_nan_and_infinity_format_and_match_consistently() {
        let nan = ValueView::Float(f64::NAN);
        let inf = ValueView::Float(f64::INFINITY);
        let neg_inf = ValueView::Float(f64::NEG_INFINITY);

        let mut sink = String::new();
        nan.emit_expression(&mut sink, &NoopHost);
        inf.emit_expression(&mut sink, &NoopHost);
        neg_inf.emit_expression(&mut sink, &NoopHost);
        assert_eq!(
            sink,
            format!("{}{}{}", f64::NAN, f64::INFINITY, f64::NEG_INFINITY)
        );

        assert!(nan.matches_case(&f64::NAN.to_string()));
        assert!(inf.matches_case(&f64::INFINITY.to_string()));
        assert!(neg_inf.matches_case(&f64::NEG_INFINITY.to_string()));
    }

    #[test]
    fn percent_one_match_handles_wrapped_percent_output() {
        assert!(percent_one_match("1%", "one"));
        assert!(!percent_one_match("2%", "one"));
    }

    #[test]
    fn truncated_numeric_match_handles_integer_like_strings() {
        assert!(truncated_numeric_match("1.0", "1"));
        assert!(truncated_numeric_match(" +123.4 ", "123"));
        assert!(truncated_numeric_match("-0.5", "-0"));
        assert!(string_value_matches_case("\u{2068}+123.4\u{2069}", "123"));
        assert!(!truncated_numeric_match("001.4", "1"));
        assert!(!truncated_numeric_match("+-1.0", "-1"));
        assert!(!truncated_numeric_match("1.0e3", "1"));
        assert!(!truncated_numeric_match("not.a.number", "not"));
        assert!(truncated_numeric_match("-42.9", "-42"));
        assert!(!truncated_numeric_match("1.5", "1.5"));
    }

    #[test]
    #[should_panic = "valid catalog: AmbiguouslyTerminatedEntry { entry_pc: 0 }"]
    fn infinite_loop_fails_validator() {
        // Infinite loop: LOAD_ARG for missing arg pushes Null (falsey),
        // so JMP_IF_FALSE always jumps back.
        let code = TestOps::new()
            .label("top")
            .load_arg(1)
            .jmp_if_false("top")
            .halt()
            .build();
        catalog_for_test(&["main", "missing"], "", &code);
    }

    #[test]
    fn consecutive_cases_consume_fuel_only_through_the_first_match() {
        let code = TestOps::new()
            .select_arg(1)
            .case_str(2, "hit")
            .case_str(3, "hit")
            .case_default("end")
            .label("hit")
            .out_slice(0, 1)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "sel", "a", "b"], "H", &code);
        let mut formatter = formatter_noop(&catalog);
        for (key, fuel, expected) in [("a", 5, "H"), ("b", 6, "H"), ("c", 6, "")] {
            let args = [(arg_id(&catalog, "sel"), Value::from(key))];
            formatter.set_fuel(Some(fuel - 1));
            assert_eq!(
                formatter.format_by_id_for_test("main", &args).unwrap_err(),
                FormatError::Trap(Trap::FuelExhausted)
            );
            formatter.set_fuel(Some(fuel));
            assert_eq!(
                formatter.format_by_id_for_test("main", &args).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn table_fuel_counts_only_the_keys_examined() {
        let mut code = TestOps::new()
            .load_arg(2)
            .store_local(0)
            .select_arg(1)
            .build();
        code.extend_from_slice(&[
            Opcode::CaseTable as u8,
            1,
            2,
            0,
            0,
            0, // secondary selector in local zero
            3,
            0,
            4,
            0, // primary keys
            4,
            0,
            3,
            0, // secondary keys
            0,
            0,
            0,
            1,
            1,
            0,
            0,
            1,
            2,
            0,
            0,
            1,
            Opcode::SelectEnd as u8,
            Opcode::Halt as u8,
        ]);
        let catalog = catalog_for_test(&["main", "x", "y", "a", "b"], "AB?", &code);
        let mut formatter = formatter_noop(&catalog);
        for (x, y, comparisons, expected) in [
            ("a", "b", 2, "A"),
            ("b", "a", 3, "B"),
            ("c", "a", 2, "?"),
            ("b", "b", 3, "?"),
        ] {
            let args = [(1, Value::from(x)), (2, Value::from(y))];
            let fuel = 6 + comparisons;
            formatter.set_fuel(Some(fuel - 1));
            assert_eq!(
                formatter.format_by_id_for_test("main", &args).unwrap_err(),
                FormatError::Trap(Trap::FuelExhausted)
            );
            formatter.set_fuel(Some(fuel));
            assert_eq!(
                formatter.format_by_id_for_test("main", &args).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn fuel_exhaustion_traps() {
        let code = TestOps::new()
            .load_arg(1)
            .load_arg(1)
            .load_arg(1)
            .load_arg(1)
            .load_arg(1)
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        formatter.set_fuel(Some(5));
        let err = formatter
            .format_by_id_for_test("main", &[])
            .expect_err("must trap");
        assert_eq!(err, FormatError::Trap(Trap::FuelExhausted));
    }

    #[test]
    fn fuel_sufficient_succeeds() {
        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        formatter.set_fuel(Some(10));
        let args = vec![(arg_id(&catalog, "name"), Value::from("Ada"))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "Ada");
    }

    #[test]
    fn fuel_none_is_unlimited() {
        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        formatter.set_fuel(None);
        let args = vec![(arg_id(&catalog, "name"), Value::from("Ada"))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "Ada");
    }

    #[test]
    fn legacy_load_arg_out_val_sequence_still_formats() {
        let code = TestOps::new().load_arg(1).out_val().halt().build();
        let catalog = catalog_for_test(&["main", "name"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let args = vec![(arg_id(&catalog, "name"), Value::from("Ada"))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "Ada");
    }

    #[test]
    fn call_select_dispatches_to_call_select_method() {
        /// Host where `call` panics but `call_select` returns a `StrRef`.
        #[derive(Default)]
        struct SelectOnlyHost;

        impl Host for SelectOnlyHost {
            type CatalogIndex = ();
            fn index(&mut self, _catalog: &Catalog) -> Result<(), FormatError> {
                Ok(())
            }
            fn call(
                &mut self,
                _catalog: &Catalog,
                _index: &(),
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                panic!("call_select opcode must not dispatch to call()")
            }

            fn call_select(
                &mut self,
                _catalog: &Catalog,
                _index: &(),
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                // Return StrRef pointing to "yes" (str_id=2)
                Ok(Value::StrRef(2))
            }
        }

        let code = TestOps::new()
            .load_arg(1)
            .call_select(0, 1, 0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "x", "yes"], "", &code);
        let mut formatter = Formatter::new(&catalog, SelectOnlyHost).expect("host");
        let args = vec![(arg_id(&catalog, "x"), Value::Int(1))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "yes");
    }

    #[test]
    fn call_select_defaults_to_call_when_host_does_not_override() {
        let code = TestOps::new()
            .load_arg(1)
            .call_select(0, 1, 0)
            .out_val()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "x"], "", &code);
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_fn_id, _args, _opts| Ok(Value::from("delegated"))),
        )
        .expect("host");
        let args = vec![(arg_id(&catalog, "x"), Value::Int(1))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "delegated");
    }

    #[test]
    fn format_default_overrides_plain_interpolation_output() {
        #[derive(Default)]
        struct DefaultFormatHost;

        impl Host for DefaultFormatHost {
            type CatalogIndex = ();
            fn index(&mut self, _catalog: &Catalog) -> Result<(), FormatError> {
                Ok(())
            }
            fn call(
                &mut self,
                _catalog: &Catalog,
                _index: &(),
                _fn_id: u16,
                _args: &[Value<'_>],
                _opts: FunctionOptions<'_>,
                _on_error: &mut dyn FnMut(MessageFunctionError),
            ) -> Result<OwnedValue, HostCallError> {
                unreachable!("plain interpolation should only use format_default")
            }

            fn format_default(
                &mut self,
                _catalog: &Catalog,
                _index: &(),
                value: &Value<'_>,
            ) -> Option<String> {
                match value {
                    Value::Int(v) => Some(format!("int:{v}")),
                    _ => None,
                }
            }
        }

        let code = TestOps::new().out_arg(1).halt().build();
        let catalog = catalog_for_test(&["main", "n"], "", &code);
        let mut formatter = Formatter::new(&catalog, DefaultFormatHost).expect("host");
        let args = vec![(arg_id(&catalog, "n"), Value::Int(7))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "int:7");
    }

    #[test]
    fn host_function_error_is_returned_without_expr_fallback() {
        let code = TestOps::new().call_func(0, 0, 0).out_val().halt().build();
        let catalog = catalog_for_test(&["main"], "", &code);
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_fn_id, _args, _opts| {
                Err(HostCallError::Function(
                    MessageFunctionError::Implementation(ImplementationFailure::Host),
                ))
            }),
        )
        .expect("host");
        let err = formatter
            .format_by_id_for_test("main", &[])
            .expect_err("must fail");
        assert_eq!(
            err,
            FormatError::Function(MessageFunctionError::Implementation(
                ImplementationFailure::Host,
            ))
        );
    }

    #[test]
    fn case_str_fast_path_matches_strref_by_id() {
        let code = TestOps::new()
            .load_arg(1)
            .call_func(0, 1, 0)
            .select_begin()
            .case_str(2, "hit")
            .case_default("miss")
            .label("hit")
            .out_slice(0, 3)
            .jmp("end")
            .label("miss")
            .out_slice(3, 4)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "x", "alpha", "beta"], "HITMISS", &code);
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_fn_id, _args, _opts| Ok(Value::StrRef(2))),
        )
        .expect("host");
        let args = vec![(arg_id(&catalog, "x"), Value::Int(1))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "HIT");
    }

    #[test]
    fn case_str_strref_mismatch_falls_through_to_string_compare() {
        // Same layout as above but host returns StrRef(3)="beta",
        // CASE_STR checks for "alpha"(2) — ID mismatch, falls to default.
        let code = TestOps::new()
            .load_arg(1)
            .call_func(0, 1, 0)
            .select_begin()
            .case_str(2, "hit")
            .case_default("miss")
            .label("hit")
            .out_slice(0, 3)
            .jmp("end")
            .label("miss")
            .out_slice(3, 4)
            .label("end")
            .select_end()
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "x", "alpha", "beta"], "HITMISS", &code);
        let mut formatter = Formatter::new(
            &catalog,
            HostFn(|_fn_id, _args, _opts| Ok(Value::StrRef(3))),
        )
        .expect("host");
        let args = vec![(arg_id(&catalog, "x"), Value::Int(1))];
        let out = formatter
            .format_by_id_for_test("main", &args)
            .expect("formatted");
        assert_eq!(out, "MISS");
    }

    /// Collecting sink for testing `FormatSink`.
    #[derive(Debug, Default)]
    struct CollectingSink {
        events: Vec<SinkEvent>,
    }

    #[derive(Debug, Clone, PartialEq)]
    enum SinkEvent {
        Literal(String),
        Expression(String),
        MarkupOpen(String, Vec<(String, String)>),
        MarkupClose(String, Vec<(String, String)>),
    }

    impl FormatSink for CollectingSink {
        fn literal(&mut self, s: &str) {
            self.events.push(SinkEvent::Literal(s.to_string()));
        }
        fn expression(&mut self, s: &str) {
            self.events.push(SinkEvent::Expression(s.to_string()));
        }
        fn markup_open(&mut self, name: &str, options: &[FormatOption<'_>]) {
            self.events.push(SinkEvent::MarkupOpen(
                name.to_string(),
                options
                    .iter()
                    .map(|option| (option.key.to_string(), option.value.to_string()))
                    .collect(),
            ));
        }
        fn markup_close(&mut self, name: &str, options: &[FormatOption<'_>]) {
            self.events.push(SinkEvent::MarkupClose(
                name.to_string(),
                options
                    .iter()
                    .map(|option| (option.key.to_string(), option.value.to_string()))
                    .collect(),
            ));
        }
    }

    #[test]
    fn expression_writer_preserves_chunked_and_empty_expression_boundaries() {
        struct Chunks<'a> {
            chunks: &'a [&'a str],
            calls: &'a core::cell::Cell<usize>,
        }

        impl ExpressionWriter for Chunks<'_> {
            fn write_to(&self, output: &mut dyn fmt::Write) -> fmt::Result {
                self.calls.set(self.calls.get() + 1);
                for chunk in self.chunks {
                    output.write_str(chunk)?;
                }
                Ok(())
            }
        }

        let mut sink = CollectingSink::default();
        let calls = core::cell::Cell::new(0);
        sink.expression_write(&Chunks {
            chunks: &["USD ", "1.00"],
            calls: &calls,
        });
        sink.expression_write(&Chunks {
            chunks: &[],
            calls: &calls,
        });
        assert_eq!(calls.get(), 2, "each writer must run exactly once");
        assert_eq!(
            sink.events,
            vec![
                SinkEvent::Expression("USD 1.00".into()),
                SinkEvent::Expression(String::new()),
            ],
        );
    }

    #[test]
    fn expression_writer_forwards_the_direct_sink_override() {
        #[derive(Default)]
        struct DirectSink {
            text: String,
            calls: usize,
        }

        impl FormatSink for DirectSink {
            fn literal(&mut self, _: &str) {
                panic!("an expression must not become a literal");
            }
            fn expression(&mut self, _: &str) {
                panic!("the direct writer override must be forwarded");
            }
            fn expression_fmt(&mut self, _: fmt::Arguments<'_>) {
                panic!("the writer must bypass fmt::Arguments");
            }
            fn expression_write(&mut self, value: &dyn ExpressionWriter) {
                self.calls += 1;
                value
                    .write_to_string(&mut self.text)
                    .expect("string writer");
            }
            fn markup_open(&mut self, _: &str, _: &[FormatOption<'_>]) {}
            fn markup_close(&mut self, _: &str, _: &[FormatOption<'_>]) {}
        }

        struct StringExpression;

        impl ExpressionWriter for StringExpression {
            fn write_to(&self, _: &mut dyn fmt::Write) -> fmt::Result {
                panic!("string destinations must use the concrete string method");
            }
            fn write_to_string(&self, output: &mut String) -> fmt::Result {
                output.push_str("1\u{a0}234,56");
                output.push_str("\u{a0}SEK");
                Ok(())
            }
        }

        let mut sink = DirectSink::default();
        let mut forward = SinkForward::new(&mut sink);
        let erased: &mut dyn FormatSink = &mut forward;
        erased.expression_write(&StringExpression);
        assert_eq!(sink.calls, 1);
        let mut text = String::new();
        text.expression_write(&StringExpression);
        assert_eq!(text, "1\u{a0}234,56\u{a0}SEK");
        assert_eq!(sink.text, text);
    }

    #[test]
    fn markup_open_close_produce_no_string_output() {
        let code = TestOps::new()
            .markup_open(1, 0)
            .out_slice(0, 2)
            .markup_close(1, 0)
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "b"], "hi", &code);
        let mut formatter = formatter_noop(&catalog);
        let out = formatter
            .format_by_id_for_test("main", &[])
            .expect("formatted");
        assert_eq!(out, "hi");
    }

    #[test]
    fn out_expr_produces_same_string_as_out_slice() {
        // OutExpr uses same encoding as OutSlice
        let code_expr = TestOps::new().out_expr(0, 5).halt().build();
        let code_slice = TestOps::new().out_slice(0, 5).halt().build();
        let catalog_expr = catalog_for_test(&["main"], "Hello", &code_expr);
        let catalog_slice = catalog_for_test(&["main"], "Hello", &code_slice);
        let mut fmt_expr = formatter_noop(&catalog_expr);
        let mut fmt_slice = formatter_noop(&catalog_slice);
        let args = [];
        assert_eq!(
            fmt_expr.format_by_id_for_test("main", &args).unwrap(),
            fmt_slice.format_by_id_for_test("main", &args).unwrap()
        );
    }

    #[test]
    fn format_to_sink_receives_correct_events() {
        let code = TestOps::new()
            .markup_open(1, 0)
            .out_slice(0, 6)
            .load_arg(2)
            .out_val()
            .markup_close(1, 0)
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "b", "name"], "Hello ", &code);
        let mut formatter = formatter_noop(&catalog);
        let args = vec![(arg_id(&catalog, "name"), Value::from("World"))];
        let mut sink = CollectingSink::default();
        let errors = formatter
            .format_to_for_test_by_id("main", &args, &mut sink)
            .unwrap();
        assert!(errors.is_empty());
        assert_eq!(
            sink.events,
            vec![
                SinkEvent::MarkupOpen("b".to_string(), vec![]),
                SinkEvent::Literal("Hello ".to_string()),
                SinkEvent::Expression("World".to_string()),
                SinkEvent::MarkupClose("b".to_string(), vec![]),
            ]
        );
    }

    #[test]
    fn markup_options_with_literal_values_resolve_in_sink() {
        let code = TestOps::new()
            .push_const(2)
            .push_const(3)
            .markup_open(1, 1)
            .out_slice(0, 4)
            .markup_close(1, 0)
            .halt()
            .build();
        let catalog =
            catalog_for_test(&["main", "a", "href", "https://example.com"], "link", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = CollectingSink::default();
        formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .unwrap();
        assert_eq!(
            sink.events,
            vec![
                SinkEvent::MarkupOpen(
                    "a".to_string(),
                    vec![("href".to_string(), "https://example.com".to_string()),]
                ),
                SinkEvent::Literal("link".to_string()),
                SinkEvent::MarkupClose("a".to_string(), vec![]),
            ]
        );
    }

    #[test]
    fn markup_borrows_input_and_preserves_option_order_around_invalid_direction() {
        struct Link<'a> {
            url: &'a str,
            seen: bool,
        }

        impl FormatSink for Link<'_> {
            fn literal(&mut self, _: &str) {}
            fn expression(&mut self, _: &str) {}
            fn markup_open(&mut self, _: &str, _: &[FormatOption<'_>]) {}
            fn markup_close(&mut self, _: &str, _: &[FormatOption<'_>]) {}

            fn markup(
                &mut self,
                _: MarkupKind,
                _: &str,
                id: Option<&str>,
                options: &[FormatOption<'_>],
            ) {
                let [href, identifier] = options else {
                    panic!("{options:?}")
                };
                assert_eq!(href.key, "href");
                assert!(core::ptr::eq(href.value.as_ref(), self.url));
                assert_eq!(identifier.key, "u:id");
                assert_eq!(id, Some("42"));
                self.seen = true;
            }
        }
        let code = TestOps::new()
            .push_const(2)
            .load_arg(3)
            .push_const(4)
            .push_const(5)
            .push_const(6)
            .load_arg(7)
            .markup_open(1, 3)
            .halt()
            .build();
        let catalog = catalog_for_test(
            &["main", "a", "href", "url", "u:dir", "rtl", "u:id", "id"],
            "",
            &code,
        );
        let url = String::from("https://example.com/");
        let args = [(3, Value::from(url.as_str())), (7, Value::Int(42))];
        let mut sink = Link {
            url: &url,
            seen: false,
        };
        let errors = formatter_noop(&catalog)
            .format_to_for_test_by_id("main", &args, &mut sink)
            .unwrap();
        assert!(sink.seen);
        assert_eq!(
            errors,
            [FormatError::Function(MessageFunctionError::BadOption)]
        );
    }

    #[test]
    fn self_closing_markup_produces_open_close_events() {
        let code = TestOps::new()
            .markup_open(1, 0)
            .markup_close(1, 0)
            .halt()
            .build();
        let catalog = catalog_for_test(&["main", "br"], "", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = CollectingSink::default();
        formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .unwrap();
        assert_eq!(
            sink.events,
            vec![
                SinkEvent::MarkupOpen("br".to_string(), vec![]),
                SinkEvent::MarkupClose("br".to_string(), vec![]),
            ]
        );
    }

    #[test]
    fn out_expr_dispatches_as_expression_event() {
        let code = TestOps::new().out_expr(0, 5).halt().build();
        let catalog = catalog_for_test(&["main"], "hello", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = CollectingSink::default();
        formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .unwrap();
        assert_eq!(
            sink.events,
            vec![SinkEvent::Expression("hello".to_string())]
        );
    }

    #[test]
    fn out_slice_dispatches_as_literal_event() {
        let code = TestOps::new().out_slice(0, 5).halt().build();
        let catalog = catalog_for_test(&["main"], "hello", &code);
        let mut formatter = formatter_noop(&catalog);
        let mut sink = CollectingSink::default();
        formatter
            .format_to_for_test_by_id("main", &[], &mut sink)
            .unwrap();
        assert_eq!(sink.events, vec![SinkEvent::Literal("hello".to_string())]);
    }
}
