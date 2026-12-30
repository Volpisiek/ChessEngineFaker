use crate::{
    board::Board,
    eval::evaluate,
    see,
    tt::{Bound, Table},
    types::{Kind, Move},
};
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

pub const MATE_SCORE: i32 = 30000;
const INF: i32 = 32000;
pub const MAX_PLY: usize = 128;
pub const DEFAULT_THREADS: usize = 1;
pub const MAX_THREADS: usize = 64;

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
                let soft = (remaining / 28 + inc / 2).min(remaining / 2);
                let hard = (remaining / 12).max(soft).min(soft.saturating_mul(3));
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
        moves: [Move::EMPTY; MAX_PLY],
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
    extra_stop: Option<&'a AtomicBool>,
    shared_nodes: Option<&'a AtomicU64>,
    reported_nodes: u64,
    thread_id: usize,
    nodes: u64,
    history: &'a [u64],
    path: [u64; MAX_PLY],
    tt: &'a Table,
    killers: [[Move; 2]; MAX_PLY],
    counters: [[Move; 64]; 12],
    previous: [Option<(usize, usize)>; MAX_PLY],
    quiet_history: [[[i16; 64]; 64]; 2],
    unstable: bool,
    root_depth: u8,
    draw_path: [bool; MAX_PLY],
    poll_mask: u64,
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
    fn priority(&self, b: &Board, m: Move, ply: usize) -> i32 {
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
            return 50_000 + victim * 100 - attacker * 10 + promo * 125;
        }
        let [first, second] = self.killers[ply];
        if m == first {
            return 40_001;
        }
        if m == second {
            return 40_000;
        }
        if let Some((piece, to)) = self.previous[ply]
            && self.counters[piece][to] == m
        {
            return 39_999;
        }
        self.quiet_history[b.side_to_move() as usize][m.from().index()][m.to().index()] as i32
    }

    fn reward(&mut self, b: &Board, m: Move, ply: usize, depth: u8) {
        let killers = &mut self.killers[ply];
        if killers[0] != m {
            *killers = [m, killers[0]];
        }
        self.update_history(b, m, depth, 16);
        if let Some((piece, to)) = self.previous[ply] {
            self.counters[piece][to] = m;
        }
    }

    fn update_history(&mut self, b: &Board, m: Move, depth: u8, scale: i32) {
        let h =
            &mut self.quiet_history[b.side_to_move() as usize][m.from().index()][m.to().index()];
        let bonus = (i32::from(depth).pow(2) * scale).clamp(-2048, 2048);
        *h = (*h as i32 + bonus - bonus.abs() * (*h as i32) / 16384) as i16;
    }

    fn repeated(&self, ply: usize, halfmove: u32) -> bool {
        let min_halfmove = if ply == 0 { 8 } else { 4 };
        if halfmove < min_halfmove {
            return false;
        }
        let mut matches = self.path[..ply]
            .iter()
            .rev()
            .chain(self.history.iter().rev())
            .take(halfmove as usize)
            .skip(1)
            .step_by(2)
            .filter(|&&key| key == self.path[ply]);
        if ply == 0 {
            matches.nth(1).is_some()
        } else {
            matches.next().is_some()
        }
    }

    #[inline]
    fn flush_nodes(&mut self) {
        if let Some(shared) = self.shared_nodes {
            let delta = self.nodes - self.reported_nodes;
            if delta > 0 {
                shared.fetch_add(delta, Ordering::Relaxed);
                self.reported_nodes = self.nodes;
            }
        }
    }

    fn interrupted(&mut self) -> bool {
        if self.nodes & self.poll_mask != 0 {
            return false;
        }
        self.flush_nodes();
        if self.stop.load(Ordering::Relaxed)
            || self.extra_stop.is_some_and(|s| s.load(Ordering::Relaxed))
        {
            return true;
        }
        if self.thread_id != 0 {
            return false;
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
    #[allow(clippy::too_many_arguments)]
    fn negamax(
        &mut self,
        b: &mut Board,
        depth: u8,
        ply: usize,
        mut alpha: i32,
        beta: i32,
        allow_null: bool,
        pv: &mut Line,
    ) -> Option<i32> {
        if self.interrupted() {
            return None;
        }
        self.nodes += 1;
        pv.len = 0;
        let check = b.in_check(b.side_to_move());
        self.draw_path[ply] = false;
        // Limit consecutive extensions, including checking cycles.
        let extend =
            check && depth > 0 && ply + usize::from(depth) < usize::from(self.root_depth) + 2;
        let depth = depth + u8::from(extend);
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
            self.draw_path[ply] = true;
            return Some(0);
        }
        let entry = self.tt.probe(key);
        // Internal iterative reduction when no hash move can guide the search.
        let depth = depth - u8::from(depth >= 4 && entry.is_none() && !check);
        // Search PV nodes explicitly to reconstruct the line. Avoid reusing
        // bounds close to a fifty-move draw where the clock affects the result.
        if !pv_node
            && b.halfmove() + u32::from(depth) < 100
            && let Some(score) = entry.and_then(|e| e.cutoff(depth, ply, alpha, beta))
        {
            return Some(score);
        }
        let us = b.side_to_move();
        let non_pawns = b.occupancy(us).0
            & !(b.pieces(us.piece(Kind::Pawn)).0 | b.pieces(us.piece(Kind::King)).0);
        let quiet = depth == 0 && !check;
        let mut best = -INF;
        if ply == MAX_PLY - 1 {
            let moves = b.generate_moves();
            if first_legal(b, moves.as_slice()).is_none() {
                return Some(if check { mate } else { 0 });
            }
            return Some(if check { 0 } else { evaluate(b) });
        }
        let prune = !pv_node
            && !check
            && non_pawns != 0
            && beta.abs() < MATE_SCORE - MAX_PLY as i32
            && b.halfmove() < 90;
        let static_eval = if quiet || prune { evaluate(b) } else { 0 };
        let safe_push = (quiet || (prune && static_eval >= beta)) && b.safe_pawn_push();
        if quiet && safe_push && static_eval >= beta {
            return Some(static_eval);
        }
        let reverse_futility =
            prune && (1..=3).contains(&depth) && static_eval - 95 * i32::from(depth) >= beta;
        if reverse_futility && safe_push {
            return Some(beta);
        }
        let mut list = if quiet {
            b.generate_tactical()
        } else {
            b.generate_moves()
        };
        if quiet {
            if !safe_push && first_legal(b, list.as_slice()).is_none() {
                let all = b.generate_moves();
                return Some(if first_legal(b, all.as_slice()).is_none() {
                    0
                } else {
                    static_eval
                });
            }
            best = static_eval;
            if best >= beta {
                return Some(best);
            }
            alpha = alpha.max(best);
        }
        // Reverse futility only with a legal move, away from mate and zugzwang.
        if reverse_futility && first_legal(b, list.as_slice()).is_some() {
            return Some(beta);
        }
        let mut child = Line::NEW;
        // R = 2. A pass cannot be used to escape check or prove a mate.
        if depth >= 3
            && prune
            && (non_pawns.count_ones() >= 2
                || non_pawns
                    & (b.pieces(us.piece(Kind::Rook)).0 | b.pieces(us.piece(Kind::Queen)).0)
                    != 0)
            && allow_null
            && static_eval >= beta
            && (safe_push || first_legal(b, list.as_slice()).is_some())
        {
            let ep = b.make_null();
            self.previous[ply + 1] = None;
            let result = self.negamax(b, depth - 3, ply + 1, -beta, 1 - beta, false, &mut child);
            b.unmake_null(ep);
            if -result? >= beta {
                return Some(beta);
            }
        }
        let hint = entry.map(|e| e.best).filter(|&m| m != Move::EMPTY);
        let moves = list.as_mut_slice();
        let n = moves.len();
        if n == 0 && quiet {
            return Some(best);
        }
        // A TT cutoff often makes scoring the other moves unnecessary.
        let tt_first = hint.and_then(|m| moves[..n].iter().position(|&x| x == m));
        if let Some(i) = tt_first {
            moves.swap(0, i);
        }
        let score_from = usize::from(tt_first.is_some());
        let mut scores = [0; 256];
        let mut scored = false;
        let mut legal = 0;
        let mut tried = [Move::EMPTY; 32];
        let mut tried_count = 0;
        let mut quiet_count = 0;
        let lmp_limit = 3 + usize::from(depth).pow(2);
        for i in 0..n {
            let m = loop {
                if i >= score_from {
                    if !scored {
                        for j in i..n {
                            scores[j] = self.priority(b, moves[j], ply);
                        }
                        scored = true;
                    }
                    let mut top = i;
                    for j in i + 1..n {
                        if scores[j] > scores[top] {
                            top = j;
                        }
                    }
                    scores.swap(i, top);
                    moves.swap(i, top);
                }
                let cand = moves[i];
                if i >= score_from
                    && scores[i] >= 50_000
                    && cand.flags() & Move::CAPTURE != 0
                    && !cand.is_promotion()
                {
                    let attacker = b.piece_at(cand.from()) as usize % 6;
                    let victim = if cand.flags() == Move::EP {
                        0
                    } else {
                        b.piece_at(cand.to()) as usize % 6
                    };
                    if (attacker > victim || !(8..56).contains(&cand.to().index()))
                        && see::losing(b, cand)
                    {
                        if quiet {
                            scores[i] = -100_000;
                            break cand;
                        }
                        scores[i] -= 100_000;
                        continue;
                    }
                }
                break cand;
            };
            let is_quiet = !tactical(m);
            // The TT move bypasses scoring. Never filter check evasions.
            if quiet
                && m.flags() & Move::CAPTURE != 0
                && !m.is_promotion()
                && (if i < score_from {
                    see::losing(b, m)
                } else {
                    scores[i] < 0
                })
            {
                continue;
            }
            let lmp = prune
                && (1..=3).contains(&depth)
                && is_quiet
                && quiet_count >= lmp_limit
                && m.flags() != Move::CASTLE
                && !self.killers[ply].contains(&m);
            let futility = prune
                && legal > 0
                && (1..=2).contains(&depth)
                && is_quiet
                && m.flags() != Move::CASTLE
                && b.piece_at(m.from()) != us.piece(Kind::Pawn)
                && static_eval + 110 * i32::from(depth) <= alpha;
            let delta = quiet
                && !m.is_promotion()
                && non_pawns != 0
                && alpha.abs() < MATE_SCORE - MAX_PLY as i32
                && static_eval
                    + 200
                    + if m.flags() == Move::EP {
                        100
                    } else {
                        [100, 340, 365, 500, 1025, 0][b.piece_at(m.to()) as usize % 6]
                    }
                    < alpha;
            let Some(undo) = b.make_generated(m) else {
                continue;
            };
            if (lmp || futility || delta) && !b.in_check(us.other()) {
                b.unmake_move(m, undo);
                continue;
            }
            legal += 1;
            quiet_count += usize::from(is_quiet);
            self.previous[ply + 1] = Some((b.piece_at(m.to()) as usize, m.to().index()));
            let next = depth.saturating_sub(1);
            let reduce = depth >= 3
                && ply != 0
                && (!pv_node || depth >= 5)
                && alpha.abs() < MATE_SCORE - MAX_PLY as i32
                && legal >= 4
                && !check
                && is_quiet
                && m.flags() != Move::CASTLE
                && !self.killers[ply].contains(&m)
                && !b.in_check(us.other());
            // PVS: scout later moves, verifying reduced fail-highs at full depth.
            // Keep cancellation inside the closure until the board is restored.
            let result = (|| {
                if legal == 1 || depth == 0 {
                    return Some(-self.negamax(
                        b,
                        next,
                        ply + 1,
                        -beta,
                        -alpha,
                        true,
                        &mut child,
                    )?);
                }
                let reduction = if reduce && !pv_node && depth >= 5 && legal >= 9 {
                    2
                } else {
                    u8::from(reduce)
                };
                let mut score = -self.negamax(
                    b,
                    next - reduction,
                    ply + 1,
                    -alpha - 1,
                    -alpha,
                    true,
                    &mut child,
                )?;
                if reduce && score > alpha {
                    score =
                        -self.negamax(b, next, ply + 1, -alpha - 1, -alpha, true, &mut child)?;
                }
                if score > alpha && score < beta {
                    score = -self.negamax(b, next, ply + 1, -beta, -alpha, true, &mut child)?;
                }
                Some(score)
            })();
            b.unmake_move(m, undo);
            let score = result?;
            // A score depending on repetition or the move clock is not reusable.
            self.draw_path[ply] |= self.draw_path[ply + 1];
            if score > best {
                best = score;
                pv.prepend(m, &child);
                alpha = alpha.max(score);
                if alpha >= beta {
                    if depth > 0 && !tactical(m) {
                        self.reward(b, m, ply, depth);
                        for &earlier in &tried[..tried_count] {
                            self.update_history(b, earlier, depth, -6);
                        }
                    }
                    break;
                }
            }
            if depth > 0 && is_quiet && tried_count < tried.len() {
                tried[tried_count] = m;
                tried_count += 1;
            }
        }
        if best == -INF {
            best = if check { mate } else { 0 };
        }
        if pv.len > 0 && !self.draw_path[ply] && b.halfmove() + u32::from(depth) < 100 {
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

#[allow(clippy::too_many_arguments)]
fn search_worker(
    board: &mut Board,
    history: &[u64],
    tt: &Table,
    limits: Limits,
    thread_id: usize,
    stop: &AtomicBool,
    extra_stop: Option<&AtomicBool>,
    shared_nodes: Option<&AtomicU64>,
    mut report: impl FnMut(Info<'_>),
) -> Option<Move> {
    let mut ctx = Search {
        start: Instant::now(),
        limits,
        stop,
        extra_stop,
        shared_nodes,
        reported_nodes: 0,
        thread_id,
        nodes: 0,
        history,
        path: [0; MAX_PLY],
        tt,
        killers: [[Move::EMPTY; 2]; MAX_PLY],
        counters: [[Move::EMPTY; 64]; 12],
        previous: [None; MAX_PLY],
        quiet_history: [[[0; 64]; 64]; 2],
        unstable: false,
        root_depth: 0,
        draw_path: [false; MAX_PLY],
        poll_mask: if limits.hard.is_some_and(|t| t <= Duration::from_millis(250)) {
            63
        } else {
            1023
        },
    };
    let root = board.generate_moves();
    let mut best = first_legal(board, root.as_slice());
    let mut previous: i32 = 0;
    let max_depth = limits.depth.unwrap_or(127).clamp(1, 127);
    let base_radius = 24 + (thread_id % 3) as i32 * 10;
    'iteration: for depth in 1..=max_depth {
        if thread_id > 0
            && depth >= 2
            && depth < max_depth
            && (usize::from(depth) + thread_id).is_multiple_of(2 + (thread_id & 1))
        {
            continue;
        }
        let started = ctx.start.elapsed();
        let mut line = Line::NEW;
        ctx.root_depth = depth;
        let mut radius = if depth >= 5 && previous.abs() < MATE_SCORE - MAX_PLY as i32 {
            base_radius
        } else {
            2 * INF
        };
        let score = loop {
            if stop.load(Ordering::Relaxed)
                || extra_stop.is_some_and(|s| s.load(Ordering::Relaxed))
                || (thread_id == 0 && limits.hard.is_some_and(|t| ctx.start.elapsed() >= t))
            {
                break 'iteration;
            }
            let alpha = (previous - radius).max(-INF);
            let beta = (previous + radius).min(INF);
            let Some(value) = ctx.negamax(board, depth, 0, alpha, beta, true, &mut line) else {
                break 'iteration;
            };
            if value > alpha && value < beta {
                break value;
            }
            radius = if radius >= 96 { 2 * INF } else { radius * 2 };
        };
        let prev_score = previous;
        previous = score;
        if line.len > 0 {
            let move_changed = depth > 1 && best != Some(line.moves[0]);
            let score_dropped = depth > 1
                && prev_score.abs() < MATE_SCORE - MAX_PLY as i32
                && score + 30 <= prev_score;
            ctx.unstable = move_changed || score_dropped;
            best = Some(line.moves[0]);
        }
        if thread_id == 0 {
            ctx.flush_nodes();
            let elapsed = ctx.start.elapsed();
            let nodes = shared_nodes
                .map(|n| n.load(Ordering::Relaxed))
                .unwrap_or(ctx.nodes);
            report(Info {
                depth,
                score,
                nodes,
                hashfull: ctx.tt.hashfull(),
                elapsed,
                pv: &line.moves[..line.len],
            });
            if line.len == 0 || score.abs() >= MATE_SCORE - depth as i32 {
                break;
            }
            if let Some(soft) = limits.soft {
                if limits.game_clock {
                    let budget = if ctx.unstable {
                        let extended = soft.saturating_mul(5) / 4;
                        limits.hard.map_or(extended, |h| extended.min(h))
                    } else {
                        soft * 3 / 4
                    };
                    if elapsed >= budget || elapsed + (elapsed - started) * 3 >= budget {
                        break;
                    }
                } else if elapsed >= soft {
                    break;
                }
            }
        } else if line.len == 0 || score.abs() >= MATE_SCORE - depth as i32 {
            break;
        }
    }
    ctx.flush_nodes();
    best
}

/// History contains the repetition keys before each game move, excluding the current position.
pub fn search(
    board: &mut Board,
    history: &[u64],
    tt: &Table,
    limits: Limits,
    stop: &AtomicBool,
    report: impl FnMut(Info<'_>),
) -> Option<Move> {
    tt.new_search();
    search_worker(board, history, tt, limits, 0, stop, None, None, report)
}

/// Lazy SMP search sharing a lockless transposition table across worker threads.
pub fn search_smp(
    board: &mut Board,
    history: &[u64],
    tt: &Table,
    limits: Limits,
    threads: usize,
    stop: &AtomicBool,
    report: impl FnMut(Info<'_>),
) -> Option<Move> {
    let threads = threads.clamp(1, MAX_THREADS);
    tt.new_search();
    if threads == 1 {
        return search_worker(board, history, tt, limits, 0, stop, None, None, report);
    }
    let helpers_stop = AtomicBool::new(false);
    let total_nodes = AtomicU64::new(0);
    let helper_limits = Limits {
        depth: limits.depth,
        ..Limits::default()
    };
    let root_board = board.clone();
    thread::scope(|scope| {
        for tid in 1..threads {
            let mut helper_board = root_board.clone();
            let h_stop = &helpers_stop;
            let nodes = &total_nodes;
            thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    search_worker(
                        &mut helper_board,
                        history,
                        tt,
                        helper_limits,
                        tid,
                        stop,
                        Some(h_stop),
                        Some(nodes),
                        |_| {},
                    );
                })
                .expect("cannot start helper search thread");
        }
        let best = search_worker(
            board,
            history,
            tt,
            limits,
            0,
            stop,
            None,
            Some(&total_nodes),
            report,
        );
        helpers_stop.store(true, Ordering::Relaxed);
        best
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_clock_budgets() {
        for (ms, inc, soft) in [
            (60000, 0, 2141),
            (120000, 1000, 4783),
            (180000, 0, 6426),
            (2000, 1000, 569),
            (40, 1000, 0),
        ] {
            let l = Limits::timed(None, None, Some(ms), inc);
            assert_eq!(l.soft, Some(Duration::from_millis(soft)));
            assert!(
                l.hard >= l.soft
                    && l.hard.unwrap().as_millis() <= u128::from(ms.saturating_sub(50))
            );
        }
    }

    #[test]
    fn clock_draw_is_not_cached() {
        let mut b = Board::from_fen("7k/8/8/8/8/8/3Q4/4K3 w - - 99 50").unwrap();
        let tt = Table::new(1);
        let limits = Limits {
            depth: Some(2),
            ..Limits::default()
        };
        search(&mut b, &[], &tt, limits, &AtomicBool::new(false), |i| {
            assert_eq!(i.score, 0)
        });
        assert!(tt.probe(b.hash()).is_none());
    }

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
        let tt = Table::new(1);
        let best = search(&mut b, &[], &tt, Limits::default(), &stop, |info| {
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

    #[test]
    fn avoids_v102_qc7_blunder() {
        let mut b =
            Board::from_fen("r3k2r/1p1b3p/2q3p1/p2Pp2B/4p3/4B3/3N1PPP/n2QR1K1 b - - 0 21").unwrap();
        let tt = Table::new(4);
        let limits = Limits {
            depth: Some(10),
            ..Limits::default()
        };
        let best = search(&mut b, &[], &tt, limits, &AtomicBool::new(false), |_| {});
        let mv = best.expect("expected legal bestmove").to_string();
        assert_ne!(mv, "c6c7", "regressed into v1.0.2 Qc7 blunder");
        assert_ne!(mv, "a5a4", "returned fallback first legal move");
    }

    #[test]
    fn tt_collision_illegal_move_is_ignored() {
        let mut b = Board::from_fen(crate::board::START_FEN).unwrap();
        let tt = Table::new(1);
        let illegal = Move::from_raw(0xFFFF);
        tt.store(b.hash(), illegal, 0, 1, Bound::LowerBound, 0);
        let limits = Limits {
            depth: Some(3),
            ..Limits::default()
        };
        let best = search(&mut b, &[], &tt, limits, &AtomicBool::new(false), |_| {}).unwrap();
        assert!(b.make_move(best).is_some());
    }

    #[test]
    fn smp_search_returns_legal_move_and_preserves_board() {
        let mut b = Board::from_fen(crate::board::START_FEN).unwrap();
        let original = b.clone();
        let tt = Table::new(4);
        let limits = Limits {
            depth: Some(5),
            ..Limits::default()
        };
        let best = search_smp(&mut b, &[], &tt, limits, 4, &AtomicBool::new(false), |_| {})
            .expect("expected legal bestmove");
        assert_eq!(b, original);
        assert!(b.make_move(best).is_some());
    }
}
