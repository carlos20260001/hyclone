use std::collections::BTreeMap;

/// Objects by id. Ids start at 1 and grow; a deleted object's id is not
/// reused until the counter wraps, so a stale id fails instead of naming a new
/// object.
#[derive(Debug, Clone)]
pub struct IdTable<T> {
    objects: BTreeMap<i32, T>,
    next: i32,
}

impl<T> Default for IdTable<T> {
    fn default() -> Self {
        Self {
            objects: BTreeMap::new(),
            next: 1,
        }
    }
}

impl<T> IdTable<T> {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `object` under a new id, or `None` if every id is taken.
    pub fn add(&mut self, object: T) -> Option<i32> {
        for _ in 0..=i32::MAX {
            let id = self.next;
            self.next = if self.next == i32::MAX {
                1
            } else {
                self.next + 1
            };
            if let std::collections::btree_map::Entry::Vacant(slot) = self.objects.entry(id) {
                slot.insert(object);
                return Some(id);
            }
        }
        None
    }

    /// The object with `id`.
    #[must_use]
    pub fn get(&self, id: i32) -> Option<&T> {
        self.objects.get(&id)
    }

    /// The object with `id`, to change it.
    #[must_use]
    pub fn get_mut(&mut self, id: i32) -> Option<&mut T> {
        self.objects.get_mut(&id)
    }

    /// Removes and returns the object with `id`.
    pub fn remove(&mut self, id: i32) -> Option<T> {
        self.objects.remove(&id)
    }

    /// The first object with an id greater than `after`, for iteration by
    /// cookie (`get_next_port_info` and the like).
    #[must_use]
    pub fn next_after(&self, after: i32) -> Option<(i32, &T)> {
        self.objects
            .range(after.saturating_add(1)..)
            .next()
            .map(|(id, o)| (*id, o))
    }

    /// Every object, in id order.
    pub fn iter(&self) -> impl Iterator<Item = (i32, &T)> {
        self.objects.iter().map(|(id, o)| (*id, o))
    }

    /// The number of objects.
    #[must_use]
    pub fn len(&self) -> usize {
        self.objects.len()
    }

    /// Whether the table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }
}
