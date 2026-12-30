use crate::{search::MATE_BOUND, types::Move};
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};

pub const DEFAULT_MB: usize = 64;
pub const MAX_MB: usize = 1024;
const BUCKET_SIZE: usize = 4;
const HASHFULL_SAMPLE_BUCKETS: usize = 250; // 1000 slots

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Bound {
    Exact = 1,
    LowerBound = 2,
    UpperBound = 3,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    pub best: Move,
    score: i16,
    pub depth: u8,
    pub bound: Bound,
    pub generation: u8,
}

struct AtomicEntry {
    key: AtomicU64,
    data: AtomicU64,
}

impl AtomicEntry {
    const fn empty() -> Self {
        Self {
            key: AtomicU64::new(0),
            data: AtomicU64::new(0),
        }
    }
}

#[repr(align(64))]
struct Bucket([AtomicEntry; BUCKET_SIZE]);

impl Bucket {
    const fn empty() -> Self {
        Self([
            AtomicEntry::empty(),
            AtomicEntry::empty(),
            AtomicEntry::empty(),
            AtomicEntry::empty(),
        ])
    }
}

const _: () = assert!(size_of::<AtomicEntry>() == 16);
const _: () = assert!(size_of::<Bucket>() == 64);

fn adjust_mate(score: i32, offset: i32) -> i32 {
    if score.abs() >= MATE_BOUND {
        score + score.signum() * offset
    } else {
        score
    }
}

#[inline]
fn pack(best: Move, score: i16, depth: u8, bound: Bound, generation: u8) -> u64 {
    // Bound occupies bits 40..42 with values 1..=3, so data == 0 unambiguously marks empty.
    u64::from(best.raw())
        | (u64::from(score as u16) << 16)
        | (u64::from(depth) << 32)
        | (u64::from(bound as u8) << 40)
        | (u64::from(generation) << 42)
}

#[inline]
fn unpack(data: u64) -> Option<Entry> {
    let bound = match (data >> 40) & 3 {
        1 => Bound::Exact,
        2 => Bound::LowerBound,
        3 => Bound::UpperBound,
        _ => return None,
    };
    Some(Entry {
        best: Move::from_raw(data as u16),
        score: (data >> 16) as u16 as i16,
        depth: (data >> 32) as u8,
        bound,
        generation: (data >> 42) as u8,
    })
}

#[inline]
fn unpack_generation(data: u64) -> u8 {
    (data >> 42) as u8
}

impl Entry {
    pub fn score(self, ply: usize) -> i32 {
        adjust_mate(self.score as i32, -(ply as i32))
    }

    pub fn cutoff(self, depth: u8, ply: usize, alpha: i32, beta: i32) -> Option<i32> {
        if self.depth < depth {
            return None;
        }
        let score = self.score(ply);
        match self.bound {
            Bound::Exact => Some(score),
            Bound::LowerBound if score >= beta => Some(score),
            Bound::UpperBound if score <= alpha => Some(score),
            _ => None,
        }
    }
}

pub struct Table {
    buckets: Box<[Bucket]>,
    generation: AtomicU8,
}

