//! Static exchanges on a single square using incremental x-ray attackers.
//! The original board stays immutable; non-king pins are ignored for speed.
use crate::{
    attacks::{self, KING, KNIGHT},
    board::Board,
    eval::MATERIAL,
    types::{Color, Kind::*, Move, Piece, Square},
};

#[inline]
fn sliders(b: &Board) -> (u64, u64) {
    let queens = b.pieces(Piece::WhiteQueen).0 | b.pieces(Piece::BlackQueen).0;
    let bishops = b.pieces(Piece::WhiteBishop).0 | b.pieces(Piece::BlackBishop).0 | queens;
    let rooks = b.pieces(Piece::WhiteRook).0 | b.pieces(Piece::BlackRook).0 | queens;
    (bishops, rooks)
}

#[inline]
fn all_attackers(b: &Board, to: Square, occ: u64, bishops: u64, rooks: u64) -> u64 {
    let sq = to.index();
    let wp = b.pieces(Piece::WhitePawn).0;
    let bp = b.pieces(Piece::BlackPawn).0;
    let knights = b.pieces(Piece::WhiteKnight).0 | b.pieces(Piece::BlackKnight).0;
    let kings = b.pieces(Piece::WhiteKing).0 | b.pieces(Piece::BlackKing).0;
    occ & ((attacks::pawn(to, Color::Black) & wp)
        | (attacks::pawn(to, Color::White) & bp)
        | (KNIGHT[sq] & knights)
        | (KING[sq] & kings)
        | (attacks::bishop(to, occ) & bishops)
        | (attacks::rook(to, occ) & rooks))
}

#[inline]
fn reveal_xray(to: Square, occ: u64, kind: usize, bishops: u64, rooks: u64, att: &mut u64) {
    if kind == Pawn as usize || kind == Bishop as usize || kind == Queen as usize {
        *att |= attacks::bishop(to, occ) & bishops & occ;
    }
    if kind == Rook as usize || kind == Queen as usize {
        *att |= attacks::rook(to, occ) & rooks & occ;
    }
}

#[inline]
fn pop_least_attacker(
    b: &Board,
    to: Square,
    side: Color,
    att: &mut u64,
    occ: &mut u64,
    bishops: u64,
    rooks: u64,
) -> Option<usize> {
    let side_att = *att & b.occupancy(side).0;
    if side_att == 0 {
        return None;
    }
    for kind in [Pawn, Knight, Bishop, Rook, Queen, King] {
        let bb = side_att & b.pieces(side.piece(kind)).0;
        if bb != 0 {
            let bit = bb.isolate_lowest_one();
            if kind == King {
                let enemy_occ = b.occupancy(side.other()).0;
                if *att & enemy_occ != 0 {
                    return None;
                }
                let after = *occ ^ bit;
                if (attacks::bishop(to, after) & bishops | attacks::rook(to, after) & rooks)
                    & enemy_occ
                    & after
                    != 0
                {
                    return None;
                }
            }
            *occ ^= bit;
            *att ^= bit;
            return Some(kind as usize);
        }
    }
    None
}

#[inline]
fn victim(b: &Board, m: Move) -> i32 {
    if m.flags() == Move::EP {
        MATERIAL[0]
    } else if m.flags() & Move::CAPTURE != 0 {
        MATERIAL[b.piece_at(m.to()) as usize % 6]
    } else {
        0
    }
}

/// Net material for a generated move using fast pinless incremental x-ray SEE.
pub fn see(b: &Board, m: Move) -> i32 {
    let to = m.to();
    let mut occ = b.occupied().0 & !(1 << m.from().index()) & !(1 << to.index());
    if m.flags() == Move::EP {
        occ &= !(1 << (to.index() ^ 8));
    }
    let (bishops, rooks) = sliders(b);
    let mut att = all_attackers(b, to, occ, bishops, rooks);
    let mut gain = [0; 32];
    gain[0] = victim(b, m);
    let mut occupant = b.piece_at(m.from()) as usize % 6;
    if m.is_promotion() {
        occupant = 1 + (m.flags() & 3) as usize;
        gain[0] += MATERIAL[occupant] - MATERIAL[0];
    }
    let mut d = 0;
    let mut side = b.side_to_move().other();
    while occupant != King as usize && d + 1 < gain.len() {
        let Some(kind) = pop_least_attacker(b, to, side, &mut att, &mut occ, bishops, rooks) else {
            break;
        };
        d += 1;
        gain[d] = MATERIAL[occupant] - gain[d - 1];
        occupant = kind;
        if kind == Pawn as usize && !(8..56).contains(&to.index()) {
            gain[d] += MATERIAL[Queen as usize] - MATERIAL[0];
            occupant = Queen as usize;
        }
        if occupant != King as usize {
            reveal_xray(to, occ, kind, bishops, rooks, &mut att);
        }
        side = side.other();
    }
    while d > 0 {
        gain[d - 1] = gain[d - 1].min(-gain[d]);
        d -= 1;
    }
    gain[0]
}

