use crate::types::{Bitboard, Color, Kind, Move, Piece, Square};
use std::fmt::{self, Write};

pub const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
const CASTLING: &str = "KQkq";

// SplitMix64, fixed seed. Layout: 12 * 64 pieces, side, 16 castling masks, 8 files.
const SIDE: usize = 12 * 64;
const RIGHTS: usize = SIDE + 1;
const EP: usize = RIGHTS + 16;
static KEYS: [u64; EP + 8] = {
    let mut keys = [0; EP + 8];
    let mut state = 0x434845535346414bu64;
    let mut i = 0;
    while i < keys.len() {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        keys[i] = z ^ (z >> 31);
        i += 1;
    }
    keys
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Board {
    // place/remove/relocate keep both PeSTO scores and the unclamped phase reversible.
    pub(crate) eval: crate::eval::Accumulator,
    pieces: [Bitboard; 12],
    occupancy: [Bitboard; 3], // white, black, combined
    mailbox: [Piece; 64],
    side: Color,
    castling: u8,
    en_passant: Option<Square>,
    halfmove: u32,
    fullmove: u32,
    hash: u64,
    pawn_hash: u64,
}

impl Board {
    pub fn hash(&self) -> u64 {
        self.hash
    }
    pub fn pawn_hash(&self) -> u64 {
        self.pawn_hash
    }
    pub fn side_to_move(&self) -> Color {
        self.side
    }
    /// Bits 0 through 3 correspond to K, Q, k, q.
    pub fn castling(&self) -> u8 {
        self.castling
    }
    pub fn en_passant(&self) -> Option<Square> {
        self.en_passant
    }
    pub fn halfmove(&self) -> u32 {
        self.halfmove
    }
    pub fn fullmove(&self) -> u32 {
        self.fullmove
    }
    pub fn piece_at(&self, sq: Square) -> Piece {
        self.mailbox[sq.index()]
    }
    pub fn pieces(&self, piece: Piece) -> Bitboard {
        match piece {
            Piece::Empty => Bitboard(!self.occupied().0),
            _ => self.pieces[piece as usize],
        }
    }
    pub fn occupancy(&self, color: Color) -> Bitboard {
        self.occupancy[color as usize]
    }
    pub fn occupied(&self) -> Bitboard {
        self.occupancy[2]
    }

    fn place(&mut self, sq: Square, piece: Piece) {
        let p = piece as usize;
        let bit = 1u64 << sq.index();
        self.eval.update(piece, sq, 1);
        self.mailbox[sq.index()] = piece;
        self.pieces[p].0 |= bit;
        self.occupancy[p / 6].0 |= bit;
        self.occupancy[2].0 |= bit;
        let key = KEYS[p * 64 + sq.index()];
        self.hash ^= key;
        if p == Piece::WhitePawn as usize || p == Piece::BlackPawn as usize {
            self.pawn_hash ^= key;
        }
    }

    /// Parses six FEN fields without checking whether the position is reachable.
    pub fn from_fen(fen: &str) -> Result<Self, &'static str> {
        let mut fields = fen.split_ascii_whitespace();
        let layout = fields.next().ok_or("missing piece placement")?;
        let side = match fields.next() {
            Some("w") => Color::White,
            Some("b") => Color::Black,
            _ => return Err("invalid active color"),
        };
        let rights = fields.next().ok_or("missing castling field")?;
        let mut castling = 0u8;
        if rights != "-" {
            for c in rights.chars() {
                let bit = 1 << CASTLING.find(c).ok_or("invalid castling right")?;
                if castling & bit != 0 {
                    return Err("duplicate castling right");
                }
                castling |= bit;
            }
        }
        let ep = fields.next().ok_or("missing en passant field")?;
        let target_rank = if side == Color::White { b'6' } else { b'3' };
        let en_passant = match ep.as_bytes() {
            b"-" => None,
            &[file @ b'a'..=b'h', rank] if rank == target_rank => {
                Some(Square::new((rank - b'1') * 8 + (file - b'a')))
            }
            _ => return Err("invalid en passant square"),
        };
        let (halfmove, fullmove) = match fields.next() {
            None => (0, 1),
            Some(hm) => {
                let parse_num = |s: &str| {
                    Some(s)
                        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                        .and_then(|s| s.parse::<u32>().ok())
                };
                let h = parse_num(hm).ok_or("invalid move counter")?;
                let f = fields
                    .next()
                    .and_then(parse_num)
                    .ok_or("invalid move counter")?;
                (h, f)
            }
        };
        if fullmove == 0 || fields.next().is_some() {
            return Err("invalid fullmove or extra field");
        }

        let mut hash = KEYS[RIGHTS + castling as usize];
        if side == Color::Black {
            hash ^= KEYS[SIDE];
        }
        if let Some(sq) = en_passant {
            hash ^= KEYS[EP + sq.file() as usize];
        }
        let mut board = Self {
            eval: Default::default(),
            pieces: [Bitboard(0); 12],
            occupancy: [Bitboard(0); 3],
            mailbox: [Piece::Empty; 64],
            side,
            castling,
            en_passant,
            halfmove,
            fullmove,
            hash,
            pawn_hash: 0,
        };
        let mut rows = layout.split('/');
        for rank in (0..8).rev() {
            let mut file = 0;
            let mut was_digit = false;
            for c in rows.next().ok_or("missing rank")?.chars() {
                if file >= 8 {
                    return Err("rank too long");
                }
                if let '1'..='8' = c {
                    if was_digit {
                        return Err("adjacent empty counts");
                    }
                    file += c as u8 - b'0';
                    was_digit = true;
                } else {
                    let piece = Piece::ALL
                        .into_iter()
                        .find(|p| p.symbol() == c)
                        .ok_or("unknown piece")?;
                    board.place(Square::new(rank * 8 + file), piece);
                    file += 1;
                    was_digit = false;
                }
            }
            if file != 8 {
                return Err("rank must contain eight squares");
            }
        }
        if rows.next().is_some() {
            return Err("too many ranks");
        }
        Ok(board)
    }

    pub fn to_fen(&self) -> String {
        let mut fen = String::with_capacity(96);
        for rank in (0..8).rev() {
            if rank != 7 {
                fen.push('/');
            }
            let mut empty = 0;
            for piece in &self.mailbox[rank * 8..rank * 8 + 8] {
                if *piece == Piece::Empty {
                    empty += 1;
                } else {
                    if empty > 0 {
                        fen.push(char::from(b'0' + empty));
                    }
                    empty = 0;
                    fen.push(piece.symbol());
                }
            }
            if empty > 0 {
                fen.push(char::from(b'0' + empty));
            }
        }
        fen.push_str(if self.side == Color::White {
            " w "
        } else {
            " b "
        });
        if self.castling == 0 {
            fen.push('-');
        }
        for (i, c) in CASTLING.chars().enumerate() {
            if self.castling & (1 << i) != 0 {
                fen.push(c);
            }
        }
        fen.push(' ');
        match self.en_passant {
            Some(sq) => write!(fen, "{sq}").unwrap(),
            None => fen.push('-'),
        }
        write!(fen, " {} {}", self.halfmove, self.fullmove).unwrap();
        fen
    }
}

