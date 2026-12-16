//! The find bar scans incrementally so a query on a huge file can never
//! stall a frame. This test drives the same `FindState::step` the UI calls
//! with a 3 ms budget and asserts (a) the document is fully scanned,
//! (b) the count is exact, and (c) the scan is spread over many bounded
//! steps rather than one long frame.
//!
//! Timing assertions use the *median* step, not the max: the test may run
//! beside other workspace tests, so a single scheduler hiccup must not fail
//! it. A regression that scans without a budget shows up as one huge step.

use std::time::{Duration, Instant};

use nib_core::{Buffer, Matcher, SearchOptions};
use nib_ui::find::FindState;

const BUDGET_MS: u64 = 3;

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

#[test]
fn bounded_steps_scan_a_large_buffer_without_long_frames() {
    // ~2 MB, 40k lines: enough to cross many step boundaries, fast in debug.
    let mut src = String::with_capacity(2 * 1024 * 1024);
    let mut i = 0usize;
    while src.len() < 2 * 1024 * 1024 {
        src.push_str(&format!("line {i:06} the quick brown fox jumps\n"));
        i += 1;
    }
    let buffer = Buffer::from_text(&src);

    let mut find = FindState::new();
    find.query = "fox".to_string();
    find.restart(&buffer, 0);

    let mut steps = Vec::new();
    while !find.done {
        let t = Instant::now();
        find.step(&buffer, Duration::from_millis(BUDGET_MS));
        steps.push(t.elapsed());
        assert!(steps.len() < 100_000, "scan did not terminate");
    }

    // Exact count via the synchronous engine.
    let matcher = Matcher::new("fox", SearchOptions::default()).unwrap();
    let expected = buffer.count_matches(&matcher);
    assert_eq!(find.total, expected);
    assert_eq!(find.matches.len(), expected);

    // A 40k-line document at a 3 ms budget must be split into many frames.
    assert!(
        steps.len() > 20,
        "scan finished in {} steps; the per-frame budget is not bounding it",
        steps.len()
    );
    // Debug builds are ~10x slower than release, hence the slack: the point
    // is that steps stay near the budget instead of covering the whole file.
    let med = median(steps.clone());
    assert!(
        med < Duration::from_millis(25),
        "median find step {med:?} for a {BUDGET_MS} ms budget"
    );
}

#[test]
fn regex_find_steps_are_bounded_too() {
    let mut src = String::new();
    for i in 0..20_000 {
        src.push_str(&format!("row {i} value={i}\n"));
    }
    let buffer = Buffer::from_text(&src);

    let mut find = FindState::new();
    find.query = r"value=(\d+)".to_string();
    find.opts.regex = true;
    find.restart(&buffer, 0);
    let mut steps = Vec::new();
    while !find.done {
        let t = Instant::now();
        find.step(&buffer, Duration::from_millis(BUDGET_MS));
        steps.push(t.elapsed());
    }
    assert_eq!(find.total, 20_000);
    assert!(steps.len() > 10, "regex scan took {} steps", steps.len());
    let med = median(steps);
    assert!(med < Duration::from_millis(25), "median regex step {med:?}");
}
