//! 100 MiB ANSI colored high-throughput stress benchmark for `TerminalEngine` + UI frame prep.

use std::{
    hint::black_box,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use core_types::TerminalSize;
use memory_stats::memory_stats;
use term_engine::{DEFAULT_SCROLLBACK_LINES, TerminalConfig, TerminalEngine};
use ui::{TerminalPalette, coalesce_row_backgrounds};

const CORPUS_SIZE_BYTES: usize = 4 * 1024 * 1024;
const PACING_INTERVAL: Duration = Duration::from_millis(8);

struct Args {
    mb: usize,
    chunk_kib: usize,
    cols: u16,
    rows: u16,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            mb: 100,
            chunk_kib: 32,
            cols: 120,
            rows: 40,
        }
    }
}

fn parse_args() -> Args {
    let mut cfg = Args::default();
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        if let Some(val) = arg.strip_prefix("--mb=") {
            cfg.mb = val.parse().expect("invalid --mb value");
        } else if arg == "--mb" {
            let val = iter.next().expect("--mb requires a value");
            cfg.mb = val.parse().expect("invalid --mb value");
        } else if let Some(val) = arg.strip_prefix("--chunk-kib=") {
            cfg.chunk_kib = val.parse().expect("invalid --chunk-kib value");
        } else if arg == "--chunk-kib" {
            let val = iter.next().expect("--chunk-kib requires a value");
            cfg.chunk_kib = val.parse().expect("invalid --chunk-kib value");
        } else if let Some(val) = arg.strip_prefix("--cols=") {
            cfg.cols = val.parse().expect("invalid --cols value");
        } else if arg == "--cols" {
            let val = iter.next().expect("--cols requires a value");
            cfg.cols = val.parse().expect("invalid --cols value");
        } else if let Some(val) = arg.strip_prefix("--rows=") {
            cfg.rows = val.parse().expect("invalid --rows value");
        } else if arg == "--rows" {
            let val = iter.next().expect("--rows requires a value");
            cfg.rows = val.parse().expect("invalid --rows value");
        }
    }
    assert!(cfg.mb > 0, "--mb must be >= 1");
    assert!(cfg.chunk_kib > 0, "--chunk-kib must be >= 1");
    cfg
}

struct Xorshift64(u64);

impl Xorshift64 {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_u8(&mut self) -> u8 {
        (self.next_u64() & 0xff) as u8
    }
}

fn generate_ansi_corpus(size_bytes: usize) -> Vec<u8> {
    let mut rng = Xorshift64(0x5EED_CAFE_BABE_1337);
    let mut buf = Vec::with_capacity(size_bytes + 512);
    let mut line_no: u64 = 0;

    while buf.len() < size_bytes {
        let fg_r = rng.next_u8();
        let fg_g = rng.next_u8();
        let fg_b = rng.next_u8();
        let bg_r = rng.next_u8() / 4;
        let bg_g = rng.next_u8() / 4;
        let bg_b = rng.next_u8() / 4;
        let idx = rng.next_u8();
        let sgr = match line_no % 4 {
            0 => "1",
            1 => "3",
            2 => "4",
            _ => "0",
        };

        let line = format!(
            "\x1b[{sgr};38;2;{fg_r};{fg_g};{fg_b};48;2;{bg_r};{bg_g};{bg_b}m[{line_no:08}] \
             \x1b[38;5;{idx}mINFO worker::stream throughput=50MB/s \
             \x1b[0;32m高吞吐终端测试 \x1b[36mitem={:04x}\x1b[0m\r\n",
            rng.next_u64() & 0xffff
        );
        buf.extend_from_slice(line.as_bytes());
        line_no += 1;
    }

    buf.truncate(size_bytes);
    buf
}

fn percentile_us(sorted_us: &[u64], pct: f64) -> f64 {
    if sorted_us.is_empty() {
        return 0.0;
    }
    let idx = (((sorted_us.len() - 1) as f64) * pct).round() as usize;
    sorted_us[idx] as f64 / 1000.0
}

fn mean_ms(samples_us: &[u64]) -> f64 {
    if samples_us.is_empty() {
        return 0.0;
    }
    let sum: u128 = samples_us.iter().map(|&v| u128::from(v)).sum();
    (sum as f64 / samples_us.len() as f64) / 1000.0
}

fn rss_mib(bytes: usize) -> f64 {
    bytes as f64 / (1024.0 * 1024.0)
}

