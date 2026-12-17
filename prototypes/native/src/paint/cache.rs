use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};

/// Fx-style hash for small integer keys on the paint thread.
#[derive(Default)]
pub(super) struct Fx(u64);

impl Hasher for Fx {
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(byte.into());
        }
    }
    fn write_u8(&mut self, v: u8) {
        self.write_u64(v.into());
    }
    fn write_u16(&mut self, v: u16) {
        self.write_u64(v.into());
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v.into());
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(5) ^ v).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
    fn write_i32(&mut self, v: i32) {
        self.write_u64(v as u32 as u64);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) type Map<K, V> = HashMap<K, V, BuildHasherDefault<Fx>>;

/// Values a cached entry reports for its memory budget.
pub(super) trait Weigh {
    fn bytes(&self) -> usize;
}

/// Two generations of entries. When the young one passes its byte budget it becomes the old
/// one and the previous old generation is dropped, so memory stays under twice the budget
/// while entries still in use move back to the young generation.
pub(super) struct Cache<K, V> {
    young: Map<K, V>,
    old: Map<K, V>,
    bytes: usize,
    budget: usize,
}

impl<K: Hash + Eq + Copy, V: Weigh> Cache<K, V> {
    pub fn new(budget: usize) -> Self {
        Self { young: Map::default(), old: Map::default(), bytes: 0, budget }
    }

    pub fn get(&mut self, key: K, make: impl FnOnce() -> V) -> &V {
        if !self.young.contains_key(&key) {
            let value = self.old.remove(&key).unwrap_or_else(make);
            let bytes = value.bytes() + 64;
            if self.bytes + bytes > self.budget {
                self.old = std::mem::take(&mut self.young);
                self.bytes = 0;
            }
            self.bytes += bytes;
            self.young.insert(key, value);
        }
        &self.young[&key]
    }

    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes + self.old.values().map(|v| v.bytes() + 64).sum::<usize>()
    }
}
