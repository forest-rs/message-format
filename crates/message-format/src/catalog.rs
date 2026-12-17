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

    /// Create a single-catalog formatter bound to one locale.
    ///
    /// ICU resolves locale data separately for each formatting function.
    /// For message-level fallback across multiple catalogs,
    /// use [`Formatter::from_lookup`] or [`CatalogSet::formatter`].
    #[cfg(feature = "icu")]
    pub fn formatter(&self, locale: &Locale) -> Result<Formatter<'_>, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let first = runtime::fallback_locales(locale).next();
        Formatter::new([self], first.as_ref().unwrap_or(locale))
    }
}

/// A catalog associated with one locale.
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
}
