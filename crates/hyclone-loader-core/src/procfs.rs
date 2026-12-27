//! What the loader reads in `/proc`, `/sys` and `/etc`, parsed
//! (`loader_sysinfo.cpp`, `loader_debugger.cpp`, `loader_registration.cpp`,
//! `loader_systemtime.cpp`). Unreadable or odd contents give the C++
//! loader's fallback values, never a panic.

/// Whether `/proc/self/status` names a tracer (`TracerPid` not 0).
pub fn has_tracer(status: &str) -> bool {
    status
        .lines()
        .find_map(|l| l.strip_prefix("TracerPid:"))
        .and_then(|v| v.trim().parse::<i64>().ok())
        .is_some_and(|pid| pid != 0)
}

/// The `n`th whitespace-separated number of `text` (`fin >> value`), or -1.
pub fn nth_number(text: &str, n: usize) -> i64 {
    text.split_whitespace()
        .nth(n)
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1)
}

/// `Cached:` of `/proc/meminfo`, in bytes, or 0.
pub fn cached_memory(meminfo: &str) -> i64 {
    meminfo
        .lines()
        .find_map(|l| l.strip_prefix("Cached:"))
        .and_then(|v| v.split_whitespace().next())
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|kib| kib.checked_mul(1024))
        .unwrap_or(0)
}

/// The user and system times of `/proc/<pid>/stat` (fields 14 and 15), in
/// clock ticks.
pub fn stat_times(stat: &str) -> Option<(u64, u64)> {
    let after = stat.get(stat.rfind(')')?.checked_add(1)?..)?;
    let mut fields = after.split_whitespace().skip(11);
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

/// Clock ticks to microseconds (`bigtime_t`). The C++ loader multiplied by
/// 1000, giving milliseconds.
pub fn ticks_to_us(ticks: u64, per_second: u64) -> i64 {
    if per_second == 0 {
        return 0;
    }
    i64::try_from(
        u128::from(ticks)
            .saturating_mul(1_000_000)
            .checked_div(u128::from(per_second))
            .unwrap_or(0),
    )
    .unwrap_or(i64::MAX)
}

/// A mapped region of runtime_loader in `/proc/self/maps`: start, end,
/// writable. Adjacent lines with the same writability are merged.
pub fn runtime_loader_regions(maps: &str) -> Vec<(usize, usize, bool)> {
    let mut regions: Vec<(usize, usize, bool)> = Vec::new();
    for line in maps.lines() {
        let mut fields = line.split_whitespace();
        let (Some(range), Some(perms)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Some(path) = fields.nth(3) else {
            continue;
        };
        if !path.contains("runtime_loader") {
            continue;
        }
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (
            usize::from_str_radix(start, 16),
            usize::from_str_radix(end, 16),
        ) else {
            continue;
        };
        let writable = perms.contains('w');
        match regions.last_mut() {
            Some(last) if last.1 == start && last.2 == writable => last.1 = end,
            _ => regions.push((start, end, writable)),
        }
    }
    regions
}

/// Whether `[start, start + len)` is covered by mappings listed in
/// `/proc/self/maps` (adjacent ones joined).
pub fn covered(maps: &str, start: usize, len: usize) -> bool {
    let Some(end) = start.checked_add(len).filter(|_| len > 0) else {
        return false;
    };
    let mut ranges: Vec<(usize, usize)> = maps
        .lines()
        .filter_map(|l| l.split_whitespace().next()?.split_once('-'))
        .filter_map(|(a, b)| {
            Some((
                usize::from_str_radix(a, 16).ok()?,
                usize::from_str_radix(b, 16).ok()?,
            ))
        })
        .collect();
    ranges.sort_unstable();
    let mut at = start;
    for (a, b) in ranges {
        if a > at {
            break;
        }
        if b > at {
            at = b;
        }
        if at >= end {
            return true;
        }
    }
    len > 0 && at >= end
}

/// Host page access: `PROT_READ`, `PROT_WRITE`, `PROT_EXEC` (the values
/// Linux uses on every architecture the loader runs on).
const PROT_READ: i32 = 1;
const PROT_WRITE: i32 = 2;
const PROT_EXEC: i32 = 4;

/// The host protection of each mapping of `[start, start + len)` listed in
/// `/proc/self/maps`, cut to the range: start, end and `PROT_*` bits. The
/// parts of the range no mapping holds are left out.
pub fn protections(maps: &str, start: usize, len: usize) -> Vec<(usize, usize, i32)> {
    let Some(end) = start.checked_add(len) else {
        return Vec::new();
    };
    maps.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let (a, b) = fields.next()?.split_once('-')?;
            let perms = fields.next()?.as_bytes();
            let (a, b) = (
                usize::from_str_radix(a, 16).ok()?,
                usize::from_str_radix(b, 16).ok()?,
            );
            let (from, to) = (a.max(start), b.min(end));
            let flag = |i: usize, c: u8, bit: i32| if perms.get(i) == Some(&c) { bit } else { 0 };
            (from < to).then(|| {
                (
                    from,
                    to,
                    flag(0, b'r', PROT_READ) | flag(1, b'w', PROT_WRITE) | flag(2, b'x', PROT_EXEC),
                )
            })
        })
        .collect()
}

