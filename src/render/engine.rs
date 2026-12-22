use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;
use winit::window::Window;
use wgpu::util::DeviceExt;
use glyphon::{
    Attrs, Buffer as TextBuffer, Cache, Color, ColorMode, Family, FontSystem, Metrics, Resolution, Shaping, SwashCache, TextArea,
    Style, TextAtlas, TextBounds, TextRenderer, Viewport, Weight,
};

use crate::config::{menu::SWATCH_COL, theme::{BlockAnim, BlockStyle, PanelSide, PanelStyle}, KtermConfig};
use crate::panel::{Frame, PanelView, HISTORY};
use crate::terminal::grid::{ITALIC, STRIKE, UL_COLOR};
use crate::terminal::state::{Terminal, CursorStyle};

use crate::terminal::grid::SemanticType;

const MARGIN_LEFT: f32 = 22.0;
const MARGIN_TOP: f32 = 20.0;
const PAD_TOP: f32 = 4.0;
const PAD_BOTTOM: f32 = 10.0;
const BLOCK_GAP: f32 = 30.0;
const SHADOW_PAD: f32 = 8.0;
/// Panel size in cells: columns when on the left/right, rows when at the top/bottom.
const PANEL_COLS: usize = 44;
const PANEL_ROWS: f32 = 9.0;
/// Height of the panel logo in rows.
const LOGO_ROWS: f32 = 4.0;
// shortcut: margins/paddings are physical px and don't scale with HiDPI (only the font does); scale them if blocks look cramped at 2x.

/// A centered modal list (settings, shortcuts, history).
pub struct MenuView {
    pub title: String,
    pub hint: &'static str,
    pub lines: Vec<String>,
    pub selected: usize,
    /// Color painted at `SWATCH_COL` of the matching line (colors page).
    pub swatches: Vec<[u8; 3]>,
    /// Top-left pixel for a popup (context menu); None centers it.
    pub anchor: Option<(f32, f32)>,
}

/// Window UI drawn around the terminal grid.
pub struct Chrome<'a> {
    pub menu: Option<MenuView>,
    /// Tab labels; the tab bar shows only with 2+ tabs.
    pub tabs: &'a [String],
    pub active_tab: usize,
    /// Keyboard hint labels as (display row, col, label still to type).
    pub hints: &'a [(usize, usize, &'a str)],
    /// Block under the mouse: it shows its header buttons, like the selected one.
    pub hover_block: Option<u32>,
    pub panel: PanelView,
}

/// WCAG relative luminance.
fn luminance(c: [u8; 3]) -> f32 {
    let f = |v: u8| {
        let s = v as f32 / 255.0;
        if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
}

fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// Mixes `fg` toward white (dark surface) or black (light one) in 10% steps until it reaches
/// `min` contrast against `bg`, so dim colors (autosuggestions, comments) stay readable on the
/// block tints while keeping as much of their hue as possible.
fn ensure_contrast(fg: [u8; 3], bg: [u8; 3], min: f32) -> [u8; 3] {
    let target = if luminance(bg) < 0.18 { 255.0 } else { 0.0 };
    (1..=10)
        .map(|step| fg.map(|v| (v as f32 + (target - v as f32) * step as f32 / 10.0).round() as u8))
        .find(|&c| contrast(c, bg) >= min)
        .unwrap_or([target as u8; 3])
}

fn rgb(c: [u8; 3]) -> [f32; 3] {
    [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0]
}

/// Pushes a pixel-space rect as two triangles; uv spans 0..1 and rect_size is its pixel size.
fn push_quad(v: &mut Vec<BgVertex>, win: (f32, f32), (l, t, r, b): (f32, f32, f32, f32), color: [f32; 3], mode: u32, data: u32) {
    let (x0, x1) = (l / win.0 * 2.0 - 1.0, r / win.0 * 2.0 - 1.0);
    let (y0, y1) = (1.0 - t / win.1 * 2.0, 1.0 - b / win.1 * 2.0);
    let rect_size = [r - l, b - t];
    let vert = |x, y, u, w| BgVertex { position: [x, y], color, uv: [u, w], rect_size, mode, data };
    v.extend_from_slice(&[
        vert(x0, y0, 0.0, 0.0), vert(x0, y1, 0.0, 1.0), vert(x1, y0, 1.0, 0.0),
        vert(x1, y0, 1.0, 0.0), vert(x0, y1, 0.0, 1.0), vert(x1, y1, 1.0, 1.0),
    ]);
}

/// Block elements (U+2580–259F) as exact pixel quads: font glyphs don't fill the 1.2× line height,
/// so half-block pixel art (▀▄) would show gaps between rows. `behind` is what shades blend into.
fn push_block(v: &mut Vec<BgVertex>, win: (f32, f32), (l, t, r, b): (f32, f32, f32, f32), c: char, fg: [u8; 3], behind: [u8; 3]) -> bool {
    let u = c as u32;
    if !(0x2580..=0x259F).contains(&u) {
        return false;
    }
    // Rounded edges so adjacent sub-cells and rows tile without seams or overlap.
    let x = |f: f32| (l + (r - l) * f).round();
    let y = |f: f32| (t + (b - t) * f).round();
    let mut quad = |x0: f32, y0: f32, x1: f32, y1: f32, col: [u8; 3]| push_quad(v, win, (x(x0), y(y0), x(x1), y(y1)), rgb(col), 0, 0);
    match u {
        0x2580 => quad(0.0, 0.0, 1.0, 0.5, fg),
        0x2581..=0x2588 => quad(0.0, 1.0 - (u - 0x2580) as f32 / 8.0, 1.0, 1.0, fg),
        0x2589..=0x258F => quad(0.0, 0.0, (0x2590 - u) as f32 / 8.0, 1.0, fg),
        0x2590 => quad(0.5, 0.0, 1.0, 1.0, fg),
        0x2591..=0x2593 => {
            let a = (u - 0x2590) as f32 / 4.0;
            let mix = std::array::from_fn(|i| (behind[i] as f32 + (fg[i] as f32 - behind[i] as f32) * a).round() as u8);
            quad(0.0, 0.0, 1.0, 1.0, mix);
        }
        0x2594 => quad(0.0, 0.0, 1.0, 0.125, fg),
        0x2595 => quad(0.875, 0.0, 1.0, 1.0, fg),
        _ => {
            // Quadrant bits for ▖▗▘▙▚▛▜▝▞▟: 1 UL, 2 UR, 4 LL, 8 LR.
            let bits = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][(u - 0x2596) as usize];
            for i in 0..4 {
                if bits >> i & 1 != 0 {
                    let (fx, fy) = ((i & 1) as f32 * 0.5, (i >> 1) as f32 * 0.5);
                    quad(fx, fy, fx + 0.5, fy + 0.5, fg);
                }
            }
        }
    }
    true
}

/// Free-form quad (corners tl, tr, br, bl) drawn translucent; mode 10 takes alpha/255 from data.
fn push_poly(v: &mut Vec<BgVertex>, win: (f32, f32), pts: [[f32; 2]; 4], color: [f32; 3], alpha: f32) {
    let vert = |[x, y]: [f32; 2]| BgVertex {
        position: [x / win.0 * 2.0 - 1.0, 1.0 - y / win.1 * 2.0],
        color, uv: [0.0; 2], rect_size: [0.0; 2], mode: 10, data: (alpha * 255.0) as u32,
    };
    let [a, b, c, d] = pts.map(vert);
    v.extend_from_slice(&[a, d, b, b, d, c]);
}

fn corner_radius(style: BlockStyle) -> u32 {
    match style {
        BlockStyle::Round => 10,
        BlockStyle::Neon => 4,
        BlockStyle::Retro | BlockStyle::Hud | BlockStyle::Line => 0,
    }
}

/// Body of a block, the panel or a menu. `opaque` ignores the window opacity and always fills, for
/// boxes that cover text.
fn push_box(v: &mut Vec<BgVertex>, win: (f32, f32), rect: (f32, f32, f32, f32), style: BlockStyle, fill: [f32; 3], accent: [f32; 3], opaque: bool) {
    let (l, t, r, b) = rect;
    let outer = (l - SHADOW_PAD, t - SHADOW_PAD, r + SHADOW_PAD, b + SHADOW_PAD);
    let (flag, radius) = (opaque as u32, corner_radius(style) << 8);
    match style {
        BlockStyle::Retro => push_quad(v, win, outer, fill, 1, flag),
        BlockStyle::Round => {
            push_quad(v, win, outer, [0.0; 3], 12, radius);
            push_quad(v, win, rect, fill, 11, radius | flag);
            push_quad(v, win, rect, fill.map(|c| c + 0.1), 13, radius | 1);
        }
        BlockStyle::Neon => {
            push_quad(v, win, outer, accent, 12, radius);
            push_quad(v, win, rect, fill, 11, radius | flag);
            push_quad(v, win, rect, accent, 13, radius | 1);
        }
        BlockStyle::Hud => {
            push_quad(v, win, rect, fill, 0, flag);
            let arm = 12.0f32.min((b - t) / 3.0).round();
            for (x0, x1, edge) in [(l, l + arm, l), (r - arm, r, r - 2.0)] {
                for (y0, y1, side) in [(t, t + 2.0, t), (b - 2.0, b, b - arm)] {
                    push_quad(v, win, (x0, y0, x1, y1), accent, 0, 1);
                    push_quad(v, win, (edge, side, edge + 2.0, side + arm), accent, 0, 1);
                }
            }
        }
        BlockStyle::Line if opaque => push_quad(v, win, rect, fill, 0, 1),
        BlockStyle::Line => {}
    }
}

/// Status color down the left edge, for the styles whose border doesn't already show it.
fn push_stripe(v: &mut Vec<BgVertex>, win: (f32, f32), (l, t, _, b): (f32, f32, f32, f32), style: BlockStyle, accent: [f32; 3]) {
    match style {
        BlockStyle::Retro => push_quad(v, win, (l, t, l + 3.0, b), accent, 0, 0),
        BlockStyle::Round => push_quad(v, win, (l + 3.0, t + 9.0, l + 6.0, b - 9.0), accent, 11, 1 << 8),
        BlockStyle::Line => push_quad(v, win, (l, t, l + 2.0, b), accent, 0, 0),
        BlockStyle::Neon | BlockStyle::Hud => {}
    }
}

