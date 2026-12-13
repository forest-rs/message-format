// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod set;

pub use set::{CatalogSet, CatalogSetError};

use alloc::vec;
use alloc::vec::Vec;

use icu_locale_core::Locale;

use crate::{formatter::MessageFormatter, runtime};

impl runtime::Catalog {
    /// Resolve a message id to a reusable handle.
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
    /// use [`MessageFormatter::from_lookup`] or [`CatalogBundle::formatter`].
    pub fn formatter_for_locale(
        &self,
        locale: &Locale,
    ) -> Result<MessageFormatter<'_>, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let first = runtime::fallback_locales(locale).next();
        MessageFormatter::new([self], first.as_ref().unwrap_or(locale))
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

/// Owned collection of catalogs in locale fallback order.
///
/// To reuse catalogs held by an application, borrow them directly with
/// [`MessageFormatter::from_lookup`]. Cloning a catalog copies its tables
/// and any owned bytes.
///
/// Accepts a set of [`LocalizedCatalog`]s and a target locale at construction,
/// immediately filtering and ordering catalogs by the CLDR fallback chain.
/// Messages are resolved by searching catalogs in order, so a message missing
/// from a more-specific catalog can still be found in a less-specific one.
#[derive(Debug, Clone)]
pub struct CatalogBundle {
    catalogs: Vec<runtime::Catalog>,
    /// Formatting locale, independent of the available translations.
    locale: Locale,
}

impl CatalogBundle {
    /// Create a bundle targeting `locale` from the given catalogs.
    ///
    /// Computes the CLDR fallback chain for the requested locale and retains
    /// only catalogs whose locale appears in that chain, ordered from most
    /// specific to least. Returns an error if no catalog matches any
    /// candidate in the fallback chain.
    pub fn new(
        catalogs: impl IntoIterator<Item = LocalizedCatalog>,
        locale: &Locale,
    ) -> Result<Self, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let candidates = runtime::locale_fallback_candidates(locale);
        let mut slots: Vec<Option<runtime::Catalog>> = vec![None; candidates.len()];
        for lc in catalogs {
            if let Some(pos) = candidates.iter().position(|c| *c == lc.locale) {
                slots[pos] = Some(lc.catalog);
            }
        }
        let catalogs: Vec<runtime::Catalog> = slots.into_iter().flatten().collect();
        if catalogs.is_empty() {
            return Err(runtime::FormatError::Trap(
                runtime::Trap::MissingLocaleCatalog,
            ));
        }
        Ok(Self {
            catalogs,
            locale: candidates.into_iter().next().expect("matched a candidate"),
        })
    }

    /// Create a bundle by looking up catalogs for each locale in the fallback
    /// chain.
    ///
    /// Calls `fetch` once per candidate locale, from most specific to least.
    /// The callback returns `Ok(Some(catalog))` when a catalog is available,
    /// `Ok(None)` when none exists for that locale, or `Err(e)` to abort.
    /// Returns [`LookupError::MissingLocaleCatalog`] if no candidate produced
    /// a catalog.
    pub fn from_lookup<E>(
        locale: &Locale,
        mut fetch: impl FnMut(&Locale) -> Result<Option<runtime::Catalog>, E>,
    ) -> Result<Self, LookupError<E>> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        let mut first = None;
        let mut catalogs = Vec::new();
        for candidate in runtime::fallback_locales(locale) {
            match fetch(&candidate) {
                Ok(Some(catalog)) => catalogs.push(catalog),
                Ok(None) => {}
                Err(e) => return Err(LookupError::Fetch(e)),
            }
            first.get_or_insert(candidate);
        }
        if catalogs.is_empty() {
            return Err(LookupError::MissingLocaleCatalog);
        }
        Ok(Self {
            catalogs,
            locale: first.expect("matched a candidate"),
        })
    }

    /// Create a multi-catalog formatter with message-level fallback.
    ///
    /// Catalogs are searched in fallback order (most specific to least).
    /// The host locale for number/date formatting is derived from the
    /// target locale's CLDR fallback chain.
    pub fn formatter(&self) -> Result<MessageFormatter<'_>, runtime::FormatError> {
        #[cfg(feature = "profiling")]
        profiling::function_scope!();
        MessageFormatter::new(self.catalogs.iter(), &self.locale)
    }
}

/// Error returned by [`CatalogBundle::from_lookup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupError<E> {
    /// The user-provided callback returned an error.
    Fetch(E),
    /// No catalog matched any candidate in the fallback chain.
    MissingLocaleCatalog,
}
