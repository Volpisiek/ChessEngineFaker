use crate::{
    board::Board,
    types::{Color, Piece},
};

const PHASE: [i32; 6] = [0, 1, 1, 2, 4, 0];
const MATERIAL: [i32; 6] = [100, 320, 330, 500, 900, 0];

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

pub fn evaluate(board: &Board) -> i32 {
    let (mut mg, mut eg, mut phase) = (0, 0, 0);
    for piece in Piece::ALL {
        let kind = piece as usize % 6;
        let (sign, flip) = if (piece as usize) < 6 {
            (1, 0)
        } else {
            (-1, 56)
        };
        let mut bits = board.pieces(piece);
        let count = bits.count() as i32;
        phase += count * PHASE[kind];
        let value = sign * count * MATERIAL[kind];
        mg += value;
        eg += value;
        while let Some(s) = bits.pop_lsb() {
            let (middle, end) = PST[kind][s.index() ^ flip];
            mg += sign * middle;
            eg += sign * end;
        }
    }
    let phase = phase.min(24);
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
    fn side_relative() {
        let score = |fen| evaluate(&Board::from_fen(fen).unwrap());
        assert_eq!(score(crate::board::START_FEN), 0);
        let fen = "4k3/8/8/8/8/8/3Q4/4K3 w - - 0 1";
        assert!(score(fen) > 800);
        assert_eq!(score(fen), -score(&fen.replace(" w ", " b ")));
    }
}
