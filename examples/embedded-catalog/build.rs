// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Compile one catalog per locale so a regional translation can override a single message.

use std::{env, error::Error, fs, path::PathBuf, process::ExitCode};

use message_format::compiler::CatalogBuilder;
use message_format_resource_json::parse_flat_json_resource;

// Consume the same declarations as src/accessors.rs, using only the MF2 names.
macro_rules! messages {
    ($($method:ident($($arg:ident: $ty:ty),*) => $id:literal,)*) => {
        const INPUTS: &[(&str, &[&str])] = &[$(($id, &[$(stringify!($arg)),*]),)*];
    };
}

include!("messages.rs");

fn main() -> ExitCode {
    if let Err(error) = compile_catalogs() {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn compile_catalogs() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-changed=messages.rs");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    let parent = read_catalog("fr")?;
    check_inputs(&parent)?;
    let regional = read_catalog("fr-CA")?;
    let issues = regional.unexpected_arguments(&parent);
    if !issues.is_empty() {
        for issue in issues {
            eprintln!("{issue}");
        }
        return Err("check the argument names in the regional translations".into());
    }

    fs::write(out.join("fr.mfcat"), parent.compile_bytes()?)?;
    fs::write(out.join("fr-CA.mfcat"), regional.compile_bytes()?)?;
    Ok(())
}

fn check_inputs(source: &CatalogBuilder) -> Result<(), Box<dyn Error>> {
    let messages = source
        .message_arguments()
        .collect::<std::collections::BTreeMap<_, _>>();
    for &(id, inputs) in INPUTS {
        let Some(actual) = messages.get(id) else {
            return Err(
                format!("messages/fr.json is missing {id:?} declared in messages.rs").into(),
            );
        };
        let mut expected = inputs.to_vec();
        expected.sort_unstable();
        if expected != *actual {
            return Err(format!(
                "message {id:?} reads {actual:?} but messages.rs declares {inputs:?}"
            )
            .into());
        }
    }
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
