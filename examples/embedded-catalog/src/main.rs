// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Decode the embedded catalogs once and borrow them for each request.

mod accessors;

use std::{collections::HashMap, error::Error};

use accessors::Messages;
use message_format::{Catalog, Locale, MessageFormatter, runtime::FormatError};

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

    fn messages(&self, locale: &Locale) -> Result<Messages<'_>, FormatError> {
        let formatter = MessageFormatter::from_lookup(
            locale,
            |tag| self.regional.get(tag),
            Some(&self.french),
        )?;
        Messages::new(formatter)
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let catalogs = Translations::load()?;
    let mut messages = catalogs.messages(&"fr-CA".parse()?)?;
    println!("{}", messages.welcome("Ada")?);
    println!("{}", messages.help()?);
    println!("{}", messages.items(42)?);
    Ok(())
}

#[test]
fn regional_catalog_overrides_only_its_own_messages() -> Result<(), Box<dyn Error>> {
    let catalogs = Translations::load()?;
    for (locale, welcome) in [
        ("fr", "Bonjour Ada !"),
        ("fr-CA", "Allô Ada !"),
        ("de", "Bonjour Ada !"),
    ] {
        let mut messages = catalogs.messages(&locale.parse()?)?;
        assert_eq!(messages.welcome("Ada")?, welcome);
        assert_eq!(messages.help()?, "Aide");
        assert_eq!(messages.items(42)?, "Articles : 42");
    }
    Ok(())
}
