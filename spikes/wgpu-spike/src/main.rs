use glyphon::{
    Attrs, Buffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping, SwashCache,
    TextArea, TextAtlas, TextBounds, TextRenderer, Viewport,
};
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use wgpu::{
    CommandEncoderDescriptor, CompositeAlphaMode, DeviceDescriptor, Instance, InstanceDescriptor,
    LoadOp, MultisampleState, Operations, PresentMode, RenderPassColorAttachment,
    RenderPassDescriptor, RequestAdapterOptions, SurfaceConfiguration, TextureFormat, TextureUsages,
    TextureViewDescriptor,
};
use winit::{
    dpi::LogicalSize,
    event::{ElementState, Ime, KeyEvent, WindowEvent},
    event_loop::ActiveEventLoop,
    keyboard::{Key, NamedKey},
    window::Window,
};

static T0: OnceLock<Instant> = OnceLock::new();
fn t0() -> Instant { *T0.get_or_init(Instant::now) }
fn elapsed_ms() -> f64 { t0().elapsed().as_secs_f64() * 1000.0 }
fn mark(label: &str) { eprintln!("[{:9.3} ms] {}", elapsed_ms(), label); }
fn bench_frames() -> Option<u32> {
    std::env::var("NIB_BENCH_FRAMES").ok().and_then(|v| v.parse().ok())
}

const SAMPLE: &str = "VI: Ti\u{e}ng Vi\u{1ec7}t \u{111}\u{1b0}\u{1edd}ng, tr\u{1b0}\u{1edd}ng, \u{111}\u{1b0}\u{1ee3}c (e\u{301} = e + combining acute)\nEmoji: \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466} ZWJ family, \u{1f44b}\u{1f3fd} skin tone, \u{1f1fb}\u{1f1f3} VN flag\nBidi: Hello \u{5e9}\u{5dc}\u{5d5}\u{5dd} world \u{645}\u{631}\u{62d}\u{628}\u{627}\nLigature/misc: fi ff ffi -- ... \u{201c}quotes\u{201d} \u{2192} arrow\nTabs:\tcol2\tcol3 <- alignment check";

struct WindowState {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    surface_config: SurfaceConfiguration,
    font_system: FontSystem,
    swash_cache: SwashCache,
    viewport: Viewport,
    atlas: TextAtlas,
    text_renderer: TextRenderer,
    text_buffer: Buffer,
    // editable spike state
    text: String,
    preedit: String,
    dirty: bool,
    frames: u32,
    first_frame_ms: Option<f64>,
    interactive_ms: Option<f64>,
    prev: Instant,
    frame_times_ms: Vec<f64>,
    bench_target: Option<u32>,
    scale: f32,
    width: u32,
    height: u32,
    // window must be last (drop order, see glyphon example)
    window: Arc<Window>,
}

impl WindowState {
    async fn new(window: Arc<Window>) -> Self {
        let physical_size = window.inner_size();
        let scale = window.scale_factor() as f32;
        mark("wgpu:before_instance");
        let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
        let adapter = instance.request_adapter(&RequestAdapterOptions::default()).await.unwrap();
        mark("wgpu:adapter_ready");
        let (device, queue) = adapter.request_device(&DeviceDescriptor::default()).await.unwrap();
        mark("wgpu:device_ready");
        let surface = instance.create_surface(window.clone()).expect("Create surface");
        let format = TextureFormat::Bgra8UnormSrgb;
        let surface_config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format,
            width: physical_size.width.max(1),
            height: physical_size.height.max(1),
            present_mode: PresentMode::Fifo,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);
        mark("wgpu:surface_configured");
        let mut font_system = FontSystem::new();
        mark("wgpu:font_system_loaded (system font scan)");
        let swash_cache = SwashCache::new();
        let cache = Cache::new(&device);
        let viewport = Viewport::new(&device, &cache);
        let mut atlas = TextAtlas::new(&device, &queue, &cache, format);
        let text_renderer = TextRenderer::new(&mut atlas, &device, MultisampleState::default(), None);
        let mut text_buffer = Buffer::new(&mut font_system, Metrics::new(15.0 * scale, 21.0 * scale));
        let pw = physical_size.width as f32;
        let ph = physical_size.height as f32;
        text_buffer.set_size(&mut font_system, Some(pw), Some(ph));
        text_buffer.set_text(&mut font_system, SAMPLE, &Attrs::new().family(Family::Monospace), Shaping::Advanced, None);
        text_buffer.shape_until_scroll(&mut font_system, false);
        mark("wgpu:sample_shaped");
        Self {
            device, queue, surface, surface_config, font_system, swash_cache, viewport, atlas,
            text_renderer, text_buffer,
            text: String::from("Type here (IME preedit shown on its own line; committed text inserts)."),
            preedit: String::new(), dirty: true, frames: 0, first_frame_ms: None,
            interactive_ms: None, prev: Instant::now(), frame_times_ms: Vec::new(),
            bench_target: bench_frames(), scale,
            width: physical_size.width, height: physical_size.height,
            window,
        }
    }

    fn display_text(&self) -> String {
        let mut s = String::with_capacity(SAMPLE.len() + self.text.len() + self.preedit.len() + 64);
        s.push_str(SAMPLE);
        s.push_str("\n--- editable (click window, type; IME test) ---\n");
        s.push_str(&self.text);
        s.push('\u{2588}');
        if !self.preedit.is_empty() {
            s.push_str(&format!("\n[preedit: {}]", self.preedit));
        }
        s
    }

    fn rebuild(&mut self) {
        let text = self.display_text();
        self.text_buffer.set_text(&mut self.font_system, &text, &Attrs::new().family(Family::Monospace), Shaping::Advanced, None);
        self.text_buffer.shape_until_scroll(&mut self.font_system, false);
        self.dirty = false;
    }
}

