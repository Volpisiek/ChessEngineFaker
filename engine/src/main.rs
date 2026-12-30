use chess_engine_faker::board::{Board, START_FEN};

fn main() {
    let board = Board::from_fen(START_FEN).expect("invalid starting FEN");
    println!("{board}\nZobrist: {:#018x}", board.hash());
}
