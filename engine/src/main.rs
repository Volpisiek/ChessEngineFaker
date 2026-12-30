use chess_engine_faker::{
    board::{Board, START_FEN},
    perft::{perft, perft_divide},
    types::{Color, Kind},
};
use std::{env, time::Instant};

fn main() -> Result<(), &'static str> {
    let mut args = env::args().skip(1);
    let Some(cmd) = args.next() else {
        let board = Board::from_fen(START_FEN)?;
        println!("{board}\nZobrist: {:#018x}", board.hash());
        return Ok(());
    };
    let run = match cmd.as_str() {
        "perft" => perft,
        "divide" | "perft_divide" => perft_divide,
        _ => return Err("usage: chess-engine-faker perft|divide DEPTH [FEN]"),
    };
    let depth = args
        .next()
        .and_then(|d| d.parse::<u8>().ok())
        .ok_or("expected depth")?;
    let fen = args.collect::<Vec<_>>().join(" ");
    let mut board = Board::from_fen(if fen.is_empty() { START_FEN } else { &fen })?;
    for side in [Color::White, Color::Black] {
        if board.pieces(side.piece(Kind::King)).count() != 1 || board.occupancy(side).count() > 16 {
            return Err("invalid king or piece count");
        }
    }
    let start = Instant::now();
    let nodes = run(&mut board, depth);
    let seconds = start.elapsed().as_secs_f64();
    println!(
        "Depth {depth} | Nodes {nodes} | Time {seconds:.6} s | NPS {:.0}",
        nodes as f64 / seconds.max(1e-9)
    );
    Ok(())
}
