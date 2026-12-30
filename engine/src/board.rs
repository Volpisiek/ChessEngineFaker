use crate::types::{Bitboard, Color, Piece, Square};
use std::fmt::{self, Write};

pub const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";
const CASTLING: &str = "KQkq";

// SplitMix64, fixed seed. Layout: 12 * 64 pieces, side, 16 castling masks, 8 files.
const SIDE: usize = 12 * 64;
const RIGHTS: usize = SIDE + 1;
const EP: usize = RIGHTS + 16;
static KEYS: [u64; EP + 8] = {
    let mut keys = [0; EP + 8];
    let mut state = 0x434845535346414bu64;
    let mut i = 0;
    while i < keys.len() {
        state = state.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        keys[i] = z ^ (z >> 31);
        i += 1;
    }
    keys
};

#[derive(Clone, Debug)]
pub struct Board {
    pieces: [Bitboard; 12],
    occupancy: [Bitboard; 3], // white, black, combined
    mailbox: [Piece; 64],
    side: Color,
    castling: u8,
    en_passant: Option<Square>,
    halfmove: u32,
    fullmove: u32,
    hash: u64,
}

impl Board {
    pub fn hash(&self) -> u64 {
        self.hash
    }
    pub fn side_to_move(&self) -> Color {
        self.side
    }
    /// Bits 0 through 3 correspond to K, Q, k, q.
    pub fn castling(&self) -> u8 {
        self.castling
    }
    pub fn en_passant(&self) -> Option<Square> {
        self.en_passant
    }
    pub fn halfmove(&self) -> u32 {
        self.halfmove
    }
    pub fn fullmove(&self) -> u32 {
        self.fullmove
    }
    pub fn piece_at(&self, sq: Square) -> Piece {
        self.mailbox[sq.index()]
    }
    pub fn pieces(&self, piece: Piece) -> Bitboard {
        match piece {
            Piece::Empty => Bitboard(!self.occupied().0),
            _ => self.pieces[piece as usize],
        }
    }
    pub fn occupancy(&self, color: Color) -> Bitboard {
        self.occupancy[color as usize]
    }
    pub fn occupied(&self) -> Bitboard {
        self.occupancy[2]
    }

    fn place(&mut self, sq: Square, piece: Piece) {
        let p = piece as usize;
        let bit = 1u64 << sq.index();
        self.mailbox[sq.index()] = piece;
        self.pieces[p].0 |= bit;
        self.occupancy[p / 6].0 |= bit;
        self.occupancy[2].0 |= bit;
        self.hash ^= KEYS[p * 64 + sq.index()];
    }

    /// Parses six FEN fields without checking whether the position is reachable.
    pub fn from_fen(fen: &str) -> Result<Self, &'static str> {
        let mut fields = fen.split_ascii_whitespace();
        let layout = fields.next().ok_or("missing piece placement")?;
        let side = match fields.next() {
            Some("w") => Color::White,
            Some("b") => Color::Black,
            _ => return Err("invalid active color"),
        };
        let rights = fields.next().ok_or("missing castling field")?;
        let mut castling = 0u8;
        if rights != "-" {
            for c in rights.chars() {
                let bit = 1 << CASTLING.find(c).ok_or("invalid castling right")?;
                if castling & bit != 0 {
                    return Err("duplicate castling right");
                }
                castling |= bit;
            }
        }
        let ep = fields.next().ok_or("missing en passant field")?;
        let target_rank = if side == Color::White { b'6' } else { b'3' };
        let en_passant = match ep.as_bytes() {
            b"-" => None,
            &[file @ b'a'..=b'h', rank] if rank == target_rank => {
                Some(Square::new((rank - b'1') * 8 + (file - b'a')))
            }
            _ => return Err("invalid en passant square"),
        };
        let mut counter = || {
            fields
                .next()
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or("invalid move counter")
        };
        let halfmove = counter()?;
        let fullmove = counter()?;
        if fullmove == 0 || fields.next().is_some() {
            return Err("invalid fullmove or extra field");
        }

