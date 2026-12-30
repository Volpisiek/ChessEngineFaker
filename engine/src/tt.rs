use crate::{
    search::{MATE_SCORE, MAX_PLY},
    types::Move,
};

pub const DEFAULT_MB: usize = 64;
pub const MAX_MB: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Bound {
    Exact,
    LowerBound,
    UpperBound,
}

#[derive(Clone, Copy)]
pub struct Entry {
    key: u64,
    pub best: Move,
    score: i16,
    pub depth: u8,
    pub bound: Bound,
    generation: u8,
}

// Option uses an unused Bound discriminant; even a zero Zobrist key is valid.
const _: () = assert!(size_of::<Option<Entry>>() == 16);

fn adjust_mate(score: i32, offset: i32) -> i32 {
    if score.abs() >= MATE_SCORE - MAX_PLY as i32 {
        score + score.signum() * offset
    } else {
        score
    }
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
    slots: Box<[Option<Entry>]>,
    used: usize,
    generation: u8,
}

impl Table {
    pub fn new(mb: usize) -> Self {
        let len = mb.clamp(1, MAX_MB) * 1024 * 1024 / size_of::<Option<Entry>>();
        Self {
            slots: vec![None; len].into_boxed_slice(),
            used: 0,
            generation: 0,
        }
    }
    pub fn new_search(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn clear(&mut self) {
        self.slots.fill(None);
        self.used = 0;
    }
    pub fn hashfull(&self) -> usize {
        self.used * 1000 / self.slots.len()
    }
    pub fn megabytes(&self) -> usize {
        size_of_val(&*self.slots) / (1024 * 1024)
    }
    fn index(&self, key: u64) -> usize {
        ((key as u128 * self.slots.len() as u128) >> 64) as usize
    }
    pub fn probe(&self, key: u64) -> Option<Entry> {
        self.slots[self.index(key)].filter(|e| e.key == key)
    }
    pub fn store(&mut self, key: u64, best: Move, score: i32, depth: u8, bound: Bound, ply: usize) {
        let index = self.index(key);
        match self.slots[index] {
            Some(old)
                if old.generation == self.generation
                    && (old.depth > depth.saturating_add(2)
                        || old.depth > depth && (old.bound == Bound::Exact || depth == 0)
                        || old.depth == depth
                            && old.bound == Bound::Exact
                            && bound != Bound::Exact) =>
            {
                return;
            }
            None => self.used += 1,
            _ => {}
        }
        self.slots[index] = Some(Entry {
            key,
            best,
            score: adjust_mate(score, ply as i32) as i16,
            depth,
            bound,
            generation: self.generation,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Square;
    const M: Move = Move::new(Square::new(1), Square::new(18), 0);
    #[test]
    fn bounds_collision_and_reset() {
        let mut t = Table::new(1);
        t.store(0, M, 70, 6, Bound::LowerBound, 3);
        let e = t.probe(0).unwrap();
        assert_eq!(e.best, M);
        assert_eq!(e.cutoff(6, 0, 0, 70), Some(70));
        assert_eq!(e.cutoff(7, 0, 0, 70), None);
        assert_eq!(e.cutoff(6, 0, 0, 71), None);
        t.store(1, M, -50, 5, Bound::UpperBound, 0);
        assert!(t.probe(0).is_none());
        assert_eq!(t.probe(1).unwrap().cutoff(4, 2, -40, 30), Some(-50));
        for k in 0..100u64 {
            t.store(k << 48, M, 0, 2, Bound::Exact, 0);
        }
        assert_eq!(t.hashfull(), 1);
        t.clear();
        assert_eq!(t.hashfull(), 0);
        assert!(t.probe(0).is_none());
    }
    #[test]
    fn protect_deep_bounds_until_next_search() {
        let mut t = Table::new(1);
        t.store(0, M, 22, 8, Bound::LowerBound, 0);
        t.store(1, M, 0, 0, Bound::UpperBound, 0);
        assert!(t.probe(0).is_some());
        t.new_search();
        t.store(1, M, 0, 2, Bound::Exact, 0);
        assert!(t.probe(1).is_some());
    }
    #[test]
    fn mate_distance_both_signs() {
        let mut t = Table::new(1);
        for sign in [1, -1] {
            t.store(7, M, sign * (MATE_SCORE - 9), 5, Bound::Exact, 6);
            let e = t.probe(7).unwrap();
            assert_eq!(e.score(6), sign * (MATE_SCORE - 9));
            assert_eq!(e.score(2), sign * (MATE_SCORE - 5));
        }
    }
}
