//! Same-host original-coordinate edit benchmark for #63.
use axon_core::{Document, Edit, Origin, Transaction, UndoGroupId};
use std::{hint::black_box, time::Instant};

fn stats(samples: &mut [u128]) -> (u128, u128, u128) {
    samples.sort_unstable();
    let percentile = |p: usize| samples[(samples.len() * p).div_ceil(100) - 1];
    (percentile(50), percentile(95), *samples.last().unwrap())
}

fn main() {
    const SAMPLES: usize = 1000;
    for mib in [10, 100] {
        let len = mib * 1024 * 1024;
        let line = "abc\r\nxyz\n";
        let mut fixture = line.repeat(len / line.len());
        fixture.push_str(&"a".repeat(len - fixture.len()));
        for count in [1, 2] {
            let mut doc = Document::new(fixture.clone());
            let positions = [len / 4, len * 3 / 4].map(|mut offset| {
                while doc.buffer().validate_range(&(offset..offset)).is_err() {
                    offset += 1;
                }
                offset
            });
            let mut apply_ns = Vec::with_capacity(SAMPLES);
            let mut undo_ns = Vec::with_capacity(SAMPLES);
            let mut redo_ns = Vec::with_capacity(SAMPLES);
            for _ in 0..SAMPLES {
                let edits: Vec<_> = positions[..count]
                    .iter()
                    .map(|&pos| Edit::new(pos..pos, "X"))
                    .collect();
                let tx = Transaction {
                    document: doc.id(),
                    expected_revision: doc.revision(),
                    origin: Origin::User,
                    undo_group: UndoGroupId(1),
                    edits,
                };
                let now = Instant::now();
                let result = doc.apply(tx).unwrap();
                apply_ns.push(now.elapsed().as_nanos());
                black_box(result);
                assert_eq!(doc.buffer().len_bytes(), len + count);

                let now = Instant::now();
                black_box(doc.undo().unwrap());
                undo_ns.push(now.elapsed().as_nanos());
                assert_eq!(doc.buffer().len_bytes(), len);

                let now = Instant::now();
                black_box(doc.redo().unwrap());
                redo_ns.push(now.elapsed().as_nanos());
                assert_eq!(doc.buffer().len_bytes(), len + count);

                doc.undo().unwrap();
                assert_eq!(doc.buffer().len_bytes(), len);
            }
            assert_eq!(doc.text(), fixture);
            for (phase, samples) in [
                ("apply", &mut apply_ns),
                ("undo", &mut undo_ns),
                ("redo", &mut redo_ns),
            ] {
                let (p50, p95, max) = stats(samples);
                println!("{mib}MiB {count}edit {phase} n={SAMPLES} p50_ns={p50} p95_ns={p95} max_ns={max}");
            }
        }
    }
}
