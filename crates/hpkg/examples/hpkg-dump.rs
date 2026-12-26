//! Prints a package in the canonical dump format (`tests/common/mod.rs`),
//! and checks it against the frozen golden dumps that libhpkg, the C++
//! reader, printed (`tests/hpkg/parity.sh`).
//!
//! ```text
//! hpkg-dump <package.hpkg>                   print the dump
//! hpkg-dump --check <golden> <package.hpkg>  compare it with a golden dump
//! ```
//!
//! A golden is a plain-text file: one header line starting with `# ` (the
//! reader and commit it was recorded with), then the dump, byte for byte.
//! `--check` skips that one line and compares the rest exactly. It exits 0
//! when they are identical, 1 when they differ (printing each differing
//! line of both sides) and 2 when the package or the golden cannot be read
//! or the golden has no header line.

#[path = "../tests/common/mod.rs"]
mod common;

use std::process::ExitCode;

/// The differing lines printed before the rest are only counted.
const MAX_SHOWN: usize = 20;

fn dump(path: &str) -> Result<String, String> {
    hpkg::Package::open(path)
        .and_then(|mut package| common::dump(&mut package))
        .map_err(|e| format!("{path}: {e}"))
}

/// The dump in the golden file `path`: everything after its header line.
fn golden(path: &str) -> Result<String, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    match text.split_once('\n') {
        Some((header, dump)) if header.starts_with("# ") => Ok(dump.to_owned()),
        _ => Err(format!("{path}: no `# ` header line")),
    }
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
                if differences(&expected, &actual) > 0 {
                    ExitCode::from(1)
                } else if expected != actual {
                    // Same lines, different line ends.
                    println!("    the dumps differ only in their line ends");
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            (Err(e), _) | (_, Err(e)) => {
                eprintln!("hpkg-dump: {e}");
                ExitCode::from(2)
            }
        },
        _ => {
            eprintln!("usage: hpkg-dump <package.hpkg> | --check <golden> <package.hpkg>");
            ExitCode::from(2)
        }
    }
}
