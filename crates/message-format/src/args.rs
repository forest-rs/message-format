// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{borrow::Cow, string::String, vec::Vec};
use icu_normalizer::ComposingNormalizer;

use crate::common::text::normalized_name;
use crate::{Value, runtime};

/// Pass to [`Formatter::format`](crate::Formatter::format) or
/// [`Formatter::format_best_effort`](crate::Formatter::format_best_effort)
/// when a message needs no arguments.
///
/// ```
/// # #[cfg(feature = "compile")]
/// # {
/// use message_format::{Catalog, NO_ARGS};
///
/// let catalog = Catalog::compile_str(message_format::locale!("en"), "Help")?;
/// let mut formatter = catalog.formatter(&"en".parse()?)?;
/// assert_eq!(formatter.format("main", NO_ARGS)?, "Help");
/// # }
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub const NO_ARGS: [(&str, Value<'static>); 0] = [];

/// Reusable named arguments for application messages.
///
/// Populate with [`Self::insert`] and pass by reference to
/// [`Formatter::format`](crate::Formatter::format) or
/// [`Formatter::stream_to`](crate::Formatter::stream_to).
/// Pass a `&str` to borrow its text or move a `String` into the buffer.
/// Names are owned. The formatter borrows values for each call, so the
/// same buffer works with multiple messages.
///
/// ```
/// use message_format::MessageArgs;
///
/// let customer = String::from("Ada");
/// let mut args = MessageArgs::new();
/// args.push("customer", customer.as_str());
/// args.push("order", String::from("A7"));
/// ```
///
/// Unlike [`host::MessageArgs`](crate::host::MessageArgs), this type is not bound to one concrete
/// runtime catalog. Names are resolved against the active catalog of the
/// formatter, including when a translation comes from a fallback locale.
///
/// Names are stored in Unicode Normalization Form C (NFC). For example,
/// `"café"` and `"cafe\u{301}"` set the same argument. Names are case-sensitive.
/// String values retain their original spelling.
///
/// Extra names are ignored. Missing inputs produce a diagnostic when the
/// message uses them.
///
/// [`Decimal`](crate::Decimal) arguments may be inserted by value or by
/// reference. Their scale and sign are preserved, including trailing zeros,
/// for formatting, [`host::ResolvedNumber::text`](crate::host::ResolvedNumber::text), and
/// plural operands.
/// Numeric exact selection instead compares against the value's canonical
/// plain-decimal serialization, so `1.00` selects the key `1`, not `1.00`:
///
/// ```rust
/// use core::str::FromStr;
/// use message_format::{Decimal, MessageArgs};
///
/// let decimal = Decimal::from_str("1.00").unwrap();
/// let mut args = MessageArgs::new();
/// args.insert("amount", &decimal);
/// args.insert("amount", decimal);
/// ```
///
/// Call [`Decimal::trim_end`](fixed_decimal::UnsignedDecimal::trim_end) before
/// insertion when visible formatting and plural scale should also be
/// normalized:
///
/// ```rust
/// use core::str::FromStr;
/// use message_format::{Decimal, MessageArgs};
///
/// let mut decimal = Decimal::from_str("1.00").unwrap();
/// decimal.trim_end();
/// let mut args = MessageArgs::new();
/// args.insert("amount", decimal);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageArgs<'v> {
    values: Vec<(String, Value<'v>)>,
}

impl<'v> MessageArgs<'v> {
    /// Creates an empty named argument buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty named argument buffer with reserved capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            values: Vec::with_capacity(capacity),
        }
    }

    /// Inserts or replaces one named argument.
    ///
    /// Returns the previous value when the same name was already present.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        value: impl Into<Value<'v>>,
    ) -> Option<Value<'v>> {
        let mut name = name.into();
        if let Cow::Owned(nfc) = normalized_name(&name) {
            name = nfc;
        }
        let value = value.into();
        if let Some((_, existing)) = self.values.iter_mut().find(|(key, _)| *key == name) {
            return Some(core::mem::replace(existing, value));
        }
        self.values.push((name, value));
        None
    }

    /// Appends one named argument and ignores any replaced value.
    pub fn push(&mut self, name: impl Into<String>, value: impl Into<Value<'v>>) {
        let _ = self.insert(name, value);
    }

    /// Removes all buffered arguments without releasing backing allocation.
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// Returns the buffered values with their NFC argument names.
    #[must_use]
    pub fn as_slice(&self) -> &[(String, Value<'v>)] {
        self.values.as_slice()
    }

    pub(crate) fn resolve<'a>(&'a self, catalog: &'a runtime::Program) -> impl runtime::Args + 'a {
        BoundArgs::new(catalog, &self.values)
    }
}

