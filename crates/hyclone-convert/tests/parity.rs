//! The Rust conversions against the C++ ones, for every input the fixture
//! lists (`tests/fixtures/convert.txt`, written by `xtask/run.sh fixtures`
//! from `monika/linux/errno_conversion.cpp` and `fcntl_conversion.cpp`).

use hyclone_convert::{
    GuestOpenFlags, GuestWhence, LinuxErrno, LinuxOpenFlags, LinuxWhence, errno_linux_to_guest,
    open_flags_guest_to_linux, open_flags_linux_to_guest, seek_guest_to_linux, seek_linux_to_guest,
};

const FIXTURE: &str = include_str!("fixtures/convert.txt");

#[test]
fn same_results_as_the_cpp_functions() {
    let mut checked = 0;
    // Every mismatch, so one run shows them all rather than the first.
    let mut mismatches = Vec::new();
    for line in FIXTURE.lines() {
        let mut fields = line.split(' ');
        let table = fields.next().unwrap();
        let input: i32 = fields.next().unwrap().parse().unwrap();
        let expected: i32 = fields.next().unwrap().parse().unwrap();
        // The fixture holds the C++ functions' raw values; the typed
        // functions are unwrapped here, at the test's edge.
        let actual = match table {
            "errno_linux_to_b" => errno_linux_to_guest(LinuxErrno(input)).0,
            "oflags_b_to_linux" => open_flags_guest_to_linux(GuestOpenFlags(input)).0,
            "oflags_linux_to_b" => open_flags_linux_to_guest(LinuxOpenFlags(input)).0,
            // The C++ functions return -1 for an unknown value.
            "seek_b_to_linux" => seek_guest_to_linux(GuestWhence(input)).map_or(-1, |w| w.0),
            "seek_linux_to_b" => seek_linux_to_guest(LinuxWhence(input)).map_or(-1, |w| w.0),
            other => panic!("unknown table {other}"),
        };
        if actual != expected {
            mismatches.push(format!("{table}({input}): Rust {actual}, C++ {expected}"));
        }
        checked += 1;
    }
    assert!(checked > 400, "the fixture has only {checked} cases");
    assert!(
        mismatches.is_empty(),
        "{} of {checked} cases differ from the C++ functions:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
}