/// Live value of a panel row: its history as an area graph, or the newest sample as a bar.
fn push_gauge(v: &mut Vec<BgVertex>, win: (f32, f32), (l, t, r, b): (f32, f32, f32, f32), style: PanelStyle, samples: &[f32], color: [f32; 3], track: [f32; 3]) {
    let last = samples.last().copied().unwrap_or(0.0);
    match style {
        PanelStyle::Text => {}
        PanelStyle::Bars => {
            push_quad(v, win, (l, t, r, b), track, 0, 0);
            push_quad(v, win, (l, t, l + ((r - l) * last).round(), b), color, 0, 0);
        }
        PanelStyle::Segments => {
            const N: usize = 24;
            let step = (r - l) / N as f32;
            // Any use at all lights the first segment.
            let lit = (last * N as f32).ceil() as usize;
            for i in 0..N {
                let x = l + i as f32 * step;
                push_quad(v, win, (x.round(), t, (x + step - 2.0).round(), b), if i < lit { color } else { track }, 0, 0);
            }
        }
        PanelStyle::Graph => {
            push_quad(v, win, (l, t, r, b), track, 0, 0);
            // Newest sample at the right edge, so the graph scrolls left as time passes.
            let step = (r - l) / (HISTORY - 1) as f32;
            let at = |i: usize| (r - (samples.len() - 1 - i) as f32 * step, b - 1.0 - (b - t - 3.0) * samples[i]);
            for i in 1..samples.len() {
                let ((x0, y0), (x1, y1)) = (at(i - 1), at(i));
                push_poly(v, win, [[x0, y0], [x1, y1], [x1, b], [x0, b]], color, 0.3);
                push_poly(v, win, [[x0, y0 - 1.0], [x1, y1 - 1.0], [x1, y1 + 1.0], [x0, y0 + 1.0]], color, 1.0);
            }
        }
    }
}

/// Cursor trail: corners easing toward the cursor's corners, timed from `at`.
struct Trail {
    corners: [[f32; 2]; 4],
    at: Instant,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct ImgVertex {
    position: [f32; 2],
    uv: [f32; 2],
}

/// (z, image id, pixel rect, uv, placement slot).
type ImgQuad = (i32, u32, (f32, f32, f32, f32), [f32; 4], u32);

/// Same corner order as `push_quad`; `uv` is (u0, v0, u1, v1).
fn push_img_quad(v: &mut Vec<ImgVertex>, win: (f32, f32), (l, t, r, b): (f32, f32, f32, f32), [u0, v0, u1, v1]: [f32; 4]) {
    let (x0, x1) = (l / win.0 * 2.0 - 1.0, r / win.0 * 2.0 - 1.0);
    let (y0, y1) = (1.0 - t / win.1 * 2.0, 1.0 - b / win.1 * 2.0);
    let vert = |x, y, u, w| ImgVertex { position: [x, y], uv: [u, w] };
    v.extend_from_slice(&[
        vert(x0, y0, u0, v0), vert(x0, y1, u0, v1), vert(x1, y0, u1, v0),
        vert(x1, y0, u1, v0), vert(x0, y1, u0, v1), vert(x1, y1, u1, v1),
    ]);
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct ShaderUniforms {
    resolution: [f32; 2],
    crt: f32,
    opacity: f32,
    /// Seconds, wrapped at a multiple of the 7 s roll period so the band never jumps.
    time: f32,
    roll: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct BgVertex {
    position: [f32; 2],
    color: [f32; 3],
    uv: [f32; 2],
    rect_size: [f32; 2],
    mode: u32,
    data: u32,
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
                wgpu::VertexAttribute { offset: 40, shader_location: 5, format: wgpu::VertexFormat::Uint32 },
            ],
        }
    }
}

