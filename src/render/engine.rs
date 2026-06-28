use std::collections::HashMap;
use std::f32;
use std::sync::Arc;
use winit::window::Window;
use wgpu::util::DeviceExt;
use std::time::Instant;
use glyphon::{
    Attrs, Buffer as TextBuffer, Cache, Color, Family, FontSystem, Metrics, Resolution, Shaping, SwashCache, TextArea,
    TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
};

use crate::config::KtermConfig;
use crate::terminal::state::{Terminal, CursorStyle};

use crate::terminal::grid::SemanticType;

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct ShaderUniforms {
    resolution: [f32; 2],
    time: f32,
    opacity: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct BgVertex {
    position: [f32; 2],
    color: [f32; 3],
    uv: [f32; 2],
    rect_size: [f32; 2],
    is_sdf: u32,
}

impl BgVertex {
    fn desc<'a>() -> wgpu::VertexBufferLayout<'a> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<BgVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute { offset: 0,  shader_location: 0, format: wgpu::VertexFormat::Float32x2 },
                wgpu::VertexAttribute { offset: 8,  shader_location: 1, format: wgpu::VertexFormat::Float32x3 },
                wgpu::VertexAttribute { offset: 20, shader_location: 2, format: wgpu::VertexFormat::Float32x2 },
                wgpu::VertexAttribute { offset: 28, shader_location: 3, format: wgpu::VertexFormat::Float32x2 },
                wgpu::VertexAttribute { offset: 36, shader_location: 4, format: wgpu::VertexFormat::Uint32 },
            ],
        }
    }
}


pub struct RenderState {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pub size: winit::dpi::PhysicalSize<u32>,
    font_system: FontSystem,
    swash_cache: SwashCache,
    viewport: Viewport,
    cache: Cache,
    text_atlas: TextAtlas,
    text_renderer: TextRenderer,
    glyph_cache: HashMap<char, TextBuffer>,
    bg_pipeline: wgpu::RenderPipeline,
    bg_vertices: Vec<BgVertex>,
    pub bg_buffer: Option<wgpu::Buffer>,
    
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    start_time: Instant,

    pub config_state: KtermConfig,
    pub exact_font_width: f32,
    pub exact_font_height: f32,
}

