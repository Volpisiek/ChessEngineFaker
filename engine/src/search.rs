use crate::{
    board::Board,
    eval::evaluate,
    tt::{Bound, Table},
    types::{Kind, Move, Square},
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub const MATE_SCORE: i32 = 30000;
const INF: i32 = 32000;
pub const MAX_PLY: usize = 128;
const EMPTY: Move = Move::new(Square::new(0), Square::new(0), 0);

#[derive(Clone, Copy, Default)]
pub struct Limits {
    pub depth: Option<u8>,
    pub soft: Option<Duration>,
    pub hard: Option<Duration>,
    pub game_clock: bool,
}

impl Limits {
    pub fn timed(depth: Option<u8>, movetime: Option<u64>, clock: Option<u64>, inc: u64) -> Self {
        let budget = if let Some(ms) = movetime {
            let hard = ms.saturating_sub((ms / 20).min(10));
            Some((hard - hard / 10, hard))
        } else {
            clock.map(|ms| {
                let remaining = ms.saturating_sub(50);
                let soft = remaining / 35 + inc / 2;
                let hard = (remaining / 12).min(soft.saturating_mul(3));
                (soft, hard)
            })
        };
        Self {
            depth,
            game_clock: movetime.is_none() && clock.is_some(),
            soft: budget.map(|(s, _)| Duration::from_millis(s)),
            hard: budget.map(|(_, h)| Duration::from_millis(h)),
        }
    }
}

pub struct Info<'a> {
    pub depth: u8,
    pub score: i32,
    pub nodes: u64,
    pub hashfull: usize,
    pub elapsed: Duration,
    pub pv: &'a [Move],
}

struct Line {
    moves: [Move; MAX_PLY],
    len: usize,
}
impl Line {
    const NEW: Self = Self {
        moves: [EMPTY; MAX_PLY],
        len: 0,
    };
    fn prepend(&mut self, m: Move, child: &Line) {
        self.len = 1 + child.len;
        self.moves[0] = m;
        self.moves[1..self.len].copy_from_slice(&child.moves[..child.len]);
    }
}

struct Search<'a> {
    start: Instant,
    limits: Limits,
    stop: &'a AtomicBool,
    nodes: u64,
    history: &'a [u64],
    path: [u64; MAX_PLY],
    tt: &'a mut Table,
    killers: [[Move; 2]; MAX_PLY],
    quiet_history: [[[i16; 64]; 64]; 2],
    in_null: bool,
    unstable: bool,
}

fn tactical(m: Move) -> bool {
    m.flags() & Move::CAPTURE != 0 || m.is_promotion()
}

fn first_legal(board: &mut Board, moves: &[Move]) -> Option<Move> {
    for &m in moves {
        if let Some(undo) = board.make_generated(m) {
            board.unmake_move(m, undo);
            return Some(m);
        }
    }
    None
}

