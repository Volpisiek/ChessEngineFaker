use std::{env, fmt::Write, fs, path::PathBuf};

const ORTHO: [(i8, i8); 4] = [(0, 1), (0, -1), (1, 0), (-1, 0)];
const DIAG: [(i8, i8); 4] = [(1, 1), (1, -1), (-1, 1), (-1, -1)];
const KNIGHT: [(i8, i8); 8] = [
    (1, 2),
    (2, 1),
    (-1, 2),
    (-2, 1),
    (1, -2),
    (2, -1),
    (-1, -2),
    (-2, -1),
];

fn step(sq: i8, (dx, dy): (i8, i8)) -> Option<i8> {
    let (x, y) = (sq % 8 + dx, sq / 8 + dy);
    ((0..8).contains(&x) && (0..8).contains(&y)).then_some(y * 8 + x)
}

fn rays(sq: i8, dirs: &[(i8, i8)], blockers: u64, omit_edges: bool) -> u64 {
    let mut result = 0;
    for &dir in dirs {
        let mut pos = sq;
        while let Some(next) = step(pos, dir) {
            if omit_edges && step(next, dir).is_none() {
                break;
            }
            result |= 1 << next;
            if blockers & (1 << next) != 0 {
                break;
            }
            pos = next;
        }
    }
    result
}

// Deterministic sparse multipliers. Only collisions with identical attacks are safe.
fn find_magic(mask: u64, cases: &[(u64, u64)], table: &mut [u64], seed: &mut u64) -> u64 {
    let mut next = || {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    };
    let shift = 64 - mask.count_ones();
    let mut stamps = vec![0; table.len()];
    'candidate: for epoch in 1..u32::MAX {
        let magic = next() & next() & next();
        if (mask.wrapping_mul(magic) >> 56).count_ones() < 6 {
            continue;
        }
        for &(occ, attacks) in cases {
            let i = (occ.wrapping_mul(magic) >> shift) as usize;
            if stamps[i] == epoch && table[i] != attacks {
                continue 'candidate;
            }
            stamps[i] = epoch;
            table[i] = attacks;
        }
        return magic;
    }
    panic!("magic search failed for mask {mask:x}");
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut src = String::new();
    for (name, dirs) in [
        ("KNIGHT", &KNIGHT[..]),
        ("KING", &[ORTHO, DIAG].concat()[..]),
        ("WHITE_PAWN", &[(-1, 1), (1, 1)][..]),
        ("BLACK_PAWN", &[(-1, -1), (1, -1)][..]),
    ] {
        let masks: Vec<u64> = (0..64)
            .map(|s| {
                dirs.iter()
                    .filter_map(|&d| step(s, d))
                    .fold(0, |bits, t| bits | (1 << t))
            })
            .collect();
        writeln!(src, "pub static {name}: [u64;64] = {masks:?};").unwrap();
    }
    let mut seed = 0x9e3779b97f4a7c15;
    let mut table = Vec::new();
    for (name, dirs) in [("ROOK", ORTHO), ("BISHOP", DIAG)] {
        writeln!(src, "static {name}: [Magic;64] = [").unwrap();
        for sq in 0..64 {
            let mask = rays(sq, &dirs, 0, true);
            let mut cases = Vec::new();
            let mut subset = 0u64;
            loop {
                cases.push((subset, rays(sq, &dirs, subset, false)));
                subset = subset.wrapping_sub(mask) & mask;
                if subset == 0 {
                    break;
                }
            }
            let offset = table.len();
            table.resize(offset + cases.len(), 0);
            let multiplier = find_magic(mask, &cases, &mut table[offset..], &mut seed);
            let shift = 64 - mask.count_ones();
            writeln!(
                src,
                "Magic {{mask:{mask},multiplier:{multiplier},shift:{shift},offset:{offset}}},"
            )
            .unwrap();
        }
        src.push_str("];\n");
    }
    writeln!(src, "static ATTACKS: [u64;{}] = {table:?};", table.len()).unwrap();
    fs::write(out.join("tables.rs"), src).unwrap();
}
