use crate::{
    attacks,
    board::Board,
    types::{Color, Kind, Move, Piece, Square},
};
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

static KEYS: [u64; 781] = include!("polyglot_keys.rs");

/// Polyglot interleaves black then white for each piece kind.
pub fn polyglot_hash(board: &Board) -> u64 {
    let mut key = 0;
    for piece in Piece::ALL {
        let p = piece as usize;
        let base = (2 * (p % 6) + usize::from(p < 6)) * 64;
        let mut bits = board.pieces(piece);
        while let Some(sq) = bits.pop_lsb() {
            key ^= KEYS[base + sq.index()];
        }
    }
    for i in 0..4 {
        if board.castling() & (1 << i) != 0 {
            key ^= KEYS[768 + i];
        }
    }
    let side = board.side_to_move();
    // A pinned pawn counts here, unlike in Board::repetition_key.
    if let Some(ep) = board.en_passant()
        && attacks::pawn(ep, side.other()) & board.pieces(side.piece(Kind::Pawn)).0 != 0
    {
        key ^= KEYS[772 + ep.file() as usize];
    }
    if side == Color::White {
        key ^= KEYS[780];
    }
    key
}

struct Entry {
    key: u64,
    raw_move: u16,
    weight: u16,
    _learn: u32,
}

impl Entry {
    fn parse(bytes: &[u8; 16]) -> Self {
        Self {
            key: u64::from_be_bytes(bytes[..8].try_into().unwrap()),
            raw_move: u16::from_be_bytes(bytes[8..10].try_into().unwrap()),
            weight: u16::from_be_bytes(bytes[10..12].try_into().unwrap()),
            _learn: u32::from_be_bytes(bytes[12..].try_into().unwrap()),
        }
    }
}

fn decode(board: &mut Board, moves: &[Move], raw: u16) -> Option<Move> {
    let from = Square::new(((raw >> 6) & 63) as u8);
    let mut to = Square::new((raw & 63) as u8);
    let promotion = (raw >> 12) as u8;
    if promotion > 4 {
        return None;
    }
    // Only the king may encode castling as a move to the rook's square.
    if board.piece_at(from) == board.side_to_move().piece(Kind::King) {
        to = match (from.index(), to.index()) {
            (4, 7) => Square::new(6),
            (4, 0) => Square::new(2),
            (60, 63) => Square::new(62),
            (60, 56) => Square::new(58),
            _ => to,
        };
    }
    let m = moves.iter().copied().find(|m| {
        m.from() == from
            && m.to() == to
            && promotion
                == if m.is_promotion() {
                    1 + (m.flags() & 3)
                } else {
                    0
                }
    })?;
    let undo = board.make_generated(m)?;
    board.unmake_move(m, undo);
    Some(m)
}

pub struct Book {
    entries: Vec<Entry>,
    seed: u64,
}

impl Book {
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        let data = fs::read(path)?;
        let (records, tail) = data.as_chunks::<16>();
        if records.is_empty() || !tail.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid book length",
            ));
        }
        let entries: Vec<_> = records.iter().map(Entry::parse).collect();
        if !entries.is_sorted_by_key(|e| e.key) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unsorted book"));
        }
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Ok(Self { entries, seed })
    }

    pub fn discover() -> Option<Self> {
        const PATHS: [&str; 3] = [
            "books/book.bin",
            "books/book_v104.bin",
            "books/book_v102.bin",
        ];
        for path in PATHS {
            if let Ok(book) = Self::load(path) {
                return Some(book);
            }
        }
        // Covers an adjacent books/ as well as engine/target/{debug,release}/.
        let exe = std::env::current_exe().ok()?;
        let parent = exe.parent()?;
        for path in PATHS {
            if let Some(book) = parent
                .ancestors()
                .take(4)
                .find_map(|dir| Self::load(dir.join(path)).ok())
            {
                return Some(book);
            }
        }
        None
    }

    pub fn choose(&mut self, board: &mut Board, min_weight: u16) -> Option<Move> {
        let key = polyglot_hash(board);
        let start = self.entries.partition_point(|e| e.key < key);
        let rest = &self.entries[start..];
        let count = rest.partition_point(|e| e.key == key);
        if count == 0 {
            return None;
        }
        let moves = board.generate_moves();
        let mut selected = None;
        let mut total = 0u64;
        // Weighted reservoir sampling. Only legal, positive weights contribute.
        for e in &rest[..count] {
            if e.weight < min_weight.max(1) {
                continue;
            }
            if let Some(m) = decode(board, moves.as_slice(), e.raw_move) {
                total += u64::from(e.weight);
                if random_below(&mut self.seed, total) < u64::from(e.weight) {
                    selected = Some(m);
                }
            }
        }
        selected
    }
}

