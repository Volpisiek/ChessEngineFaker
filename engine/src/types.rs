use std::fmt;

/// a1 = 0, h8 = 63.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct Square(u8);

impl Square {
    pub const fn new(index: u8) -> Self {
        assert!(index < 64);
        Self(index)
    }

    pub const fn index(self) -> usize {
        self.0 as usize
    }

    pub const fn file(self) -> u8 {
        self.0 & 7
    }
}

impl fmt::Display for Square {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", char::from(b'a' + self.file()), 1 + self.0 / 8)
    }
}

/// Low to high bits: source (6), destination (6), flags (4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct Move(u16);

impl Move {
    pub const QUIET: u8 = 0;
    pub const DOUBLE: u8 = 1;
    pub const CASTLE: u8 = 2;
    pub const CAPTURE: u8 = 4;
    pub const EP: u8 = 5;
    // Bits 0..1 select knight, bishop, rook or queen. Bit 2 marks a capture.
    pub const PROMOTION: u8 = 8;
    pub const EMPTY: Self = Self(0);

    pub const fn raw(self) -> u16 {
        self.0
    }

    pub const fn from_raw(raw: u16) -> Self {
        Self(raw)
    }

    pub const fn is_promotion(self) -> bool {
        self.flags() & Self::PROMOTION != 0
    }

    pub const fn new(from: Square, to: Square, flags: u8) -> Self {
        assert!(flags < 16);
        Self(from.0 as u16 | (to.0 as u16) << 6 | (flags as u16) << 12)
    }

    pub const fn from(self) -> Square {
        Square((self.0 & 63) as u8)
    }

    pub const fn to(self) -> Square {
        Square(((self.0 >> 6) & 63) as u8)
    }

    pub const fn flags(self) -> u8 {
        (self.0 >> 12) as u8
    }
}

impl fmt::Display for Move {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.from(), self.to())?;
        if self.is_promotion() {
            write!(f, "{}", char::from(b"nbrq"[(self.flags() & 3) as usize]))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct Bitboard(pub u64);

impl Bitboard {
    pub const fn lsb(self) -> Option<Square> {
        if self.0 == 0 {
            None
        } else {
            Some(Square(self.0.trailing_zeros() as u8))
        }
    }

    pub fn pop_lsb(&mut self) -> Option<Square> {
        let square = self.lsb()?;
        self.0 &= self.0 - 1;
        Some(square)
    }

    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Color {
    White,
    Black,
}

impl Color {
    pub const fn other(self) -> Self {
        match self {
            Self::White => Self::Black,
            Self::Black => Self::White,
        }
    }
    pub const fn piece(self, kind: Kind) -> Piece {
        Piece::ALL[self as usize * 6 + kind as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Pawn,
    Knight,
    Bishop,
    Rook,
    Queen,
    King,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Piece {
    WhitePawn,
    WhiteKnight,
    WhiteBishop,
    WhiteRook,
    WhiteQueen,
    WhiteKing,
    BlackPawn,
    BlackKnight,
    BlackBishop,
    BlackRook,
    BlackQueen,
    BlackKing,
    Empty,
}

impl Piece {
    pub const ALL: [Self; 12] = [
        Self::WhitePawn,
        Self::WhiteKnight,
        Self::WhiteBishop,
        Self::WhiteRook,
        Self::WhiteQueen,
        Self::WhiteKing,
        Self::BlackPawn,
        Self::BlackKnight,
        Self::BlackBishop,
        Self::BlackRook,
        Self::BlackQueen,
        Self::BlackKing,
    ];

    pub fn symbol(self) -> char {
        char::from(b"PNBRQKpnbrqk."[self as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_move() {
        assert_eq!(size_of::<Move>(), 2);
        let mv = Move::new(Square::new(54), Square::new(63), 13);
        assert_eq!(
            (mv.from().index(), mv.to().index(), mv.flags()),
            (54, 63, 13)
        );
    }

    #[test]
    fn bits_in_order() {
        let mut bits = Bitboard((1 << 63) | 5);
        assert_eq!(bits.count(), 3);
        for i in [0, 2, 63] {
            assert_eq!(bits.lsb(), Some(Square::new(i)));
            assert_eq!(bits.pop_lsb(), Some(Square::new(i)));
        }
        assert_eq!(bits.pop_lsb(), None);
        assert_eq!(bits.count(), 0);
    }
}
