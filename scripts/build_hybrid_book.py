"""Build, merge and verify standard Polyglot books. Requires python-chess."""

import argparse
from collections import Counter
import math
from pathlib import Path
import struct
from tempfile import NamedTemporaryFile
import shutil

import chess
import chess.pgn
import chess.polyglot as poly

BOOKS = Path(__file__).resolve().parents[1] / "books"
RECORD = struct.Struct(">QHHI")


def encode(board, move):
    # Polyglot castles target the rook, as in Chess960 UCI.
    m = chess.Move.from_uci(board.uci(move, chess960=True))
    promotion = m.promotion - 1 if m.promotion else 0
    return (promotion << 12) | (m.from_square << 6) | m.to_square


def from_pgn(path, depth, minimum):
    counts = Counter()
    with path.open(encoding="utf-8-sig") as src:
        while game := chess.pgn.read_game(src):
            if game.errors or game.headers.is_chess960() or type(game.board()) is not chess.Board:
                raise ValueError("Expected valid standard chess PGN")
            board = game.board()
            for ply, move in enumerate(game.mainline_moves()):
                if ply >= depth:
                    break
                if move not in board.legal_moves:
                    raise ValueError(f"Illegal move: {move}")
                counts[poly.zobrist_hash(board), encode(board, move)] += 1
                board.push(move)
    return {k: v for k, v in counts.items() if v >= minimum}


def records(path):
    if not path.stat().st_size or path.stat().st_size % RECORD.size:
        raise ValueError(f"Invalid book length: {path}")
    previous = -1
    with poly.open_reader(str(path)) as reader:
        for entry in reader:
            raw = entry.raw_move
            if (entry.key < previous or raw >> 12 > 4
                    or entry.move.from_square == entry.move.to_square):
                raise ValueError(f"Unsorted or invalid record: {entry}")
            previous = entry.key
            yield entry.key, raw, entry.weight


def merge(args):
    weights = Counter()
    for path, factor in [(args.base, args.base_weight), (args.overlay, args.overlay_weight)]:
        if not math.isfinite(factor) or not 0 <= factor <= 65535:
            raise ValueError("Weight multiplier must be in 0..65535")
        for key, raw, weight in records(path):
            weights[key, raw] += weight * factor
    return weights


def verify(path, expected=None):
    # A hash alone cannot recover a board. Check legality wherever reachable
    # from startpos, and verify binary encoding for every record.
    count = 0
    for key, raw, weight in records(path):
        if expected is not None and expected.get((key, raw)) != weight:
            raise ValueError("Polyglot round-trip mismatch")
        count += 1
    if expected is not None and count != len(expected):
        raise ValueError("Missing records")
    seen = set()
    todo = [chess.Board()]
    checked = 0
    with poly.open_reader(str(path)) as reader:
        while todo:
            board = todo.pop()
            key = poly.zobrist_hash(board)
            if key in seen:
                continue
            seen.add(key)
            for entry in reader.find_all(key, minimum_weight=0):
                move = board.parse_uci(entry.move.uci())
                if encode(board, move) != entry.raw_move:
                    raise ValueError(f"Noncanonical move: {entry}")
                child = board.copy(stack=False)
                child.push(move)
                todo.append(child)
                checked += 1
    print(f"{count} records verified, {checked} checked for legality from startpos")


def write(path, weights):
    if path.suffix.lower() != ".bin" or path.resolve() == (BOOKS / "book.bin").resolve():
        raise ValueError("Use a new .bin file other than books/book.bin")
    entries = {k: min(65535, round(v)) for k, v in weights.items() if round(v) > 0}
    if not entries:
        raise ValueError("No positive entries after filtering")
    with NamedTemporaryFile(suffix=".bin", delete=False) as tmp:
        temp = Path(tmp.name)
    try:
        with temp.open("wb") as stream:
            for (key, raw), weight in sorted(entries.items()):
                stream.write(RECORD.pack(key, raw, weight, 0))
        verify(temp, entries)
        with temp.open("rb") as src, path.open("xb") as dst:
            shutil.copyfileobj(src, dst)
    finally:
        temp.unlink()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    build = sub.add_parser("build")
    build.add_argument("pgn", type=Path)
    build.add_argument("--depth", type=int, default=20, help="Maximum plies per game")
    build.add_argument("--min-count", type=int, default=2)
    combine = sub.add_parser("merge")
    combine.add_argument("base", type=Path)
    combine.add_argument("--overlay", type=Path, default=BOOKS / "book_v102.bin")
    combine.add_argument("--base-weight", type=float, default=1)
    combine.add_argument("--overlay-weight", type=float, default=1)
    for command in (build, combine):
        command.add_argument("-o", "--output", required=True, type=Path, help="New .bin path")
    sub.add_parser("verify").add_argument("book", type=Path)
    args = parser.parse_args()
    try:
        if args.action == "verify":
            verify(args.book)
        elif args.action == "build":
            if min(args.depth, args.min_count) < 1:
                parser.error("Depth and min-count must be positive")
            write(args.output, from_pgn(args.pgn, args.depth, args.min_count))
        else:
            write(args.output, merge(args))
    except (OSError, ValueError, IndexError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
