use crate::{
    board::Board,
    eval::evaluate,
    movegen::MoveList,
    see,
    tt::{Bound, Table},
    types::{Kind, Move},
};
use std::{
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

static LMR: LazyLock<[[u8; 64]; 64]> = LazyLock::new(|| {
    let mut table = [[0u8; 64]; 64];
    for (d, row) in table.iter_mut().enumerate().skip(3) {
        for (m, cell) in row.iter_mut().enumerate().skip(2) {
            *cell = (0.75 + (d as f64).ln() * (m as f64).ln() / 2.25)
                .floor()
                .max(0.0) as u8;
        }
    }
    table
});

pub const MATE_SCORE: i32 = 30000;
const INF: i32 = 32000;
pub const MAX_PLY: usize = 128;
pub const MATE_BOUND: i32 = MATE_SCORE - 2 * MAX_PLY as i32;
pub const DEFAULT_THREADS: usize = 1;
pub const MAX_THREADS: usize = 64;
const MAX_HIST: i32 = 16384;
const PAWN_CORR_SIZE: usize = 16384;
const PAWN_CORR_MASK: usize = PAWN_CORR_SIZE - 1;
const PAWN_CORR_LIMIT: i32 = 16384;
type PawnCorr = [[i16; PAWN_CORR_SIZE]; 2];
type ContHist = [[[[i16; 64]; 6]; 64]; 6];

fn new_pawn_corr() -> Box<PawnCorr> {
    vec![[0i16; PAWN_CORR_SIZE]; 2]
        .into_boxed_slice()
        .try_into()
        .expect("pawn correction table allocation size")
}

fn new_cont_hist() -> Box<ContHist> {
    vec![[[[0i16; 64]; 6]; 64]; 6]
        .into_boxed_slice()
        .try_into()
        .expect("continuation history allocation size")
}

/// Persistent per-game search heuristics decayed across `go` calls and cleared on `ucinewgame`.
#[derive(Clone)]
pub struct SearchState {
    quiet_history: [[[i16; 64]; 64]; 2],
    capture_history: [[[i16; 6]; 64]; 12],
    counters: [[Move; 64]; 12],
    pawn_corr: Box<PawnCorr>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self::new()
    }
}

impl SearchState {
    pub fn new() -> Self {
        Self {
            quiet_history: [[[0; 64]; 64]; 2],
            capture_history: [[[0; 6]; 64]; 12],
            counters: [[Move::EMPTY; 64]; 12],
            pawn_corr: new_pawn_corr(),
        }
    }

    pub fn clear(&mut self) {
        self.quiet_history = [[[0; 64]; 64]; 2];
        self.capture_history = [[[0; 6]; 64]; 12];
        self.counters = [[Move::EMPTY; 64]; 12];
        for side in self.pawn_corr.iter_mut() {
            side.fill(0);
        }
    }

    pub fn decay(&mut self) {
        for side in &mut self.quiet_history {
            for from in side {
                for entry in from {
                    *entry >>= 1;
                }
            }
        }
        for piece in &mut self.capture_history {
            for to in piece {
                for entry in to {
                    *entry >>= 1;
                }
            }
        }
        for side in self.pawn_corr.iter_mut() {
            for entry in side.iter_mut() {
                *entry >>= 1;
            }
        }
    }
}

#[inline]
fn update_gravity(entry: &mut i16, bonus: i32) {
    let b = bonus.clamp(-MAX_HIST, MAX_HIST);
    let v = *entry as i32;
    *entry = (v + b - v * b.abs() / MAX_HIST) as i16;
}

#[inline]
fn capture_victim(b: &Board, m: Move) -> usize {
    if m.flags() == Move::EP {
        0
    } else if m.flags() & Move::CAPTURE != 0 {
        b.piece_at(m.to()) as usize % 6
    } else {
        0
    }
}

#[derive(Clone, Copy, Default)]
pub struct Limits {
    pub depth: Option<u8>,
    pub nodes: Option<u64>,
    pub soft: Option<Duration>,
    pub hard: Option<Duration>,
    pub game_clock: bool,
}

