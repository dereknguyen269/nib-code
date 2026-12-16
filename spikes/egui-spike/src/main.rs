use std::sync::OnceLock;
use std::time::Instant;

static T0: OnceLock<Instant> = OnceLock::new();
fn t0() -> Instant { *T0.get_or_init(Instant::now) }
fn elapsed_ms() -> f64 { t0().elapsed().as_secs_f64() * 1000.0 }
fn mark(label: &str) { eprintln!("[{elapsed_ms:9.3} ms] {label}", elapsed_ms = elapsed_ms()); }
fn bench_frames() -> Option<u32> {
    std::env::var("NIB_BENCH_FRAMES").ok().and_then(|v| v.parse().ok())
}

const SAMPLE: &str = "VI: Ti\u{e}ng Vi\u{1ec7}t \u{111}\u{1b0}\u{1edd}ng, tr\u{1b0}\u{1edd}ng, \u{111}\u{1b0}\u{1ee3}c (e\u{301} = e + combining acute)\nEmoji: \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466} ZWJ family, \u{1f44b}\u{1f3fd} skin tone, \u{1f1fb}\u{1f1f3} VN flag\nBidi: Hello \u{5e9}\u{5dc}\u{5d5}\u{5dd} world \u{645}\u{631}\u{62d}\u{628}\u{627}\nLigature/misc: fi ff ffi -- ... \u{201c}quotes\u{201d} \u{2192} arrow\nTabs:\tcol2\tcol3 <- alignment check";

struct App {
    text: String,
    frames: u32,
    first_frame_ms: Option<f64>,
    prev: Instant,
    frame_times_ms: Vec<f64>,
    bench_target: Option<u32>,
}

impl Default for App {
    fn default() -> Self {
        Self {
            text: String::from("Type here (IME: Telex/VNI marked text goes through egui TextEdit).\n"),
            frames: 0,
            first_frame_ms: None,
            prev: Instant::now(),
            frame_times_ms: Vec::new(),
            bench_target: bench_frames(),
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let now = Instant::now();
        if self.frames > 0 {
            self.frame_times_ms.push(now.duration_since(self.prev).as_secs_f64() * 1000.0);
        }
        self.prev = now;
        self.frames += 1;
        if self.first_frame_ms.is_none() {
            self.first_frame_ms = Some(elapsed_ms());
            mark("egui:first_update (pre-present approx of first frame)");
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("nib spike: egui + glow");
            ui.label(format!("frames={} elapsed={:.1} ms  first_frame={:?} ms",
                self.frames, elapsed_ms(), self.first_frame_ms.map(|v| (v * 10.0).round() / 10.0)));
            ui.separator();
            ui.label("--- sample (default egui fonts, no customization) ---");
            ui.scope(|ui| {
                ui.style_mut().override_font_id = Some(egui::FontId::monospace(15.0));
                ui.label(SAMPLE);
            });
            ui.separator();
            ui.label("--- editable / IME field ---");
            ui.add(egui::TextEdit::multiline(&mut self.text).desired_rows(6).desired_width(f32::INFINITY));
        });

        match self.bench_target {
            Some(target) if self.frames == target => {
                println!("{{\"renderer\":\"egui-glow\",\"frames\":{},\"first_frame_ms\":{:.3},\"interactive_ms\":{:.3},\"frame_times_ms\":{:?}}}",
                    self.frames,
                    self.first_frame_ms.unwrap_or(f64::NAN),
                    self.first_frame_ms.unwrap_or(f64::NAN),
                    self.frame_times_ms.iter().map(|v| (v * 1000.0).round() / 1000.0).collect::<Vec<_>>());
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Some(_) => ctx.request_repaint(),
            None => {}
        }
    }
}

fn main() {
    let _ = t0();
    mark("egui:process_start");
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([880.0, 620.0])
            .with_title("nib spike - egui/glow"),
        ..Default::default()
    };
    mark("egui:before_run_native");
    let result = eframe::run_native(
        "nib-egui-spike",
        options,
        Box::new(|_cc| {
            mark("egui:app_created (after CreationContext)");
            Ok(Box::<App>::default())
        }),
    );
    mark("egui:run_native_returned");
    if let Err(e) = result {
        eprintln!("eframe error: {e}");
        std::process::exit(1);
    }
}
