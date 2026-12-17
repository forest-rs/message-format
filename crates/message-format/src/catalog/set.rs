// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{string::String, vec::Vec};
use core::{error::Error, fmt};

use crate::{Catalog, CatalogError, Locale, LocalizedCatalog};
#[cfg(feature = "icu")]
use crate::{FormatError, Formatter};

/// A reusable set of translations with a required source catalog.
///
/// Load once and share the set across threads. Each formatter borrows the
/// catalogs it needs and keeps its own formatting state.
///
/// ```no_run
/// use message_format::CatalogSet;
///
/// # let french: &'static [u8] = &[];
/// # let canadian: &'static [u8] = &[];
/// let set = CatalogSet::from_static("fr", &[
///     ("fr", french),
///     ("fr-CA", canadian),
/// ])?;
/// # #[cfg(feature = "icu")]
/// let mut formatter = set.formatter(&"fr-CA".parse()?)?;
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct CatalogSet {
    catalogs: Vec<LocalizedCatalog>,
    source: usize,
}

impl CatalogSet {
    /// Parse the locale tags and verify each catalog without copying its bytes.
    ///
    /// The table itself can be temporary. Tags must be distinct after parsing
    /// and one must match `source`. An invalid entry fails the whole load.
    pub fn from_static(
        source: &str,
        entries: &[(&str, &'static [u8])],
    ) -> Result<Self, CatalogSetError> {
        let parse = |tag: &str| {
            tag.parse::<Locale>()
                .map_err(|_| CatalogSetError::InvalidLocale(tag.into()))
        };
        let source_locale = parse(source)?;
        let entries = entries.iter().map(|&(tag, bytes)| {
            let locale = parse(tag)?;
            let catalog = Catalog::from_static(bytes)
                .map_err(|err| CatalogSetError::Decode(tag.into(), err))?;
            Ok(LocalizedCatalog::new(locale, catalog))
        });
        Self::collect(&source_locale, entries)
    }

    /// Own decoded translations and use `source` for missing messages.
    ///
    /// Each locale must occur once, including the source. All catalogs stay
    /// available for subsequent requests, regardless of the first request's locale.
    pub fn new(
        source: &Locale,
        entries: impl IntoIterator<Item = LocalizedCatalog>,
    ) -> Result<Self, CatalogSetError> {
        Self::collect(source, entries.into_iter().map(Ok))
    }

    fn collect(
        source: &Locale,
        entries: impl Iterator<Item = Result<LocalizedCatalog, CatalogSetError>>,
    ) -> Result<Self, CatalogSetError> {
        let mut catalogs: Vec<LocalizedCatalog> = Vec::with_capacity(entries.size_hint().0);
        for entry in entries {
            let entry = entry?;
            if catalogs.iter().any(|other| other.locale == entry.locale) {
                return Err(CatalogSetError::DuplicateLocale(entry.locale.to_string()));
            }
            catalogs.push(entry);
        }
        let source = catalogs
            .iter()
            .position(|entry| &entry.locale == source)
            .ok_or_else(|| CatalogSetError::MissingSource(source.to_string()))?;
        Ok(Self { catalogs, source })
    }

    /// The authored default locale.
    #[must_use]
    pub fn source_locale(&self) -> &Locale {
        &self.catalogs[self.source].locale
    }

    /// The authored translations in input order, including the source once.
    ///
    /// Use this to list available locales or inspect message coverage.
    /// Fallback does not add an entry for `und` or any other locale.
    #[must_use]
    pub fn catalogs(&self) -> &[LocalizedCatalog] {
        &self.catalogs
    }

    /// Look up an exact locale without fallback. Use with
    /// `Formatter::from_lookup` for application-specific aliases.
    #[must_use]
    pub fn get(&self, locale: &Locale) -> Option<&Catalog> {
        self.catalogs
            .iter()
            .find(|entry| entry.locale == *locale)
            .map(|entry| &entry.catalog)
    }

    /// The catalog used when the requested locales lack a message.
    #[must_use]
    pub fn source(&self) -> &Catalog {
        &self.catalogs[self.source].catalog
    }

    /// Search the CLDR fallback chain for each message, then the source
    /// catalog if it was not already visited. Numbers and dates still use
    /// the requested locale's fallback chain.
    #[cfg(feature = "icu")]
    pub fn formatter(&self, locale: &Locale) -> Result<Formatter<'_>, FormatError> {
        Formatter::from_lookup(locale, |candidate| self.get(candidate), Some(self.source()))
    }
}

/// An invalid source locale, duplicate translation or malformed catalog.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CatalogSetError {
    /// The source or an entry has an invalid locale tag.
    InvalidLocale(String),
    /// Two tags parse to the same locale.
    DuplicateLocale(String),
    /// No entry matches the source locale.
    MissingSource(String),
    /// A locale tag and the reason its catalog failed verification.
    Decode(String, CatalogError),
}

impl fmt::Display for CatalogSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLocale(tag) => write!(f, "invalid locale {tag:?}"),
            Self::DuplicateLocale(tag) => write!(f, "duplicate catalog for {tag:?}"),
            Self::MissingSource(tag) => write!(f, "missing source catalog for {tag:?}"),
            Self::Decode(tag, err) => write!(f, "cannot decode catalog for {tag:?}: {err}"),
        }
    }
}

impl Error for CatalogSetError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Decode(_, err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "icu")]
    use crate::MessageArgs;

    const BYTES: &[u8] = include_bytes!("../runtime/testdata/catalog-v1.mfcat");

    #[test]
    fn authored_catalogs_preserve_order_without_synthetic_fallback() {
        let set = CatalogSet::from_static("en", &[("fr", BYTES), ("en", BYTES)]).unwrap();
        let [first, second] = set.catalogs() else {
            panic!("expected two authored locales")
        };
        assert_eq!(first.locale, "fr".parse::<Locale>().unwrap());
        assert!(core::ptr::eq(&second.catalog, set.source()));
        assert!(set.source().contains("price"));
        assert!(!set.source().contains("missing"));
        assert_eq!(
            set.source().message_ids().collect::<Vec<_>>(),
            ["greeting", "price"]
        );
        assert!(set.get(&"und".parse().unwrap()).is_none());
    }

    #[test]
    #[cfg(feature = "icu")]
    fn source_supplies_text_while_request_controls_numbers() {
        fn shareable<T: Send + Sync>() {}
        shareable::<CatalogSet>();
        let set = CatalogSet::from_static("en-US", &[("en-us", BYTES)]).unwrap();
        assert!(core::ptr::eq(
            set.source(),
            set.get(&"en-US".parse().unwrap()).unwrap()
        ));
        let locale = "de-DE".parse().unwrap();
        assert!(set.get(&locale).is_none());
        let mut formatter = set.formatter(&locale).unwrap();
        let mut args = MessageArgs::new();
        args.insert("n", 42_i64);
        assert_eq!(
            formatter.format_by_id_strict("price", &args).unwrap(),
            "Total 42,00"
        );
    }

    #[test]
    fn invalid_tables_report_the_offending_tag() {
        use CatalogSetError::*;
        for (entries, error) in [
            (&[][..], MissingSource("en".into())),
            (&[("?", BYTES)], InvalidLocale("?".into())),
            (
                &[("en", BYTES), ("EN", BYTES)],
                DuplicateLocale("en".into()),
            ),
            (
                &[("en", BYTES), ("fr", &[])],
                Decode("fr".into(), CatalogError::ChunkOutOfBounds),
            ),
        ] {
            assert_eq!(CatalogSet::from_static("en", entries).unwrap_err(), error);
        }
    }
}