const RIGHTS_MASK: [u8; 64] = {
    let mut m = [15; 64];
    m[0] = 13;
    m[4] = 12;
    m[7] = 14;
    m[56] = 7;
    m[60] = 3;
    m[63] = 11;
    m
};

#[derive(Debug)]
pub struct UndoInfo {
    hash: u64,
    pawn_hash: u64,
    eval: crate::eval::Accumulator,
    halfmove: u32,
    fullmove: u32,
    castling: u8,
    en_passant: Option<Square>,
    captured: Piece,
}

fn castle_rook(to: Square) -> (Square, Square) {
    let dst = to.index() as u8;
    if to.file() == 6 {
        (Square::new(dst + 1), Square::new(dst - 1))
    } else {
        (Square::new(dst - 2), Square::new(dst + 1))
    }
}

fn captured_square(m: Move) -> Square {
    if m.flags() == Move::EP {
        Square::new(m.to().index() as u8 ^ 8)
    } else {
        m.to()
    }
}

impl Board {
    fn remove(&mut self, sq: Square, piece: Piece) {
        let p = piece as usize;
        let bit = 1u64 << sq.index();
        self.eval.update(piece, sq, -1);
        self.mailbox[sq.index()] = Piece::Empty;
        self.pieces[p].0 ^= bit;
        self.occupancy[p / 6].0 ^= bit;
        self.occupancy[2].0 ^= bit;
        let key = KEYS[p * 64 + sq.index()];
        self.hash ^= key;
        if p == Piece::WhitePawn as usize || p == Piece::BlackPawn as usize {
            self.pawn_hash ^= key;
        }
    }

