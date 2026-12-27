//! Perf smoke for `nib-core` on a ~100 MB buffer (run: `cargo run --release --example perf -p nib-core`).
use nib_core::{Buffer, Matcher, SearchOptions};
use std::time::Instant;

fn main() {
    let target = 100 * 1024 * 1024;
    let mut text = String::with_capacity(target + 64);
    let mut i = 0usize;
    while text.len() < target {
        text.push_str(&format!(
            "line {i:08} the quick brown fox jumps over the lazy dog\n"
        ));
        i += 1;
    }
    let total = text.len();
    println!("generated {total} bytes, {i} lines");

    let t = Instant::now();
    let mut buf = Buffer::from_text(&text);
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!("{:<42} {load_ms:9.3} ms", "Buffer::from_text 100MB");
    println!("len_lines={}", buf.len_lines());

    // Edit at EOF: 100 single-char inserts, average.
    buf.set_selection(buf.len_bytes(), buf.len_bytes());
    let t = Instant::now();
    for _ in 0..100 {
        buf.insert_char('x');
    }
    let eof_ms = t.elapsed().as_secs_f64() * 1000.0 / 100.0;
    println!("{:<42} {eof_ms:9.3} ms/op", "insert_char at EOF (avg 100)");

    // Edit in the middle: replace 6 bytes with 6 others, then undo.
    let mid = buf.len_bytes() / 2;
    let mid = buf.line_start(buf.line_of_offset(mid)).unwrap();
    let t = Instant::now();
    for _ in 0..20 {
        buf.replace_range(mid, mid + 6, "MARKER");
        buf.undo();
    }
    let mid_ms = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
    println!(
        "{:<42} {mid_ms:9.3} ms/op",
        "replace+undo at middle (avg 20)"
    );

    // A variable-length edit near the beginning used to shift almost every
    // offset in the secondary line index.
    let t = Instant::now();
    for _ in 0..100 {
        buf.replace_range(0, 0, "x");
        assert!(buf.undo());
    }
    let front_ms = t.elapsed().as_secs_f64() * 1000.0 / 100.0;
    println!(
        "{:<42} {front_ms:9.3} ms/op",
        "insert+undo at start (avg 100)"
    );

    // Grapheme move at EOF / middle.
    let t = Instant::now();
    for _ in 0..100 {
        std::hint::black_box(buf.next_grapheme_boundary(mid));
    }
    let g_ms = t.elapsed().as_secs_f64() * 1000.0 / 100.0;
    println!(
        "{:<42} {g_ms:9.3} ms/op",
        "next_grapheme_boundary middle (avg)"
    );

    // Find: full-document literal count (the UI time-slices this so input
    // never pays the whole cost, but the engine cost bounds the gate).
    let matcher = Matcher::new("quick", SearchOptions::default()).unwrap();
    let t = Instant::now();
    let count = buf.count_matches(&matcher);
    let find_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{:<42} {find_ms:9.3} ms ({count} matches)",
        "count_matches literal (whole doc)"
    );

    // Regex count, same document (slower path; case-insensitive on purpose).
    let re = Matcher::new(
        r"q\w+",
        SearchOptions {
            case_sensitive: false,
            whole_word: false,
            regex: true,
        },
    )
    .unwrap();
    let t = Instant::now();
    let re_count = buf.count_matches(&re);
    let re_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{:<42} {re_ms:9.3} ms ({re_count} matches)",
        "count_matches regex (whole doc)"
    );

    // Replace-all over 200 matches around the middle,
    // then undo, timed as one transaction.
    let mid_line = buf.line_of_offset(buf.len_bytes() / 2);
    let mut edits = Vec::new();
    for line in mid_line..(mid_line + 200).min(buf.len_lines()) {
        for m in buf.find_in_line(&matcher, line) {
            edits.push((m.start, m.end, "sloth".to_string()));
        }
    }
    let n_edits = edits.len();
    let t = Instant::now();
    buf.replace_matches(edits);
    let replace_ms = t.elapsed().as_secs_f64() * 1000.0;
    let t = Instant::now();
    buf.undo();
    let undo_ms = t.elapsed().as_secs_f64() * 1000.0;
    println!(
        "{:<42} {replace_ms:9.3} ms ({n_edits} edits)",
        "replace_matches bulk (200 lines)"
    );
    println!("{:<42} {undo_ms:9.3} ms", "bulk undo");
    assert_eq!(buf.count_matches(&matcher), count);

    let long = Buffer::from_text(&"a".repeat(2 * 1024 * 1024));
    let t = Instant::now();
    for _ in 0..20 {
        std::hint::black_box(long.next_grapheme_boundary(1_000_000));
    }
    let long_ms = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
    println!("{:<42} {long_ms:9.3} ms/op", "grapheme next in 2 MiB line");

    println!(
        "{{\"bytes\":{total},\"lines\":{},\"load_ms\":{load_ms:.3},\"eof_insert_ms\":{eof_ms:.3},\"mid_replace_undo_ms\":{mid_ms:.3},\"front_insert_undo_ms\":{front_ms:.3},\"long_line_grapheme_ms\":{long_ms:.3},\"grapheme_next_ms\":{g_ms:.3},\"find_ms\":{find_ms:.3},\"find_count\":{count},\"regex_ms\":{re_ms:.3},\"bulk_replace_ms\":{replace_ms:.3},\"bulk_undo_ms\":{undo_ms:.3}}}",
        buf.len_lines()
    );
}
