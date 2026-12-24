//! Address range reservations, as the system's kernel keeps them
//! (`vm/VMUserAddressSpace.cpp`), for monika's area calls
//! (`monika/linux/mman.cpp`). A reservation is a range of address space
//! held `PROT_NONE` on the host. An area created inside one takes its space
//! out of it (`_InsertAreaIntoReservedRegion`: the reservation shrinks or is
//! split, and is gone when the area covers it); an area that grows takes
//! the space of the reservations that follow it, and one that shrinks gives
//! its tail back to the reservation right after it, at most down to that
//! reservation's first base (`ResizeArea`); removing a range removes only
//! the whole reservations inside it and never touches an area
//! (`UnreserveAddressRange`). A deleted or unmapped area's space is free, as
//! in the kernel (`vm.cpp:delete_area` removes the area only).
//!
//! The table knows only reservations; areas are the server's. The C++ table
//! (`loader_reservedrange.cpp`) kept one range per reservation with the
//! areas inside it as its "mappings", which is not the kernel's model
//! (docs/goals/specs/C3-parity-quirks.md, `resize_area_tests`,
//! `unreserve_area_tests`).

use std::collections::BTreeMap;

/// A range: start and size.
type Range = (usize, usize);

/// One reservation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reservation {
    /// The end (exclusive).
    end: usize,
    /// Where the reservation first began: it never grows back below this
    /// (the kernel keeps it in the reserved area's `cache_offset`).
    first_base: usize,
}