fn main() {
    let args = parse_args();
    let target_bytes = args.mb * 1024 * 1024;
    let chunk_bytes = args.chunk_kib * 1024;

    println!(
        "Generating 4 MiB deterministic ANSI/CJK corpus for {} MiB stress run...",
        args.mb
    );
    let corpus = generate_ansi_corpus(CORPUS_SIZE_BYTES);

    let engine = Arc::new(TerminalEngine::new(TerminalConfig::new(TerminalSize::new(
        args.cols, args.rows,
    ))));
    // Clear initial constructor dirty state before timing concurrent frames.
    let _ = engine.take_dirty();

    let baseline_rss = memory_stats().map(|m| m.physical_mem).unwrap_or(0);
    let done = Arc::new(AtomicBool::new(false));
    let ui_done = Arc::clone(&done);
    let ui_engine = Arc::clone(&engine);

    let ui_thread = thread::Builder::new()
        .name("kazeterm-bench-ui".to_owned())
        .spawn(move || {
            let palette = TerminalPalette::default();
            let mut snap_us_samples: Vec<u64> = Vec::with_capacity(2048);
            let mut prep_us_samples: Vec<u64> = Vec::with_capacity(2048);
            let mut peak_rss = baseline_rss;
            let mut next_tick = Instant::now() + PACING_INTERVAL;

            while !ui_done.load(Ordering::Acquire) {
                if ui_engine.take_dirty() {
                    let t0 = Instant::now();
                    let snap = ui_engine.snapshot();
                    let snap_us = t0.elapsed().as_micros() as u64;

                    let mut checksum = 0u64;
                    for (row_idx, row_cells) in snap.lines.iter().enumerate() {
                        let runs = coalesce_row_backgrounds(
                            row_cells,
                            row_idx,
                            snap.display_offset,
                            snap.selection,
                            &palette,
                        );
                        checksum = checksum.wrapping_add(runs.len() as u64);
                        for cell in row_cells {
                            let (fg, bg) = palette.effective_colors(cell, false);
                            checksum = checksum
                                .wrapping_add(fg.h.to_bits() as u64)
                                .wrapping_add(bg.l.to_bits() as u64);
                        }
                    }
                    black_box(checksum);

                    let prep_us = t0.elapsed().as_micros() as u64;
                    snap_us_samples.push(snap_us);
                    prep_us_samples.push(prep_us);

                    if let Some(stats) = memory_stats() {
                        peak_rss = peak_rss.max(stats.physical_mem);
                    }
                }

                let now = Instant::now();
                if next_tick > now {
                    thread::sleep(next_tick - now);
                    next_tick += PACING_INTERVAL;
                } else {
                    next_tick = now + PACING_INTERVAL;
                }
            }

            (snap_us_samples, prep_us_samples, peak_rss)
        })
        .expect("spawn UI pacing thread");

    let start = Instant::now();
    let mut sent = 0usize;
    let mut offset = 0usize;
    while sent < target_bytes {
        let remaining = target_bytes - sent;
        let len = remaining.min(chunk_bytes).min(corpus.len() - offset);
        engine.feed_bytes(&corpus[offset..offset + len]);
        sent += len;
        offset = (offset + len) % corpus.len();
    }
    let elapsed = start.elapsed();

    done.store(true, Ordering::Release);
    let (mut snap_samples, mut prep_samples, mut peak_rss) =
        ui_thread.join().expect("join UI pacing thread");

    // Final snapshot & RSS sample after flood completes.
    let final_t0 = Instant::now();
    let final_snap = engine.snapshot();
    black_box(&final_snap);
    snap_samples.push(final_t0.elapsed().as_micros() as u64);
    if let Some(stats) = memory_stats() {
        peak_rss = peak_rss.max(stats.physical_mem);
    }
    let post_rss = memory_stats().map(|m| m.physical_mem).unwrap_or(0);
    let history_size = engine.history_size();
    assert!(
        history_size <= DEFAULT_SCROLLBACK_LINES,
        "scrollback exceeded cap: {history_size} > {DEFAULT_SCROLLBACK_LINES}"
    );

    snap_samples.sort_unstable();
    prep_samples.sort_unstable();

    let total_mib = sent as f64 / (1024.0 * 1024.0);
    let elapsed_secs = elapsed.as_secs_f64();
    let throughput_mibs = total_mib / elapsed_secs;
    let rendered_frames = prep_samples.len();
    let effective_fps = rendered_frames as f64 / elapsed_secs;
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };

    println!();
    println!("=== KazeTerm M1 High-Throughput Stress Report ===");
    println!(
        "Host:          {} / {} ({profile})",
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    println!(
        "Viewport:      {}x{} ({} KiB chunks)",
        args.cols, args.rows, args.chunk_kib
    );
    println!(
        "Throughput:    {total_mib:.1} MiB in {elapsed_secs:.3} s => {throughput_mibs:.2} MiB/s"
    );
    println!(
        "UI Pacing:     {rendered_frames} dirty frames rendered ({effective_fps:.1} FPS effective)"
    );
    println!(
        "Snapshot Lock: mean={:.3} ms | P95={:.3} ms | P99={:.3} ms | max={:.3} ms",
        mean_ms(&snap_samples),
        percentile_us(&snap_samples, 0.95),
        percentile_us(&snap_samples, 0.99),
        percentile_us(&snap_samples, 1.0),
    );
    println!(
        "UI Frame Prep: mean={:.3} ms | P95={:.3} ms | P99={:.3} ms | max={:.3} ms",
        mean_ms(&prep_samples),
        percentile_us(&prep_samples, 0.95),
        percentile_us(&prep_samples, 0.99),
        percentile_us(&prep_samples, 1.0),
    );
    println!(
        "Memory RSS:    baseline={:.2} MiB | peak={:.2} MiB | post={:.2} MiB",
        rss_mib(baseline_rss),
        rss_mib(peak_rss),
        rss_mib(post_rss),
    );
    println!("Scrollback:    {history_size} / {DEFAULT_SCROLLBACK_LINES} lines (cap enforced)");
}
