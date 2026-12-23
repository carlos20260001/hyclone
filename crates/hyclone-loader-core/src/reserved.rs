//! Address range reservations (`loader_reservedrange.cpp`), as monika uses
//! them (`monika/linux/mman.cpp`): a reservation is a range of address
//! space held `PROT_NONE`; areas created at exact addresses inside it are
//! recorded as its mappings, and given back to it when unmapped.
//!
//! The C++ table asserted its preconditions (aborting the guest), read
//! past the end of its sets in three places, unmapped only the first
//! mapping a range touched, and its split of a reservation never advanced
//! (an endless loop). Here every query answers for any input; the model is
//! otherwise the C++ one (docs/rust/LOADER.md §5 on the kernel's).

use std::collections::{BTreeMap, BTreeSet};

/// A range: start and end (exclusive).
type Range = (usize, usize);

/// The reservations and their mappings.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Reservations {
    /// Each reservation (by start: start, end) with its mapped ranges.
    ranges: BTreeMap<usize, (usize, BTreeSet<Range>)>,
}

fn end_of(address: usize, size: usize) -> usize {
    address.saturating_add(size)
}

impl Reservations {
    /// No reservation.
    pub const fn new() -> Self {
        Self {
            ranges: BTreeMap::new(),
        }
    }

    /// The reservation that starts at or before `address`.
    fn at_or_before(&self, address: usize) -> Option<(usize, &(usize, BTreeSet<Range>))> {
        self.ranges
            .range(..=address)
            .next_back()
            .map(|(&start, v)| (start, v))
    }

    /// The reservation containing `address` (its start).
    fn containing(&self, address: usize) -> Option<usize> {
        self.at_or_before(address)
            .filter(|(_, (end, _))| address < *end)
            .map(|(start, _)| start)
    }

    /// `register_reserved_range`: a new reservation. One that overlaps an
    /// existing reservation is not recorded (monika checks for collisions
    /// first).
    pub fn register(&mut self, address: usize, size: usize) {
        if size == 0 || self.collides(address, size) {
            return;
        }
        self.ranges
            .insert(address, (end_of(address, size), BTreeSet::new()));
    }

    /// `unregister_reserved_range`: removes `[address, address + size)` from
    /// the reservation containing it, keeping what is left on each side
    /// with its mappings.
    pub fn unregister(&mut self, address: usize, size: usize) {
        if !self.is_in(address, size) {
            return;
        }
        let Some(start) = self.containing(address) else {
            return;
        };
        let Some((end, mappings)) = self.ranges.remove(&start) else {
            return;
        };
        let cut_end = end_of(address, size);
        let clip = |lo: usize, hi: usize| -> BTreeSet<Range> {
            mappings
                .iter()
                .map(|&(a, b)| (a.max(lo), b.min(hi)))
                .filter(|(a, b)| a < b)
                .collect()
        };
        if start < address {
            self.ranges.insert(start, (address, clip(start, address)));
        }
        if cut_end < end {
            self.ranges.insert(cut_end, (end, clip(cut_end, end)));
        }
    }

    /// `map_reserved_range`: records an area mapped inside a reservation,
    /// merged with mappings it touches.
    pub fn map(&mut self, address: usize, size: usize) {
        let Some(start) = self.containing(address) else {
            return;
        };
        let Some((end, mappings)) = self.ranges.get_mut(&start) else {
            return;
        };
        let mut lo = address;
        let mut hi = end_of(address, size).min(*end);
        let touching: Vec<Range> = mappings
            .iter()
            .filter(|&&(a, b)| a <= hi && b >= lo)
            .copied()
            .collect();
        for m in touching {
            mappings.remove(&m);
            lo = lo.min(m.0);
            hi = hi.max(m.1);
        }
        if lo < hi {
            mappings.insert((lo, hi));
        }
    }

    /// `unmap_reserved_range`: gives `[address, address + size)` back to the
    /// reservation (no longer mapped).
    pub fn unmap(&mut self, address: usize, size: usize) {
        let Some(start) = self.containing(address) else {
            return;
        };
        let Some((_, mappings)) = self.ranges.get_mut(&start) else {
            return;
        };
        let cut_end = end_of(address, size);
        let touched: Vec<Range> = mappings
            .iter()
            .filter(|&&(a, b)| a < cut_end && b > address)
            .copied()
            .collect();
        for (a, b) in touched {
            mappings.remove(&(a, b));
            if a < address {
                mappings.insert((a, address));
            }
            if cut_end < b {
                mappings.insert((cut_end, b));
            }
        }
    }

