# ChessEngineFaker — Antigravity / Neon Medium

## Git i ochrona działającego bota

Gałąź `v1.0.4` śledzi `origin/v1.0.4`, baza `98e6bbb` z v1.0.3. Ostatni commit kodu `a984574` (pipeline Polyglot i opcje UCI). Następny commit to ten dokument, `docs: add handoff for Antigravity orchestrator`. Lokalny tag `v1.0.1`. Sprawdź `git log -2 --oneline` i `git status -sb`. Przed zapisem dokumentu poza commitem pozostały poniższe zmiany.

```text
 M books/book.bin
?? matches/
?? scripts/match_viewer.py
```

Zachowaj te lokalne dane. Nie używaj zbiorczego git add. Viewer i PGN nie są dostępne po świeżym klonie. Nie publikuj `scripts/lichess-bot/` ani tokenu.

| Katalog w engine/ | Zawartość | Zasada |
|---|---|---|
| target/release/ | działający bot Lichess, EXE zgodny sumą SHA-256 z 1.0.2 | chroniony |
| target_v101/ | chess-engine-faker-v101.exe z tagu | chroniony |
| target_v102/release/ | 1.0.2 | chroniony |
| target_v103/release/ | 1.0.3 | chroniony |
| target_v104/release/ | 1.0.4 po kroku 1 | bieżący build |

Windows blokuje używane EXE. Nie zatrzymuj bota, nie nadpisuj powyższych chronionych katalogów ani `books/book.bin`. Każda wersja ma oddzielny target. Czytaj AGENTS.md. Cargo uruchamiaj z engine/ wyłącznie z `--target-dir target_v104`. Format sprawdzaj bezpośrednio rustfmt, bo cargo fmt nie przyjmuje tej flagi.

## Wyniki

Startpos, OwnBook=false, ostatnia ukończona iteracja. Historycznie 1.0.1 osiągał depth 10 / 1,94 mln NPS w 1 s oraz 12 / 2,12 mln w 5+0. 1.0.2 osiągał 11 / 3,88 mln i 12 / 3,86 mln. Późniejsze pomiary przy wspólnym obciążeniu (mediany trzech prób).

| Wersja | movetime 1000, depth / NPS | wtime 300000 btime 300000, depth / NPS |
|---|---|---|
| 1.0.2 | 10 / 2 444 909 | 12 / 2 324 523 |
| 1.0.3 | 12 / 1 351 109 | 14 / 1 321 784 |

Bilans W/D/L nowszego silnika według użytkownika wynosi 1.0.2 vs 1.0.1 **6/4/0**, 1.0.3 vs 1.0.2 **9/1/0**. Małe próbki. 1.0.4 ma 44/44 testów debug i release, Clippy, rustfmt i build release OK. Brak benchmarku i meczu 1.0.4. King Safety odłożone.

## Mapa

- `engine/src/` — main/lib uruchomienie, uci protokół i wątek wyszukiwania, types/board bitboardy, FEN, hash, make/unmake, attacks/movegen/perft tablice Magic i weryfikacja.
- search — jednowątkowy negamax, PVS, qsearch, NMP, LMR, LMP, IIR, historia i countermoves. tt — tablica transpozycji. see — wymiany z x-ray. eval i eval/pesto — inkrementalne MG/EG, piony, wieże, para gońców. Bez alokacji w gorących pętlach.
- book/polyglot_keys — niezależny hash Polyglot, wyszukiwanie binarne i ważony wybór. Domyślna książka silnika `books/book_v102.bin` z `scripts/generate_book.py`. Aktywny `books/book.bin` pozostaje osobno.
- `scripts/build_hybrid_book.py` — build liczy ruchy głównej linii PGN, merge sumuje wagi par klucz/ruch (limit 65535, learn=0), verify sprawdza strukturę i legalność od startpos. Dla odłączonych pozycji sam hash nie wystarcza do odtworzenia planszy. Test z lokalnego PGN dał 36 wpisów i po merge 756/756 legalnych w engine/target_v104/test_hybrid.bin.
- UCI OwnBook=true, BookPath, BookDepth=40 półruchów od numeru ruchu FEN (0 wyłącza), BookMinWeight=1. Brak trafienia uruchamia search. Nowa książka wymaga jawnego BookPath.

## Kolejka

1. Pozyskaj duży, legalnie dostępny standardowy PGN lub bazę Polyglot z licencją na redystrybucję. Sprawdź skalę wag przed merge. Skrypt wymaga nowych ścieżek wyjściowych. Dla gotowej bazy pomiń build. Przykład z katalogu repo.
```powershell
$py = '.\scripts\lichess-bot\.venv\Scripts\python.exe'
& $py scripts/build_hybrid_book.py build games.pgn --depth 20 --min-count 5 -o books/base.bin
& $py scripts/build_hybrid_book.py merge books/base.bin --base-weight 1 --overlay-weight 2 -o books/book_v104.bin
& $py scripts/build_hybrid_book.py verify books/book_v104.bin
```
2. Lazy SMP — dodaj UCI Threads (domyślnie 1), prywatne Board i heurystyki na wątek, wspólną bezblokadową TT na AtomicU64 z weryfikacją spójności odczytu. Wspólny stop, jeden bestmove.
3. Zacznij King Safety od bezalokacyjnej osłony pionowej w MG, dodaj testy symetrii i benchmark 1 s bez książki. Potem mobilność, Singular Extensions i ProbCut. Mierz każdą zmianę osobno.
4. Porównaj 1.0.4 z 1.0.3 parami ze zmianą kolorów. Lokalny viewer używa portu 18080, domyślnie 10 partii 10+0.1, OwnBook=false, 1.0.3 vs 1.0.2, matches/v103_vs_v102.pgn. Nazwy z UCI lub --name-a / --name-b. Obsługuje też --no-browser i --exit-after-match. Dopisuje PGN. Do testu samej książki trzeba zmienić konfigurację OwnBook w viewerze.
5. Opcjonalnie NNUE `(768 -> 256)x2 -> 1`, trening Python w trainer/, wagi w weights/, inferencja Rust.

## Weryfikacja PowerShell z katalogu repo

```powershell
Push-Location engine
cargo test --target-dir target_v104
cargo clippy --all-targets --target-dir target_v104
rustfmt --edition 2024 --check src/lib.rs src/main.rs tests/uci.rs build.rs
cargo test --release --target-dir target_v104
cargo build --release --target-dir target_v104
Pop-Location
$py = '.\scripts\lichess-bot\.venv\Scripts\python.exe'
& $py scripts/match_viewer.py --help
& $py scripts/match_viewer.py --engine-a engine/target_v104/release/chess-engine-faker.exe --engine-b engine/target_v103/release/chess-engine-faker.exe --name-a 1.0.4 --name-b 1.0.3 --games 10 --time 10 --inc 0.1 --port 18080 --pgn matches/v104_vs_v103.pgn
```