    #[inline]
    fn relocate(&mut self, from: Square, to: Square, piece: Piece) {
        let p = piece as usize;
        let bits = (1u64 << from.index()) | (1u64 << to.index());
        self.eval.relocate(piece, from, to);
        self.mailbox[from.index()] = Piece::Empty;
        self.mailbox[to.index()] = piece;
        self.pieces[p].0 ^= bits;
        self.occupancy[p / 6].0 ^= bits;
        self.occupancy[2].0 ^= bits;
        let key = KEYS[p * 64 + from.index()] ^ KEYS[p * 64 + to.index()];
        self.hash ^= key;
        if p == Piece::WhitePawn as usize || p == Piece::BlackPawn as usize {
            self.pawn_hash ^= key;
        }
    }

    /// Validate arbitrary packed input. Tree walkers already have a generated list.
    pub fn make_move(&mut self, m: Move) -> Option<UndoInfo> {
        if !self.generate_moves().as_slice().contains(&m) {
            return None;
        }
        self.make_generated(m)
    }

    #[inline]
    fn unmake_place(&mut self, sq: Square, piece: Piece) {
        let p = piece as usize;
        let bit = 1u64 << sq.index();
        self.mailbox[sq.index()] = piece;
        self.pieces[p].0 |= bit;
        self.occupancy[p / 6].0 |= bit;
        self.occupancy[2].0 |= bit;
    }

    #[inline]
    fn unmake_remove(&mut self, sq: Square, piece: Piece) {
        let p = piece as usize;
        let bit = 1u64 << sq.index();
        self.mailbox[sq.index()] = Piece::Empty;
        self.pieces[p].0 ^= bit;
        self.occupancy[p / 6].0 ^= bit;
        self.occupancy[2].0 ^= bit;
    }

    #[inline]
    fn unmake_relocate(&mut self, from: Square, to: Square, piece: Piece) {
        let p = piece as usize;
        let bits = (1u64 << from.index()) | (1u64 << to.index());
        self.mailbox[from.index()] = Piece::Empty;
        self.mailbox[to.index()] = piece;
        self.pieces[p].0 ^= bits;
        self.occupancy[p / 6].0 ^= bits;
        self.occupancy[2].0 ^= bits;
    }

    /// Bitboard of `side` pieces pinned to their king against enemy sliders.
    #[inline]
    pub(crate) fn pinned(&self, side: Color) -> u64 {
        let occ = self.occupied().0;
        let own = self.occupancy(side).0;
        let Some(king) = self.pieces(side.piece(Kind::King)).lsb() else {
            return 0;
        };
        let them = side.other();
        let enemy_bq =
            self.pieces(them.piece(Kind::Bishop)).0 | self.pieces(them.piece(Kind::Queen)).0;
        let enemy_rq =
            self.pieces(them.piece(Kind::Rook)).0 | self.pieces(them.piece(Kind::Queen)).0;
        let b_block = crate::attacks::bishop(king, occ) & own;
        let r_block = crate::attacks::rook(king, occ) & own;
        let mut pinned = 0u64;
        if b_block != 0 && enemy_bq != 0 {
            let mut snipers = Bitboard(crate::attacks::bishop(king, occ ^ b_block) & enemy_bq);
            while let Some(s) = snipers.pop_lsb() {
                pinned |= crate::attacks::bishop(s, occ) & b_block;
            }
        }
        if r_block != 0 && enemy_rq != 0 {
            let mut snipers = Bitboard(crate::attacks::rook(king, occ ^ r_block) & enemy_rq);
            while let Some(s) = snipers.pop_lsb() {
                pinned |= crate::attacks::rook(s, occ) & r_block;
            }
        }
        pinned
    }

