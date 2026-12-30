# ChessEngineFaker

- Rdzeń silnika rozwijaj w `engine/` jako projekt Cargo w języku Rust (edycja 2024).
- Trening NNUE będzie realizowany w Pythonie w `trainer/`. Wagi przechowuj w `weights/`, książki debiutowe w `books/`, a skrypty w `scripts/`.
- Po każdej zmianie uruchom w `engine/` polecenia `cargo test` oraz `cargo clippy --all-targets`. Usuń ostrzeżenia i błędy. Przed oddaniem etapu sprawdź też `cargo build --release`.

## Wydajność

- Reprezentuj pola bitboardami `u64` (a1 = bit 0, h8 = bit 63).
- W gorących pętlach `movegen` i `search` unikaj wszelkich alokacji na stercie, w tym `Vec` i `Box`. Używaj tablic o stałej długości na stosie.
- Zachowaj ustawienia profilu release w Cargo.toml (`opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`).

## Moduły w `engine/src/`

- `main.rs` uruchamia silnik, a `lib.rs` udostępnia moduły.
- `types.rs` definiuje typy podstawowe, a `board.rs` przechowuje stan pozycji, obsługuje FEN i oblicza hash Zobrista.
- `movegen.rs` generuje ruchy, `search.rs` przeszukuje drzewo, a `eval.rs` ocenia pozycję.
- `uci.rs` obsługuje protokół UCI, a `book.rs` książkę debiutową.
