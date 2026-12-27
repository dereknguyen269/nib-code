//! GPU renderer: wgpu surface, a tiny dynamic quad pipeline for
//! backgrounds/selection/caret/scrollbar, and glyphon (cosmic-text) for text.
//!
//! Startup is two-stage: `new_gpu` creates the window surface + pipelines
//! (fast, lets us present a first chrome frame immediately), then
//! `init_text` loads fonts (embedded Inter and JetBrains Mono + system fallback
//! fonts) and builds the text atlas. See SPIKE.md for why.

use glyphon::{Cache, FontSystem, Resolution, SwashCache, TextAtlas, TextRenderer, Viewport};
use std::sync::Arc;
use wgpu::{
    BindGroup, BufferUsages, CommandEncoderDescriptor, CompositeAlphaMode, CurrentSurfaceTexture,
    DeviceDescriptor, Instance, InstanceDescriptor, LoadOp, MultisampleState, Operations,
    PresentMode, RenderPassColorAttachment, RenderPassDescriptor, RequestAdapterOptions,
    SurfaceConfiguration, TextureFormat, TextureUsages, TextureViewDescriptor,
};
use winit::window::Window;

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub color: [f32; 4],
    radius: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) -> Self {
        Self::rounded(x, y, w, h, 0.0, color)
    }
    pub fn rounded(x: f32, y: f32, w: f32, h: f32, radius: f32, color: [f32; 4]) -> Self {
        Self {
            x,
            y,
            w,
            h,
            color,
            radius,
        }
    }
    pub fn full(w: f32, h: f32, color: [f32; 4]) -> Self {
        Self::new(0.0, 0.0, w, h, color)
    }
}

const SHADER: &str = r#"
struct Uniforms { resolution: vec2<f32> };
@group(0) @binding(0) var<uniform> u: Uniforms;

struct VSOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
    @location(1) corner: vec2<f32>,
    @location(2) @interpolate(flat) half_size: vec2<f32>,
    @location(3) @interpolate(flat) radius: f32,
};

@vertex fn vs(
    @builtin(vertex_index) vertex: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) radius: f32,
) -> VSOut {
    let corners = array(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0), vec2<f32>(0.0, 1.0),
    );
    let size = max(rect.zw, vec2<f32>(0.0));
    let half_size = size * 0.5;
    let pos = rect.xy + corners[vertex] * size;
    let clip = vec2<f32>(pos.x / u.resolution.x * 2.0 - 1.0, 1.0 - pos.y / u.resolution.y * 2.0);
    var out: VSOut;
    out.pos = vec4<f32>(clip, 0.0, 1.0);
    out.color = color;
    out.corner = corners[vertex] * size - half_size;
    out.half_size = half_size;
    out.radius = min(radius, min(half_size.x, half_size.y));
    return out;
}

@fragment fn fs(i: VSOut) -> @location(0) vec4<f32> {
    if i.radius <= 0.0 {
        return i.color;
    }
    let q = abs(i.corner) - i.half_size + i.radius;
    let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - i.radius;
    let coverage = 1.0 - smoothstep(-0.65, 0.65, distance);
    return vec4<f32>(i.color.rgb, i.color.a * coverage);
}
"#;
const FORMAT: TextureFormat = TextureFormat::Bgra8UnormSrgb;

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    pub config: SurfaceConfiguration,
    pub width: u32,
    pub height: u32,
    pub scale: f32,

    // text stack (filled by init_text)
    pub font_system: Option<FontSystem>,
    swash: Option<SwashCache>,
    viewport: Option<Viewport>,
    atlas: Option<TextAtlas>,
    text_renderer: Option<TextRenderer>,

    // rect pipeline
    pipeline: wgpu::RenderPipeline,
    uniform_buffer: wgpu::Buffer,
    bind_group: BindGroup,
    rect_buffer: wgpu::Buffer,
    rect_capacity: usize,
}

