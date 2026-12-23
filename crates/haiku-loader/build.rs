//! Generates one `extern "C"` function per servercall, with the call's own
//! argument count, for the commpage's `servercalls` table
//! (`loader_servercalls.cpp`'s `HYCLONE_SERVERCALLn` expansions). The
//! table comes from hyclone-proto, so it cannot disagree with the protocol.

use std::{env, fmt::Write, fs, path::PathBuf};

fn main() {
    let mut out = String::new();
    let mut table = String::new();
    for call in hyclone_proto::SERVERCALLS {
        let n = call.arg_types.len();
        let params: Vec<String> = (1..=n).map(|i| format!("a{i}: i64")).collect();
        let mut args: Vec<String> = (1..=n).map(|i| format!("a{i}")).collect();
        args.resize(6, "0".to_owned());
        writeln!(
            out,
            "extern \"C\" fn sc_{name}({params}) -> i64 {{ crate::servercalls::guest_call({id}, [{args}]) }}",
            name = call.name,
            params = params.join(", "),
            id = call.id,
            args = args.join(", "),
        )
        .unwrap();
        writeln!(
            table,
            "    sc_{name} as extern \"C\" fn({types}) -> i64 as *const core::ffi::c_void,",
            name = call.name,
            types = vec!["i64"; n].join(", "),
        )
        .unwrap();
    }
    writeln!(
        out,
        "/// The servercall functions, by id.\npub(crate) fn table() -> [*const core::ffi::c_void; {}] {{\n    [\n{table}    ]\n}}",
        hyclone_proto::SERVERCALLS.len()
    )
    .unwrap();
    let path =
        PathBuf::from(env::var("OUT_DIR").expect("set by Cargo")).join("servercall_shims.rs");
    fs::write(&path, out).expect("write the shims");
}
