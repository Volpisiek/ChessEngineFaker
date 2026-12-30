use crate::{
    board::Board,
    types::{Color, Piece, Square},
};

const PHASE: [i32; 6] = [0, 1, 1, 2, 4, 0];
pub(crate) const MATERIAL: [i32; 6] = [100, 320, 330, 500, 900, 0];

mod pesto;

// Signed, material-inclusive scores in the engine's a1-first indexing.
static SCORES: [[(i32, i32); 64]; 12] = {
    let mut scores = [[(0, 0); 64]; 12];
    let mut p = 0;
    while p < 12 {
        let k = p % 6;
        let sign = if p < 6 { 1 } else { -1 };
        let mut s = 0;
        while s < 64 {
            let i = if p < 6 { s ^ 56 } else { s };
            scores[p][s] = (
                sign * (pesto::MG_VALUE[k] + pesto::MG[k][i]),
                sign * (pesto::EG_VALUE[k] + pesto::EG[k][i]),
            );
            s += 1;
        }
        p += 1;
    }
    scores
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Accumulator {
    mg_score: i32,
    eg_score: i32,
    phase: i32,
}

impl Accumulator {
    #[inline]
    pub fn update(&mut self, p: Piece, s: Square, delta: i32) {
        let (mg, eg) = SCORES[p as usize][s.index()];
        self.mg_score += delta * mg;
        self.eg_score += delta * eg;
        self.phase += delta * PHASE[p as usize % 6];
    }

    #[inline]
    pub fn relocate(&mut self, p: Piece, from: Square, to: Square) {
        let row = &SCORES[p as usize];
        let (before, after) = (row[from.index()], row[to.index()]);
        self.mg_score += after.0 - before.0;
        self.eg_score += after.1 - before.1;
    }
}

#[inline]
fn files(mut pawns: u64) -> u8 {
    pawns |= pawns >> 32;
    pawns |= pawns >> 16;
    (pawns | (pawns >> 8)) as u8
}

// Charge each extra pawn on a file and each isolated file once.
static FILE_SCORE: [i32; 256] = {
    let mut scores = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mask = i as u8;
        let isolated = mask & !((mask << 1) | (mask >> 1));
        scores[i] = 6 * mask.count_ones() as i32 - 8 * isolated.count_ones() as i32;
        i += 1;
    }
    scores
};

#[inline]
fn structure(pawns: u64, rooks: u64, own: u8, enemy: u8) -> i32 {
    let spread = |mask: u8| u64::from(mask) * 0x0101010101010101;
    let semi = rooks & !spread(own);
    let open = semi & !spread(enemy);
    FILE_SCORE[own as usize] - 6 * pawns.count_ones() as i32
        + 8 * semi.count_ones() as i32
        + 7 * open.count_ones() as i32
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
        mg_score: mut mg,
        eg_score: mut eg,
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
    let (wf, bf) = (files(w), files(b));
    let score = (mg * phase + eg * (24 - phase)) / 24
        + structure(w, board.pieces(Piece::WhiteRook).0, wf, bf)
        - structure(b, board.pieces(Piece::BlackRook).0, bf, wf);
    if board.side_to_move() == Color::White {
        score
    } else {
        -score
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn full(board: &Board) -> Accumulator {
        let mut sum = Accumulator::default();
        for index in 0..64 {
            let piece = board.piece_at(Square::new(index));
            if piece == Piece::Empty {
                continue;
            }
            let k = piece as usize % 6;
            let (sign, sq) = if (piece as usize) < 6 {
                (1, index ^ 56)
            } else {
                (-1, index)
            };
            sum.mg_score += sign * (pesto::MG_VALUE[k] + pesto::MG[k][sq as usize]);
            sum.eg_score += sign * (pesto::EG_VALUE[k] + pesto::EG[k][sq as usize]);
            sum.phase += PHASE[k];
        }
        sum
    }

    #[test]
    fn incremental_pesto_round_trip() {
        for (fen, line) in [
            (
                crate::board::START_FEN,
                "e2e4 a7a6 e4e5 d7d5 e5d6 c7d6 g1f3 g8f6 f1e2 e7e6 e1g1",
            ),
            ("r3k2r/8/8/8/8/8/8/R3K2R b KQkq - 0 1", "e8c8 e1g1"),
            (
                "1r2k3/P7/8/8/8/8/6p1/4K3 w - - 0 1",
                "a7b8q e8d7 b8b7 d7e6 e1f2 g2g1n",
            ),
            (
                "rnbqkb1r/ppppppPp/5n2/8/8/8/PPPPPP1P/RNBQKBNR w KQkq - 0 1",
                "g7h8q",
            ),
        ] {
            let mut b = Board::from_fen(fen).unwrap();
            let original = b.clone();
            let mut stack = Vec::new();
            for text in line.split_whitespace() {
                let m = b
                    .generate_moves()
                    .as_slice()
                    .iter()
                    .copied()
                    .find(|m| m.to_string() == text)
                    .unwrap();
                stack.push((m, b.make_move(m).unwrap()));
                assert_eq!(b.eval, full(&b), "{text}");
            }
            while let Some((m, undo)) = stack.pop() {
                b.unmake_move(m, undo);
                assert_eq!(b.eval, full(&b), "undo {m}");
            }
            assert_eq!(b, original);
        }
    }

    #[test]
    fn file_features() {
        let score = |p, r, enemy| structure(p, r, files(p), files(enemy));
        assert_eq!(score(0x0300, 1, 0), 0);
        assert_eq!(score(0x010100, 0, 0), -14);
        assert_eq!(score(0x8100, 0, 0), -16);
        assert_eq!(score(0, 1, 1 << 48), 8);
        assert_eq!(score(0, 1, 0), 15);
    }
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
