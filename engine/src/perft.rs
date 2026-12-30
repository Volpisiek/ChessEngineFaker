use crate::{
    attacks,
    board::Board,
    types::{
        Kind::{Bishop, King, Queen, Rook},
        Move,
    },
};

/// Outside check, only the king, en passant and first blockers on king rays
/// can expose a new attack. All other leaf moves count without changing state.
fn count_leaves(board: &mut Board) -> u64 {
    let us = board.side_to_move();
    let Some(king) = board.pieces(us.piece(King)).lsb() else {
        return 0;
    };
    let them = us.other();
    let enemy = board.occupancy(them).0;
    let pieces = |kind| board.pieces(them.piece(kind)).0;
    // Look through friendly blockers. Without a matching enemy slider on
    // the ray, moving a blocker cannot expose the king.
    let mut sensitive = 1u64 << king.index();
    if board.is_square_attacked(king, them) {
        sensitive = u64::MAX;
    } else {
        if attacks::bishop(king, enemy) & (pieces(Bishop) | pieces(Queen)) != 0 {
            sensitive |= attacks::bishop(king, board.occupied().0);
        }
        if attacks::rook(king, enemy) & (pieces(Rook) | pieces(Queen)) != 0 {
            sensitive |= attacks::rook(king, board.occupied().0);
        }
    }
    let mut count = 0;
    for &m in board.generate_moves().as_slice() {
        if sensitive & (1 << m.from().index()) == 0 && m.flags() != Move::EP {
            count += 1;
        } else if let Some(undo) = board.make_generated(m) {
            board.unmake_move(m, undo);
            count += 1;
        }
    }
    count
}

pub fn perft(board: &mut Board, depth: u8) -> u64 {
    match depth {
        0 => 1,
        1 => count_leaves(board),
        _ => walk(board, depth, |_, _| {}),
    }
}

pub fn perft_divide(board: &mut Board, depth: u8) -> u64 {
    if depth == 0 {
        return 1;
    }
    walk(board, depth, |m, n| println!("{m}: {n}"))
}

fn walk(board: &mut Board, depth: u8, mut report: impl FnMut(Move, u64)) -> u64 {
    let mut total = 0;
    for &m in board.generate_moves().as_slice() {
        if let Some(undo) = board.make_generated(m) {
            let nodes = perft(board, depth - 1);
            board.unmake_move(m, undo);
            report(m, nodes);
            total += nodes;
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::START_FEN;
    const KIWI: &str = "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1";
    const ENDGAME: &str = "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1";
    const PROMO: &str = "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8";

    fn verify(fen: &str, counts: &[u64]) {
        let mut b = Board::from_fen(fen).unwrap();
        let original = b.clone();
        assert_eq!(perft(&mut b, 0), 1);
        for (i, &expected) in counts.iter().enumerate() {
            let depth = i as u8 + 1;
            assert_eq!(perft(&mut b, depth), expected, "{fen} depth {depth}");
            assert_eq!(b, original);
        }
    }
    // https://www.chessprogramming.org/Perft_Results
    #[test]
    fn start() {
        verify(START_FEN, &[20, 400, 8902, 197281, 4865609]);
    }
    #[test]
    fn kiwipete() {
        verify(KIWI, &[48, 2039, 97862, 4085603]);
    }
    #[test]
    fn position_3() {
        verify(ENDGAME, &[14, 191, 2812, 43238, 674624]);
    }
    #[test]
    fn position_5() {
        verify(PROMO, &[44, 1486, 62379, 2103487]);
    }

    #[test]
    fn illegal_special_moves_leave_board_unchanged() {
        use crate::types::Square;
        let castle = Move::new(Square::new(4), Square::new(6), Move::CASTLE);
        let ep = Move::new(Square::new(38), Square::new(45), Move::EP);
        for (fen, m) in [
            ("k3r3/8/8/8/8/8/8/4K2R w K - 0 1", castle),
            ("k4r2/8/8/8/8/8/8/4K2R w K - 0 1", castle),
            ("k5r1/8/8/8/8/8/8/4K2R w K - 0 1", castle),
            ("k7/8/8/r4pPK/8/8/8/8 w - f6 0 2", ep),
        ] {
            let mut board = Board::from_fen(fen).unwrap();
            let original = board.clone();
            assert!(board.make_move(m).is_none(), "{fen} {m}");
            assert_eq!(board, original);
        }
    }

    #[test]
    fn capture_rook_and_restore_rights() {
        use crate::types::Square;
        let mut b = Board::from_fen("r3k2r/8/8/8/8/8/8/R3K2R b KQkq - 7 19").unwrap();
        let old = b.clone();
        let m = Move::new(Square::new(56), Square::new(0), Move::CAPTURE);
        let undo = b.make_move(m).unwrap();
        assert_eq!(b.to_fen(), "4k2r/8/8/8/8/8/8/r3K2R w Kk - 0 20");
        b.unmake_move(m, undo);
        assert_eq!(b, old);
    }

    #[test]
    fn reversible_moves() {
        for fen in [
            START_FEN,
            KIWI,
            ENDGAME,
            PROMO,
            "r3k2r/8/8/3pP3/8/8/8/R3K2R w KQkq d6 0 19",
            "r3k2r/8/8/8/3pP3/8/8/R3K2R b KQkq e3 0 24",
            "4k3/8/8/8/8/8/1p6/R3K3 b Q - 21 41",
        ] {
            let mut board = Board::from_fen(fen).unwrap();
            let original = board.clone();
            let mut count = 0;
            let all = board.generate_moves();
            let tactical = board.generate_tactical();
            assert!(
                all.as_slice()
                    .iter()
                    .filter(|m| m.is_promotion() || m.flags() & Move::CAPTURE != 0)
                    .eq(tactical.as_slice())
            );
            for &m in board.generate_moves().as_slice() {
                if let Some(undo) = board.make_move(m) {
                    count += 1;
                    assert_eq!(board.hash(), board.recomputed_hash());
                    assert_eq!(board, Board::from_fen(&board.to_fen()).unwrap(), "{m}");
                    board.unmake_move(m, undo);
                }
                assert_eq!(board, original, "{fen} {m}");
            }
            assert_eq!(count, perft(&mut board, 1));
        }
    }
}
