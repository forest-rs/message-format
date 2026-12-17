// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod set;

pub use set::{CatalogSet, CatalogSetError};

use alloc::vec::Vec;

#[cfg(feature = "icu")]
use crate::Formatter;
use crate::{CatalogError, Locale, runtime};

/// Verified messages in one translation language.
///
/// Supply the language of the text when loading the bytes. Use
/// [`Self::from_static`] for embedded data, [`Self::from_vec`] for an owned
/// buffer or [`Self::from_bytes`] to copy a temporary slice. The language is
/// kept alongside the verified bytes and determines plural selection.
#[cfg_attr(
    feature = "compile",
    doc = "To start from MF2 text, use [`Self::compile_str`]."
)]
///
/// Reuse a catalog across requests or combine translations in a [`CatalogSet`].
#[cfg_attr(
    feature = "icu",
    doc = "Call [`Self::formatter`] with the reader's preferred locale."
)]
#[derive(Debug, Clone)]
pub struct Catalog {
    locale: Locale,
    program: runtime::Program,
}

impl Catalog {
    pub(crate) fn new(locale: Locale, program: runtime::Program) -> Self {
        Self { locale, program }
    }

    /// Verify embedded translations without copying their bytes.
    pub fn from_static(locale: Locale, bytes: &'static [u8]) -> Result<Self, CatalogError> {
        Ok(Self::new(locale, runtime::Program::from_static(bytes)?))
    }

    /// Verify translations and take ownership of the buffer.
    pub fn from_vec(locale: Locale, bytes: Vec<u8>) -> Result<Self, CatalogError> {
        Ok(Self::new(locale, runtime::Program::from_vec(bytes)?))
    }

    /// Verify translations and copy the bytes into the catalog.
    pub fn from_bytes(locale: Locale, bytes: &[u8]) -> Result<Self, CatalogError> {
        Ok(Self::new(locale, runtime::Program::from_bytes(bytes)?))
    }

    /// The language of the messages, independent of the reader's preferences.
    #[must_use]
    pub fn locale(&self) -> &Locale {
        &self.locale
    }

    /// Borrow the verified [`host::Program`](crate::host::Program)
    /// for custom execution or inspection.
    ///
    /// Pass it to [`host::Executor::new`](crate::host::Executor::new) without copying
    /// or decoding the bytes again. A program has no language tag. The host controls plural
    /// selection and number formatting, so supply [`Self::locale`] to the host
    /// when it should follow this translation.
    ///
    /// ```
    /// use message_format::{CatalogSet, FormatError, host::{Executor, NoopHost}};
    ///
    /// # fn render(set: &CatalogSet) -> Result<(), FormatError> {
    /// let mut executor = Executor::new(set.source().program(), NoopHost)?;
    /// let message = executor.resolve("help")?;
    /// let mut text = String::new();
    /// executor.stream_to(message, &[], &mut text, None)?;
    /// # Ok(())
    /// # }
    /// ```
    #[must_use]
    pub fn program(&self) -> &crate::host::Program {
        &self.program
    }

    /// Whether this catalog defines the given message ID.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.program.message_pc(id).is_some()
    }

    /// Iterate over the authored IDs in catalog order.
    pub fn message_ids(&self) -> impl ExactSizeIterator<Item = &str> {
        self.program.messages().iter().map(|entry| {
            self.program
                .string(entry.name_str_id)
                .expect("verified message ID")
        })
    }

    /// Use this translation's plural rules and the requested presentation
    /// locale for numbers, dates and times. Pass [`Self::locale`] to use the
    /// translation locale for both.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, locale};
    ///
    /// let english = Catalog::compile_str(
    ///     locale!("en"),
    ///     ".input {$n :number} .match $n one {{{$n} item}} * {{{$n} items}}",
    /// )?;
    /// let mut formatter = english.formatter(&locale!("ja"))?;
    /// assert_eq!(formatter.format("main", [("n", 1)])?, "1 item");
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[cfg(feature = "icu")]
    pub fn formatter(&self, presentation: &Locale) -> Result<Formatter<'_>, runtime::FormatError> {
        Formatter::new([self], presentation)
    }
}
