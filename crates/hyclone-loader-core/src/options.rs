//! The loader's command line (`main.cpp`).
//!
//! `haiku_loader [--umask N] [--error-port N] [--error-token N]
//! [--debugger INFO] [--prefix DIR] [--cwd DIR] [--root DIR] [--no-expand]
//! [--] <program> [args]`. The loader passes these to itself on `exec` and
//! `spawn` (`crate::exec`).

/// The usage line printed without arguments.
pub const USAGE: &str = "[--umask <umask>] [--error-port <error_port>] [--error-token <error_token>] [--debugger <debugger_info>] [--prefix <hprefix_override>] [--cwd <cwd_override>] [--root <chroot_override>] [--no-expand] [--] <path to haiku executable> [args]";

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    /// `--umask`, -1 when not given (`user_space_program_args::umask`).
    pub umask: i64,
    /// `--error-port`, -1 when not given.
    pub error_port: i64,
    /// `--error-token`, 0 when not given.
    pub error_token: i64,
    /// `--debugger`: the debugger state an exec'ing loader passed on.
    pub debugger: Vec<u8>,
    /// `--prefix`: the prefix, overriding `HPREFIX`.
    pub prefix: Option<Vec<u8>>,
    /// `--cwd`: the guest's working directory.
    pub cwd: Option<Vec<u8>>,
    /// `--root`: the guest's root directory.
    pub root: Option<Vec<u8>>,
    /// Whether `PATH` is rewritten from host to guest paths (no
    /// `--no-expand`).
    pub expand_path: bool,
    /// The guest program and its arguments.
    pub program: Vec<Vec<u8>>,
}

/// `std::stoll`: leading white space, an optional sign, decimal digits;
/// anything after them is ignored; no digit or an overflow is an error.
pub fn parse_c_ll(text: &[u8]) -> Option<i64> {
    let text = text
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .and_then(|i| text.get(i..))
        .unwrap_or_default();
    let (negative, digits) = match text.first() {
        Some(b'-') => (true, text.get(1..).unwrap_or_default()),
        Some(b'+') => (false, text.get(1..).unwrap_or_default()),
        _ => (false, text),
    };
    let mut value: i64 = 0;
    let mut any = false;
    for &b in digits.iter().take_while(|b| b.is_ascii_digit()) {
        any = true;
        let digit = i64::from(b.wrapping_sub(b'0'));
        value = value.checked_mul(10)?;
        value = if negative {
            value.checked_sub(digit)?
        } else {
            value.checked_add(digit)?
        };
    }
    any.then_some(value)
}

/// Parses the arguments after the program name.
///
/// # Errors
///
/// The message the C++ loader prints for a missing or bad value, an
/// unknown flag, or no program.
pub fn parse(args: &[Vec<u8>]) -> Result<Options, String> {
    let mut options = Options {
        umask: -1,
        error_port: -1,
        error_token: 0,
        debugger: Vec::new(),
        prefix: None,
        cwd: None,
        root: None,
        expand_path: true,
        program: Vec::new(),
    };
    let mut rest = args;
    while let Some((flag, tail)) = rest.split_first() {
        if !flag.starts_with(b"--") {
            break;
        }
        rest = tail;
        let name = String::from_utf8_lossy(flag).into_owned();
        if flag == b"--" {
            break;
        }
        if flag == b"--no-expand" {
            options.expand_path = false;
            continue;
        }
        let known = [
            "--umask",
            "--error-port",
            "--error-token",
            "--debugger",
            "--prefix",
            "--cwd",
            "--root",
        ];
        if !known.contains(&name.as_str()) {
            return Err(format!("Unknown flag: {name}"));
        }
        let Some((value, tail)) = rest.split_first() else {
            return Err(format!("Missing value for {name} flag."));
        };
        rest = tail;
        let number =
            || parse_c_ll(value).ok_or_else(|| format!("Error parsing value for {name}: stoll"));
        match name.as_str() {
            "--umask" => options.umask = number()?,
            "--error-port" => options.error_port = number()?,
            "--error-token" => options.error_token = number()?,
            "--debugger" => options.debugger.clone_from(value),
            "--prefix" => options.prefix = Some(value.clone()),
            "--cwd" => options.cwd = Some(value.clone()),
            _ => options.root = Some(value.clone()),
        }
    }
    if rest.is_empty() {
        return Err("Missing the program to run.".to_owned());
    }
    options.program = rest.to_vec();
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a(list: &[&str]) -> Vec<Vec<u8>> {
        list.iter().map(|s| s.as_bytes().to_vec()).collect()
    }

    #[test]
    fn stoll() {
        assert_eq!(parse_c_ll(b" 18x"), Some(18));
        assert_eq!(parse_c_ll(b"-5"), Some(-5));
        assert_eq!(parse_c_ll(b"x"), None);
        assert_eq!(parse_c_ll(b"99999999999999999999"), None);
        assert_eq!(parse_c_ll(b"-9223372036854775808"), Some(i64::MIN));
    }

    #[test]
    fn flags_then_program() {
        let o = parse(&a(&[
            "--umask",
            "18",
            "--prefix",
            "/p",
            "--no-expand",
            "--",
            "--x",
            "y",
        ]))
        .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(o.umask, 18);
        assert_eq!(o.prefix.as_deref(), Some(&b"/p"[..]));
        assert!(!o.expand_path);
        assert_eq!(o.program, a(&["--x", "y"]));
        assert_eq!(parse(&a(&["/bin/sh"])).map(|o| o.umask), Ok(-1));
    }

    #[test]
    fn errors() {
        assert!(parse(&a(&["--umask"])).is_err());
        assert!(parse(&a(&["--bogus", "x"])).is_err());
        assert!(parse(&a(&["--umask", "q", "x"])).is_err());
        assert!(parse(&a(&["--no-expand"])).is_err());
    }
}
