//! Id maps for the guest (`loader_idmap.cpp`): small integers for opaque
//! values, the smallest free id reused first. monika keeps its own objects
//! in them; the map never looks at the values.

use std::collections::BTreeSet;

/// An id map. The guest locks it itself (as the C++ map, it has no lock).
#[derive(Debug, Default, Clone)]
pub struct IdMap {
    data: Vec<usize>,
    free: BTreeSet<usize>,
}

impl IdMap {
    /// Files `value` under the smallest free id. `None` only when the ids
    /// run past `i32::MAX`.
    pub fn add(&mut self, value: usize) -> Option<i32> {
        if let Some(id) = self.free.pop_first() {
            *self.data.get_mut(id)? = value;
            return i32::try_from(id).ok();
        }
        let id = i32::try_from(self.data.len()).ok()?;
        self.data.push(value);
        Some(id)
    }

    /// The value under `id`, 0 for a free or unknown id.
    pub fn get(&self, id: i32) -> usize {
        usize::try_from(id)
            .ok()
            .and_then(|id| self.data.get(id))
            .copied()
            .unwrap_or(0)
    }

    /// Frees `id`; an unknown or free id is left alone.
    pub fn remove(&mut self, id: i32) {
        let Ok(id) = usize::try_from(id) else {
            return;
        };
        if id >= self.data.len() || self.free.contains(&id) {
            return;
        }
        if id.checked_add(1) == Some(self.data.len()) {
            self.data.pop();
        } else if let Some(slot) = self.data.get_mut(id) {
            *slot = 0;
            self.free.insert(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smallest_free_id_first() {
        let mut map = IdMap::default();
        assert_eq!(
            [map.add(10), map.add(11), map.add(12)],
            [Some(0), Some(1), Some(2)]
        );
        map.remove(0);
        map.remove(0);
        map.remove(2);
        assert_eq!(map.get(0), 0);
        assert_eq!(map.get(1), 11);
        assert_eq!(map.get(-1), 0);
        assert_eq!(map.add(20), Some(0));
        assert_eq!(map.add(21), Some(2));
        map.remove(99);
        assert_eq!(map.get(2), 21);
    }
}