const INLINE_ARGS: usize = 4;

// A few names are faster to compare directly than to search for in the
// pool. For larger lists, cache IDs to keep repeated reads cheap.
struct BoundArgs<'a, K> {
    catalog: &'a runtime::Program,
    values: &'a [(K, Value<'a>)],
    ids: Vec<Option<runtime::StrId>>,
}

impl<'a, K: AsRef<str>> BoundArgs<'a, K> {
    fn new(catalog: &'a runtime::Program, values: &'a [(K, Value<'a>)]) -> Self {
        let ids = if values.len() <= INLINE_ARGS {
            Vec::new()
        } else {
            values
                .iter()
                .map(|(name, _)| catalog.string_id(name.as_ref()))
                .collect()
        };
        Self {
            catalog,
            values,
            ids,
        }
    }
}

impl<K: AsRef<str>> runtime::Args for BoundArgs<'_, K> {
    fn get_ref(&self, key: runtime::StrId) -> Option<&runtime::Value<'_>> {
        if let Some(index) = self.ids.iter().rposition(|id| *id == Some(key)) {
            return Some(self.values[index].1.as_runtime());
        }
        let name = self.catalog.pool_string_opt(key)?;
        if self.ids.is_empty()
            && let Some((_, value)) = self
                .values
                .iter()
                .rev()
                .find(|(candidate, _)| candidate.as_ref() == name)
        {
            return Some(value.as_runtime());
        }
        if name.is_ascii() {
            return None;
        }
        let nfc = ComposingNormalizer::new_nfc();
        self.values.iter().rev().find_map(|(candidate, value)| {
            nfc.normalize_iter(name.chars())
                .eq(candidate.as_ref().chars())
                .then_some(value.as_runtime())
        })
    }
}

/// Named inputs to [`Formatter::format`](crate::Formatter::format) and
/// [`ResolvedMessage::format`](crate::ResolvedMessage::format).
///
/// Pass an array or iterator of `(&str, value)` pairs, a borrowed [`MessageArgs`]
/// buffer, or [`NO_ARGS`]. For mixed types convert each value to [`Value`].
/// This trait is sealed. Custom collections can provide an iterator of pairs.
pub trait Arguments: sealed::Bind {}

impl<A: sealed::Bind> Arguments for A {}

mod sealed {
    use super::runtime;

    #[allow(unnameable_types, reason = "seal Arguments so binding stays internal")]
    pub trait Bind {
        fn with_bound<R>(
            self,
            catalog: &runtime::Program,
            render: impl FnOnce(&dyn runtime::Args) -> R,
        ) -> R;
    }
}

impl sealed::Bind for &MessageArgs<'_> {
    fn with_bound<R>(
        self,
        catalog: &runtime::Program,
        render: impl FnOnce(&dyn runtime::Args) -> R,
    ) -> R {
        render(&self.resolve(catalog))
    }
}