impl Renderer {
    pub async fn new_gpu(window: Arc<Window>) -> Self {
        let size = window.inner_size();
        let scale = window.scale_factor() as f32;
        let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&RequestAdapterOptions::default())
            .await
            .expect("no GPU adapter");
        let (device, queue) = adapter
            .request_device(&DeviceDescriptor::default())
            .await
            .expect("request_device failed");

        let surface = instance
            .create_surface(window)
            .expect("create_surface failed");
        let config = SurfaceConfiguration {
            usage: TextureUsages::RENDER_ATTACHMENT,
            format: FORMAT,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: PresentMode::Fifo,
            alpha_mode: CompositeAlphaMode::Opaque,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);
        crate::mark("nib:device_ready");

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rect shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rect uniforms"),
            size: 8,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rect bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rect bg"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rect layout"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rect pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Rect>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32],
                }],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            cache: None,
            multiview_mask: None,
        });
        crate::mark("nib:rect_pipeline_ready");
        let rect_capacity = 1024usize;
        let rect_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rect vertices"),
            size: (rect_capacity * std::mem::size_of::<Rect>()) as u64,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let r = Self {
            device,
            queue,
            surface,
            config,
            width: size.width,
            height: size.height,
            scale,
            font_system: None,
            swash: None,
            viewport: None,
            atlas: None,
            text_renderer: None,
            pipeline,
            uniform_buffer,
            bind_group,
            rect_buffer,
            rect_capacity,
        };
        r.write_resolution();
        r
    }

    pub(crate) fn embedded_fonts() -> FontSystem {
        use glyphon::cosmic_text::fontdb::{self, Source, Weight};
        // Database metadata and immutable embedded bytes are reusable across
        // windows. Each window still owns its own mutable shaping/atlas state.
        static DATABASE: std::sync::OnceLock<fontdb::Database> = std::sync::OnceLock::new();
        let db =
            DATABASE.get_or_init(|| {
                let mut db = fontdb::Database::new();
                db.load_system_fonts();
                let fonts: [(&'static [u8], bool); 4] = [
                    (include_bytes!("../assets/fonts/Inter-Regular.otf"), false),
                    (include_bytes!("../assets/fonts/Inter-Bold.otf"), false),
                    (
                        include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
                        false,
                    ),
                    (
                        include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
                        true,
                    ),
                ];
                for (data, bold) in fonts {
                    let ids = db.load_font_source(Source::Binary(Arc::new(data)));
                    if bold {
                        // The bundled static face identifies itself as Bold, but
                        // its OS/2 weight is 558. Match the declared weight in the
                        // font database so ANSI bold does not fall back to Inter.
                        for id in ids {
                            if let Some(mut face) = db.face(id).cloned().filter(|f| {
                                f.monospaced && f.post_script_name == "JetBrainsMono-Bold"
                            }) {
                                db.remove_face(id);
                                face.weight = Weight::BOLD;
                                db.push_face_info(face);
                            }
                        }
                    }
                }
                for path in [
                    "/System/Library/Fonts/Menlo.ttc",
                    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
                ] {
                    if std::path::Path::new(path).exists() {
                        let _ = db.load_font_file(path);
                    }
                }
                db.set_monospace_family("JetBrains Mono");
                db.set_sans_serif_family("Inter");
                db
            });
        FontSystem::new_with_locale_and_db(
            sys_locale::get_locale().unwrap_or_else(|| "en-US".into()),
            db.clone(),
        )
    }

    pub(crate) fn apply_monospace_family(
        &mut self,
        requested: crate::settings::FontFamily,
    ) -> bool {
        use glyphon::cosmic_text::fontdb;
        let Some(fonts) = self.font_system.as_mut() else {
            return false;
        };
        let name = requested.name();
        let available = fonts
            .db()
            .query(&fontdb::Query {
                families: &[fontdb::Family::Name(name)],
                ..Default::default()
            })
            .is_some();
        fonts
            .db_mut()
            .set_monospace_family(if available { name } else { "JetBrains Mono" });
        available
    }

    /// Build mutable text resources per window from the shared font database.
    /// Called after the first (chrome-only) frame has been presented.
    pub fn init_text(&mut self) {
        let font_system = Self::embedded_fonts();
        let cache = Cache::new(&self.device);
        let viewport = Viewport::new(&self.device, &cache);
        let mut atlas = TextAtlas::new(&self.device, &self.queue, &cache, FORMAT);
        let text_renderer =
            TextRenderer::new(&mut atlas, &self.device, MultisampleState::default(), None);
        self.font_system = Some(font_system);
        self.swash = Some(SwashCache::new());
        self.viewport = Some(viewport);
        self.atlas = Some(atlas);
        self.text_renderer = Some(text_renderer);
    }

    fn write_resolution(&self) {
        let res: [f32; 2] = [self.width.max(1) as f32, self.height.max(1) as f32];
        self.queue
            .write_buffer(&self.uniform_buffer, 0, bytemuck::cast_slice(&res));
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.width = width;
        self.height = height;
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
        self.write_resolution();
    }

    fn ensure_rect_capacity(&mut self, n_rects: usize) {
        if n_rects <= self.rect_capacity {
            return;
        }
        while self.rect_capacity < n_rects {
            self.rect_capacity *= 2;
        }
        self.rect_buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rect vertices (grown)"),
            size: (self.rect_capacity * std::mem::size_of::<Rect>()) as u64,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
    }

    /// Draw rects + text areas in one pass and present.
    /// Returns Err on prepare/surface problems (caller logs and skips frame).
    pub fn render_frame(
        &mut self,
        rects: &[Rect],
        areas: &[glyphon::TextArea<'_>],
    ) -> Result<(), String> {
        self.ensure_rect_capacity(rects.len());
        if !rects.is_empty() {
            self.queue
                .write_buffer(&self.rect_buffer, 0, bytemuck::cast_slice(rects));
        }
        if let (Some(font_system), Some(swash), Some(viewport), Some(atlas), Some(text_renderer)) = (
            self.font_system.as_mut(),
            self.swash.as_mut(),
            self.viewport.as_mut(),
            self.atlas.as_mut(),
            self.text_renderer.as_mut(),
        ) {
            viewport.update(
                &self.queue,
                Resolution {
                    width: self.config.width,
                    height: self.config.height,
                },
            );
            if !areas.is_empty() {
                text_renderer
                    .prepare(
                        &self.device,
                        &self.queue,
                        font_system,
                        atlas,
                        viewport,
                        areas.iter().cloned(),
                        swash,
                    )
                    .map_err(|e| format!("glyphon prepare: {e:?}"))?;
            }
        }

        let frame = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(frame) | CurrentSurfaceTexture::Suboptimal(frame) => {
                frame
            }
            status => return Err(format!("get_current_texture: {status:?}")),
        };
        let view = frame.texture.create_view(&TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&CommandEncoderDescriptor { label: None });
        {
            let mut pass = encoder.begin_render_pass(&RenderPassDescriptor {
                label: None,
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(wgpu::Color {
                            r: 0.09,
                            g: 0.09,
                            b: 0.11,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if !rects.is_empty() {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, self.rect_buffer.slice(..));
                pass.draw(0..6, 0..rects.len() as u32);
            }
            if let (Some(atlas), Some(viewport), Some(text_renderer)) = (
                self.atlas.as_ref(),
                self.viewport.as_ref(),
                self.text_renderer.as_ref(),
            ) {
                if !areas.is_empty() {
                    text_renderer
                        .render(atlas, viewport, &mut pass)
                        .map_err(|e| format!("glyphon render: {e:?}"))?;
                }
            }
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        if let Some(atlas) = self.atlas.as_mut() {
            atlas.trim();
        }
        Ok(())
    }
}
