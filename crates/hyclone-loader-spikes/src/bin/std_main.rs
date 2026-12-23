//! An ordinary Rust binary: the standard library's start-up runs.

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    std::process::exit(hyclone_loader_spikes::run(&args));
}
