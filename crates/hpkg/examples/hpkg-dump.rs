//! Prints a package in the canonical dump format shared with the C++ reader's
//! dumper (`xtask/cpp/hpkg_dump.cpp`), for parity runs over real packages:
//! `tests/hpkg/parity.sh`. Usage: hpkg-dump <package.hpkg>

#[path = "../tests/common/mod.rs"]
mod common;

use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: hpkg-dump <package.hpkg>");
        return ExitCode::from(2);
    };
    match hpkg::Package::open(&path).and_then(|mut package| common::dump(&mut package)) {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("hpkg-dump: {e}");
            ExitCode::FAILURE
        }
    }
}
