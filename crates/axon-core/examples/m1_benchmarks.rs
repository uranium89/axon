//! Deterministic M1 benchmark harness for 1 / 10 / 100 MiB generated fixtures (issue #12).
//!
//! No large fixture binaries are checked in; fixtures are generated from a fixed
//! `xorshift64*` seed and identified by their 64-bit FNV-1a checksum.
//!
//! Every edit, undo, redo, search, and history-budget assertion is checked;
//! any unexpected error or state mismatch aborts with a non-zero exit code.
//!
//! Usage (release profile):
//! `cargo run -p axon-core --release --locked --example m1_benchmarks`
//! `cargo run -p axon-core --release --locked --example m1_benchmarks -- --max-mib 10 --iterations 1000`

use axon_core::{
    find_matches, CancelToken, Document, DocumentId, HistoryLimits, SearchOptions, TextBuffer,
};
use std::env;
use std::fs;
use std::hint::black_box;
use std::time::Instant;

const DEFAULT_SEED: u64 = 0x4158_4f4e_0000_0012;
const DEFAULT_MAX_MIB: usize = 100;
const DEFAULT_ITERATIONS: usize = 1_000;

const SAMPLE_LINES: &[&str] = &[
    "fn process(item: usize) -> usize { item.wrapping_add(1) }\n",
    "let msg = \"hello axon world FooBar\";\r\n",
    "cafe\u{0301} naive\u{0308} a\u{0300}\u{0327} combining\n",
    "日本語テスト（全角記号），漢字界\r\n",
    "한국어 편집기 테스트\tワイド幅\n",
    "emoji: 🦀 👩‍💻 👍🏽 🇻🇳 done\r\n",
    "bidi sample: مرحبا שלום mixed(123)\n",
];

fn main() {
    let (max_mib, iterations) = parse_args();
    println!("M1 benchmark harness (AX-011 / #12)");
    println!("seed=0x{DEFAULT_SEED:016x} max_mib={max_mib} iterations={iterations}");
    print_host_info();
    println!(
        "Note: in-memory TextBuffer::new excludes SSD I/O; measure cold file open separately."
    );
    println!("Note: search case-insensitive folding is ASCII-only (eq_ignore_ascii_case).");

    let tiers: &[usize] = &[1, 10, 100];
    for &mib in tiers {
        if mib > max_mib {
            continue;
        }
        let target_bytes = mib * 1024 * 1024;
        let (fixture, checksum) = generate_fixture(DEFAULT_SEED, target_bytes);
        let actual_bytes = fixture.len();

        // 1) In-memory open (TextBuffer construction).
        let open_start = Instant::now();
        let buffer = TextBuffer::new(fixture);
        let open_ms = ns_to_ms(open_start.elapsed().as_nanos() as u64);
        let lines = buffer.len_lines();

        println!();
        println!(
            "fixture_{mib}mib: bytes={actual_bytes} lines={lines} fnv1a_64=0x{checksum:016x} open_ms={open_ms:.3}"
        );

        // 2) Chunked literal search: full scan (case-insensitive ASCII), capped, cancelled.
        let search_start = Instant::now();
        let found = find_matches(
            &buffer,
            "foobar",
            SearchOptions {
                case_sensitive: false,
                max_matches: None,
            },
            None,
        )
        .expect("full search must succeed");
        let search_ms = ns_to_ms(search_start.elapsed().as_nanos() as u64);
        println!(
            "search_full_{mib}mib: matches={} bytes_scanned={actual_bytes} ms={search_ms:.3}",
            found.len()
        );
        assert!(
            !found.is_empty(),
            "expected matches for 'foobar' in fixture"
        );
        black_box(&found);

        let cap_start = Instant::now();
        let capped = find_matches(
            &buffer,
            "foobar",
            SearchOptions {
                case_sensitive: false,
                max_matches: Some(10),
            },
            None,
        )
        .expect("capped search must succeed");
        let cap_ms = ns_to_ms(cap_start.elapsed().as_nanos() as u64);
        assert_eq!(capped.len(), 10, "capped search must return exact cap");
        println!(
            "search_cap10_{mib}mib: matches={} ms={cap_ms:.3}",
            capped.len()
        );
        black_box(&capped);

        let cancel = CancelToken::new();
        cancel.cancel();
        let cancel_start = Instant::now();
        let cancelled = find_matches(&buffer, "foobar", SearchOptions::default(), Some(&cancel));
        let cancel_us = cancel_start.elapsed().as_nanos() as f64 / 1_000.0;
        assert!(cancelled.is_err(), "pre-cancelled search must return Err");
        println!("search_cancelled_{mib}mib: cancelled=true us={cancel_us:.3}");

        // 3) On 10 MiB tier: measure core insert, delete, undo, redo, and history budgets.
        if mib == 10 {
            let (raw_for_edit, orig_hash) = generate_fixture(DEFAULT_SEED, target_bytes);
            bench_edits_and_history(raw_for_edit, orig_hash, iterations);
        }
    }

    if let Some(rss_kib) = read_peak_rss_kib() {
        let rss_mib = rss_kib as f64 / 1024.0;
        println!();
        println!("peak_rss_kib={rss_kib} peak_rss_mib={rss_mib:.2}");
    } else {
        println!();
        println!("peak_rss_kib=unavailable");
    }
}

