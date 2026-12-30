use crate::{
    board::{Board, START_FEN},
    book::Book,
    search::{
        self, DEFAULT_THREADS, Info, Limits, MATE_BOUND, MATE_SCORE, MAX_THREADS, SearchState,
    },
    tt::{DEFAULT_MB, MAX_MB, Table},
    types::{Color, Kind},
};
use std::{
    io::{self, BufRead, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Clone)]
struct Position {
    board: Board,
    history: Vec<u64>,
}

impl Position {
    fn start() -> Self {
        Self {
            board: Board::from_fen(START_FEN).unwrap(),
            history: Vec::new(),
        }
    }

    fn parse(args: &[&str]) -> Option<Self> {
        let (mut board, rest) = match args {
            ["startpos", tail @ ..] => (Board::from_fen(START_FEN).ok()?, tail),
            ["fen", tail @ ..] if tail.len() >= 4 => {
                let fen_len = if tail.len() >= 6 && tail[4] != "moves" {
                    6
                } else {
                    4
                };
                (
                    Board::from_fen(&tail[..fen_len].join(" ")).ok()?,
                    &tail[fen_len..],
                )
            }
            _ => return None,
        };
        for side in [Color::White, Color::Black] {
            if board.pieces(side.piece(Kind::King)).count() != 1
                || board.occupancy(side).count() > 16
            {
                return None;
            }
        }
        let moves = match rest {
            [] => &[][..],
            ["moves", tail @ ..] => tail,
            _ => return None,
        };
        let mut history = Vec::with_capacity(moves.len());
        for &text in moves {
            let m = board
                .generate_moves()
                .as_slice()
                .iter()
                .copied()
                .find(|m| m.to_string() == text)?;
            history.push(board.repetition_key());
            board.make_generated(m)?;
        }
        Some(Self { board, history })
    }
}

fn limits(args: &[&str], side: Color) -> Limits {
    let value = |key: &str| {
        args.windows(2)
            .find(|p| p[0] == key)
            .and_then(|p| p[1].parse::<u64>().ok())
    };
    let (time, inc) = if side == Color::White {
        ("wtime", "winc")
    } else {
        ("btime", "binc")
    };
    let mut lim = Limits::timed(
        value("depth").map(|d| d.clamp(1, 127) as u8),
        value("movetime"),
        value(time),
        value(inc).unwrap_or(0),
    );
    lim.nodes = value("nodes");
    lim
}

fn info(i: Info<'_>) {
    let nps = (i.nodes as u128 * 1_000_000_000) / i.elapsed.as_nanos().max(1);
    let mut out = io::stdout().lock();
    let _ = write!(out, "info depth {} score ", i.depth);
    if i.score.abs() >= MATE_BOUND {
        let moves = (MATE_SCORE - i.score.abs() + 1) / 2 * i.score.signum();
        let _ = write!(out, "mate {moves}");
    } else {
        let _ = write!(out, "cp {}", i.score);
    }
    let _ = write!(
        out,
        " nodes {} nps {nps} time {} hashfull {}",
        i.nodes,
        i.elapsed.as_millis(),
        i.hashfull
    );
    if !i.pv.is_empty() {
        let _ = write!(out, " pv");
        for m in i.pv {
            let _ = write!(out, " {m}");
        }
    }
    let _ = writeln!(out);
    let _ = out.flush();
}

fn set_option(args: &[&str], tt: &mut Arc<Table>, threads: &mut usize) {
    if let ["name", name, "value", value] = args {
        if name.eq_ignore_ascii_case("Hash")
            && let Ok(mb) = value.parse::<usize>()
            && (1..=MAX_MB).contains(&mb)
            && mb != tt.megabytes()
        {
            *tt = Arc::new(Table::new(mb));
        } else if name.eq_ignore_ascii_case("Threads")
            && let Ok(n) = value.parse::<usize>()
            && (1..=MAX_THREADS).contains(&n)
        {
            *threads = n;
        }
    }
}

