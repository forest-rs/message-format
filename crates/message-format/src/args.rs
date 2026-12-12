// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{string::String, vec::Vec};

use crate::runtime;

/// Named argument buffer for facade formatting APIs.
///
/// Unlike [`runtime::MessageArgs`], this type is not bound to one concrete
/// runtime catalog. Names are resolved against the active catalog of the
/// formatter at format time, which keeps bundle-based locale lookup coherent.
///
/// Unknown names are ignored when resolved against a catalog. That matches the
/// facade's plain-string focus: extra arguments do not fail formatting, while
/// missing referenced arguments still surface through normal message fallback.
///
/// [`fixed_decimal::Decimal`] arguments may be inserted by value or by
/// reference. Their scale and sign are preserved, including trailing zeros,
/// for formatting, [`runtime::ResolvedNumber::text`], and plural operands.
/// Numeric exact selection instead compares against the value's canonical
/// plain-decimal serialization, so `1.00` selects the key `1`, not `1.00`:
///
/// ```rust
/// use core::str::FromStr;
/// use fixed_decimal::Decimal;
/// use message_format::MessageArgs;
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
/// use fixed_decimal::Decimal;
/// use message_format::MessageArgs;
///
/// let mut decimal = Decimal::from_str("1.00").unwrap();
/// decimal.trim_end();
/// let mut args = MessageArgs::new();
/// args.insert("amount", decimal);
/// ```
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MessageArgs {
    values: Vec<(String, runtime::Value)>,
}

impl MessageArgs {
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
        value: impl Into<runtime::Value>,
    ) -> Option<runtime::Value> {
        let name = name.into();
        let value = value.into();
        if let Some((_, existing)) = self.values.iter_mut().find(|(key, _)| *key == name) {
            return Some(core::mem::replace(existing, value));
        }
        self.values.push((name, value));
        None
    }

    /// Appends one named argument and ignores any replaced value.
    pub fn push(&mut self, name: impl Into<String>, value: impl Into<runtime::Value>) {
        let _ = self.insert(name, value);
    }

    /// Removes all buffered arguments without releasing backing allocation.
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// Returns the buffered named values as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[(String, runtime::Value)] {
        self.values.as_slice()
    }

    pub(crate) fn resolve<'a>(&'a self, catalog: &runtime::Catalog) -> impl runtime::Args + 'a {
        let mut resolved = Vec::with_capacity(self.values.len());
        for (name, value) in &self.values {
            if let Some(id) = catalog.string_id(name) {
                resolved.push((id, value));
            }
        }
        BoundArgs(resolved)
    }
}

// Resolve names once per message. Repeated placeholders compare catalog IDs
// and borrow the original values, including owned strings and decimals.
struct BoundArgs<'a>(Vec<(runtime::StrId, &'a runtime::Value)>);

impl runtime::Args for BoundArgs<'_> {
    fn get_ref(&self, key: runtime::StrId) -> Option<&runtime::Value> {
        self.0
            .iter()
            .find_map(|(id, value)| (*id == key).then_some(*value))
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use super::MessageArgs;
    use crate::runtime;

    #[cfg(feature = "compile")]
    #[test]
    fn binding_borrows_the_current_value() {
        use crate::runtime::Args;

        let catalog = runtime::Catalog::compile_str("{$name} {$name}").unwrap();
        let mut args = MessageArgs::new();
        args.insert("name", "Ada");
        args.insert("name", "Grace");
        let bound = args.resolve(&catalog);
        let name = catalog.string_id("name").unwrap();
        assert!(core::ptr::eq(
            bound.get_ref(name).unwrap(),
            &args.as_slice()[0].1
        ));
    }

    #[test]
    fn insert_replaces_existing_named_value() {
        let mut args = MessageArgs::new();
        assert!(args.insert("name", "Ada").is_none());
        let replaced = args.insert("name", "Grace").expect("old value");
        assert_eq!(replaced, runtime::Value::Str(String::from("Ada")));
        assert_eq!(args.as_slice().len(), 1);
    }
}
