use crate::{
    board::Board,
    eval::evaluate,
    types::{Move, Square},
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
}

impl Limits {
    pub fn timed(
        depth: Option<u8>,
        movetime: Option<u64>,
        clock: Option<u64>,
        inc: u64,
        moves_left: u64,
    ) -> Self {
        let budget = if let Some(ms) = movetime {
            let hard = ms.saturating_sub((ms / 20).min(10));
            Some((hard - hard / 10, hard))
        } else {
            clock.map(|ms| {
                let usable = ms.saturating_sub((ms / 10).min(50));
                let soft = (usable / moves_left.max(1))
                    .saturating_add(inc / 2)
                    .min(usable / 2)
                    .max(1);
                (soft, soft.saturating_mul(3).min(usable))
            })
        };
        Self {
            depth,
            soft: budget.map(|(s, _)| Duration::from_millis(s)),
            hard: budget.map(|(_, h)| Duration::from_millis(h)),
        }
    }
}

pub struct Info<'a> {
    pub depth: u8,
    pub score: i32,
    pub nodes: u64,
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
    previous: Line,
}

fn priority(board: &Board, m: Move, pv: Option<Move>) -> i32 {
    if Some(m) == pv {
        return 10000;
    }
    let mut score = 0;
    if m.flags() & Move::CAPTURE != 0 {
        let victim = if m.flags() == Move::EP {
            0
        } else {
            board.piece_at(m.to()) as i32 % 6
        };
        let attacker = board.piece_at(m.from()) as i32 % 6;
        score = 100 + victim * 10 - attacker;
    }
    if m.is_promotion() {
        score += 200 + (m.flags() & 3) as i32 * 100;
    }
    score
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
    fn repeated(&self, ply: usize, halfmove: u32) -> bool {
        if halfmove < 8 {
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
        self.stop.load(Ordering::Relaxed)
            || (self.nodes.is_multiple_of(256)
                && self.limits.hard.is_some_and(|t| self.start.elapsed() >= t))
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
        let mut list = b.generate_moves();
        if b.halfmove() >= 100 || self.repeated(ply, b.halfmove()) {
            return Some(if check && first_legal(b, list.as_slice()).is_none() {
                mate
            } else {
                0
            });
        }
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
        let hint = self.previous.moves[..self.previous.len].get(ply).copied();
        let moves = list.as_mut_slice();
        let mut n = moves.len();
        if quiet {
            n = 0;
            for i in 0..moves.len() {
                if moves[i].flags() & Move::CAPTURE != 0 || moves[i].is_promotion() {
                    moves.swap(i, n);
                    n += 1;
                }
            }
        }
        moves[..n].sort_unstable_by_key(|&m| -priority(b, m, hint));
        let mut child = Line::NEW;
        for &m in &moves[..n] {
            let Some(undo) = b.make_generated(m) else {
                continue;
            };
            let result = self.negamax(
                b,
                depth.saturating_sub(1),
                ply + 1,
                -beta,
                -alpha,
                &mut child,
            );
            b.unmake_move(m, undo);
            let score = -result?;
            if score > best {
                best = score;
                pv.prepend(m, &child);
                alpha = alpha.max(score);
                if alpha >= beta {
                    break;
                }
            }
        }
        if best == -INF {
            best = if check { mate } else { 0 };
        }
        Some(best)
    }
}

/// History contains the repetition keys before each game move, excluding the current position.
pub fn search(
    board: &mut Board,
    history: &[u64],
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
        previous: Line::NEW,
    };
    let root = board.generate_moves();
    let mut best = first_legal(board, root.as_slice());
    for depth in 1..=limits.depth.unwrap_or(127).clamp(1, 127) {
        let mut line = Line::NEW;
        let Some(score) = ctx.negamax(board, depth, 0, -INF, INF, &mut line) else {
            break;
        };
        if line.len > 0 {
            best = Some(line.moves[0]);
        }
        let elapsed = ctx.start.elapsed();
        report(Info {
            depth,
            score,
            nodes: ctx.nodes,
            elapsed,
            pv: &line.moves[..line.len],
        });
        if line.len == 0
            || score.abs() >= MATE_SCORE - depth as i32
            || limits.soft.is_some_and(|t| elapsed >= t)
        {
            break;
        }
        ctx.previous = line;
    }
    best
}