impl Search<'_> {
    fn priority(&self, b: &Board, m: Move, hint: Option<Move>, ply: usize) -> i32 {
        if Some(m) == hint {
            return 100_000;
        }
        if tactical(m) {
            let victim = if m.flags() == Move::EP {
                1
            } else if m.flags() & Move::CAPTURE != 0 {
                1 + b.piece_at(m.to()) as i32 % 6
            } else {
                0
            };
            let attacker = b.piece_at(m.from()) as i32 % 6;
            let promo = if m.is_promotion() {
                1 + (m.flags() & 3) as i32
            } else {
                0
            };
            return 50_000 + victim * 100 - attacker * 10 + promo;
        }
        let [first, second] = self.killers[ply];
        if m == first {
            return 40_001;
        }
        if m == second {
            return 40_000;
        }
        self.quiet_history[b.side_to_move() as usize][m.from().index()][m.to().index()] as i32
    }

    fn reward(&mut self, b: &Board, m: Move, ply: usize, depth: u8) {
        let killers = &mut self.killers[ply];
        if killers[0] != m {
            *killers = [m, killers[0]];
        }
        let h =
            &mut self.quiet_history[b.side_to_move() as usize][m.from().index()][m.to().index()];
        let bonus = (i32::from(depth).pow(2) * 16).min(2048);
        *h = (*h as i32 + bonus - bonus * (*h as i32) / 16384) as i16;
    }

    fn repeated(&self, ply: usize, halfmove: u32) -> bool {
        if halfmove < 8 || self.in_null {
            return false;
        }
        self.path[..ply]
            .iter()
            .rev()
            .chain(self.history.iter().rev())
            .take(halfmove as usize)
            .skip(1)
            .step_by(2)
            .filter(|&&key| key == self.path[ply])
            .nth(1)
            .is_some()
    }

    fn interrupted(&self) -> bool {
        if !self.nodes.is_multiple_of(2048) {
            return false;
        }
        if self.stop.load(Ordering::Relaxed) {
            return true;
        }
        let elapsed = self.start.elapsed();
        // Allow a small extension if the root move changed. Never spend the
        // full emergency reserve waiting for an unexpectedly expensive depth.
        self.limits.hard.is_some_and(|t| elapsed >= t)
            || (self.limits.game_clock
                && self.limits.soft.is_some_and(|t| {
                    let extra = if self.unstable {
                        t / 10
                    } else {
                        Duration::ZERO
                    };
                    elapsed >= t + extra
                }))
    }

    // Depth zero enters quiescence. In check all evasions must be searched.
    // None propagates cancellation only after the parent has undone the move.
    fn negamax(
        &mut self,
        b: &mut Board,
        depth: u8,
        ply: usize,
        mut alpha: i32,
        beta: i32,
        pv: &mut Line,
    ) -> Option<i32> {
        if self.interrupted() {
            return None;
        }
        self.nodes += 1;
        pv.len = 0;
        let check = b.in_check(b.side_to_move());
        let mate = -MATE_SCORE + ply as i32;
        self.path[ply] = b.repetition_key();
        let original_alpha = alpha;
        let key = b.hash();
        let pv_node = beta - alpha > 1;
        if b.halfmove() >= 100 || self.repeated(ply, b.halfmove()) {
            if check {
                let moves = b.generate_moves();
                if first_legal(b, moves.as_slice()).is_none() {
                    return Some(mate);
                }
            }
            return Some(0);
        }
        let entry = if depth > 0 { self.tt.probe(key) } else { None };
        // Search PV nodes explicitly to reconstruct the line. Avoid reusing
        // bounds close to a fifty-move draw where the clock affects the result.
        if !pv_node
            && b.halfmove() + u32::from(depth) < 100
            && let Some(score) = entry.and_then(|e| e.cutoff(depth, ply, alpha, beta))
        {
            return Some(score);
        }
        let mut list = b.generate_moves();
        let quiet = depth == 0 && !check;
        let mut best = -INF;
        if quiet || ply == MAX_PLY - 1 {
            if first_legal(b, list.as_slice()).is_none() {
                return Some(if check { mate } else { 0 });
            }
            best = evaluate(b);
            if best >= beta || ply == MAX_PLY - 1 {
                return Some(best);
            }
            alpha = alpha.max(best);
        }
        let us = b.side_to_move();
        let non_pawns = b.occupancy(us).0
            & !(b.pieces(us.piece(Kind::Pawn)).0 | b.pieces(us.piece(Kind::King)).0);
        let mut child = Line::NEW;
        // R = 2. A pass cannot be used to escape check or prove a mate.
        if depth >= 3
            && !pv_node
            && !check
            && non_pawns != 0
            && !self.in_null
            && beta.abs() < MATE_SCORE - MAX_PLY as i32
            && evaluate(b) >= beta
            && first_legal(b, list.as_slice()).is_some()
        {
            let ep = b.make_null();
            self.in_null = true;
            let result = self.negamax(b, depth - 3, ply + 1, -beta, 1 - beta, &mut child);
            self.in_null = false;
            b.unmake_null(ep);
            if -result? >= beta {
                return Some(beta);
            }
        }
        let hint = entry.map(|e| e.best);
        let moves = list.as_mut_slice();
        let mut n = moves.len();
        if quiet {
            n = 0;
            for i in 0..moves.len() {
                if tactical(moves[i]) {
                    moves.swap(i, n);
                    n += 1;
                }
            }
        }
        // Score once, then select only the moves reached before a cutoff.
        let mut scores = [0; 256];
        for (i, &m) in moves[..n].iter().enumerate() {
            scores[i] = self.priority(b, m, hint, ply);
        }
        let mut legal = 0;
        for i in 0..n {
            let mut top = i;
            for j in i + 1..n {
                if scores[j] > scores[top] {
                    top = j;
                }
            }
            scores.swap(i, top);
            moves.swap(i, top);
            let m = moves[i];
            let Some(undo) = b.make_generated(m) else {
                continue;
            };
            legal += 1;
            let next = depth.saturating_sub(1);
            let reduce = depth >= 3
                && legal >= 4
                && !check
                && !tactical(m)
                && !self.killers[ply].contains(&m)
                && !b.in_check(us.other());
            // PVS: scout later moves, verifying reduced fail-highs at full depth.
            // Keep cancellation inside the closure until the board is restored.
            let result = (|| {
                if legal == 1 || depth == 0 {
                    return Some(-self.negamax(b, next, ply + 1, -beta, -alpha, &mut child)?);
                }
                let mut score = -self.negamax(
                    b,
                    next - u8::from(reduce),
                    ply + 1,
                    -alpha - 1,
                    -alpha,
                    &mut child,
                )?;
                if reduce && score > alpha {
                    score = -self.negamax(b, next, ply + 1, -alpha - 1, -alpha, &mut child)?;
                }
                if score > alpha && score < beta {
                    score = -self.negamax(b, next, ply + 1, -beta, -alpha, &mut child)?;
                }
                Some(score)
            })();
            b.unmake_move(m, undo);
            let score = result?;
            if score > best {
                best = score;
                pv.prepend(m, &child);
                alpha = alpha.max(score);
                if alpha >= beta {
                    if depth > 0 && !tactical(m) {
                        self.reward(b, m, ply, depth);
                    }
                    break;
                }
            }
        }
        if best == -INF {
            best = if check { mate } else { 0 };
        }
        if depth > 0 && pv.len > 0 && !self.in_null && b.halfmove() + u32::from(depth) < 100 {
            let bound = if best <= original_alpha {
                Bound::UpperBound
            } else if best >= beta {
                Bound::LowerBound
            } else {
                Bound::Exact
            };
            self.tt.store(key, pv.moves[0], best, depth, bound, ply);
        }
        Some(best)
    }
}

