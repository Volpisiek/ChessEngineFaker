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
        self.generate::<true, true>()
    }

    pub(crate) fn generate_tactical(&self) -> MoveList {
        self.generate::<true, false>()
    }

    pub(crate) fn generate_quiets(&self) -> MoveList {
        self.generate::<false, true>()
    }

    /// Checks whether a packed move (e.g. from TT, killer, or counter table) is pseudo-legal.
    pub(crate) fn is_pseudo_legal(&self, m: Move) -> bool {
        if m == Move::EMPTY {
            return false;
        }
        let (from, to, flags) = (m.from(), m.to(), m.flags());
        if from == to {
            return false;
        }
        let us = self.side_to_move();
        let them = us.other();
        let moving = self.piece_at(from);
        if moving == Piece::Empty || (moving as usize / 6) != us as usize {
            return false;
        }
        let kind = moving as usize % 6;
        let target = self.piece_at(to);
        let occ = self.occupied().0;
        let to_bit = 1u64 << to.index();
        if kind == Pawn as usize {
            let (step, start, promo_rank) = if us == Color::White {
                (8i8, 1, 7)
            } else {
                (-8, 6, 0)
            };
            let is_promo = to.index() / 8 == promo_rank;
            if flags == Move::EP {
                return !is_promo
                    && self.en_passant() == Some(to)
                    && target == Piece::Empty
                    && self.piece_at(Square::new(to.index() as u8 ^ 8)) == them.piece(Pawn)
                    && attacks::pawn(from, us) & to_bit != 0;
            }
            if m.is_promotion() != is_promo {
                return false;
            }
            if flags & Move::CAPTURE != 0 {
                let valid_flag = if is_promo {
                    flags & !3 == (Move::PROMOTION | Move::CAPTURE)
                } else {
                    flags == Move::CAPTURE
                };
                return valid_flag
                    && target != Piece::Empty
                    && (target as usize / 6) == them as usize
                    && target != them.piece(King)
                    && attacks::pawn(from, us) & to_bit != 0;
            }
            if flags == Move::DOUBLE {
                return !is_promo
                    && from.index() / 8 == start
                    && to.index() as i8 == from.index() as i8 + 2 * step
                    && target == Piece::Empty
                    && occ & (1 << (from.index() as i8 + step)) == 0;
            }
            let valid_flag = if is_promo {
                flags & !3 == Move::PROMOTION
            } else {
                flags == Move::QUIET
            };
            return valid_flag
                && to.index() as i8 == from.index() as i8 + step
                && target == Piece::Empty;
        }
        if m.is_promotion() || flags == Move::DOUBLE || flags == Move::EP {
            return false;
        }
        if flags == Move::CASTLE {
            if kind != King as usize {
                return false;
            }
            let base = us as u8 * 56;
            if from.index() != (base + 4) as usize {
                return false;
            }
            let rights = (self.castling() >> (us as u8 * 2)) & 3;
            let row = occ >> base;
            let (allowed, through) = if to.index() == (base + 6) as usize {
                (
                    rights & 1 != 0
                        && row & 0x60 == 0
                        && self.piece_at(Square::new(base + 7)) == us.piece(Rook),
                    5,
                )
            } else if to.index() == (base + 2) as usize {
                (
                    rights & 2 != 0
                        && row & 0x0e == 0
                        && self.piece_at(Square::new(base)) == us.piece(Rook),
                    3,
                )
            } else {
                return false;
            };
            return allowed
                && !self.is_square_attacked(from, them)
                && !self.is_square_attacked(Square::new(base + through), them);
        }
        let valid_target = match flags {
            Move::QUIET => target == Piece::Empty,
            Move::CAPTURE => {
                target != Piece::Empty
                    && (target as usize / 6) == them as usize
                    && target != them.piece(King)
            }
            _ => return false,
        };
        if !valid_target {
            return false;
        }
        let attack = match kind {
            1 => KNIGHT[from.index()],
            2 => attacks::bishop(from, occ),
            3 => attacks::rook(from, occ),
            4 => attacks::bishop(from, occ) | attacks::rook(from, occ),
            5 => KING[from.index()],
            _ => unreachable!(),
        };
        attack & to_bit != 0
    }

    fn generate<const TACTICAL: bool, const QUIET: bool>(&self) -> MoveList {
        let mut moves = MoveList::default();
        let us = self.side_to_move();
        let them = us.other();
        let occ = self.occupied().0;
        let enemy = self.occupancy(them).0 & !self.pieces(them.piece(King)).0;
        let targets = (if TACTICAL { enemy } else { 0 }) | (if QUIET { !occ } else { 0 });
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
            let is_promo = !(8..56).contains(&next);
            if (if is_promo { TACTICAL } else { QUIET }) && occ & (1 << next) == 0 {
                moves.pawn_move(from, Square::new(next as u8), Move::QUIET);
                if QUIET
                    && !is_promo
                    && from.index() / 8 == start
                    && occ & (1 << (next + step)) == 0
                {
                    moves.push(from, Square::new((next + step) as u8), Move::DOUBLE);
                }
            }
            if TACTICAL {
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
        }
        if targets != 0 {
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
                        let flag = if TACTICAL && enemy & (1 << to.index()) != 0 {
                            Move::CAPTURE
                        } else {
                            Move::QUIET
                        };
                        moves.push(from, to, flag);
                    }
                }
            }
        }
        let rights = (self.castling() >> (us as u8 * 2)) & 3;
        if QUIET && rights != 0 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_pseudo_legal_agrees_with_movegen() {
        let fens = [
            crate::board::START_FEN,
            "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1",
            "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1",
            "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8",
            "r3k2r/8/8/3pP3/8/8/8/R3K2R w KQkq d6 0 19",
        ];
        for fen in fens {
            let b = Board::from_fen(fen).unwrap();
            let all = b.generate_moves();
            let tac = b.generate_tactical();
            let qui = b.generate_quiets();
            assert_eq!(
                tac.as_slice().len() + qui.as_slice().len(),
                all.as_slice().len()
            );
            for &m in all.as_slice() {
                assert!(b.is_pseudo_legal(m), "expected pseudo-legal {m} on {fen}");
                let in_tac = tac.as_slice().contains(&m);
                let in_qui = qui.as_slice().contains(&m);
                assert_ne!(in_tac, in_qui, "partition mismatch for {m} on {fen}");
            }
            for raw in [
                0u16,
                0xFFFF,
                Move::new(Square::new(0), Square::new(63), Move::QUIET).raw(),
                Move::new(Square::new(12), Square::new(28), Move::CAPTURE).raw(),
                Move::new(Square::new(4), Square::new(6), Move::CASTLE).raw(),
                Move::new(Square::new(12), Square::new(20), Move::PROMOTION | 3).raw(),
                Move::new(Square::new(52), Square::new(36), Move::DOUBLE).raw(),
                Move::new(Square::new(36), Square::new(43), Move::EP).raw(),
            ] {
                let m = Move::from_raw(raw);
                assert_eq!(
                    b.is_pseudo_legal(m),
                    all.as_slice().contains(&m),
                    "mismatch for {m} (raw={raw:#x}) on {fen}"
                );
            }
        }
    }
}