    /// Returns true if pseudo-legal move `m` delivers check to the enemy king.
    #[inline]
    pub(crate) fn gives_check(&self, m: Move) -> bool {
        let us = self.side;
        let them = us.other();
        let Some(ek) = self.pieces(them.piece(Kind::King)).lsb() else {
            return false;
        };
        let (from, to) = (m.from(), m.to());
        let from_bit = 1u64 << from.index();
        let to_bit = 1u64 << to.index();
        let moving = self.piece_at(from);
        let flags = m.flags();

        let mut after_occ = (self.occupied().0 & !from_bit) | to_bit;
        if flags == Move::EP {
            after_occ &= !(1u64 << (to.index() ^ 8));
        }
        let mut our_bq = (self.pieces(us.piece(Kind::Bishop)).0
            | self.pieces(us.piece(Kind::Queen)).0)
            & !from_bit;
        let mut our_rq = (self.pieces(us.piece(Kind::Rook)).0
            | self.pieces(us.piece(Kind::Queen)).0)
            & !from_bit;

        let final_kind = if m.is_promotion() {
            1 + (flags & 3)
        } else {
            moving as u8 % 6
        };
        match final_kind {
            0 => {
                if crate::attacks::pawn(ek, them) & to_bit != 0 {
                    return true;
                }
            }
            1 => {
                if crate::attacks::KNIGHT[ek.index()] & to_bit != 0 {
                    return true;
                }
            }
            2 => our_bq |= to_bit,
            3 => our_rq |= to_bit,
            4 => {
                our_bq |= to_bit;
                our_rq |= to_bit;
            }
            5 if flags == Move::CASTLE => {
                let (a, b) = castle_rook(to);
                let a_bit = 1u64 << a.index();
                let b_bit = 1u64 << b.index();
                after_occ = (after_occ & !a_bit) | b_bit;
                our_rq = (our_rq & !a_bit) | b_bit;
            }
            _ => {}
        }
        (our_bq != 0 && crate::attacks::bishop(ek, after_occ) & our_bq != 0)
            || (our_rq != 0 && crate::attacks::rook(ek, after_occ) & our_rq != 0)
    }

    /// Only for a pseudo-legal move generated in this exact position.
    #[inline]
    pub(crate) fn make_generated(&mut self, m: Move) -> Option<UndoInfo> {
        self.make_generated_inner(m, true)
    }

    /// Like `make_generated`, skipping `in_check` when the move cannot expose the king.
    #[inline]
    pub(crate) fn make_generated_checked(
        &mut self,
        m: Move,
        in_check: bool,
        pinned: u64,
    ) -> Option<UndoInfo> {
        let us = self.side;
        let from = m.from();
        let moving = self.piece_at(from);
        let must_check = in_check
            || moving == us.piece(Kind::King)
            || m.flags() == Move::EP
            || (pinned & (1u64 << from.index())) != 0;
        self.make_generated_inner(m, must_check)
    }

    #[inline]
    fn make_generated_inner(&mut self, m: Move, verify_check: bool) -> Option<UndoInfo> {
        let (from, to) = (m.from(), m.to());
        let us = self.side;
        let moving = self.piece_at(from);
        let target = captured_square(m);
        let captured = self.piece_at(target);
        let undo = UndoInfo {
            hash: self.hash,
            pawn_hash: self.pawn_hash,
            eval: self.eval,
            halfmove: self.halfmove,
            fullmove: self.fullmove,
            castling: self.castling,
            en_passant: self.en_passant,
            captured,
        };

        if captured != Piece::Empty {
            self.remove(target, captured);
        }
        if m.is_promotion() {
            self.remove(from, moving);
            let promoted = Piece::ALL[us as usize * 6 + 1 + (m.flags() & 3) as usize];
            self.place(to, promoted);
        } else {
            self.relocate(from, to, moving);
            if m.flags() == Move::CASTLE {
                let (a, b) = castle_rook(to);
                self.relocate(a, b, us.piece(Kind::Rook));
            }
        }

        self.castling &= RIGHTS_MASK[from.index()] & RIGHTS_MASK[to.index()];
        self.hash ^= KEYS[SIDE]
            ^ KEYS[RIGHTS + undo.castling as usize]
            ^ KEYS[RIGHTS + self.castling as usize];
        if let Some(ep) = self.en_passant.take() {
            self.hash ^= KEYS[EP + ep.file() as usize];
        }
        if m.flags() == Move::DOUBLE {
            self.en_passant = Some(Square::new(to.index() as u8 ^ 8));
            self.hash ^= KEYS[EP + to.file() as usize];
        }
        self.halfmove = if moving == us.piece(Kind::Pawn) || captured != Piece::Empty {
            0
        } else {
            self.halfmove.saturating_add(1)
        };
        self.fullmove = self.fullmove.saturating_add(us as u32);
        self.side = us.other();
        debug_assert_eq!(self.hash, self.recomputed_hash());
        debug_assert_eq!(self.pawn_hash, self.recomputed_pawn_hash());
        if verify_check {
            if self.in_check(us) {
                self.unmake_move(m, undo);
                return None;
            }
        } else {
            debug_assert!(!self.in_check(us));
        }
        Some(undo)
    }

