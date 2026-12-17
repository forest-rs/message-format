// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Run with `cargo run -p wind_tunnel --example cached_money`.
//! Prepare the argument order once and reuse it across prices.

use message_format::compiler::{CatalogBuilder, ResourceInput, SourceKind};
use message_format::{Catalog, Decimal, locale};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = CatalogBuilder::new();
    builder.add_resource_input(
        ResourceInput::new("pricing", SourceKind::Generated).message(
            "pricing.money",
            "{ $amount :currency currency=$currency currencyDisplay=code }",
        ),
    )?;
    let catalog = Catalog::from_vec(locale!("en"), builder.compile_bytes()?)?;
    let mut formatter = catalog.formatter(&locale!("sv"))?;
    let money = formatter.prepare("pricing.money", ["amount", "currency"])?;

    // Shift by the currency's minor-unit scale without passing through a float.
    for (minor_units, currency, scale) in [(123_456, "USD", 2), (-4_250, "SEK", 2), (42, "JPY", 0)]
    {
        let mut amount = Decimal::from(minor_units);
        amount.absolute.multiply_pow10(-scale);
        let display = money.format(&mut formatter, &[amount.into(), currency.into()])?;
        println!("{display}");
    }
    Ok(())
}
