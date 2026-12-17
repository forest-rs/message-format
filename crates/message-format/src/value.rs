// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::string::String;

use crate::{Decimal, runtime};

/// A message argument independent of any catalog.
#[cfg_attr(
    feature = "icu",
    doc = "Use it with [`Formatter::format`](crate::Formatter::format), [`MessageArgs`](crate::MessageArgs) or [`PreparedMessage::format`](crate::PreparedMessage::format)."
)]
///
/// Pass individual strings, booleans, integers, floats or decimals directly
/// to a formatter. Use `Value::from` to mix types in one array.
///
/// ```
/// use message_format::Value;
///
/// let name = String::from("Ada");
/// let args = [("name", Value::from(name.as_str())), ("count", Value::from(3))];
/// assert_eq!(args[0].1.as_str(), Some("Ada"));
/// ```
///
/// A `&str` borrows the caller's text. A [`String`] transfers ownership.
/// [`Decimal`] and `&Decimal` preserve the sign, precision and trailing zeros.
/// Pass collection lengths such as `items.len()` directly. Both `usize` and
/// `u64` remain exact, including values above `i64::MAX`.
/// Locale grouping applies even to a bare variable. Pass identifiers as
/// strings when their digits must appear unchanged.
/// Use [`Self::into_owned`] to retain an argument after its input expires.
///
/// The low-level [`host::Value`](crate::host::Value) used by hosts can also contain
/// references into a specific catalog.
///
/// ```compile_fail
/// use message_format::{Value, host};
/// let argument = Value::from(host::Value::StrRef(0));
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct Value<'a>(runtime::Value<'a>);

/// An argument that can outlive the caller's input buffers.
///
/// Use [`Value::into_owned`] before storing a borrowed argument for later use.
pub type OwnedValue = Value<'static>;

impl Value<'_> {
    #[cfg(feature = "icu")]
    pub(crate) const ZERO: Self = Self(runtime::Value::Int(0));

    #[cfg(feature = "icu")]
    pub(crate) fn as_runtime(&self) -> &runtime::Value<'_> {
        &self.0
    }

    /// Borrow the original text of a string argument. Other types return `None`.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match &self.0 {
            runtime::Value::Str(text) => Some(text),
            _ => None,
        }
    }

    /// Keep this value, copying text only if it was borrowed.
    #[must_use]
    pub fn into_owned(self) -> OwnedValue {
        Value(self.0.into_owned())
    }
}

impl<'a, 's: 'a> From<&'s str> for Value<'a> {
    fn from(value: &'s str) -> Self {
        Self(value.into())
    }
}

macro_rules! argument_from {
    ($($ty:ty),*) => {$(
        impl From<$ty> for Value<'_> {
            fn from(value: $ty) -> Self {
                Self(value.into())
            }
        }
    )*};
}

argument_from!(String, bool, i64, f64, Decimal, &Decimal);

impl From<i32> for Value<'_> {
    fn from(value: i32) -> Self {
        Self::from(i64::from(value))
    }
}

impl From<u32> for Value<'_> {
    fn from(value: u32) -> Self {
        Self::from(i64::from(value))
    }
}

impl From<u64> for Value<'_> {
    fn from(value: u64) -> Self {
        Self(runtime::Value::unsigned(value))
    }
}

impl From<usize> for Value<'_> {
    fn from(value: usize) -> Self {
        Self::from(value as u64)
    }
}
