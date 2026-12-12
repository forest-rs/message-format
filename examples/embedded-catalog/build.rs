// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Compile one catalog per locale so a regional translation can override a single message.

use std::{env, error::Error, fs, path::PathBuf, process::ExitCode};

use message_format::compiler::{CompileOptions, compile_resources};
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
    for locale in ["fr", "fr-CA"] {
        let path = format!("messages/{locale}.json");
        println!("cargo::rerun-if-changed={path}");
        let source = fs::read_to_string(&path).map_err(|error| format!("{path}: {error}"))?;
        let input =
            parse_flat_json_resource(&path, &source).map_err(|error| format!("{path}: {error}"))?;
        let report = compile_resources([input], CompileOptions::default());
        let Some(catalog) = report.compiled else {
            return Err(report.into());
        };
        fs::write(out.join(format!("{locale}.mfcat")), catalog.bytes)?;
    }
    Ok(())
}