// SplitMix64 with rejection to avoid modulo bias.
fn random_below(seed: &mut u64, n: u64) -> u64 {
    loop {
        *seed = seed.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = *seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^= z >> 31;
        if z >= n.wrapping_neg() % n {
            return z % n;
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::START_FEN;

    fn raw(from: u16, to: u16) -> u16 {
        from << 6 | to
    }

    #[test]
    fn reference_keys() {
        let mut b = Board::from_fen(START_FEN).unwrap();
        assert_eq!(polyglot_hash(&b), 0x463b96181691fc9c);
        for (text, expected) in [
            ("e2e4", 0x823c9b50fd114196),
            ("d7d5", 0x0756b94461c50fb0),
            ("e4e5", 0x662fafb965db29d4),
            ("f7f5", 0x22a48b5a8e47ff78),
        ] {
            let m = b
                .generate_moves()
                .as_slice()
                .iter()
                .copied()
                .find(|m| m.to_string() == text)
                .unwrap();
            b.make_move(m).unwrap();
            assert_eq!(polyglot_hash(&b), expected);
        }
        let moves = b.generate_moves();
        assert_eq!(
            decode(&mut b, moves.as_slice(), raw(36, 45))
                .unwrap()
                .flags(),
            Move::EP
        );
    }

    #[test]
    fn pinned_ep_affects_key_but_is_illegal() {
        let mut b = Board::from_fen("k7/8/8/r4pPK/8/8/8/8 w - f6 0 2").unwrap();
        let original = b.clone();
        let moves = b.generate_moves();
        assert_eq!(polyglot_hash(&b), 0x219f90aa18378299);
        assert!(decode(&mut b, moves.as_slice(), raw(38, 45)).is_none());
        assert_eq!(b, original);
    }

    #[test]
    fn both_castles_for_both_sides() {
        for (side, base, short, long) in [("w", 0, "e1g1", "e1c1"), ("b", 56, "e8g8", "e8c8")] {
            let mut b =
                Board::from_fen(&format!("r3k2r/8/8/8/8/8/8/R3K2R {side} KQkq - 0 1")).unwrap();
            let moves = b.generate_moves();
            for (file, text) in [(7, short), (0, long)] {
                let m = decode(&mut b, moves.as_slice(), raw(base + 4, base + file)).unwrap();
                assert_eq!(m.flags(), Move::CASTLE);
                assert_eq!(m.to_string(), text);
            }
        }
    }

    #[test]
    fn promotion_flags() {
        let mut b = Board::from_fen("7k/P7/8/8/8/8/8/4K3 w - - 0 1").unwrap();
        let moves = b.generate_moves();
        for p in 0..=15 {
            let decoded = decode(&mut b, moves.as_slice(), raw(48, 56) | (p << 12));
            if (1..=4).contains(&p) {
                assert_eq!(
                    decoded.unwrap().to_string(),
                    ["", "a7a8n", "a7a8b", "a7a8r", "a7a8q"][p as usize]
                );
            } else {
                assert!(decoded.is_none());
            }
        }
    }

    #[test]
    fn weighted_legal_moves_only() {
        let mut b = Board::from_fen(START_FEN).unwrap();
        let saved = b.clone();
        let key = polyglot_hash(&b);
        let entry = |key, raw_move, weight| Entry {
            key,
            raw_move,
            weight,
            _learn: 0,
        };
        let mut book = Book {
            entries: vec![
                entry(key - 1, raw(8, 16), 65535),
                entry(key, raw(11, 27), 1),
                entry(key, raw(12, 28), 3),
                entry(key, raw(10, 26), 0),
                entry(key, raw(4, 60), 65535),
                entry(key + 1, raw(9, 17), 65535),
            ],
            seed: 42,
        };
        let mut e4 = 0;
        for _ in 0..1000 {
            match book.choose(&mut b, 1).unwrap().to_string().as_str() {
                "e2e4" => e4 += 1,
                "d2d4" => {}
                other => panic!("{other}"),
            }
        }
        assert!((700..800).contains(&e4));
        assert_eq!(b, saved);
        book.entries.drain(1..3);
        assert!(book.choose(&mut b, 1).is_none());
    }
}