/// History contains the repetition keys before each game move, excluding the current position.
pub fn search(
    board: &mut Board,
    history: &[u64],
    tt: &mut Table,
    limits: Limits,
    stop: &AtomicBool,
    mut report: impl FnMut(Info<'_>),
) -> Option<Move> {
    let mut ctx = Search {
        start: Instant::now(),
        limits,
        stop,
        nodes: 0,
        history,
        path: [0; MAX_PLY],
        tt,
        killers: [[EMPTY; 2]; MAX_PLY],
        quiet_history: [[[0; 64]; 64]; 2],
        in_null: false,
        unstable: false,
    };
    let root = board.generate_moves();
    let mut best = first_legal(board, root.as_slice());
    for depth in 1..=limits.depth.unwrap_or(127).clamp(1, 127) {
        let started = ctx.start.elapsed();
        let mut line = Line::NEW;
        let Some(score) = ctx.negamax(board, depth, 0, -INF, INF, &mut line) else {
            break;
        };
        if line.len > 0 {
            ctx.unstable = depth > 1 && best != Some(line.moves[0]);
            best = Some(line.moves[0]);
        }
        let elapsed = ctx.start.elapsed();
        report(Info {
            depth,
            score,
            nodes: ctx.nodes,
            hashfull: ctx.tt.hashfull(),
            elapsed,
            pv: &line.moves[..line.len],
        });
        if line.len == 0
            || score.abs() >= MATE_SCORE - depth as i32
            || limits.soft.is_some_and(|t| elapsed >= t)
        {
            break;
        }
        // Don't start an iteration unlikely to fit the normal clock budget.
        if limits.game_clock
            && limits
                .soft
                .is_some_and(|t| elapsed + (elapsed - started) * 2 >= t)
        {
            break;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn null_restores_en_passant() {
        let mut b = Board::from_fen("r3k2r/8/8/3pP3/8/8/8/R3K2R w KQkq d6 0 19").unwrap();
        let original = b.clone();
        let ep = b.make_null();
        assert_eq!(b.en_passant(), None);
        assert_eq!(b.hash(), b.recomputed_hash());
        b.unmake_null(ep);
        assert_eq!(b, original);
    }

    #[test]
    fn interrupt_preserves_board_and_last_completed_move() {
        let mut b = Board::from_fen(crate::board::START_FEN).unwrap();
        let original = b.clone();
        let stop = AtomicBool::new(false);
        let mut completed = None;
        let mut tt = Table::new(1);
        let best = search(&mut b, &[], &mut tt, Limits::default(), &stop, |info| {
            completed = info.pv.first().copied();
            if info.depth >= 4 {
                stop.store(true, Ordering::Relaxed);
            }
        });
        assert!(stop.load(Ordering::Relaxed));
        assert_eq!(b, original);
        assert_eq!(best, completed);
        assert!(tt.probe(b.hash()).is_some());
    }
}
