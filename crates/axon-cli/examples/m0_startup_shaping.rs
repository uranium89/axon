//! M0 spike runner for measuring minimal CLI subprocess startup latency and
//! deterministic mixed-Unicode cell-layout throughput (issue #15).
//!
//! Run in release mode:
//! `cargo run -p axon-cli --release --example m0_startup_shaping`

use axon_cli::shaping_spike::{
    analyze_layout, compute_percentiles, generate_fixture, DEFAULT_TAB_WIDTH,
};
use std::env;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::time::Instant;

const STARTUP_SAMPLES: usize = 30;
const LAYOUT_SAMPLES: usize = 30;
const FIXTURE_SEED: u64 = 0x4158_4f4e_0000_0015;
const FIXTURE_BYTES: usize = 1024 * 1024; // 1 MiB

fn main() -> io::Result<()> {
    if env::args().any(|arg| arg == "--startup-probe") {
        let mut out = io::stdout().lock();
        out.write_all(b"ready\n")?;
        out.flush()?;
        return Ok(());
    }

    let exe = env::current_exe()?;
    let mut startup_ns = Vec::with_capacity(STARTUP_SAMPLES);
    for _ in 0..STARTUP_SAMPLES {
        let start = Instant::now();
        let mut child = Command::new(&exe)
            .arg("--startup-probe")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut buf = [0u8; 8];
        if let Some(mut stdout) = child.stdout.take() {
            let n = stdout.read(&mut buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "startup probe produced no output",
                ));
            }
        }
        let status = child.wait()?;
        if !status.success() {
            return Err(io::Error::other(format!(
                "startup probe exited with {status}"
            )));
        }
        startup_ns.push(start.elapsed().as_nanos() as u64);
    }

    let fixture = generate_fixture(FIXTURE_SEED, FIXTURE_BYTES);
    let mut layout_ns = Vec::with_capacity(LAYOUT_SAMPLES);
    let mut last_stats = None;
    for _ in 0..LAYOUT_SAMPLES {
        let start = Instant::now();
        let stats = analyze_layout(&fixture.text, DEFAULT_TAB_WIDTH);
        let elapsed = start.elapsed().as_nanos() as u64;
        std::hint::black_box(stats);
        last_stats = Some(stats);
        layout_ns.push(elapsed);
    }

    let startup = compute_percentiles(&startup_ns)
        .ok_or_else(|| io::Error::other("missing startup samples"))?;
    let layout = compute_percentiles(&layout_ns)
        .ok_or_else(|| io::Error::other("missing layout samples"))?;
    let stats = last_stats.ok_or_else(|| io::Error::other("missing layout stats"))?;

    println!("M0 startup + Unicode layout spike (std-only, headless)");
    println!("Note: subprocess startup measures warm OS page-cache spawn without TUI/GPU init;");
    println!(
        "      layout estimator approximates scalar display width without HarfBuzz/bidi shaping."
    );
    println!(
        "startup_ms: samples={} min={:.3} p50={:.3} p95={:.3} p99={:.3} max={:.3}",
        startup.samples,
        ns_to_ms(startup.min_ns),
        ns_to_ms(startup.p50_ns),
        ns_to_ms(startup.p95_ns),
        ns_to_ms(startup.p99_ns),
        ns_to_ms(startup.max_ns),
    );
    println!(
        "fixture: seed=0x{:016x} bytes={} fnv1a_64=0x{:016x} scalars={} lines={} wide={} zero_width={} crlf={} lf={} max_line_width={}",
        fixture.seed,
        stats.bytes,
        fixture.fnv1a_64,
        stats.scalars,
        stats.lines,
        stats.wide_scalars,
        stats.zero_width_scalars,
        stats.crlf_lines,
        stats.lf_lines,
        stats.max_line_width,
    );
    println!(
        "layout_1mib_ms: samples={} min={:.3} p50={:.3} p95={:.3} p99={:.3} max={:.3}",
        layout.samples,
        ns_to_ms(layout.min_ns),
        ns_to_ms(layout.p50_ns),
        ns_to_ms(layout.p95_ns),
        ns_to_ms(layout.p99_ns),
        ns_to_ms(layout.max_ns),
    );

    Ok(())
}

fn ns_to_ms(ns: u64) -> f64 {
    ns as f64 / 1_000_000.0
}
