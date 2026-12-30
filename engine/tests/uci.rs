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
    let out = session("uci\nucinewgame\nposition startpos\ngo infinite\nisready\nstop\nquit\n");
    assert!(out.contains("id name ChessEngineFaker"));
    assert!(out.contains("id author "));
    assert!(out.contains("uciok"));
    assert!(out.contains("readyok"));
    assert_eq!(out.matches("bestmove ").count(), 1);
    assert!(!out.contains("bestmove 0000"));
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
