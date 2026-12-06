//! Generates the servercall table from `shared_headers/servercall_defs.h`.
//!
//! While C++ programs still speak the protocol, that header is the source of
//! truth (docs/rust/ARCHITECTURE.md §4.1). A line the parser does not
//! understand fails the build instead of being skipped.

use std::{env, fmt::Write, fs, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("set by Cargo"));
    let header = manifest.join("../../shared_headers/servercall_defs.h");
    println!("cargo::rerun-if-changed={}", header.display());

    let source = fs::read_to_string(&header)
        .unwrap_or_else(|e| panic!("cannot read {}: {e}", header.display()));

    let mut calls: Vec<(String, Vec<String>)> = Vec::new();
    for (number, line) in source.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let rest = line
            .strip_prefix("HYCLONE_SERVERCALL")
            .unwrap_or_else(|| panic!("servercall_defs.h:{}: unexpected line: {line}", number + 1));
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let arity: usize = digits
            .parse()
            .unwrap_or_else(|_| panic!("servercall_defs.h:{}: no argument count", number + 1));
        let inner = rest[digits.len()..]
            .strip_prefix('(')
            .and_then(|r| r.strip_suffix(')'))
            .unwrap_or_else(|| panic!("servercall_defs.h:{}: malformed: {line}", number + 1));
        let mut parts = inner.split(',').map(|p| p.trim().to_owned());
        let name = parts.next().unwrap_or_default();
        let args: Vec<String> = parts.collect();
        assert!(
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "servercall_defs.h:{}: bad name {name:?}",
            number + 1
        );
        assert_eq!(
            args.len(),
            arity,
            "servercall_defs.h:{}: {name} declares {arity} arguments but lists {}",
            number + 1,
            args.len()
        );
        assert!(
            arity <= 6,
            "servercall_defs.h:{}: {name} has more than 6 arguments",
            number + 1
        );
        calls.push((name, args));
    }

    let mut out = String::new();
    writeln!(out, "/// Every servercall, indexed by its wire id.").unwrap();
    writeln!(out, "pub const SERVERCALLS: &[ServercallInfo] = &[").unwrap();
    for (id, (name, args)) in calls.iter().enumerate() {
        writeln!(
            out,
            "    ServercallInfo {{ id: {id}, name: {name:?}, arg_types: &{args:?} }},"
        )
        .unwrap();
    }
    writeln!(out, "];\n").unwrap();

    writeln!(out, "/// A servercall's wire id.").unwrap();
    writeln!(out, "#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]").unwrap();
    writeln!(out, "#[repr(u32)]").unwrap();
    writeln!(out, "pub enum ServercallId {{").unwrap();
    for (id, (name, _)) in calls.iter().enumerate() {
        writeln!(out, "    /// `{name}`").unwrap();
        writeln!(out, "    {} = {id},", camel(name)).unwrap();
    }
    writeln!(out, "}}\n").unwrap();

    writeln!(out, "impl ServercallId {{").unwrap();
    writeln!(out, "    /// The number of servercalls.").unwrap();
    writeln!(out, "    pub const COUNT: usize = {};\n", calls.len()).unwrap();
    writeln!(out, "    /// The call with wire id `raw`, if there is one.").unwrap();
    writeln!(out, "    #[must_use]").unwrap();
    writeln!(
        out,
        "    pub const fn from_raw(raw: i64) -> Option<Self> {{"
    )
    .unwrap();
    writeln!(out, "        match raw {{").unwrap();
    for (id, (name, _)) in calls.iter().enumerate() {
        writeln!(out, "            {id} => Some(Self::{}),", camel(name)).unwrap();
    }
    writeln!(out, "            _ => None,\n        }}\n    }}\n}}").unwrap();

    let path = PathBuf::from(env::var("OUT_DIR").expect("set by Cargo")).join("servercalls.rs");
    fs::write(&path, out).unwrap_or_else(|e| panic!("cannot write {}: {e}", path.display()));
}

fn camel(name: &str) -> String {
    name.split('_')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or_else(String::new, |f| {
                f.to_ascii_uppercase().to_string() + c.as_str()
            })
        })
        .collect()
}