impl RenderState {
    pub async fn new(window: Arc<Window>, kterm_config: KtermConfig) -> Self {
        let size = window.inner_size();
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window).unwrap();

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .unwrap();

        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::default(),
                    label: None,
                    memory_hints: wgpu::MemoryHints::Performance,
                },
                None,
            )
            .await
            .unwrap();

        let surface_caps = surface.get_capabilities(&adapter);
        let surface_format = surface_caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(surface_caps.formats[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width,
            height: size.height,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let initial_uniforms = ShaderUniforms {
            resolution: [size.width as f32, size.height as f32],
            time: 0.0,
            opacity: 0.85, 
        };

        let uniform_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Uniform Buffer"),
            contents: bytemuck::cast_slice(&[initial_uniforms]),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let uniform_bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT | wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
            label: Some("uniform_bind_group_layout"),
        });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &uniform_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buffer.as_entire_binding(),
            }],
            label: Some("uniform_bind_group"),
        });

        let mut db = glyphon::fontdb::Database::new();
        db.load_system_fonts();
        db.load_font_data(include_bytes!("../../assets/FiraCodeNerdFont-Retina.ttf").to_vec());
        let mut font_system = FontSystem::new_with_locale_and_db("en-US".into(), db);

        let swash_cache = SwashCache::new();
        let font_size = kterm_config.font.size;
        let line_height = (font_size * 1.2).ceil();

        let mut measure_buf = TextBuffer::new(&mut font_system, Metrics::new(font_size, line_height));
        measure_buf.set_size(&mut font_system, None, None);
        measure_buf.set_text(
            &mut font_system,
            "W", 
            Attrs::new()
                .family(Family::Name(&kterm_config.font.family))
                .weight(Weight(400)),
            Shaping::Advanced,
        );
        
        let exact_font_width = measure_buf.layout_runs().next().map(|run| run.line_w).unwrap_or(font_size * 0.6);
        let exact_font_height = line_height;
        
        let cache = Cache::new(&device);
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(&queue, Resolution { width: size.width, height: size.height });

        let mut text_atlas = TextAtlas::new(&device, &queue, &cache, surface_format);
        let text_renderer = TextRenderer::new(
            &mut text_atlas,
            &device,
            wgpu::MultisampleState::default(),
            None,
        );

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Background Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/background.wgsl").into()),
        });
        
        let bg_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("BG Pipeline Layout"),
            bind_group_layouts: &[&uniform_bind_group_layout],
            push_constant_ranges: &[],
        });
        
        let bg_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("BG Render Pipeline"),
            layout: Some(&bg_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                buffers: &[BgVertex::desc()],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        Self {
            surface,
            device,
            queue,
            config,
            size,
            font_system,
            swash_cache,
            viewport,
            cache,
            text_atlas,
            text_renderer,
            glyph_cache: HashMap::new(),
            bg_pipeline,
            bg_vertices: Vec::with_capacity(6000),
            bg_buffer: None,
            uniform_buffer,
            uniform_bind_group,
            start_time: Instant::now(),
            config_state: kterm_config,
            exact_font_width,
            exact_font_height,
        }
    }

    pub fn resize(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
        if new_size.width > 0 && new_size.height > 0 {
            if new_size.width == self.config.width && new_size.height == self.config.height {
                return;
            }
            self.size = new_size;
            self.config.width = new_size.width;
            self.config.height = new_size.height;
            self.surface.configure(&self.device, &self.config);
            self.viewport.update(
                &self.queue,
                Resolution { width: new_size.width, height: new_size.height },
            );
        }
    }

    pub fn render(&mut self, terminal: &mut Terminal) -> Result<(), wgpu::SurfaceError> {
        let win_w = self.size.width as f32;
        let win_h = self.size.height as f32;
        if win_w == 0.0 || win_h == 0.0 {
            return Ok(());
        }

        let time_sec = self.start_time.elapsed().as_secs_f32();
        let uniforms = ShaderUniforms {
            resolution: [win_w, win_h],
            time: time_sec,
            opacity: 0.85,
        };
        self.queue.write_buffer(&self.uniform_buffer, 0, bytemuck::cast_slice(&[uniforms]));

        let font_width  = self.exact_font_width;
        let font_height = self.exact_font_height;
        let margin_left = 10.0_f32;
        let margin_top  = 10.0_f32;

        let cols       = terminal.cols;
        let rows       = terminal.rows;
        let default_bg = self.config_state.colors.background;
        let font_family = self.config_state.font.family.clone();
        let font_size = self.config_state.font.size;

        self.bg_vertices.clear();

        let mut missing_chars = Vec::new();
        for y in 0..rows {
            for x in 0..cols {
                let c = terminal.get_cell(x, y).c;
                if c != ' ' && c != '\0' && !self.glyph_cache.contains_key(&c) {
                    missing_chars.push(c);
                }
            }
        }
        
        missing_chars.sort_unstable();
        missing_chars.dedup();

        for c in missing_chars {
            let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(font_size, font_height));
            buf.set_size(&mut self.font_system, None, None);
            buf.set_text(
                &mut self.font_system,
                &c.to_string(),
                Attrs::new()
                    .family(Family::Name(&font_family))
                    .weight(Weight(400)),
                Shaping::Advanced, 
            );
            buf.shape_until_scroll(&mut self.font_system, false);
            self.glyph_cache.insert(c, buf);
        }

        let mut text_areas = Vec::new();

        let block_margin_x = 12.0; 
        let block_padding_y = 4.0; 

        let mut current_block_type = SemanticType::None;
        let mut block_start_y = 0;

        let mut push_block = |start_y: usize, end_y: usize, b_type: SemanticType, vertices: &mut Vec<BgVertex>| {
            if b_type == SemanticType::None || start_y == end_y { return; }

            let mut has_content = false;
            for y_idx in start_y..end_y {
                let screen = if terminal.use_alt_screen { &terminal.alt } else { &terminal.primary };
                let grid_y = y_idx.saturating_sub(screen.scroll_offset).min(screen.rows.saturating_sub(1));
                for cell in &screen.visible[grid_y].cells {
                    if cell.c != ' ' && cell.c != '\0' {
                        has_content = true;
                        break;
                    }
                }
                if has_content { break; }
            }
            if !has_content { return; }

            let bg = match b_type {
                SemanticType::Prompt | SemanticType::Input => self.config_state.colors.semantic_prompt,
                SemanticType::Output => self.config_state.colors.semantic_output,
                _ => return,
            };

            let raw_top = margin_top + start_y as f32 * font_height;
            let raw_bottom = margin_top + end_y as f32 * font_height;
            
            let top = raw_top + 2.0; 
            let bottom = raw_bottom - 2.0;

            if bottom <= top { return; }

            let left = 4.0; 
            let right = win_w - 4.0;

            let w = right - left;
            let h = bottom - top;

            let ndc_l = (left / win_w) * 2.0 - 1.0;
            let ndc_r = (right / win_w) * 2.0 - 1.0;
            let ndc_t = 1.0 - (top / win_h) * 2.0;
            let ndc_b = 1.0 - (bottom / win_h) * 2.0;

            let c_color = [bg[0] as f32 / 255.0, bg[1] as f32 / 255.0, bg[2] as f32 / 255.0];
            let size = [w, h];

            vertices.extend_from_slice(&[
                BgVertex { position: [ndc_l, ndc_t], color: c_color, uv: [0.0, 0.0], rect_size: size, is_sdf: 1 },
                BgVertex { position: [ndc_l, ndc_b], color: c_color, uv: [0.0, 1.0], rect_size: size, is_sdf: 1 },
                BgVertex { position: [ndc_r, ndc_t], color: c_color, uv: [1.0, 0.0], rect_size: size, is_sdf: 1 },
                BgVertex { position: [ndc_r, ndc_t], color: c_color, uv: [1.0, 0.0], rect_size: size, is_sdf: 1 },
                BgVertex { position: [ndc_l, ndc_b], color: c_color, uv: [0.0, 1.0], rect_size: size, is_sdf: 1 },
                BgVertex { position: [ndc_r, ndc_b], color: c_color, uv: [1.0, 1.0], rect_size: size, is_sdf: 1 },
            ]);
        };
        for y in 0..=rows {
            let row_type = if y < rows {
                let t = terminal.get_row_semantic_type(y);
                if t == SemanticType::Input { SemanticType::Prompt } else { t }
            } else {
                SemanticType::None
            };

            if row_type != current_block_type || y == rows {
                push_block(block_start_y, y, current_block_type, &mut self.bg_vertices);
                current_block_type = row_type;
                block_start_y = y;
            }
        }

        for y in 0..rows {
            for x in 0..cols {
                let cell = terminal.get_cell(x, y);
                let blink_visible = if terminal.cursor_blink {
                    let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis();
                    (millis / 500) % 2 == 0
                } else {
                    true
                };

                let is_cursor = terminal.is_cursor(x, y) && !terminal.hide_cursor && blink_visible;

                let mut fg = cell.fg;
                let mut bg = cell.bg;

                if is_cursor && terminal.cursor_style == CursorStyle::Block {
                    std::mem::swap(&mut fg, &mut bg);
                    if fg == bg {
                        fg = default_bg;
                        bg = self.config_state.colors.foreground;
                    }
                }

                if bg != default_bg || (is_cursor && terminal.cursor_style == CursorStyle::Block) {
                    let left   = margin_left + x as f32 * font_width;
                    let right  = left + font_width;
                    let top    = margin_top + y as f32 * font_height;
                    let bottom = top + font_height;

                    let ndc_l = (left   / win_w) * 2.0 - 1.0;
                    let ndc_r = (right  / win_w) * 2.0 - 1.0;
                    let ndc_t = 1.0 - (top    / win_h) * 2.0;
                    let ndc_b = 1.0 - (bottom / win_h) * 2.0;

                    let c_color = [bg[0] as f32 / 255.0, bg[1] as f32 / 255.0, bg[2] as f32 / 255.0];
                    let zero_vec = [0.0, 0.0];
                    
                    self.bg_vertices.extend_from_slice(&[
                        BgVertex { position: [ndc_l, ndc_t], color: c_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_l, ndc_b], color: c_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_r, ndc_t], color: c_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_r, ndc_t], color: c_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_l, ndc_b], color: c_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_r, ndc_b], color: c_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                    ]);
                }

                if is_cursor && terminal.cursor_style != CursorStyle::Block {
                    let cursor_color = [
                        self.config_state.colors.foreground[0] as f32 / 255.0,
                        self.config_state.colors.foreground[1] as f32 / 255.0,
                        self.config_state.colors.foreground[2] as f32 / 255.0,
                    ];

                    let left   = margin_left + x as f32 * font_width;
                    let right  = left + font_width;
                    let top    = margin_top + y as f32 * font_height;
                    let bottom = top + font_height;

                    let (c_left, c_right, c_top, c_bottom) = match terminal.cursor_style {
                        CursorStyle::Underline => (left, right, bottom - 2.0, bottom),
                        CursorStyle::Bar => (left, left + 2.0, top, bottom),
                        _ => (left, right, top, bottom)
                    };

                    let ndc_l = (c_left   / win_w) * 2.0 - 1.0;
                    let ndc_r = (c_right  / win_w) * 2.0 - 1.0;
                    let ndc_t = 1.0 - (c_top    / win_h) * 2.0;
                    let ndc_b = 1.0 - (c_bottom / win_h) * 2.0;

                    let zero_vec = [0.0, 0.0];

                    self.bg_vertices.extend_from_slice(&[
                        BgVertex { position: [ndc_l, ndc_t], color: cursor_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_l, ndc_b], color: cursor_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_r, ndc_t], color: cursor_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_r, ndc_t], color: cursor_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_l, ndc_b], color: cursor_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                        BgVertex { position: [ndc_r, ndc_b], color: cursor_color, uv: zero_vec, rect_size: zero_vec, is_sdf: 0 },
                    ]);
                }

                if cell.c != ' ' && cell.c != '\0' {
                    let left_f = margin_left + x as f32 * font_width;
                    let top_f = margin_top + y as f32 * font_height;
                    
                    if let Some(cached_buffer) = self.glyph_cache.get(&cell.c) {
                        text_areas.push(TextArea {
                            buffer: cached_buffer,
                            left: left_f,
                            top: top_f,
                            scale: 1.0,
                            bounds: TextBounds {
                                left: 0,
                                top: 0,
                                right: win_w as i32,
                                bottom: win_h as i32,
                            },
                            default_color: Color::rgb(fg[0], fg[1], fg[2]),
                            custom_glyphs: &[],
                        });
                    }
                }
            }
        }

        self.bg_buffer = if !self.bg_vertices.is_empty() {
            Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("BG Vertex Buffer"),
                contents: bytemuck::cast_slice(&self.bg_vertices),
                usage: wgpu::BufferUsages::VERTEX,
            }))
        } else {
            None
        };

        terminal.dirty = false;

        self.text_renderer
            .prepare(
                &self.device,
                &self.queue,
                &mut self.font_system,
                &mut self.text_atlas,
                &self.viewport,
                text_areas,
                &mut self.swash_cache,
            )
            .unwrap();

        let output = self.surface.get_current_texture()?;
        let view   = output.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Render Encoder"),
        });

        {
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear({
                            let bg = self.config_state.colors.background;
                            wgpu::Color {
                                r: bg[0] as f64 / 255.0,
                                g: bg[1] as f64 / 255.0,
                                b: bg[2] as f64 / 255.0,
                                a: 0.85, 
                            }
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            if let Some(bg_buf) = &self.bg_buffer {
                render_pass.set_pipeline(&self.bg_pipeline);
                render_pass.set_bind_group(0, &self.uniform_bind_group, &[]);
                render_pass.set_vertex_buffer(0, bg_buf.slice(..));
                render_pass.draw(0..self.bg_vertices.len() as u32, 0..1);
            }

            self.text_renderer
                .render(&self.text_atlas, &self.viewport, &mut render_pass)
                .unwrap();
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        output.present();
        self.text_atlas.trim();

        Ok(())
    }

    pub fn get_glyph_dimensions(&mut self, font_size: f32) -> (f32, f32) {
        let line_height = font_size * 1.2;
        let metrics = Metrics::new(font_size, line_height);
        let mut measure_buffer = TextBuffer::new(&mut self.font_system, metrics);

        measure_buffer.set_size(&mut self.font_system, None, None);
        measure_buffer.set_text(&mut self.font_system, "W", Attrs::new(), Shaping::Advanced);
        
        let width = measure_buffer.layout_runs().next().map(|run| run.line_w).unwrap_or(font_size * 0.6);

        (width, line_height)
    }
}