/// The zone name from the target of `/etc/localtime`: its last two
/// components (`Europe/Madrid`).
pub fn zone_from_link(link: &[u8]) -> Vec<u8> {
    let link = link.strip_suffix(b"/").unwrap_or(link);
    let mut slashes = link
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, b)| **b == b'/')
        .map(|(i, _)| i);
    let _last = slashes.next();
    match slashes.next() {
        Some(i) => link.get(i.saturating_add(1)..).unwrap_or_default().to_vec(),
        None => link.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parsers() {
        assert!(has_tracer("Name:\tx\nTracerPid:\t42\n"));
        assert!(!has_tracer("TracerPid:\t0\n"));
        assert_eq!(nth_number("32000 1024000000 500 32000\n", 1), 1_024_000_000);
        assert_eq!(nth_number("", 0), -1);
        assert_eq!(
            cached_memory("MemFree: 1 kB\nCached:          2048 kB\nSwapCached: 9 kB\n"),
            2048 * 1024
        );
        let stat = "12 (a b) c) S 1 2 3 4 5 6 7 8 9 10 77 88 0";
        assert_eq!(stat_times(stat), Some((77, 88)));
        assert_eq!(ticks_to_us(150, 100), 1_500_000);
        assert_eq!(
            zone_from_link(b"/usr/share/zoneinfo/Europe/Madrid"),
            b"Europe/Madrid"
        );
        assert_eq!(zone_from_link(b"UTC"), b"UTC");
    }

    #[test]
    fn coverage() {
        let maps = "1000-2000 r--p 0 0:0 1 x\n2000-3000 rw-p 0 0:0 1\n5000-6000 r--p 0 0:0 1\n";
        assert!(covered(maps, 0x1000, 0x2000));
        assert!(covered(maps, 0x1800, 0x100));
        assert!(!covered(maps, 0x2800, 0x1000));
        assert!(!covered(maps, 0x5000, 0));
        assert!(!covered(maps, usize::MAX, 2));
    }

    #[test]
    fn protections_cut_to_the_range() {
        let maps = "1000-2000 r--p 0 0:0 1 x\n2000-3000 rw-p 0 0:0 1\n3000-4000 --xp 0 0:0 1\n\
                    5000-6000 rwxs 0 0:0 1\n";
        assert_eq!(
            protections(maps, 0x1800, 0x2000),
            vec![
                (0x1800, 0x2000, 1),
                (0x2000, 0x3000, 3),
                (0x3000, 0x3800, 4)
            ]
        );
        assert_eq!(protections(maps, 0x4000, 0x2000), vec![(0x5000, 0x6000, 7)]);
        assert_eq!(protections(maps, 0x6000, 0x1000), vec![]);
        assert_eq!(protections(maps, usize::MAX, 2), vec![]);
        assert_eq!(protections("zz-1 rw-p\n1000-x r\n", 0, usize::MAX), vec![]);
    }

    #[test]
    fn regions_merge() {
        let maps = "1000-2000 r--p 0 0:0 1 /x/runtime_loader\n\
                    2000-3000 r-xp 0 0:0 1 /x/runtime_loader\n\
                    3000-4000 rw-p 0 0:0 1 /x/runtime_loader\n\
                    5000-6000 rw-p 0 0:0 1 /x/other\n";
        assert_eq!(
            runtime_loader_regions(maps),
            vec![(0x1000, 0x3000, false), (0x3000, 0x4000, true)]
        );
    }
}
