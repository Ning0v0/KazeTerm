//! M1 integration tests for concurrent throughput, scrollback caps, and Ctrl+C responsiveness.

use std::{
    hint::black_box,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use core_types::{Bytes, SessionTransport, TerminalSize};
use protocol::{LocalPtyConfig, LocalPtyTransport};
use term_engine::{DEFAULT_SCROLLBACK_LINES, TerminalConfig, TerminalEngine};
use ui::{TerminalPalette, coalesce_row_backgrounds, spawn_session_pump};

fn build_ansi_cjk_chunk() -> Vec<u8> {
    let mut chunk = Vec::with_capacity(32 * 1024);
    let mut line_no = 0usize;
    while chunk.len() < 32 * 1024 {
        let r = ((line_no * 37) & 0xff) as u8;
        let g = ((line_no * 73) & 0xff) as u8;
        let b = ((line_no * 113) & 0xff) as u8;
        let line = format!(
            "\x1b[1;38;2;{r};{g};{b}m[{line_no:06}] \x1b[38;5;208mSTREAM \
             \x1b[0;36m高吞吐测试 payload=0123456789abcdef\x1b[0m\r\n"
        );
        chunk.extend_from_slice(line.as_bytes());
        line_no += 1;
    }
    chunk
}

fn run_concurrent_flood(total_bytes: usize, scrollback_cap: usize) -> (usize, usize, Duration) {
    let chunk = build_ansi_cjk_chunk();
    let engine = Arc::new(TerminalEngine::new(
        TerminalConfig::new(TerminalSize::new(100, 30)).with_scrollback(scrollback_cap),
    ));
    let _ = engine.take_dirty();

    let done = Arc::new(AtomicBool::new(false));
    let ui_done = Arc::clone(&done);
    let ui_engine = Arc::clone(&engine);

    let ui_thread = thread::spawn(move || {
        let palette = TerminalPalette::default();
        let mut frames = 0usize;
        let mut max_snap = Duration::ZERO;

        while !ui_done.load(Ordering::Acquire) {
            if ui_engine.take_dirty() {
                let t0 = Instant::now();
                let snap = ui_engine.snapshot();
                let elapsed = t0.elapsed();
                max_snap = max_snap.max(elapsed);

                for (row_idx, row_cells) in snap.lines.iter().enumerate() {
                    let runs = coalesce_row_backgrounds(
                        row_cells,
                        row_idx,
                        snap.display_offset,
                        snap.selection,
                        &palette,
                    );
                    black_box(runs);
                }
                frames += 1;
            }
            thread::sleep(Duration::from_millis(8));
        }

        (frames, max_snap)
    });

    let mut fed = 0usize;
    while fed < total_bytes {
        let len = (total_bytes - fed).min(chunk.len());
        engine.feed_bytes(&chunk[..len]);
        fed += len;
    }

    done.store(true, Ordering::Release);
    let (mut frames, max_snap) = ui_thread.join().expect("join UI pacing thread");

    if engine.take_dirty() {
        let _ = black_box(engine.snapshot());
        frames += 1;
    }

    (engine.history_size(), frames, max_snap)
}

#[test]
fn concurrent_4mb_throughput_scrollback_cap_and_frame_pacing() {
    let (history_size, frames, max_snap) = run_concurrent_flood(4 * 1024 * 1024, 5_000);
    assert!(
        history_size <= 5_000,
        "scrollback exceeded configured cap: {history_size}"
    );
    assert!(frames >= 1, "expected at least one UI frame snapshot");
    assert!(
        max_snap < Duration::from_millis(250),
        "snapshot acquisition stalled under load: {max_snap:?}"
    );
}

#[tokio::test]
#[cfg_attr(
    windows,
    ignore = "ConPTY on hosted Windows runners does not translate ETX (0x03) into CTRL_C_EVENT"
)]
async fn ctrl_c_interrupts_streaming_pty_promptly() {
    #[cfg(unix)]
    let config = LocalPtyConfig::new().with_program("/bin/sh").with_args([
        "-c",
        "i=0; while true; do printf 'STREAM_%d\\n' $i; i=$((i+1)); done",
    ]);
    #[cfg(windows)]
    let config = LocalPtyConfig::new()
        .with_program("ping.exe")
        .with_args(["-t", "127.0.0.1"]);

    #[cfg(unix)]
    let stream_marker = "STREAM_";
    #[cfg(windows)]
    let stream_marker = "Pinging";

    let engine = Arc::new(TerminalEngine::new(TerminalConfig::default()));
    let (pty, events) = LocalPtyTransport::spawn(config).expect("spawn streaming PTY");
    let transport: Arc<dyn SessionTransport> = Arc::new(pty);
    let mut pump = spawn_session_pump(Arc::clone(&engine), Arc::clone(&transport), events);

    // Wait until output is actively streaming into TerminalEngine before sending Ctrl+C.
    let seen_stream = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if engine.take_dirty() {
                let snap = engine.snapshot();
                let has_stream = (0..snap.rows).any(|r| {
                    snap.line_text(r)
                        .is_some_and(|line| line.contains(stream_marker))
                });
                if has_stream {
                    return true;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for streaming PTY output");
    assert!(seen_stream);

    let t_interrupt = Instant::now();
    transport
        .send_input(Bytes::from_static(b"\x03"))
        .await
        .expect("send Ctrl+C (ETX) to PTY");

    let wait_res = tokio::time::timeout(Duration::from_secs(2), &mut pump).await;
    if wait_res.is_err() {
        let _ = transport.close().await;
        panic!(
            "Ctrl+C did not interrupt streaming PTY within 2s (elapsed={:?})",
            t_interrupt.elapsed()
        );
    }
    wait_res
        .expect("checked above")
        .expect("session pump task panicked");

    assert!(
        t_interrupt.elapsed() < Duration::from_secs(2),
        "interrupt took too long: {:?}",
        t_interrupt.elapsed()
    );
}

#[test]
#[ignore = "run explicitly for full 100 MiB stress verification"]
fn stress_100mb_ansi_throughput_and_scrollback_cap() {
    let (history_size, frames, _) =
        run_concurrent_flood(100 * 1024 * 1024, DEFAULT_SCROLLBACK_LINES);
    assert!(history_size <= DEFAULT_SCROLLBACK_LINES);
    assert!(frames >= 1);
}
