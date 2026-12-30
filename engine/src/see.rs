//! Static exchanges on a single square. The original board stays immutable.
use crate::{
    attacks::{self, KING, KNIGHT},
    board::Board,
    eval::MATERIAL,
    types::{Bitboard, Color, Kind::*, Move, Square},
};

#[inline]
fn attackers(b: &Board, to: Square, side: Color, occ: u64) -> u64 {
    let pieces = |k| b.pieces(side.piece(k)).0;
    let queens = pieces(Queen);
    occ & ((attacks::pawn(to, side.other()) & pieces(Pawn))
        | (KNIGHT[to.index()] & pieces(Knight))
        | (KING[to.index()] & pieces(King))
        | (attacks::bishop(to, occ) & (pieces(Bishop) | queens))
        | (attacks::rook(to, occ) & (pieces(Rook) | queens)))
}

// 'occ' contains the remaining sources, never the current occupant of 'to'.
// Removing a source can reveal a slider or expose its own king to check.
fn least_attacker(b: &Board, to: Square, side: Color, occ: u64) -> Option<(u64, usize)> {
    let candidates = attackers(b, to, side, occ);
    if candidates == 0 {
        return None;
    }
    let king = b.pieces(side.piece(King)).lsb()?;
    let blockers = occ | (1 << to.index());
    let rays = attacks::rook(king, blockers) | attacks::bishop(king, blockers);
    for kind in [Pawn, Knight, Bishop, Rook, Queen, King] {
        let mut sources = Bitboard(candidates & b.pieces(side.piece(kind)).0);
        while let Some(from) = sources.pop_lsb() {
            let bit = 1 << from.index();
            if kind == King {
                if attackers(b, to, side.other(), occ ^ bit) != 0 {
                    continue;
                }
            } else if rays & bit != 0 {
                let after = blockers ^ bit;
                let enemy = |k| b.pieces(side.other().piece(k)).0 & occ;
                if attacks::rook(king, after) & (enemy(Rook) | enemy(Queen)) != 0
                    || attacks::bishop(king, after) & (enemy(Bishop) | enemy(Queen)) != 0
                {
                    continue;
                }
            }
            return Some((occ ^ bit, kind as usize));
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

/// Net material for a generated move, assuming least valuable legal recaptures.
pub fn see(b: &Board, m: Move) -> i32 {
    let to = m.to();
    let mut occ = b.occupied().0 & !(1 << m.from().index()) & !(1 << to.index());
    if m.flags() == Move::EP {
        occ &= !(1 << (to.index() ^ 8));
    }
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
        let Some((next, kind)) = least_attacker(b, to, side, occ) else {
            break;
        };
        occ = next;
        d += 1;
        gain[d] = MATERIAL[occupant] - gain[d - 1];
        occupant = kind;
        if kind == Pawn as usize && !(8..56).contains(&to.index()) {
            gain[d] += MATERIAL[Queen as usize] - MATERIAL[0];
            occupant = Queen as usize;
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
    let mut side = b.side_to_move().other();
    let mut losing = false;
    while let Some((next, kind)) = least_attacker(b, to, side, occ) {
        losing = !losing;
        gain = MATERIAL[kind] - gain;
        if kind == King as usize || gain < 0 || (gain == 0 && !losing) {
            break;
        }
        occ = next;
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
        verify("2k5/8/2p5/3p4/4Q3/8/8/2R3K1 w - - 0 1", "e4d5", 100);
        verify("8/8/4k3/3p4/4Q3/8/8/3R2K1 w - - 0 1", "e4d5", 100);
        verify("6k1/8/8/3pP3/8/8/6K1/3r4 w - d6 0 1", "e5d6", 0);
        verify("3rk3/8/8/3pP3/8/8/6K1/8 w - d6 0 1", "e5d6", 0);
        verify("3rk3/8/8/3pP3/8/8/3R2K1/8 w - d6 0 1", "e5d6", 100);
        verify("1r2k3/P7/8/8/8/8/8/4K3 w - - 0 1", "a7b8q", 1300);
    }
}