    /// Undo the most recent successful move using its matching record.
    #[inline]
    pub fn unmake_move(&mut self, m: Move, undo: UndoInfo) {
        self.side = self.side.other();
        let (from, to) = (m.from(), m.to());
        let moved = self.piece_at(to);
        if m.is_promotion() {
            self.unmake_remove(to, moved);
            self.unmake_place(from, self.side.piece(Kind::Pawn));
        } else {
            self.unmake_relocate(to, from, moved);
            if m.flags() == Move::CASTLE {
                let (a, b) = castle_rook(to);
                self.unmake_relocate(b, a, self.side.piece(Kind::Rook));
            }
        }
        if undo.captured != Piece::Empty {
            self.unmake_place(captured_square(m), undo.captured);
        }
        self.castling = undo.castling;
        self.en_passant = undo.en_passant;
        self.halfmove = undo.halfmove;
        self.fullmove = undo.fullmove;
        self.hash = undo.hash;
        self.pawn_hash = undo.pawn_hash;
        self.eval = undo.eval;
    }

    /// An en passant target distinguishes repetitions only if a legal capture exists.
    pub fn repetition_key(&mut self) -> u64 {
        let Some(ep) = self.en_passant else {
            return self.hash;
        };
        let opponent = self.side.other();
        if self.piece_at(ep) == Piece::Empty
            && self.piece_at(Square::new(ep.index() as u8 ^ 8)) == opponent.piece(Kind::Pawn)
        {
            let mut candidates = self.pieces(self.side.piece(Kind::Pawn));
            candidates.0 &= crate::attacks::pawn(ep, opponent);
            while let Some(from) = candidates.pop_lsb() {
                let m = Move::new(from, ep, Move::EP);
                if let Some(undo) = self.make_generated(m) {
                    self.unmake_move(m, undo);
                    return self.hash;
                }
            }
        }
        self.hash ^ KEYS[EP + ep.file() as usize]
    }

    // A speculative pass isn't a game move. Keep the clocks unchanged.
    pub(crate) fn make_null(&mut self) -> Option<Square> {
        let ep = self.en_passant.take();
        if let Some(sq) = ep {
            self.hash ^= KEYS[EP + sq.file() as usize];
        }
        self.side = self.side.other();
        self.hash ^= KEYS[SIDE];
        debug_assert_eq!(self.hash, self.recomputed_hash());
        ep
    }

    pub(crate) fn unmake_null(&mut self, ep: Option<Square>) {
        self.side = self.side.other();
        self.hash ^= KEYS[SIDE];
        self.en_passant = ep;
        if let Some(sq) = ep {
            self.hash ^= KEYS[EP + sq.file() as usize];
        }
        debug_assert_eq!(self.hash, self.recomputed_hash());
    }

    pub fn recomputed_pawn_hash(&self) -> u64 {
        let mut hash = 0u64;
        for (i, &p) in self.mailbox.iter().enumerate() {
            if p == Piece::WhitePawn || p == Piece::BlackPawn {
                hash ^= KEYS[p as usize * 64 + i];
            }
        }
        hash
    }

    pub fn recomputed_hash(&self) -> u64 {
        let mut hash = KEYS[RIGHTS + self.castling as usize];
        if self.side == Color::Black {
            hash ^= KEYS[SIDE];
        }
        if let Some(ep) = self.en_passant {
            hash ^= KEYS[EP + ep.file() as usize];
        }
        for (i, &p) in self.mailbox.iter().enumerate() {
            if p != Piece::Empty {
                hash ^= KEYS[p as usize * 64 + i];
            }
        }
        hash
    }
}

