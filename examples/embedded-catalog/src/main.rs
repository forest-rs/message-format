// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Load the catalogs produced by build.rs without shipping the compiler or JSON adapter.

use std::error::Error;

use message_format::{Catalog, CatalogBundle, Locale, LocalizedCatalog, MessageArgs};

fn load_bundle(locale: &Locale) -> Result<CatalogBundle, Box<dyn Error>> {
    let fr = Catalog::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/fr.mfcat")))?;
    let ca = Catalog::from_bytes(include_bytes!(concat!(env!("OUT_DIR"), "/fr-CA.mfcat")))?;
    let catalogs = [
        LocalizedCatalog::new("fr".parse()?, fr),
        LocalizedCatalog::new("fr-CA".parse()?, ca),
    ];
    Ok(CatalogBundle::new(catalogs, locale)?)
}

fn main() -> Result<(), Box<dyn Error>> {
    let bundle = load_bundle(&"fr-CA".parse()?)?;
    let mut formatter = bundle.formatter()?;
    let mut args = MessageArgs::new();
    args.insert("name", "Ada");
    println!("{}", formatter.format_by_id("welcome", &args)?);
    println!("{}", formatter.format_by_id("help", &MessageArgs::new())?);
    Ok(())
}

#[test]
fn regional_catalog_overrides_only_its_own_messages() -> Result<(), Box<dyn Error>> {
    let mut args = MessageArgs::new();
    args.insert("name", "Ada");
    for (locale, welcome) in [("fr", "Bonjour Ada !"), ("fr-CA", "Allô Ada !")] {
        let bundle = load_bundle(&locale.parse()?)?;
        let mut formatter = bundle.formatter()?;
        assert_eq!(formatter.format_by_id("welcome", &args)?, welcome);
        assert_eq!(formatter.format_by_id("help", &MessageArgs::new())?, "Aide");
    }
    Ok(())
}
