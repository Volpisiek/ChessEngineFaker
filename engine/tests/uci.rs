use std::{
    io::Write,
    process::{Command, Stdio},
};

fn session(commands: &str) -> String {
    let mut child = Command::new(env!("CARGO_BIN_EXE_chess-engine-faker"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(commands.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn handshake_and_interrupt() {
    let out = session(
        "uci\nsetoption name OwnBook value false\nucinewgame\nposition startpos\ngo infinite\nisready\nstop\nquit\n",
    );
    assert!(out.contains("id name ChessEngineFaker 1.1.0"));
    assert!(out.contains("id author "));
    assert!(out.contains("option name Hash type spin default 64"));
    assert!(out.contains("uciok"));
    assert!(out.contains("readyok"));
    assert_eq!(out.matches("bestmove ").count(), 1);
    assert!(!out.contains("bestmove 0000"));
}

#[test]
fn blitz_clock_finishes_promptly() {
    let start = std::time::Instant::now();
    let out = session(
        "setoption name OwnBook value false\nsetoption name Hash value 8\nucinewgame\nposition startpos\ngo wtime 300000 btime 300000\n",
    );
    let elapsed = start.elapsed();
    assert!(elapsed.as_secs_f64() < 12.0, "{elapsed:?} {out}");
    assert!(out.contains(" hashfull "));
    assert!(out.contains("bestmove ") && !out.contains("bestmove 0000"));
}

#[test]
fn default_book_and_disabled_search() {
    let out = session(
        "uci\nposition startpos\ngo movetime 500\nsetoption name OwnBook value false\ngo depth 1\n",
    );
    assert!(out.contains("option name OwnBook type check default true"));
    assert!(out.contains("option name BookDepth type spin default 40"));
    assert!(out.contains("option name BookMinWeight type spin default 1"));
    assert!(out.contains("option name BookPath type string"));
    assert!(out.contains("option name Clear Hash type button"));
    assert_eq!(
        out.matches("info depth 0 score cp 0 string book").count(),
        1
    );
    let first = out
        .lines()
        .find(|line| line.starts_with("bestmove "))
        .unwrap();
    assert!(!first.ends_with("0000"));
    assert_eq!(out.matches("info depth 1 score").count(), 1);
    assert_eq!(out.matches("bestmove ").count(), 2);

    // Explicit depth/nodes searches must bypass the opening book even with OwnBook=true.
    let bypass =
        session("setoption name OwnBook value true\nposition startpos\ngo depth 1\ngo nodes 200\n");
    assert!(!bypass.contains("string book"));
    assert_eq!(bypass.matches("bestmove ").count(), 2);
}

#[test]
fn clear_hash_and_go_nodes() {
    let out = session(
        "setoption name OwnBook value false\nsetoption name Clear Hash\nposition startpos\ngo nodes 500\n",
    );
    assert!(out.contains("info depth 1 score"));
    assert_eq!(out.matches("bestmove ").count(), 1);
    assert!(!out.contains("bestmove 0000"));
}

#[test]
fn custom_path_missing_or_malformed_book() {
    let dir = std::env::temp_dir().join(format!("ChessEngineFaker book {}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("test book.bin");
    let commands = format!(
        "setoption name BookPath value {}\nposition startpos\ngo movetime 500\n",
        path.display()
    );
    for data in [None, Some(vec![0; 15]), Some(vec![0; 16])] {
        if let Some(bytes) = data {
            std::fs::write(&path, bytes).unwrap();
        }
        let out = session(&commands);
        assert!(out.contains("info depth 1 score") && !out.contains("string book"));
    }
    let mut record = 0x463b96181691fc9cu64.to_be_bytes().to_vec();
    record.extend_from_slice(&[0x02, 0x10, 0, 1, 0, 0, 0, 0]); // a2a3
    std::fs::write(&path, record).unwrap();
    let out = session(&commands);
    for option in ["BookMinWeight value 2", "BookDepth value 0"] {
        let filtered = session(&format!("setoption name {option}\n{commands}"));
        assert!(filtered.contains("info depth 1 score") && !filtered.contains("string book"));
    }
    let late = session(&commands.replace(
        "startpos",
        "fen rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 21",
    ));
    assert!(!late.contains("string book"));
    std::fs::remove_file(&path).unwrap();
    std::fs::remove_dir(&dir).unwrap();
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        ["info depth 0 score cp 0 string book", "bestmove a2a3"]
    );
}

#[test]
fn report_pv_and_bestmove() {
    let out = session("position fen k7/8/2K5/8/8/8/1Q6/8 w - - 0 1\ngo depth 3\n");
    assert!(out.contains("info depth 1 score mate 1 nodes "));
    assert!(out.contains(" nps ") && out.contains(" time ") && out.contains(" pv b2b7"));
    assert_eq!(out.lines().last(), Some("bestmove b2b7"));
    let out = session("position fen k7/1Q6/2K5/8/8/8/8/8 b - - 0 1\ngo depth 1\n");
    assert_eq!(out.lines().last(), Some("bestmove 0000"));
}

#[test]
fn threads_option_and_fast_stop_quit() {
    let out = session(
        "uci\nsetoption name OwnBook value false\nsetoption name Threads value 1\nposition startpos\ngo depth 4\nsetoption name Threads value 2\nposition startpos\ngo depth 4\nsetoption name Threads value 4\nposition startpos\ngo depth 4\nquit\n",
    );
    assert!(out.contains("option name Threads type spin default 1 min 1 max 64"));
    assert_eq!(out.matches("bestmove ").count(), 3);
    assert!(!out.contains("bestmove 0000"));

    let out = session(
        "setoption name OwnBook value false\nsetoption name Threads value 4\nposition startpos\ngo infinite\nstop\ngo movetime 5000\nquit\n",
    );
    assert_eq!(out.matches("bestmove ").count(), 2);
    assert!(!out.contains("bestmove 0000"));
}