/// The reservations, by start.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Reservations {
    ranges: BTreeMap<usize, Reservation>,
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

    /// The reservation containing `address`.
    fn containing(&self, address: usize) -> Option<(usize, Reservation)> {
        self.ranges
            .range(..=address)
            .next_back()
            .map(|(&start, &r)| (start, r))
            .filter(|(_, r)| address < r.end)
    }

    /// `register_reserved_range` (`ReserveAddressRange`): a new
    /// reservation, its first base its start. One that overlaps an existing
    /// reservation is not recorded (monika refuses those first).
    pub fn register(&mut self, address: usize, size: usize) {
        if size == 0 || self.collides(address, size) {
            return;
        }
        self.ranges.insert(
            address,
            Reservation {
                end: end_of(address, size),
                first_base: address,
            },
        );
    }

    /// `unregister_reserved_range` (`UnreserveAddressRange`): removes every
    /// reservation that lies wholly inside `[address, address + size)`. A
    /// reservation the range covers only in part stays as it is, and so
    /// does everything else in the range.
    ///
    /// The kernel walks the entries from the first that starts at or after
    /// `address` while they end inside the range; an entry that ends past
    /// it ends the walk, and every later one starts after it, so this is
    /// the same set.
    pub fn unregister(&mut self, address: usize, size: usize) {
        let end = end_of(address, size);
        let inside: Vec<usize> = self
            .ranges
            .range(address..end)
            .filter(|(_, r)| r.end <= end)
            .map(|(&start, _)| start)
            .collect();
        for start in inside {
            self.ranges.remove(&start);
        }
    }

    /// `map_reserved_range`: an area now holds `[address, address + size)`
    /// (created there, or grown over it). Each reservation it overlaps
    /// loses that part: it shrinks, is split in two or is removed, and what
    /// is left keeps its first base (`_InsertAreaIntoReservedRegion`, and
    /// `ResizeArea`'s `ShrinkAreaHead` for a growing area).
    pub fn map(&mut self, address: usize, size: usize) {
        let end = end_of(address, size);
        if address >= end {
            return;
        }
        // The reservation that began before the range and reaches into it,
        // then those that start inside it.
        let before = self.containing(address).filter(|&(s, _)| s < address);
        let touched: Vec<(usize, Reservation)> = before
            .into_iter()
            .chain(self.ranges.range(address..end).map(|(&s, &r)| (s, r)))
            .collect();
        for (start, r) in touched {
            self.ranges.remove(&start);
            if start < address {
                self.ranges.insert(
                    start,
                    Reservation {
                        end: address,
                        first_base: r.first_base,
                    },
                );
            }
            if end < r.end {
                self.ranges.insert(
                    end,
                    Reservation {
                        end: r.end,
                        first_base: r.first_base,
                    },
                );
            }
        }
    }

    /// `unmap_reserved_range`: an area shrank, giving up
    /// `[address, address + size)`, its old tail. The reservation that
    /// starts right after it, if any, grows back over the tail, at most down
    /// to its first base (`ResizeArea`: "expand reserved area (at most to
    /// its original size)"); the rest of the tail is free. Returns where the
    /// reserved part of the tail now begins (`address + size` when none of
    /// it is), so the caller knows which part to hold `PROT_NONE` and which
    /// to unmap.
    pub fn give_back(&mut self, address: usize, size: usize) -> usize {
        let old_end = end_of(address, size);
        let Some(r) = self.ranges.get(&old_end).copied() else {
            return old_end;
        };
        // Nothing reserved lies inside the tail (the area held it), so the
        // first base is the only bound.
        let new_start = address.max(r.first_base).min(old_end);
        if new_start < old_end {
            self.ranges.remove(&old_end);
            self.ranges.insert(new_start, r);
        }
        new_start
    }

    /// `is_in_reserved_range`: whether the range lies inside one
    /// reservation.
    pub fn is_in(&self, address: usize, size: usize) -> bool {
        self.containing(address)
            .is_some_and(|(_, r)| end_of(address, size) <= r.end)
    }

    /// `collides_with_reserved_range`: whether the range overlaps any
    /// reservation.
    pub fn collides(&self, address: usize, size: usize) -> bool {
        let end = end_of(address, size);
        self.containing(address).is_some()
            || self
                .ranges
                .range(address.saturating_add(1)..)
                .next()
                .is_some_and(|(&s, _)| s < end)
    }

    /// `reserved_range_longest_mappable_from`: how much of at most
    /// `max_size` bytes from `address` is reserved, in the reservation
    /// containing it.
    pub fn longest_mappable_from(&self, address: usize, max_size: usize) -> usize {
        self.containing(address)
            .map_or(0, |(_, r)| max_size.min(r.end.saturating_sub(address)))
    }

    /// `next_reserved_range`: the reservation containing `address`, or the
    /// next one after it, as (start, size).
    pub fn next_range(&self, address: usize) -> Option<Range> {
        self.containing(address)
            .or_else(|| self.ranges.range(address..).next().map(|(&s, &r)| (s, r)))
            .map(|(s, r)| (s, r.end.saturating_sub(s)))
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

    /// The ranges, as (start, size), in order.
    fn all(r: &Reservations) -> Vec<Range> {
        r.ranges
            .iter()
            .map(|(&s, v)| (s, v.end.saturating_sub(s)))
            .collect()
    }

    #[test]
    fn an_area_takes_its_space_out() {
        let mut r = Reservations::default();
        r.register(10 * P, 10 * P);
        assert!(r.is_in(12 * P, P));
        assert!(!r.is_in(19 * P, 2 * P));
        assert!(r.collides(5 * P, 6 * P));
        assert!(r.collides(10 * P, P));
        assert!(!r.collides(20 * P, P));
        assert!(!r.collides(5 * P, 5 * P));
        assert_eq!(r.longest_mappable_from(12 * P, 100 * P), 8 * P);
        // At the start, in the middle (a split), at the end, all of it.
        r.map(10 * P, P);
        assert_eq!(all(&r), [(11 * P, 9 * P)]);
        r.map(14 * P, 2 * P);
        assert_eq!(all(&r), [(11 * P, 3 * P), (16 * P, 4 * P)]);
        assert!(!r.is_in(13 * P, 2 * P));
        assert_eq!(r.longest_mappable_from(12 * P, 100 * P), 2 * P);
        assert_eq!(r.longest_mappable_from(15 * P, P), 0);
        r.map(19 * P, P);
        assert_eq!(all(&r), [(11 * P, 3 * P), (16 * P, 3 * P)]);
        r.map(16 * P, 3 * P);
        assert_eq!(all(&r), [(11 * P, 3 * P)]);
        assert_eq!(r.next_range(0), Some((11 * P, 3 * P)));
        assert_eq!(r.next_range(12 * P), Some((11 * P, 3 * P)));
        assert_eq!(r.next_range(14 * P), None);
    }

    /// `resize_area_tests.cpp`, `reservation_follows_resize_test`, at the
    /// table: the reservation follows the area as it grows and shrinks.
    #[test]
    fn the_reservation_follows_a_resize() {
        let mut r = Reservations::default();
        let base = 100 * P;
        r.register(base, 256 * P);
        r.map(base, P); // create_area at its start
        r.map(base + P, P); // resize_area to two pages
        assert!(r.collides(base + 2 * P, P));
        assert_eq!(all(&r), [(base + 2 * P, 254 * P)]);
        // Back to one page: the reservation grows back over the tail.
        assert_eq!(r.give_back(base + P, P), base + P);
        assert!(r.collides(base + P, P));
        assert!(r.collides(base + 255 * P, P));
        assert!(!r.collides(base + 256 * P, P));
        // delete_area, then unreserve the whole first range.
        r.unregister(base, 256 * P);
        assert!(r.is_empty());
    }

    #[test]
    fn a_tail_is_given_back_only_down_to_the_first_base() {
        let mut r = Reservations::default();
        r.register(10 * P, 4 * P);
        // An area before the reservation (not in it) grows into it, then
        // shrinks below the reservation's first base.
        r.map(10 * P, 2 * P);
        assert_eq!(r.give_back(8 * P, 4 * P), 10 * P);
        assert_eq!(all(&r), [(10 * P, 4 * P)]);
        // Nothing starts right after the tail: nothing is given back.
        assert_eq!(r.give_back(20 * P, P), 21 * P);
        assert_eq!(all(&r), [(10 * P, 4 * P)]);
    }

    /// `resize_area_tests.cpp`, `resize_past_reservation_test`.
    #[test]
    fn an_area_grows_past_reservations() {
        let mut r = Reservations::default();
        let base = 100 * P;
        r.register(base, 8 * P);
        // Only whole reservations inside the range go.
        r.unregister(base + 4 * P, 4 * P);
        assert_eq!(all(&r), [(base, 8 * P)]);
        r.map(base, P);
        r.map(base + P, 7 * P); // grows over all of it
        assert!(r.is_empty());
        // Shrinks to four pages: nothing after it to give back to.
        assert_eq!(r.give_back(base + 4 * P, 4 * P), base + 8 * P);
        r.register(base + 5 * P, P);
        r.register(base + 6 * P, P);
        r.map(base + 4 * P, 4 * P); // past both
        assert!(r.is_empty());
    }

    /// `unreserve_area_tests.cpp`, at the table.
    #[test]
    fn unreserving_leaves_areas_and_partial_reservations() {
        let mut r = Reservations::default();
        let base = 100 * P;
        // live_middle: both sides go, the area stays.
        r.register(base, 12 * P);
        r.map(base + 4 * P, 4 * P);
        assert_eq!(all(&r), [(base, 4 * P), (base + 8 * P, 4 * P)]);
        r.unregister(base, 12 * P);
        assert!(r.is_empty());
        // boundaries: a reservation covered only in part stays.
        r.register(base, 12 * P);
        r.map(base + 4 * P, 4 * P);
        r.unregister(base + P, 2 * P);
        assert_eq!(all(&r), [(base, 4 * P), (base + 8 * P, 4 * P)]);
        r.unregister(base, 4 * P);
        assert_eq!(all(&r), [(base + 8 * P, 4 * P)]);
        r.unregister(base, 12 * P);
        assert!(r.is_empty());
        // adjacent: three exact reservations go together.
        for i in 0..3 {
            r.register(base + i * 4 * P, 4 * P);
        }
        assert_eq!(all(&r).len(), 3);
        r.unregister(base, 12 * P);
        assert!(r.is_empty());
        // A split keeps the first base on both sides: the right part grows
        // back over a shrinking area down to the left part's first base.
        r.register(base, 12 * P);
        r.map(base + 4 * P, 4 * P);
        assert_eq!(r.give_back(base + 6 * P, 2 * P), base + 6 * P);
        assert_eq!(all(&r), [(base, 4 * P), (base + 6 * P, 6 * P)]);
    }

    /// The old `unregistering_the_middle_keeps_both_sides` expected the
    /// middle of a reservation to be cut out. The kernel removes only
    /// whole reservations inside the range (`vm/VMUserAddressSpace.cpp:
    /// UnreserveAddressRange`, called by `vm/vm.cpp:
    /// vm_unreserve_address_range`): the reservation stays whole, and
    /// `next_reserved_range` answers as before the call.
    #[test]
    fn unregistering_the_middle_keeps_the_reservation_whole() {
        let mut r = Reservations::default();
        r.register(10 * P, 10 * P);
        r.unregister(13 * P, 2 * P);
        assert_eq!(r.next_range(0), Some((10 * P, 10 * P)));
        assert_eq!(r.next_range(10 * P), Some((10 * P, 10 * P)));
        assert_eq!(r.next_range(15 * P), Some((10 * P, 10 * P)));
        assert_eq!(r.next_range(20 * P), None);
        assert!(r.collides(13 * P, 2 * P));
        r.unregister(10 * P, 10 * P);
        assert!(r.is_empty());
    }

    #[test]
    fn overlapping_registrations_are_not_recorded() {
        let mut r = Reservations::default();
        r.register(10 * P, 4 * P);
        r.register(12 * P, 4 * P);
        r.register(8 * P, 4 * P);
        r.register(10 * P, 0);
        assert_eq!(all(&r), [(10 * P, 4 * P)]);
    }

    #[test]
    fn nothing_panics_at_the_edges() {
        let mut r = Reservations::default();
        r.map(0, 0);
        r.map(usize::MAX, 9);
        assert_eq!(r.give_back(usize::MAX, 9), usize::MAX);
        r.unregister(usize::MAX, usize::MAX);
        r.register(usize::MAX - P, 2 * P);
        assert!(r.is_in(usize::MAX - 1, 1));
        assert_eq!(r.longest_mappable_from(usize::MAX - 1, usize::MAX), 1);
        r.map(usize::MAX - 1, 5);
        assert_eq!(all(&r), [(usize::MAX - P, P - 1)]);
        r.unregister(0, usize::MAX);
        assert!(r.is_empty());
    }
}