impl Table {
    pub fn new(mb: usize) -> Self {
        let len = (mb.clamp(1, MAX_MB) * 1024 * 1024 / size_of::<Bucket>()).max(1);
        let buckets = (0..len)
            .map(|_| Bucket::empty())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            buckets,
            generation: AtomicU8::new(0),
        }
    }

    pub fn new_search(&self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    pub fn clear(&self) {
        for bucket in &*self.buckets {
            for slot in &bucket.0 {
                slot.key.store(0, Ordering::Relaxed);
                slot.data.store(0, Ordering::Relaxed);
            }
        }
        self.generation.store(0, Ordering::Relaxed);
    }

    pub fn hashfull(&self) -> usize {
        let cur_gen = self.generation.load(Ordering::Relaxed);
        let sample_buckets = self.buckets.len().min(HASHFULL_SAMPLE_BUCKETS);
        let mut used = 0usize;
        for bucket in &self.buckets[..sample_buckets] {
            for slot in &bucket.0 {
                let data = slot.data.load(Ordering::Relaxed);
                if data != 0 && unpack_generation(data) == cur_gen {
                    used += 1;
                }
            }
        }
        used * 1000 / (sample_buckets * BUCKET_SIZE)
    }

    pub fn megabytes(&self) -> usize {
        size_of_val(&*self.buckets) / (1024 * 1024)
    }

    #[inline]
    fn index(&self, key: u64) -> usize {
        ((key as u128 * self.buckets.len() as u128) >> 64) as usize
    }

    pub fn probe(&self, key: u64) -> Option<Entry> {
        let bucket = &self.buckets[self.index(key)];
        for slot in &bucket.0 {
            let data = slot.data.load(Ordering::Relaxed);
            if data == 0 {
                continue;
            }
            let stored_key = slot.key.load(Ordering::Relaxed);
            if (stored_key ^ data) == key {
                return unpack(data);
            }
        }
        None
    }

    pub fn store(&self, key: u64, best: Move, score: i32, depth: u8, bound: Bound, ply: usize) {
        let cur_gen = self.generation.load(Ordering::Relaxed);
        let packed_score =
            adjust_mate(score, ply as i32).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let bucket = &self.buckets[self.index(key)];
        let mut empty_idx = None;
        let mut victim_idx = 0;
        let mut victim_priority = i32::MAX;

        for (i, slot) in bucket.0.iter().enumerate() {
            let data = slot.data.load(Ordering::Relaxed);
            if data == 0 {
                if empty_idx.is_none() {
                    empty_idx = Some(i);
                }
                continue;
            }
            let stored_key = slot.key.load(Ordering::Relaxed);
            if (stored_key ^ data) == key
                && let Some(old) = unpack(data)
            {
                let age = cur_gen.wrapping_sub(old.generation);
                let effective_old = i32::from(old.depth) - 2 * i32::from(age.min(16))
                    + i32::from(old.bound == Bound::Exact) * 2;
                let effective_new = i32::from(depth) + i32::from(bound == Bound::Exact) * 2;
                if effective_new + 2 < effective_old {
                    return;
                }
                let save_best = if best == Move::EMPTY { old.best } else { best };
                let new_data = pack(save_best, packed_score, depth, bound, cur_gen);
                slot.key.store(key ^ new_data, Ordering::Relaxed);
                slot.data.store(new_data, Ordering::Relaxed);
                return;
            }
            if let Some(old) = unpack(data) {
                let age = cur_gen.wrapping_sub(old.generation);
                let priority = i32::from(old.depth) - 4 * i32::from(age.min(16))
                    + i32::from(old.bound == Bound::Exact) * 2;
                if priority < victim_priority {
                    victim_priority = priority;
                    victim_idx = i;
                }
            } else {
                empty_idx = Some(i);
            }
        }

        let target = if let Some(idx) = empty_idx {
            idx
        } else if depth == 0 && victim_priority > 0 {
            return;
        } else {
            victim_idx
        };

        let new_data = pack(best, packed_score, depth, bound, cur_gen);
        bucket.0[target]
            .key
            .store(key ^ new_data, Ordering::Relaxed);
        bucket.0[target].data.store(new_data, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Square;
    const M: Move = Move::new(Square::new(1), Square::new(18), 0);
    const M2: Move = Move::new(Square::new(6), Square::new(21), Move::CAPTURE);

    #[test]
    fn pack_unpack_round_trip() {
        for bound in [Bound::Exact, Bound::LowerBound, Bound::UpperBound] {
            for score in [0, -1234, 29990, -29990, i16::MIN, i16::MAX] {
                for generation in [0, 1, 127, 255] {
                    let data = pack(M2, score, 63, bound, generation);
                    assert_ne!(data, 0);
                    let e = unpack(data).unwrap();
                    assert_eq!(e.best, M2);
                    assert_eq!(e.score, score);
                    assert_eq!(e.depth, 63);
                    assert_eq!(e.bound, bound);
                    assert_eq!(e.generation, generation);
                }
            }
        }
        // Even a zero key with zero fields must be distinguishable from empty.
        let t = Table::new(1);
        t.store(0, Move::EMPTY, 0, 0, Bound::Exact, 0);
        let e = t.probe(0).unwrap();
        assert_eq!(e.best, Move::EMPTY);
        assert_eq!(e.score, 0);
        assert_eq!(e.depth, 0);
        assert_eq!(e.bound, Bound::Exact);
    }

    #[test]
    fn bounds_collision_and_reset() {
        let t = Table::new(1);
        t.store(0, M, 70, 6, Bound::LowerBound, 3);
        let e = t.probe(0).unwrap();
        assert_eq!(e.best, M);
        assert_eq!(e.cutoff(6, 0, 0, 70), Some(70));
        assert_eq!(e.cutoff(7, 0, 0, 70), None);
        assert_eq!(e.cutoff(6, 0, 0, 71), None);
        // Same bucket (keys 0..3 all map to bucket 0) holds all 4 without evicting key 0.
        for k in 1..4u64 {
            t.store(k, M2, -(k as i32 * 10), 5, Bound::UpperBound, 0);
        }
        assert!(t.probe(0).is_some());
        assert_eq!(t.probe(1).unwrap().cutoff(4, 2, -5, 30), Some(-10));
        assert_eq!(t.probe(3).unwrap().best, M2);
        // Sampled hashfull reflects bucket 0..250 entries.
        let mut inserted = 0;
        for b in 0..HASHFULL_SAMPLE_BUCKETS {
            let key = ((b as u64) << 48).wrapping_add(1 << 40);
            if t.index(key) < HASHFULL_SAMPLE_BUCKETS {
                t.store(key, M, 0, 2, Bound::Exact, 0);
                inserted += 1;
            }
        }
        assert!(inserted > 0 && t.hashfull() > 0);
        t.clear();
        assert_eq!(t.hashfull(), 0);
        assert!(t.probe(0).is_none());
    }

    #[test]
    fn protect_deep_entry_after_new_search() {
        let t = Table::new(1);
        t.store(0, M, 22, 14, Bound::LowerBound, 0);
        t.new_search();
        // Same-key depth=0 must not clobber depth=14 even after new_search().
        t.store(0, M2, -5, 0, Bound::UpperBound, 0);
        let e = t.probe(0).unwrap();
        assert_eq!(e.depth, 14);
        assert_eq!(e.best, M);
        // Fill remaining 3 slots in bucket 0 with deep entries, then attempt depth=0 insert.
        for k in 1..4u64 {
            t.store(k, M, 10, 12, Bound::Exact, 0);
        }
        t.store(4, M2, 0, 0, Bound::UpperBound, 0);
        assert!(t.probe(0).is_some());
        assert!(t.probe(4).is_none());
    }

    #[test]
    fn preserve_old_best_move() {
        let t = Table::new(1);
        t.store(42, M, 15, 6, Bound::LowerBound, 0);
        t.store(42, Move::EMPTY, 25, 7, Bound::Exact, 0);
        let e = t.probe(42).unwrap();
        assert_eq!(e.best, M);
        assert_eq!(e.depth, 7);
        assert_eq!(e.bound, Bound::Exact);
        assert_eq!(e.score(0), 25);
    }

    #[test]
    fn mate_distance_both_signs() {
        let t = Table::new(1);
        for sign in [1, -1] {
            t.store(7, M, sign * (MATE_BOUND + 50), 5, Bound::Exact, 6);
            let e = t.probe(7).unwrap();
            assert_eq!(e.score(6), sign * (MATE_BOUND + 50));
            assert_eq!(e.score(2), sign * (MATE_BOUND + 54));
        }
        // Mate stored at root must not degrade below mate threshold at ply 120.
        let mate_in_5 = 30000 - 10;
        t.store(99, M, mate_in_5, 10, Bound::Exact, 0);
        let e = t.probe(99).unwrap();
        assert_eq!(e.score(120), mate_in_5 - 120);
        assert!(e.score(120) >= MATE_BOUND);
    }

    #[test]
    fn concurrent_probe_store_stress() {
        let t = Table::new(1);
        std::thread::scope(|s| {
            for tid in 0..4usize {
                let table = &t;
                s.spawn(move || {
                    for iter in 0..20_000u64 {
                        let key = (iter + tid as u64) % 16;
                        let score = (key as i32) * 10 - 50;
                        let depth = 1 + (iter % 10) as u8;
                        let bound = match (iter + tid as u64) % 3 {
                            0 => Bound::Exact,
                            1 => Bound::LowerBound,
                            _ => Bound::UpperBound,
                        };
                        let mv = if iter & 1 == 0 { M } else { M2 };
                        table.store(key, mv, score, depth, bound, 0);
                        if let Some(e) = table.probe(key) {
                            assert_eq!(e.score(0), score);
                            assert!((1..=10).contains(&e.depth));
                            assert!(e.best == M || e.best == M2);
                        }
                        if iter % 5000 == 0 && tid == 0 {
                            table.new_search();
                        }
                    }
                });
            }
        });
    }
}