        let mut hash = KEYS[RIGHTS + castling as usize];
        if side == Color::Black {
            hash ^= KEYS[SIDE];
        }
        if let Some(sq) = en_passant {
            hash ^= KEYS[EP + sq.file() as usize];
        }
        let mut board = Self {
            pieces: [Bitboard(0); 12],
            occupancy: [Bitboard(0); 3],
            mailbox: [Piece::Empty; 64],
            side,
            castling,
            en_passant,
            halfmove,
            fullmove,
            hash,
        };
        let mut rows = layout.split('/');
        for rank in (0..8).rev() {
            let mut file = 0;
            let mut was_digit = false;
            for c in rows.next().ok_or("missing rank")?.chars() {
                if file >= 8 {
                    return Err("rank too long");
                }
                if let '1'..='8' = c {
                    if was_digit {
                        return Err("adjacent empty counts");
                    }
                    file += c as u8 - b'0';
                    was_digit = true;
                } else {
                    let piece = Piece::ALL
                        .into_iter()
                        .find(|p| p.symbol() == c)
                        .ok_or("unknown piece")?;
                    board.place(Square::new(rank * 8 + file), piece);
                    file += 1;
                    was_digit = false;
                }
            }
            if file != 8 {
                return Err("rank must contain eight squares");
            }
        }
        if rows.next().is_some() {
            return Err("too many ranks");
        }
        Ok(board)
    }

    pub fn to_fen(&self) -> String {
        let mut fen = String::with_capacity(96);
        for rank in (0..8).rev() {
            if rank != 7 {
                fen.push('/');
            }
            let mut empty = 0;
            for piece in &self.mailbox[rank * 8..rank * 8 + 8] {
                if *piece == Piece::Empty {
                    empty += 1;
                } else {
                    if empty > 0 {
                        fen.push(char::from(b'0' + empty));
                    }
                    empty = 0;
                    fen.push(piece.symbol());
                }
            }
            if empty > 0 {
                fen.push(char::from(b'0' + empty));
            }
        }
        fen.push_str(if self.side == Color::White {
            " w "
        } else {
            " b "
        });
        if self.castling == 0 {
            fen.push('-');
        }
        for (i, c) in CASTLING.chars().enumerate() {
            if self.castling & (1 << i) != 0 {
                fen.push(c);
            }
        }
        fen.push(' ');
        match self.en_passant {
            Some(sq) => write!(fen, "{sq}").unwrap(),
            None => fen.push('-'),
        }
        write!(fen, " {} {}", self.halfmove, self.fullmove).unwrap();
        fen
    }
}

impl fmt::Display for Board {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for rank in (0..8).rev() {
            write!(f, "{} |", rank + 1)?;
            for piece in &self.mailbox[rank * 8..rank * 8 + 8] {
                write!(f, " {}", piece.symbol())?;
            }
            writeln!(f)?;
        }
        write!(f, "    a b c d e f g h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const KIWIPETE: &str = "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1";
    const EP_FENS: [&str; 3] = [
        "r3k2r/8/8/3pP3/8/8/8/R3K2R w KQkq d6 0 19",
        "r3k3/8/8/8/3pP3/8/8/4K2R b Kq e3 0 24",
        "4k2r/8/8/Pp6/8/8/8/R3K3 w Qk b6 0 33",
    ];

    #[test]
    fn fen_round_trips() {
        for fen in [START_FEN, KIWIPETE].into_iter().chain(EP_FENS) {
            assert_eq!(Board::from_fen(fen).unwrap().to_fen(), fen);
        }
    }

    #[test]
    fn representation_agrees() {
        let start = Board::from_fen(START_FEN).unwrap();
        assert_eq!(start.occupancy(Color::White).0, 0xffff);
        assert_eq!(start.occupancy(Color::Black).0, 0xffff << 48);
        assert_eq!(start.piece_at(Square::new(0)), Piece::WhiteRook);
        assert_eq!(start.pieces(Piece::BlackKing).0, 1 << 60);
        let b = Board::from_fen(KIWIPETE).unwrap();
        for index in 0..64 {
            let piece = b.piece_at(Square::new(index));
            let bit = 1u64 << index;
            assert_eq!(b.occupied().0 & bit != 0, piece != Piece::Empty);
            for p in Piece::ALL {
                assert_eq!(b.pieces(p).0 & bit != 0, p == piece);
            }
        }
    }

    #[test]
    fn stable_zobrist() {
        let hash = |fen: &str| Board::from_fen(fen).unwrap().hash();
        assert_eq!(hash(START_FEN), 0x89d38280a69ab9bc);
        assert_eq!(hash(KIWIPETE), hash(KIWIPETE));
        assert_eq!(hash(START_FEN), hash(&START_FEN.replace("0 1", "17 42")));
        assert_ne!(hash(START_FEN), hash(&START_FEN.replace(" w ", " b ")));
        assert_ne!(hash(START_FEN), hash(&START_FEN.replace("KQkq", "KQ")));
        assert_ne!(hash(START_FEN), hash(&START_FEN.replacen('p', "1", 1)));
        assert_ne!(hash(EP_FENS[0]), hash(&EP_FENS[0].replace("d6", "-")));
    }

    #[test]
    fn invalid_fen_returns_error() {
        for bad in [
            "",
            "8/8 w - - 0 1",
            "8/8/8/8/8/8/8/8P w - - 0 1",
            "8/8/8/8/8/8/8/7x w - - 0 1",
            "8/8/8/8/8/8/8/8 b - e6 0 1",
            "8/8/8/8/8/8/8/8 w KK - 0 1",
            "8/8/8/8/8/8/8/8 w - - 0 0",
        ] {
            assert!(Board::from_fen(bad).is_err(), "{bad}");
        }
    }
}
