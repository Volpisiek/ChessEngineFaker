use crate::{
    board::Board,
    types::{Color, Piece, Square},
};

const PHASE: [i32; 6] = [0, 1, 1, 2, 4, 0];
pub(crate) const MATERIAL: [i32; 6] = [100, 320, 330, 500, 900, 0];

// White perspective. Black uses the same tables reflected across the ranks.
const fn tables() -> [[(i32, i32); 64]; 6] {
    let mut pst = [[(0, 0); 64]; 6];
    let mut s = 0;
    while s < 64 {
        let rank = (s / 8) as i32;
        let file = (s % 8) as i32;
        let center = 6 - (2 * file - 7).abs() - (2 * rank - 7).abs();
        let wing = (2 * file - 7).abs();
        pst[0][s] = (rank * 5 + center * 2, rank * rank * 3 + center);
        pst[1][s] = (center * 6, center * 4);
        pst[2][s] = (center * 3 + if rank > 0 { 6 } else { 0 }, center * 3);
        pst[3][s] = (if rank == 6 { 22 } else { rank * 2 }, center + rank * 2);
        pst[4][s] = (center, center * 3);
        pst[5][s] = (wing * 5 - rank * 12, center * 6);
        s += 1;
    }
    pst
}
static PST: [[(i32, i32); 64]; 6] = tables();

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Accumulator {
    mg: i32,
    eg: i32,
    phase: i32,
}

impl Accumulator {
    #[inline]
    pub fn update(&mut self, p: Piece, s: Square, delta: i32) {
        let kind = p as usize % 6;
        let white = (p as usize) < 6;
        let sign = if white { delta } else { -delta };
        let (mg, eg) = PST[kind][s.index() ^ if white { 0 } else { 56 }];
        self.mg += sign * (MATERIAL[kind] + mg);
        self.eg += sign * (MATERIAL[kind] + eg);
        self.phase += delta * PHASE[kind];
    }

    #[inline]
    pub fn relocate(&mut self, p: Piece, from: Square, to: Square) {
        let row = &PST[p as usize % 6];
        let (a, b) = if (p as usize) < 6 {
            (from.index(), to.index())
        } else {
            (to.index() ^ 56, from.index() ^ 56)
        };
        self.mg += row[b].0 - row[a].0;
        self.eg += row[b].1 - row[a].1;
    }
}

fn passed_pawns(mut ours: u64, theirs: u64) -> i32 {
    // Both sides use a white-relative board. Spread enemy pawns over
    // adjacent files and all ranks behind them.
    let mut blocked =
        theirs | ((theirs & 0xfefefefefefefefe) >> 1) | ((theirs & 0x7f7f7f7f7f7f7f7f) << 1);
    blocked >>= 8;
    blocked |= blocked >> 8;
    blocked |= blocked >> 16;
    blocked |= blocked >> 32;
    ours &= !blocked;
    let mut bonus = 0;
    while ours != 0 {
        bonus += [0, 3, 6, 12, 24, 44, 75, 0][ours.trailing_zeros() as usize / 8];
        ours &= ours - 1;
    }
    bonus
}

#[inline]
pub fn evaluate(board: &Board) -> i32 {
    let Accumulator {
        mut mg,
        mut eg,
        phase,
    } = board.eval;
    let phase = phase.min(24);
    let pair = |p| {
        let bishops = board.pieces(p).0;
        i32::from(bishops & bishops.wrapping_sub(1) != 0)
    };
    let pairs = pair(Piece::WhiteBishop) - pair(Piece::BlackBishop);
    mg += pairs * 25;
    eg += pairs * 35;
    let w = board.pieces(Piece::WhitePawn).0;
    let b = board.pieces(Piece::BlackPawn).0;
    let passed = passed_pawns(w, b) - passed_pawns(b.swap_bytes(), w.swap_bytes());
    mg += passed / 2;
    eg += passed;
    let score = (mg * phase + eg * (24 - phase)) / 24;
    if board.side_to_move() == Color::White {
        score
    } else {
        -score
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn passed_bonus() {
        assert_eq!(passed_pawns(1 << 35, 1 << 44), 0);
        assert_eq!(passed_pawns(1 << 35, 1 << 47), 24);
        assert_eq!(passed_pawns(1 << 31, 1 << 32), 12);
    }

    #[test]
    fn side_relative() {
        let score = |fen| evaluate(&Board::from_fen(fen).unwrap());
        assert_eq!(score(crate::board::START_FEN), 0);
        let fen = "4k3/8/8/8/8/8/3Q4/4K3 w - - 0 1";
        assert!(score(fen) > 800);
        assert_eq!(score(fen), -score(&fen.replace(" w ", " b ")));
    }
}
