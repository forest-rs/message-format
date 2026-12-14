// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Decode the embedded catalogs once and borrow them for each request.

include!(concat!(env!("OUT_DIR"), "/messages.rs"));

use std::error::Error;

use message_format::{CatalogSet, CatalogSetError};

fn load() -> Result<CatalogSet, CatalogSetError> {
    CatalogSet::from_static(
        "fr",
        &[
            ("fr", include_bytes!(concat!(env!("OUT_DIR"), "/fr.mfcat"))),
            (
                "fr-CA",
                include_bytes!(concat!(env!("OUT_DIR"), "/fr-CA.mfcat")),
            ),
        ],
    )
}

fn main() -> Result<(), Box<dyn Error>> {
    let catalogs = load()?;
    let mut messages = Messages::new(catalogs.formatter(&"fr-CA".parse()?)?);
    println!("{}", messages.welcome("Ada")?);
    println!("{}", messages.help()?);
    let mut label = String::new();
    messages.items_to(42, &mut label, None)?;
    println!("{label}");
    Ok(())
}

#[test]
fn regional_catalog_overrides_only_its_own_messages() -> Result<(), Box<dyn Error>> {
    let catalogs = load()?;
    for (locale, welcome) in [
        ("fr", "Bonjour \u{2068}Ada\u{2069} !"),
        ("fr-CA", "Allô \u{2068}Ada\u{2069} !"),
        ("de", "Bonjour \u{2068}Ada\u{2069} !"),
    ] {
        let mut messages = Messages::new(catalogs.formatter(&locale.parse()?)?);
        assert_eq!(messages.welcome("Ada")?, welcome);
        assert_eq!(messages.help()?, "Aide");
        assert_eq!(messages.items(42)?, "Articles : 42");
        let mut output = String::new();
        messages.welcome_to("Ada", &mut output, None)?;
        messages.help_to(&mut output, None)?;
        assert_eq!(output, format!("{welcome}Aide"));
    }
    Ok(())
}

#[test]
fn messages_reuse_bindings_across_calls_and_recover_after_errors() -> Result<(), Box<dyn Error>> {
    let catalogs = load()?;
    let mut messages = Messages::new(catalogs.formatter(&"fr".parse()?)?);
    assert!(Messages::INPUTS.contains(&("welcome", &["name"][..])));
    messages.set_fuel(Some(0));
    assert!(messages.welcome("Ada").is_err());
    messages.set_fuel(None);
    for name in ["Ada", "Lou"] {
        let input = name.to_owned();
        assert_eq!(
            messages.welcome(&input)?,
            format!("Bonjour \u{2068}{name}\u{2069} !")
        );
    }
    Ok(())
}
