// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::Locale;
use alloc::borrow::Cow;
use core::fmt;
use writeable::Writeable;

// Scratch text borrowed only for the duration of a structured sink callback.
// Callers can retry with owned storage before emitting any part.
pub(super) struct InlineText {
    bytes: [u8; 128],
    pub(super) len: usize,
}

impl InlineText {
    pub(super) fn new() -> Self {
        Self {
            bytes: [0; 128],
            len: 0,
        }
    }

    pub(super) fn locale<'a>(&'a mut self, locale: &'a Locale) -> Cow<'a, str> {
        if let Some(tag) = locale.writeable_borrow() {
            return Cow::Borrowed(tag);
        }
        self.len = 0;
        if locale.write_to(self).is_ok() {
            return Cow::Borrowed(self.as_str());
        }
        locale.write_to_string()
    }

    pub(super) fn as_str(&self) -> &str {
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
