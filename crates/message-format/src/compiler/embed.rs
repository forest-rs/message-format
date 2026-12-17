// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use alloc::{format, vec::Vec};
use core::fmt::Write as _;
use std::{fs, io, path::Path};

use super::CatalogBuilder;
use crate::Locale;

/// Compile a set of translations into Cargo's output directory.
///
/// In `build.rs`, read the resources, check the translation policy and
/// generate any typed helpers before passing the builders here. The application
/// loads the result with `message_format::include_catalogs!("app")`.
///
/// ```no_run
/// use message_format::compiler::{CatalogBuilder, write_catalogs};
/// # fn build(english: CatalogBuilder, french: CatalogBuilder) -> std::io::Result<()> {
/// let out = std::env::var_os("OUT_DIR").unwrap();
/// write_catalogs(out, "app", "en", [("en", english), ("fr", french)])
/// # }
/// ```
///
/// Writes `<name>.<tag>.mfcat` for each translation and `<name>.mf2.rs`
/// last. The index uses paths relative to itself. Choose a distinct name
/// (ASCII letters, digits, underscores and hyphens) for each set.
/// Invalid or duplicate locales and a missing source are rejected before
/// writing files. Compilation errors include the offending locale.
pub fn write_catalogs(
    out: impl AsRef<Path>,
    name: &str,
    source: &str,
    entries: impl IntoIterator<Item = (impl AsRef<str>, CatalogBuilder)>,
) -> io::Result<()> {
    let out = out.as_ref();
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid catalog set name",
        ));
    }
    let parse = |tag: &str| {
        tag.parse::<Locale>().map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid locale {tag:?}"),
            )
        })
    };
    let mut locales = Vec::new();
    let entries: Vec<_> = entries.into_iter().collect();
    for (tag, _) in &entries {
        let locale = parse(tag.as_ref())?;
        if locales.contains(&locale) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("duplicate locale {locale}"),
            ));
        }
        locales.push(locale);
    }
    let source = parse(source)?;
    let index = locales
        .iter()
        .position(|locale| locale == &source)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("missing source locale {source}"),
            )
        })?;
    let mut table = format!("({:?}, &[\n", entries[index].0.as_ref());
    for (tag, builder) in entries {
        let tag = tag.as_ref();
        let catalog = builder.compile().into_result().map_err(|errors| {
            let mut detail = format!("locale {tag}");
            for error in errors {
                write!(detail, "\n{error}").unwrap();
            }
            io::Error::new(io::ErrorKind::InvalidData, detail)
        })?;
        let file = format!("{name}.{tag}.mfcat");
        fs::write(out.join(&file), catalog.bytes)?;
        writeln!(table, "    ({tag:?}, include_bytes!({file:?}) as &[u8]),").unwrap();
    }
    table.push_str("])\n");
    fs::write(out.join(format!("{name}.mf2.rs")), table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_sets_fail_before_writing() {
        for (name, source, tags) in [
            ("../app", "en", &["en"][..]),
            ("app", "en", &["en", "EN"]),
            ("app", "en", &["fr"]),
            ("app", "en", &["en", "../de"]),
        ] {
            let entries = tags.iter().map(|tag| (*tag, CatalogBuilder::new()));
            let error =
                write_catalogs("missing-output-directory", name, source, entries).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }
}
