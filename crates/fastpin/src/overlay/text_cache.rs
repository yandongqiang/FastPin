//! Small bounded caches for text work (B11).
//!
//! DirectWrite measurement runs on every keystroke, on every restyle and for
//! every probe of a click-to-place-caret binary search, and each call used to
//! build a factory, a text format and a layout from scratch. `BoundedCache`
//! keeps recent results keyed by everything that decides the layout, so a
//! repeated question (same text, font and wrap width) is answered from memory.
//! Pure and platform independent: the DirectWrite side lives in `text_raster`.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;

/// Texts longer than this (bytes) are measured but never stored: one pasted
/// 64 KiB draft would otherwise pin megabytes in the cache.
pub(crate) const MAX_CACHED_TEXT: usize = 4096;

/// How many measurements are kept per thread.
pub(crate) const MEASURE_CAPACITY: usize = 512;

/// Key of one measurement. Floats are stored as bits (normalized so `-0.0`
/// and `0.0` match) because `f64` is neither `Eq` nor `Hash`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MeasureKey {
    pub text: String,
    pub size: u64,
    pub bold: bool,
    pub wrap: Option<u64>,
    pub family: &'static str,
}

fn bits(v: f64) -> u64 {
    if v == 0.0 {
        0.0f64.to_bits()
    } else {
        v.to_bits()
    }
}

impl MeasureKey {
    /// `None` when the text is too long to be worth caching.
    pub(crate) fn new(
        text: &str,
        size: f64,
        bold: bool,
        wrap: Option<f64>,
        family: &'static str,
    ) -> Option<Self> {
        (text.len() <= MAX_CACHED_TEXT).then(|| Self {
            text: text.to_string(),
            size: bits(size),
            bold,
            wrap: wrap.map(bits),
            family,
        })
    }
}

/// Insertion-ordered map that drops its oldest entry once `capacity` is
/// reached (FIFO; a hit does not refresh the entry, which keeps lookups free
/// of bookkeeping and is good enough for keystroke-sized working sets).
pub(crate) struct BoundedCache<K, V> {
    map: HashMap<K, V>,
    order: VecDeque<K>,
    capacity: usize,
}

impl<K: Clone + Eq + Hash, V: Clone> BoundedCache<K, V> {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            capacity: capacity.max(1),
        }
    }

    pub(crate) fn get(&self, key: &K) -> Option<V> {
        self.map.get(key).cloned()
    }

    pub(crate) fn insert(&mut self, key: K, value: V) {
        if let Some(slot) = self.map.get_mut(&key) {
            *slot = value;
            return;
        }
        while self.map.len() >= self.capacity {
            match self.order.pop_front() {
                Some(old) => {
                    self.map.remove(&old);
                }
                None => break,
            }
        }
        self.order.push_back(key.clone());
        self.map.insert(key, value);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_entry_goes_first_and_size_stays_bounded() {
        let mut c: BoundedCache<u32, u32> = BoundedCache::new(3);
        for k in 0..10 {
            c.insert(k, k * 10);
            assert!(c.len() <= 3);
        }
        assert_eq!(c.get(&6), None);
        assert_eq!(c.get(&7), Some(70));
        assert_eq!(c.get(&9), Some(90));
    }

    #[test]
    fn reinserting_a_key_does_not_grow_the_order_queue() {
        let mut c: BoundedCache<u32, u32> = BoundedCache::new(2);
        for _ in 0..5 {
            c.insert(1, 1);
        }
        c.insert(2, 2);
        assert_eq!(c.get(&1), Some(1));
        assert_eq!(c.get(&2), Some(2));
        assert_eq!(c.order.len(), 2);
    }

    #[test]
    fn key_separates_every_layout_input_and_skips_long_text() {
        let base = MeasureKey::new("abc", 20.0, false, None, "F").unwrap();
        assert_ne!(
            base,
            MeasureKey::new("abd", 20.0, false, None, "F").unwrap()
        );
        assert_ne!(
            base,
            MeasureKey::new("abc", 21.0, false, None, "F").unwrap()
        );
        assert_ne!(base, MeasureKey::new("abc", 20.0, true, None, "F").unwrap());
        assert_ne!(
            base,
            MeasureKey::new("abc", 20.0, false, Some(80.0), "F").unwrap()
        );
        assert_ne!(
            base,
            MeasureKey::new("abc", 20.0, false, None, "G").unwrap()
        );
        assert_eq!(
            MeasureKey::new("x", 20.0, false, Some(0.0), "F"),
            MeasureKey::new("x", 20.0, false, Some(-0.0), "F")
        );
        assert!(
            MeasureKey::new(&"a".repeat(MAX_CACHED_TEXT + 1), 20.0, false, None, "F").is_none()
        );
    }
}
