//! The CPU topology from `/proc/cpuinfo` (`get_cpu_topology_info`,
//! `get_cpu_topology_count`).
//!
//! One root node, then for each logical CPU: its package's node when it is
//! the package's first CPU (by `topology/core_siblings`), a core node and an
//! SMT node, as the C++ loader lists them.

use std::collections::BTreeSet;

/// One topology node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Node {
    /// `B_TOPOLOGY_ROOT`: the platform (`haiku_cpu_platform`).
    Root(u32),
    /// `B_TOPOLOGY_PACKAGE`.
    Package {
        /// `physical id`.
        id: u32,
        /// `haiku_cpu_vendor`.
        vendor: u32,
        /// The L1 cache line size.
        cache_line_size: u32,
    },
    /// `B_TOPOLOGY_CORE`.
    Core {
        /// `processor`.
        id: u32,
        /// The CPU model (`cpuid` leaf 1 on x86).
        model: u32,
        /// `cpu MHz`, in Hz.
        default_frequency: u64,
    },
    /// `B_TOPOLOGY_SMT`.
    Smt(u32),
}

/// What the topology needs besides `/proc/cpuinfo`.
pub trait Cpus {
    /// The bit set of `cpuN/topology/core_siblings`, or `None` when the
    /// file cannot be read.
    fn core_siblings(&self, cpu: u64) -> Option<u64>;
    /// The L1 data cache line size.
    fn cache_line_size(&self, cpu: u64) -> u32;
    /// The model value reported for a core: `cpuid` on x86, else the
    /// `model` line.
    fn model(&self, cpuinfo_model: u64) -> u32;
}

#[derive(Default)]
struct Current {
    index: u64,
    physical: u64,
    frequency: u64,
    model: u64,
    vendor: String,
}

fn key_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.split_once(':')?;
    let value = value.strip_prefix(' ')?;
    Some((key.trim_end(), value.trim_end()))
}

/// The nodes, at most `max` of them, with `platform` for the root. `None`
/// when a CPU's siblings cannot be read (the C++ loader's ENOSYS).
pub fn topology(cpuinfo: &str, platform: u32, cpus: &impl Cpus, max: usize) -> Option<Vec<Node>> {
    let mut nodes = vec![Node::Root(platform)];
    let mut cpu = Current::default();
    for line in cpuinfo.lines() {
        if nodes.len() >= max {
            break;
        }
        if line.is_empty() {
            let siblings = cpus.core_siblings(cpu.index)?;
            let first = u64::from(siblings.trailing_zeros()) == cpu.index;
            let id = u32::try_from(cpu.index).unwrap_or(u32::MAX);
            if first {
                nodes.push(Node::Package {
                    id: u32::try_from(cpu.physical).unwrap_or(u32::MAX),
                    vendor: match cpu.vendor.as_str() {
                        "GenuineIntel" => haiku_abi::haiku_cpu_vendor_B_CPU_VENDOR_INTEL,
                        "AuthenticAMD" => haiku_abi::haiku_cpu_vendor_B_CPU_VENDOR_AMD,
                        _ => haiku_abi::haiku_cpu_vendor_B_CPU_VENDOR_UNKNOWN,
                    },
                    cache_line_size: cpus.cache_line_size(cpu.index),
                });
            }
            nodes.push(Node::Core {
                id,
                model: cpus.model(cpu.model),
                default_frequency: cpu.frequency,
            });
            nodes.push(Node::Smt(id));
            cpu = Current::default();
            continue;
        }
        let Some((key, value)) = key_value(line) else {
            continue;
        };
        match key {
            "processor" => cpu.index = value.parse().unwrap_or(0),
            "vendor_id" => cpu.vendor = value.to_owned(),
            "cpu MHz" => {
                let mhz: f64 = value.parse().unwrap_or(0.0);
                cpu.frequency = format!("{:.0}", (mhz * 1_000_000.0).max(0.0).trunc())
                    .parse()
                    .unwrap_or(0);
            }
            "model" => cpu.model = value.parse().unwrap_or(0),
            "physical id" => cpu.physical = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    nodes.truncate(max);
    Some(nodes)
}

/// The node count `get_cpu_topology_count` reports: one root, two per
/// configured CPU, one per physical package.
pub fn topology_count(cpuinfo: Option<&str>, configured_cpus: i64) -> i64 {
    let Some(cpuinfo) = cpuinfo else {
        return 1;
    };
    let packages: BTreeSet<&str> = cpuinfo
        .lines()
        .filter_map(key_value)
        .filter(|(k, _)| *k == "physical id")
        .map(|(_, v)| v)
        .collect();
    configured_cpus
        .saturating_mul(2)
        .saturating_add(1)
        .saturating_add(i64::try_from(packages.len()).unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Two;
    impl Cpus for Two {
        fn core_siblings(&self, _: u64) -> Option<u64> {
            Some(0b11)
        }
        fn cache_line_size(&self, _: u64) -> u32 {
            64
        }
        fn model(&self, m: u64) -> u32 {
            u32::try_from(m).unwrap_or(0)
        }
    }

    const INFO: &str = "processor\t: 0\nvendor_id\t: GenuineIntel\nmodel\t\t: 7\n\
cpu MHz\t\t: 1000.5\nphysical id\t: 0\n\nprocessor\t: 1\nvendor_id\t: GenuineIntel\n\
model\t\t: 7\ncpu MHz\t\t: 1000.5\nphysical id\t: 0\n\n";

    #[test]
    fn nodes_in_the_c_order() {
        let nodes = topology(INFO, 2, &Two, 100).unwrap_or_default();
        assert_eq!(
            nodes,
            vec![
                Node::Root(2),
                Node::Package {
                    id: 0,
                    vendor: 4,
                    cache_line_size: 64
                },
                Node::Core {
                    id: 0,
                    model: 7,
                    default_frequency: 1_000_500_000
                },
                Node::Smt(0),
                Node::Core {
                    id: 1,
                    model: 7,
                    default_frequency: 1_000_500_000
                },
                Node::Smt(1),
            ]
        );
        assert_eq!(topology(INFO, 2, &Two, 2).map(|n| n.len()), Some(2));
        assert_eq!(topology_count(Some(INFO), 2), 6);
        assert_eq!(topology_count(None, 2), 1);
    }
}