struct Worker {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
    infinite: bool,
}
impl Worker {
    fn spawn(
        mut pos: Position,
        args: &[&str],
        table: Arc<Table>,
        state: Arc<Mutex<SearchState>>,
        threads: usize,
    ) -> Self {
        let limits = limits(args, pos.board.side_to_move());
        let infinite = args.contains(&"infinite")
            || args.contains(&"ponder")
            || (limits.depth.is_none() && limits.hard.is_none() && limits.nodes.is_none());
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::Builder::new()
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let best = search::search_smp_with_state(
                    &mut pos.board,
                    &pos.history,
                    &table,
                    &state,
                    limits,
                    threads,
                    &flag,
                    info,
                );
                while infinite && !flag.load(Ordering::Relaxed) {
                    thread::park();
                }
                match best {
                    Some(m) => println!("bestmove {m}"),
                    None => println!("bestmove 0000"),
                }
            })
            .expect("cannot start search thread");
        Self {
            stop,
            handle: Some(handle),
            infinite,
        }
    }

    fn finish(mut self, cancel: bool) {
        if let Some(handle) = self.handle.take() {
            if cancel || self.infinite {
                self.stop.store(true, Ordering::Relaxed);
                handle.thread().unpark();
            }
            handle.join().expect("search thread failed");
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.stop.store(true, Ordering::Relaxed);
            handle.thread().unpark();
            let _ = handle.join();
        }
    }
}