impl Limits {
    pub fn timed(depth: Option<u8>, movetime: Option<u64>, clock: Option<u64>, inc: u64) -> Self {
        let budget = if let Some(ms) = movetime {
            let hard = ms.saturating_sub((ms / 20).min(10)).max(u64::from(ms > 0));
            Some((hard - hard / 10, hard))
        } else {
            clock.map(|ms| {
                let remaining = ms.saturating_sub(50);
                let soft = (remaining / 28 + inc * 3 / 4).min(remaining / 2);
                let hard = (remaining / 12)
                    .max(soft)
                    .min(soft.saturating_mul(3))
                    .max(u64::from(ms > 0));
                (soft, hard)
            })
        };
        Self {
            depth,
            nodes: None,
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
    capture_history: [[[i16; 6]; 64]; 12],
    cont_hist: Box<ContHist>,
    pawn_corr: Box<PawnCorr>,
    eval_stack: [i32; MAX_PLY],
    unstable: bool,
    root_depth: u8,
    draw_path: [bool; MAX_PLY],
    poll_mask: u64,
}

fn tactical(m: Move) -> bool {
    m.flags() & Move::CAPTURE != 0 || m.is_promotion()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    TtMove,
    GenTactical,
    GoodTactical,
    Killer1,
    Killer2,
    Counter,
    GenQuiet,
    Quiet,
    BadTactical,
    Done,
}

/// Allocation-free staged move picker on the stack.
/// Defers quiet generation and scoring until TT, good captures, killers, and counter fail.
struct MovePicker {
    stage: Stage,
    tt_move: Move,
    killers: [Move; 2],
    counter: Move,
    list: MoveList,
    scores: [i32; 256],
    idx: usize,
    bad: [Move; 64],
    bad_len: usize,
    bad_idx: usize,
}

impl MovePicker {
    fn new(tt_move: Move, killers: [Move; 2], counter: Move) -> Self {
        Self {
            stage: Stage::TtMove,
            tt_move,
            killers,
            counter,
            list: MoveList::default(),
            scores: [0; 256],
            idx: 0,
            bad: [Move::EMPTY; 64],
            bad_len: 0,
            bad_idx: 0,
        }
    }

    fn next(
        &mut self,
        b: &Board,
        history: &[[[i16; 64]; 64]; 2],
        cap_history: &[[[i16; 6]; 64]; 12],
        cont_hist: &ContHist,
        prev1: Option<(usize, usize)>,
        prev2: Option<(usize, usize)>,
    ) -> Option<Move> {
        loop {
            match self.stage {
                Stage::TtMove => {
                    self.stage = Stage::GenTactical;
                    if self.tt_move != Move::EMPTY && b.is_pseudo_legal(self.tt_move) {
                        return Some(self.tt_move);
                    }
                }
                Stage::GenTactical => {
                    self.list = b.generate_tactical();
                    let moves = self.list.as_slice();
                    for (j, &m) in moves.iter().enumerate() {
                        let mut score = Search::tactical_priority(b, m);
                        if m.flags() & Move::CAPTURE != 0 {
                            let piece = b.piece_at(m.from()) as usize;
                            if piece < 12 {
                                score +=
                                    cap_history[piece][m.to().index()][capture_victim(b, m)] as i32;
                            }
                        }
                        self.scores[j] = score;
                    }
                    self.idx = 0;
                    self.stage = Stage::GoodTactical;
                }
                Stage::GoodTactical => {
                    let moves = self.list.as_mut_slice();
                    let n = moves.len();
                    if self.idx >= n {
                        self.stage = Stage::Killer1;
                        continue;
                    }
                    let mut top = self.idx;
                    for j in self.idx + 1..n {
                        if self.scores[j] > self.scores[top] {
                            top = j;
                        }
                    }
                    self.scores.swap(self.idx, top);
                    moves.swap(self.idx, top);
                    let m = moves[self.idx];
                    self.idx += 1;
                    if m == self.tt_move {
                        continue;
                    }
                    if m.flags() & Move::CAPTURE != 0 && !m.is_promotion() {
                        let attacker = b.piece_at(m.from()) as usize % 6;
                        let victim = if m.flags() == Move::EP {
                            0
                        } else {
                            b.piece_at(m.to()) as usize % 6
                        };
                        if (attacker > victim || !(8..56).contains(&m.to().index()))
                            && see::losing(b, m)
                        {
                            if self.bad_len < self.bad.len() {
                                self.bad[self.bad_len] = m;
                                self.bad_len += 1;
                                continue;
                            }
                            return Some(m);
                        }
                    }
                    return Some(m);
                }
                Stage::Killer1 => {
                    self.stage = Stage::Killer2;
                    let m = self.killers[0];
                    if m != Move::EMPTY && m != self.tt_move && !tactical(m) && b.is_pseudo_legal(m)
                    {
                        return Some(m);
                    }
                }
                Stage::Killer2 => {
                    self.stage = Stage::Counter;
                    let m = self.killers[1];
                    if m != Move::EMPTY
                        && m != self.tt_move
                        && m != self.killers[0]
                        && !tactical(m)
                        && b.is_pseudo_legal(m)
                    {
                        return Some(m);
                    }
                }
                Stage::Counter => {
                    self.stage = Stage::GenQuiet;
                    let m = self.counter;
                    if m != Move::EMPTY
                        && m != self.tt_move
                        && m != self.killers[0]
                        && m != self.killers[1]
                        && !tactical(m)
                        && b.is_pseudo_legal(m)
                    {
                        return Some(m);
                    }
                }
                Stage::GenQuiet => {
                    self.list = b.generate_quiets();
                    let side = b.side_to_move() as usize;
                    let moves = self.list.as_slice();
                    for (j, &m) in moves.iter().enumerate() {
                        let mut score = history[side][m.from().index()][m.to().index()] as i32;
                        let cur_p = b.piece_at(m.from()) as usize % 6;
                        let to = m.to().index();
                        let c1 = prev1
                            .map(|(pp, pt)| cont_hist[pp % 6][pt][cur_p][to] as i32)
                            .unwrap_or(0);
                        let c2 = prev2
                            .map(|(pp, pt)| cont_hist[pp % 6][pt][cur_p][to] as i32)
                            .unwrap_or(0);
                        score += (c1 + c2) / 2;
                        self.scores[j] = score;
                    }
                    self.idx = 0;
                    self.stage = Stage::Quiet;
                }
                Stage::Quiet => {
                    let moves = self.list.as_mut_slice();
                    let n = moves.len();
                    if self.idx >= n {
                        self.stage = Stage::BadTactical;
                        continue;
                    }
                    let mut top = self.idx;
                    for j in self.idx + 1..n {
                        if self.scores[j] > self.scores[top] {
                            top = j;
                        }
                    }
                    self.scores.swap(self.idx, top);
                    moves.swap(self.idx, top);
                    let m = moves[self.idx];
                    self.idx += 1;
                    if m == self.tt_move
                        || m == self.killers[0]
                        || m == self.killers[1]
                        || m == self.counter
                    {
                        continue;
                    }
                    return Some(m);
                }
                Stage::BadTactical => {
                    if self.bad_idx < self.bad_len {
                        let m = self.bad[self.bad_idx];
                        self.bad_idx += 1;
                        return Some(m);
                    }
                    self.stage = Stage::Done;
                }
                Stage::Done => return None,
            }
        }
    }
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
            let mut score = Self::tactical_priority(b, m);
            if m.flags() & Move::CAPTURE != 0 {
                let piece = b.piece_at(m.from()) as usize;
                if piece < 12 {
                    score +=
                        self.capture_history[piece][m.to().index()][capture_victim(b, m)] as i32;
                }
            }
            return score;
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
        self.update_history(b, m, ply, depth, 16);
        if let Some((piece, to)) = self.previous[ply] {
            self.counters[piece][to] = m;
        }
    }

    fn update_history(&mut self, b: &Board, m: Move, ply: usize, depth: u8, scale: i32) {
        let bonus = (i32::from(depth).pow(2) * scale).clamp(-2048, 2048);
        let h =
            &mut self.quiet_history[b.side_to_move() as usize][m.from().index()][m.to().index()];
        update_gravity(h, bonus);
        let cur_p = b.piece_at(m.from()) as usize;
        if cur_p < 12 {
            let cp = cur_p % 6;
            let to = m.to().index();
            if let Some((pp, pt)) = self.previous[ply] {
                update_gravity(&mut self.cont_hist[pp % 6][pt][cp][to], bonus);
            }
            if ply >= 1
                && let Some((pp, pt)) = self.previous[ply - 1]
            {
                update_gravity(&mut self.cont_hist[pp % 6][pt][cp][to], bonus);
            }
        }
    }

    #[inline]
    fn correct_eval(&self, b: &Board, raw: i32) -> i32 {
        let side = b.side_to_move() as usize;
        let idx = (b.pawn_hash() as usize) & PAWN_CORR_MASK;
        let corr = self.pawn_corr[side][idx] as i32 / 256;
        (raw + corr).clamp(-(MATE_BOUND - 1), MATE_BOUND - 1)
    }

    #[inline]
    fn cont_score(&self, b: &Board, m: Move, ply: usize) -> i32 {
        let cur_p = b.piece_at(m.from()) as usize;
        if cur_p >= 12 {
            return 0;
        }
        let cp = cur_p % 6;
        let to = m.to().index();
        let c1 = self.previous[ply]
            .map(|(pp, pt)| self.cont_hist[pp % 6][pt][cp][to] as i32)
            .unwrap_or(0);
        let c2 = if ply >= 1 {
            self.previous[ply - 1]
                .map(|(pp, pt)| self.cont_hist[pp % 6][pt][cp][to] as i32)
                .unwrap_or(0)
        } else {
            0
        };
        c1 + c2
    }

    fn update_capture_history(&mut self, b: &Board, m: Move, depth: u8, scale: i32) {
        if m.flags() & Move::CAPTURE != 0 {
            let piece = b.piece_at(m.from()) as usize;
            if piece < 12 {
                let victim = capture_victim(b, m);
                let bonus = (i32::from(depth).pow(2) * scale).clamp(-2048, 2048);
                update_gravity(
                    &mut self.capture_history[piece][m.to().index()][victim],
                    bonus,
                );
            }
        }
    }

    fn repeated(&self, ply: usize, halfmove: u32, plies_from_null: usize) -> bool {
        let limit = (halfmove as usize).min(plies_from_null);
        if limit < 4 {
            return false;
        }
        let target = self.path[ply];
        let mut history_hits = 0usize;
        for (idx, &key) in self.path[..ply]
            .iter()
            .rev()
            .chain(self.history.iter().rev())
            .take(limit)
            .enumerate()
            .skip(1)
            .step_by(2)
        {
            if key == target {
                if idx < ply {
                    // 2-fold repetition strictly inside the search tree.
                    return true;
                }
                history_hits += 1;
                if history_hits >= 2 {
                    // Full 3-fold repetition against pre-root game history.
                    return true;
                }
            }
        }
        false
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
        if self.root_depth <= 1 {
            return false;
        }
        if let Some(max_nodes) = self.limits.nodes {
            let total = self
                .shared_nodes
                .map(|n| n.load(Ordering::Relaxed))
                .unwrap_or(self.nodes);
            if total >= max_nodes {
                return true;
            }
        }
        if self.thread_id != 0 {
            return false;
        }
        self.limits.hard.is_some_and(|t| self.start.elapsed() >= t)
    }

    #[inline]
    fn tactical_priority(b: &Board, m: Move) -> i32 {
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
        500_000 + victim * 3200 - attacker * 320 + promo * 4000
    }

    /// Dedicated quiescence search without Line/tried buffers or stalemate fallback movegen.
    #[allow(clippy::too_many_arguments)]
    fn qsearch(
        &mut self,
        b: &mut Board,
        ply: usize,
        mut alpha: i32,
        beta: i32,
        check: bool,
        plies_from_null: usize,
    ) -> Option<i32> {
        if self.interrupted() {
            return None;
        }
        self.nodes += 1;
        debug_assert_eq!(check, b.in_check(b.side_to_move()));
        self.draw_path[ply] = false;
        let mate = -MATE_SCORE + ply as i32;
        self.path[ply] = b.repetition_key();
        if ply > 0 && (b.halfmove() >= 100 || self.repeated(ply, b.halfmove(), plies_from_null)) {
            if check {
                let moves = b.generate_moves();
                if first_legal(b, moves.as_slice()).is_none() {
                    return Some(mate);
                }
            }
            self.draw_path[ply] = true;
            return Some(0);
        }
        if ply >= MAX_PLY - 1 {
            return Some(if check { 0 } else { evaluate(b) });
        }
        let key = b.hash();
        let entry = self.tt.probe(key);
        if b.halfmove() < 100
            && let Some(score) = entry.and_then(|e| e.cutoff(0, ply, alpha, beta))
        {
            return Some(score);
        }
        let us = b.side_to_move();
        let non_pawns = b.occupancy(us).0
            & !(b.pieces(us.piece(Kind::Pawn)).0 | b.pieces(us.piece(Kind::King)).0);
        let static_eval = if check {
            -INF
        } else {
            self.correct_eval(b, evaluate(b))
        };
        let mut best = static_eval;
        if !check {
            if best >= beta {
                return Some(best);
            }
            alpha = alpha.max(best);
        }
        let mut list = if check {
            b.generate_moves()
        } else {
            b.generate_tactical()
        };
        let moves = list.as_mut_slice();
        let n = moves.len();
        if n == 0 {
            return Some(if check { mate } else { best });
        }
        let hint = entry.map(|e| e.best).filter(|&m| m != Move::EMPTY);
        let tt_first = hint.and_then(|m| moves[..n].iter().position(|&x| x == m));
        if let Some(i) = tt_first {
            moves.swap(0, i);
        }
        let score_from = usize::from(tt_first.is_some());
        let mut scores = [0i32; 256];
        let mut scored = false;
        let mut legal = 0;
        let pinned = if check { 0 } else { b.pinned(us) };
        for i in 0..n {
            if i >= score_from {
                if !scored {
                    for j in i..n {
                        scores[j] = if check {
                            self.priority(b, moves[j], ply)
                        } else {
                            Self::tactical_priority(b, moves[j])
                        };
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
            let m = moves[i];
            if !check && m.flags() & Move::CAPTURE != 0 && !m.is_promotion() {
                if i < score_from {
                    if see::losing(b, m) {
                        continue;
                    }
                } else {
                    let attacker = b.piece_at(m.from()) as usize % 6;
                    let victim = if m.flags() == Move::EP {
                        0
                    } else {
                        b.piece_at(m.to()) as usize % 6
                    };
                    if (attacker > victim || !(8..56).contains(&m.to().index()))
                        && see::losing(b, m)
                    {
                        continue;
                    }
                }
            }
            let delta = !check
                && !m.is_promotion()
                && non_pawns != 0
                && alpha.abs() < MATE_BOUND
                && static_eval
                    + 200
                    + if m.flags() == Move::EP {
                        100
                    } else {
                        [100, 340, 365, 500, 1025, 0][b.piece_at(m.to()) as usize % 6]
                    }
                    < alpha;
            let gives_chk = b.gives_check(m);
            if delta && !gives_chk {
                continue;
            }
            let Some(undo) = b.make_generated_checked(m, check, pinned) else {
                continue;
            };
            legal += 1;
            self.previous[ply + 1] = Some((b.piece_at(m.to()) as usize, m.to().index()));
            let result = self.qsearch(
                b,
                ply + 1,
                -beta,
                -alpha,
                gives_chk,
                plies_from_null.saturating_add(1),
            );
            b.unmake_move(m, undo);
            let score = -result?;
            self.draw_path[ply] |= self.draw_path[ply + 1];
            if score > best {
                best = score;
                alpha = alpha.max(score);
                if alpha >= beta {
                    break;
                }
            }
        }
        if check && legal == 0 {
            return Some(mate);
        }
        Some(best)
    }

    // Depth zero enters quiescence. In check all evasions must be searched.
    // None propagates cancellation only after the parent has undone the move.
    #[allow(clippy::too_many_arguments)]
    fn negamax<const PV: bool>(
        &mut self,
        b: &mut Board,
        depth: u8,
        ply: usize,
        mut alpha: i32,
        beta: i32,
        check: bool,
        allow_null: bool,
        plies_from_null: usize,
        cut_node: bool,
        pv: &mut Line,
    ) -> Option<i32> {
        if self.interrupted() {
            return None;
        }
        debug_assert_eq!(check, b.in_check(b.side_to_move()));
        if depth == 0 && !check {
            if PV {
                pv.len = 0;
            }
            return self.qsearch(b, ply, alpha, beta, false, plies_from_null);
        }
        self.nodes += 1;
        if PV {
            pv.len = 0;
        }
        self.draw_path[ply] = false;
        // Limit consecutive extensions, including checking cycles.
        let extend =
            check && depth > 0 && ply + usize::from(depth) < usize::from(self.root_depth) + 2;
        let depth = depth + u8::from(extend);
        let mate = -MATE_SCORE + ply as i32;
        self.path[ply] = b.repetition_key();
        let original_alpha = alpha;
        let key = b.hash();
        if ply > 0 && (b.halfmove() >= 100 || self.repeated(ply, b.halfmove(), plies_from_null)) {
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
        let depth =
            depth - u8::from(depth >= 4 && entry.is_none_or(|e| e.best == Move::EMPTY) && !check);
        // Search PV nodes explicitly to reconstruct the line. Avoid reusing
        // bounds close to a fifty-move draw where the clock affects the result.
        if !PV
            && b.halfmove() + u32::from(depth) < 100
            && let Some(score) = entry.and_then(|e| e.cutoff(depth, ply, alpha, beta))
        {
            return Some(score);
        }
        let us = b.side_to_move();
        let non_pawns = b.occupancy(us).0
            & !(b.pieces(us.piece(Kind::Pawn)).0 | b.pieces(us.piece(Kind::King)).0);
        let mut best = -INF;
        let mut best_move = Move::EMPTY;
        if ply == MAX_PLY - 1 {
            let moves = b.generate_moves();
            if first_legal(b, moves.as_slice()).is_none() {
                return Some(if check { mate } else { 0 });
            }
            return Some(if check { 0 } else { evaluate(b) });
        }
        let prune = !PV && !check && non_pawns != 0 && beta.abs() < MATE_BOUND && b.halfmove() < 90;
        let raw_eval = if check { INF } else { evaluate(b) };
        let static_eval = if check {
            INF
        } else {
            self.correct_eval(b, raw_eval)
        };
        self.eval_stack[ply] = static_eval;
        let improving = !check
            && if ply >= 2 && self.eval_stack[ply - 2] != INF {
                static_eval > self.eval_stack[ply - 2]
            } else if ply >= 4 && self.eval_stack[ply - 4] != INF {
                static_eval > self.eval_stack[ply - 4]
            } else {
                true
            };
        // Reverse futility pruning before generating moves.
        let rfp_margin = (if improving { 105 } else { 75 }) * i32::from(depth);
        if prune && (1..=3).contains(&depth) && static_eval - rfp_margin >= beta {
            return Some(beta);
        }
        // Null-move pruning before generating moves. Never in check or pure pawn endgames.
        let tt_blocks_nmp =
            entry.is_some_and(|e| e.bound == Bound::UpperBound && e.score(ply) < beta);
        if depth >= 3
            && prune
            && !tt_blocks_nmp
            && (non_pawns.count_ones() >= 2
                || non_pawns
                    & (b.pieces(us.piece(Kind::Rook)).0 | b.pieces(us.piece(Kind::Queen)).0)
                    != 0)
            && allow_null
            && static_eval >= beta
        {
            let r = (3 + depth / 3 + ((static_eval - beta) / 200).clamp(0, 3) as u8).min(depth);
            let null_depth = depth - r;
            let ep = b.make_null();
            self.previous[ply + 1] = None;
            let result = self.negamax::<false>(
                b,
                null_depth,
                ply + 1,
                -beta,
                1 - beta,
                false,
                false,
                0,
                !cut_node,
                pv,
            );
            b.unmake_null(ep);
            let mut null_score = -result?;
            self.draw_path[ply] |= self.draw_path[ply + 1];
            if null_score >= beta {
                if null_score >= MATE_BOUND {
                    null_score = beta;
                }
                if depth < 12 {
                    return Some(null_score);
                }
                let verify = self.negamax::<false>(
                    b,
                    null_depth.max(1),
                    ply,
                    beta - 1,
                    beta,
                    false,
                    false,
                    plies_from_null,
                    false,
                    pv,
                )?;
                if verify >= beta {
                    return Some(null_score);
                }
            }
        }
        let hint = entry.map(|e| e.best).unwrap_or(Move::EMPTY);
        let counter = self.previous[ply]
            .map(|(piece, to)| self.counters[piece][to])
            .unwrap_or(Move::EMPTY);
        let mut picker = MovePicker::new(hint, self.killers[ply], counter);
        let mut legal = 0;
        let mut pruned = false;
        let mut tried = [Move::EMPTY; 32];
        let mut tried_count = 0;
        let mut tried_caps = [Move::EMPTY; 32];
        let mut tried_caps_count = 0;
        let mut quiet_count = 0;
        let base_lmp = 3 + usize::from(depth).pow(2);
        let lmp_limit = if improving {
            base_lmp
        } else {
            base_lmp / 2 + 1
        };
        let fut_margin = (if improving { 120 } else { 85 }) * i32::from(depth);
        let pinned = if check { 0 } else { b.pinned(us) };
        let mut child = Line::NEW;
        let prev1 = self.previous[ply];
        let prev2 = if ply >= 1 {
            self.previous[ply - 1]
        } else {
            None
        };
        while let Some(m) = picker.next(
            b,
            &self.quiet_history,
            &self.capture_history,
            &self.cont_hist,
            prev1,
            prev2,
        ) {
            let is_quiet = !tactical(m);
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
                && static_eval + fut_margin <= alpha;
            let gives_chk = b.gives_check(m);
            if (lmp || futility) && !gives_chk {
                pruned = true;
                continue;
            }
            let Some(undo) = b.make_generated_checked(m, check, pinned) else {
                continue;
            };
            legal += 1;
            quiet_count += usize::from(is_quiet);
            self.previous[ply + 1] = Some((b.piece_at(m.to()) as usize, m.to().index()));
            let next = depth.saturating_sub(1);
            let next_null = plies_from_null.saturating_add(1);
            let is_killer_or_counter = self.killers[ply].contains(&m)
                || self.previous[ply].is_some_and(|(piece, to)| self.counters[piece][to] == m);
            let can_lmr = depth >= 3
                && ply != 0
                && legal >= 3
                && is_quiet
                && m.flags() != Move::CASTLE
                && !check
                && alpha.abs() < MATE_BOUND;
            let reduction = if can_lmr {
                let mut r = LMR[usize::from(depth).min(63)][legal.min(63)] as i32;
                if PV {
                    r -= 1;
                }
                if !improving {
                    r += 1;
                }
                if cut_node {
                    r += 1;
                }
                if gives_chk {
                    r -= 1;
                }
                if is_killer_or_counter {
                    r -= 1;
                }
                let hist = self.quiet_history[us as usize][m.from().index()][m.to().index()] as i32;
                let cont = self.cont_score(b, m, ply);
                r -= hist / 4096 + cont / 8192;
                r.clamp(0, i32::from(next.saturating_sub(1))) as u8
            } else {
                0
            };
            // PVS: scout later moves, verifying reduced fail-highs at full depth.
            // Keep cancellation inside the closure until the board is restored.
            let result = (|| {
                if legal == 1 || depth == 0 {
                    return Some(-self.negamax::<PV>(
                        b,
                        next,
                        ply + 1,
                        -beta,
                        -alpha,
                        gives_chk,
                        true,
                        next_null,
                        if PV { false } else { !cut_node },
                        &mut child,
                    )?);
                }
                let mut score = -self.negamax::<false>(
                    b,
                    next - reduction,
                    ply + 1,
                    -alpha - 1,
                    -alpha,
                    gives_chk,
                    true,
                    next_null,
                    true,
                    &mut child,
                )?;
                if reduction > 0 && score > alpha {
                    score = -self.negamax::<false>(
                        b,
                        next,
                        ply + 1,
                        -alpha - 1,
                        -alpha,
                        gives_chk,
                        true,
                        next_null,
                        !cut_node,
                        &mut child,
                    )?;
                }
                if score > alpha && PV {
                    score = -self.negamax::<true>(
                        b,
                        next,
                        ply + 1,
                        -beta,
                        -alpha,
                        gives_chk,
                        true,
                        next_null,
                        false,
                        &mut child,
                    )?;
                }
                Some(score)
            })();
            b.unmake_move(m, undo);
            let score = result?;
            // A score depending on repetition or the move clock is not reusable.
            self.draw_path[ply] |= self.draw_path[ply + 1];
            if score > best {
                best = score;
                best_move = m;
                if PV {
                    pv.prepend(m, &child);
                }
                alpha = alpha.max(score);
                if alpha >= beta {
                    if depth > 0 {
                        if !tactical(m) {
                            self.reward(b, m, ply, depth);
                            for &earlier in &tried[..tried_count] {
                                self.update_history(b, earlier, ply, depth, -6);
                            }
                        } else if m.flags() & Move::CAPTURE != 0 {
                            self.update_capture_history(b, m, depth, 16);
                        }
                        for &earlier in &tried_caps[..tried_caps_count] {
                            self.update_capture_history(b, earlier, depth, -6);
                        }
                    }
                    break;
                }
            }
            if depth > 0 {
                if is_quiet && tried_count < tried.len() {
                    tried[tried_count] = m;
                    tried_count += 1;
                } else if m.flags() & Move::CAPTURE != 0 && tried_caps_count < tried_caps.len() {
                    tried_caps[tried_caps_count] = m;
                    tried_caps_count += 1;
                }
            }
        }
        if best == -INF {
            best = if check { mate } else { 0 };
        }
        let final_score = if pruned && best < original_alpha {
            original_alpha
        } else {
            best
        };
        if depth > 0 && !self.draw_path[ply] && b.halfmove() + u32::from(depth) < 100 {
            let bound = if final_score <= original_alpha {
                Bound::UpperBound
            } else if final_score >= beta {
                Bound::LowerBound
            } else {
                Bound::Exact
            };
            let tt_move = if bound == Bound::UpperBound {
                Move::EMPTY
            } else {
                best_move
            };
            if bound == Bound::UpperBound || tt_move != Move::EMPTY {
                self.tt.store(key, tt_move, final_score, depth, bound, ply);
            }
            if !check
                && final_score.abs() < MATE_BOUND
                && (best_move == Move::EMPTY || !tactical(best_move))
            {
                let diff = final_score - raw_eval;
                let update_ok = match bound {
                    Bound::Exact => true,
                    Bound::LowerBound => diff > 0,
                    Bound::UpperBound => diff < 0,
                };
                if update_ok {
                    let side = us as usize;
                    let idx = (b.pawn_hash() as usize) & PAWN_CORR_MASK;
                    let weight = i32::from(depth + 1).min(16);
                    let entry = self.pawn_corr[side][idx] as i32;
                    let scaled = (diff * 256).clamp(-PAWN_CORR_LIMIT, PAWN_CORR_LIMIT);
                    let next = (entry * (256 - weight) + scaled * weight) / 256;
                    self.pawn_corr[side][idx] =
                        next.clamp(-PAWN_CORR_LIMIT, PAWN_CORR_LIMIT) as i16;
                }
            }
        }
        Some(final_score)
    }
}

#[allow(clippy::too_many_arguments)]
fn search_worker(
    board: &mut Board,
    history: &[u64],
    tt: &Table,
    initial_state: &SearchState,
    limits: Limits,
    thread_id: usize,
    stop: &AtomicBool,
    extra_stop: Option<&AtomicBool>,
    shared_nodes: Option<&AtomicU64>,
    mut report: impl FnMut(Info<'_>),
) -> (Option<Move>, Option<SearchState>) {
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
        counters: initial_state.counters,
        previous: [None; MAX_PLY],
        quiet_history: initial_state.quiet_history,
        capture_history: initial_state.capture_history,
        cont_hist: new_cont_hist(),
        pawn_corr: initial_state.pawn_corr.clone(),
        eval_stack: [INF; MAX_PLY],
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
    let mut stable_iters = 0u8;
    let mut score_drop = 0i32;
    let max_depth = limits.depth.unwrap_or(127).clamp(1, 127);
    let base_delta = 18 + (thread_id % 3) as i32 * 8;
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
        let mut delta = base_delta;
        let (mut alpha, mut beta) = if depth >= 5 && previous.abs() < MATE_BOUND {
            ((previous - delta).max(-INF), (previous + delta).min(INF))
        } else {
            (-INF, INF)
        };
        let score = loop {
            if stop.load(Ordering::Relaxed)
                || extra_stop.is_some_and(|s| s.load(Ordering::Relaxed))
                || (depth > 1
                    && thread_id == 0
                    && limits.hard.is_some_and(|t| ctx.start.elapsed() >= t))
                || (depth > 1
                    && limits.nodes.is_some_and(|max| {
                        shared_nodes
                            .map(|n| n.load(Ordering::Relaxed))
                            .unwrap_or(ctx.nodes)
                            >= max
                    }))
            {
                break 'iteration;
            }
            let root_check = board.in_check(board.side_to_move());
            let Some(value) = ctx.negamax::<true>(
                board,
                depth,
                0,
                alpha,
                beta,
                root_check,
                true,
                usize::MAX,
                false,
                &mut line,
            ) else {
                break 'iteration;
            };
            if (value > alpha && value < beta) || (alpha <= -INF && beta >= INF) {
                break value;
            }
            if delta >= 400 {
                alpha = -INF;
                beta = INF;
            } else if value <= alpha {
                beta = (alpha + beta) / 2;
                alpha = (value - delta).max(-INF);
            } else {
                beta = (value + delta).min(INF);
            }
            delta += delta / 2;
        };
        let prev_score = previous;
        previous = score;
        if line.len > 0 {
            let move_changed = depth > 1 && best != Some(line.moves[0]);
            score_drop = if depth > 1 && prev_score.abs() < MATE_BOUND && score.abs() < MATE_BOUND {
                prev_score - score
            } else {
                0
            };
            let dropped = score_drop >= 30;
            if move_changed || dropped {
                stable_iters = 0;
            } else if depth > 1 {
                stable_iters = stable_iters.saturating_add(1);
            }
            ctx.unstable = move_changed || dropped;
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
                    let num = if score_drop >= 70 {
                        150
                    } else if ctx.unstable {
                        125
                    } else if stable_iters >= 6 && score.abs() >= 150 {
                        55
                    } else if stable_iters >= 4 {
                        65
                    } else if stable_iters >= 2 {
                        75
                    } else {
                        85
                    };
                    let scaled = soft.saturating_mul(num) / 100;
                    let budget = limits.hard.map_or(scaled, |h| scaled.min(h));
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
    let final_state = if thread_id == 0 {
        Some(SearchState {
            quiet_history: ctx.quiet_history,
            capture_history: ctx.capture_history,
            counters: ctx.counters,
            pawn_corr: ctx.pawn_corr,
        })
    } else {
        None
    };
    (best, final_state)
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
    let state = SearchState::new();
    search_worker(
        board, history, tt, &state, limits, 0, stop, None, None, report,
    )
    .0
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
    let state = Mutex::new(SearchState::new());
    search_smp_with_state(board, history, tt, &state, limits, threads, stop, report)
}

/// Lazy SMP search with persistent decayed heuristic state across `go` calls in a game.
#[allow(clippy::too_many_arguments)]
pub fn search_smp_with_state(
    board: &mut Board,
    history: &[u64],
    tt: &Table,
    state: &Mutex<SearchState>,
    limits: Limits,
    threads: usize,
    stop: &AtomicBool,
    report: impl FnMut(Info<'_>),
) -> Option<Move> {
    let threads = threads.clamp(1, MAX_THREADS);
    tt.new_search();
    let snapshot = {
        let mut guard = state.lock().expect("search state poisoned");
        guard.decay();
        guard.clone()
    };
    if threads == 1 {
        let (best, next_state) = search_worker(
            board, history, tt, &snapshot, limits, 0, stop, None, None, report,
        );
        if let Some(s) = next_state {
            *state.lock().expect("search state poisoned") = s;
        }
        return best;
    }
    let helpers_stop = AtomicBool::new(false);
    let total_nodes = AtomicU64::new(0);
    let helper_limits = Limits {
        depth: limits.depth,
        nodes: limits.nodes,
        ..Limits::default()
    };
    let root_board = board.clone();
    let (best, next_state) = thread::scope(|scope| {
        for tid in 1..threads {
            let mut helper_board = root_board.clone();
            let h_stop = &helpers_stop;
            let nodes = &total_nodes;
            let snap = &snapshot;
            thread::Builder::new()
                .stack_size(8 * 1024 * 1024)
                .spawn_scoped(scope, move || {
                    search_worker(
                        &mut helper_board,
                        history,
                        tt,
                        snap,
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
        let res = search_worker(
            board,
            history,
            tt,
            &snapshot,
            limits,
            0,
            stop,
            None,
            Some(&total_nodes),
            report,
        );
        helpers_stop.store(true, Ordering::Relaxed);
        res
    });
    if let Some(s) = next_state {
        *state.lock().expect("search state poisoned") = s;
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fast_clock_budgets() {
        for (ms, inc, soft) in [
            (60000, 0, 2141),
            (120000, 1000, 5033),
            (180000, 0, 6426),
            (2000, 1000, 819),
            (40, 1000, 0),
        ] {
            let l = Limits::timed(None, None, Some(ms), inc);
            assert_eq!(l.soft, Some(Duration::from_millis(soft)));
            assert!(l.hard >= l.soft && l.hard.unwrap().as_millis() <= u128::from(ms.max(1)));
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

    #[test]
    fn repeated_respects_null_and_history_3fold() {
        let b = Board::from_fen(crate::board::START_FEN).unwrap();
        let tt = Table::new(1);
        let mut ctx = Search {
            start: Instant::now(),
            limits: Limits::default(),
            stop: &AtomicBool::new(false),
            extra_stop: None,
            shared_nodes: None,
            reported_nodes: 0,
            thread_id: 0,
            nodes: 0,
            history: &[0xAAA, 0x111, 0x222, 0x333, 0x444],
            path: [0; MAX_PLY],
            tt: &tt,
            killers: [[Move::EMPTY; 2]; MAX_PLY],
            counters: [[Move::EMPTY; 64]; 12],
            previous: [None; MAX_PLY],
            quiet_history: [[[0; 64]; 64]; 2],
            capture_history: [[[0; 6]; 64]; 12],
            cont_hist: new_cont_hist(),
            pawn_corr: new_pawn_corr(),
            eval_stack: [INF; MAX_PLY],
            unstable: false,
            root_depth: 1,
            draw_path: [false; MAX_PLY],
            poll_mask: 63,
        };
        ctx.path[0] = 0xBBB;
        ctx.path[1] = 0xCCC;
        ctx.path[2] = 0xAAA;
        // Across null move (plies_from_null = 0), must not trigger repetition.
        assert!(!ctx.repeated(2, 10, 0));
        // Single pre-root history hit is only 2-fold (must NOT draw).
        assert!(!ctx.repeated(2, 10, 10));
        // 2-fold strictly inside search tree draws.
        ctx.path[4] = 0xBBB;
        assert!(ctx.repeated(4, 10, 10));
        let _ = b.hash();
    }

    #[test]
    fn tiny_clock_and_movetime_zero_complete_depth_1() {
        let mut b = Board::from_fen(crate::board::START_FEN).unwrap();
        let tt = Table::new(1);
        for limits in [
            Limits::timed(None, Some(0), None, 0),
            Limits::timed(None, None, Some(10), 0),
        ] {
            let mut max_d = 0;
            let best = search(&mut b, &[], &tt, limits, &AtomicBool::new(false), |i| {
                max_d = max_d.max(i.depth);
            });
            assert!(best.is_some());
            assert!(max_d >= 1);
        }
    }

    #[test]
    fn nodes_limit_stops_search() {
        let mut b = Board::from_fen(crate::board::START_FEN).unwrap();
        let tt = Table::new(1);
        let limits = Limits {
            nodes: Some(500),
            ..Limits::default()
        };
        let mut last_depth = 0;
        let best = search(&mut b, &[], &tt, limits, &AtomicBool::new(false), |i| {
            last_depth = i.depth;
        });
        assert!(best.is_some());
        assert!((1..12).contains(&last_depth));
    }

    #[test]
    fn qsearch_does_not_store_and_upper_preserves_best() {
        let mut b = Board::from_fen("6k1/8/8/3q4/4P3/8/8/6K1 w - - 0 1").unwrap();
        let tt = Table::new(1);
        let mut line = Line::NEW;
        let mut ctx = Search {
            start: Instant::now(),
            limits: Limits::default(),
            stop: &AtomicBool::new(false),
            extra_stop: None,
            shared_nodes: None,
            reported_nodes: 0,
            thread_id: 0,
            nodes: 0,
            history: &[],
            path: [0; MAX_PLY],
            tt: &tt,
            killers: [[Move::EMPTY; 2]; MAX_PLY],
            counters: [[Move::EMPTY; 64]; 12],
            previous: [None; MAX_PLY],
            quiet_history: [[[0; 64]; 64]; 2],
            capture_history: [[[0; 6]; 64]; 12],
            cont_hist: new_cont_hist(),
            pawn_corr: new_pawn_corr(),
            eval_stack: [INF; MAX_PLY],
            unstable: false,
            root_depth: 1,
            draw_path: [false; MAX_PLY],
            poll_mask: 63,
        };
        let chk = b.in_check(b.side_to_move());
        let _ = ctx.negamax::<true>(
            &mut b,
            0,
            1,
            -1000,
            1000,
            chk,
            true,
            usize::MAX,
            false,
            &mut line,
        );
        assert!(tt.probe(b.hash()).is_none());
    }

    #[test]
    fn stalemate_at_depth_1_and_qsearch_tactics() {
        let mut stale = Board::from_fen("k7/8/1QK5/8/8/8/8/8 b - - 0 1").unwrap();
        let tt = Table::new(1);
        let mut score = -1;
        search(
            &mut stale,
            &[],
            &tt,
            Limits {
                depth: Some(1),
                ..Limits::default()
            },
            &AtomicBool::new(false),
            |i| score = i.score,
        );
        assert_eq!(score, 0);

        let mut promo = Board::from_fen("1r2k3/P7/8/8/8/8/8/4K3 w - - 0 1").unwrap();
        let mut p_score = 0;
        let best = search(
            &mut promo,
            &[],
            &tt,
            Limits {
                depth: Some(2),
                ..Limits::default()
            },
            &AtomicBool::new(false),
            |i| p_score = i.score,
        )
        .unwrap();
        assert!(best.is_promotion() && p_score > 700, "{best} {p_score}");
    }

    #[test]
    fn search_state_gravity_decay_and_clear() {
        let mut entry = 0i16;
        for _ in 0..200 {
            update_gravity(&mut entry, 2048);
        }
        assert!(
            entry > 15_000 && (entry as i32) <= MAX_HIST,
            "entry={entry}"
        );
        for _ in 0..200 {
            update_gravity(&mut entry, -2048);
        }
        assert!(
            entry < -15_000 && (entry as i32) >= -MAX_HIST,
            "entry={entry}"
        );

        let mut state = SearchState::new();
        state.quiet_history[0][12][28] = 1000;
        state.capture_history[0][28][1] = -800;
        state.decay();
        assert_eq!(state.quiet_history[0][12][28], 500);
        assert_eq!(state.capture_history[0][28][1], -400);
        state.clear();
        assert_eq!(state.quiet_history[0][12][28], 0);
        assert_eq!(state.capture_history[0][28][1], 0);
    }
}
