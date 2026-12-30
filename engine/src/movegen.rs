use crate::{
    attacks::{self, KING, KNIGHT},
    board::Board,
    types::{Bitboard, Color, Kind::*, Move, Piece, Square},
};

pub struct MoveList {
    moves: [Move; 256],
    len: usize,
}

impl Default for MoveList {
    fn default() -> Self {
        Self {
            moves: [Move::new(Square::new(0), Square::new(0), 0); 256],
            len: 0,
        }
    }
}

impl MoveList {
    pub(crate) fn as_mut_slice(&mut self) -> &mut [Move] {
        &mut self.moves[..self.len]
    }

    pub fn as_slice(&self) -> &[Move] {
        &self.moves[..self.len]
    }

    #[inline]
    fn push(&mut self, from: Square, to: Square, flag: u8) {
        self.moves[self.len] = Move::new(from, to, flag);
        self.len += 1;
    }

    fn pawn_move(&mut self, from: Square, to: Square, flag: u8) {
        if matches!(to.index() / 8, 0 | 7) {
            for p in 0..4 {
                self.push(from, to, Move::PROMOTION | flag | p);
            }
        } else {
            self.push(from, to, flag);
        }
    }
}

impl Board {
    /// Pseudo-legal moves. The final king safety check happens when making a move.
    pub fn generate_moves(&self) -> MoveList {
        self.generate::<false>()
    }

    pub(crate) fn generate_tactical(&self) -> MoveList {
        self.generate::<true>()
    }

    // Outside check a pawn off both king rays can safely advance. This
    // proves non-stalemate without building quiet moves at most leaves.
    pub(crate) fn safe_pawn_push(&self) -> bool {
        let us = self.side_to_move();
        let occ = self.occupied().0;
        let mut pawns = self.pieces(us.piece(Pawn)).0;
        pawns &= if us == Color::White {
            (!occ) >> 8
        } else {
            (!occ) << 8
        };
        if pawns == 0 {
            return false;
        }
        let Some(k) = self.pieces(us.piece(King)).lsb() else {
            return false;
        };
        pawns & !(attacks::rook(k, occ) | attacks::bishop(k, occ)) != 0
    }

    fn generate<const TACTICAL: bool>(&self) -> MoveList {
        let mut moves = MoveList::default();
        let us = self.side_to_move();
        let them = us.other();
        let occ = self.occupied().0;
        let enemy = self.occupancy(them).0 & !self.pieces(them.piece(King)).0;
        let targets = if TACTICAL { enemy } else { !occ | enemy };
        let (step, start) = if us == Color::White {
            (8i8, 1)
        } else {
            (-8, 6)
        };
        let mut pawns = self.pieces(us.piece(Pawn));
        while let Some(from) = pawns.pop_lsb() {
            let next = from.index() as i8 + step;
            if !(0..64).contains(&next) {
                continue;
            }
            if (!TACTICAL || !(8..56).contains(&next)) && occ & (1 << next) == 0 {
                moves.pawn_move(from, Square::new(next as u8), Move::QUIET);
                if from.index() / 8 == start && occ & (1 << (next + step)) == 0 {
                    moves.push(from, Square::new((next + step) as u8), Move::DOUBLE);
                }
            }
            let attacks = attacks::pawn(from, us);
            let mut captures = Bitboard(attacks & enemy);
            while let Some(to) = captures.pop_lsb() {
                moves.pawn_move(from, to, Move::CAPTURE);
            }
            if let Some(ep) = self.en_passant()
                && attacks & (1 << ep.index()) != 0
                && self.piece_at(ep) == Piece::Empty
                && self.piece_at(Square::new(ep.index() as u8 ^ 8)) == them.piece(Pawn)
            {
                moves.push(from, ep, Move::EP);
            }
        }
        for kind in [Knight, Bishop, Rook, Queen, King] {
            let mut pieces = self.pieces(us.piece(kind));
            while let Some(from) = pieces.pop_lsb() {
                let attacks = match kind {
                    Knight => KNIGHT[from.index()],
                    Bishop => attacks::bishop(from, occ),
                    Rook => attacks::rook(from, occ),
                    Queen => attacks::bishop(from, occ) | attacks::rook(from, occ),
                    King => KING[from.index()],
                    Pawn => unreachable!(),
                };
                let mut dests = Bitboard(attacks & targets);
                while let Some(to) = dests.pop_lsb() {
                    let flag = if enemy & (1 << to.index()) != 0 {
                        Move::CAPTURE
                    } else {
                        Move::QUIET
                    };
                    moves.push(from, to, flag);
                }
            }
        }
        let rights = (self.castling() >> (us as u8 * 2)) & 3;
        if !TACTICAL && rights != 0 {
            let base = us as u8 * 56;
            let home = Square::new(base + 4);
            let rook = us.piece(Rook);
            let row = occ >> base;
            let short =
                rights & 1 != 0 && row & 0x60 == 0 && self.piece_at(Square::new(base + 7)) == rook;
            let long =
                rights & 2 != 0 && row & 0x0e == 0 && self.piece_at(Square::new(base)) == rook;
            if (short || long)
                && self.piece_at(home) == us.piece(King)
                && !self.is_square_attacked(home, them)
            {
                for (allowed, through, to) in [(short, 5, 6), (long, 3, 2)] {
                    if allowed && !self.is_square_attacked(Square::new(base + through), them) {
                        moves.push(home, Square::new(base + to), Move::CASTLE);
                    }
                }
            }
        }
        moves
    }
}