    /// `is_in_reserved_range`: whether the range lies inside one
    /// reservation.
    pub fn is_in(&self, address: usize, size: usize) -> bool {
        self.at_or_before(address)
            .is_some_and(|(_, (end, _))| end_of(address, size) <= *end && address < *end)
    }

    /// `collides_with_reserved_range`: whether the range overlaps any
    /// reservation.
    pub fn collides(&self, address: usize, size: usize) -> bool {
        let end = end_of(address, size);
        self.at_or_before(address)
            .is_some_and(|(_, (e, _))| address < *e)
            || self
                .ranges
                .range(address.saturating_add(1)..)
                .next()
                .is_some_and(|(&s, _)| s < end)
    }

    /// `reserved_range_longest_mappable_from`: how much of at most
    /// `max_size` bytes from `address` is reserved and not mapped.
    pub fn longest_mappable_from(&self, address: usize, max_size: usize) -> usize {
        let Some(start) = self.containing(address) else {
            return 0;
        };
        let Some((end, mappings)) = self.ranges.get(&start) else {
            return 0;
        };
        if mappings.iter().any(|&(a, b)| a <= address && address < b) {
            return 0;
        }
        let limit = mappings
            .iter()
            .map(|&(a, _)| a)
            .find(|&a| a > address)
            .unwrap_or(*end);
        max_size.min(limit.saturating_sub(address))
    }

    /// `next_reserved_range`: the reservation containing `address`, or the
    /// next one after it, as (start, size).
    pub fn next_range(&self, address: usize) -> Option<Range> {
        let found = match self.at_or_before(address) {
            Some((start, (end, _))) if address < *end => Some((start, *end)),
            _ => self
                .ranges
                .range(address..)
                .next()
                .map(|(&s, (e, _))| (s, *e)),
        };
        found.map(|(s, e)| (s, e.saturating_sub(s)))
    }

    /// `next_reserved_range_mapping`: in the reservation containing
    /// `address`, the mapping containing it or the next one, as (start,
    /// size).
    pub fn next_mapping(&self, address: usize) -> Option<Range> {
        let start = self.containing(address)?;
        let (_, mappings) = self.ranges.get(&start)?;
        mappings
            .iter()
            .find(|&&(_, b)| b > address)
            .map(|&(a, b)| (a, b.saturating_sub(a)))
    }

    /// Whether nothing is reserved.
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: usize = 0x1000;

    #[test]
    fn a_reservation_and_its_mappings() {
        let mut r = Reservations::default();
        r.register(10 * P, 10 * P);
        assert!(r.is_in(12 * P, P));
        assert!(!r.is_in(19 * P, 2 * P));
        assert!(r.collides(5 * P, 6 * P));
        assert!(r.collides(10 * P, P));
        assert!(!r.collides(20 * P, P));
        assert!(!r.collides(5 * P, 5 * P));
        assert_eq!(r.longest_mappable_from(12 * P, 100 * P), 8 * P);
        r.map(14 * P, 2 * P);
        r.map(16 * P, P);
        assert_eq!(r.next_mapping(10 * P), Some((14 * P, 3 * P)));
        assert_eq!(r.longest_mappable_from(12 * P, 100 * P), 2 * P);
        assert_eq!(r.longest_mappable_from(15 * P, P), 0);
        r.unmap(15 * P, P);
        assert_eq!(r.next_mapping(15 * P), Some((16 * P, P)));
        assert_eq!(r.next_range(0), Some((10 * P, 10 * P)));
        assert_eq!(r.next_range(15 * P), Some((10 * P, 10 * P)));
        assert_eq!(r.next_range(20 * P), None);
    }

    #[test]
    fn unregistering_the_middle_keeps_both_sides() {
        let mut r = Reservations::default();
        r.register(10 * P, 10 * P);
        r.map(11 * P, 8 * P);
        r.unregister(13 * P, 2 * P);
        assert_eq!(r.next_range(10 * P), Some((10 * P, 3 * P)));
        assert_eq!(r.next_range(14 * P), Some((15 * P, 5 * P)));
        assert_eq!(r.next_mapping(10 * P), Some((11 * P, 2 * P)));
        assert_eq!(r.next_mapping(15 * P), Some((15 * P, 4 * P)));
        r.unregister(10 * P, 3 * P);
        r.unregister(15 * P, 5 * P);
        assert!(r.is_empty());
    }

    #[test]
    fn nothing_panics_at_the_edges() {
        let mut r = Reservations::default();
        r.map(0, 0);
        r.unmap(usize::MAX, 9);
        r.unregister(usize::MAX, usize::MAX);
        r.register(usize::MAX - P, 2 * P);
        assert!(r.is_in(usize::MAX - 1, 1));
        assert_eq!(r.longest_mappable_from(usize::MAX - 1, usize::MAX), 1);
    }
}