struct Application { state: Option<WindowState> }

impl winit::application::ApplicationHandler for Application {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.state.is_some() { return; }
        let window = Arc::new(event_loop.create_window(
            Window::default_attributes()
                .with_inner_size(LogicalSize::new(880.0, 620.0))
                .with_title("nib spike - wgpu+cosmic-text (glyphon)"),
        ).unwrap());
        mark("wgpu:window_created");
        window.set_ime_allowed(true);
        self.state = Some(pollster::block_on(WindowState::new(window)));
        if let Some(s) = &self.state { s.window.request_redraw(); }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: winit::window::WindowId, event: WindowEvent) {
        let Some(state) = self.state.as_mut() else { return };
        match event {
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 { return; }
                state.width = size.width; state.height = size.height;
                state.surface_config.width = size.width;
                state.surface_config.height = size.height;
                state.surface.configure(&state.device, &state.surface_config);
                state.text_buffer.set_size(&mut state.font_system, Some(size.width as f32), Some(size.height as f32));
                state.dirty = true;
                state.window.request_redraw();
            }
            WindowEvent::Focused(true) => {
                if state.interactive_ms.is_none() {
                    state.interactive_ms = Some(elapsed_ms());
                    mark("wgpu:window_focused (interactive approx)");
                }
            }
            WindowEvent::KeyboardInput { event: KeyEvent { state: ElementState::Pressed, logical_key, text, .. }, .. } => {
                match logical_key {
                    Key::Named(NamedKey::Backspace) => { state.text.pop(); }
                    Key::Named(NamedKey::Enter) => state.text.push('\n'),
                    Key::Named(NamedKey::Escape) => { event_loop.exit(); return; }
                    _ => {
                        if let Some(t) = text {
                            // winit suppresses text for shortcuts on most platforms; IME commits arrive via Ime::Commit.
                            if !t.chars().any(|c| c.is_control()) { state.text.push_str(&t); }
                        }
                    }
                }
                state.dirty = true;
                state.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(s)) => {
                state.text.push_str(&s);
                state.preedit.clear();
                state.dirty = true;
                mark("wgpu:ime_commit");
                state.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Preedit(s, _)) => {
                if state.preedit != s { mark("wgpu:ime_preedit"); }
                state.preedit = s;
                state.dirty = true;
                state.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                if state.dirty { state.rebuild(); }
                let scale = state.scale;
                state.viewport.update(&state.queue, Resolution { width: state.surface_config.width, height: state.surface_config.height });
                let area = TextArea {
                    buffer: &state.text_buffer,
                    left: 10.0 * scale, top: 10.0 * scale, scale: 1.0,
                    bounds: TextBounds { left: 0, top: 0, right: state.width as i32, bottom: state.height as i32 },
                    default_color: Color::rgb(235, 235, 235),
                    custom_glyphs: &[],
                };
                if let Err(e) = state.text_renderer.prepare(&state.device, &state.queue, &mut state.font_system, &mut state.atlas, &state.viewport, [area], &mut state.swash_cache) {
                    eprintln!("glyphon prepare error: {e}");
                }
                let frame = match state.surface.get_current_texture() {
                    wgpu::CurrentSurfaceTexture::Success(f)
                    | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                    e => { eprintln!("get_current_texture: {e:?}"); return; }
                };
                let view = frame.texture.create_view(&TextureViewDescriptor::default());
                let mut encoder = state.device.create_command_encoder(&CommandEncoderDescriptor { label: None });
                {
                    let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                        label: None,
                        color_attachments: &[Some(RenderPassColorAttachment {
                            view: &view, depth_slice: None, resolve_target: None,
                            ops: Operations { load: LoadOp::Clear(wgpu::Color { r: 0.08, g: 0.08, b: 0.10, a: 1.0 }), store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
                    });
                    let _ = state.text_renderer.render(&state.atlas, &state.viewport, &mut pass);
                }
                state.queue.submit(Some(encoder.finish()));
                frame.present();

                let now = Instant::now();
                if state.frames > 0 {
                    state.frame_times_ms.push(now.duration_since(state.prev).as_secs_f64() * 1000.0);
                }
                state.prev = now;
                state.frames += 1;
                if state.first_frame_ms.is_none() {
                    state.first_frame_ms = Some(elapsed_ms());
                    mark("wgpu:first_frame_presented");
                }
                state.atlas.trim();

                match state.bench_target {
                    Some(target) if state.frames >= target => {
                        let interactive = state.interactive_ms.unwrap_or_else(|| state.first_frame_ms.unwrap_or(f64::NAN));
                        println!("{{\"renderer\":\"wgpu-cosmic\",\"frames\":{},\"first_frame_ms\":{:.3},\"interactive_ms\":{:.3},\"frame_times_ms\":{:?}}}",
                            state.frames,
                            state.first_frame_ms.unwrap_or(f64::NAN), interactive,
                            state.frame_times_ms.iter().map(|v| (v * 1000.0).round() / 1000.0).collect::<Vec<_>>());
                        event_loop.exit();
                        return;
                    }
                    Some(_) => state.window.request_redraw(),
                    None => {}
                }
            }
            WindowEvent::CloseRequested => event_loop.exit(),
            _ => {}
        }
    }
}

fn main() {
    let _ = t0();
    mark("wgpu:process_start");
    let event_loop = winit::event_loop::EventLoop::new().unwrap();
    mark("wgpu:event_loop_created");
    event_loop.run_app(&mut Application { state: None }).unwrap();
    mark("wgpu:event_loop_returned");
}
