// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Decode the embedded catalogs once and borrow them for each request.

use std::{collections::HashMap, error::Error};

use message_format::{Catalog, Locale, MessageArgs, MessageFormatter, runtime::FormatError};

struct Translations {
    french: Catalog,
    regional: HashMap<Locale, Catalog>,
}

impl Translations {
    fn load() -> Result<Self, Box<dyn Error>> {
        let french = Catalog::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/fr.mfcat")))?;
        let canadian =
            Catalog::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/fr-CA.mfcat")))?;
        Ok(Self {
            french,
            regional: HashMap::from([("fr-CA".parse()?, canadian)]),
        })
    }

    fn formatter(&self, locale: &Locale) -> Result<MessageFormatter<'_>, FormatError> {
        MessageFormatter::from_lookup(locale, |tag| self.regional.get(tag), Some(&self.french))
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let catalogs = Translations::load()?;
    let mut formatter = catalogs.formatter(&"fr-CA".parse()?)?;
    let mut args = MessageArgs::new();
    args.insert("name", "Ada");
    println!("{}", formatter.format_by_id_strict("welcome", &args)?);
    println!(
        "{}",
        formatter.format_by_id_strict("help", &MessageArgs::new())?
    );
    Ok(())
}

#[test]
fn regional_catalog_overrides_only_its_own_messages() -> Result<(), Box<dyn Error>> {
    let catalogs = Translations::load()?;
    let mut args = MessageArgs::new();
    args.insert("name", "Ada");
    for (locale, welcome) in [
        ("fr", "Bonjour Ada !"),
        ("fr-CA", "Allô Ada !"),
        ("de", "Bonjour Ada !"),
    ] {
        let mut formatter = catalogs.formatter(&locale.parse()?)?;
        assert_eq!(formatter.format_by_id_strict("welcome", &args)?, welcome);
        assert_eq!(
            formatter.format_by_id_strict("help", &MessageArgs::new())?,
            "Aide"
        );
    }
    Ok(())
}
