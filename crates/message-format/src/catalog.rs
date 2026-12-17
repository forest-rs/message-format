// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod set;

pub use set::{CatalogSet, CatalogSetError};

use icu_locale_core::Locale;

#[cfg(feature = "icu")]
use crate::Formatter;
use crate::runtime;

impl runtime::Catalog {
    /// Whether this catalog defines the given message ID.
    #[must_use]
    pub fn contains(&self, id: &str) -> bool {
        self.message_pc(id).is_some()
    }

    /// Iterate over the authored IDs in catalog order, borrowing the verified strings.
    pub fn message_ids(&self) -> impl ExactSizeIterator<Item = &str> {
        self.messages()
            .iter()
            .map(|entry| self.string(entry.name_str_id).expect("verified message ID"))
    }

    /// Resolve an ID for a single-catalog [`runtime::Formatter`] with a custom host.
    ///
    /// For application formatting use `formatter.resolve(id)` so the binding
    /// includes the selected translation.
    pub fn resolve(
        &self,
        message_id: &str,
    ) -> Result<runtime::MessageHandle, runtime::FormatError> {
        runtime::MessageHandle::from_catalog(self, message_id)
    }

    /// Format an untagged catalog using one locale for grammar, numbers and dates.
    ///
    /// Pass the language of the messages. For example, passing `ja` for English
    /// text applies Japanese plural rules, so a count of 1 can render as
    /// `1 items`. Use [`LocalizedCatalog::formatter`] to keep English plurals
    /// while formatting numbers and dates for a Japanese reader.
    ///
    /// ICU resolves data for each function using the full locale, including
    /// Unicode preferences such as `en-u-nu-arab` for Arabic-Indic digits.
    /// For message-level fallback across multiple catalogs,
    /// use [`Formatter::from_lookup`] or [`CatalogSet::formatter`].
    #[cfg(feature = "icu")]
    pub fn formatter(&self, locale: &Locale) -> Result<Formatter<'_>, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        Formatter::new([self], locale)
    }
}

/// A [`crate::Catalog`] paired with the locale of its translations.
///
/// Create entries with [`Self::new`] for [`CatalogSet::new`], or borrow one
/// from [`CatalogSet::get`] or [`CatalogSet::source`].
#[cfg_attr(
    feature = "icu",
    doc = "Use [`Self::formatter`] to keep this language's plural rules while displaying numbers and dates in another locale."
)]
#[derive(Debug, Clone)]
pub struct LocalizedCatalog {
    /// Locale for this catalog.
    pub locale: Locale,
    /// Message catalog payload.
    pub catalog: runtime::Catalog,
}

impl LocalizedCatalog {
    /// Construct a localized catalog pair.
    #[must_use]
    pub fn new(locale: Locale, catalog: runtime::Catalog) -> Self {
        Self { locale, catalog }
    }

    /// Format this translation with its own plural rules and the requested
    /// presentation locale for numbers, dates and times.
    ///
    /// ```
    /// # #[cfg(feature = "compile")]
    /// # {
    /// use message_format::{Catalog, LocalizedCatalog};
    ///
    /// let catalog = Catalog::compile_str(
    ///     ".input {$n :number} .match $n one {{{$n} item}} * {{{$n} items}}",
    /// )?;
    /// let english = LocalizedCatalog::new("en".parse()?, catalog);
    /// let mut formatter = english.formatter(&"ja".parse()?)?;
    /// assert_eq!(formatter.format("main", [("n", 1)])?, "1 item");
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[cfg(feature = "icu")]
    pub fn formatter(&self, presentation: &Locale) -> Result<Formatter<'_>, runtime::FormatError> {
        Formatter::localized([self], presentation)
    }
}
