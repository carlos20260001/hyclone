//! The Rust conversions against the C++ ones, for every input the fixture
//! lists (`tests/fixtures/convert.txt`, written by `xtask/run.sh fixtures`
//! from `monika/linux/errno_conversion.cpp` and `fcntl_conversion.cpp`).

use hyclone_convert::{
    errno_linux_to_guest, open_flags_guest_to_linux, open_flags_linux_to_guest,
    seek_guest_to_linux, seek_linux_to_guest,
};

const FIXTURE: &str = include_str!("fixtures/convert.txt");

#[test]
fn same_results_as_the_cpp_functions() {
    let mut checked = 0;
    for line in FIXTURE.lines() {
        let mut fields = line.split(' ');
        let table = fields.next().unwrap();
        let input: i32 = fields.next().unwrap().parse().unwrap();
        let expected: i32 = fields.next().unwrap().parse().unwrap();
        let actual = match table {
            "errno_linux_to_b" => errno_linux_to_guest(input),
            "oflags_b_to_linux" => open_flags_guest_to_linux(input),
            "oflags_linux_to_b" => open_flags_linux_to_guest(input),
            "seek_b_to_linux" => seek_guest_to_linux(input),
            "seek_linux_to_b" => seek_linux_to_guest(input),
            other => panic!("unknown table {other}"),
        };
        assert_eq!(actual, expected, "{table}({input})");
        checked += 1;
    }
    assert!(checked > 400, "the fixture has only {checked} cases");
}
