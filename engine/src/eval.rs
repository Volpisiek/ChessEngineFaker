use crate::{
    board::Board,
    types::{Color, Piece, Square},
};

const PHASE: [i32; 6] = [0, 1, 1, 2, 4, 0];
pub(crate) const MATERIAL: [i32; 6] = [100, 320, 330, 500, 900, 0];
const LIGHT: u64 = 0x55aa_55aa_55aa_55aa;
const DARK: u64 = !LIGHT;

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
    // adjacent files and all ranks behind them, and ignore rear doubled pawns.
    let mut behind = ours >> 8;
    behind |= behind >> 8;
    behind |= behind >> 16;
    behind |= behind >> 32;
    ours &= !behind;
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
    let wp = board.pieces(Piece::WhitePawn).0;
    let bp = board.pieces(Piece::BlackPawn).0;
    let wn = board.pieces(Piece::WhiteKnight).0;
    let bn = board.pieces(Piece::BlackKnight).0;
    let wb = board.pieces(Piece::WhiteBishop).0;
    let bb = board.pieces(Piece::BlackBishop).0;
    let wr = board.pieces(Piece::WhiteRook).0;
    let br = board.pieces(Piece::BlackRook).0;
    let wq = board.pieces(Piece::WhiteQueen).0;
    let bq = board.pieces(Piece::BlackQueen).0;

    if (wp | bp | wr | br | wq | bq) == 0 {
        let w_minor = (wn | wb).count_ones();
        let b_minor = (bn | bb).count_ones();
        let same_color_bishops = w_minor == 1
            && b_minor == 1
            && wn == 0
            && bn == 0
            && (wb & LIGHT != 0) == (bb & LIGHT != 0);
        let knn_vs_k = (wb | bb) == 0
            && ((wn.count_ones() == 2 && bn == 0) || (bn.count_ones() == 2 && wn == 0));
        if w_minor + b_minor <= 1 || same_color_bishops || knn_vs_k {
            return 0;
        }
    }

    let Accumulator {
        mg_score: mut mg,
        eg_score: mut eg,
        phase,
    } = board.eval;
    let phase = phase.min(24);
    let pair = |bishops: u64| i32::from((bishops & LIGHT != 0) && (bishops & DARK != 0));
    let pairs = pair(wb) - pair(bb);
    mg += pairs * 25;
    eg += pairs * 35;
    let passed = passed_pawns(wp, bp) - passed_pawns(bp.swap_bytes(), wp.swap_bytes());
    mg += passed / 2;
    eg += passed;
    let (wf, bf) = (files(wp), files(bp));
    let mut score = (mg * phase + eg * (24 - phase)) / 24 + structure(wp, wr, wf, bf)
        - structure(bp, br, bf, wf);
    if (wr | br | wq | bq | wn | bn) == 0
        && wb.count_ones() == 1
        && bb.count_ones() == 1
        && (wb & LIGHT != 0) != (bb & LIGHT != 0)
    {
        score /= 2;
    }
    let tempo = (12 * phase + 6 * (24 - phase)) / 24;
    if board.side_to_move() == Color::White {
        score + tempo
    } else {
        -score + tempo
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
        let eval_fen = |fen: &str| evaluate(&Board::from_fen(fen).unwrap());
        assert_eq!(eval_fen(crate::board::START_FEN), 12);
        let fen = "4k3/8/8/8/8/8/3Q4/4K3 w - - 0 1";
        let tempo = (12 * 4 + 6 * 20) / 24;
        assert!(eval_fen(fen) > 800);
        assert_eq!(
            eval_fen(fen) + eval_fen(&fen.replace(" w ", " b ")),
            2 * tempo
        );

        // Mirror board vertically and swap piece colors & side to move.
        let mirror = |f: &str| {
            let parts: Vec<&str> = f.split_whitespace().collect();
            let ranks: Vec<String> = parts[0]
                .split('/')
                .rev()
                .map(|r| {
                    r.chars()
                        .map(|c| {
                            if c.is_ascii_uppercase() {
                                c.to_ascii_lowercase()
                            } else {
                                c.to_ascii_uppercase()
                            }
                        })
                        .collect()
                })
                .collect();
            let side = if parts[1] == "w" { "b" } else { "w" };
            format!("{} {side} - - 0 1", ranks.join("/"))
        };
        for sample in [
            "r1bqkbnr/pppp1ppp/2n5/4p3/3PP3/5N2/PPP2PPP/RNBQKB1R w KQkq - 0 3",
            "8/5pk1/6p1/4P3/5P2/8/6K1/8 w - - 0 1",
            "4k3/4b3/8/4PP2/8/4B3/8/4K3 w - - 0 1",
        ] {
            let b_w = Board::from_fen(&sample.replace("KQkq", "-")).unwrap();
            let b_b = Board::from_fen(&mirror(sample)).unwrap();
            assert_eq!(
                evaluate(&b_w),
                evaluate(&b_b),
                "symmetry failed for {sample}"
            );
        }
    }

    #[test]
    fn insufficient_material_draws() {
        for fen in [
            "4k3/8/8/8/8/8/8/4K3 w - - 0 1",
            "4k3/8/8/8/8/8/3B4/4K3 w - - 0 1",
            "4k3/8/8/8/8/8/3N4/4K3 b - - 0 1",
            "4k3/8/8/8/8/8/2NN4/4K3 w - - 0 1",
            "4k3/8/8/8/8/8/2nn4/4K3 b - - 0 1",
            // Both bishops on dark squares (a1=dark, c1=dark, c8=light, d8=dark).
            "3bk3/8/8/8/8/8/8/2B1K3 w - - 0 1",
        ] {
            assert_eq!(evaluate(&Board::from_fen(fen).unwrap()), 0, "{fen}");
        }
        // KBBvK (opposite colors) is winning, not dead draw.
        let kbb = evaluate(&Board::from_fen("4k3/8/8/8/8/8/2BB4/4K3 w - - 0 1").unwrap());
        assert!(kbb > 600, "KBBvK={kbb}");
        // Opposite-colored KBvKB returns tempo (not zeroed as insufficient).
        let ocb = evaluate(&Board::from_fen("2b1k3/8/8/8/8/8/8/2B1K3 w - - 0 1").unwrap());
        assert_ne!(ocb, 0);
    }

    #[test]
    fn ocb_scaling_halves_score() {
        // White has two extra pawns with opposite-colored bishops (c1=dark, f8=dark? No:
        // c1=dark (2), f8=light (61), wait: (2+0)%2=0 dark, (5+7)%2=0 dark! Use c8=light (58): (2+7)%2=1 light).
        let b_w = Board::from_fen("2b1k3/8/8/4PP2/8/8/8/2B1K3 w - - 0 1").unwrap();
        let b_b = Board::from_fen("2b1k3/8/8/4PP2/8/8/8/2B1K3 b - - 0 1").unwrap();
        let tempo = (12 * 2 + 6 * 22) / 24;
        let scaled = evaluate(&b_w) - tempo;
        assert_eq!(scaled, -(evaluate(&b_b) - tempo));
        // Unscaled two passed pawns would exceed 280 cp; halved should stay well below 200 cp.
        assert!(scaled > 50 && scaled < 200, "scaled={scaled}");
        // Compare against same-color bishops (c1=dark, d8=dark): unscaled must be ~2x.
        let same = Board::from_fen("3bk3/8/8/4PP2/8/8/8/2B1K3 w - - 0 1").unwrap();
        let unscaled = evaluate(&same) - tempo;
        assert!(
            unscaled > scaled * 3 / 2,
            "expected OCB {scaled} < same-color {unscaled}"
        );
    }

    #[test]
    fn doubled_passed_pawns_only_count_front() {
        // White pawns on e4 (bit 28) and e5 (bit 36); only e5 (rank 5 -> 24) counts.
        assert_eq!(passed_pawns((1 << 28) | (1 << 36), 0), 24);
        assert_eq!(passed_pawns(1 << 36, 0), 24);
    }

    #[test]
    fn same_color_bishop_pair_gets_no_pair_bonus() {
        // c1 (dark) + e3 (dark) vs c1 (dark) + f3 (light).
        // With extra pawn to keep out of dead-draw check.
        let same = Board::from_fen("4k3/7p/8/8/8/4B3/7P/2B1K3 w - - 0 1").unwrap();
        let pair = Board::from_fen("4k3/7p/8/8/8/5B2/7P/2B1K3 w - - 0 1").unwrap();
        let diff = evaluate(&pair) - evaluate(&same);
        // Pair bonus at phase=2 is (25*2 + 35*22)/24 = 34 cp (plus small PST delta).
        assert!(diff >= 25, "expected bishop pair bonus, got diff={diff}");
    }
}
