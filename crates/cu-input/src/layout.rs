//! Character → keystroke reverse maps for keyboard layouts.

use std::collections::HashMap;

use crate::keycode::{KeyStroke, ModMask, US_ANSI};

/// A reverse map from produced character to the cheapest keystroke producing it.
///
/// ASCII lives in a flat array (one indexed load per lookup); everything else in a hash map.
/// When several keystrokes produce the same character, the first one inserted wins, so build
/// it from the least-modified, main-block keys first.
#[derive(Clone)]
pub struct CharMap {
    ascii: [Option<KeyStroke>; 128],
    other: HashMap<char, KeyStroke>,
}

impl Default for CharMap {
    fn default() -> Self {
        Self { ascii: [None; 128], other: HashMap::new() }
    }
}

impl std::fmt::Debug for CharMap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CharMap").field("len", &self.len()).finish()
    }
}

impl CharMap {
    /// Insert unless `c` is already mapped. Returns whether it was inserted.
    pub fn insert_if_absent(&mut self, c: char, stroke: KeyStroke) -> bool {
        if (c as u32) < 128 {
            let slot = &mut self.ascii[c as usize];
            if slot.is_some() {
                return false;
            }
            *slot = Some(stroke);
            true
        } else {
            match self.other.entry(c) {
                std::collections::hash_map::Entry::Occupied(_) => false,
                std::collections::hash_map::Entry::Vacant(v) => {
                    v.insert(stroke);
                    true
                }
            }
        }
    }

    #[inline]
    pub fn get(&self, c: char) -> Option<KeyStroke> {
        if (c as u32) < 128 {
            self.ascii[c as usize]
        } else {
            self.other.get(&c).copied()
        }
    }

    pub fn len(&self) -> usize {
        self.ascii.iter().filter(|s| s.is_some()).count() + self.other.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The US ANSI layout.
    pub fn us_ansi() -> Self {
        let mut map = CharMap::default();
        for &(c, code, shift) in US_ANSI {
            map.insert_if_absent(c, KeyStroke::new(code, if shift { ModMask::SHIFT } else { ModMask::NONE }));
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keycode::kvk;

    #[test]
    fn first_insert_wins_and_non_ascii_works() {
        let mut m = CharMap::default();
        assert!(m.insert_if_absent('1', KeyStroke::new(kvk::ANSI_1, ModMask::NONE)));
        assert!(!m.insert_if_absent('1', KeyStroke::new(kvk::KEYPAD_1, ModMask::NONE)));
        assert_eq!(m.get('1').unwrap().code, kvk::ANSI_1);
        assert!(m.insert_if_absent('é', KeyStroke::new(kvk::ANSI_2, ModMask::NONE)));
        assert_eq!(m.get('é').unwrap().code, kvk::ANSI_2);
        assert_eq!(m.get('x'), None);
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn us_ansi_map() {
        let m = CharMap::us_ansi();
        assert_eq!(m.len(), US_ANSI.len());
        assert_eq!(m.get('A'), Some(KeyStroke::new(kvk::ANSI_A, ModMask::SHIFT)));
        assert_eq!(m.get(' '), Some(KeyStroke::new(kvk::SPACE, ModMask::NONE)));
    }
}