fn bench_edits_and_history(fixture: String, original_hash: u64, iterations: usize) {
    let original_bytes = fixture.len();
    let limits = HistoryLimits {
        max_bytes: 32 * 1024 * 1024,
        max_groups: iterations.saturating_mul(2).max(1_000),
    };
    let mut doc = Document::with_id(DocumentId(1), fixture, limits);
    let mut rng: u64 = DEFAULT_SEED ^ 0x55aa_55aa_55aa_55aa;

    let half = (iterations / 2).max(1);
    let mut insert_ns = Vec::with_capacity(half);
    let mut inserted_bytes = 0usize;
    for i in 0..half {
        let len = doc.buffer().len_bytes();
        let approx = if i % 2 == 0 {
            (next_u64(&mut rng) as usize) % len.max(1)
        } else {
            (len / 2).saturating_add(i % 64)
        };
        let pos = clamp_valid_boundary(&doc, approx);
        let rev = doc.revision();
        let payload = "x";
        let start = Instant::now();
        doc.replace(rev, pos..pos, payload)
            .expect("insert edit must succeed");
        insert_ns.push(start.elapsed().as_nanos() as u64);
        inserted_bytes += payload.len();
    }
    assert_eq!(
        doc.buffer().len_bytes(),
        original_bytes + inserted_bytes,
        "buffer byte length after inserts must match"
    );

    let mut delete_ns = Vec::with_capacity(half);
    let mut deleted_bytes = 0usize;
    for i in 0..half {
        let len = doc.buffer().len_bytes();
        assert!(len > 0, "buffer must remain non-empty for delete bench");
        let approx = if i % 2 == 0 {
            (next_u64(&mut rng) as usize) % len
        } else {
            (len / 2).saturating_add(i % 64).min(len - 1)
        };
        let start_pos = clamp_valid_boundary(&doc, approx);
        let end_pos = doc.buffer().next_grapheme_boundary(start_pos);
        if start_pos == end_pos {
            let prev_pos = doc.buffer().prev_grapheme_boundary(start_pos);
            let rev = doc.revision();
            let start = Instant::now();
            doc.replace(rev, prev_pos..start_pos, "")
                .expect("delete edit must succeed");
            delete_ns.push(start.elapsed().as_nanos() as u64);
            deleted_bytes += start_pos - prev_pos;
        } else {
            let rev = doc.revision();
            let start = Instant::now();
            doc.replace(rev, start_pos..end_pos, "")
                .expect("delete edit must succeed");
            delete_ns.push(start.elapsed().as_nanos() as u64);
            deleted_bytes += end_pos - start_pos;
        }
    }
    let post_edit_bytes = doc.buffer().len_bytes();
    assert_eq!(
        post_edit_bytes,
        original_bytes + inserted_bytes - deleted_bytes,
        "buffer byte length after deletes must match"
    );
    let post_edit_hash = fnv1a_64_rope(&doc);

    let ins_p = percentiles(&insert_ns);
    println!(
        "insert_10mib_ms: samples={} bytes_inserted={inserted_bytes} p50={:.4} p95={:.4} p99={:.4} max={:.4}",
        ins_p.samples,
        ns_to_ms(ins_p.p50),
        ns_to_ms(ins_p.p95),
        ns_to_ms(ins_p.p99),
        ns_to_ms(ins_p.max),
    );
    let del_p = percentiles(&delete_ns);
    println!(
        "delete_10mib_ms: samples={} bytes_deleted={deleted_bytes} p50={:.4} p95={:.4} p99={:.4} max={:.4}",
        del_p.samples,
        ns_to_ms(del_p.p50),
        ns_to_ms(del_p.p95),
        ns_to_ms(del_p.p99),
        ns_to_ms(del_p.max),
    );

    // Bounded undo loop using captured count.
    let undo_count = doc.history_stats().undo_groups;
    assert_eq!(
        undo_count,
        half * 2,
        "expected one undo group per insert/delete edit"
    );
    let mut undo_ns = Vec::with_capacity(undo_count);
    for _ in 0..undo_count {
        let start = Instant::now();
        doc.undo().expect("undo must succeed");
        undo_ns.push(start.elapsed().as_nanos() as u64);
    }
    assert_eq!(doc.history_stats().undo_groups, 0);
    assert_eq!(doc.buffer().len_bytes(), original_bytes);
    assert_eq!(
        fnv1a_64_rope(&doc),
        original_hash,
        "undo must restore exact original bytes"
    );
    let undo_p = percentiles(&undo_ns);
    println!(
        "undo_10mib_ms: samples={} restored_bytes={original_bytes} restored_hash_match=true p50={:.4} p95={:.4} p99={:.4} max={:.4}",
        undo_p.samples,
        ns_to_ms(undo_p.p50),
        ns_to_ms(undo_p.p95),
        ns_to_ms(undo_p.p99),
        ns_to_ms(undo_p.max),
    );

    // Bounded redo loop using captured count.
    let redo_count = doc.history_stats().redo_groups;
    assert_eq!(redo_count, undo_count);
    let mut redo_ns = Vec::with_capacity(redo_count);
    for _ in 0..redo_count {
        let start = Instant::now();
        doc.redo().expect("redo must succeed");
        redo_ns.push(start.elapsed().as_nanos() as u64);
    }
    assert_eq!(doc.history_stats().redo_groups, 0);
    assert_eq!(doc.buffer().len_bytes(), post_edit_bytes);
    assert_eq!(
        fnv1a_64_rope(&doc),
        post_edit_hash,
        "redo must restore exact post-edit bytes"
    );
    let redo_p = percentiles(&redo_ns);
    println!(
        "redo_10mib_ms: samples={} restored_bytes={post_edit_bytes} restored_hash_match=true p50={:.4} p95={:.4} p99={:.4} max={:.4}",
        redo_p.samples,
        ns_to_ms(redo_p.p50),
        ns_to_ms(redo_p.p95),
        ns_to_ms(redo_p.p99),
        ns_to_ms(redo_p.max),
    );

    // Small history budget enforcement check.
    let small_limits = HistoryLimits {
        max_bytes: 64,
        max_groups: 4,
    };
    let mut small = Document::with_id(DocumentId(2), "seed".into(), small_limits);
    for _ in 0..20 {
        let rev = small.revision();
        small
            .replace(rev, 0..0, "abcdef")
            .expect("small budget edit must succeed");
    }
    let stats = small.history_stats();
    assert!(stats.undo_groups <= small_limits.max_groups);
    assert!(stats.bytes <= small_limits.max_bytes);
    assert!(stats.dropped_groups > 0);
    for _ in 0..stats.undo_groups {
        small.undo().expect("retained undo entry must succeed");
    }
    assert_eq!(small.history_stats().undo_groups, 0);
    println!(
        "history_budget_check: undo_groups={} max_groups={} bytes={} max_bytes={} dropped_groups={}",
        stats.undo_groups,
        small_limits.max_groups,
        stats.bytes,
        small_limits.max_bytes,
        stats.dropped_groups
    );
}

