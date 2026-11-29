//! A bounded, generation-tagged, LRU-evicting registry of element handles.
//!
//! Generic over the handle so the bookkeeping is testable without the OS; on macOS the handle is
//! a retained `AXUIElementRef` whose `Eq`/`Hash` are `CFEqual`/`CFHash`, so the same UI element
//! always interns to the same slot and therefore keeps the same id across snapshots.

use std::collections::HashMap;
use std::hash::Hash;

const NIL: u32 = u32::MAX;

struct Entry<H> {
    handle: Option<H>,
    generation: u32,
    /// Towards more recently used.
    prev: u32,
    /// Towards less recently used.
    next: u32,
}

/// Maps `(slot, generation)` pairs to handles, keeping at most `capacity` of them alive.
pub struct Registry<H> {
    entries: Vec<Entry<H>>,
    index: HashMap<H, u32>,
    free: Vec<u32>,
    head: u32,
    tail: u32,
    capacity: usize,
    base_generation: u32,
}

impl<H: Clone + Eq + Hash> Registry<H> {
    /// `capacity` is clamped to at least 1. `base_generation` seeds every slot's generation;
    /// pass something unpredictable so ids minted by an earlier process do not resolve here.
    pub fn new(capacity: usize, base_generation: u32) -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
            free: Vec::new(),
            head: NIL,
            tail: NIL,
            capacity: capacity.clamp(1, (NIL - 1) as usize),
            base_generation,
        }
    }

    pub fn len(&self) -> usize {
        self.index.len()
    }

    pub fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    fn unlink(&mut self, slot: u32) {
        let (prev, next) = {
            let e = &self.entries[slot as usize];
            (e.prev, e.next)
        };
        match prev {
            NIL => self.head = next,
            p => self.entries[p as usize].next = next,
        }
        match next {
            NIL => self.tail = prev,
            n => self.entries[n as usize].prev = prev,
        }
    }

    fn push_front(&mut self, slot: u32) {
        let old = self.head;
        {
            let e = &mut self.entries[slot as usize];
            e.prev = NIL;
            e.next = old;
        }
        match old {
            NIL => self.tail = slot,
            o => self.entries[o as usize].prev = slot,
        }
        self.head = slot;
    }

    fn touch(&mut self, slot: u32) {
        if self.head != slot {
            self.unlink(slot);
            self.push_front(slot);
        }
    }

    /// Return the `(slot, generation)` for `handle`, registering it (and evicting the least
    /// recently used entry if full) when it is not already known. Marks it most recently used.
    pub fn intern(&mut self, handle: &H) -> (u32, u32) {
        if let Some(&slot) = self.index.get(handle) {
            self.touch(slot);
            return (slot, self.entries[slot as usize].generation);
        }
        let slot = if self.index.len() >= self.capacity {
            let victim = self.tail;
            self.unlink(victim);
            let e = &mut self.entries[victim as usize];
            if let Some(old) = e.handle.take() {
                self.index.remove(&old);
            }
            e.generation = e.generation.wrapping_add(1);
            victim
        } else if let Some(slot) = self.free.pop() {
            slot
        } else {
            self.entries.push(Entry { handle: None, generation: self.base_generation, prev: NIL, next: NIL });
            (self.entries.len() - 1) as u32
        };
        self.entries[slot as usize].handle = Some(handle.clone());
        self.index.insert(handle.clone(), slot);
        self.push_front(slot);
        (slot, self.entries[slot as usize].generation)
    }

    /// Look up a handle; `None` if the slot was never used, was evicted, or was reused since
    /// (generation mismatch). Marks the entry most recently used.
    pub fn get(&mut self, slot: u32, generation: u32) -> Option<H> {
        let e = self.entries.get(slot as usize)?;
        if e.generation != generation || e.handle.is_none() {
            return None;
        }
        self.touch(slot);
        self.entries[slot as usize].handle.clone()
    }

    /// Forget one entry (for example once its element is known to be dead).
    pub fn remove(&mut self, slot: u32, generation: u32) -> bool {
        let Some(e) = self.entries.get_mut(slot as usize) else { return false };
        if e.generation != generation {
            return false;
        }
        let Some(old) = e.handle.take() else { return false };
        e.generation = e.generation.wrapping_add(1);
        self.index.remove(&old);
        self.unlink(slot);
        self.free.push(slot);
        true
    }

    /// Forget every entry for which `keep` returns false.
    pub fn retain(&mut self, mut keep: impl FnMut(&H) -> bool) {
        let doomed: Vec<(u32, u32)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.handle.as_ref().is_some_and(|h| !keep(h)))
            .map(|(i, e)| (i as u32, e.generation))
            .collect();
        for (slot, generation) in doomed {
            self.remove(slot, generation);
        }
    }

    /// Forget everything. Outstanding ids stop resolving through the registry.
    pub fn clear(&mut self) {
        self.retain(|_| false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_is_stable_and_deduplicated() {
        let mut r = Registry::new(8, 100);
        let a = r.intern(&"a");
        let b = r.intern(&"b");
        assert_ne!(a.0, b.0);
        assert_eq!(a.1, 100);
        assert_eq!(r.intern(&"a"), a);
        assert_eq!(r.len(), 2);
        assert_eq!(r.get(a.0, a.1), Some("a"));
        assert_eq!(r.get(a.0, a.1 + 1), None);
        assert_eq!(r.get(99, 100), None);
    }

    #[test]
    fn evicts_least_recently_used_and_bumps_generation() {
        let mut r = Registry::new(3, 0);
        let a = r.intern(&1);
        let b = r.intern(&2);
        let c = r.intern(&3);
        // Touch 1 through get and 2 through intern: 3 becomes the oldest.
        assert_eq!(r.get(a.0, a.1), Some(1));
        assert_eq!(r.intern(&2), b);
        let d = r.intern(&4);
        assert_eq!(r.len(), 3);
        assert_eq!(d.0, c.0, "the evicted slot is reused");
        assert_eq!(d.1, c.1 + 1, "with a new generation");
        assert_eq!(r.get(c.0, c.1), None, "the old id no longer resolves");
        assert_eq!(r.get(d.0, d.1), Some(4));
        assert_eq!(r.get(a.0, a.1), Some(1));
        assert_eq!(r.get(b.0, b.1), Some(2));
        // A re-interned evicted handle gets a fresh identity.
        let c2 = r.intern(&3);
        assert_ne!(c2, c);
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn stays_bounded_under_churn() {
        let mut r = Registry::new(16, 7);
        let mut ids = Vec::new();
        for i in 0..1000u32 {
            ids.push((i, r.intern(&i)));
            assert!(r.len() <= 16);
        }
        let alive = ids.iter().filter(|(_, (s, g))| r.get(*s, *g).is_some()).count();
        assert_eq!(alive, 16);
        for (i, (s, g)) in &ids[1000 - 16..] {
            assert_eq!(r.get(*s, *g), Some(*i));
        }
    }

    #[test]
    fn remove_retain_clear() {
        let mut r = Registry::new(4, 0);
        let a = r.intern(&10);
        let b = r.intern(&20);
        let c = r.intern(&31);
        assert!(r.remove(a.0, a.1));
        assert!(!r.remove(a.0, a.1));
        assert_eq!(r.get(a.0, a.1), None);
        r.retain(|h| h % 2 == 0);
        assert_eq!(r.get(c.0, c.1), None);
        assert_eq!(r.get(b.0, b.1), Some(20));
        // Freed slots are reused with a generation that differs from the removed id's.
        let d = r.intern(&40);
        let e = r.intern(&50);
        for id in [d, e] {
            assert!(id != a && id != c);
        }
        assert_eq!(r.len(), 3);
        r.clear();
        assert!(r.is_empty());
        assert_eq!(r.get(b.0, b.1), None);
        assert_eq!(r.intern(&1).1, r.intern(&1).1);
    }

    #[test]
    fn capacity_one_works() {
        let mut r = Registry::new(0, 0);
        assert_eq!(r.capacity(), 1);
        let a = r.intern(&'a');
        let b = r.intern(&'b');
        assert_eq!(r.get(a.0, a.1), None);
        assert_eq!(r.get(b.0, b.1), Some('b'));
    }
}
