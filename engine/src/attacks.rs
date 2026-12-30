use crate::{
    board::Board,
    types::{Color, Kind::*, Square},
};

struct Magic {
    mask: u64,
    multiplier: u64,
    shift: u32,
    offset: usize,
}

include!(concat!(env!("OUT_DIR"), "/tables.rs"));

impl Magic {
    #[inline]
    fn attacks(&self, occ: u64) -> u64 {
        let i = ((occ & self.mask).wrapping_mul(self.multiplier) >> self.shift) as usize;
        ATTACKS[self.offset + i]
    }
}

#[inline]
pub fn bishop(s: Square, occ: u64) -> u64 {
    BISHOP[s.index()].attacks(occ)
}
#[inline]
pub fn rook(s: Square, occ: u64) -> u64 {
    ROOK[s.index()].attacks(occ)
}
#[inline]
pub fn pawn(s: Square, side: Color) -> u64 {
    match side {
        Color::White => WHITE_PAWN[s.index()],
        Color::Black => BLACK_PAWN[s.index()],
    }
}

impl Board {
    #[inline]
    pub fn is_square_attacked(&self, s: Square, by: Color) -> bool {
        let pieces = |kind| self.pieces(by.piece(kind)).0;
        let occ = self.occupied().0;
        pawn(s, by.other()) & pieces(Pawn) != 0
            || KNIGHT[s.index()] & pieces(Knight) != 0
            || KING[s.index()] & pieces(King) != 0
            || bishop(s, occ) & (pieces(Bishop) | pieces(Queen)) != 0
            || rook(s, occ) & (pieces(Rook) | pieces(Queen)) != 0
    }

    pub fn in_check(&self, side: Color) -> bool {
        self.pieces(side.piece(King))
            .lsb()
            .is_none_or(|s| self.is_square_attacked(s, side.other()))
    }
}
