//! Prints a package in the canonical dump format (`tests/common/mod.rs`),
//! and checks it against the frozen golden dumps that libhpkg, the C++
//! reader, printed (`tests/hpkg/parity.sh`).
//!
//! ```text
//! hpkg-dump <package.hpkg>                   print the dump
//! hpkg-dump --check <golden> <package.hpkg>  compare it with a golden dump
//! hpkg-dump --deflate                        compress stdin to stdout
//! ```
//!
//! A golden is a dump compressed with raw deflate (`--deflate`, used only
//! to record them). `--check` exits 0 when the dumps are identical, 1 when
//! they differ (printing each differing line of both sides) and 2 when the
//! package or the golden cannot be read.

#[path = "../tests/common/mod.rs"]
mod common;

use std::{
    io::{Read, Write},
    process::ExitCode,
};

/// The largest golden dump inflated: the biggest recorded is 4.7 MB.
const MAX_GOLDEN: usize = 64 << 20;

/// The differing lines printed before the rest are only counted.
const MAX_SHOWN: usize = 20;

fn dump(path: &str) -> Result<String, String> {
    hpkg::Package::open(path)
        .and_then(|mut package| common::dump(&mut package))
        .map_err(|e| format!("{path}: {e}"))
}

fn golden(path: &str) -> Result<String, String> {
    let stored = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let text = miniz_oxide::inflate::decompress_to_vec_with_limit(&stored, MAX_GOLDEN)
        .map_err(|e| format!("{path}: {e}"))?;
    String::from_utf8(text).map_err(|e| format!("{path}: {e}"))
}

/// Prints every line where `expected` and `actual` differ; returns how many.
fn differences(expected: &str, actual: &str) -> usize {
    let (expected, actual): (Vec<&str>, Vec<&str>) =
        (expected.lines().collect(), actual.lines().collect());
    let mut count = 0;
    for i in 0..expected.len().max(actual.len()) {
        let (want, have) = (expected.get(i), actual.get(i));
        if want == have {
            continue;
        }
        count += 1;
        if count <= MAX_SHOWN {
            println!("    line {}:", i + 1);
            println!("      golden: {}", want.unwrap_or(&"(no line)"));
            println!("      ours:   {}", have.unwrap_or(&"(no line)"));
        }
    }
    if count > MAX_SHOWN {
        println!("    ... {} more differing lines", count - MAX_SHOWN);
    }
    if count > 0 {
        println!(
            "    {count} differing lines; golden {} lines, ours {}",
            expected.len(),
            actual.len()
        );
    }
    count
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [package] if !package.starts_with("--") => match dump(package) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("hpkg-dump: {e}");
                ExitCode::FAILURE
            }
        },
        ["--check", golden_path, package] => match (golden(golden_path), dump(package)) {
            (Ok(expected), Ok(actual)) => {
                if differences(&expected, &actual) == 0 {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::from(1)
                }
            }
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("hpkg-dump: {e}");
                ExitCode::from(2)
            }
        },
        ["--deflate"] => {
            let mut input = Vec::new();
            if let Err(e) = std::io::stdin().read_to_end(&mut input) {
                eprintln!("hpkg-dump: stdin: {e}");
                return ExitCode::FAILURE;
            }
            let stored = miniz_oxide::deflate::compress_to_vec(&input, 10);
            match std::io::stdout().write_all(&stored) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("hpkg-dump: stdout: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        _ => {
            eprintln!(
                "usage: hpkg-dump <package.hpkg> | --check <golden> <package.hpkg> | --deflate"
            );
            ExitCode::from(2)
        }
    }
}