impl<'v, V, I> sealed::Bind for I
where
    I: IntoIterator<Item = (&'v str, V)>,
    V: Into<Value<'v>>,
{
    fn with_bound<R>(
        self,
        catalog: &runtime::Program,
        render: impl FnOnce(&dyn runtime::Args) -> R,
    ) -> R {
        // The final occurrence of a name wins. Normalize once at the boundary
        // and keep the common short argument lists on the stack.
        let mut pairs = self
            .into_iter()
            .map(|(name, value)| (normalized_name(name), value.into()));
        let mut inline = [const { (Cow::Borrowed(""), Value::ZERO) }; INLINE_ARGS];
        let mut count = 0;
        for pair in pairs.by_ref().take(inline.len()) {
            inline[count] = pair;
            count += 1;
        }
        let overflow;
        let values = if count == inline.len()
            && let Some(next) = pairs.next()
        {
            overflow = inline
                .into_iter()
                .chain([next])
                .chain(pairs)
                .collect::<Vec<_>>();
            &overflow[..]
        } else {
            &inline[..count]
        };
        render(&BoundArgs::new(catalog, values))
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use super::MessageArgs;
    use crate::Value;
    #[cfg(feature = "compile")]
    use crate::runtime;

    #[cfg(feature = "compile")]
    #[test]
    fn named_arguments_match_equivalent_spellings_in_both_apis() {
        let locale = crate::locale!("en");
        for (source, expected) in [
            ("{$café}", "2"),
            ("{$cafe\u{301}}", "2"),
            (".input {$cafe\u{301}} {{{$café}}}", "2"),
            ("{$café} {$cafe\u{301}}", "2 2"),
            ("{|café|} {$cafe\u{301}}", "café 2"),
            ("{|cafe\u{301}|} {$café}", "cafe\u{301} 2"),
            (
                "{$cafe\u{301}} {1 :number minimumFractionDigits=$café}",
                "2 1.00",
            ),
        ] {
            let catalog = runtime::Program::compile(
                source,
                crate::compiler::CompileOptions {
                    default_bidi_isolation: false,
                    ..Default::default()
                },
            )
            .unwrap();
            let app = crate::Catalog::new(locale.clone(), catalog.clone());
            let mut facade = app.formatter(&locale).unwrap();
            let host = runtime::BuiltinHost::new(&locale).unwrap();
            let mut formatter = runtime::Executor::new(&catalog, host).unwrap();
            let message = formatter.resolve("main").unwrap();
            for name in ["café", "cafe\u{301}"] {
                let mut args = MessageArgs::new();
                args.insert(name, 2_i64);
                assert_eq!(
                    facade.format("main", &args).unwrap(),
                    expected,
                    "{source}: {name:?}"
                );
                let mut bound = runtime::MessageArgs::new(&catalog);
                bound.insert(name, 2_i64).unwrap();
                let mut out = String::new();
                let mut diagnostics = alloc::vec::Vec::new();
                formatter
                    .stream_to(message, &bound, &mut out, Some(&mut diagnostics))
                    .unwrap();
                assert_eq!(out, expected, "{source}: {name:?}");
                assert!(diagnostics.is_empty(), "{diagnostics:?}");
            }
        }
    }

    #[cfg(feature = "compile")]
    #[test]
    fn equivalent_names_replace_without_merging_catalog_strings() {
        use crate::runtime::Args;
        let catalog = runtime::Program::compile_str("{$K} {$K}").unwrap();
        let first = catalog.string_id("K").unwrap();
        let second = catalog.string_id("K").unwrap();
        assert_ne!(first, second);

        let mut args = MessageArgs::new();
        args.insert("K", 1_i64);
        assert_eq!(args.insert("K", 2_i64), Some(Value::from(1)));
        assert_eq!(args.as_slice(), &[("K".into(), Value::from(2))]);
        let resolved = args.resolve(&catalog);
        let mut bound = runtime::MessageArgs::new(&catalog);
        bound.insert("K", 1_i64).unwrap();
        assert_eq!(
            bound.insert("K", 2_i64).unwrap(),
            Some(runtime::Value::Int(1))
        );
        assert_eq!(bound.as_slice().len(), 1);
        for id in [first, second] {
            assert_eq!(resolved.get_ref(id), Some(&runtime::Value::Int(2)));
            assert_eq!(bound.get_ref(id), Some(&runtime::Value::Int(2)));
        }

        assert_eq!(bound.as_slice().get_ref(second), None);
        bound.insert_id(second, runtime::Value::Int(3));
        assert_eq!(bound.get_ref(second), Some(&runtime::Value::Int(3)));
        assert_eq!(bound.get_ref(first), Some(&runtime::Value::Int(2)));

        assert_eq!(bound.insert("k", 3_i64).unwrap_err().name(), "k");
        let unknown = "cafe\u{301}";
        assert_eq!(bound.insert(unknown, 3_i64).unwrap_err().name(), unknown);
    }

    #[cfg(feature = "compile")]
    #[test]
    fn binding_borrows_the_current_value() {
        use crate::runtime::Args;

        let catalog = runtime::Program::compile_str("{$name} {$name}").unwrap();
        let mut args = MessageArgs::new();
        args.insert("name", "Ada");
        args.insert("name", "Grace");
        let bound = args.resolve(&catalog);
        let name = catalog.string_id("name").unwrap();
        assert!(core::ptr::eq(
            bound.get_ref(name).unwrap(),
            args.as_slice()[0].1.as_runtime()
        ));
    }

    #[test]
    fn insert_replaces_existing_named_value() {
        let mut args = MessageArgs::new();
        assert!(args.insert("name", "Ada").is_none());
        let replaced = args.insert("name", "Grace").expect("old value");
        assert_eq!(replaced, Value::from(String::from("Ada")));
        assert_eq!(args.as_slice().len(), 1);
    }
}
