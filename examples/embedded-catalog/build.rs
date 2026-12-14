// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Compile one catalog per locale so a regional translation can override a single message.

use std::{env, error::Error, fs, path::PathBuf, process::ExitCode};

use message_format::compiler::{CatalogBuilder, RustMessages};
use message_format_resource_json::parse_flat_json_resource;

fn main() -> ExitCode {
    if let Err(error) = compile_catalogs() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn compile_catalogs() -> Result<(), Box<dyn Error>> {
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let parent = read_catalog("fr")?;
    let helpers = RustMessages::new("Messages")
        .strip_prefix("cart.")
        .argument_type("count", "i64")
        .generate(&parent)?;
    let regional = read_catalog("fr-CA")?;
    let issues = regional.unexpected_arguments(&parent);
    if !issues.is_empty() {
        for issue in issues {
            eprintln!("{issue}");
        }
        return Err("check the argument names in the regional translations".into());
    }

    fs::write(out.join("messages.rs"), helpers)?;
    fs::write(out.join("fr.mfcat"), parent.compile_bytes()?)?;
    fs::write(out.join("fr-CA.mfcat"), regional.compile_bytes()?)?;
    Ok(())
}

fn read_catalog(locale: &str) -> Result<CatalogBuilder, Box<dyn Error>> {
    let path = format!("messages/{locale}.json");
    println!("cargo::rerun-if-changed={path}");
    let source = fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?;
    let input =
        parse_flat_json_resource(&path, &source).map_err(|error| format!("{path}: {error}"))?;
    let mut builder = CatalogBuilder::new();
    builder.add_resource_input(input)?;
    Ok(builder)
}
