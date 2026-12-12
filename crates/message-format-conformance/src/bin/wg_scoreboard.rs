// Copyright 2026 the Message Format Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! CLI for running WG JSON tests and printing pass/fail scoreboard rows.
//!
//! Pass the working group checkout root as the first argument. CI pins the
//! revision in the Linux test job. An empty suite or any failure exits with
//! status 1. Run `wg_failures <path-to-json>` for individual failing cases.

use std::{path::PathBuf, process::ExitCode};

use message_format_conformance::harness::{WgFileReport, default_wg_root, run_wg_suite_dir};

fn main() -> ExitCode {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_wg_root);
    let tests_dir = root.join("test/tests");

    match run_wg_suite_dir(&tests_dir).and_then(|reports| print_scoreboard(&reports)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error running {}: {err}", tests_dir.display());
            ExitCode::FAILURE
        }
    }
}

fn print_scoreboard(reports: &[WgFileReport]) -> Result<(), String> {
    let mut total = 0_usize;
    let mut passed = 0_usize;
    let mut failed = 0_usize;

    for item in reports {
        println!(
            "{}\tpassed={}\tfailed={}\ttotal={}",
            item.path, item.report.passed, item.report.failed, item.report.total
        );
        total += item.report.total;
        passed += item.report.passed;
        failed += item.report.failed;
    }

    println!("SUMMARY\tpassed={passed}\tfailed={failed}\ttotal={total}");
    if total == 0 {
        return Err("no working group tests found".into());
    }
    if failed != 0 {
        return Err("run wg_failures <path-to-json> for details".into());
    }
    Ok(())
}

#[test]
fn empty_suite_cannot_pass() {
    assert!(print_scoreboard(&[]).is_err());
    let empty = WgFileReport {
        path: "empty.json".into(),
        report: message_format_conformance::harness::WgReport::default(),
    };
    assert!(print_scoreboard(&[empty]).is_err());
}