pub fn run() {
    let mut own_book = true;
    let mut book_depth = 40u32;
    let mut min_weight = 1u16;
    let mut threads = DEFAULT_THREADS;
    let mut book = Book::discover();
    let mut table = Arc::new(Table::new(DEFAULT_MB));
    let state = Arc::new(Mutex::new(SearchState::new()));
    let mut pos = Position::start();
    let mut worker: Option<Worker> = None;
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let words: Vec<_> = line.split_ascii_whitespace().collect();
        let Some((&cmd, args)) = words.split_first() else {
            continue;
        };
        if matches!(
            cmd,
            "stop" | "quit" | "ucinewgame" | "position" | "go" | "setoption"
        ) && let Some(w) = worker.take()
        {
            w.finish(true);
        }
        match cmd {
            "uci" => println!(
                "id name ChessEngineFaker {}\nid author Volpisiek\noption name Hash type spin default {DEFAULT_MB} min 1 max {MAX_MB}\noption name Clear Hash type button\noption name Threads type spin default {DEFAULT_THREADS} min 1 max {MAX_THREADS}\noption name OwnBook type check default true\noption name BookPath type string default <empty>\noption name BookDepth type spin default 40 min 0 max 1024\noption name BookMinWeight type spin default 1 min 1 max 65535\nuciok",
                env!("CARGO_PKG_VERSION")
            ),
            "isready" => println!("readyok"),
            "ucinewgame" => {
                pos = Position::start();
                table.clear();
                state.lock().expect("search state poisoned").clear();
            }
            "setoption" => match args {
                ["name", a, b]
                    if a.eq_ignore_ascii_case("Clear") && b.eq_ignore_ascii_case("Hash") =>
                {
                    table.clear();
                }
                ["name", name, "value", value] if name.eq_ignore_ascii_case("OwnBook") => {
                    if let Ok(enabled) = value.to_ascii_lowercase().parse::<bool>() {
                        own_book = enabled;
                    }
                }
                ["name", name, "value", value] if name.eq_ignore_ascii_case("BookDepth") => {
                    if let Ok(n @ 0..=1024) = value.parse() {
                        book_depth = n;
                    }
                }
                ["name", name, "value", value] if name.eq_ignore_ascii_case("BookMinWeight") => {
                    if let Ok(n @ 1..=65535) = value.parse() {
                        min_weight = n;
                    }
                }
                ["name", name, "value", path @ ..] if name.eq_ignore_ascii_case("BookPath") => {
                    let path = path.join(" ");
                    book = if path.is_empty() || path == "<empty>" {
                        Book::discover()
                    } else {
                        Book::load(path).ok()
                    };
                }
                _ => set_option(args, &mut table, &mut threads),
            },
            "position" => {
                if let Some(next) = Position::parse(args) {
                    pos = next
                } else {
                    println!("info string invalid position")
                }
            }
            "go" => {
                // Count plies from the FEN, including games supplied without move history.
                let ply =
                    (pos.board.fullmove() - 1).saturating_mul(2) + pos.board.side_to_move() as u32;
                let allow_book = !args
                    .iter()
                    .any(|&a| matches!(a, "infinite" | "depth" | "nodes" | "ponder"));
                if own_book
                    && allow_book
                    && ply < book_depth
                    && let Some(m) = book
                        .as_mut()
                        .and_then(|b| b.choose(&mut pos.board, min_weight))
                {
                    println!("info depth 0 score cp 0 string book\nbestmove {m}");
                } else {
                    worker = Some(Worker::spawn(
                        pos.clone(),
                        args,
                        table.clone(),
                        state.clone(),
                        threads,
                    ));
                }
            }
            "quit" => break,
            _ => {}
        }
        let _ = io::stdout().flush();
    }
    if let Some(w) = worker {
        w.finish(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Move;
    use std::time::Duration;

    fn parse(text: &str) -> Position {
        Position::parse(&text.split_whitespace().collect::<Vec<_>>()).unwrap()
    }

    fn result(pos: &mut Position, depth: u8) -> (Option<Move>, i32) {
        let saved = pos.board.clone();
        let mut score = None;
        let best = search::search(
            &mut pos.board,
            &pos.history,
            &Table::new(1),
            Limits {
                depth: Some(depth),
                ..Limits::default()
            },
            &AtomicBool::new(false),
            |i| score = Some(i.score),
        );
        assert_eq!(pos.board, saved);
        (best, score.unwrap())
    }

    #[test]
    fn replay_and_bestmove() {
        let mut pos = parse("startpos moves e2e4 e7e5 g1f3");
        assert_eq!(
            pos.board.to_fen(),
            "rnbqkbnr/pppp1ppp/8/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 1 2"
        );
        assert_eq!(pos.history.len(), 3);
        let (best, _) = result(&mut pos, 3);
        assert!(pos.board.make_move(best.unwrap()).is_some());
        assert!(Position::parse(&["startpos", "moves", "e2e5"]).is_none());
        let promoted = parse("fen 7k/P7/8/8/8/8/8/4K3 w - - 0 1 moves a7a8n");
        assert_eq!(promoted.board.to_fen(), "N6k/8/8/8/8/8/8/4K3 b - - 0 1");
    }

    #[test]
    fn game_repetition_and_fifty_moves() {
        // At root (ply == 0), search always returns a legal move instead of short-circuiting.
        let mut repeated = parse("startpos moves g1f3 g8f6 f3g1 f6g8 g1f3 g8f6 f3g1 f6g8");
        assert!(result(&mut repeated, 1).0.is_some());
        let mut twice = parse("startpos moves g1f3 g8f6 f3g1 f6g8");
        assert_ne!(result(&mut twice, 1).1, 0);
        // One ply before 50-move rule: child nodes hit halfmove == 100 and score 0.
        let mut fifty_prev = parse("fen 7k/8/8/8/8/8/3Q4/4K3 w - - 99 50");
        assert_eq!(result(&mut fifty_prev, 2).1, 0);
        let mut fifty = parse("fen 7k/8/8/8/8/8/3Q4/4K3 w - - 100 51");
        assert!(result(&mut fifty, 2).0.is_some());
        let mut stalemate = parse("fen k7/8/1QK5/8/8/8/8/8 b - - 0 1");
        assert_eq!(result(&mut stalemate, 1), (None, 0));
        let mut mate = parse("fen k7/1Q6/2K5/8/8/8/8/8 b - - 100 51");
        assert_eq!(result(&mut mate, 1), (None, -MATE_SCORE));
    }

    #[test]
    fn ep_key_requires_legal_capture() {
        for (fen, equal) in [
            ("k7/8/8/r4pPK/8/8/8/8 w - f6 0 2", true),
            ("k7/8/8/5pPK/8/8/8/8 w - f6 0 2", false),
        ] {
            let mut board = Board::from_fen(fen).unwrap();
            let plain = Board::from_fen(&fen.replace("f6", "-")).unwrap();
            assert_eq!(board.repetition_key() == plain.hash(), equal);
        }
    }

    #[test]
    fn forced_mates() {
        for (fen, plies) in [
            ("fen k7/8/2K5/8/8/8/1Q6/8 w - - 0 1", 1),
            ("fen k7/8/2K5/4Q3/8/8/8/8 w - - 0 1", 3),
        ] {
            let mut pos = parse(fen);
            let (best, score) = result(&mut pos, plies);
            assert_eq!(score, MATE_SCORE - i32::from(plies));
            pos.board.make_move(best.unwrap()).unwrap();
            if plies == 3 {
                let mut replies = 0;
                for &reply in pos.board.generate_moves().as_slice() {
                    if let Some(undo) = pos.board.make_generated(reply) {
                        replies += 1;
                        let (finish, value) = result(&mut pos, 1);
                        assert_eq!(value, MATE_SCORE - 1);
                        let last = pos.board.make_move(finish.unwrap()).unwrap();
                        assert_eq!(result(&mut pos, 1), (None, -MATE_SCORE));
                        pos.board.unmake_move(finish.unwrap(), last);
                        pos.board.unmake_move(reply, undo);
                    }
                }
                assert!(replies > 0);
            } else {
                assert_eq!(result(&mut pos, 1), (None, -MATE_SCORE));
            }
        }
    }

    #[test]
    fn resize_hash_and_threads() {
        let mut table = Arc::new(Table::new(1));
        let mut threads = DEFAULT_THREADS;
        set_option(&["name", "Hash", "value", "3"], &mut table, &mut threads);
        assert_eq!(table.megabytes(), 3);
        set_option(&["name", "Hash", "value", "0"], &mut table, &mut threads);
        assert_eq!(table.megabytes(), 3);
        set_option(&["name", "Threads", "value", "4"], &mut table, &mut threads);
        assert_eq!(threads, 4);
        set_option(&["name", "Threads", "value", "0"], &mut table, &mut threads);
        assert_eq!(threads, 4);
        set_option(
            &["name", "Threads", "value", "99"],
            &mut table,
            &mut threads,
        );
        assert_eq!(threads, 4);
    }

    #[test]
    fn win_hanging_queen() {
        let mut pos = parse("fen 6k1/8/8/3q4/4P3/8/8/6K1 w - - 0 1");
        assert_eq!(result(&mut pos, 4).0.unwrap().to_string(), "e4d5");
    }

    #[test]
    fn clock_uses_active_side_and_increment() {
        let args = [
            "wtime", "20000", "btime", "3050", "winc", "50", "binc", "200",
        ];
        let black = limits(&args, Color::Black);
        assert_eq!(black.soft, Some(Duration::from_millis(257)));
        assert_eq!(black.hard, Some(Duration::from_millis(257)));
        let blitz = limits(&["wtime", "300000", "btime", "300000"], Color::White);
        assert_eq!(blitz.soft, Some(Duration::from_millis(10712)));
        assert_eq!(blitz.hard, Some(Duration::from_millis(24995)));
        let fixed = limits(&["movetime", "100"], Color::White);
        assert_eq!(fixed.hard, Some(Duration::from_millis(95)));
        let by_nodes = limits(&["nodes", "500"], Color::White);
        assert_eq!(by_nodes.nodes, Some(500));
    }
}