impl fmt::Display for Board {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for rank in (0..8).rev() {
            write!(f, "{} |", rank + 1)?;
            for piece in &self.mailbox[rank * 8..rank * 8 + 8] {
                write!(f, " {}", piece.symbol())?;
            }
            writeln!(f)?;
        }
        write!(f, "    a b c d e f g h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const KIWIPETE: &str = "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1";
    const EP_FENS: [&str; 3] = [
        "r3k2r/8/8/3pP3/8/8/8/R3K2R w KQkq d6 0 19",
        "r3k3/8/8/8/3pP3/8/8/4K2R b Kq e3 0 24",
        "4k2r/8/8/Pp6/8/8/8/R3K3 w Qk b6 0 33",
    ];

    #[test]
    fn fen_round_trips() {
        for fen in [START_FEN, KIWIPETE].into_iter().chain(EP_FENS) {
            assert_eq!(Board::from_fen(fen).unwrap().to_fen(), fen);
        }
    }

    #[test]
    fn representation_agrees() {
        let start = Board::from_fen(START_FEN).unwrap();
        assert_eq!(start.occupancy(Color::White).0, 0xffff);
        assert_eq!(start.occupancy(Color::Black).0, 0xffff << 48);
        assert_eq!(start.piece_at(Square::new(0)), Piece::WhiteRook);
        assert_eq!(start.pieces(Piece::BlackKing).0, 1 << 60);
        let b = Board::from_fen(KIWIPETE).unwrap();
        for index in 0..64 {
            let piece = b.piece_at(Square::new(index));
            let bit = 1u64 << index;
            assert_eq!(b.occupied().0 & bit != 0, piece != Piece::Empty);
            for p in Piece::ALL {
                assert_eq!(b.pieces(p).0 & bit != 0, p == piece);
            }
        }
    }

    #[test]
    fn stable_zobrist() {
        let hash = |fen: &str| Board::from_fen(fen).unwrap().hash();
        assert_eq!(hash(START_FEN), 0x89d38280a69ab9bc);
        assert_eq!(hash(KIWIPETE), hash(KIWIPETE));
        assert_eq!(hash(START_FEN), hash(&START_FEN.replace("0 1", "17 42")));
        assert_ne!(hash(START_FEN), hash(&START_FEN.replace(" w ", " b ")));
        assert_ne!(hash(START_FEN), hash(&START_FEN.replace("KQkq", "KQ")));
        assert_ne!(hash(START_FEN), hash(&START_FEN.replacen('p', "1", 1)));
        assert_ne!(hash(EP_FENS[0]), hash(&EP_FENS[0].replace("d6", "-")));
    }

    #[test]
    fn invalid_fen_returns_error() {
        for bad in [
            "",
            "8/8 w - - 0 1",
            "8/8/8/8/8/8/8/8P w - - 0 1",
            "8/8/8/8/8/8/8/7x w - - 0 1",
            "8/8/8/8/8/8/8/8 b - e6 0 1",
            "8/8/8/8/8/8/8/8 w KK - 0 1",
            "8/8/8/8/8/8/8/8 w - - 0 0",
        ] {
            assert!(Board::from_fen(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn four_field_fen_defaults_counters() {
        let b = Board::from_fen("rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq -").unwrap();
        assert_eq!(b.halfmove(), 0);
        assert_eq!(b.fullmove(), 1);
        assert_eq!(b.to_fen(), START_FEN);
    }

    #[test]
    fn gives_check_matches_make_move() {
        let fens = [
            START_FEN,
            KIWIPETE,
            "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1",
            "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8",
            "4k3/8/8/3pP3/8/8/3R4/4K3 w - d6 0 1", // EP discovered check
            "4k3/P7/8/8/8/8/8/4K3 w - - 0 1",      // promotion checks
            "3rk3/8/8/8/8/8/8/R3K2R w KQ - 0 1",   // castle check
        ];
        for fen in fens {
            let mut b = Board::from_fen(fen).unwrap();
            let in_chk = b.in_check(b.side_to_move());
            let pin = if in_chk {
                0
            } else {
                b.pinned(b.side_to_move())
            };
            for &m in b.generate_moves().as_slice() {
                let predicted = b.gives_check(m);
                let us = b.side_to_move();
                if let Some(undo) = b.make_generated_checked(m, in_chk, pin) {
                    let actual = b.in_check(us.other());
                    assert_eq!(predicted, actual, "{m} on {fen}");
                    b.unmake_move(m, undo);
                }
            }
        }
    }

    #[test]
    fn pawn_hash_incremental_round_trip() {
        let mut b = Board::from_fen(KIWIPETE).unwrap();
        assert_eq!(b.pawn_hash(), b.recomputed_pawn_hash());
        for &m in b.generate_moves().as_slice() {
            let before = b.pawn_hash();
            if let Some(undo) = b.make_generated(m) {
                assert_eq!(b.pawn_hash(), b.recomputed_pawn_hash(), "{m}");
                b.unmake_move(m, undo);
                assert_eq!(b.pawn_hash(), before, "undo {m}");
            }
        }
        let mut ep = Board::from_fen(EP_FENS[0]).unwrap();
        let ep_m = ep
            .generate_moves()
            .as_slice()
            .iter()
            .copied()
            .find(|m| m.to_string() == "e5d6")
            .unwrap();
        let before = ep.pawn_hash();
        let undo = ep.make_move(ep_m).unwrap();
        assert_eq!(ep.pawn_hash(), ep.recomputed_pawn_hash());
        ep.unmake_move(ep_m, undo);
        assert_eq!(ep.pawn_hash(), before);
    }
}