fn clamp_valid_boundary(doc: &Document, raw: usize) -> usize {
    let mut pos = raw.min(doc.buffer().len_bytes());
    while pos > 0 && doc.buffer().validate_range(&(pos..pos)).is_err() {
        pos -= 1;
    }
    pos
}

fn generate_fixture(seed: u64, target_bytes: usize) -> (String, u64) {
    let mut state = if seed == 0 {
        0x9e37_79b9_7f4a_7c15
    } else {
        seed
    };
    let mut text = String::with_capacity(target_bytes.saturating_add(128));
    text.push('\u{feff}');
    while text.len() < target_bytes {
        let idx = (next_u64(&mut state) as usize) % SAMPLE_LINES.len();
        text.push_str(SAMPLE_LINES[idx]);
    }
    let hash = fnv1a_64(text.as_bytes());
    (text, hash)
}

fn next_u64(state: &mut u64) -> u64 {
    *state ^= *state >> 12;
    *state ^= *state << 25;
    *state ^= *state >> 27;
    state.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn fnv1a_64_rope(doc: &Document) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for chunk in doc.buffer().rope().chunks() {
        for &b in chunk.as_bytes() {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn print_host_info() {
    if let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
        if let Some(model) = cpuinfo
            .lines()
            .find(|l| l.starts_with("model name"))
            .and_then(|l| l.split(':').nth(1))
        {
            println!("cpu_model={}", model.trim());
        }
    }
}

fn read_peak_rss_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|l| l.starts_with("VmHWM:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse::<u64>().ok())
}

struct Percentiles {
    samples: usize,
    p50: u64,
    p95: u64,
    p99: u64,
    max: u64,
}

fn percentiles(samples: &[u64]) -> Percentiles {
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let n = sorted.len().max(1);
    let rank = |pct: usize| -> u64 {
        if sorted.is_empty() {
            return 0;
        }
        let idx = (n * pct).div_ceil(100).saturating_sub(1);
        sorted[idx.min(sorted.len() - 1)]
    };
    Percentiles {
        samples: sorted.len(),
        p50: rank(50),
        p95: rank(95),
        p99: rank(99),
        max: sorted.last().copied().unwrap_or(0),
    }
}

fn ns_to_ms(ns: u64) -> f64 {
    ns as f64 / 1_000_000.0
}

fn parse_args() -> (usize, usize) {
    let mut max_mib = DEFAULT_MAX_MIB;
    let mut iterations = DEFAULT_ITERATIONS;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--max-mib" => {
                if let Some(val) = args.next().and_then(|s| s.parse::<usize>().ok()) {
                    max_mib = val.max(1);
                }
            }
            "--iterations" => {
                if let Some(val) = args.next().and_then(|s| s.parse::<usize>().ok()) {
                    iterations = val.max(1);
                }
            }
            _ => {}
        }
    }
    (max_mib, iterations)
}