#[inline]
pub(crate) fn losing(b: &Board, m: Move) -> bool {
    let attacker = b.piece_at(m.from()) as usize % 6;
    // A legal king capture cannot be recaptured. A cheaper attacker also
    // breaks even immediately unless the recapture can promote.
    if attacker == King as usize {
        return false;
    }
    let to = m.to();
    if !(8..56).contains(&to.index()) {
        return see(b, m) < 0;
    }
    let mut gain = MATERIAL[attacker] - victim(b, m);
    if gain <= 0 {
        return false;
    }
    // Only the sign matters during search. Stop when taking back even
    // the entire last attacker cannot change the result. Ties favor us.
    let mut occ = b.occupied().0 & !(1 << m.from().index()) & !(1 << to.index());
    if m.flags() == Move::EP {
        occ &= !(1 << (to.index() ^ 8));
    }
    let (bishops, rooks) = sliders(b);
    let mut att = all_attackers(b, to, occ, bishops, rooks);
    let mut side = b.side_to_move().other();
    let mut losing = false;
    while let Some(kind) = pop_least_attacker(b, to, side, &mut att, &mut occ, bishops, rooks) {
        if kind == King as usize {
            return !losing;
        }
        losing = !losing;
        gain = MATERIAL[kind] - gain;
        if gain < 0 || (gain == 0 && !losing) {
            break;
        }
        reveal_xray(to, occ, kind, bishops, rooks, &mut att);
        side = side.other();
    }
    losing
}

#[cfg(test)]
mod tests {
    use super::*;
    fn verify(fen: &str, text: &str, expected: i32) {
        let b = Board::from_fen(fen).unwrap();
        let m = b
            .generate_moves()
            .as_slice()
            .iter()
            .copied()
            .find(|m| m.to_string() == text)
            .unwrap();
        assert!(b.clone().make_move(m).is_some());
        assert_eq!(see(&b, m), expected, "{text}");
        assert_eq!(losing(&b, m), expected < 0);
    }
    #[test]
    fn threshold_matches_full_exchange() {
        fn walk(b: &mut Board, depth: usize) {
            for &m in b.generate_moves().as_slice() {
                if m.flags() & Move::CAPTURE != 0 || m.is_promotion() {
                    assert_eq!(losing(b, m), see(b, m) < 0, "{m} on {b}");
                }
                if depth > 1
                    && let Some(undo) = b.make_move(m)
                {
                    walk(b, depth - 1);
                    b.unmake_move(m, undo);
                }
            }
        }
        let mut b =
            Board::from_fen("r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1")
                .unwrap();
        walk(&mut b, 3);
    }

    #[test]
    fn win_equal_and_xray() {
        verify("6k1/8/8/3q4/4P3/8/8/6K1 w - - 0 1", "e4d5", 900);
        verify("6k1/8/2p5/3p4/4P3/8/8/6K1 w - - 0 1", "e4d5", 0);
        // Rxd5 Rxd5 Rxd5, then the initially blocked rook on d8 recaptures.
        verify("3r2k1/3r4/8/3p4/3R4/8/3R4/6K1 w - - 0 1", "d4d5", -400);
        verify("6k1/3r4/8/3p4/3R4/8/3R4/6K1 w - - 0 1", "d4d5", 100);
    }
    #[test]
    fn pins_king_ep_and_promotion() {
        // Fast incremental x-ray SEE intentionally skips non-king pin checks,
        // so pinned c6 is treated as defending d5 here.
        verify("2k5/8/2p5/3p4/4Q3/8/8/2R3K1 w - - 0 1", "e4d5", -800);
        verify("8/8/4k3/3p4/4Q3/8/8/3R2K1 w - - 0 1", "e4d5", 100);
        verify("6k1/8/8/3pP3/8/8/6K1/3r4 w - d6 0 1", "e5d6", 0);
        verify("3rk3/8/8/3pP3/8/8/6K1/8 w - d6 0 1", "e5d6", 0);
        verify("3rk3/8/8/3pP3/8/8/3R2K1/8 w - d6 0 1", "e5d6", 100);
        verify("1r2k3/P7/8/8/8/8/8/4K3 w - - 0 1", "a7b8q", 1300);
    }
}
