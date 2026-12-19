//! CPU-only cosmic-text shaping/layout timings (no window/GPU):
//! FontSystem load, shaping the sample corpus, a 1k-line buffer, a 10k-line buffer.
use glyphon::{Attrs, Buffer, Family, FontSystem, Metrics, Shaping};
use std::time::Instant;

const LINES: &[&str] = &[
    "fn main() { println!(\"hello, world\"); } // plain code",
    "Ti\u{e}ng Vi\u{1ec7}t: \u{111}\u{1b0}\u{1edd}ng tr\u{1b0}\u{1edd}ng \u{111}\u{1b0}\u{1ee3}c, e\u{301} combining",
    "Emoji \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466} \u{1f44b}\u{1f3fd} \u{1f1fb}\u{1f1f3} fallback fonts",
    "Bidi: Hello \u{5e9}\u{5dc}\u{5d5}\u{5dd} world \u{645}\u{631}\u{62d}\u{628}\u{627} fi ffi ligature",
];

fn make_text(lines: usize) -> String {
    let mut s = String::with_capacity(lines * 64);
    for i in 0..lines {
        s.push_str(&format!("{:6}  {}\n", i, LINES[i % LINES.len()]));
    }
    s
}

fn time_shape(fs: &mut FontSystem, text: &str) -> f64 {
    let t = Instant::now();
    let mut buf = Buffer::new(fs, Metrics::new(15.0, 21.0));
    buf.set_size(fs, Some(900.0), Some(10_000_000.0));
    buf.set_text(fs, text, &Attrs::new().family(Family::Monospace), Shaping::Advanced, None);
    buf.shape_until_scroll(fs, false);
    let glyphs: usize = buf.layout_runs().map(|r| r.glyphs.len()).sum();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("  glyphs={glyphs} ({ms:.3} ms)");
    ms
}

fn main() {
    let t = Instant::now();
    let mut fs = FontSystem::new();
    let font_load_ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("font_load: {font_load_ms:.3} ms");

    let sample = LINES.join("\n");
    eprintln!("sample (4 lines):");
    let sample_ms = time_shape(&mut fs, &sample);

    let text1k = make_text(1_000);
    eprintln!("1k lines:");
    let ms1k = time_shape(&mut fs, &text1k);

    let text10k = make_text(10_000);
    eprintln!("10k lines:");
    let ms10k = time_shape(&mut fs, &text10k);

    // Re-shape 10k with the buffer reset (simulates cold shaped-line cache for a fresh file).
    eprintln!("10k lines (2nd run, warm font cache):");
    let ms10k2 = time_shape(&mut fs, &text10k);

    // Viewport-only: ~47 visible lines scrolled to line 5000 of the 10k buffer.
    eprintln!("10k lines, viewport-only at line 5000:");
    let t = Instant::now();
    let mut buf = Buffer::new(&mut fs, Metrics::new(15.0, 21.0));
    buf.set_size(&mut fs, Some(900.0), Some(1000.0));
    buf.set_text(&mut fs, &text10k, &Attrs::new().family(Family::Monospace), Shaping::Advanced, None);
    buf.set_scroll(glyphon::cosmic_text::Scroll { line: 5000, vertical: 0.0, horizontal: 0.0 });
    buf.shape_until_scroll(&mut fs, true);
    let glyphs: usize = buf.layout_runs().map(|r| r.glyphs.len()).sum();
    let viewport_ms = t.elapsed().as_secs_f64() * 1000.0;
    eprintln!("  glyphs={glyphs} ({viewport_ms:.3} ms)");

    // Per-line reshape (the keystroke path in a real editor: only the edited line re-shapes).
    let line = LINES[1];
    let t = Instant::now();
    let reps = 200;
    for _ in 0..reps {
        let mut buf = Buffer::new(&mut fs, Metrics::new(15.0, 21.0));
        buf.set_size(&mut fs, Some(900.0), Some(100.0));
        buf.set_text(&mut fs, line, &Attrs::new().family(Family::Monospace), Shaping::Advanced, None);
        buf.shape_until_scroll(&mut fs, true);
        std::hint::black_box(buf.layout_runs().map(|r| r.glyphs.len()).sum::<usize>());
    }
    let per_line_ms = t.elapsed().as_secs_f64() * 1000.0 / reps as f64;
    eprintln!("per-line reshape (warm, avg of {reps}): {per_line_ms:.3} ms/line");

    println!(
        "{{\"renderer\":\"cosmic-text-cpu\",\"font_load_ms\":{font_load_ms:.3},\"sample_ms\":{sample_ms:.3},\"shape_1k_ms\":{ms1k:.3},\"shape_10k_ms\":{ms10k:.3},\"shape_10k_warm_ms\":{ms10k2:.3},\"viewport_10k_ms\":{viewport_ms:.3},\"per_line_ms\":{per_line_ms:.3},\"bytes_10k\":{}}}", text10k.len()
    );
}