pub struct RenderState {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pub size: winit::dpi::PhysicalSize<u32>,
    font_system: FontSystem,
    swash_cache: SwashCache,
    viewport: Viewport,
    text_atlas: TextAtlas,
    text_renderer: TextRenderer,
    menu_text_renderer: TextRenderer,
    /// Keyed by (char, bold): one shaped buffer per glyph variant.
    /// Shaped single glyphs keyed by (char, bold, italic).
    glyph_cache: HashMap<(char, bool, bool), TextBuffer>,
    /// (fg, surface) -> readable fg; the luminance math is too costly to redo per cell per frame.
    contrast_cache: HashMap<([u8; 3], [u8; 3]), [u8; 3]>,
    bg_pipeline: wgpu::RenderPipeline,
    bg_vertices: Vec<BgVertex>,
    bg_buffer: Option<wgpu::Buffer>,
    img_pipeline: wgpu::RenderPipeline,
    img_layout: wgpu::BindGroupLayout,
    img_sampler: wgpu::Sampler,
    /// Uploaded kitty images by `Image::key`.
    textures: HashMap<u64, wgpu::BindGroup>,
    /// Panel logo, shaped at its display size.
    logo: Option<(char, TextBuffer)>,
    /// Current picture (w, h, texture) of each panel media slot.
    panel_media: BTreeMap<usize, (f32, f32, wgpu::BindGroup)>,
    /// Screen-space top of each display row from the last frame, for mouse hit-testing.
    row_tops: Vec<f32>,
    /// Horizontal extent of each tab from the last frame, for clicks.
    tab_spans: Vec<(f32, f32)>,
    tab_bar: bool,
    /// Header buttons from the last frame: (rect, block id, action id, label).
    block_buttons: Vec<((f32, f32, f32, f32), u32, &'static str, String)>,
    /// Open menu box from the last frame: (left, top, width, line count).
    menu_box: Option<(f32, f32, f32, usize)>,
    
    uniform_buffer: wgpu::Buffer,
    uniform_bind_group: wgpu::BindGroup,
    /// Window scale factor; font sizes in the config are logical points.
    scale: f32,
    /// Monospace families offered by the settings menu.
    pub fonts: Vec<String>,

    pub config_state: KtermConfig,
    pub exact_font_width: f32,
    pub exact_font_height: f32,
    trail: Option<Trail>,
    /// The last frame left an animation unfinished; the app requests the next one at once.
    pub animating: bool,
    started: Instant,
}

impl RenderState {
    pub async fn new(window: Arc<Window>, kterm_config: KtermConfig) -> Self {
        let size = window.inner_size();
        let scale = window.scale_factor() as f32;
        let instance = wgpu::Instance::default();
        let surface = instance.create_surface(window.clone()).unwrap();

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
            // Theme colors and the shader's quad colors are sRGB values. On an sRGB surface the GPU
            // would gamma-encode them again, washing backgrounds out (a [16,42,22] tint showed as
            // [71,113,83]) while glyphon kept text correct, which flattened all contrast.
            .find(|f| !f.is_srgb())
            .unwrap_or(surface_caps.formats[0]);

        let alpha_mode = surface_caps.alpha_modes
            .iter()
            .copied()
            .find(|&a| a == wgpu::CompositeAlphaMode::PreMultiplied)
            .or_else(|| surface_caps.alpha_modes.iter().copied().find(|&a| a == wgpu::CompositeAlphaMode::PostMultiplied))
            .unwrap_or(surface_caps.alpha_modes[0]);

        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width,
            height: size.height,
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let initial_uniforms = ShaderUniforms {
            resolution: [size.width as f32, size.height as f32],
            crt: kterm_config.ui.crt,
            opacity: kterm_config.ui.opacity,
            time: 0.0,
            roll: 0.0,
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
        let font_system = FontSystem::new_with_locale_and_db("en-US".into(), db);

        let swash_cache = SwashCache::new();

        let mut fonts: Vec<String> = font_system
            .db()
            .faces()
            .filter(|f| f.monospaced)
            .filter_map(|f| f.families.first().map(|(name, _)| name.clone()))
            .collect();
        // Nerd Font "non-Mono" variants aren't flagged monospaced but are what people want here.
        fonts.push(kterm_config.font.family.clone());
        fonts.sort();
        fonts.dedup();

        let cache = Cache::new(&device);
        let mut viewport = Viewport::new(&device, &cache);
        viewport.update(&queue, Resolution { width: size.width, height: size.height });

        // Web mode: glyph colors are blended as plain sRGB values, matching the non-sRGB surface.
        let mut text_atlas = TextAtlas::with_color_mode(&device, &queue, &cache, surface_format, ColorMode::Web);
        let text_renderer = TextRenderer::new(&mut text_atlas, &device, wgpu::MultisampleState::default(), None);
        let menu_text_renderer = TextRenderer::new(&mut text_atlas, &device, wgpu::MultisampleState::default(), None);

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
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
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

        let img_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Image Layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let img_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Image Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/image.wgsl").into()),
        });
        let img_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Image Pipeline Layout"),
            bind_group_layouts: &[&img_layout],
            push_constant_ranges: &[],
        });
        let img_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Image Pipeline"),
            layout: Some(&img_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &img_shader,
                entry_point: "vs_main",
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<ImgVertex>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x2],
                }],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &img_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let img_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let mut state = Self {
            window,
            surface,
            device,
            queue,
            config,
            size,
            font_system,
            swash_cache,
            viewport,
            text_atlas,
            text_renderer,
            menu_text_renderer,
            glyph_cache: HashMap::new(),
            contrast_cache: HashMap::new(),
            bg_pipeline,
            bg_vertices: Vec::with_capacity(6000),
            bg_buffer: None,
            img_pipeline,
            img_layout,
            img_sampler,
            textures: HashMap::new(),
            logo: None,
            panel_media: BTreeMap::new(),
            row_tops: Vec::new(),
            tab_spans: Vec::new(),
            tab_bar: false,
            block_buttons: Vec::new(),
            menu_box: None,
            uniform_buffer,
            uniform_bind_group,
            scale,
            fonts,
            config_state: kterm_config,
            exact_font_width: 0.0,
            exact_font_height: 0.0,
            trail: None,
            animating: false,
            started: Instant::now(),
        };
        state.apply_font();
        state
    }

    fn font_px(&self) -> f32 {
        self.config_state.font.size * self.scale
    }

    /// Re-measures the cell size for the current family/size/scale and drops stale glyphs.
    fn apply_font(&mut self) {
        let size = self.font_px();
        let line_height = (size * 1.2).ceil();
        let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(size, line_height));
        buf.set_size(&mut self.font_system, None, None);
        buf.set_text(
            &mut self.font_system,
            "W",
            Attrs::new().family(Family::Name(&self.config_state.font.family)).weight(Weight(400)),
            Shaping::Advanced,
        );
        self.exact_font_width = buf.layout_runs().next().map_or(size * 0.6, |run| run.line_w);
        self.exact_font_height = line_height;
        self.glyph_cache.clear();
        self.logo = None;
    }

    pub fn set_config(&mut self, cfg: KtermConfig) {
        let font_changed = cfg.font.family != self.config_state.font.family || cfg.font.size != self.config_state.font.size;
        self.config_state = cfg;
        self.contrast_cache.clear();
        if font_changed {
            self.apply_font();
        }
    }

    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.apply_font();
    }

    pub fn resize(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
        if new_size.width > 0 && new_size.height > 0 && (new_size.width, new_size.height) != (self.config.width, self.config.height) {
            self.reconfigure(new_size);
        }
    }

    /// Unconditional surface (re)configure; also the recovery path for a lost/outdated surface.
    pub fn reconfigure(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
        self.size = new_size;
        self.config.width = new_size.width;
        self.config.height = new_size.height;
        self.surface.configure(&self.device, &self.config);
        self.viewport.update(&self.queue, Resolution { width: new_size.width, height: new_size.height });
    }

    pub fn render(&mut self, terminal: &mut Terminal, chrome: &Chrome) -> Result<(), wgpu::SurfaceError> {
        let win_w = self.size.width as f32;
        let win_h = self.size.height as f32;
        if win_w == 0.0 || win_h == 0.0 {
            return Ok(());
        }
        // Output may have arrived since the last fold/filter change.
        terminal.refresh_view();

        let ui = self.config_state.ui.clone();
        let uniforms = ShaderUniforms {
            resolution: [win_w, win_h],
            crt: ui.crt,
            opacity: ui.opacity,
            time: self.started.elapsed().as_secs_f32() % 3500.0,
            roll: ui.crt_roll as u32 as f32,
        };
        self.queue.write_buffer(&self.uniform_buffer, 0, bytemuck::cast_slice(&[uniforms]));

        let font_width  = self.exact_font_width;
        let font_height = self.exact_font_height;

        let cols       = terminal.cols;
        let rows       = terminal.rows;
        let colors     = self.config_state.colors.clone();
        let default_bg = colors.background;
        let font_family = self.config_state.font.family.clone();
        let font_size = self.font_px();
        let win = (win_w, win_h);

        self.bg_vertices.clear();

        // Layout: a block is one shell command (prompt rows as header, output below, plus a
        // footer with exit status/duration once it ran). The alt screen stays a flat grid.
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum Group { None, Prompt, Output }
        struct VisualBlock { id: u32, top: f32, header_bottom: f32, footer_top: f32, bottom: f32, footer: bool }

        // Terminal area: the window minus the tab bar and the panel.
        let view = self.view();
        let (tab_inset, inset, view_b) = (self.top_inset(), view.1, view.3);
        let (view_l, view_r) = (view.0, view.2);
        let view_bounds = TextBounds { left: view.0 as i32, top: inset as i32, right: view.2 as i32, bottom: view_b as i32 };
        let flat = terminal.use_alt_screen || !ui.blocks;
        let footer_h = (font_height * 0.9).round();
        let mut row_visual_tops = vec![0.0; rows];
        let mut blocks: Vec<VisualBlock> = Vec::new();
        let mut open: Option<VisualBlock> = None;
        let mut current_y = MARGIN_TOP + inset;
        // What each row's text is drawn on, for the minimum-contrast pass.
        let mut row_surface = vec![default_bg; rows];

        // Trailing blank output rows of finished blocks (the newline before the next prompt,
        // or a command with no output) get no height, so blocks end at their last real line.
        let cursor_row = terminal.cursor_row();
        let is_blank = |y: usize| {
            let row = terminal.row(y);
            row.imgs.is_empty() && row.cells.iter().all(|c| matches!(c.c, ' ' | '\0') && c.bg == default_bg)
        };
        let mut collapse = vec![false; rows];
        if !flat {
            let mut below = None;
            // While scrolled back the bottom block may continue off-screen: its blanks aren't trailing.
            let mut scanning = false;
            if terminal.scroll_offset() > 0 {
                below = Some(terminal.row(rows - 1).cmd);
            }
            for y in (0..rows).rev() {
                let row = terminal.row(y);
                if below != Some(row.cmd) {
                    below = Some(row.cmd);
                    scanning = true;
                }
                let finished = terminal.commands.get(&row.cmd).is_some_and(|m| m.exit.is_some());
                let blank = is_blank(y);
                if scanning && finished && blank && row.semantic_type == SemanticType::Output && y != cursor_row {
                    collapse[y] = true;
                } else {
                    scanning = false;
                }
            }
        }
        let mut prev_group = Group::None;

        let mut close = |open: &mut Option<VisualBlock>, current_y: &mut f32| {
            if let Some(mut b) = open.take() {
                b.footer_top = *current_y;
                if b.footer { *current_y += footer_h; }
                b.bottom = *current_y + PAD_BOTTOM;
                blocks.push(b);
            }
        };
        for y in 0..rows {
            if collapse[y] {
                row_visual_tops[y] = current_y;
                continue;
            }
            let row = terminal.row(y);
            let g = match row.semantic_type {
                _ if flat || row.cmd == 0 => Group::None,
                SemanticType::Prompt | SemanticType::Input => Group::Prompt,
                SemanticType::Output => Group::Output,
                SemanticType::None => Group::None,
            };
            if open.as_ref().is_some_and(|b| g == Group::None || b.id != row.cmd) {
                close(&mut open, &mut current_y);
                if g != Group::None { current_y += BLOCK_GAP; }
            }
            if open.is_none() && g != Group::None {
                let top = current_y - PAD_TOP;
                let footer = terminal.commands.get(&row.cmd).is_some_and(|m| m.started.is_some());
                open = Some(VisualBlock { id: row.cmd, top, header_bottom: top, footer_top: 0.0, bottom: 0.0, footer });
            }
            // The header box reaches PAD_TOP below its last row: start the output past it.
            if (prev_group, g) == (Group::Prompt, Group::Output) && open.as_ref().is_some_and(|b| b.id == row.cmd) {
                current_y += 2.0 * PAD_TOP;
            }
            prev_group = g;
            row_surface[y] = match g {
                Group::None => default_bg,
                _ if ui.block_style == BlockStyle::Line => default_bg,
                Group::Prompt if ui.block_style != BlockStyle::Neon => colors.semantic_prompt,
                Group::Prompt | Group::Output => colors.semantic_output,
            };
            row_visual_tops[y] = current_y;
            current_y += font_height;
            if let (Some(b), Group::Prompt) = (open.as_mut(), g) {
                b.header_bottom = current_y + PAD_TOP;
            }
        }
        // A running command's footer sits under the cursor row; keep it on screen too.
        let tail = open.as_ref().map_or(0.0, |b| if b.footer { footer_h } else { 0.0 });
        close(&mut open, &mut current_y);

        // Camera: block spacing makes the content taller than the grid, so keep the cursor row
        // (or, while scrolled back, the last row) in view; a selected block's top wins over that.
        let viewport_offset_y = if flat {
            terminal.overscroll = 0;
            0.0
        } else {
            // Rows the shell drew under the cursor (zsh/fzf completion lists) must stay in view too.
            let last = (cursor_row + 1..rows).rev().find(|&y| !is_blank(y)).unwrap_or(cursor_row);
            let anchor = row_visual_tops[last.min(rows.saturating_sub(1))];
            let bottom = (anchor + font_height + tail + PAD_BOTTOM + MARGIN_TOP - view_b).max(0.0);
            terminal.overscroll = terminal.overscroll.min((bottom / font_height).ceil() as usize);
            let mut v = (bottom - terminal.overscroll as f32 * font_height).max(0.0);
            if let Some(fy) = terminal.search_focus() {
                v = v.min((row_visual_tops[fy] - (inset + view_b) / 2.0).max(0.0));
            } else if let Some(b) = blocks.iter().find(|b| Some(b.id) == terminal.selected_block) {
                v = v.min(b.top - MARGIN_TOP - inset - PAD_TOP).max(0.0);
            }
            v
        };
        self.row_tops.clear();
        self.row_tops.extend(row_visual_tops.iter().map(|t| t - viewport_offset_y));

        // Chrome text (block footers, tab labels) as (text, left, top, color), drawn in the main text pass.
        let mut labels: Vec<(String, f32, f32, [u8; 3])> = Vec::new();
        let (left, right) = (view.0 + 12.0, view.2 - 12.0);

        // Side panel: logo with user@host and distro beside it, info rows, then the media. On the
        // left/right it is one column; at the top/bottom the rows flow into columns.
        let panel_box = self.panel_size().map(|size| {
            let (l, t, r, b) = (12.0, tab_inset + MARGIN_TOP - PAD_TOP, win_w - 12.0, win_h - 12.0);
            match self.config_state.panel.side {
                PanelSide::Right => (view.2, t, r, b),
                PanelSide::Left => (l, t, size, b),
                PanelSide::Top => (l, t, r, view.1),
                PanelSide::Bottom => (l, view.3, r, b),
            }
        });
        let mut panel_quads: Vec<(usize, (f32, f32, f32, f32))> = Vec::new();
        // (row index, rect) of each live value's bar or graph.
        let mut gauges: Vec<(usize, (f32, f32, f32, f32))> = Vec::new();
        if let Some((l, t, r, b)) = panel_box {
            let p = &chrome.panel;
            let fit = |s: &str, n: usize| if s.chars().count() > n { s.chars().take(n - 1).chain(['…']).collect() } else { s.to_string() };
            let (logo_w, key_w) = (11, 11);
            let col_w = PANEL_COLS as f32 * font_width;
            let (mut x, top) = (l + font_width, t + font_height * 0.5);
            let mut y = top;
            let beside = x + logo_w as f32 * font_width;
            labels.push((fit(&p.title, PANEL_COLS - 1 - logo_w), beside, y + font_height, colors.accent));
            labels.push((fit(&p.os, PANEL_COLS - 1 - logo_w), beside, y + 2.0 * font_height, colors.foreground));
            y += (LOGO_ROWS + 0.5) * font_height;

            let wide = matches!(self.config_state.panel.side, PanelSide::Top | PanelSide::Bottom);
            let mut rows_right = r;
            if wide {
                // Media goes first, from the right edge, as long as two columns of info still fit.
                let h_max = b - top - font_height * 0.5;
                for (&slot, &(w, h, _)) in self.panel_media.iter().rev() {
                    let w = (w * h_max / h).round();
                    if rows_right - w - font_width < x + 2.0 * col_w {
                        break;
                    }
                    rows_right -= w + font_width;
                    panel_quads.push((slot, (rows_right, top.round(), rows_right + w, (top + h_max).round())));
                }
            }
            let gauge_h = match self.config_state.panel.style {
                PanelStyle::Text => 0.0,
                PanelStyle::Graph => 1.5 * font_height,
                PanelStyle::Bars | PanelStyle::Segments => 0.5 * font_height,
            };
            for (i, row) in p.rows.iter().enumerate() {
                let extra = if row.samples.is_empty() || gauge_h == 0.0 { 0.0 } else { gauge_h + font_height * 0.25 };
                if y + font_height + extra > b {
                    if !wide || x + 2.0 * col_w > rows_right {
                        break;
                    }
                    (x, y) = (x + col_w, top);
                }
                labels.push((row.label.to_string(), x, y, colors.accent));
                let value = if row.alert { colors.error } else { colors.foreground };
                labels.push((fit(&row.value, PANEL_COLS - 1 - key_w), x + key_w as f32 * font_width, y, value));
                y += font_height;
                if extra > 0.0 {
                    gauges.push((i, (x.round(), y.round(), (x + col_w - 2.0 * font_width).round(), (y + gauge_h).round())));
                    y += extra;
                }
            }
            y += font_height * 0.5;
            let slot_h = (b - y) / self.panel_media.len().max(1) as f32 - font_height * 0.5;
            if !wide && slot_h >= 2.0 * font_height {
                for (&slot, &(w, h, _)) in &self.panel_media {
                    let scale = ((r - l - 2.0 * font_width) / w).min(slot_h / h);
                    let x0 = ((l + r - w * scale) / 2.0).round();
                    panel_quads.push((slot, (x0, y.round(), (x0 + w * scale).round(), (y + h * scale).round())));
                    y += h * scale + font_height * 0.5;
                }
            }
        }
        for b in &blocks {
            let Some(meta) = terminal.commands.get(&b.id).filter(|_| b.footer) else { continue };
            let elapsed = meta.duration.or_else(|| meta.started.map(|s| s.elapsed())).unwrap_or_default();
            let secs = elapsed.as_secs_f32();
            let time = if secs < 60.0 { format!("{secs:.2}s") } else { format!("{}m{:02}s", elapsed.as_secs() / 60, elapsed.as_secs() % 60) };
            let (text, color) = match meta.exit {
                None => (format!("⋯ {time}"), colors.foreground),
                Some(0) => (format!("✓ {time}"), colors.accent),
                Some(code) => (format!("✗ {code}  {time}"), colors.error),
            };
            let text = format!("{text}  ▏{}", meta.command.chars().take(60).collect::<String>());
            let (x, y) = (right - (text.chars().count() as f32 + 1.0) * font_width, b.footer_top - viewport_offset_y);
            if y >= inset && y + font_height <= view_b {
                labels.push((text, x.max(left + font_width), y, color));
            }
        }

        // Buttons on the first header row of the hovered/selected block, right-aligned so the
        // prompt text keeps the left side; drawn in the menu pass so they cover any RPROMPT.
        self.block_buttons.clear();
        for b in blocks.iter().filter(|b| b.header_bottom > b.top + 1.0 && [chrome.hover_block, terminal.selected_block].contains(&Some(b.id))) {
            let top = b.top + PAD_TOP - viewport_offset_y;
            if top < inset || top + font_height > view_b {
                continue;
            }
            // Re-running while the command still runs would type into it.
            let done = terminal.commands.get(&b.id).is_some_and(|m| m.exit.is_some());
            let fold = if terminal.folded.contains(&b.id) { "▸ desplegar" } else { "▾ plegar" };
            let buttons = [("⋮", "menu"), ("filtrar", "filter"), (fold, "fold"), ("↻ repetir", "rerun"), ("salida", "copy_output"), ("comando", "copy_command")];
            let mut x = right - 6.0;
            for (text, action) in buttons.into_iter().filter(|b| done || b.1 != "rerun") {
                let w = (text.chars().count() + 2) as f32 * font_width;
                x -= w + 4.0;
                self.block_buttons.push(((x.round(), top.round(), (x + w).round(), (top + font_height).round()), b.id, action, text.to_string()));
            }
        }

        for y in 0..rows {
            if let (Some((_, n)), true) = (terminal.folded_at(y), self.row_tops[y] >= inset && self.row_tops[y] + font_height <= view_b) {
                labels.push((format!("▸ {n} líneas plegadas  (clic para desplegar)"), view.0 + MARGIN_LEFT, self.row_tops[y], colors.accent));
            }
        }

        // Sticky header: while a block's prompt is scrolled away, pin its command to the top.
        let sticky = (0..rows).find(|&y| self.row_tops[y] >= inset).and_then(|y| {
            let row = terminal.row(y);
            let cmd = terminal.commands.get(&row.cmd).map(|m| m.command.as_str()).filter(|c| !c.is_empty());
            (!flat && row.semantic_type == SemanticType::Output).then_some(cmd).flatten()
        }).map(|c| format!("▾ {}", c.chars().take(100).collect::<String>()));

        let tab_h = tab_inset - 4.0;
        self.tab_spans.clear();
        if tab_inset > 0.0 {
            let n = chrome.tabs.len().max(1) as f32;
            let tab_w = ((win_w - 16.0) / n).min(32.0 * font_width);
            for (i, title) in chrome.tabs.iter().enumerate() {
                let x0 = 8.0 + i as f32 * tab_w;
                self.tab_spans.push((x0, x0 + tab_w - 4.0));
                let max_chars = ((tab_w - 4.0) / font_width) as usize - 2;
                let fg = if i == chrome.active_tab { default_bg } else { colors.foreground };
                labels.push((title.chars().take(max_chars).collect(), x0 + font_width, ((tab_h - font_height) / 2.0 + 2.0).round(), fg));
            }
        }

        // Cache hits are the norm, so filter per cell rather than collecting and sorting every cell each frame.
        let mut missing: Vec<(char, bool, bool)> = Vec::new();
        let mut want = |k: (char, bool, bool)| {
            if k.0 != ' ' && k.0 != '\0' && !self.glyph_cache.contains_key(&k) && Self::parse_procedural_glyph(k.0 as u32).is_none() && !('\u{2580}'..='\u{259F}').contains(&k.0) {
                missing.push(k);
            }
        };
        for y in 0..rows {
            for cell in &terminal.row(y).cells {
                want((cell.c, cell.bold, cell.attrs & ITALIC != 0));
            }
        }
        let search_bar = terminal.search.as_ref().map(|s| {
            let pos = if s.matches.is_empty() { 0 } else { s.current + 1 };
            let scope = if terminal.selected_block.is_some() && !terminal.use_alt_screen { " [bloque]" } else { "" };
            format!("buscar{scope}: {}_  {pos}/{}", s.query, s.matches.len())
        });
        let menu_text = chrome.menu.iter()
            .flat_map(|m| m.lines.iter().map(String::as_str).chain([m.title.as_str(), m.hint]))
            .chain(search_bar.as_deref())
            .chain(sticky.as_deref())
            .chain(chrome.hints.iter().map(|h| h.2))
            .chain(self.block_buttons.iter().map(|b| b.3.as_str()));
        for line in menu_text.chain(labels.iter().map(|l| l.0.as_str())) {
            line.chars().for_each(|c| want((c, false, false)));
        }
        missing.sort_unstable();
        missing.dedup();

        for (c, bold, italic) in missing {
            let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(font_size, font_height));
            buf.set_size(&mut self.font_system, None, None);
            buf.set_text(
                &mut self.font_system,
                &c.to_string(),
                Attrs::new()
                    .family(Family::Name(&font_family))
                    .weight(Weight(if bold { 700 } else { 400 }))
                    .style(if italic { Style::Italic } else { Style::Normal }),
                Shaping::Advanced,
            );
            buf.shape_until_scroll(&mut self.font_system, false);
            self.glyph_cache.insert((c, bold, italic), buf);
        }

        // Its own buffer rather than a scaled cached glyph: glyphon culls lines ignoring the scale.
        if panel_box.is_some() && self.logo.as_ref().is_none_or(|l| l.0 != chrome.panel.logo) {
            // The icon fills about half its em, hence twice the rows it should cover.
            let mut buf = TextBuffer::new(&mut self.font_system, Metrics::new(font_size * 2.0 * LOGO_ROWS, font_height * LOGO_ROWS));
            buf.set_size(&mut self.font_system, None, None);
            buf.set_text(&mut self.font_system, &chrome.panel.logo.to_string(), Attrs::new().family(Family::Name(&font_family)), Shaping::Advanced);
            buf.shape_until_scroll(&mut self.font_system, false);
            self.logo = Some((chrome.panel.logo, buf));
        }

        let mut text_areas = Vec::new();

        // Block animations are timed from when their command ended, so they need no state of their own.
        let ended = |id: u32| terminal.commands.get(&id).and_then(|m| Some((m.started? + m.duration?).elapsed().as_secs_f32()));
        let mut animating = false;
        // The prompt that follows the last command slides in: (block id, x offset of its rows).
        let slide = blocks.last().filter(|b| ui.block_anim == BlockAnim::Slide && !b.footer && terminal.scroll_offset() == 0).and_then(|b| {
            let t = terminal.commands.keys().filter_map(|&id| ended(id)).fold(f32::MAX, f32::min) / 0.22;
            (t < 1.0).then(|| (b.id, (-90.0 * (1.0 - t).powi(3)).round()))
        });
        animating |= slide.is_some();

        // A block is a box in the chosen style with a header for the prompt, a status color (red on
        // failure) and a status footer.
        let style = ui.block_style;
        let radius = corner_radius(style);
        for b in &blocks {
            let (top, bottom) = (b.top - viewport_offset_y, b.bottom - viewport_offset_y);
            if bottom < -SHADOW_PAD || top > win_h + SHADOW_PAD { continue; }
            let failed = terminal.commands.get(&b.id).and_then(|m| m.exit).is_some_and(|c| c != 0);
            let mut accent = rgb(if failed { colors.error } else { colors.accent });
            let running = b.footer && terminal.commands.get(&b.id).is_some_and(|m| m.exit.is_none());
            if ui.block_anim == BlockAnim::Pulse && running {
                // Fades between the accent and a third of it, once every 1.6 s.
                let k = 0.67 + 0.33 * (self.started.elapsed().as_secs_f32() * std::f32::consts::TAU / 1.6).cos();
                accent = accent.map(|c| c * k);
            }
            let dx = slide.filter(|s| s.0 == b.id).map_or(0.0, |s| s.1);
            let (left, right) = (left + dx, right + dx);
            push_box(&mut self.bg_vertices, win, (left, top, right, bottom), style, rgb(colors.semantic_output), accent, false);
            let header_bottom = (b.header_bottom - viewport_offset_y).min(bottom - 1.0);
            if header_bottom > top + 1.0 {
                let header = (left + 1.0, top + 1.0, right - 1.0, header_bottom);
                if !matches!(style, BlockStyle::Neon | BlockStyle::Line) {
                    // A block that is only a prompt needs its bottom corners rounded as well.
                    let top_only = if header_bottom < bottom - radius as f32 { 2 } else { 0 };
                    push_quad(&mut self.bg_vertices, win, header, rgb(colors.semantic_prompt), 11, radius.saturating_sub(1) << 8 | top_only);
                }
                if matches!(style, BlockStyle::Retro | BlockStyle::Neon) {
                    push_quad(&mut self.bg_vertices, win, (left + 1.0, header_bottom - 1.0, right - 1.0, header_bottom), accent, 0, 0);
                }
            }
            if b.footer && style != BlockStyle::Line {
                let ft = b.footer_top - viewport_offset_y;
                push_quad(&mut self.bg_vertices, win, (left + 1.0, ft + 2.0, right - 1.0, ft + 3.0), rgb(colors.semantic_prompt), 0, 0);
            }
            push_stripe(&mut self.bg_vertices, win, (left, top, right, bottom), style, accent);
            if let Some(t) = ended(b.id) {
                let area = |y0: f32, y1: f32| [[left, y0], [right, y0], [right, y1], [left, y1]];
                match ui.block_anim {
                    BlockAnim::Flash if t < 0.4 => {
                        push_poly(&mut self.bg_vertices, win, area(top, bottom), accent, 0.35 * (1.0 - t / 0.4));
                        animating = true;
                    }
                    BlockAnim::Scan if t < 0.45 => {
                        // Bright line sweeping down with a short tail above it.
                        let y = top + (bottom - top) * t / 0.45;
                        push_poly(&mut self.bg_vertices, win, area((y - 24.0).max(top), y), accent, 0.15);
                        push_poly(&mut self.bg_vertices, win, area(y, (y + 2.0).min(bottom)), accent, 0.8);
                        animating = true;
                    }
                    _ => {}
                }
            }
            if terminal.selected_block == Some(b.id) {
                push_quad(&mut self.bg_vertices, win, (left, top, right, bottom), rgb(colors.accent), 13, radius << 8 | 2);
            }
        }

        let mut col_bounds = Vec::with_capacity(cols);
        for x in 0..cols {
            let left = (view.0 + MARGIN_LEFT + x as f32 * font_width).round();
            let right = (view.0 + MARGIN_LEFT + (x + 1) as f32 * font_width).round();
            col_bounds.push((left, right));
        }

        // Kitty placements: (z, image id, rect, uv); z < 0 goes under the text, the rest over it.
        let mut img_quads: Vec<ImgQuad> = Vec::new();
        let cursor_color = colors.cursor();
        // Cursor shape rect regardless of blink phase: the trail chases it either way.
        let mut cursor_rect = None;
        let blink_visible = !terminal.cursor_blink || {
            let millis = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
            (millis / 500) % 2 == 0
        };

        for y in 0..rows {
            // Integer rows: shared bottom/next-top guarantees seamless box-drawing joins.
            let top = self.row_tops[y].round();
            let bottom = (self.row_tops[y] + font_height).round();
            // Rows sliding under the tab bar are dropped instead of drawn over it.
            if top < inset || top > view_b {
                continue;
            }

            if terminal.folded_at(y).is_some() {
                continue;
            }
            for f in &terminal.row(y).imgs {
                let Some(p) = terminal.gfx.placements.get(&f.slot) else { continue };
                if !terminal.gfx.images.contains_key(&p.image) || f.col as usize >= cols || img_quads.iter().any(|q| q.4 == f.slot) {
                    continue;
                }
                // One quad per placement, hung from its topmost visible strip: drawn row by row,
                // block gaps and collapsed rows inside it would slice and shift the picture.
                let x0 = col_bounds[f.col as usize].0;
                let y0 = top - f.row as f32 * font_height;
                img_quads.push((p.z, p.image, (x0, y0, x0 + p.cols * font_width, y0 + p.rows * font_height), p.src, f.slot));
            }
            let hits: Vec<(usize, usize, bool)> = terminal.search_hits(y).collect();
            let row_cells = &terminal.row(y).cells;
            let row_dx = slide.filter(|s| s.0 == terminal.row(y).cmd).map_or(0.0, |s| s.1);
            for x in 0..cols {
                let cell = &row_cells[x.min(row_cells.len() - 1)];
                let is_cursor = blink_visible && !terminal.hide_cursor && terminal.is_cursor(x, y);
                let mut fg = cell.fg;
                let mut bg = cell.bg;

                if terminal.is_selected(x, y) {
                    fg = default_bg;
                    bg = colors.accent;
                } else if let Some(&(_, _, focused)) = hits.iter().find(|h| (h.0..h.1).contains(&x)) {
                    fg = default_bg;
                    bg = if focused { colors.accent } else { colors.foreground };
                } else if is_cursor && terminal.cursor_style == CursorStyle::Block {
                    fg = default_bg;
                    bg = cursor_color;
                }

                // fg == bg is deliberate (concealed text), so leave it invisible. Block elements are
                // pixel art (▀ fg/bg = two pixels): forcing contrast there turns dark gradients white.
                if ui.min_contrast > 1.0 && fg != bg && !('\u{2580}'..='\u{259F}').contains(&cell.c) {
                    let behind = if bg != default_bg { bg } else { row_surface[y] };
                    fg = *self.contrast_cache.entry((fg, behind)).or_insert_with(|| {
                        if contrast(fg, behind) >= ui.min_contrast { fg } else { ensure_contrast(fg, behind, ui.min_contrast) }
                    });
                }

                let (left, right) = (col_bounds[x].0 + row_dx, col_bounds[x].1 + row_dx);
                let rect = (left, top, right, bottom);

                if bg != default_bg || (is_cursor && terminal.cursor_style == CursorStyle::Block) {
                    push_quad(&mut self.bg_vertices, win, rect, rgb(bg), 0, 0);
                }

                let behind = if bg != default_bg { bg } else { row_surface[y] };
                if push_block(&mut self.bg_vertices, win, rect, cell.c, fg, behind) {
                } else if let Some((proc_mode, proc_data)) = Self::parse_procedural_glyph(cell.c as u32) {
                    push_quad(&mut self.bg_vertices, win, rect, rgb(fg), proc_mode, proc_data);
                } else if cell.c != ' ' && cell.c != '\0' {
                    if let Some(cached_buffer) = self.glyph_cache.get(&(cell.c, cell.bold, cell.attrs & ITALIC != 0)) {
                        text_areas.push(TextArea {
                            buffer: cached_buffer,
                            left, top, scale: 1.0,
                            bounds: view_bounds,
                            default_color: Color::rgb(fg[0], fg[1], fg[2]),
                            custom_glyphs: &[],
                        });
                    }
                }

                // OSC 8 links without their own underline get a dashed one, so they read as clickable.
                let underline = match cell.underline() {
                    0 if cell.link != 0 => 5,
                    u => u,
                };
                if underline != 0 || cell.attrs & STRIKE != 0 {
                    let th = (font_height / 16.0).round().max(1.0);
                    let ul = rgb(if cell.attrs & UL_COLOR != 0 { cell.ul } else { fg });
                    let base = bottom - th - 1.0;
                    match underline {
                        1 => push_quad(&mut self.bg_vertices, win, (left, base, right, base + th), ul, 0, 0),
                        2 => {
                            push_quad(&mut self.bg_vertices, win, (left, base, right, base + th), ul, 0, 0);
                            push_quad(&mut self.bg_vertices, win, (left, base - 2.0 * th, right, base - th), ul, 0, 0);
                        }
                        3 => push_quad(&mut self.bg_vertices, win, (left, bottom - 4.0 * th, right, bottom), ul, 9, 0),
                        4 | 5 => push_quad(&mut self.bg_vertices, win, (left, base, right, base + th), ul, 9, underline as u32 - 3),
                        _ => {}
                    }
                    if cell.attrs & STRIKE != 0 {
                        let mid = (top + font_height * 0.55).round();
                        push_quad(&mut self.bg_vertices, win, (left, mid, right, mid + th), rgb(fg), 0, 0);
                    }
                }

                if !terminal.hide_cursor && terminal.is_cursor(x, y) {
                    let shape = match terminal.cursor_style {
                        CursorStyle::Block => rect,
                        CursorStyle::Underline => (left, bottom - 2.0, right, bottom),
                        CursorStyle::Bar => (left, top, left + 2.0, bottom),
                    };
                    cursor_rect = Some(shape);
                    if is_cursor && terminal.cursor_style != CursorStyle::Block {
                        push_quad(&mut self.bg_vertices, win, shape, rgb(cursor_color), 0, 0);
                    }
                }
            }
        }

        self.animating = animating;
        match cursor_rect.filter(|_| ui.cursor_trail) {
            None => self.trail = None,
            Some((l, t, r, b)) => {
                let target = [[l, t], [r, t], [r, b], [l, b]];
                let now = Instant::now();
                let tr = self.trail.get_or_insert(Trail { corners: target, at: now });
                // Capped so the first step after an idle spell doesn't finish the trail at once.
                let dt = (now - tr.at).as_secs_f32().min(1.0 / 30.0);
                tr.at = now;
                let center = |c: &[[f32; 2]; 4]| [(c[0][0] + c[2][0]) / 2.0, (c[0][1] + c[2][1]) / 2.0];
                let (tc, cc) = (center(&target), center(&tr.corners));
                let dir = [tc[0] - cc[0], tc[1] - cc[1]];
                for (c, t) in tr.corners.iter_mut().zip(target) {
                    // Corners facing the jump race ahead, the rear ones lag: that stretch is the trail.
                    let lead = (t[0] - tc[0]) * dir[0] + (t[1] - tc[1]) * dir[1] >= 0.0;
                    let k = 1.0 - (-dt / if lead { 0.02 } else { 0.08 }).exp();
                    for i in 0..2 {
                        c[i] += (t[i] - c[i]) * k;
                        if (t[i] - c[i]).abs() < 0.5 {
                            c[i] = t[i];
                        }
                    }
                }
                if tr.corners != target {
                    push_poly(&mut self.bg_vertices, win, tr.corners, rgb(cursor_color), 0.55);
                    self.animating = true;
                }
            }
        }

        // Everything up to here is clipped to the terminal area when drawn.
        let view_end = self.bg_vertices.len() as u32;
        if tab_inset > 0.0 {
            push_quad(&mut self.bg_vertices, win, (0.0, 0.0, win_w, tab_inset), rgb(colors.semantic_output), 0, 1);
            push_quad(&mut self.bg_vertices, win, (0.0, tab_inset - 2.0, win_w, tab_inset), rgb(colors.accent), 0, 1);
            for (i, &(x0, x1)) in self.tab_spans.iter().enumerate() {
                let fill = if i == chrome.active_tab { colors.accent } else { colors.semantic_prompt };
                push_quad(&mut self.bg_vertices, win, (x0, 2.0, x1, tab_h), rgb(fill), 0, 1);
            }
        }
        for (text, x, y, color) in &labels {
            for (j, c) in text.chars().enumerate() {
                if let Some(buffer) = self.glyph_cache.get(&(c, false, false)) {
                    text_areas.push(TextArea {
                        buffer,
                        left: (x + j as f32 * font_width).round(),
                        top: y.round(),
                        scale: 1.0,
                        bounds: TextBounds { left: 0, top: 0, right: win_w as i32, bottom: win_h as i32 },
                        default_color: Color::rgb(color[0], color[1], color[2]),
                        custom_glyphs: &[],
                    });
                }
            }
        }

        if let Some((l, t, r, b)) = panel_box {
            push_box(&mut self.bg_vertices, win, (l, t, r, b), style, rgb(colors.semantic_output), rgb(colors.accent), false);
            push_stripe(&mut self.bg_vertices, win, (l, t, r, b), style, rgb(colors.accent));
            for &(i, rect) in &gauges {
                let row = &chrome.panel.rows[i];
                push_gauge(&mut self.bg_vertices, win, rect, self.config_state.panel.style, &row.samples,
                    rgb(if row.alert { colors.error } else { colors.accent }), rgb(colors.semantic_prompt));
            }
            if let Some((_, buffer)) = &self.logo {
                text_areas.push(TextArea {
                    buffer,
                    left: (l + font_width).round(),
                    top: (t + font_height * 0.5).round(),
                    scale: 1.0,
                    bounds: TextBounds { left: l as i32, top: t as i32, right: r as i32, bottom: b as i32 },
                    default_color: Color::rgb(colors.accent[0], colors.accent[1], colors.accent[2]),
                    custom_glyphs: &[],
                });
            }
        }

        // Menu quads/text get their own draw + text pass so they cover the terminal text.
        let menu_start = self.bg_vertices.len() as u32;
        let mut menu_areas = Vec::new();
        for ((l, t, r, b), _, _, text) in &self.block_buttons {
            push_quad(&mut self.bg_vertices, win, (*l - 1.0, *t - 1.0, *r + 1.0, *b + 1.0), rgb(colors.accent), 0, 1);
            push_quad(&mut self.bg_vertices, win, (*l, *t, *r, *b), rgb(colors.semantic_output), 0, 1);
            for (j, c) in text.chars().enumerate() {
                if let Some(buffer) = self.glyph_cache.get(&(c, false, false)) {
                    menu_areas.push(TextArea {
                        buffer,
                        left: (l + (j + 1) as f32 * font_width).round(),
                        top: *t,
                        scale: 1.0,
                        bounds: TextBounds { left: 0, top: 0, right: win_w as i32, bottom: win_h as i32 },
                        default_color: Color::rgb(colors.foreground[0], colors.foreground[1], colors.foreground[2]),
                        custom_glyphs: &[],
                    });
                }
            }
        }
        for &(row, col, label) in chrome.hints {
            let (Some(&top), Some(&(x0, _))) = (self.row_tops.get(row), col_bounds.get(col)) else { continue };
            if top < inset || top + font_height > view_b {
                continue;
            }
            let w = label.chars().count() as f32 * font_width;
            push_quad(&mut self.bg_vertices, win, (x0, top, x0 + w, top + font_height), rgb(colors.accent), 0, 1);
            for (j, c) in label.chars().enumerate() {
                if let Some(buffer) = self.glyph_cache.get(&(c, false, false)) {
                    menu_areas.push(TextArea {
                        buffer,
                        left: (x0 + j as f32 * font_width).round(),
                        top: top.round(),
                        scale: 1.0,
                        bounds: TextBounds { left: 0, top: 0, right: win_w as i32, bottom: win_h as i32 },
                        default_color: Color::rgb(default_bg[0], default_bg[1], default_bg[2]),
                        custom_glyphs: &[],
                    });
                }
            }
        }

        if let Some(text) = &sticky {
            let h = (font_height * 1.3).round();
            push_quad(&mut self.bg_vertices, win, (left, inset, right, inset + h), rgb(colors.semantic_prompt), 0, 1);
            push_quad(&mut self.bg_vertices, win, (left, inset + h - 1.0, right, inset + h), rgb(colors.accent), 0, 1);
            let top = (inset + (h - font_height) / 2.0).round();
            for (j, c) in text.chars().enumerate() {
                if let Some(buffer) = self.glyph_cache.get(&(c, false, false)) {
                    menu_areas.push(TextArea {
                        buffer,
                        left: (left + (j + 1) as f32 * font_width).round(),
                        top,
                        scale: 1.0,
                        bounds: TextBounds { left: 0, top: 0, right: win_w as i32, bottom: win_h as i32 },
                        default_color: Color::rgb(colors.foreground[0], colors.foreground[1], colors.foreground[2]),
                        custom_glyphs: &[],
                    });
                }
            }
        }

        self.menu_box = None;
        if let Some(MenuView { title, hint, lines, selected, swatches, anchor }) = &chrome.menu {
            let selected = *selected;
            let width_chars = lines.iter().map(String::as_str).chain([title.as_str(), *hint]).map(|l| l.chars().count()).max().unwrap_or(0) + 4;
            let (box_w, box_h) = (width_chars as f32 * font_width, (lines.len() + 4) as f32 * font_height);
            // A popup opens at the click but is pushed back inside the window near the edges.
            let (bx, by) = match anchor {
                Some((x, y)) => (x.min(win_w - box_w - SHADOW_PAD).max(SHADOW_PAD).round(), y.min(win_h - box_h - SHADOW_PAD).max(SHADOW_PAD).round()),
                None => (((win_w - box_w) / 2.0).round(), ((win_h - box_h) / 2.0).round()),
            };
            self.menu_box = Some((bx, by, box_w, lines.len()));
            push_box(&mut self.bg_vertices, win, (bx, by, bx + box_w, by + box_h), style, rgb(colors.semantic_prompt), rgb(colors.accent), true);
            push_quad(&mut self.bg_vertices, win, (bx + 1.0, by + 1.0, bx + box_w - 1.0, by + font_height * 1.5), rgb(colors.accent), 11, radius.saturating_sub(1) << 8 | 3);
            let sel_top = by + (selected + 2) as f32 * font_height;
            push_quad(&mut self.bg_vertices, win, (bx + font_width, sel_top, bx + box_w - font_width, sel_top + font_height), rgb(colors.foreground), 0, 1);
            for (i, &c) in swatches.iter().enumerate() {
                let (l, t) = ((bx + (SWATCH_COL + 2) as f32 * font_width).round(), (by + (i + 2) as f32 * font_height + 2.0).round());
                let (r, b) = ((l + 4.0 * font_width).round(), (t + font_height - 4.0).round());
                // Framed so a swatch matching the menu fill (e.g. the background) still shows.
                let frame = if i == selected { default_bg } else { colors.foreground };
                push_quad(&mut self.bg_vertices, win, (l - 1.0, t - 1.0, r + 1.0, b + 1.0), rgb(frame), 0, 1);
                push_quad(&mut self.bg_vertices, win, (l, t, r, b), rgb(c), 0, 1);
            }

            let rows_text = std::iter::once((title.as_str(), 0.25, default_bg))
                .chain(lines.iter().enumerate().map(|(i, l)| {
                    (l.as_str(), (i + 2) as f32, if i == selected { default_bg } else { colors.foreground })
                }))
                .chain(std::iter::once((*hint, (lines.len() + 2) as f32 + 0.75, colors.accent)));
            for (text, row, fg) in rows_text {
                for (j, c) in text.chars().enumerate() {
                    if let Some(buffer) = self.glyph_cache.get(&(c, false, false)) {
                        menu_areas.push(TextArea {
                            buffer,
                            left: (bx + (j + 2) as f32 * font_width).round(),
                            top: (by + row * font_height).round(),
                            scale: 1.0,
                            bounds: TextBounds { left: 0, top: 0, right: win_w as i32, bottom: win_h as i32 },
                            default_color: Color::rgb(fg[0], fg[1], fg[2]),
                            custom_glyphs: &[],
                        });
                    }
                }
            }
        }

        if let Some(text) = &search_bar {
            let (box_w, box_h) = ((text.chars().count() + 2) as f32 * font_width, (font_height * 1.5).round());
            let (bx, by) = ((view.2 - box_w - 16.0).round(), (view_b - box_h - 12.0).round());
            push_box(&mut self.bg_vertices, win, (bx, by, bx + box_w, by + box_h), style, rgb(colors.semantic_output), rgb(colors.accent), true);
            push_quad(&mut self.bg_vertices, win, (bx + radius as f32, by, bx + box_w - radius as f32, by + 2.0), rgb(colors.accent), 0, 1);
            let top = (by + (box_h - font_height) / 2.0).round();
            for (j, c) in text.chars().enumerate() {
                if let Some(buffer) = self.glyph_cache.get(&(c, false, false)) {
                    menu_areas.push(TextArea {
                        buffer,
                        left: (bx + (j + 1) as f32 * font_width).round(),
                        top,
                        scale: 1.0,
                        bounds: TextBounds { left: 0, top: 0, right: win_w as i32, bottom: win_h as i32 },
                        default_color: Color::rgb(colors.foreground[0], colors.foreground[1], colors.foreground[2]),
                        custom_glyphs: &[],
                    });
                }
            }
        }

        // CRT overlay goes last so scanlines and the rolling band sit on top of the text too.
        let overlay_start = self.bg_vertices.len() as u32;
        if ui.crt > 0.0 || ui.crt_roll {
            push_quad(&mut self.bg_vertices, win, (0.0, 0.0, win_w, win_h), rgb(colors.accent), 8, 0);
        }
        let overlay_end = self.bg_vertices.len() as u32;

        self.bg_buffer = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("BG Vertex Buffer"),
            contents: bytemuck::cast_slice(&self.bg_vertices),
            usage: wgpu::BufferUsages::VERTEX,
        }));

        // Upload what this frame shows; drop textures of images the terminal no longer has.
        // shortcut: the cache follows the active tab, so switching tabs re-uploads its images; key it per tab if that shows up.
        self.textures.retain(|k, _| terminal.gfx.images.values().any(|i| i.key == *k));
        img_quads.sort_by_key(|q| (q.0, q.1));
        let mut img_vertices = Vec::with_capacity(img_quads.len() * 6);
        // (texture key, vertex range, under text)
        let mut img_draws: Vec<(u64, std::ops::Range<u32>, bool)> = Vec::new();
        for &(z, id, rect, uv, _) in &img_quads {
            let img = &terminal.gfx.images[&id];
            if !self.textures.contains_key(&img.key) {
                let bg = self.upload_image(img.w, img.h, &img.rgba);
                self.textures.insert(img.key, bg);
            }
            let start = img_vertices.len() as u32;
            push_img_quad(&mut img_vertices, win, rect, uv);
            match img_draws.last_mut() {
                Some(d) if d.0 == img.key && d.2 == (z < 0) => d.1.end = start + 6,
                _ => img_draws.push((img.key, start..start + 6, z < 0)),
            }
        }
        let panel_start = img_vertices.len() as u32;
        for &(_, rect) in &panel_quads {
            push_img_quad(&mut img_vertices, win, rect, [0.0, 0.0, 1.0, 1.0]);
        }
        let img_clip = {
            let (l, r) = ((view.0 + MARGIN_LEFT) as u32, (col_bounds[cols - 1].1 as u32).min(self.size.width));
            let t = (inset as u32).min(self.size.height);
            (l.min(r), t, r.saturating_sub(l), (view_b as u32).min(self.size.height).saturating_sub(t))
        };
        let img_buf = (!img_vertices.is_empty()).then(|| self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Image Vertex Buffer"),
            contents: bytemuck::cast_slice(&img_vertices),
            usage: wgpu::BufferUsages::VERTEX,
        }));

        terminal.dirty = false;

        // A full glyph atlas (huge font + lots of CJK/emoji) must not take every open session down
        // with it: log, free what this frame doesn't use and draw without text until it fits.
        let text_ok = self.text_renderer
            .prepare(&self.device, &self.queue, &mut self.font_system, &mut self.text_atlas, &self.viewport, text_areas, &mut self.swash_cache)
            .and_then(|_| self.menu_text_renderer.prepare(&self.device, &self.queue, &mut self.font_system, &mut self.text_atlas, &self.viewport, menu_areas, &mut self.swash_cache));
        if let Err(e) = &text_ok {
            eprintln!("kterm: text prepare: {e}");
            self.text_atlas.trim();
        }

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
                            let opacity = ui.opacity as f64;
                            wgpu::Color {
                                r: (bg[0] as f64 / 255.0) * opacity,
                                g: (bg[1] as f64 / 255.0) * opacity,
                                b: (bg[2] as f64 / 255.0) * opacity,
                                a: opacity, 
                            }
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });

            let bg_buf = self.bg_buffer.as_ref().expect("bg buffer built above");
            render_pass.set_pipeline(&self.bg_pipeline);
            render_pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            render_pass.set_vertex_buffer(0, bg_buf.slice(..));
            let (vl, vt) = (view_l as u32, inset as u32);
            render_pass.set_scissor_rect(vl, vt, (view_r as u32).saturating_sub(vl), (view_b as u32).saturating_sub(vt));
            render_pass.draw(0..view_end, 0..1);
            render_pass.set_scissor_rect(0, 0, self.size.width, self.size.height);
            render_pass.draw(view_end..menu_start, 0..1);
            let draw_images = |pass: &mut wgpu::RenderPass, under: bool| {
                let Some(buf) = &img_buf else { return };
                pass.set_pipeline(&self.img_pipeline);
                pass.set_vertex_buffer(0, buf.slice(..));
                // Keep images inside the grid: off the tab bar, margins and past the last column.
                pass.set_scissor_rect(img_clip.0, img_clip.1, img_clip.2, img_clip.3);
                for (key, range, _) in img_draws.iter().filter(|d| d.2 == under) {
                    pass.set_bind_group(0, &self.textures[key], &[]);
                    pass.draw(range.clone(), 0..1);
                }
                pass.set_scissor_rect(0, 0, self.size.width, self.size.height);
            };
            draw_images(&mut render_pass, true);
            if text_ok.is_ok() {
                let _ = self.text_renderer.render(&self.text_atlas, &self.viewport, &mut render_pass);
            }
            draw_images(&mut render_pass, false);
            if let Some(buf) = img_buf.as_ref().filter(|_| !panel_quads.is_empty()) {
                render_pass.set_pipeline(&self.img_pipeline);
                render_pass.set_vertex_buffer(0, buf.slice(..));
                for (i, (slot, _)) in panel_quads.iter().enumerate() {
                    let start = panel_start + i as u32 * 6;
                    render_pass.set_bind_group(0, &self.panel_media[slot].2, &[]);
                    render_pass.draw(start..start + 6, 0..1);
                }
            }

            // glyphon switches pipelines, so rebind ours before each later quad range.
            render_pass.set_pipeline(&self.bg_pipeline);
            render_pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            render_pass.set_vertex_buffer(0, bg_buf.slice(..));
            render_pass.draw(menu_start..overlay_start, 0..1);
            if text_ok.is_ok() {
                let _ = self.menu_text_renderer.render(&self.text_atlas, &self.viewport, &mut render_pass);
            }

            render_pass.set_pipeline(&self.bg_pipeline);
            render_pass.set_bind_group(0, &self.uniform_bind_group, &[]);
            render_pass.set_vertex_buffer(0, bg_buf.slice(..));
            render_pass.draw(overlay_start..overlay_end, 0..1);
        }

        self.queue.submit(std::iter::once(encoder.finish()));
        // Wayland: holds the next RedrawRequested until the compositor wants a frame. Otherwise Fifo
        // blocks the UI thread (and PTY draining) while the window sits on a hidden workspace.
        self.window.pre_present_notify();
        output.present();
        self.text_atlas.trim();

        Ok(())
    }

    fn upload_image(&self, img_w: u32, img_h: u32, rgba: &[u8]) -> wgpu::BindGroup {
        // Past the GPU's texture limit, downsample (nearest) instead of failing to draw.
        let max = self.device.limits().max_texture_dimension_2d;
        let scale = (max as f32 / img_w.max(img_h) as f32).min(1.0);
        let (w, h) = (((img_w as f32 * scale) as u32).max(1), ((img_h as f32 * scale) as u32).max(1));
        let resized;
        let data = if scale < 1.0 {
            resized = (0..h).flat_map(|y| (0..w).map(move |x| (y, x))).flat_map(|(y, x)| {
                let (sx, sy) = ((x as f32 / scale) as u32, (y as f32 / scale) as u32);
                let i = ((sy.min(img_h - 1) * img_w + sx.min(img_w - 1)) * 4) as usize;
                rgba[i..i + 4].iter().copied()
            }).collect::<Vec<u8>>();
            &resized
        } else {
            rgba
        };
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Kitty Image"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // Unorm, not Srgb: the surface and glyphon blend raw sRGB values, so images must too.
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::ImageCopyTexture { texture: &tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            data,
            wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(4 * w), rows_per_image: Some(h) },
            size,
        );
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Kitty Image"),
            layout: &self.img_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.img_sampler) },
            ],
        })
    }

    pub fn set_panel_frame(&mut self, slot: usize, f: &Frame) {
        let texture = self.upload_image(f.w, f.h, &f.rgba);
        self.panel_media.insert(slot, (f.w as f32, f.h as f32, texture));
    }

    pub fn clear_panel(&mut self) {
        self.panel_media.clear();
    }

    /// Window pixels the panel takes from its side; None when hidden, also in windows where it
    /// would take over half the space from the shell.
    fn panel_size(&self) -> Option<f32> {
        let p = &self.config_state.panel;
        let (size, room) = match p.side {
            PanelSide::Left | PanelSide::Right => (PANEL_COLS as f32 * self.exact_font_width + 24.0, self.size.width as f32),
            PanelSide::Top | PanelSide::Bottom => (PANEL_ROWS * self.exact_font_height + 16.0, self.size.height as f32 - self.top_inset()),
        };
        (p.show && size * 2.0 <= room).then_some(size.round())
    }

    /// Area left for the terminal (left, top, right, bottom).
    fn view(&self) -> (f32, f32, f32, f32) {
        let (mut l, mut t, mut r, mut b) = (0.0, self.top_inset(), self.size.width as f32, self.size.height as f32);
        let size = self.panel_size().unwrap_or(0.0);
        match self.config_state.panel.side {
            PanelSide::Left => l += size,
            PanelSide::Top => t += size,
            PanelSide::Right => r -= size,
            PanelSide::Bottom => b -= size,
        }
        (l, t, r, b)
    }

    pub fn over_panel(&self, px: f64, py: f64) -> bool {
        let ((l, t, r, b), x, y) = (self.view(), px as f32, py as f32);
        self.panel_size().is_some() && y >= self.top_inset() && (x < l || x >= r || y < t || y >= b)
    }

    fn top_inset(&self) -> f32 {
        if self.tab_bar { (self.exact_font_height * 1.5).round() } else { 0.0 }
    }

    pub fn set_tab_bar(&mut self, visible: bool) {
        self.tab_bar = visible;
    }

    pub fn tab_at(&self, px: f64, py: f64) -> Option<usize> {
        if py as f32 >= self.top_inset() {
            return None;
        }
        self.tab_spans.iter().position(|&(a, b)| (a..b).contains(&(px as f32)))
    }

    pub fn block_button_at(&self, px: f64, py: f64) -> Option<(u32, &'static str)> {
        let (x, y) = (px as f32, py as f32);
        self.block_buttons.iter().find(|((l, t, r, b), ..)| (*l..*r).contains(&x) && (*t..*b).contains(&y)).map(|b| (b.1, b.2))
    }

    /// Line of the open menu under a window pixel.
    pub fn menu_row_at(&self, px: f64, py: f64) -> Option<usize> {
        let (bx, by, w, n) = self.menu_box?;
        let i = ((py as f32 - by) / self.exact_font_height).floor() - 2.0;
        ((bx..bx + w).contains(&(px as f32)) && i >= 0.0 && (i as usize) < n).then_some(i as usize)
    }

    /// Grid that fits the window inside the margins; clamped so the parser never sees 0 cols/rows.
    pub fn grid_size(&self) -> (usize, usize) {
        let (l, t, r, b) = self.view();
        let cols = ((r - l - 2.0 * MARGIN_LEFT) / self.exact_font_width).floor();
        let rows = ((b - t - 2.0 * MARGIN_TOP) / self.exact_font_height).floor();
        (cols.max(2.0) as usize, rows.max(2.0) as usize)
    }

    /// Maps a window pixel to the (row, col) display cell, using the last frame's layout.
    /// Pixels of the cell grid, not the window: image tools derive the cell size from them.
    pub fn pty_size(&self) -> portable_pty::PtySize {
        let (cols, rows) = self.grid_size();
        portable_pty::PtySize {
            cols: cols as u16,
            rows: rows as u16,
            pixel_width: (cols as f32 * self.exact_font_width) as u16,
            pixel_height: (rows as f32 * self.exact_font_height) as u16,
        }
    }

    pub fn cell_at(&self, px: f64, py: f64) -> (usize, usize) {
        let col = ((px as f32 - self.view().0 - MARGIN_LEFT) / self.exact_font_width).max(0.0) as usize;
        let row = self.row_tops.partition_point(|&t| t <= py as f32).saturating_sub(1);
        (row, col)
    }

    fn parse_procedural_glyph(u: u32) -> Option<(u32, u32)> {
        if (0xE0B0..=0xE0B3).contains(&u) {
            return Some((4, u - 0xE0B0));
        }

        if (0x2500..=0x257F).contains(&u) {
            let pack = |u: u32, d: u32, l: u32, r: u32| -> u32 { (u & 7) | ((d & 7) << 8) | ((l & 7) << 16) | ((r & 7) << 24) };
            let (mode, data) = match u {
                //straight lines & dashed
                0x2500 => (3, pack(0, 0, 1, 1)), 0x2501 => (3, pack(0, 0, 2, 2)),
                0x2502 => (3, pack(1, 1, 0, 0)), 0x2503 => (3, pack(2, 2, 0, 0)),
                0x2504 | 0x2508 => (3, pack(0, 0, 5, 5)),
                0x2505 | 0x2509 => (3, pack(0, 0, 6, 6)),
                0x2506 | 0x250A => (3, pack(5, 5, 0, 0)),
                0x2507 | 0x250B => (3, pack(6, 6, 0, 0)),
                //corners light / heavy
                0x250C => (3, pack(0, 1, 0, 1)), 0x2510 => (3, pack(0, 1, 1, 0)),
                0x2514 => (3, pack(1, 0, 0, 1)), 0x2518 => (3, pack(1, 0, 1, 0)),
                0x250F => (3, pack(0, 2, 0, 2)), 0x2513 => (3, pack(0, 2, 2, 0)),
                0x2517 => (3, pack(2, 0, 0, 2)), 0x251B => (3, pack(2, 0, 2, 0)),
            
                //junctions jight / heavy
                0x251C => (3, pack(1, 1, 0, 1)), 0x2524 => (3, pack(1, 1, 1, 0)),
                0x252C => (3, pack(0, 1, 1, 1)), 0x2534 => (3, pack(1, 0, 1, 1)),
                0x253C => (3, pack(1, 1, 1, 1)), 0x254B => (3, pack(2, 2, 2, 2)),

                //double and mixed lines
                0x2550 => (3, pack(0, 0, 3, 3)), 0x2551 => (3, pack(3, 3, 0, 0)),
                0x2552 => (3, pack(0, 1, 0, 3)), 0x2553 => (3, pack(0, 3, 0, 1)),
                0x2554 => (3, pack(0, 3, 0, 3)), 0x2555 => (3, pack(0, 1, 3, 0)),
                0x2556 => (3, pack(0, 3, 1, 0)), 0x2557 => (3, pack(0, 3, 3, 0)),
                0x2558 => (3, pack(1, 0, 0, 3)), 0x2559 => (3, pack(3, 0, 0, 1)),
                0x255A => (3, pack(3, 0, 0, 3)), 0x255B => (3, pack(1, 0, 3, 0)),
                0x255C => (3, pack(3, 0, 1, 0)), 0x255D => (3, pack(3, 0, 3, 0)),
                0x255E => (3, pack(1, 1, 0, 3)), 0x255F => (3, pack(3, 3, 0, 1)),
                0x2560 => (3, pack(3, 3, 0, 3)), 0x2561 => (3, pack(1, 1, 3, 0)),
                0x2562 => (3, pack(3, 3, 1, 0)), 0x2563 => (3, pack(3, 3, 3, 0)),
                0x2564 => (3, pack(0, 1, 3, 3)), 0x2565 => (3, pack(0, 3, 1, 1)),
                0x2566 => (3, pack(0, 3, 3, 3)), 0x2567 => (3, pack(1, 0, 3, 3)),
                0x2568 => (3, pack(3, 0, 1, 1)), 0x2569 => (3, pack(3, 0, 3, 3)),
                0x256A => (3, pack(1, 1, 3, 3)), 0x256B => (3, pack(3, 3, 1, 1)),
                0x256C => (3, pack(3, 3, 3, 3)),

                //rounded corners 
                0x256D => (6, 0), 0x256E => (6, 1),
                0x256F => (6, 2), 0x2570 => (6, 3),

                //diagonals
                0x2571 => (7, 1), 0x2572 => (7, 2), 0x2573 => (7, 3),

                _ => (3, pack(1, 1, 1, 1)),
            };
            return Some((mode, data));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_elements_fill_exact_rects() {
        let mut v = Vec::new();
        let ys = |v: &[BgVertex]| v.iter().map(|q| q.position[1]).fold((f32::MAX, f32::MIN), |(a, b), y| (a.min(y), b.max(y)));
        // Window 100x100, cell (0,0)-(10,20): ▀ must cover exactly the top 10px.
        assert!(push_block(&mut v, (100.0, 100.0), (0.0, 0.0, 10.0, 20.0), '▀', [255; 3], [0; 3]));
        assert_eq!(ys(&v), (0.8, 1.0));
        v.clear();
        assert!(push_block(&mut v, (100.0, 100.0), (0.0, 0.0, 10.0, 20.0), '▙', [255; 3], [0; 3]));
        assert_eq!(v.len(), 18);
        assert!(!push_block(&mut v, (100.0, 100.0), (0.0, 0.0, 10.0, 20.0), 'a', [255; 3], [0; 3]));
    }

    #[test]
    fn dim_text_gets_lifted() {
        // zsh-autosuggestions gray on the Fósforo prompt tint.
        let (fg, bg) = ([0x56, 0x63, 0x6f], [16, 42, 22]);
        assert!(contrast(fg, bg) < 3.0);
        let lifted = ensure_contrast(fg, bg, 3.0);
        assert!(contrast(lifted, bg) >= 3.0 && lifted[2] > lifted[0]);
    }
}
