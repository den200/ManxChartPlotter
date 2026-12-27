//! WGPU render state and chart rendering pipeline.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Instant;
use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;
use winit::window::Window;

use super::camera::Camera;
use super::colors::{Color, OCEAN_BACKGROUND};
use super::line_vertices::build_line_vertices_multi_indexed;
use super::s52_styles::{COASTLINE_STYLE, CONTOUR_STYLE, style_for_key};
use super::symbols::SymbolRenderer;
use super::patterns::PatternRenderer;
use super::label::LabelRenderer;
use super::text::TextRenderer;
use super::debug_render_mode;
use crate::cache::CachedDecryptor;
use crate::decrypt::KeyStore;
use crate::core::{Eye, OpenedCharts};
use crate::render::ui::UiAction;
use crate::s52::{S52Engine, LineStyleKey};
use crate::senc::{ChartData, ChartCatalog, features_to_instances, soundings_to_instances};
use crate::tiles::{TileId, visible_tiles, zoom_from_camera_raw};
use crate::tiles::cache::{TileGpuCache, TileCacheKey, LineBatchGpu};

/// Vertex with position, color index, and display priority
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct Vertex {
    pub position: [f32; 2],
    pub color_index: u32,
    pub disp_prio: u32,
    /// Darkening applied to the palette colour, 0..1 — see `AreaVertex::shade`.
    pub shade: f32,
}

impl Vertex {
    const ATTRIBS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x2,
        1 => Uint32,
        2 => Uint32,
        3 => Float32,
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }
}

/// Camera uniforms for one draw origin (96 bytes).
///
/// The uniform buffer holds an array of these, one per *slot*, each at a
/// `min_uniform_buffer_offset_alignment` stride, bound with a dynamic offset
/// (wgpu ref notes §3, "Dynamic Bindings vs. Separate Bindings"). Every tile
/// is drawn with its own slot, whose `view_proj` maps positions relative to
/// the tile's centre — see `Camera::view_projection_relative` for why.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct Uniforms {
    /// View-projection for positions relative to this slot's origin.
    pub view_proj: [[f32; 4]; 4],
    /// View size in pixels [width, height]
    pub view_size: [f32; 2],
    /// Pixels per meter at current zoom
    pub pixels_per_meter: f32,
    /// Physical pixels per logical point (the display's scale factor).
    /// Symbols and area patterns are sized in pixels, so without it they
    /// were twice their S-52 size on a standard-density screen relative to
    /// the lines and text, which already scale with the display.
    pub px_per_point: f32,
    /// This slot's origin minus the frame's pattern anchor (the camera), in
    /// metres. Area patterns are anchored to the world grid through it.
    pub anchor_offset: [f32; 2],
    /// The camera's rotation (the true bearing up the screen), in radians.
    /// A symbol or sector drawn at a true bearing subtracts it.
    pub view_rotation: f32,
    pub _pad: f32,
}

/// Camera slots in the uniform buffer. The first few are fixed; tiles follow.
///
/// 2048 slots at a 256-byte stride is 512 KiB — small next to one tile's
/// vertices, and several times the largest draw list a tilted view makes.
pub const CAMERA_SLOTS: usize = 2048;
/// Line styles one frame can draw: one uniform slot each.
const LINE_STYLE_SLOTS: usize = 512;
/// Slot for data still in global Mercator (the single-chart debug path).
pub const SLOT_GLOBAL: usize = 0;
/// Slot for the globally decluttered soundings and labels.
pub const SLOT_TEXT: usize = 1;
/// Slot for own ship and AIS targets.
pub const SLOT_MARINER: usize = 2;
/// First tile slot; entry `i` of the tile draw list uses `SLOT_FIRST_TILE + i`.
pub const SLOT_FIRST_TILE: usize = 3;

/// Bind group layout entry for the camera slot: a uniform bound with a
/// dynamic offset, one `Uniforms` wide.
pub fn camera_layout_entry(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<Uniforms>() as u64),
        },
        count: None,
    }
}

/// The binding for [`camera_layout_entry`]: one slot's worth of the buffer,
/// moved along it by the dynamic offset.
pub fn camera_binding(buffer: &wgpu::Buffer) -> wgpu::BindingResource<'_> {
    wgpu::BindingResource::Buffer(wgpu::BufferBinding {
        buffer,
        offset: 0,
        size: std::num::NonZeroU64::new(std::mem::size_of::<Uniforms>() as u64),
    })
}

/// Line vertex with adjacency data for shader-based polyline rendering.
/// 32 bytes per vertex (3×vec2 + 2×f32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct LineVertex {
    /// Previous point in polyline (SM meters)
    pub prev: [f32; 2],
    /// Current point in polyline (SM meters)
    pub curr: [f32; 2],
    /// Next point in polyline (SM meters)
    pub next: [f32; 2],
    /// Side: +1.0 or -1.0 for left/right expansion
    pub side: f32,
    /// Cumulative arc length from start of polyline (SM meters)
    pub arc_len: f32,
}

impl LineVertex {
    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<LineVertex>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                // prev: [f32; 2] at offset 0
                wgpu::VertexAttribute {
                    offset: 0,
                    shader_location: 0,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // curr: [f32; 2] at offset 8
                wgpu::VertexAttribute {
                    offset: 8,
                    shader_location: 1,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // next: [f32; 2] at offset 16
                wgpu::VertexAttribute {
                    offset: 16,
                    shader_location: 2,
                    format: wgpu::VertexFormat::Float32x2,
                },
                // side: f32 at offset 24
                wgpu::VertexAttribute {
                    offset: 24,
                    shader_location: 3,
                    format: wgpu::VertexFormat::Float32,
                },
                // arc_len: f32 at offset 28
                wgpu::VertexAttribute {
                    offset: 28,
                    shader_location: 4,
                    format: wgpu::VertexFormat::Float32,
                },
            ],
        }
    }
}

/// Per-style uniforms for the line shader (48 bytes).
///
/// The camera comes from the per-draw camera slot, so nothing here changes
/// when the view moves.
#[repr(C)]
#[derive(Copy, Clone, Debug, Pod, Zeroable)]
pub struct LineUniforms {
    /// Line width in screen pixels
    pub line_width_px: f32,
    /// Miter limit (bevel fallback when exceeded)
    pub join_limit: f32,
    /// Line color index in palette
    pub color_index: u32,
    /// Dash ON length in pixels
    pub dash_on_px: f32,
    /// Dash OFF length in pixels
    pub dash_off_px: f32,
    /// Display priority for depth sorting
    pub disp_prio: f32,
    /// Dot on length in screen pixels (>0 for DASD dash-dot pattern)
    pub dot_on_px: f32,
    /// LC() symbol repeat distance in pixels; 0 for an ordinary line. When
    /// set, the stroke is a ribbon `line_width_px` wide and the symbol's
    /// segments are drawn in it (see `render::lc_pattern`).
    pub lc_advance_px: f32,
    /// First segment of the LC() symbol in the segment buffer.
    pub lc_first: u32,
    /// Number of segments of the LC() symbol.
    pub lc_count: u32,
    /// How far before / after its place on the line the LC() symbol reaches,
    /// pixels.
    pub lc_x_range_px: [f32; 2],
}

/// Line style configuration for a batch of lines.
#[derive(Clone, Copy, Debug)]
pub struct LineStyle {
    /// Line color RGBA (legacy fallback)
    pub color: Color,
    /// Color index in the S-52 palette
    pub color_index: u32,
    /// Line width in screen pixels
    pub width_px: f32,
    /// Dash on length in screen pixels (0.0 = solid)
    pub dash_on_px: f32,
    /// Dash off (gap) length in screen pixels (0.0 = solid)
    pub dash_off_px: f32,
    /// Dot on length in screen pixels (>0 for DASD dash-dot pattern)
    pub dot_on_px: f32,
}

impl LineStyle {
    /// Create a solid line style
    pub const fn solid(color: Color, width_px: f32) -> Self {
        Self {
            color,
            color_index: 0,
            width_px,
            dash_on_px: 0.0,
            dash_off_px: 0.0,
            dot_on_px: 0.0,
        }
    }

    /// Create a dashed line style with 6px dash, 6px gap
    pub const fn dashed(color: Color, width_px: f32) -> Self {
        Self {
            color,
            color_index: 0,
            width_px,
            dash_on_px: 6.0,
            dash_off_px: 6.0,
            dot_on_px: 0.0,
        }
    }
}

/// A batch of lines with shared style and vertex/index buffers.
pub struct LineBatch {
    /// Style configuration for this batch
    pub style: LineStyle,
    /// GPU vertex buffer
    pub vertex_buffer: wgpu::Buffer,
    /// GPU index buffer (uses primitive restart)
    pub index_buffer: wgpu::Buffer,
    /// Number of indices in the buffer
    pub index_count: u32,
    /// Number of vertices in the buffer
    pub vertex_count: u32,
}

/// The nearest ancestor of `tile` that is already built, if any.
///
/// Walks up the pyramid at most four levels: beyond a 16x magnification a
/// coarser tile tells you nothing useful and it is better to show the clear
/// colour than a smear. Drawn through a scissor rectangle covering the missing
/// tile, this is what stops a zoom change from blanking the map — the old level
/// stands in, coarser, until the new one arrives.
fn nearest_resident_ancestor(tile: TileId, resident: impl Fn(TileId) -> bool) -> Option<TileId> {
    let mut ancestor = tile;
    for _ in 0..4 {
        if ancestor.z == 0 {
            return None;
        }
        ancestor = TileId {
            z: ancestor.z - 1,
            x: ancestor.x / 2,
            y: ancestor.y / 2,
        };
        if resident(ancestor) {
            return Some(ancestor);
        }
    }
    None
}

/// The multisampled colour target the main pass draws into.
fn create_msaa_view(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("MSAA Colour Target"),
            size: wgpu::Extent3d {
                width: width.max(1),
                height: height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: super::msaa_samples(),
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&wgpu::TextureViewDescriptor::default())
}

pub struct RenderState {
    /// All of Manx that is not this screen.
    pub core: crate::core::Core,
    pub window: Arc<Window>,
    /// Kept to make a new surface: Android destroys the window's surface
    /// whenever the app goes to the background.
    instance: wgpu::Instance,
    pub surface: wgpu::Surface<'static>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub config: wgpu::SurfaceConfiguration,
    pub size: winit::dpi::PhysicalSize<u32>,

    // HiDPI scaling
    /// Display scale factor (1.0 for standard, 2.0 for Retina, etc.)
    pub scale_factor: f32,
    /// Effective pixels per millimeter (4.0 * scale_factor for 96 DPI base)
    pub effective_ppmm: f32,

    // Pipeline
    pub pipeline: wgpu::RenderPipeline,
    /// Camera slots (see [`Uniforms`]), bound with a dynamic offset.
    pub uniform_buffer: wgpu::Buffer,
    /// Stride between camera slots in `uniform_buffer`.
    camera_slot_align: u32,
    /// World origin the global text buffers (soundings, labels) are relative to.
    text_origin: glam::DVec2,
    /// World origin the mariner symbol instances are relative to.
    mariner_origin: glam::DVec2,
    pub uniform_bind_group: wgpu::BindGroup,
    /// Palette color buffer for indexed area colors (Day/Dusk/Night switching)
    pub palette_buffer: wgpu::Buffer,
    pub uniform_bind_group_layout: wgpu::BindGroupLayout,

    // Depth buffer for layer priority
    pub depth_texture: wgpu::Texture,
    /// Multisampled colour target; resolved into the surface each frame.
    msaa_view: wgpu::TextureView,
    pub depth_view: wgpu::TextureView,

    // Geometry
    pub vertex_buffer: Option<wgpu::Buffer>,
    pub vertex_count: u32,

    // Camera
    pub camera: Camera,

    // Symbol rendering
    pub symbol_renderer: Option<SymbolRenderer>,
    pub symbol_camera_bind_group: Option<wgpu::BindGroup>,

    // Pattern fill rendering (area patterns)
    pub pattern_renderer: Option<PatternRenderer>,
    /// The colour table in use, so a re-apply does not re-upload it.
    palette_name: Option<String>,
    /// Bumped with every change of mariner settings; tiles built under an
    /// older one are discarded on arrival.
    settings_generation: u64,
    /// What the frame is cleared to: deep water in the active palette, so
    /// the sea beyond the charts (and a tile still loading) dims with the
    /// rest of the chart at night instead of flashing day blue.
    clear_colour: Color,
    pub pattern_camera_bind_group: Option<wgpu::BindGroup>,

    // Text/sounding rendering
    pub text_renderer: Option<TextRenderer>,
    pub text_camera_bind_group: Option<wgpu::BindGroup>,

    // Label rendering (text atlas)
    pub label_renderer: Option<LabelRenderer>,
    /// egui. Optional only so a headless capture can run without it.
    ui: Option<crate::render::ui::Ui>,
    /// The camera is tracking the boat, so the catalogue clamp must not drag
    /// it back to the middle of the charts.
    following: bool,
    /// S-52 mariner symbols — own ship and AIS — rebuilt whenever the boats
    /// move, which is why they need an instance buffer of their own rather
    /// than sharing the tiles'.
    mariner_buffer: Option<wgpu::Buffer>,
    mariner_count: u32,
    mariner_symbols: Option<crate::render::mariner::MarinerSymbols>,
    /// The world position the bubble is pinned to, so it tracks the object as
    /// the chart pans rather than sitting still on the glass.
    pick_anchor: Option<[f64; 2]>,
    /// The place looked up by name that the card is about.
    pick_name: Option<String>,
    /// The note that was tapped.
    pick_note: Option<uuid::Uuid>,
    /// The route as it was before each edit made on the chart, newest
    /// last: what Undo steps back through.
    /// The interface size in force this frame ([`crate::render::ui::UiSize::factor`]).
    ui_zoom: f32,
    pick_objects: Vec<crate::pick::PickedObject>,
    pick_unread: bool,
    /// The query the open bubble is answering.
    pick_shown: u64,
    /// Sequence number of a query the worker has not answered yet.
    ///
    /// Until it comes back there is nothing to show, and the event loop has to
    /// keep waking or the answer sits in the channel until the next input —
    /// which is what made the first click report an empty result and the second
    /// one reveal it.
    pick_pending: Option<u64>,

    pub label_camera_bind_group: Option<wgpu::BindGroup>,

    // Stencil-write pipeline for coverage masking (background chart suppression)

    // Background area pipeline (stencil test: pass when stencil==0)
    pub bg_pipeline: wgpu::RenderPipeline,

    // Line rendering (shader-based polylines with per-batch styling)
    pub line_pipeline: wgpu::RenderPipeline,
    // Background line pipeline (stencil test: pass when stencil==0)
    pub bg_line_pipeline: wgpu::RenderPipeline,
    /// Light sector arcs and legs, sized on screen.
    sector_renderer: super::sectors::SectorRenderer,
    /// LC() lines: instanced segments, drawn by the line shader's LC entry
    /// points with the line pipelines' bind groups.
    lc_pipeline: wgpu::RenderPipeline,
    /// LC() symbol segments in pixels, bound to the line shader.
    lc_segment_buffer: wgpu::Buffer,
    /// Where each LC() symbol sits in `lc_segment_buffer`, and its size.
    lc_symbols: Vec<super::lc_pattern::LcSymbolGpu>,
    /// The density `lc_segment_buffer` was laid out at.
    lc_atlas_ppmm: f32,
    pub line_bind_group_layout: wgpu::BindGroupLayout,
    pub line_uniform_buffer: wgpu::Buffer,
    pub line_bind_group: wgpu::BindGroup,
    /// Alignment for dynamic uniform buffer offsets (from device limits)
    pub line_uniform_align: u32,
    /// Line batches with different styles (coastlines, contours, etc.)
    pub line_batches: Vec<LineBatch>,

    // Global dynamic buffers for decluttered text/labels
    pub global_text_buffer: Option<wgpu::Buffer>,
    pub global_text_count: u32,
    pub global_label_buffer: Option<wgpu::Buffer>,
    pub global_label_count: u32,
    /// Sounding digit symbols, built from the globally decluttered soundings.
    global_sounding_buffer: Option<wgpu::Buffer>,
    global_sounding_count: u32,

    // Tile-based rendering (for multi-chart mode)
    /// GPU tile cache with LRU eviction
    tile_cache: TileGpuCache,
    /// Chart decryptor with disk cache — moved to worker in tile mode
    decryptor: Option<CachedDecryptor>,
    /// Background tile worker thread (tile mode only)
    tile_worker: Option<crate::tiles::worker::TileWorkerHandle>,
    /// Set of tile IDs currently requested from the worker (pending results)
    pending_tiles: std::collections::HashSet<TileId>,
    /// Completed tile results deferred from previous frame (upload budget exceeded)
    deferred_tile_results: Vec<crate::tiles::worker::TileResponse>,
    /// Persistent parsed chart cache (keyed by chart.id)
    chart_cache: HashMap<u64, ChartData>,
    /// Current style hash for cache invalidation
    style_hash: u64,
    /// Tile mode active flag
    tile_mode: bool,
    /// Cached visible tiles for current frame (computed once, used in draw)
    visible_tiles_cache: Vec<TileId>,
    /// Current zoom level with hysteresis (sticky — only changes when raw z drifts ≥0.6)
    current_z: u8,
    /// Fallback tiles from previous z-level (drawn while new tiles load after z-change)
    previous_visible_tiles: Vec<TileId>,
    /// What to draw for each visible tile, in order.
    ///
    /// Usually the tile itself. Where a tile is not yet built, the nearest
    /// ancestor that *is* — drawn through a scissor rectangle covering exactly
    /// the missing tile's area, so a coarser tile fills the hole without
    /// spilling over its neighbours. Without this the map goes to the clear
    /// colour on every zoom change and stays there until the whole level is
    /// built, which is seconds.
    tile_draw_list: Vec<(TileCacheKey, Option<[u32; 4]>)>,
    /// Style hash for previous z-level fallback tiles
    previous_style_hash: u64,
    /// S-52 presentation engine for display category filtering
    s52_engine: Option<S52Engine>,
    /// Dirty flag — set on camera move, tile upload, resize; cleared after render
    needs_redraw: bool,
    /// The chart is still turning towards the way up it was asked for, and
    /// wants frames until it gets there.
    chart_turning: bool,
    /// When the turn last advanced, so it runs at the same speed at any
    /// frame rate.
    chart_turn_at: Option<Instant>,
    /// Incremental key for visible-tile text layout inputs
    last_text_layout_key: u64,
    /// Cached unique visible line styles for the current visible tile set
    cached_visible_line_styles: Vec<LineStyleKey>,
    /// Key for cached visible line styles
    cached_visible_line_styles_key: u64,
    /// Key for the last uploaded line-uniform contents
    last_line_uniforms_key: u64,
    /// If set, the draw pass records what it issued (MANX_DUMP_DRAW).
    pub draw_log: Option<std::cell::RefCell<Vec<serde_json::Value>>>,
    /// If set, render() copies the next frame to this PNG path (MANX_SHOT headless capture)
    pending_capture: Option<String>,
}

/// Per-frame report of which visible tiles are resident, pending or known to
/// have no chart data. `MANX_TILE_DEBUG=1`.
fn tile_debug_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MANX_TILE_DEBUG")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(false)
    })
}

fn profile_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MANX_PROFILE")
            .map(|v| v != "0" && !v.is_empty())
            .unwrap_or(false)
    })
}

/// Frame rate, for `MANX_PROFILE=1`: every five seconds, how many frames
/// were drawn per second and how long the gaps between them were (median and
/// 95th percentile). Manx draws only when something changes, so this counts
/// real frames — hold the view still and it rightly falls to nothing; pan, or
/// run `MANX_STRESS=1`, to measure the renderer.
fn note_frame() {
    use std::cell::RefCell;
    thread_local! {
        static FRAMES: RefCell<(Option<Instant>, Instant, Vec<f32>)> =
            RefCell::new((None, Instant::now(), Vec::new()));
    }
    FRAMES.with(|f| {
        let (last, window, gaps) = &mut *f.borrow_mut();
        let now = Instant::now();
        if let Some(prev) = *last {
            gaps.push(now.duration_since(prev).as_secs_f32() * 1000.0);
        }
        *last = Some(now);
        let span = now.duration_since(*window).as_secs_f32();
        if span >= 5.0 && !gaps.is_empty() {
            gaps.sort_by(|a, b| a.total_cmp(b));
            let pct = |p: f32| gaps[((gaps.len() - 1) as f32 * p).round() as usize];
            log::info!(
                "profile.fps: {:.1} fps, frame gap p50 {:.1} ms p95 {:.1} ms ({} frames)",
                gaps.len() as f32 / span,
                pct(0.5),
                pct(0.95),
                gaps.len()
            );
            gaps.clear();
            *window = now;
        }
    });
}

/// A lattice of sample points that belongs to the sea rather than to the
/// screen.
///
/// The weather overlays used to step across the window from its own corner and
/// sample whatever water happened to lie under each point. That pins the
/// pattern to the glass: pan, and the chart slides beneath a field that does
/// not move; zoom, and it stays exactly as coarse as it was. A wind field has
/// to belong to the water, so the lattice is laid out in Mercator and then
/// projected, and every barb keeps its place on the sea as the chart moves.
///
/// The spacing is quantised to octaves of world distance. Derived straight
/// from the zoom it would be re-cut on every wheel click and the whole field
/// would crawl; rounded to the nearest power of two it holds still through a
/// factor of two of zoom and then doubles cleanly.
struct SampleGrid {
    /// Where each point landed on screen, logical points, row-major.
    screen: Vec<[f32; 2]>,
    /// Where each point is on the earth, in the same order.
    geo: Vec<(f64, f64)>,
    /// How many octaves up each point survives: 0 for a point only the
    /// finest lattice has, 1 for one the lattice twice as coarse also has,
    /// and so on (capped). Same order again.
    level: Vec<u8>,
    /// Screen distance between neighbours of the finest lattice, points.
    gap: f32,
    cols: usize,
    rows: usize,
}

impl SampleGrid {
    fn is_empty(&self) -> bool {
        self.cols == 0 || self.rows == 0
    }

    /// How visible point `k` should be when the marks are meant to stand
    /// about `spacing` points apart, 0..1.
    ///
    /// The lattice is octaves of world distance anchored to the world, so
    /// every coarser lattice is a subset of the finer one. A point of level
    /// `L` belongs to a lattice whose gap on screen is `gap·2^L`; it shows in
    /// full once that gap is comfortably wide and fades out as it closes.
    /// Zooming out, the in-between points fade away before the octave
    /// changes, and at the change the survivors are exactly the points that
    /// were showing — so the field thins smoothly instead of halving in one
    /// frame, which is what made the barbs jump on every other wheel click.
    fn fade(&self, k: usize, spacing: f32) -> f32 {
        let level = self.level.get(k).copied().unwrap_or(0) as i32;
        lod_fade(self.gap * 2f32.powi(level) / spacing.max(1.0))
    }
}

/// Visibility for a mark whose lattice is `x` times the wanted spacing
/// apart: nothing at half the spacing, all of it by about nine-tenths.
fn lod_fade(x: f32) -> f32 {
    let t = ((x - 0.55) / 0.35).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The bytes from one `size` to the next in a buffer bound with dynamic
/// offsets: room for it, and a multiple of the alignment the device asks of
/// an offset. Devices ask for anything from 16 to 256; a stride that is only
/// the larger of the two puts one slot on top of the next, or is refused.
fn stride(size: usize, alignment: u32) -> u32 {
    (size as u32).next_multiple_of(alignment)
}

fn slot_stride<T>(device: &wgpu::Device) -> u32 {
    stride(std::mem::size_of::<T>(), device.limits().min_uniform_buffer_offset_alignment)
}

impl RenderState {
    /// The part of the chart no panel covers, in logical points.
    fn chart_area(&self) -> egui::Rect {
        self.ui.as_ref().map_or(egui::Rect::NOTHING, |ui| ui.chart_area())
    }

    /// Lay a world-anchored lattice over `area`, about `spacing` points apart.
    fn sample_grid(&self, spacing: f32, area: egui::Rect) -> SampleGrid {
        sample_grid_for(&self.camera, self.points_scale(), spacing, area, Octave::Nearest)
    }

    /// The same lattice for marks that fade by [`SampleGrid::fade`]: one
    /// octave finer than [`Self::sample_grid`] would pick, so there are
    /// points to fade in.
    fn sample_grid_faded(&self, spacing: f32, area: egui::Rect) -> SampleGrid {
        sample_grid_for(&self.camera, self.points_scale(), spacing, area, Octave::Finer)
    }
}

/// How the wanted spacing is rounded to an octave of world distance.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Octave {
    /// To the nearest: every point drawn, the pattern jumps at each octave.
    Nearest,
    /// Down: the lattice is never coarser than asked, and the points past
    /// the spacing are faded rather than dropped.
    Finer,
}

/// The lattice, as arithmetic on a camera alone.
///
/// Split out from the renderer so it can be tested without a GPU — and the
/// thing worth testing is precisely the bug this replaced: pan the camera and
/// every sample must travel with the chart.
///
/// `area` is in logical points. The lattice is generous by one cell on every
/// side so a wash reaches the edges of the chart rather than stopping short of
/// them, and so a barb whose feathers cross the edge is still drawn.
fn sample_grid_for(
    camera: &Camera,
    scale_factor: f32,
    spacing: f32,
    area: egui::Rect,
    octave: Octave,
) -> SampleGrid {
    {
        let empty = SampleGrid {
            screen: Vec::new(),
            geo: Vec::new(),
            level: Vec::new(),
            gap: 0.0,
            cols: 0,
            rows: 0,
        };
        let ppp = scale_factor.max(0.01);
        if area.width() <= 0.0 || area.height() <= 0.0 {
            return empty;
        }
        // World units per logical point, and from that the world distance the
        // caller asked for, rounded to the nearest octave.
        let per_point = camera.zoom * ppp;
        let wanted = spacing * per_point;
        if !wanted.is_finite() || wanted <= 0.0 {
            return empty;
        }
        let exponent = match octave {
            Octave::Nearest => wanted.log2().round(),
            Octave::Finer => wanted.log2().floor(),
        };
        let step = 2f32.powf(exponent);
        if !step.is_finite() || step <= 0.0 {
            return empty;
        }

        // The world rectangle the visible area covers. Taken from the four
        // corners because a tilted camera does not map a screen rectangle to a
        // world one, and the bounding box of the corners is the honest
        // conservative answer.
        let (mut lo_x, mut lo_y) = (f64::INFINITY, f64::INFINITY);
        let (mut hi_x, mut hi_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
        for (x, y) in [
            (area.left(), area.top()),
            (area.right(), area.top()),
            (area.left(), area.bottom()),
            (area.right(), area.bottom()),
        ] {
            let w = camera.screen_to_world(x * ppp, y * ppp);
            lo_x = lo_x.min(w.x);
            hi_x = hi_x.max(w.x);
            lo_y = lo_y.min(w.y);
            hi_y = hi_y.max(w.y);
        }
        if !(lo_x.is_finite() && lo_y.is_finite() && hi_x.is_finite() && hi_y.is_finite()) {
            return empty;
        }

        let step = step as f64;
        let i0 = (lo_x / step).floor() as i64 - 1;
        let i1 = (hi_x / step).ceil() as i64 + 1;
        let j0 = (lo_y / step).floor() as i64 - 1;
        let j1 = (hi_y / step).ceil() as i64 + 1;
        let cols = (i1 - i0 + 1).max(0) as usize;
        let rows = (j1 - j0 + 1).max(0) as usize;
        // A camera looking at the whole earth through a tilted lens can ask
        // for a lattice with no end to it. Refusing is better than freezing.
        const MOST: usize = 20_000;
        if cols < 2 || rows < 2 || cols.saturating_mul(rows) > MOST {
            return empty;
        }

        let gap = (step / per_point as f64) as f32;
        let mut screen = Vec::with_capacity(cols * rows);
        let mut geo = Vec::with_capacity(cols * rows);
        let mut level = Vec::with_capacity(cols * rows);
        // Octaves a world index survives: the powers of two it is a multiple
        // of. Zero is a multiple of all of them.
        const TOP: u32 = 6;
        let octaves = |n: i64| if n == 0 { TOP } else { n.trailing_zeros().min(TOP) };
        // Rows run north to south so the lattice comes out in reading order on
        // screen, which is what the fill's mesh expects.
        for j in (j0..=j1).rev() {
            for i in i0..=i1 {
                let (wx, wy) = (i as f64 * step, j as f64 * step);
                let s = camera.world_to_screen(wx, wy);
                screen.push([s.x / ppp, s.y / ppp]);
                let (lat, lon) = crate::render::projection::Projection::to_wgs84(wx, wy);
                geo.push((lat, lon));
                level.push(octaves(i).min(octaves(j)) as u8);
            }
        }
        SampleGrid {
            screen,
            geo,
            level,
            gap,
            cols,
            rows,
        }
    }
}

/// The pixels there are to draw on. On iOS a window's inner size is the part
/// clear of the notch and the home bar, and the chart goes under those.
fn surface_size(window: &Window) -> winit::dpi::PhysicalSize<u32> {
    if cfg!(target_os = "ios") {
        window.outer_size()
    } else {
        window.inner_size()
    }
}

impl RenderState {
    /// The error says what the machine's graphics would not do.
    pub async fn new(window: Arc<Window>) -> Result<Self, String> {
        let size = surface_size(&window);
        let scale_factor = window.scale_factor() as f32;
        let effective_ppmm = 4.0 * scale_factor; // 96 DPI base = 4.0 ppmm

        // WGPU setup
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::all(),
            ..Default::default()
        });

        let surface = instance.create_surface(window.clone()).map_err(|e| format!("no drawing surface: {e}"))?;

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::default(),
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .ok_or("no graphics driver that Manx can use")?;

        let adapter_info = adapter.get_info();
        super::set_msaa_samples(super::choose_msaa_samples(&adapter_info));
        log::debug!(
            "DEBUG: Using GPU: {} ({:?}), MSAA {}x",
            adapter_info.name,
            adapter_info.device_type,
            super::msaa_samples()
        );

        let (device, queue) = adapter
            .request_device(
                &wgpu::DeviceDescriptor {
                    required_features: wgpu::Features::empty(),
                    // What the adapter actually supports, not wgpu's defaults:
                    // the default asks for 8192 px textures and the Pi 5's
                    // V3D stops at 7680, so device creation panicked there.
                    // Manx's largest texture is the 4096x512 pattern atlas.
                    required_limits: adapter.limits(),
                    label: Some("manx_device"),
                    memory_hints: Default::default(),
                },
                None,
            )
            .await
            .map_err(|e| format!("the graphics driver refused: {e}"))?;

        let surface_caps = surface.get_capabilities(&adapter);
        // Prefer a NON-sRGB (UNORM) surface. S-52 palette colors (from
        // chartsymbols.xml) are already authored as 8-bit sRGB display values,
        // and the shaders emit them directly. With an sRGB surface, wgpu would
        // sRGB-encode them a SECOND time, washing every color out (e.g. DEPMS
        // 152,197,242 -> ~205,227,249). A UNORM surface stores the bytes
        // verbatim, matching OpenCPN's direct-blit behaviour exactly.
        let surface_format = surface_caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(surface_caps.formats[0]);

        log::debug!("Surface format: {:?}", surface_format);
        log::debug!("Available formats: {:?}", surface_caps.formats);

        let config = wgpu::SurfaceConfiguration {
            // COPY_SRC lets MANX_SHOT read the rendered frame back for headless captures.
            // Not every screen can (OpenGL's cannot), and none has to.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | (surface_caps.usages & wgpu::TextureUsages::COPY_SRC),
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        // Shader
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Chart Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../../assets/shaders/chart.wgsl").into()),
        });


        // Camera slots: one `Uniforms` per draw origin, at the device's
        // dynamic-offset alignment. Written every frame by write_camera_slots.
        let camera_slot_align = slot_stride::<Uniforms>(&device);
        let uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Camera Slot Buffer"),
            size: camera_slot_align as u64 * CAMERA_SLOTS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Default palette buffer (64 colors, initialized to black — populated on chart load)
        let default_palette: Vec<[f32; 4]> = vec![[0.0, 0.0, 0.0, 1.0]; 64];
        let palette_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Palette Buffer"),
            contents: bytemuck::cast_slice(&default_palette),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        let uniform_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                entries: &[
                    camera_layout_entry(0),
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                ],
                label: Some("uniform_bind_group_layout"),
            });

        let uniform_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &uniform_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera_binding(&uniform_buffer),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: palette_buffer.as_entire_binding(),
                },
            ],
            label: Some("uniform_bind_group"),
        });

        // Depth buffer
        let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Depth Texture"),
            size: wgpu::Extent3d {
                width: size.width.max(1),
                height: size.height.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: super::msaa_samples(),
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24PlusStencil8,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor::default());
        let msaa_view = create_msaa_view(&device, config.format, size.width, size.height);

        // Pipeline
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Pipeline Layout"),
            bind_group_layouts: &[&uniform_bind_group_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Chart Pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                buffers: &[Vertex::desc()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None, // No culling for 2D
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24PlusStencil8,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: super::msaa_samples(),
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        // Default camera (will be updated when chart is loaded)
        let camera = Camera::new(0.0, 0.0, 1000.0, size.width as f32, size.height as f32);

        // Line rendering pipeline (shader-based polylines with screen-space width)
        let line_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Line Shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("../../assets/shaders/line.wgsl").into()),
        });

        let line_bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("line_bind_group_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: std::num::NonZeroU64::new(std::mem::size_of::<LineUniforms>() as u64),
                    },
                    count: None,
                },
                // LC() symbol segments, in pixels (render::lc_pattern::LcAtlas)
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        // The LC symbols at this display's density. The segment count does not
        // depend on the density, so a density change rewrites it in place.
        let lc_atlas_ppmm = effective_ppmm.max(1.0);
        let lc_atlas = super::lc_pattern::LcAtlas::shared(lc_atlas_ppmm);
        let lc_segment_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("LC Segment Buffer"),
            contents: bytemuck::cast_slice(&lc_atlas.segments),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        let line_uniform_align = slot_stride::<LineUniforms>(&device);
        let line_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Line Uniform Buffer"),
            size: line_uniform_align as u64 * LINE_STYLE_SLOTS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let line_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("line_bind_group"),
            layout: &line_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &line_uniform_buffer,
                        offset: 0,
                        size: std::num::NonZeroU64::new(std::mem::size_of::<LineUniforms>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: lc_segment_buffer.as_entire_binding(),
                },
            ],
        });

        let line_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Line Pipeline Layout"),
            bind_group_layouts: &[&uniform_bind_group_layout, &line_bind_group_layout],
            push_constant_ranges: &[],
        });

        let line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Line Pipeline"),
            layout: Some(&line_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &line_shader,
                entry_point: "vs_main",
                buffers: &[LineVertex::desc()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &line_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                // Enable primitive restart with u32::MAX as restart marker
                strip_index_format: Some(wgpu::IndexFormat::Uint32),
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24PlusStencil8,
                // Lines carry no usable depth: the per-style uniform writes
                // disp_prio 0, so line.wgsl puts every line at z = 1.0 (far
                // plane). Depth-testing them therefore erased any line drawn
                // over an area of priority >= 1 — invisible until Manx's
                // priority ladder was one step low and Group 1 also landed on
                // z = 1.0. Draw order is already sequenced per priority on the
                // CPU (areas, then lines, then symbols), so the line passes need
                // no depth test of their own.
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: super::msaa_samples(),
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        // Background chart pipelines. Identical to the foreground ones — the
        // separation is draw *order*, nothing else: a tile's coarser charts are
        // drawn before its finer ones so the finer ones win by overdraw.
        //
        // These used to carry a stencil test that suppressed background
        // geometry wherever a finer chart declared coverage. It cannot be made
        // right with one stencil buffer per tile: the mask a chart needs is
        // "every chart finer than me", which differs per chart, and one tile-wide
        // union masked a mid-scale chart with its own coverage. Worse, coverage
        // is a claim about where a cell has *data*, not about where it *paints*,
        // so even a per-chart mask removes the chart underneath in every gap the
        // finer cell leaves. That was the pale rectangles across Zealand.
        // Painter's order alone quilts correctly and cannot punch a hole.
        let bg_stencil_state = wgpu::StencilState::default();

        let bg_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("BG Chart Pipeline"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                buffers: &[Vertex::desc()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24PlusStencil8,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: bg_stencil_state.clone(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: super::msaa_samples(),
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        // Background line pipeline: identical to line_pipeline but with stencil test
        let bg_line_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("BG Line Pipeline"),
            layout: Some(&line_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &line_shader,
                entry_point: "vs_main",
                buffers: &[LineVertex::desc()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &line_shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                strip_index_format: Some(wgpu::IndexFormat::Uint32),
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24PlusStencil8,
                // Lines carry no usable depth: the per-style uniform writes
                // disp_prio 0, so line.wgsl puts every line at z = 1.0 (far
                // plane). Depth-testing them therefore erased any line drawn
                // over an area of priority >= 1 — invisible until Manx's
                // priority ladder was one step low and Group 1 also landed on
                // z = 1.0. Draw order is already sequenced per priority on the
                // CPU (areas, then lines, then symbols), so the line passes need
                // no depth test of their own.
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: bg_stencil_state,
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: super::msaa_samples(),
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        let sector_renderer =
            super::sectors::SectorRenderer::new(&device, config.format, &uniform_bind_group_layout);

        // LC() lines: each segment an instanced quad (see render::lc_pattern).
        let lc_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("LC Line Pipeline"),
            layout: Some(&line_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &line_shader,
                entry_point: "vs_lc",
                buffers: &[super::lc_pattern::LcSegment::desc()],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &line_shader,
                entry_point: "fs_lc",
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                polygon_mode: wgpu::PolygonMode::Fill,
                unclipped_depth: false,
                conservative: false,
            },
            // As the line pipelines: ordered on the CPU, no depth test.
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth24PlusStencil8,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: super::msaa_samples(),
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            multiview: None,
            cache: None,
        });

        // Symbol renderer (optional - may fail if assets not found)
        let (symbol_renderer, symbol_camera_bind_group) = match SymbolRenderer::new(
            &device,
            &queue,
            surface_format,
            &uniform_bind_group_layout,
        ) {
            Ok(renderer) => {
                let bind_group = renderer.create_camera_bind_group(&device, &uniform_buffer);
                log::debug!("Symbol renderer initialized");
                (Some(renderer), Some(bind_group))
            }
            Err(e) => {
                log::warn!("Failed to initialize symbol renderer: {}", e);
                (None, None)
            }
        };

        // Pattern renderer (optional - may fail if assets not found)
        let (pattern_renderer, pattern_camera_bind_group) = match PatternRenderer::new(
            &device,
            &queue,
            surface_format,
            &uniform_bind_group_layout,
        ) {
            Ok(renderer) => {
                let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("pattern_camera_bind_group"),
                    layout: renderer.camera_bind_group_layout(),
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: camera_binding(&uniform_buffer),
                    }],
                });
                log::debug!("Pattern renderer initialized");
                (Some(renderer), Some(bind_group))
            }
            Err(e) => {
                log::warn!("Failed to initialize pattern renderer: {}", e);
                (None, None)
            }
        };

        // Text/sounding renderer
        let (text_renderer, text_camera_bind_group) = match TextRenderer::new(
            &device,
            surface_format,
            &uniform_bind_group_layout,
        ) {
            Ok(renderer) => {
                let bind_group =
                    renderer.create_camera_bind_group(&device, &uniform_buffer, &palette_buffer);
                log::debug!("Text renderer initialized");
                (Some(renderer), Some(bind_group))
            }
            Err(e) => {
                log::warn!("Failed to initialize text renderer: {}", e);
                (None, None)
            }
        };

        let (label_renderer, label_camera_bind_group) = match LabelRenderer::new(
            &device,
            &queue,
            surface_format,
            &uniform_bind_group_layout,
        ) {
            Ok(renderer) => {
                let bind_group =
                    renderer.create_camera_bind_group(&device, &uniform_buffer, &palette_buffer);
                log::debug!("Label renderer initialized");
                (Some(renderer), Some(bind_group))
            }
            Err(e) => {
                log::warn!("Failed to initialize label renderer: {}", e);
                (None, None)
            }
        };

        Ok(Self {
            core: crate::core::Core::new(),
            // MANX_DUMP_DRAW=<path> records what the draw pass issued.
            draw_log: std::env::var("MANX_DUMP_DRAW")
                .ok()
                .filter(|v| !v.is_empty())
                .map(|_| std::cell::RefCell::new(Vec::new())),
            window,
            instance,
            surface,
            device,
            queue,
            config,
            size,
            scale_factor,
            effective_ppmm,
            pipeline,
            uniform_buffer,
            camera_slot_align,
            text_origin: glam::DVec2::ZERO,
            mariner_origin: glam::DVec2::ZERO,
            uniform_bind_group,
            palette_buffer,
            uniform_bind_group_layout,
            depth_texture,
            msaa_view,
            depth_view,
            vertex_buffer: None,
            vertex_count: 0,
            camera,
            symbol_renderer,
            symbol_camera_bind_group,
            pattern_renderer,
            clear_colour: OCEAN_BACKGROUND,
            palette_name: None,
            settings_generation: 0,
            pattern_camera_bind_group,
            text_renderer,
            text_camera_bind_group,
            label_renderer,
            ui: None,
            following: false,
            mariner_buffer: None,
            mariner_count: 0,
            mariner_symbols: crate::render::mariner::MarinerSymbols::resolve(),
            pick_anchor: None,
            pick_name: None,
            pick_note: None,
            ui_zoom: 1.0,
            pick_objects: Vec::new(),
            pick_unread: false,
            pick_shown: 0,
            pick_pending: None,

            label_camera_bind_group,
            global_text_buffer: None,
            global_text_count: 0,
            global_label_buffer: None,
            global_label_count: 0,
            global_sounding_buffer: None,
            global_sounding_count: 0,
            bg_pipeline,
            line_pipeline,
            bg_line_pipeline,
            sector_renderer,
            lc_pipeline,
            lc_segment_buffer,
            lc_symbols: lc_atlas.symbols,
            lc_atlas_ppmm,
            line_bind_group_layout,
            line_uniform_buffer,
            line_bind_group,
            line_uniform_align,
            line_batches: Vec::new(),
            // Tile mode (disabled by default - single chart mode)
            tile_cache: TileGpuCache::default_auto(),
            decryptor: None,
            tile_worker: None,
            pending_tiles: std::collections::HashSet::new(),
            deferred_tile_results: Vec::new(),
            chart_cache: HashMap::new(),
            style_hash: 0,
            tile_mode: false,
            visible_tiles_cache: Vec::new(),
            current_z: 0,
            previous_visible_tiles: Vec::new(),
            tile_draw_list: Vec::new(),
            previous_style_hash: 0,
            s52_engine: None,
            needs_redraw: true,
            chart_turning: false,
            chart_turn_at: None,
            last_text_layout_key: 0,
            cached_visible_line_styles: Vec::new(),
            cached_visible_line_styles_key: 0,
            last_line_uniforms_key: 0,
            pending_capture: None,
        })
    }

    /// Load chart data and create vertex buffers
    pub fn load_chart(&mut self, chart: &ChartData) {
        let mut vertices = Vec::new();

        // Debug: show ALL area feature type codes to identify diagonal lines
        use std::collections::HashMap;
        let mut area_type_counts: HashMap<u16, usize> = HashMap::new();
        for feature in chart.areas() {
            *area_type_counts.entry(feature.type_code).or_insert(0) += 1;
        }
        log::debug!("Area feature type breakdown:");
        let mut sorted_types: Vec<_> = area_type_counts.iter().collect();
        sorted_types.sort_by_key(|(code, _)| *code);
        for (type_code, count) in sorted_types {
            log::debug!("  type_code={}: {} features", type_code, count);
        }

        // Process area features - only land and depth areas
        // Skip meta features (M_COVR, M_QUAL, etc.) and unknown types
        // SM coordinates are already relative to chart center - use directly
        let mut rendered_area_types: HashMap<u16, usize> = HashMap::new();
        let mut total_plain_triangles = 0usize;
        let mut total_strip_triangles = 0usize;
        let mut total_fan_triangles = 0usize;
        let mut total_skinny_triangles = 0usize;
        let mut total_degenerate_triangles = 0usize;

        for feature in chart.areas() {
            // Skip meta features (type codes 300+) - these define metadata, not chart content
            if feature.type_code >= 300 {
                continue;
            }

            // Only render features we have colors for (land, depth areas, built-up areas, lakes)
            // Unknown features would get transparent color and waste vertices
            let is_known_area = feature.is_land()
                || feature.is_depth_area()
                || feature.type_code == BUAARE
                || feature.type_code == LAKARE;
            if !is_known_area {
                continue;
            }

            // Legacy path: use color index 0 as fallback (LANDA is typical first token)
            let color_index: u32 = 0;

            if let Some(ref geom) = feature.area_geometry {
                *rendered_area_types.entry(feature.type_code).or_insert(0) += 1;

                // Track primitive statistics
                let (plain, strip, fan) = geom.primitive_stats();
                total_plain_triangles += plain;
                total_strip_triangles += strip;
                total_fan_triangles += fan;

                // Analyze triangle quality for this feature
                let (_total, skinny, degenerate) = geom.analyze_triangle_quality();
                total_skinny_triangles += skinny;
                total_degenerate_triangles += degenerate;

                // SM coordinates used directly - no conversion needed
                let tri_verts = geom.to_vertices();

                // Just push all vertices - large triangles are valid for chart-spanning features
                for pos in tri_verts {
                    vertices.push(Vertex {
                        position: pos,
                        color_index,
                        disp_prio: 0,
                        shade: 0.0,
                    });
                }
            }
        }
        log::debug!("Actually rendered area types: {:?}", rendered_area_types);
        log::debug!("Primitive stats - plain: {}, strip: {}, fan: {} triangles",
            total_plain_triangles, total_strip_triangles, total_fan_triangles);
        if total_skinny_triangles > 0 || total_degenerate_triangles > 0 {
            log::debug!("Triangle quality - skinny: {}, degenerate: {}",
                total_skinny_triangles, total_degenerate_triangles);
        }

        // Debug: Check which recognized features have geometry
        let land_with_geom = chart.land_areas().filter(|f| f.area_geometry.is_some()).count();
        let depth_with_geom = chart.depth_areas().filter(|f| f.area_geometry.is_some()).count();
        log::debug!("Land areas with geometry: {}, Depth areas with geometry: {}", land_with_geom, depth_with_geom);

        let area_vertex_count = vertices.len();

        // Debug: show ALL line feature type codes
        let mut line_type_counts: HashMap<u16, usize> = HashMap::new();
        for feature in chart.lines() {
            *line_type_counts.entry(feature.type_code).or_insert(0) += 1;
        }
        log::debug!("Line feature type breakdown:");
        let mut sorted_line_types: Vec<_> = line_type_counts.iter().collect();
        sorted_line_types.sort_by_key(|(code, _)| *code);
        for (type_code, count) in sorted_line_types {
            log::debug!("  type_code={}: {} features", type_code, count);
        }

        // Process line features using new shader-based polyline rendering
        // Collect all polylines for coastlines and contours
        let mut coastline_polylines: Vec<Vec<[f32; 2]>> = Vec::new();
        for feature in chart.coastlines() {
            if let Some(ref geom) = feature.line_geometry {
                let segments = geom.resolve(&chart.edge_table);
                for segment in segments {
                    if segment.len() >= 2 {
                        coastline_polylines.push(segment);
                    }
                }
            }
        }

        let mut contour_polylines: Vec<Vec<[f32; 2]>> = Vec::new();
        for feature in chart.depth_contours() {
            if let Some(ref geom) = feature.line_geometry {
                let segments = geom.resolve(&chart.edge_table);
                for segment in segments {
                    if segment.len() >= 2 {
                        contour_polylines.push(segment);
                    }
                }
            }
        }

        log::debug!("Lines: coastlines={} polylines, contours={} polylines",
            coastline_polylines.len(), contour_polylines.len());

        // Calculate bounds FIRST (before polylines are consumed)
        let mut min_x = f32::MAX;
        let mut max_x = f32::MIN;
        let mut min_y = f32::MAX;
        let mut max_y = f32::MIN;

        // Include area vertex bounds
        for v in &vertices {
            min_x = min_x.min(v.position[0]);
            max_x = max_x.max(v.position[0]);
            min_y = min_y.min(v.position[1]);
            max_y = max_y.max(v.position[1]);
        }

        // Include line bounds from polylines
        for polyline in coastline_polylines.iter().chain(contour_polylines.iter()) {
            for point in polyline {
                min_x = min_x.min(point[0]);
                max_x = max_x.max(point[0]);
                min_y = min_y.min(point[1]);
                max_y = max_y.max(point[1]);
            }
        }

        // Clear existing line batches
        self.line_batches.clear();

        // Build coastline batch (solid, 2px, dark brown)
        if !coastline_polylines.is_empty() {
            let (coastline_verts, coastline_indices) = build_line_vertices_multi_indexed(&coastline_polylines);
            if !coastline_indices.is_empty() {
                self.line_batches.push(LineBatch {
                    style: COASTLINE_STYLE,
                    vertex_buffer: self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Coastline Vertex Buffer"),
                        contents: bytemuck::cast_slice(&coastline_verts),
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
                    index_buffer: self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Coastline Index Buffer"),
                        contents: bytemuck::cast_slice(&coastline_indices),
                        usage: wgpu::BufferUsages::INDEX,
                    }),
                    index_count: coastline_indices.len() as u32,
                    vertex_count: coastline_verts.len() as u32,
                });
                log::debug!("Coastline batch: {} vertices, {} indices", coastline_verts.len(), coastline_indices.len());
            }
        }

        // Build contour batch (dashed, 1px, gray-blue)
        if !contour_polylines.is_empty() {
            let (contour_verts, contour_indices) = build_line_vertices_multi_indexed(&contour_polylines);
            if !contour_indices.is_empty() {
                self.line_batches.push(LineBatch {
                    style: CONTOUR_STYLE,
                    vertex_buffer: self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Contour Vertex Buffer"),
                        contents: bytemuck::cast_slice(&contour_verts),
                        usage: wgpu::BufferUsages::VERTEX,
                    }),
                    index_buffer: self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("Contour Index Buffer"),
                        contents: bytemuck::cast_slice(&contour_indices),
                        usage: wgpu::BufferUsages::INDEX,
                    }),
                    index_count: contour_indices.len() as u32,
                    vertex_count: contour_verts.len() as u32,
                });
                log::debug!("Contour batch: {} vertices, {} indices", contour_verts.len(), contour_indices.len());
            }
        }

        // Total line index count for logging
        let total_line_indices: u32 = self.line_batches.iter().map(|b| b.index_count).sum();
        log::debug!("Loaded {} area vertices, {} line indices in {} batches",
            area_vertex_count, total_line_indices, self.line_batches.len());

        log::debug!("Loaded {} total area vertices from chart", vertices.len());

        // Create vertex buffer for areas (if any)
        if !vertices.is_empty() {
            self.vertex_buffer = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Chart Vertex Buffer"),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            }));
            self.vertex_count = vertices.len() as u32;
        }

        // Check if we have any geometry at all
        if min_x == f32::MAX {
            log::debug!("No geometry to render");
            return;
        }

        log::debug!("Combined bounds: X=[{:.0}, {:.0}], Y=[{:.0}, {:.0}]", min_x, max_x, min_y, max_y);
        if !vertices.is_empty() {
            log::debug!("First 3 area vertices: {:?}", &vertices[..3.min(vertices.len())]);
        }

        // Update camera to fit all geometry (areas + lines)
        // SM coordinates are centered at (0,0) - camera at origin
        // Zoom = meters per pixel (larger = more zoomed out)
        let width = max_x - min_x;
        let height = max_y - min_y;
        let screen_w = self.size.width as f32;
        let screen_h = self.size.height as f32;
        let zoom = if width > 0.0 && height > 0.0 {
            // Fit chart in view with 10% padding
            let zoom_x = (width * 1.1) / screen_w;   // meters per pixel
            let zoom_y = (height * 1.1) / screen_h;  // meters per pixel
            zoom_x.max(zoom_y)  // Use larger to fit both dimensions
        } else {
            1.0
        };

        // Center camera on actual geometry bounds (not assumed 0,0)
        let center_x = (min_x + max_x) / 2.0;
        let center_y = (min_y + max_y) / 2.0;
        self.camera = Camera::new(center_x as f64, center_y as f64, zoom, screen_w, screen_h);
        log::debug!("Camera at ({:.0}, {:.0}), zoom: {:.2} m/px (SM bounds: {:.0}x{:.0})", center_x, center_y, zoom, width, height);

        // Log view_proj matrix to verify it's sensible
        let vp = self.camera.view_projection_matrix();
        log::debug!("View-proj matrix:\n  {:?}\n  {:?}\n  {:?}\n  {:?}",
            vp.row(0), vp.row(1), vp.row(2), vp.row(3));

        // Update symbol instances
        if let Some(ref mut symbol_renderer) = self.symbol_renderer {
            let ref_lat = chart.header.ref_lat;
            let ref_lon = chart.header.ref_lon;
            let instances = features_to_instances(&chart.features, ref_lat, ref_lon);
            log::debug!("Created {} symbol instances", instances.len());
            symbol_renderer.update_instances(&self.queue, &instances);
        }

        // Update sounding instances (SOUNDG with multipoint geometry)
        // Use SNDFRM02 for safety depth coloring
        if let Some(ref mut text_renderer) = self.text_renderer {
            let settings = self.s52_engine.as_ref()
                .map(|e| &e.settings)
                .cloned()
                .unwrap_or_default();
            let soundings = soundings_to_instances(&chart.features, &settings);
            text_renderer.update_soundings(&self.queue, &soundings);
        }
    }

    /// Load a test triangle to verify the rendering pipeline works.
    /// Uses NDC coordinates (-1 to 1) with identity-like matrix.
    pub fn load_test_triangle(&mut self) {
        log::debug!("Loading test triangle to verify pipeline...");

        // Simple triangle in NDC space
        let vertices = vec![
            Vertex { position: [0.0, 0.5], color_index: 0, disp_prio: 0, shade: 0.0 },   // Top
            Vertex { position: [-0.5, -0.5], color_index: 0, disp_prio: 0, shade: 0.0 }, // Bottom-left
            Vertex { position: [0.5, -0.5], color_index: 0, disp_prio: 0, shade: 0.0 },  // Bottom-right
        ];

        // Create vertex buffer
        self.vertex_buffer = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Test Triangle Buffer"),
            contents: bytemuck::cast_slice(&vertices),
            usage: wgpu::BufferUsages::VERTEX,
        }));
        self.vertex_count = vertices.len() as u32;

        // Set camera to identity-like: maps -1..1 to -1..1
        // For ortho_rh(-half_w, half_w, -half_h, half_h) to map to NDC:
        // half_w = 1, half_h = 1
        // So: viewport_width * zoom / 2.0 = 1 → zoom = 2.0 / viewport_width
        let zoom = 2.0 / self.size.width as f32;
        self.camera = Camera::new(0.0, 0.0, zoom, self.size.width as f32, self.size.height as f32);

        let vp = self.camera.view_projection_matrix();
        log::debug!("Test triangle view_proj matrix:");
        log::debug!("  {:?}", vp.row(0));
        log::debug!("  {:?}", vp.row(1));
        log::debug!("  {:?}", vp.row(2));
        log::debug!("  {:?}", vp.row(3));
    }

    /// Upload the active palette colors to the GPU storage buffer.
    /// Called when S52 engine loads or palette changes.
    fn upload_palette(&mut self, tables: &crate::s52::LookupTables) {
        let palette_data = tables.active_palette_f32();
        if palette_data.is_empty() {
            return;
        }

        // Recreate palette buffer with correct size
        self.palette_buffer = self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("Palette Buffer"),
            contents: bytemuck::cast_slice(&palette_data),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        });

        // Recreate bind group with new palette buffer
        self.uniform_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &self.uniform_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: camera_binding(&self.uniform_buffer),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: self.palette_buffer.as_entire_binding(),
                },
            ],
            label: Some("uniform_bind_group"),
        });

        if let Some(ref text_renderer) = self.text_renderer {
            self.text_camera_bind_group = Some(text_renderer.create_camera_bind_group(
                &self.device,
                &self.uniform_buffer,
                &self.palette_buffer,
            ));
        }
        if let Some(ref label_renderer) = self.label_renderer {
            self.label_camera_bind_group = Some(label_renderer.create_camera_bind_group(
                &self.device,
                &self.uniform_buffer,
                &self.palette_buffer,
            ));
        }

        log::info!("Uploaded palette with {} colors to GPU", palette_data.len());
    }

    /// Switch the active palette (Day/Dusk/Night) — zero tile rebuilds.
    pub fn switch_palette(&mut self, palette_name: &str) {
        self.palette_name = Some(palette_name.to_string());
        // The windows were laid out before the switch: once more, or they
        // stay bright over a dark chart until something else moves.
        self.needs_redraw = true;
        if let Some(ref mut ui) = self.ui {
            ui.set_palette(crate::render::theme::Palette::from_table(palette_name));
        }
        if let Some(ref mut engine) = self.s52_engine {
            engine.tables.set_active_palette(palette_name);
            let palette_data = engine.tables.active_palette_f32();
            if !palette_data.is_empty() {
                self.queue.write_buffer(
                    &self.palette_buffer,
                    0,
                    bytemuck::cast_slice(&palette_data),
                );
                if let Some(c) = engine.get_color("DEPDW") {
                    self.clear_colour = c;
                }
                if let Some(ref patterns) = self.pattern_renderer {
                    let tables = &engine.tables;
                    let colour_of = |token: &str| {
                        tables
                            .get_color_f32(token)
                            .map(|c| [0, 1, 2].map(|i| (c[i].clamp(0.0, 1.0) * 255.0).round() as u8))
                    };
                    patterns.switch_palette(&self.queue, colour_of);
                }
                if let Some(ref mut symbol_renderer) = self.symbol_renderer {
                    if let Err(err) = symbol_renderer.switch_palette(&self.queue, palette_name) {
                        log::warn!(
                            "Palette '{}' switched, but symbol atlas switch failed: {}",
                            palette_name,
                            err
                        );
                    }
                }
                log::info!("Switched palette to '{}' ({} colors)", palette_name, palette_data.len());
            }
        }
    }

    pub fn load_catalog(
        &mut self,
        catalog: ChartCatalog,
        keys: Arc<KeyStore>,
        decryptor: CachedDecryptor,
    ) {
        self.core.open_catalog(catalog, keys, decryptor, false);
        self.show_opened_charts();
    }

    /// Draw the charts just opened: frame them, and start their worker.
    fn show_opened_charts(&mut self) {
        let Some(OpenedCharts { catalog, keys, decryptor, extent, keep_view }) = self.core.opened.take() else { return };
        let kept = keep_view.then(|| self.camera.clone());
        // Camera position must be in GLOBAL MERCATOR meters
        // the extent is already in global Mercator (computed during catalog build)
        let center_x = (extent.min_x + extent.max_x) / 2.0;
        let center_y = (extent.min_y + extent.max_y) / 2.0;
        let width = (extent.max_x - extent.min_x) as f32;
        let height = (extent.max_y - extent.min_y) as f32;

        let zoom_x = (width * 1.1) / self.size.width as f32;
        let zoom_y = (height * 1.1) / self.size.height as f32;
        let zoom = zoom_x.max(zoom_y);

        // Camera now in global Mercator meters (not chart-local SM)
        self.camera = Camera::new(
            center_x, center_y, zoom,
            self.size.width as f32, self.size.height as f32,
        );

        // Optional override for debugging/screenshots: MANX_VIEW="lat,lon,mpp"
        // positions the camera at a specific WGS84 point with a given zoom
        // (meters per pixel). Lets us reproduce a reference view exactly.
        if let Ok(view) = std::env::var("MANX_VIEW") {
            let parts: Vec<f64> = view
                .split(',')
                .filter_map(|s| s.trim().parse::<f64>().ok())
                .collect();
            if parts.len() == 3 {
                let (mx, my) = crate::tiles::latlon_to_mercator(parts[0], parts[1]);
                self.camera = Camera::new(
                    mx, my, parts[2] as f32,
                    self.size.width as f32, self.size.height as f32,
                );
                log::debug!(
                    "MANX_VIEW override: lat={} lon={} mpp={} -> Mercator ({:.0},{:.0})",
                    parts[0], parts[1], parts[2], mx, my
                );
            } else {
                log::warn!("MANX_VIEW must be 'lat,lon,mpp'; ignoring '{}'", view);
            }
        }

        // MANX_TILT=<degrees> pitches the camera back. Off by default: a
        // chart is a plan, and every S-52 measurement — bearing, distance,
        // symbol size in millimetres — is stated on that plan.
        if let Ok(t) = std::env::var("MANX_TILT") {
            match t.trim().parse::<f32>() {
                Ok(deg) => {
                    self.camera.tilt =
                        deg.to_radians().clamp(0.0, crate::render::camera::MAX_TILT);
                    log::debug!("MANX_TILT: {:.1}°", self.camera.tilt.to_degrees());
                }
                Err(_) => log::warn!("MANX_TILT must be a number of degrees; ignoring '{}'", t),
            }
        }

        // MANX_ROTATE=<degrees> puts that true bearing at the top of the
        // screen, as a twist would, so a turned chart can be captured.
        if let Ok(r) = std::env::var("MANX_ROTATE") {
            match r.trim().parse::<f64>() {
                Ok(deg) => {
                    self.core.views.display.chart_up = crate::render::ui::ChartUp::Free;
                    self.camera.rotation = deg.to_radians().rem_euclid(std::f64::consts::TAU);
                }
                Err(_) => log::warn!("MANX_ROTATE must be a number of degrees; ignoring '{}'", r),
            }
        }

        // Only now does the camera look at the chart rather than at 0°N 0°E,
        // and a hook that asks "what is on screen?" — the wind fetch does —
        // must not be answered before that.
        self.core.eye = self.looking_at();
        self.core.maybe_env_plan();

        log::debug!("Catalog: {} charts, camera at ({:.0}, {:.0}) Mercator, zoom {:.0} m/px",
            catalog.charts.len(), center_x, center_y, zoom);

        self.tile_mode = true;
        self.tile_cache = TileGpuCache::default_auto();
        self.style_hash = 0;
        self.chart_cache = HashMap::new();

        // Load S-52 presentation engine for display category filtering
        // Load once for main thread (palette ops), once for worker (tile building)
        // Mariner settings come from the environment so a capture and the
        // conformance dumps of the same view resolve features identically.
        // Both engines must get them: the worker's engine is the one that
        // actually decides what goes into a tile.
        let env_settings = crate::s52::MarinerSettings::from_env();
        let mut worker_engine: Option<S52Engine> = None;
        match S52Engine::load("assets/s52/chartsymbols.xml") {
            Ok(mut engine) => {
                engine.set_settings(env_settings.clone());
                log::debug!("{}", engine.summary());
                // Upload active palette to GPU
                self.upload_palette(&engine.tables);
                self.s52_engine = Some(engine);
                // Load a second engine for the worker thread
                if let Ok(mut engine2) = S52Engine::load("assets/s52/chartsymbols.xml") {
                    engine2.set_settings(env_settings);
                    worker_engine = Some(engine2);
                }
            }
            Err(e) => {
                log::warn!("Could not load S-52 engine: {}", e);
                log::warn!("Display category filtering will be disabled.");
            }
        }

        // MANX_PALETTE=day|dusk|night. `switch_palette` existed and nothing
        // ever called it, so Dusk and Night were unreachable — which is how
        // atlas-dusk.png and atlas-dark.png came to be months out of date with
        // the layout atlas.json describes without anyone noticing.
        if let Ok(p) = std::env::var("MANX_PALETTE") {
            let name = match p.to_ascii_lowercase().as_str() {
                "day" | "day_bright" => Some("DAY_BRIGHT"),
                "dusk" => Some("DUSK"),
                "night" | "dark" => Some("NIGHT"),
                other => {
                    log::warn!("MANX_PALETTE: unknown value {:?}", other);
                    None
                }
            };
            if let Some(name) = name {
                self.switch_palette(name);
            }
        }

        // Spawn background tile worker thread
        // Worker takes ownership of decryptor and chart_cache
        let worker = crate::tiles::worker::spawn_tile_worker(
            catalog,
            keys,
            decryptor,
            worker_engine,
        );
        self.tile_worker = Some(worker);
        // The saved Display choices — palette, safety depth from the draft —
        // now that there is an engine and a worker to give them to.
        self.settings_generation = 0;
        // The new engine has the day's colours, whatever the last one had.
        self.palette_name = None;
        self.pick_pending = None;
        self.apply_display();
        self.pending_tiles.clear();
        self.deferred_tile_results.clear();
        log::debug!("Background tile worker spawned");

        // MANX_PICK=lat,lon opens the info bubble at a position, so a
        // headless capture can show it. This is the second firing of the
        // hook (init_ui runs before the tile worker exists); when the pick
        // was aimed at a planner pin, that firing already consumed it.
        // Any hook that claims the tap has already consumed this pick during
        // init_ui; firing it again here would place a second waypoint or
        // refill a planner field.
        let pick_env = std::env::var("MANX_PICK").ok().filter(|_| {
            std::env::var("MANX_PLAN_PICK").is_err()
                && std::env::var("MANX_ROUTE_NEW").is_err()
        });
        if let Some(spec) = pick_env {
            let parts: Vec<f64> = spec.split(',').filter_map(|v| v.trim().parse().ok()).collect();
            if parts.len() == 2 {
                let (mx, my) = crate::tiles::latlon_to_mercator(parts[0], parts[1]);
                self.pick_at_world(mx, my);
            } else {
                log::warn!("MANX_PICK must be 'lat,lon'; ignoring {:?}", spec);
            }
        }

        // `MANX_ROUTE_TAP="lat,lon;lat,lon"` taps the chart at each place
        // in turn, and `MANX_ROUTE_DRAG="lat,lon>lat,lon"` presses on the
        // first and lets go on the second — the same paths a finger takes
        // (`tap_at_screen`, `route_drag_*`), so that drawing a route on the
        // chart can be captured, and checked, without a pointer.
        let on_screen = |s: &Self, text: &str| {
            let p = crate::geo::parse_latlon(text)?;
            let (x, y) = crate::render::projection::Projection::to_mercator(p.lat, p.lon);
            let at = s.camera.world_to_screen(x, y);
            Some((at.x, at.y))
        };
        if let Ok(spec) = std::env::var("MANX_ROUTE_TAP") {
            for point in spec.split(';').filter(|p| !p.trim().is_empty()) {
                match on_screen(self, point) {
                    Some((x, y)) => self.tap_at_screen(x, y),
                    None => log::warn!("MANX_ROUTE_TAP: cannot read '{point}'"),
                }
            }
        }
        if let Ok(spec) = std::env::var("MANX_ROUTE_DRAG") {
            let ends = spec.split_once('>').and_then(|(a, b)| Some((on_screen(self, a)?, on_screen(self, b)?)));
            match ends {
                Some(((x0, y0), (x1, y1))) => {
                    if self.route_drag_begin(x0, y0) {
                        self.route_drag_to(x1, y1);
                        self.core.route_drag_end();
                    } else {
                        log::warn!("MANX_ROUTE_DRAG: no waypoint of the route being drawn at the start");
                    }
                }
                None => log::warn!("MANX_ROUTE_DRAG must be 'lat,lon>lat,lon'; ignoring {spec:?}"),
            }
        }

        // decryptor is now owned by worker - clear main thread reference
        self.decryptor = None;
        if let Some(camera) = kept {
            self.camera = camera;
        }
    }

    /// A new surface for the same window, after Android gave the app a new
    /// native window on resume. Everything else — device, tiles, charts —
    /// survives.
    pub fn recreate_surface(&mut self) {
        // iOS keeps the one it had.
        if cfg!(target_os = "ios") {
            self.needs_redraw = true;
            self.window.request_redraw();
            return;
        }
        match self.instance.create_surface(self.window.clone()) {
            Ok(surface) => {
                self.surface = surface;
                self.resize(surface_size(&self.window));
                self.needs_redraw = true;
                self.window.request_redraw();
            }
            Err(e) => log::error!("could not recreate the surface: {e}"),
        }
    }

    pub fn resize(&mut self, new_size: winit::dpi::PhysicalSize<u32>) {
        if new_size.width > 0 && new_size.height > 0 {
            self.size = new_size;
            self.config.width = new_size.width;
            self.config.height = new_size.height;
            self.surface.configure(&self.device, &self.config);

            // Recreate depth texture
            self.depth_texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Depth Texture"),
                size: wgpu::Extent3d {
                    width: self.config.width.max(1),
                    height: self.config.height.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: super::msaa_samples(),
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth24PlusStencil8,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            self.depth_view = self.depth_texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.msaa_view = create_msaa_view(
                &self.device, self.config.format, self.config.width, self.config.height,
            );

            self.camera.resize(new_size.width as f32, new_size.height as f32);
            self.needs_redraw = true;
        }
    }

    /// Physical pixels per point of the interface: the display's own scale
    /// times the interface size chosen in Display. Everything handed to the
    /// interface as a position — the boat, the traffic, a route's marks —
    /// is in these points, so it must be divided by this and not by the
    /// display's scale alone, or it would be drawn in the wrong place at
    /// any size but Medium.
    fn points_scale(&self) -> f32 {
        (self.scale_factor * self.ui_zoom).max(0.01)
    }

    /// Update scale factor for HiDPI display changes
    pub fn set_scale_factor(&mut self, scale_factor: f32) {
        let ppmm = 4.0 * scale_factor; // 96 DPI base = 4.0 ppmm
        let changed = ppmm != self.effective_ppmm;
        self.scale_factor = scale_factor;
        self.effective_ppmm = ppmm;
        // Tiles carry sizes baked at the old density — labels, light arcs,
        // line-symbol spacing, even which charts were chosen for the scale —
        // and the known-empty set was worked out with it too. Moving the
        // window to a display of another density starts them over.
        if changed && self.tile_mode {
            self.tile_cache.clear();
            self.pending_tiles.clear();
            self.deferred_tile_results.clear();
            self.needs_redraw = true;
        }
    }

    fn current_text_layout_key(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.style_hash.hash(&mut hasher);
        self.tile_cache.revision().hash(&mut hasher);
        self.visible_tiles_cache.hash(&mut hasher);
        self.size.width.hash(&mut hasher);
        self.size.height.hash(&mut hasher);
        self.camera.position.x.to_bits().hash(&mut hasher);
        self.camera.position.y.to_bits().hash(&mut hasher);
        self.camera.zoom.to_bits().hash(&mut hasher);
        // Declutter is done on the screen, where a turn moves everything.
        self.camera.rotation.to_bits().hash(&mut hasher);
        self.camera.tilt.to_bits().hash(&mut hasher);
        hasher.finish()
    }

    fn current_visible_line_styles_key(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.style_hash.hash(&mut hasher);
        self.tile_cache.revision().hash(&mut hasher);
        for (key, _) in &self.tile_draw_list {
            key.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn current_line_uniforms_key(&self, styles_key: u64) -> u64 {
        // Style only: the camera reaches the line shader through the camera
        // slots, so a pan or zoom no longer rewrites every style.
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        styles_key.hash(&mut hasher);
        self.effective_ppmm.to_bits().hash(&mut hasher);
        hasher.finish()
    }

    /// The pixels-per-mm figure S-52 line styling is evaluated at.
    ///
    /// The *physical* density, because S-52 specifies line widths and dash
    /// periods in millimetres on the display — that is the whole point of
    /// giving them in millimetres. OpenCPN evaluates them against a
    /// `canvas_pix_per_mm` that stays at the logical 96-dpi figure on a Retina
    /// canvas, which halves every stroke and dash; matching that would make
    /// Manx's output depend on the display density the same way.
    fn line_style_ppmm(&self) -> f32 {
        self.effective_ppmm.max(1.0)
    }

    /// Every line style the draw list will draw, one uniform slot each.
    ///
    /// From the draw list, not the visible tiles: a visible tile still loading
    /// is drawn from a resident ancestor, whose styles need slots too.
    fn collect_visible_line_styles(&self) -> Vec<LineStyleKey> {
        let mut styles = Vec::new();
        for (key, _) in &self.tile_draw_list {
            if let Some(buffers) = self.tile_cache.get(key) {
                for batch in &buffers.line_batches {
                    if batch.vertex_count > 0 {
                        styles.push(batch.key.style.clone());
                    }
                }
            }
        }
        styles.sort();
        styles.dedup();
        styles
    }

    pub fn render(&mut self) -> Result<(), wgpu::SurfaceError> {
        let render_start = profile_enabled().then(Instant::now);
        if render_start.is_some() {
            note_frame();
        }

        // Before anything is drawn: what the boats have said this frame moves
        // the camera (follow) and the mariner symbols, and both must be
        // settled before the camera is clamped and the chart is drawn.
        self.core.eye = self.looking_at();
        let heard = self.core.poll();
        if self.core.opened.is_some() {
            self.show_opened_charts();
        }
        if heard {
            self.follow_boat();
        }
        self.update_mariner_symbols();
        self.update_chart_up();
        // A new day can bring other buoys.
        if self.s52_engine.as_ref().is_some_and(|e| e.settings.s101 && e.settings.today != crate::iho::today(chrono::Local::now())) {
            self.apply_display();
        }

        // In tile mode, keep the camera near the loaded chart extent.
        // This prevents panning/gesture glitches from throwing the view outside the
        // valid Mercator range, which would yield empty tiles (ocean-only).
        if self.tile_mode {
            self.clamp_camera_to_catalog();
        }

        // CRITICAL: Build tiles BEFORE starting render pass (avoid stalls during draw)
        if self.tile_mode {
            let build_start = profile_enabled().then(Instant::now);
            self.build_visible_tiles();
            if let Some(start) = build_start {
                log::info!("profile.build_visible_tiles: {} ms", start.elapsed().as_millis());
            }

            let text_layout_key = self.current_text_layout_key();
            if self.needs_redraw() && self.last_text_layout_key != text_layout_key {
                let text_start = profile_enabled().then(Instant::now);
                self.build_global_text_buffers();
                self.last_text_layout_key = text_layout_key;
                if let Some(start) = text_start {
                    log::info!(
                        "profile.build_global_text_buffers: {} ms",
                        start.elapsed().as_millis()
                    );
                }
            }
        }

        // Camera slots, now that the draw list and the text origin are known.
        self.write_camera_slots();

        // Pre-write line uniform styles to dynamic UBO BEFORE the render pass.
        // Each unique style gets its own aligned slot; draw calls reference by dynamic offset.
        let line_style_offsets: HashMap<LineStyleKey, u32> = if self.tile_mode {
            let align = self.line_uniform_align;
            let styles_key = self.current_visible_line_styles_key();
            if self.cached_visible_line_styles_key != styles_key {
                self.cached_visible_line_styles = self.collect_visible_line_styles();
                // Past the buffer's slots a style goes undrawn rather than
                // overrun the buffer.
                if self.cached_visible_line_styles.len() > LINE_STYLE_SLOTS {
                    log::warn!(
                        "{} line styles in view, {} slots: the rest are not drawn",
                        self.cached_visible_line_styles.len(),
                        LINE_STYLE_SLOTS
                    );
                    self.cached_visible_line_styles.truncate(LINE_STYLE_SLOTS);
                }
                self.cached_visible_line_styles_key = styles_key;
            }

            let mut offsets: HashMap<LineStyleKey, u32> = HashMap::new();
            for (slot, style_key) in self.cached_visible_line_styles.iter().enumerate() {
                offsets.insert(style_key.clone(), (slot as u32) * align);
            }

            let line_uniforms_key = self.current_line_uniforms_key(styles_key);
            if self.lc_atlas_ppmm != self.line_style_ppmm() {
                let atlas = super::lc_pattern::LcAtlas::shared(self.line_style_ppmm());
                self.queue.write_buffer(
                    &self.lc_segment_buffer,
                    0,
                    bytemuck::cast_slice(&atlas.segments),
                );
                self.lc_symbols = atlas.symbols;
                self.lc_atlas_ppmm = self.line_style_ppmm();
            }
            if self.last_line_uniforms_key != line_uniforms_key {
                let uniform_start = profile_enabled().then(Instant::now);
                let tables = self.s52_engine.as_ref().map(|e| &e.tables);
                for (slot, style_key) in self.cached_visible_line_styles.iter().enumerate() {
                    let offset = (slot as u32) * align;
                    let style = style_for_key(style_key, self.line_style_ppmm(), tables);
                    let line_uniforms = LineUniforms {
                        line_width_px: style.width_px,
                        join_limit: 4.0,
                        color_index: style.color_index,
                        dash_on_px: style.dash_on_px,
                        dash_off_px: style.dash_off_px,
                        disp_prio: 0.0,
                        dot_on_px: style.dot_on_px,
                        lc_advance_px: 0.0,
                        lc_first: 0,
                        lc_count: 0,
                        lc_x_range_px: [0.0; 2],
                    };
                    // An LC() line: segments drawn as quads wide enough for its
                    // symbol, which the fragment shader repeats along them.
                    let line_uniforms = match style_key.lc {
                        Some(lc) => {
                            let sym = self.lc_symbols.get(lc as usize).copied().unwrap_or_default();
                            LineUniforms {
                                line_width_px: 2.0 * sym.half_extent_px,
                                dash_on_px: 0.0,
                                dash_off_px: 0.0,
                                dot_on_px: 0.0,
                                // Never zero: the shader divides by it.
                                lc_advance_px: sym.advance_px.max(1.0),
                                lc_first: sym.first,
                                lc_count: sym.count,
                                lc_x_range_px: sym.x_range_px,
                                ..line_uniforms
                            }
                        }
                        None => line_uniforms,
                    };
                    self.queue.write_buffer(
                        &self.line_uniform_buffer,
                        offset as u64,
                        bytemuck::cast_slice(&[line_uniforms]),
                    );
                }
                self.last_line_uniforms_key = line_uniforms_key;
                if let Some(start) = uniform_start {
                    log::info!(
                        "profile.line_uniform_upload: {} ms styles={}",
                        start.elapsed().as_millis(),
                        self.cached_visible_line_styles.len()
                    );
                }
            }
            offsets
        } else {
            // Single-chart mode: pre-write each batch's style to its own slot
            let align = self.line_uniform_align;

            for (i, batch) in self.line_batches.iter().enumerate() {
                let offset = (i as u32) * align;
                let line_uniforms = LineUniforms {
                    line_width_px: batch.style.width_px,
                    join_limit: 4.0,
                    color_index: batch.style.color_index,
                    dash_on_px: batch.style.dash_on_px,
                    dash_off_px: batch.style.dash_off_px,
                    disp_prio: 4.0,
                    dot_on_px: batch.style.dot_on_px,
                    lc_advance_px: 0.0,
                    lc_first: 0,
                    lc_count: 0,
                    lc_x_range_px: [0.0; 2],
                };
                self.queue.write_buffer(
                    &self.line_uniform_buffer,
                    offset as u64,
                    bytemuck::cast_slice(&[line_uniforms]),
                );
            }
            HashMap::new() // Not used in single-chart draw path
        };

        let output = self.surface.get_current_texture()?;
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Render Encoder"),
        });

        {
            let multisampled = super::msaa_samples() > 1;
            let mut render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    // Draw multisampled, resolve into the surface. StoreOp is
                    // Discard because only the resolved image is ever read.
                    // With multisampling off there is nothing to resolve and the
                    // surface is the target.
                    view: if multisampled { &self.msaa_view } else { &view },
                    resolve_target: multisampled.then_some(&view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: self.clear_colour[0] as f64,
                            g: self.clear_colour[1] as f64,
                            b: self.clear_colour[2] as f64,
                            a: 1.0,
                        }),
                        store: if multisampled {
                            wgpu::StoreOp::Discard
                        } else {
                            wgpu::StoreOp::Store
                        },
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0),
                        store: wgpu::StoreOp::Store,
                    }),
                }),
                occlusion_query_set: None,
                timestamp_writes: None,
            });

            if self.tile_mode {
                // Tile-based multi-chart rendering
                let draw_start = profile_enabled().then(Instant::now);
                self.draw_tiles(&mut render_pass, &line_style_offsets);
                if let Some(start) = draw_start {
                    log::info!("profile.draw_tiles: {} ms", start.elapsed().as_millis());
                }
                if !super::debug_skip("mariner") {
                    self.draw_mariner_symbols(&mut render_pass);
                }
            } else {
                // Single chart mode (existing code)
                // 1. Render areas (land, depth)
                let cam = self.camera_slot_offset(SLOT_GLOBAL);
                render_pass.set_pipeline(&self.pipeline);
                render_pass.set_bind_group(0, &self.uniform_bind_group, &[cam]);

                if let Some(ref buffer) = self.vertex_buffer {
                    render_pass.set_vertex_buffer(0, buffer.slice(..));
                    render_pass.draw(0..self.vertex_count, 0..1);
                }

                // 2. Render lines (coastlines + depth contours) with shader-based pipeline
                render_pass.set_pipeline(&self.line_pipeline);
                render_pass.set_bind_group(0, &self.uniform_bind_group, &[cam]);
                let mut slot = 0u32;
                for batch in &self.line_batches {
                    let offset = slot * self.line_uniform_align;
                    render_pass.set_bind_group(1, &self.line_bind_group, &[offset]);
                    render_pass.set_vertex_buffer(0, batch.vertex_buffer.slice(..));
                    render_pass.set_index_buffer(batch.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                    render_pass.draw_indexed(0..batch.index_count, 0, 0..1);
                    slot += 1;
                }

                // 3. Render symbols on top
                if let (Some(ref symbol_renderer), Some(ref symbol_bind_group)) =
                    (&self.symbol_renderer, &self.symbol_camera_bind_group)
                {
                    if debug_render_mode() == 3 {
                        symbol_renderer.render_atlas_debug(&mut render_pass, symbol_bind_group, cam);
                    } else {
                        symbol_renderer.render(&mut render_pass, symbol_bind_group, cam);
                    }
                }

                // 4. Render text/soundings on top of everything
                if let (Some(ref text_renderer), Some(ref text_bind_group)) =
                    (&self.text_renderer, &self.text_camera_bind_group)
                {
                    text_renderer.render(&mut render_pass, text_bind_group, cam);
                }

                if debug_render_mode() != 0 {
                    let line_vertex_count: u32 = self.line_batches.iter().map(|b| b.vertex_count).sum();
                    let line_index_count: u32 = self.line_batches.iter().map(|b| b.index_count).sum();
                    let symbol_instances = self.symbol_renderer.as_ref().map(|r| r.instance_count()).unwrap_or(0);
                    let symbol_draws = if debug_render_mode() == 3 {
                        if self.symbol_renderer.is_some() { 1 } else { 0 }
                    } else {
                        if symbol_instances > 0 { 1 } else { 0 }
                    };
                    log::info!(
                        "debug_render: single lines vertices={} indices={} batches={} symbols={} draws={} mode={}",
                        line_vertex_count,
                        line_index_count,
                        self.line_batches.len(),
                        symbol_instances,
                        symbol_draws,
                        debug_render_mode()
                    );
                }
            }
        }

        // The UI, in its own pass over the resolved surface. After this point
        // the chart is finished with the frame.
        self.ui_zoom = self.core.views.display.size.factor();
        let routes_display = self.core.routes_display();
        let wind_barbs = self.wind_barbs();
        let current_arrows = self.current_arrows();
        let wind_fill = self.wind_fill();
        // Either layer drawing something means the field reaches the view.
        let fill_drawn = wind_fill.kt.iter().filter(|k| k.is_some()).count();
        self.core.refresh_wind_coverage(wind_barbs.len() + fill_drawn);
        self.core.refresh_current_coverage(current_arrows.len());
        let (log_track, log_notes, logbook) = self.core.logbook_view();
        // This frame shows everything asked for until now. What a button
        // changes from here on is for the next one.
        self.needs_redraw = false;
        self.core.needs_redraw = false;
        let mut ui = self.ui.take();
        let ui_actions = if let Some(ui) = ui.as_mut() {
            let pick_geo = self.pick_anchor.map(|a| {
                let (lat, lon) = crate::render::projection::Projection::to_wgs84(a[0], a[1]);
                [lat, lon]
            });
            let pick_from_boat = pick_geo.and_then(|[lat, lon]| {
                let boat = crate::nav::alarms::live(self.core.own_fix())?;
                let (m, b) = crate::geo::range_bearing(boat, crate::geo::LatLon::new(lat, lon));
                Some((m, b.to_degrees().rem_euclid(360.0)))
            });
            let notes = self.core.notes();
            let own_ship = self.core.own_ship_view();
            let ais = self.core.ais_targets();
            let (alarms, mob, anchor_view, track_view) = self.core.watch_views();
            let depth = self.core.depth_under_boat();
            let actions = ui.run(
                &self.window.clone(),
                &self.device,
                &self.queue,
                &mut encoder,
                &view,
                [self.config.width, self.config.height],
                crate::render::ui::UiState {
                    picked: self.pick_anchor.map(|_| self.pick_objects.as_slice()),
                    pick_unread: self.pick_unread,
                    no_charts: self.core.catalog.as_ref().is_none_or(|c| c.charts.is_empty()),
                    view: self.chart_view(),
                    pick_geo,
                    pick_name: self.pick_name.as_deref(),
                    pick_note: self.pick_note,
                    notes,
                    pick_from_boat,
                    pick_id: self.pick_shown,
                    own_ship,
                    ais,
                    routes: routes_display,
                    wind: wind_barbs,
                    wind_fill,
                    current: current_arrows,
                    alarms,
                    mob,
                    anchor: anchor_view,
                    track: track_view,
                    log_track,
                    log_notes,
                    depth,
                    sound_fails: self.core.views.safety.sound && crate::sound::failing(),
                    logbook,
                },
                &mut self.core.views,
                &self.core.fleet,
            );
            actions
        } else {
            Vec::new()
        };
        self.ui = ui;
        for action in ui_actions {
            self.act(action);
        }

        self.queue.submit(std::iter::once(encoder.finish()));

        // Headless capture: copy the just-rendered surface texture before it is presented.
        if let Some(path) = self.pending_capture.take() {
            self.save_capture(&output.texture, &path);
        }

        output.present();

        if let Some(start) = render_start {
            log::info!("profile.render_total: {} ms", start.elapsed().as_millis());
        }

        Ok(())
    }

    fn act(&mut self, action: UiAction) {
        // Before: what this screen shows, which an action may refer to.
        match action {
            UiAction::DismissPick => return self.dismiss_pick(),
            UiAction::Zoom { factor } => {
                let (w, h) = (self.camera.viewport_width, self.camera.viewport_height);
                self.camera.zoom_at(factor, w * 0.5, h * 0.5);
                self.needs_redraw = true;
                return;
            }
            UiAction::PlaceShow { index } => {
                if let Some(place) = self.core.views.search.results.get(index).cloned() {
                    self.show_place(place);
                }
                return;
            }
            UiAction::PlanTo { .. } | UiAction::RouteAddPoint { .. } | UiAction::WeatherAt { .. } => self.dismiss_pick(),
            UiAction::ChartUpSet { .. } => self.chart_turn_at = None,
            // The card stays, and shows what was written.
            UiAction::NoteSave { id, .. } => self.pick_note = Some(id),
            _ => {}
        }
        // What feeds the chart's own look; the boat's draft its safety depth.
        let display = matches!(
            action,
            UiAction::SettingsChanged | UiAction::DisplayChanged | UiAction::BoatUsePolar { .. }
        );
        let follow = matches!(action, UiAction::FollowSet { .. } | UiAction::MobMark);
        self.core.eye = self.looking_at();
        self.core.act(action);
        if display {
            self.apply_display();
        }
        if follow {
            self.follow_boat();
        }
        if let Some(points) = self.core.look.take() {
            self.fit_points(&points);
        }
    }

    fn clamp_camera_to_catalog(&mut self) {
        let Some(catalog) = self.core.catalog.as_deref() else { return };

        // Charts all the way round: past the date line the chart goes on.
        let extent = catalog.combined_extent;
        let world = -2.0 * crate::render::projection::Projection::lon_to_x(-180.0);
        let round = extent.max_x - extent.min_x >= world * 0.99;
        if round {
            let x = &mut self.camera.position.x;
            *x = crate::render::projection::Projection::nearest_x(*x, 0.0);
        }

        // Allow some panning outside the chart area, but keep the view bounded.
        let extent = catalog.combined_extent.expand(1.2);

        let half_w = (self.camera.viewport_width * self.camera.zoom / 2.0) as f64;
        let half_h = (self.camera.viewport_height * self.camera.zoom / 2.0) as f64;

        let min_x = extent.min_x + half_w;
        let max_x = extent.max_x - half_w;
        let min_y = extent.min_y + half_h;
        let max_y = extent.max_y - half_h;

        // If the extent is smaller than the viewport at the current zoom there
        // is no range that keeps the screen full of chart. The centre of the
        // screen is then only kept over the charts, not pinned to their
        // middle: pinning it — as this once did, every frame — undid every
        // pan and every zoom-at-the-cursor at the zoom Manx opens at, and
        // snapped the boat away from the middle while following her.
        if round {
            // Nothing to keep it inside of.
        } else if min_x.is_finite() && max_x.is_finite() && min_x <= max_x {
            self.camera.position.x = self.camera.position.x.clamp(min_x, max_x);
        } else {
            self.camera.position.x = self
                .camera
                .position
                .x
                .clamp(extent.min_x, extent.max_x);
        }

        if min_y.is_finite() && max_y.is_finite() && min_y <= max_y {
            self.camera.position.y = self.camera.position.y.clamp(min_y, max_y);
        } else {
            self.camera.position.y = self
                .camera
                .position
                .y
                .clamp(extent.min_y, extent.max_y);
        }
    }

    /// How many tiles may be asked for the first time in one frame.
    const MAX_NEW_TILES_PER_FRAME: usize = 32;

    /// Confine the following draws to a tile's area, or release the scissor.
    /// Draw own ship and the AIS traffic, over everything.
    ///
    /// After the tiles, and only after: `draw_tiles` leaves the scissor set to
    /// whichever tile it drew last, so anything that follows is clipped to
    /// that one rectangle. Releasing it first is not tidiness — without it the
    /// mariner symbols appear only when the boat happens to be inside the last
    /// tile drawn, which looks exactly like a bug in the AIS layer.
    fn draw_mariner_symbols<'a>(&'a self, render_pass: &mut wgpu::RenderPass<'a>) {
        if self.mariner_count == 0 || debug_render_mode() == 3 {
            return;
        }
        let (Some(renderer), Some(bind_group), Some(buffer)) = (
            &self.symbol_renderer,
            &self.symbol_camera_bind_group,
            &self.mariner_buffer,
        ) else {
            return;
        };
        self.apply_scissor(render_pass, None);
        renderer.set_state(render_pass, bind_group, self.camera_slot_offset(SLOT_MARINER));
        renderer.draw_range(render_pass, buffer, 0, self.mariner_count);
    }

    /// Draw one line batch: an ordinary stroke (an indexed strip through
    /// `stroke`) or an LC() line (instanced segments through the LC
    /// pipeline). `lc_bound` remembers which of the two is set.
    fn draw_line_batch<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        batch: &'a LineBatchGpu,
        stroke: &'a wgpu::RenderPipeline,
        lc_bound: &mut Option<bool>,
    ) {
        if super::debug_skip(if batch.index_buffer.is_some() { "stroke" } else { "lc" }) {
            return;
        }
        render_pass.set_vertex_buffer(0, batch.vertex_buffer.slice(..));
        match &batch.index_buffer {
            Some(indices) => {
                if *lc_bound != Some(false) {
                    render_pass.set_pipeline(stroke);
                    *lc_bound = Some(false);
                }
                render_pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                render_pass.draw_indexed(0..batch.index_count, 0, 0..1);
            }
            None => {
                if *lc_bound != Some(true) {
                    render_pass.set_pipeline(&self.lc_pipeline);
                    *lc_bound = Some(true);
                }
                render_pass.draw(0..6, 0..batch.vertex_count);
            }
        }
    }

    /// Byte offset of a camera slot in the uniform buffer.
    fn camera_slot_offset(&self, slot: usize) -> u32 {
        slot as u32 * self.camera_slot_align
    }

    /// Camera slot offset for entry `i` of the tile draw list, if it got one.
    fn tile_cam(&self, i: usize) -> Option<u32> {
        let slot = SLOT_FIRST_TILE + i;
        (slot < CAMERA_SLOTS).then(|| self.camera_slot_offset(slot))
    }

    /// Fill the camera slots for this frame.
    ///
    /// One slot per draw origin: the fixed ones (global, text, mariner) and
    /// then one per entry of the tile draw list, each re-basing the camera on
    /// that tile's centre. The matrices are made in f64 and only then cast,
    /// which is the whole point — see `Camera::view_projection_relative`.
    fn write_camera_slots(&mut self) {
        let ppm = 1.0 / self.camera.zoom;
        let px_per_point = self.scale_factor.max(0.5);
        let view_size = [self.size.width as f32, self.size.height as f32];
        let anchor = self.camera.position;

        let mut origins = vec![glam::DVec2::ZERO; SLOT_FIRST_TILE];
        origins[SLOT_GLOBAL] = glam::DVec2::ZERO;
        origins[SLOT_TEXT] = self.text_origin;
        origins[SLOT_MARINER] = self.mariner_origin;
        let tiles = self.tile_draw_list.len().min(CAMERA_SLOTS - SLOT_FIRST_TILE);
        if tiles < self.tile_draw_list.len() {
            log::warn!(
                "{} tiles to draw but only {} camera slots; the rest are skipped",
                self.tile_draw_list.len(),
                tiles
            );
        }
        origins.extend(
            self.tile_draw_list[..tiles]
                .iter()
                .map(|(key, _)| key.tile_id.origin()),
        );

        let stride = self.camera_slot_align as usize;
        let size = std::mem::size_of::<Uniforms>();
        let mut bytes = vec![0u8; origins.len() * stride];
        for (i, origin) in origins.iter().enumerate() {
            // Across the date line, on this side of the world.
            let x = crate::render::projection::Projection::nearest_x(origin.x, anchor.x);
            let origin = &glam::DVec2::new(x, origin.y);
            let u = Uniforms {
                view_proj: self.camera.view_projection_relative(*origin).to_cols_array_2d(),
                view_size,
                pixels_per_meter: ppm,
                px_per_point,
                anchor_offset: [
                    (origin.x - anchor.x) as f32,
                    (origin.y - anchor.y) as f32,
                ],
                view_rotation: self.camera.rotation as f32,
                _pad: 0.0,
            };
            bytes[i * stride..i * stride + size].copy_from_slice(bytemuck::bytes_of(&u));
        }
        self.queue.write_buffer(&self.uniform_buffer, 0, &bytes);

        if let Some(ref patterns) = self.pattern_renderer {
            patterns.update_phase(&self.queue, [anchor.x, anchor.y], ppm as f64, px_per_point);
        }
    }

    fn apply_scissor<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        scissor: Option<[u32; 4]>,
    ) {
        match scissor {
            Some([x, y, w, h]) => render_pass.set_scissor_rect(x, y, w, h),
            None => render_pass.set_scissor_rect(0, 0, self.size.width, self.size.height),
        }
    }

    /// The scissor rectangle covering a tile's area on screen, in physical
    /// pixels, or None if it is entirely off-screen.
    fn tile_scissor(&self, tile_id: &TileId) -> Option<[u32; 4]> {
        let b = tile_id.bounds_near(self.camera.position.x);
        // Tilted, a tile is a trapezium on screen, so take the box around all
        // four projected corners rather than two opposite ones.
        let mut x0 = f32::MAX;
        let mut y0 = f32::MAX;
        let mut x1 = f32::MIN;
        let mut y1 = f32::MIN;
        for (wx, wy) in [
            (b.min_x, b.min_y),
            (b.max_x, b.min_y),
            (b.max_x, b.max_y),
            (b.min_x, b.max_y),
        ] {
            let p = self.camera.world_to_screen(wx, wy);
            // Which side of the screen it leaves by is not known here.
            if p == super::camera::Camera::BEHIND {
                return Some([0, 0, self.size.width, self.size.height]);
            }
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        let x0 = x0.floor().max(0.0);
        let y0 = y0.floor().max(0.0);
        let x1 = x1.ceil().min(self.size.width as f32);
        let y1 = y1.ceil().min(self.size.height as f32);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
    }

    fn build_visible_tiles(&mut self) {
        let t_upload = profile_enabled().then(Instant::now);
        // 1. Upload deferred tiles from last frame first
        let mut uploads_this_frame = 0usize;
        const MAX_UPLOADS_PER_FRAME: usize = 64;
        let nodta = self.s52_engine.as_ref().and_then(|e| e.get_color_index("NODTA")).unwrap_or(0) as u32;
        let deferred = std::mem::take(&mut self.deferred_tile_results);
        for response in deferred {
            if response.ppmm != self.effective_ppmm
                || response.settings_generation != self.settings_generation
            {
                continue; // built for a display or settings since changed
            }
            if uploads_this_frame >= MAX_UPLOADS_PER_FRAME {
                self.deferred_tile_results.push(response);
                continue;
            }
            match response.result {
                Ok(packet) => {
                    self.tile_cache.upload(&self.device, packet, self.style_hash);
                    uploads_this_frame += 1;
                    self.needs_redraw = true;
                }
                Err(e) => {
                    log::warn!("Tile {:?} failed: {}", response.tile_id, e);
                    self.tile_cache.upload_failed(&self.device, response.tile_id, self.style_hash, nodta);
                    self.needs_redraw = true;
                }
            }
        }

        // If there are still deferred tiles, request another frame to drain them
        if !self.deferred_tile_results.is_empty() {
            self.needs_redraw = true;
        }

        let unread = self.tile_worker.as_ref().map(|w| w.poll_unread()).unwrap_or_default();
        self.core.note_unread(unread);

        // 2. Poll worker for completed tile packets and upload to GPU (capped)
        if let Some(ref worker) = self.tile_worker {
            let results = worker.poll_results();
            for response in results {
                self.pending_tiles.remove(&response.tile_id);
                if response.ppmm != self.effective_ppmm
                    || response.settings_generation != self.settings_generation
                {
                    continue; // built for a display or settings since changed
                }
                if uploads_this_frame >= MAX_UPLOADS_PER_FRAME {
                    // Defer excess results to next frame (avoid re-building)
                    self.deferred_tile_results.push(response);
                    continue;
                }
                match response.result {
                    Ok(packet) => {
                        self.tile_cache.upload(
                            &self.device,
                            packet,
                            self.style_hash,
                        );
                        uploads_this_frame += 1;
                        self.needs_redraw = true;
                    }
                    Err(e) => {
                    log::warn!("Tile {:?} failed: {}", response.tile_id, e);
                    self.tile_cache.upload_failed(&self.device, response.tile_id, self.style_hash, nodta);
                    self.needs_redraw = true;
                }
                }
            }
        }

        let ms_upload = t_upload.map(|t| t.elapsed().as_micros()).unwrap_or(0);
        let t_select = profile_enabled().then(Instant::now);

        if let Some(ref worker) = self.tile_worker {
            if let Some(answer) = worker.poll_pick() {
                // Only the query still outstanding may open the bubble; an
                // answer to one the user has already dismissed is discarded.
                if self.pick_pending == Some(answer.seq) {
                    self.pick_pending = None;
                    self.pick_shown = answer.seq;
                    self.pick_anchor = Some([answer.position[0], answer.position[1]]);
                    self.pick_objects = answer.objects;
                    self.pick_unread = answer.unread;
                    // Vessels first. A tap that lands on both a ship and the
                    // depth area under it is asking about the ship: the chart
                    // will still be there in a minute and the ship will not.
                    let tolerance =
                        (2.0 * self.effective_ppmm.max(1.0) * self.camera.zoom) as f64;
                    let mut vessels = self.core.picked_vessels(answer.position, tolerance.max(1.0));
                    vessels.append(&mut self.pick_objects);
                    self.pick_objects = vessels;
                    self.needs_redraw = true;
                }
            }
        }

        // 2. Compute zoom level with hysteresis (prevents z-flip on small zoom changes)
        let z = crate::tiles::level_for(self.current_z, zoom_from_camera_raw(self.camera.zoom));
        let prev_z = self.current_z;
        self.current_z = z;

        // If z changed, discard previous-z tiles instead of drawing them as fallback.
        // The fallback rectangles create visible tile-aligned artifacts that diverge
        // badly from OpenCPN.
        if z != prev_z && prev_z != 0 {
            self.previous_visible_tiles.clear();
            self.previous_style_hash = 0;
        }

        let view_bounds = self.camera.visible_bounds_tile();
        self.visible_tiles_cache = if self.camera.tilt > 0.0 {
            // Tilted, one level over the whole footprint would either starve
            // the foreground or build the far half at a detail no pixel can
            // show. Refine by distance instead: `z` stays the level the centre
            // of the screen deserves, and the walk coarsens outward from it.
            let cam = self.camera.clone();
            let footprint = cam.ground_footprint();
            let eye = cam.eye();
            crate::tiles::visible_tiles_lod(
                &view_bounds,
                z.saturating_sub(4).max(crate::tiles::MIN_TILE_Z),
                z,
                &|x, y| cam.ground_mpp_at(x, y),
                &|b| {
                    // Behind the eye is not "far away", it is off the chart:
                    // it would project back onto the screen mirrored. With
                    // `f` the ground direction up the screen, the view
                    // direction is (f sin t, -cos t) from an eye at height
                    // d cos t, so a ground point p is in front when
                    // (p - eye)·f sin t + d cos^2 t > 0. The tile's corner
                    // furthest along f decides.
                    let tilt = cam.tilt as f64;
                    let (st, ct) = (tilt.sin(), tilt.cos());
                    let d = cam.eye_distance();
                    let f = cam.forward();
                    let ahead = [b.min_x, b.max_x]
                        .into_iter()
                        .flat_map(|x| [b.min_y, b.max_y].map(|y| (x - eye.x) * f.x + (y - eye.y) * f.y))
                        .fold(f64::MIN, f64::max);
                    if ahead * st + d * ct * ct <= 0.0 {
                        return false;
                    }
                    tile_meets_footprint(b, &footprint)
                },
            )
        } else if self.camera.rotation != 0.0 {
            // Turned, the box around the view is up to twice its area; keep
            // only the tiles the (equally padded) turned rectangle touches.
            let c = self.camera.position;
            let footprint = self.camera.ground_footprint().map(|p| c + (p - c) * 1.2);
            visible_tiles(&view_bounds, z, 1.2)
                .into_iter()
                .filter(|t| tile_meets_footprint(&t.bounds_near(c.x), &footprint))
                .collect()
        } else {
            visible_tiles(&view_bounds, z, 1.2)
        };

        // Diagnostic logging (first 5 frames only)
        use std::sync::atomic::{AtomicU32, Ordering};
        static FRAME_COUNT: AtomicU32 = AtomicU32::new(0);
        let frame = FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
        if log::log_enabled!(log::Level::Debug) && frame < 5 {
            log::debug!("=== FRAME {} BUILD_VISIBLE_TILES ===", frame);
            log::debug!(
                "  Camera: pos=({:.0},{:.0}), zoom={:.1} m/px",
                self.camera.position.x,
                self.camera.position.y,
                self.camera.zoom
            );
        }

        // Sort tiles by distance to camera center (closest first for faster first-paint)
        let cam_x = self.camera.position.x as f64;
        let cam_y = self.camera.position.y as f64;
        self.visible_tiles_cache.sort_by(|a, b| {
            let a_bounds = a.bounds_near(cam_x);
            let b_bounds = b.bounds_near(cam_x);
            let a_cx = (a_bounds.min_x + a_bounds.max_x) / 2.0;
            let a_cy = (a_bounds.min_y + a_bounds.max_y) / 2.0;
            let b_cx = (b_bounds.min_x + b_bounds.max_x) / 2.0;
            let b_cy = (b_bounds.min_y + b_bounds.max_y) / 2.0;
            let a_dist = (a_cx - cam_x).powi(2) + (a_cy - cam_y).powi(2);
            let b_dist = (b_cx - cam_x).powi(2) + (b_cy - cam_y).powi(2);
            a_dist.partial_cmp(&b_dist).unwrap_or(std::cmp::Ordering::Equal)
        });

        let ms_select = t_select.map(|t| t.elapsed().as_micros()).unwrap_or(0);
        let t_draw = profile_enabled().then(Instant::now);

        // Build the draw list: the tile itself when it is resident, otherwise
        // the nearest resident ancestor clipped to this tile's screen rect.
        self.tile_draw_list.clear();
        let mut with_scissor = Vec::new();
        for tile_id in &self.visible_tiles_cache {
            let key = TileCacheKey::new(*tile_id, self.style_hash);
            if self.tile_cache.contains(&key) {
                self.tile_draw_list.push((key, None));
                continue;
            }
            if let Some(ancestor) =
                nearest_resident_ancestor(*tile_id, |t| {
                    self.tile_cache.contains(&TileCacheKey::new(t, self.style_hash))
                })
            {
                if let Some(rect) = self.tile_scissor(tile_id) {
                    with_scissor.push((TileCacheKey::new(ancestor, self.style_hash), Some(rect)));
                }
            }
        }
        // The stand-ins first: on a turned chart the box round a tile laps
        // over its neighbours, which are the real thing.
        self.tile_draw_list.splice(0..0, with_scissor);

        let ms_draw = t_draw.map(|t| t.elapsed().as_micros()).unwrap_or(0);
        let t_missing = profile_enabled().then(Instant::now);

        // 3. Find missing tiles not in cache AND not already requested from worker
        // All of them go into one request, those asked for before included:
        // a request replaces the last, and asking for the rest alone dropped
        // the first ones as often as it added others.
        let mut missing = Vec::new();
        let mut new = 0;
        let now = Instant::now();
        for tile_id in &self.visible_tiles_cache {
            let key = TileCacheKey::new(*tile_id, self.style_hash);
            if (!self.tile_cache.contains(&key) || self.tile_cache.has_failed(&key))
                && !self.tile_cache.is_known_empty(&key)
                && !self.tile_cache.failed_recently(&key, now)
            {
                if self.pending_tiles.contains(tile_id) {
                    missing.push(*tile_id);
                    continue;
                }
                // Each asks the whole catalogue what covers it, here on the
                // main thread; the rest wait for the next frame.
                if new >= Self::MAX_NEW_TILES_PER_FRAME {
                    continue;
                }
                // Quick pre-filter: skip tiles with no scale-appropriate charts.
                // Must match the builder's selection (charts_for_tile_scaled).
                if let Some(ref catalog) = self.core.catalog {
                    let tile_bounds = tile_id.bounds();
                    let tile_scale_denom =
                        crate::tiles::tile_scale_denominator(*tile_id, self.effective_ppmm as f64);
                    if catalog
                        .charts_for_tile_scaled(&tile_bounds, tile_scale_denom)
                        .is_empty()
                    {
                        self.tile_cache.mark_empty(&key);
                        continue;
                    }
                }
                missing.push(*tile_id);
                new += 1;
            }
        }

        let ms_missing = t_missing.map(|t| t.elapsed().as_micros()).unwrap_or(0);
        if profile_enabled() && (ms_upload + ms_select + ms_draw + ms_missing) > 2000 {
            log::info!(
                "profile.bvt_breakdown: upload={}us select={}us drawlist={}us missing={}us candidates={}",
                ms_upload, ms_select, ms_draw, ms_missing, self.visible_tiles_cache.len()
            );
        }

        // 4. Send missing tiles to background worker
        if new > 0 {
            if let Some(ref worker) = self.tile_worker {
                let view_params = crate::tiles::worker::ViewParams {
                    meters_per_pixel: self.camera.zoom,
                    ppmm: self.effective_ppmm,
                    width_px: self.size.width as f32,
                    height_px: self.size.height as f32,
                    center_x: self.camera.position.x as f32,
                    center_y: self.camera.position.y as f32,
                };
                // A new request supersedes the last, and the worker abandons
                // whatever of it has not started. Those tiles never report
                // back, so anything still marked pending from the previous
                // generation has to be released or it would never be requested
                // again — a permanent hole in the map.
                self.pending_tiles.clear();
                for tid in &missing {
                    self.pending_tiles.insert(*tid);
                }
                let boat = self.core.fleet.own.position().map(|(lat, lon)| {
                    let (x, y) = crate::render::projection::Projection::to_mercator(lat, lon);
                    [x, y]
                });
                worker.request_tiles(missing, view_params, boat);
            }
        }

        if tile_debug_enabled() {
            let (mut res, mut pend, mut empty, mut other) = (0, 0, 0, 0);
            let mut empties = Vec::new();
            for t in &self.visible_tiles_cache {
                let k = TileCacheKey::new(*t, self.style_hash);
                if self.tile_cache.contains(&k) {
                    res += 1;
                } else if self.pending_tiles.contains(t) {
                    pend += 1;
                } else if self.tile_cache.is_known_empty(&k) {
                    empty += 1;
                    empties.push(format!("z{}/{}/{}", t.z, t.x, t.y));
                } else {
                    other += 1;
                }
            }
            log::warn!(
                "TILES visible={} resident={} pending={} empty={} unknown={} drawn={} empties=[{}]",
                self.visible_tiles_cache.len(),
                res, pend, empty, other,
                self.tile_draw_list.len(),
                empties.join(",")
            );
        }

        // 5. Evict tiles over budget
        // Touch every tile this frame will draw before evicting, so the LRU
        // is ordered by use rather than by upload age — without this it was
        // pure FIFO, and the tiles most likely to be thrown away were the
        // ones on screen longest, i.e. exactly what the user is looking at.
        let drawing: Vec<TileCacheKey> = self.tile_draw_list.iter().map(|(k, _)| *k).collect();
        for key in &drawing {
            self.tile_cache.touch(key);
        }
        self.tile_cache.evict_to_budget_keeping(&drawing);
    }

    /// Draw tiles using cached visible_tiles from build_visible_tiles()
    fn build_global_text_buffers(&mut self) {
        use crate::render::{
            text_layout::{declutter_and_layout_labels_ex, declutter_soundings},
        };
        use wgpu::util::DeviceExt;

        let mut all_soundings = Vec::new();
        let mut all_labels = Vec::new();

        // Tile packets hold positions relative to their own tile's centre.
        // Gathered here into one buffer, they are re-based on a single text
        // origin — the camera position — with the shift taken in f64 so
        // nothing is lost; the text slot then draws them with the camera
        // re-based on the same origin.
        let origin = self.camera.position;
        self.text_origin = origin;
        for tile_id in &self.visible_tiles_cache {
            let key = crate::tiles::cache::TileCacheKey::new(*tile_id, self.style_hash);
            if let Some(buffers) = self.tile_cache.get(&key) {
                let (x, y) = tile_id.bounds_near(origin.x).center();
                let shift = glam::DVec2::new(x, y) - origin;
                let rebase = |p: [f32; 2]| {
                    [(shift.x + p[0] as f64) as f32, (shift.y + p[1] as f64) as f32]
                };
                all_soundings.extend(buffers.text_instances.iter().map(|s| {
                    let mut s = *s;
                    s.position = rebase(s.position);
                    s
                }));
                all_labels.extend(buffers.label_candidates.iter().map(|l| {
                    let mut l = l.clone();
                    l.position = rebase(l.position);
                    l
                }));
            }
        }

        declutter_soundings(&mut all_soundings, &self.camera, origin);
        // S-52 portrays soundings with the presentation library's digit
        // symbols. Manx can, and does under MANX_SOUNDING_SYMBOLS=1, but
        // the raster atlas is too coarse to magnify — see
        // `text_layout::sounding_symbols_enabled`.
        let use_symbols = crate::render::text_layout::sounding_symbols_enabled();
        let sounding_symbols = if use_symbols {
            crate::render::text_layout::layout_sounding_symbols(&all_soundings)
        } else {
            Vec::new()
        };
        let sounding_glyphs = if use_symbols {
            Vec::new()
        } else {
            crate::render::text_layout::layout_sounding_labels(&all_soundings)
        };
        // Scale-aware ShowImportantTextOnly: suppress dis >= 20 labels (place
        // names, light descriptions) only at overview zooms. Once zoomed into
        // harbour/approach detail (z >= 14) show them, matching OpenCPN. Mirrors
        // the builder-side TileBuilder::TEXT_DETAIL_ZOOM gate.
        let important_only = self
            .s52_engine
            .as_ref()
            .map(|e| e.settings.show_important_text_only)
            .unwrap_or(false)
            && crate::tiles::zoom_from_camera(self.camera.zoom) < 14;
        let mut decluttered_labels =
            declutter_and_layout_labels_ex(&all_labels, &self.camera, origin, important_only);
        decluttered_labels.extend(sounding_glyphs);

        self.global_text_buffer = None;
        self.global_text_count = 0;

        self.global_sounding_buffer = None;
        self.global_sounding_count = sounding_symbols.len() as u32;
        if self.global_sounding_count > 0 {
            self.global_sounding_buffer =
                Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("Global Sounding Symbol Buffer"),
                    contents: bytemuck::cast_slice(&sounding_symbols),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                }));
        }

        self.global_label_buffer = None;
        self.global_label_count = decluttered_labels.len() as u32;
        if self.global_label_count > 0 {
            self.global_label_buffer = Some(self.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("Global Label Buffer"),
                contents: bytemuck::cast_slice(&decluttered_labels),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            }));
        }
    }

    /// Record what the draw pass actually issued for a tile.
    ///
    /// The scene dump (`manx --dump-scene`) proves what the *builder*
    /// decided; this proves what the *renderer* did with it. Between them sits
    /// upload, cache residency and per-priority slicing — where geometry that
    /// exists in a tile packet can still never reach the screen.
    fn log_draw(&self, rec: serde_json::Value) {
        if let Some(log) = &self.draw_log {
            log.borrow_mut().push(rec);
        }
    }

    fn draw_tiles<'a>(&'a self, render_pass: &mut wgpu::RenderPass<'a>, line_style_offsets: &HashMap<LineStyleKey, u32>) {
        use std::sync::atomic::{AtomicU32, Ordering};
        // The dump is a record of *this* frame. Keeping every frame's records
        // grew without bound in a live session, and buried the captured frame
        // under a hundred warm-up ones in a MANX_SHOT dump.
        if let Some(log) = &self.draw_log {
            log.borrow_mut().clear();
        }
        static DRAW_FRAME_COUNT: AtomicU32 = AtomicU32::new(0);
        let draw_frame = DRAW_FRAME_COUNT.fetch_add(1, Ordering::Relaxed);
        let debug_mode = debug_render_mode();

        // === Priority-ordered drawing ===
        // S-52 requires interleaved draw order: for each priority level (0-9),
        // draw areas → patterns → lines → symbols, then text on top.

        // Pre-collect and sort all line batches by priority
        let mut legacy_draws: Vec<(&LineBatchGpu, LineStyleKey, Option<[u32; 4]>, u32)> = Vec::new();
        for (i, (key, scissor)) in self.tile_draw_list.iter().enumerate() {
            let Some(cam) = self.tile_cam(i) else { continue };
            if let Some(buffers) = self.tile_cache.get(key) {
                for batch in &buffers.line_batches {
                    if batch.vertex_count > 0 {
                        legacy_draws.push((batch, batch.key.style.clone(), *scissor, cam));
                    }
                }
            }
        }
        legacy_draws.sort_by(|a, b| a.0.key.cmp(&b.0.key));

        let mut drew_tiles = 0usize;
        let mut drew_line_batches = 0usize;
        let mut uniform_updates = 0usize;
        let mut drew_symbols = 0u32;
        let mut symbol_draw_calls = 0u32;
        let mut line_index_count = 0u32;
        let mut line_vertex_count = 0u32;
        let mut last_style: Option<LineStyleKey> = None;

        // Pre-compute line batch index ranges per priority
        let mut legacy_prio_ranges: [(usize, usize); 10] = [(0, 0); 10];
        {
            let mut start = 0;
            for prio in 0..10u8 {
                let end = legacy_draws.partition_point(|(b, _, _, _)| b.key.disp_prio <= prio);
                legacy_prio_ranges[prio as usize] = (start, end);
                start = end;
            }
        }

        if self.draw_log.is_some() {
            for tile_id in &self.visible_tiles_cache {
                let key = TileCacheKey::new(*tile_id, self.style_hash);
                match self.tile_cache.get(&key) {
                    Some(b) => self.log_draw(serde_json::json!({
                        "record": "tile",
                        "tile": [tile_id.z, tile_id.x, tile_id.y],
                        "resident": true,
                        "area_vertex_offsets": b.area_priority_offsets,
                        "bg_area_vertex_offsets": b.bg_area_priority_offsets,
                        "line_batches": b.line_batches.len(),
                    })),
                    None => self.log_draw(serde_json::json!({
                        "record": "tile",
                        "tile": [tile_id.z, tile_id.x, tile_id.y],
                        "resident": false,
                        "note": "visible but not in the GPU tile cache — nothing of it is drawn",
                    })),
                }
            }
        }

        // MANX_MAX_PRIO=<n> stops the draw loop after priority n. Bisecting
        // the priority stack is the fastest way to find which layer is painting
        // over another: the scene dump says what *should* be there, this says
        // which pass removed it.
        let max_prio: u8 = std::env::var("MANX_MAX_PRIO")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(9);

        for priority in 0..10u8 {
            if priority > max_prio {
                break;
            }
            let p = priority as usize;

            // --- Background areas at this priority (stencil test: pass when stencil==0) ---
            render_pass.set_pipeline(&self.bg_pipeline);
            render_pass.set_stencil_reference(0);
            for (i, (key, scissor)) in self.tile_draw_list.iter().enumerate() {
                let Some(cam) = self.tile_cam(i) else { continue };
                if let Some(buffers) = self.tile_cache.get(key) {
                    self.apply_scissor(render_pass, *scissor);
                    if let Some(ref bg_buf) = buffers.bg_area_buffer {
                        let start = buffers.bg_area_priority_offsets[p];
                        let end = buffers.bg_area_priority_offsets[p + 1];
                        if end > start && !super::debug_skip("bg") {
                            render_pass.set_bind_group(0, &self.uniform_bind_group, &[cam]);
                            render_pass.set_vertex_buffer(0, bg_buf.slice(..));
                            render_pass.draw(start..end, 0..1);
                            drew_tiles += 1;
                        }
                    }
                }
            }

            // --- Foreground areas at this priority (no stencil test) ---
            render_pass.set_pipeline(&self.pipeline);
            for (i, (key, scissor)) in self.tile_draw_list.iter().enumerate() {
                let Some(cam) = self.tile_cam(i) else { continue };
                if let Some(buffers) = self.tile_cache.get(key) {
                    self.apply_scissor(render_pass, *scissor);
                    let start = buffers.area_priority_offsets[p];
                    let end = buffers.area_priority_offsets[p + 1];
                    if end > start && !super::debug_skip("area") {
                        render_pass.set_bind_group(0, &self.uniform_bind_group, &[cam]);
                        render_pass.set_vertex_buffer(0, buffers.area_buffer.slice(..));
                        render_pass.draw(start..end, 0..1);
                        drew_tiles += 1;
                        self.log_draw(serde_json::json!({
                            "record": "draw", "kind": "area-fg",
                            "tile": [key.tile_id.z, key.tile_id.x, key.tile_id.y],
                            "fallback": scissor.is_some(),
                            "priority": priority, "vertices": end - start,
                        }));
                    }
                }
            }

            // --- Patterns at this priority (bg then fg) ---
            if let (Some(ref pattern_renderer), Some(ref pattern_bind_group), false) =
                (&self.pattern_renderer, &self.pattern_camera_bind_group, super::debug_skip("pattern"))
            {
                let mut bg_pattern_state_set = false;
                let mut fg_pattern_state_set = false;
                for (i, (key, scissor)) in self.tile_draw_list.iter().enumerate() {
                    let Some(cam) = self.tile_cam(i) else { continue };
                    if let Some(buffers) = self.tile_cache.get(key) {
                        self.apply_scissor(render_pass, *scissor);
                        // Draw bg patterns
                        if let Some(ref bg_pat_buf) = buffers.bg_pattern_buffer {
                            let start = buffers.bg_pattern_priority_offsets[p];
                            let end = buffers.bg_pattern_priority_offsets[p + 1];
                            if end > start {
                                if !bg_pattern_state_set {
                                    pattern_renderer
                                        .set_background_state(render_pass, pattern_bind_group, cam);
                                    render_pass.set_stencil_reference(0);
                                    bg_pattern_state_set = true;
                                    fg_pattern_state_set = false;
                                }
                                render_pass.set_bind_group(0, pattern_bind_group, &[cam]);
                                pattern_renderer.draw_range(
                                    render_pass,
                                    bg_pat_buf,
                                    start,
                                    end - start,
                                );
                            }
                        }
                        // Draw fg patterns
                        if let Some(ref pattern_buffer) = buffers.pattern_buffer {
                            let start = buffers.pattern_priority_offsets[p];
                            let end = buffers.pattern_priority_offsets[p + 1];
                            if end > start {
                                if !fg_pattern_state_set {
                                    pattern_renderer.set_state(render_pass, pattern_bind_group, cam);
                                    fg_pattern_state_set = true;
                                    bg_pattern_state_set = false;
                                }
                                render_pass.set_bind_group(0, pattern_bind_group, &[cam]);
                                pattern_renderer.draw_range(
                                    render_pass,
                                    pattern_buffer,
                                    start,
                                    end - start,
                                );
                            }
                        }
                    }
                }
            }

            // --- Lines at this priority ---
            // Legacy draws are sorted by LineBatchKey which puts bg before fg.
            // Split the range into bg and fg sub-ranges.
            let (l_start, l_end) = if super::debug_skip("line") { (0, 0) } else { legacy_prio_ranges[p] };

            // Find the split point: bg batches (is_background=true) sort first
            let bg_end = legacy_draws[l_start..l_end]
                .partition_point(|(b, _, _, _)| b.key.is_background)
                + l_start;

            // Background lines (stencil test: pass when stencil==0)
            if bg_end > l_start {
                let mut lc_bound = None;
                render_pass.set_stencil_reference(0);
                for (batch, style_key, scissor, cam) in &legacy_draws[l_start..bg_end] {
                    if last_style.as_ref() != Some(style_key) {
                        last_style = Some(style_key.clone());
                        uniform_updates += 1;
                    }
                    // No slot, no draw: another style's uniforms would draw it
                    // wrong, and an ordinary stroke's through the LC shader
                    // would divide by a zero advance.
                    let Some(&offset) = line_style_offsets.get(style_key) else { continue };
                    self.apply_scissor(render_pass, *scissor);
                    render_pass.set_bind_group(0, &self.uniform_bind_group, &[*cam]);
                    render_pass.set_bind_group(1, &self.line_bind_group, &[offset]);
                    self.draw_line_batch(render_pass, batch, &self.bg_line_pipeline, &mut lc_bound);
                    drew_line_batches += 1;
                    line_index_count += batch.index_count;
                    line_vertex_count += batch.vertex_count;
                }
            }

            // Foreground lines (no stencil test)
            if l_end > bg_end {
                let mut lc_bound = None;
                for (batch, style_key, scissor, cam) in &legacy_draws[bg_end..l_end] {
                    if last_style.as_ref() != Some(style_key) {
                        last_style = Some(style_key.clone());
                        uniform_updates += 1;
                    }
                    // No slot, no draw: another style's uniforms would draw it
                    // wrong, and an ordinary stroke's through the LC shader
                    // would divide by a zero advance.
                    let Some(&offset) = line_style_offsets.get(style_key) else { continue };
                    self.apply_scissor(render_pass, *scissor);
                    render_pass.set_bind_group(0, &self.uniform_bind_group, &[*cam]);
                    render_pass.set_bind_group(1, &self.line_bind_group, &[offset]);
                    self.draw_line_batch(render_pass, batch, &self.line_pipeline, &mut lc_bound);
                    drew_line_batches += 1;
                    line_index_count += batch.index_count;
                    line_vertex_count += batch.vertex_count;
                }
            }

            // --- Light sector arcs and legs at this priority ---
            // After the lines, as they were when they were line batches.
            let mut sector_pipeline_set = false;
            for (i, (key, scissor)) in self.tile_draw_list.iter().enumerate() {
                let Some(cam) = self.tile_cam(i) else { continue };
                let Some(buffers) = self.tile_cache.get(key) else { continue };
                let Some(ref buf) = buffers.sector_buffer else { continue };
                let start = buffers.sector_priority_offsets[p];
                let end = buffers.sector_priority_offsets[p + 1];
                if end > start && !super::debug_skip("sector") {
                    if !sector_pipeline_set {
                        self.sector_renderer.set_pipeline(render_pass);
                        sector_pipeline_set = true;
                    }
                    self.apply_scissor(render_pass, *scissor);
                    render_pass.set_bind_group(0, &self.uniform_bind_group, &[cam]);
                    self.sector_renderer.draw_range(render_pass, buf, start, end - start);
                }
            }

            // --- Symbols at this priority ---
            if let (Some(ref symbol_renderer), Some(ref symbol_bind_group)) =
                (&self.symbol_renderer, &self.symbol_camera_bind_group)
            {
                if debug_mode == 3 && priority == 0 {
                    symbol_renderer.render_atlas_debug(
                        render_pass,
                        symbol_bind_group,
                        self.camera_slot_offset(SLOT_GLOBAL),
                    );
                    symbol_draw_calls = 1;
                } else if debug_mode != 3 && !super::debug_skip("symbol") {
                    let mut symbol_state_set = false;
                    for (i, (key, scissor)) in self.tile_draw_list.iter().enumerate() {
                        let Some(cam) = self.tile_cam(i) else { continue };
                        if let Some(buffers) = self.tile_cache.get(key) {
                            self.apply_scissor(render_pass, *scissor);
                            if let Some(ref symbol_buffer) = buffers.symbol_buffer {
                                let start = buffers.symbol_priority_offsets[p];
                                let end = buffers.symbol_priority_offsets[p + 1];
                                if end > start {
                                    if !symbol_state_set {
                                        symbol_renderer.set_state(render_pass, symbol_bind_group, cam);
                                        symbol_state_set = true;
                                    }
                                    render_pass.set_bind_group(0, symbol_bind_group, &[cam]);
                                    symbol_renderer.draw_range(
                                        render_pass,
                                        symbol_buffer,
                                        start,
                                        end - start,
                                    );
                                    drew_symbols += end - start;
                                    symbol_draw_calls += 1;
                                }
                            }
                        }
                    }
                }
            }
        } // end priority loop

        if log::log_enabled!(log::Level::Debug) && (draw_frame < 5 || draw_frame % 120 == 0) {
            let cached = self.visible_tiles_cache.iter().filter(|t| {
                self.tile_cache.contains(&TileCacheKey::new(**t, self.style_hash))
            }).count();
            log::debug!(
                "draw_tiles: visible={}, cached={}, area_draws={}, line_batches={} uniform_updates={} symbols={}",
                self.visible_tiles_cache.len(),
                cached,
                drew_tiles,
                drew_line_batches,
                uniform_updates,
                drew_symbols,
            );
        }
        if debug_mode != 0 {
            log::info!(
                "debug_render: tile lines vertices={} indices={} batches={} symbols={} draws={} mode={}",
                line_vertex_count,
                line_index_count,
                drew_line_batches,
                drew_symbols,
                symbol_draw_calls,
                debug_mode
            );
        }

        // 4) Text (soundings)
        if let (Some(ref text_renderer), Some(ref text_bind_group)) =
            (&self.text_renderer, &self.text_camera_bind_group)
        {
            if let Some(ref text_buffer) = self.global_text_buffer {
                if self.global_text_count > 0 && !super::debug_skip("text") {
                    text_renderer.render_with_buffer(
                        render_pass,
                        text_bind_group,
                        self.camera_slot_offset(SLOT_TEXT),
                        text_buffer,
                        self.global_text_count,
                    );
                    if log::log_enabled!(log::Level::Debug) && draw_frame < 5 {
                        log::debug!("draw_tiles: text_drew={}", self.global_text_count);
                    }
                }
            }
        }

        // The global passes below are not per-tile; release any scissor the
        // hole-filling draws left set.
        self.apply_scissor(render_pass, None);

        // 4b) Soundings, as S-52 digit symbols
        if let (Some(ref symbol_renderer), Some(ref symbol_bind_group), Some(ref buf)) = (
            &self.symbol_renderer,
            &self.symbol_camera_bind_group,
            &self.global_sounding_buffer,
        ) {
            if self.global_sounding_count > 0 && !super::debug_skip("text") {
                symbol_renderer.render_with_buffer(
                    render_pass,
                    symbol_bind_group,
                    self.camera_slot_offset(SLOT_TEXT),
                    buf,
                    self.global_sounding_count,
                );
            }
        }

        // 5) Labels (non-numeric text)
        if let (Some(ref label_renderer), Some(ref label_bind_group)) =
            (&self.label_renderer, &self.label_camera_bind_group)
        {
            if let Some(ref label_buffer) = self.global_label_buffer {
                if self.global_label_count > 0 && !super::debug_skip("label") {
                    label_renderer.render_with_buffer(
                        render_pass,
                        label_bind_group,
                        self.camera_slot_offset(SLOT_TEXT),
                        label_buffer,
                        self.global_label_count,
                    );
                    if log::log_enabled!(log::Level::Debug) && draw_frame < 5 {
                        log::debug!("draw_tiles: labels_drew={}", self.global_label_count);
                    }
                }
            }
        }

    }

    /// Create the UI. Separate from `new` because it needs the window.
    ///
    /// `MANX_UI=0` leaves it out entirely, which is how the parity captures
    /// get a frame of chart with no interface over it.
    pub fn init_ui(&mut self) {
        if std::env::var("MANX_UI").is_ok_and(|v| v == "0") {
            return;
        }
        if self.ui.is_none() {
            self.ui = Some(crate::render::ui::Ui::new(
                &self.device,
                &self.window,
                self.config.format,
            ));
            self.core.eye = self.looking_at();
            self.core.start();
            // `MANX_PICK=lat,lon` taps the chart at startup, so the object
            // bubble can be captured without a click.
            if let Ok(at) = std::env::var("MANX_PICK") {
                let parts: Vec<f64> = at.split(',').filter_map(|v| v.trim().parse().ok()).collect();
                if parts.len() == 2 {
                    let (x, y) = crate::render::projection::Projection::to_mercator(parts[0], parts[1]);
                    self.pick_at_world(x, y);
                }
            }
        }
    }

    /// Offer a window event to the UI first. `true` means it was consumed and
    /// the chart must ignore it.
    ///
    /// Also honours egui's request for a repaint, which is not optional. egui
    /// asks for one on every pointer move, and its idea of what the pointer is
    /// over is whatever the last frame computed. Skip the repaints and that
    /// answer goes stale: the cursor sits on a text field while egui still
    /// believes it is over the chart, so the click falls through and drops a
    /// pin. Hover highlights, tooltips and cursor shapes all die the same way.
    pub fn ui_on_window_event(&mut self, event: &winit::event::WindowEvent) -> bool {
        let window = self.window.clone();
        match self.ui {
            Some(ref mut ui) => {
                let response = ui.on_window_event(&window, event);
                if response.repaint {
                    self.needs_redraw = true;
                }
                response.consumed
            }
            None => false,
        }
    }

    /// Is this physical-pixel position covered by the interface? For touch,
    /// where there is no hovering pointer to ask about.
    pub fn ui_covers(&self, x: f32, y: f32) -> bool {
        self.ui.as_ref().is_some_and(|u| u.covers(x, y))
    }

    /// Esc: back out of whatever is most in the way — the info bubble, then
    /// an armed planner pin, then route editing, then an open window.
    /// Answers whether it did anything.
    pub fn escape(&mut self) -> bool {
        if self.core.views.note.take().is_some() {
            self.needs_redraw = true;
            return true;
        }
        if self.pick_active() {
            self.dismiss_pick();
            return true;
        }
        self.core.escape_window()
    }

    /// A tap on the chart, from mouse or finger.
    ///
    /// An armed planner pin or an open route editor takes the tap even while
    /// the info bubble is up — the user asked for that tap deliberately, and
    /// losing it to "close the bubble" left the pin armed and the waypoint
    /// unplaced. Otherwise a tap with the bubble open closes it, the usual
    /// tap-away of a popover, and a tap with nothing open asks what is there.
    ///
    /// A note half written stays: only Save, Cancel or Esc end it.
    pub fn tap_at_screen(&mut self, x: f32, y: f32) {
        if self.note_unsaved() {
            return;
        }
        let world = self.camera.screen_to_world(x, y);
        let (wx, wy) = (world.x as f64, world.y as f64);
        let (lat, lon) = crate::render::projection::Projection::to_wgs84(wx, wy);
        let at = crate::geo::LatLon::new(lat, lon);
        let hit = self.route_edit_hit(x, y).map(|(id, _, hit)| (id, hit));
        if self.core.plan_pick_fill(at) || self.core.route_edit_tap(hit, at) {
            self.dismiss_pick();
            return;
        }
        if self.pick_active() {
            self.dismiss_pick();
            return;
        }
        let chart = self.chart_view();
        let notes = self.core.notes();
        let finger = egui::pos2(x / chart.ppp, y / chart.ppp);
        match crate::render::ui_notes::hit(&chart, &notes, finger).and_then(|id| notes.iter().find(|n| n.id == id)) {
            Some(note) => {
                let (x, y) = crate::render::projection::Projection::to_mercator(note.at.lat, note.at.lon);
                self.pick_name = None;
                self.ask_chart(x, y);
                self.pick_note = Some(note.id);
            }
            None => self.pick_at_world(world.x, world.y),
        }
    }

    /// A note half written keeps its card, and its words, until Save, Cancel
    /// or Esc: no other card takes its place.
    fn note_unsaved(&self) -> bool {
        self.core.views.note.as_ref().is_some_and(|n| n.unsaved())
    }

    /// Ask what chart objects are under a screen position, for the info bubble.
    ///
    /// The answer comes back from the tile worker, which already holds the
    /// parsed cells. The tolerance is a fixed number of screen pixels turned
    /// into metres, so clicking near a buoy finds it at any zoom.
    pub fn pick_at_screen(&mut self, x: f32, y: f32) {
        let world = self.camera.screen_to_world(x, y);
        self.pick_at_world(world.x, world.y);
    }

    /// As [`pick_at_screen`](Self::pick_at_screen), for a position already in
    /// Mercator metres. Used by `MANX_PICK` so a capture can show the bubble.
    pub fn pick_at_world(&mut self, x: f64, y: f64) {
        let x = crate::render::projection::Projection::nearest_x(x, 0.0);
        // An armed planner pin claims the tap first — it is a deliberate
        // one-shot — then an open route editor, which is a standing mode.
        // Only if neither wants it does the tap ask "what is that?".
        let (lat, lon) = crate::render::projection::Projection::to_wgs84(x, y);
        let at = crate::geo::LatLon::new(lat, lon);
        if self.core.plan_pick_fill(at) {
            return;
        }
        if self.core.route_edit_append(at) {
            return;
        }
        self.pick_name = None;
        self.ask_chart(x, y);
    }

    /// What is charted at a position; the answer opens the card.
    fn ask_chart(&mut self, x: f64, y: f64) {
        if self.note_unsaved() {
            return;
        }
        // A fingertip is about 9 mm across; a mouse pointer is exact. Sizing
        // the tolerance in millimetres rather than pixels makes the same tap
        // work on a plotter's touchscreen and on a desktop, at any density.
        let radius_px = 2.0 * self.effective_ppmm.max(1.0);
        self.pick_anchor = None;
        self.pick_note = None;
        self.core.views.note = None;
        self.pick_objects.clear();
        if let Some(ref worker) = self.tile_worker {
            self.pick_pending = Some(worker.request_pick(
                [x, y],
                (radius_px * self.camera.zoom) as f64,
            ));
        }
        self.needs_redraw = true;
    }

    /// The planner's endpoints, projected for the pins. Same discipline as
    /// [`routes_display`](crate::core::Core::routes_display): runs before the frame takes
    /// Is a query still with the worker?
    pub fn pick_in_flight(&self) -> bool {
        self.pick_pending.is_some()
    }

    /// Close the info bubble.
    pub fn dismiss_pick(&mut self) {
        if self.note_unsaved() {
            return;
        }
        // Also drops any answer still in flight, or a query the user cancelled
        // would re-open the bubble when it landed.
        self.pick_pending = None;
        self.pick_name = None;
        self.pick_note = None;
        self.core.views.note = None;
        if self.pick_anchor.is_some() {
            self.pick_anchor = None;
            self.pick_objects.clear();
            self.needs_redraw = true;
        }
    }

    /// Is the info bubble showing?
    pub fn pick_active(&self) -> bool {
        self.pick_anchor.is_some() || self.pick_pending.is_some()
    }

    /// Put the Display window's choices into effect: the palette at once,
    /// and the mariner's settings in both engines, starting the tiles over
    /// when they changed. Safe to call often — nothing happens when nothing
    /// changed.
    pub fn apply_display(&mut self) {
        let ui = &self.core.views;
        self.ui_zoom = ui.display.size.factor();
        let display = ui.display.clone();
        let draft = ui.boat.draft_m;
        if std::env::var("MANX_PALETTE").is_err()
            && self.palette_name.as_deref() != Some(display.palette.table())
        {
            self.switch_palette(display.palette.table());
        }
        let Some(ref engine) = self.s52_engine else { return };
        let base = crate::s52::MarinerSettings::from_env();
        let settings = display.apply(&base, draft);
        if engine.settings == settings {
            return;
        }
        if let Some(ref mut engine) = self.s52_engine {
            engine.set_settings(settings.clone());
        }
        self.settings_generation += 1;
        if let Some(ref worker) = self.tile_worker {
            worker.set_settings(settings, self.settings_generation);
        }
        self.tile_cache.clear();
        self.pending_tiles.clear();
        self.deferred_tile_results.clear();
        self.needs_redraw = true;
    }

    /// Move and zoom the chart so these Mercator points are all on it, with
    /// some sea round them.
    fn fit_points(&mut self, points: &[crate::geo::LatLon]) {
        let to_world = |p: &crate::geo::LatLon| {
            let (x, y) = crate::render::projection::Projection::to_mercator(p.lat, p.lon);
            [x, y]
        };
        let pts: Vec<[f64; 2]> = points.iter().map(to_world).collect();
        if pts.is_empty() {
            return;
        }
        let (mut lo, mut hi) = ([f64::MAX; 2], [f64::MIN; 2]);
        let mut x = pts[0][0];
        for p in &pts {
            // Each beside the one before, so a passage over the date line is
            // not a trip round the world.
            x = crate::render::projection::Projection::nearest_x(p[0], x);
            let p = [x, p[1]];
            for i in 0..2 {
                lo[i] = lo[i].min(p[i]);
                hi[i] = hi[i].max(p[i]);
            }
        }
        self.release_follow();
        self.camera.position = glam::DVec2::new((lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0);
        let (w, h) = (self.camera.viewport_width as f64, self.camera.viewport_height as f64);
        let zoom = ((hi[0] - lo[0]) / w).max((hi[1] - lo[1]) / h) * 1.3;
        self.camera.zoom = (zoom as f32).clamp(crate::render::camera::MIN_METRES_PER_PIXEL * 20.0, self.camera.widest());
        self.needs_redraw = true;
    }

    /// The watch with nothing drawn: Manx is in the background, where an
    /// anchor that drags must be heard all the same.
    pub fn keep_watch(&mut self) {
        if self.core.poll_signalk() {
            self.follow_boat();
        }
        self.core.update_watch();
    }

    /// How the chart is being looked at, for whatever is drawn over it.
    fn chart_view(&self) -> crate::render::chart_view::ChartView {
        crate::render::chart_view::ChartView { camera: self.camera.clone(), ppp: self.points_scale() }
    }

    /// Rebuild the mariner symbol buffer from where the boats now are.
    ///
    /// Called each frame the fleet changed. The buffer only grows: a harbour
    /// that briefly shows forty targets should not reallocate every frame
    /// afterwards as they come and go.
    fn update_mariner_symbols(&mut self) {
        let Some(symbols) = self.mariner_symbols else {
            return;
        };
        let origin = self.camera.position;
        self.mariner_origin = origin;
        let instances = crate::render::mariner::instances(
            &self.core.fleet,
            &symbols,
            [origin.x, origin.y],
        );
        self.mariner_count = instances.len() as u32;
        if instances.is_empty() {
            return;
        }

        let bytes: &[u8] = bytemuck::cast_slice(&instances);
        let needed = bytes.len() as u64;
        let big_enough = self
            .mariner_buffer
            .as_ref()
            .is_some_and(|b| b.size() >= needed);
        if !big_enough {
            use wgpu::util::DeviceExt;
            self.mariner_buffer = Some(self.device.create_buffer_init(
                &wgpu::util::BufferInitDescriptor {
                    label: Some("mariner symbols"),
                    contents: bytes,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                },
            ));
        } else if let Some(ref buffer) = self.mariner_buffer {
            self.queue.write_buffer(buffer, 0, bytes);
        }
    }

    /// Keep the boat in the middle, when that is asked for.
    fn follow_boat(&mut self) {
        self.following = false;
        if self.core.views.instruments.follow {
            self.recentre_on_boat();
        }
    }

    /// Put the boat in the middle of the chart. Only while the fix is fresh:
    /// a chart that keeps recentring on a dead position is worse than one
    /// that stays put and lets the stale marker drift off.
    fn recentre_on_boat(&mut self) {
        let Some((lat, lon)) = self.core.fleet.own.position() else { return };
        let fresh = self.core
            .fleet
            .own
            .get("navigation.position")
            .is_some_and(|r| !r.is_stale());
        if fresh {
            let (x, y) = crate::render::projection::Projection::to_mercator(lat, lon);
            self.camera.position = glam::DVec2::new(x, y);
            self.following = true;
        }
    }

    /// Turn following on or off, from the button on the chart or the `C` key.
    /// On means now, not at the next position report.
    pub fn set_follow(&mut self, on: bool) {
        self.act(UiAction::FollowSet { on });
    }

    /// Which way up the chart is drawn, from the button on the chart or `H`.
    pub fn set_chart_up(&mut self, mode: crate::render::ui::ChartUp) {
        self.act(UiAction::ChartUpSet { mode });
    }

    /// Two fingers twisted the chart by `delta` radians clockwise about a
    /// screen point. The chart stays where it is put: head-up would turn it
    /// straight back, so a twist leaves it free until the button is pressed.
    /// Following, the turn is about the boat, which is where she stays.
    pub fn twist_chart(&mut self, delta: f64, screen_x: f32, screen_y: f32) {
        self.core.views.display.chart_up = crate::render::ui::ChartUp::Free;
        if self.core.follow_on() {
            let (w, h) = (self.camera.viewport_width, self.camera.viewport_height);
            self.camera.rotate_at(delta, w * 0.5, h * 0.5);
        } else {
            self.camera.rotate_at(delta, screen_x, screen_y);
        }
        self.chart_turning = false;
        self.needs_redraw = true;
    }

    /// Turn the chart towards the way up it should be: north, the boat's
    /// heading (her course over ground without one), or — twisted by hand —
    /// nowhere.
    ///
    /// Eased rather than set, with a time constant of a third of a second. A
    /// compass reports several times a second and wanders a degree or two as
    /// the boat moves, and a chart that jumps with every report is unreadable;
    /// eased, it swings with the boat and settles. The turn is about the middle
    /// of the screen, which is the boat while following.
    fn update_chart_up(&mut self) {
        use crate::render::ui::ChartUp;
        let target = match self.core.chart_up() {
            ChartUp::North => Some(0.0),
            ChartUp::Head => self.core
                .fleet
                .own
                .heading_live(),
            ChartUp::Free => None,
        };
        let now = Instant::now();
        let dt = self
            .chart_turn_at
            .map(|t| now.duration_since(t).as_secs_f64().min(0.1))
            .unwrap_or(1.0 / 60.0);
        self.chart_turn_at = Some(now);

        // With no heading and no course, the chart holds where it was.
        let Some(target) = target else {
            self.chart_turning = false;
            return;
        };
        let (rotation, turning) = ease_bearing(self.camera.rotation, target, dt);
        if rotation != self.camera.rotation {
            self.camera.rotation = rotation;
            self.needs_redraw = true;
        }
        self.chart_turning = turning;
    }

    /// The route being drawn: its id, its marks and where each is, in the
    /// chart's metres.
    fn edited_route(&self) -> Option<(uuid::Uuid, Vec<uuid::Uuid>, Vec<glam::DVec2>)> {
        let id = self.core.views.routes.editing?;
        let store = self.core.route_store.as_ref()?;
        let route = store.route(id)?;
        let (marks, points) = route
            .waypoints
            .iter()
            .filter_map(|wid| {
                let wp = store.waypoints.get(*wid)?;
                let (x, y) = crate::render::projection::Projection::to_mercator(
                    wp.position.lat,
                    wp.position.lon,
                );
                Some((*wid, glam::DVec2::new(x, y)))
            })
            .unzip();
        Some((id, marks, points))
    }

    /// What of the route being drawn is under a press at this pixel. The
    /// reach is a fingertip: 22 points round a waypoint, 14 either side of
    /// a leg.
    fn route_edit_hit(&self, x: f32, y: f32) -> Option<(uuid::Uuid, Vec<uuid::Uuid>, crate::render::ui_routes::RouteHit)> {
        let (id, marks, route) = self.edited_route()?;
        let ppp = self.points_scale();
        let points: Vec<_> = route.iter().map(|p| self.camera.world_to_screen(p.x, p.y).to_array()).collect();
        let hit = crate::render::ui_routes::hit_route(&points, |i| self.camera.leg_to_screen(&route, i), [x, y], 22.0 * ppp, 14.0 * ppp)?;
        Some((id, marks, hit))
    }

    /// A press on the chart: is it on a waypoint of the route being drawn?
    /// If so the waypoint is taken hold of, and the moves that follow drag
    /// it instead of panning the chart.
    pub fn route_drag_begin(&mut self, x: f32, y: f32) -> bool {
        use crate::render::ui_routes::RouteHit;
        match self.route_edit_hit(x, y) {
            Some((_, marks, RouteHit::Waypoint(i))) => marks.get(i).is_some_and(|w| self.core.route_drag_begin(*w)),
            _ => {
                self.core.route_drag = None;
                false
            }
        }
    }

    /// Carry the waypoint in hand to this pixel. Nothing is written until
    /// it is let go.
    pub fn route_drag_to(&mut self, x: f32, y: f32) {
        let world = self.camera.screen_to_world(x, y);
        let (lat, lon) = crate::render::projection::Projection::to_wgs84(world.x as f64, world.y as f64);
        self.core.route_drag_move(crate::geo::LatLon::new(lat, lon));
    }

    /// The lat/lon box now on screen, padded a little so a small pan does
    /// not immediately walk off the fetched field.
    /// What this screen is looking at, for the orders that depend on it.
    fn looking_at(&self) -> Eye {
        Eye { centre: self.centre_latlon(), area: self.visible_geo_box() }
    }

    fn visible_geo_box(&self) -> crate::nav::grib::GeoBox {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let corners = [(0.0, 0.0), (w, 0.0), (0.0, h), (w, h)];
        let points: Vec<crate::geo::LatLon> = corners
            .iter()
            .map(|&(x, y)| {
                let world = self.camera.screen_to_world(x, y);
                let (lat, lon) =
                    crate::render::projection::Projection::to_wgs84(world.x as f64, world.y as f64);
                crate::geo::LatLon::new(lat.clamp(-89.0, 89.0), lon)
            })
            .collect();
        let mut area = crate::nav::grib::GeoBox::around(&points, 0.5);
        // Over half the world across, the short way from one side to the
        // other is round the back.
        let at_x = |&(x, y): &(f32, f32)| {
            crate::render::projection::Projection::x_to_lon(self.camera.screen_to_world(x, y).x as f64)
        };
        let lons = corners.iter().map(at_x);
        if lons.clone().fold(f64::MIN, f64::max) - lons.fold(f64::MAX, f64::min) >= 180.0 {
            (area.west, area.east) = (-180.0, 180.0);
        }
        area
    }

    /// The wind field projected onto a screen grid, for the overlay.
    ///
    fn wind_barbs(&self) -> Vec<crate::render::ui_wind::WindBarb> {
        let ui = &self.core.views;
        let Some(forecast) = self.core.wind_forecast.as_ref() else {
            return Vec::new();
        };
        if !ui.wind.show || ui.wind.steps.is_empty() {
            return Vec::new();
        }
        // The sheet's cursor, held inside what this field actually covers.
        // The two need not span the same hours — the GRIB reaches 48 h and
        // the point forecast further — and clamping is honest here, because
        // the barbs then simply stop moving at the edge of their own data.
        let Some((first, last)) = forecast.valid_span() else {
            return Vec::new();
        };
        let Some(time_ms) = self.core.field_time_ms(first, last) else {
            return Vec::new();
        };
        // One barb every ~72 points: dense enough to show a shift across the
        // screen, sparse enough that the feathers never collide. Anchored to
        // the water, so the field travels with the chart under a pan, and
        // faded between octaves so it thins smoothly under a zoom.
        const BARB_SPACING: f32 = 72.0;
        // The figures go on every other barb each way: a label is wider than
        // a barb, and a field of numbers is harder to read than a few.
        const LABEL_SPACING: f32 = BARB_SPACING * 2.0;
        let area = self.chart_area();
        let grid = self.sample_grid_faded(BARB_SPACING, area);
        let mut barbs = Vec::new();
        for (k, (screen, &(lat, lon))) in grid.screen.iter().zip(grid.geo.iter()).enumerate() {
            // A barb whose centre is under a panel is a barb nobody sees.
            if !area.contains(egui::pos2(screen[0], screen[1])) {
                continue;
            }
            let alpha = grid.fade(k, BARB_SPACING);
            if alpha <= 0.0 {
                continue;
            }
            if let Some((from_deg, kt)) = forecast.sample(lat, lon, time_ms) {
                barbs.push(crate::render::ui_wind::WindBarb {
                    screen: *screen,
                    // Drawn from screen-up, which a turned chart has moved.
                    from_deg: (from_deg - self.camera.rotation.to_degrees()) as f32,
                    kt: kt as f32,
                    south: lat < 0.0,
                    gust_kt: forecast.gust_kt(lat, lon, time_ms).map(|g| g as f32),
                    alpha,
                    label: grid.fade(k, LABEL_SPACING),
                });
            }
        }
        barbs
    }

    /// The wind field as a screen-space grid of speeds, for the colour wash.
    ///
    /// Coarser than a pixel and finer than the model: 26 points is close
    /// enough that the eye reads a smooth gradient once the GPU has
    /// interpolated between the corners, and sparse enough that a 1080p
    /// window costs about 3 000 samples rather than two million. The grid is
    /// anchored to the window like the barbs, so it does not crawl when a
    /// panel opens.
    fn wind_fill(&self) -> crate::render::ui_wind::WindFill {
        let empty = crate::render::ui_wind::WindFill::default();
        let ui = &self.core.views;
        let Some(forecast) = self.core.wind_forecast.as_ref() else {
            return empty;
        };
        if !ui.wind.fill || ui.wind.steps.is_empty() {
            return empty;
        }
        let Some((first, last)) = forecast.valid_span() else {
            return empty;
        };
        let Some(time_ms) = self.core.field_time_ms(first, last) else {
            return empty;
        };
        // Finer than the barbs because the GPU draws the gradient between the
        // corners, and anchored to the water for the same reason they are:
        // a wash that stands still under a pan reads as a smear on the glass.
        let grid = self.sample_grid(32.0, self.chart_area());
        if grid.is_empty() {
            return empty;
        }
        let inside: Vec<bool> = grid
            .geo
            .iter()
            .map(|&(lat, lon)| forecast.covers(lat, lon))
            .collect();
        // A corner past the edge is kept, transparent, only when a covered
        // corner is next to it — enough for the last cell to fade out, and
        // no sampling of empty ocean beyond.
        let near_inside = |k: usize| {
            let (c, r) = (k % grid.cols, k / grid.cols);
            (r.saturating_sub(1)..=(r + 1).min(grid.rows - 1)).any(|rr| {
                (c.saturating_sub(1)..=(c + 1).min(grid.cols - 1)).any(|cc| inside[rr * grid.cols + cc])
            })
        };
        let kt = grid
            .geo
            .iter()
            .enumerate()
            .map(|(k, &(lat, lon))| {
                (inside[k] || near_inside(k)).then(|| forecast.sample_held(lat, lon, time_ms).1 as f32)
            })
            .collect();
        crate::render::ui_wind::WindFill {
            screen: grid.screen,
            cols: grid.cols,
            rows: grid.rows,
            kt,
            outside: inside.iter().map(|i| !i).collect(),
            opacity: ui.display.weather_opacity,
        }
    }

    /// Where the point forecast should be taken: the middle of the chart.
    ///
    /// The same place "Here" fetches the wind and current fields for, so
    /// the lanes and the barbs always describe the same water. It used to be
    /// the boat whenever there was a fix, which meant panning to tomorrow's
    /// destination and pressing Here moved the barbs but left the lanes at
    /// the berth. While following, the boat *is* the middle of the chart.
    fn centre_latlon(&self) -> crate::geo::LatLon {
        let (w, h) = (self.config.width as f32, self.config.height as f32);
        let world = self.camera.screen_to_world(w / 2.0, h / 2.0);
        let (lat, lon) =
            crate::render::projection::Projection::to_wgs84(world.x as f64, world.y as f64);
        crate::geo::LatLon::new(lat.clamp(-89.0, 89.0), lon)
    }

    /// The current field projected onto a screen grid, for the overlay.
    ///
    /// Coarser than the barbs on purpose. Two fields of arrows at the same
    /// spacing would interleave into a thicket, and the current is the slower
    /// story of the two: a grid every ~96 points reads as a pattern the eye
    /// can follow round a headland.
    fn current_arrows(&self) -> Vec<crate::render::ui_weather::CurrentArrow> {
        let ui = &self.core.views;
        let Some(field) = self.core.current_forecast.as_ref() else {
            return Vec::new();
        };
        if !ui.sheet.current_field {
            return Vec::new();
        }
        let steps = field.steps();
        let (Some(&first), Some(&last)) = (steps.first(), steps.last()) else {
            return Vec::new();
        };
        let Some(time_ms) = self.core.field_time_ms(first, last) else {
            return Vec::new();
        };
        // Only over the chart the reader can see, and anchored to the water
        // like the barbs: an arrow that stands still while the tide it
        // describes slides past is worse than no arrow.
        let area = self.chart_area();
        let grid = self.sample_grid(96.0, area);
        let mut out = Vec::new();
        for (screen, &(lat, lon)) in grid.screen.iter().zip(grid.geo.iter()) {
            if !area.contains(egui::pos2(screen[0], screen[1])) {
                continue;
            }
            if let Some((to_deg, kt)) = field.sample(lat, lon, time_ms) {
                out.push(crate::render::ui_weather::CurrentArrow {
                    screen: *screen,
                    to_deg: (to_deg - self.camera.rotation.to_degrees()) as f32,
                    kt: kt as f32,
                });
            }
        }
        out
    }

    /// Bring the chart to a place, close enough to see the harbour, and open
    /// the card a tap on it would.
    fn show_place(&mut self, place: crate::render::ui::PlaceRow) {
        const METRES_PER_PIXEL: f32 = 8.0;
        let (x, y) = crate::render::projection::Projection::to_mercator(place.at.lat, place.at.lon);
        self.release_follow();
        self.camera.position = glam::DVec2::new(x, y);
        self.camera.zoom = METRES_PER_PIXEL.min(self.camera.max_zoom);
        self.core.views.search.open = false;
        self.pick_name = Some(place.name);
        self.ask_chart(x, y);
    }

    /// Does the interface still have a frame it wants to draw?
    pub fn ui_wants_repaint(&self) -> bool {
        self.ui.as_ref().is_some_and(|u| u.wants_repaint())
    }

    /// Get window reference for redraw requests
    pub fn window(&self) -> &Window {
        &self.window
    }

    /// Check if a redraw is needed
    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw || self.core.needs_redraw || self.chart_turning
    }

    /// Check if there are tiles still pending from the worker
    pub fn pending_tiles_empty(&self) -> bool {
        self.pending_tiles.is_empty()
            && self.deferred_tile_results.is_empty()
            && self.previous_visible_tiles.is_empty()
    }

    /// Mark that a redraw is needed (called on camera move, etc.)
    pub fn mark_dirty(&mut self) {
        self.needs_redraw = true;
    }

    /// The user has taken the chart in hand: stop keeping the boat centred.
    ///
    /// Every plotter behaves this way, and the reason is what happens
    /// otherwise — the camera is re-centred on the fix every time one
    /// arrives, so a drag is undone before the hand has left the screen and
    /// the chart simply refuses to move. "Keep the boat centred" is then a
    /// mode with no way out except finding the checkbox that turns it off.
    pub fn release_follow(&mut self) {
        let released = std::mem::replace(&mut self.core.views.instruments.follow, false);
        if released {
            self.following = false;
            self.core.save_settings();
            log::debug!("follow released: the chart was panned by hand");
        }
    }

    pub fn request_capture(&mut self, path: String) {
        self.pending_capture = Some(path);
        self.needs_redraw = true;
    }

    /// True while a capture has been requested but not yet written.
    pub fn capture_pending(&self) -> bool {
        self.pending_capture.is_some()
    }

    /// Copy a rendered surface texture to CPU and write it as a PNG. Used by MANX_SHOT.
    fn save_capture(&self, texture: &wgpu::Texture, path: &str) {
        let width = self.config.width;
        let height = self.config.height;
        let bpp = 4u32;
        let unpadded = width * bpp;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = ((unpadded + align - 1) / align) * align;

        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture-readback"),
            size: (padded * height) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("capture") });
        encoder.copy_texture_to_buffer(
            wgpu::ImageCopyTexture {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::ImageCopyBuffer {
                buffer: &buffer,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = buffer.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        self.device.poll(wgpu::Maintain::Wait);
        if rx.recv().map(|r| r.is_err()).unwrap_or(true) {
            log::warn!("MANX_SHOT: failed to map readback buffer");
            return;
        }

        let data = slice.get_mapped_range();
        let is_bgra = matches!(
            self.config.format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        let mut pixels = Vec::with_capacity((unpadded * height) as usize);
        for row in 0..height {
            let start = (row * padded) as usize;
            let line = &data[start..start + unpadded as usize];
            for px in line.chunks_exact(4) {
                if is_bgra {
                    pixels.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                } else {
                    pixels.extend_from_slice(&[px[0], px[1], px[2], px[3]]);
                }
            }
        }
        drop(data);
        buffer.unmap();

        match image::RgbaImage::from_raw(width, height, pixels) {
            Some(img) => match img.save(path) {
                Ok(()) => {
                    log::warn!("MANX_SHOT: wrote {} ({}x{})", path, width, height);
                    if let (Ok(dump), Some(log)) =
                        (std::env::var("MANX_DUMP_DRAW"), &self.draw_log)
                    {
                        let lines: Vec<String> = log
                            .borrow()
                            .iter()
                            .map(|v| v.to_string())
                            .collect();
                        if std::fs::write(&dump, lines.join("\n") + "\n").is_ok() {
                            log::warn!(
                                "MANX_DUMP_DRAW: wrote {} draw records to {}",
                                lines.len(),
                                dump
                            );
                        }
                    }
                }
                Err(e) => log::warn!("MANX_SHOT: save failed: {}", e),
            },
            None => log::warn!("MANX_SHOT: bad capture buffer dimensions"),
        }
    }
}

/// S-57 type codes for area features (used by legacy load_chart path)
const BUAARE: u16 = 13;  // Built-up area
const LAKARE: u16 = 69;  // Lake

// Old tessellate_line_with_max and tessellate_polyline_continuous functions
// have been DELETED as part of migration to shader-based polyline rendering.
// See line.wgsl and build_line_vertices() for the new implementation.

impl Drop for RenderState {
    fn drop(&mut self) {
        // Shut down background tile worker thread cleanly
        if let Some(worker) = self.tile_worker.take() {
            worker.shutdown();
        }
    }
}

impl super::hand::Chart for RenderState {
    fn covered(&self, x: f32, y: f32) -> bool {
        self.ui_covers(x, y)
    }
    fn grab(&mut self, x: f32, y: f32) -> bool {
        self.route_drag_begin(x, y)
    }
    fn carry(&mut self, x: f32, y: f32) {
        self.route_drag_to(x, y);
        self.mark_dirty();
    }
    fn let_go(&mut self) {
        self.core.route_drag_end();
        self.mark_dirty();
    }
    fn tap(&mut self, x: f32, y: f32) {
        self.tap_at_screen(x, y);
    }
    fn drag(&mut self, dx: f32, dy: f32) {
        // Taking the chart in hand takes it off follow, or the next fix
        // would undo the drag.
        self.release_follow();
        self.pan(dx, dy);
    }
    fn pan(&mut self, dx: f32, dy: f32) {
        self.camera.pan(dx, dy);
        self.mark_dirty();
    }
    fn zoom(&mut self, factor: f32, x: f32, y: f32) {
        self.camera.zoom_at(factor, x, y);
        self.mark_dirty();
    }
    fn twist(&mut self, angle: f64, x: f32, y: f32) {
        self.twist_chart(angle, x, y);
    }
    fn held_at(&self) -> Option<(f32, f32)> {
        let middle = (self.camera.viewport_width * 0.5, self.camera.viewport_height * 0.5);
        self.core.follow_on().then_some(middle)
    }
}

#[cfg(test)]
mod slot_tests {
    /// On every alignment a device may ask for, slots neither overlap nor
    /// start off it.
    #[test]
    fn uniform_slots_are_aligned_and_apart() {
        use super::{stride, LineUniforms, Uniforms};
        for alignment in [16, 32, 64, 128, 256] {
            for size in [std::mem::size_of::<Uniforms>(), std::mem::size_of::<LineUniforms>()] {
                let s = stride(size, alignment);
                assert!(s as usize >= size && s % alignment == 0, "{size} at {alignment}: {s}");
            }
        }
    }
}

/// One step of easing a bearing `from` towards `to`, the short way round,
/// over `dt` seconds. Returns the new bearing (in [0, 2π)) and whether it is
/// still on its way.
fn ease_bearing(from: f64, to: f64, dt: f64) -> (f64, bool) {
    use std::f64::consts::{PI, TAU};
    const TIME_CONSTANT_S: f64 = 0.33;
    // Under a tenth of a degree the chart is where it is going.
    const SETTLED: f64 = 0.1 * PI / 180.0;
    let diff = (to - from + PI).rem_euclid(TAU) - PI;
    if diff.abs() < SETTLED {
        return (to.rem_euclid(TAU), false);
    }
    let k = 1.0 - (-dt / TIME_CONSTANT_S).exp();
    ((from + diff * k).rem_euclid(TAU), true)
}

fn tile_meets_footprint(b: &crate::tiles::TileBounds, quad: &[glam::DVec2; 4]) -> bool {
    let rect = [
        glam::DVec2::new(b.min_x, b.min_y),
        glam::DVec2::new(b.max_x, b.min_y),
        glam::DVec2::new(b.max_x, b.max_y),
        glam::DVec2::new(b.min_x, b.max_y),
    ];
    let axes = |p: &[glam::DVec2; 4]| {
        let mut out = [glam::DVec2::ZERO; 4];
        for i in 0..4 {
            let e = p[(i + 1) % 4] - p[i];
            out[i] = glam::DVec2::new(-e.y, e.x);
        }
        out
    };
    for axis in axes(&rect).into_iter().chain(axes(quad)) {
        if axis.length_squared() < 1e-12 {
            continue;
        }
        let proj = |p: &[glam::DVec2; 4]| {
            let mut lo = f64::MAX;
            let mut hi = f64::MIN;
            for v in p {
                let d = axis.dot(*v);
                lo = lo.min(d);
                hi = hi.max(d);
            }
            (lo, hi)
        };
        let (a0, a1) = proj(&rect);
        let (b0, b1) = proj(quad);
        if a1 < b0 || b1 < a0 {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod chart_up_tests {
    use super::ease_bearing;
    use std::f64::consts::PI;

    #[test]
    fn a_turn_goes_the_short_way_round_and_settles() {
        // From 350° to 10° is twenty degrees clockwise through north, not
        // three hundred and forty back round.
        let (from, to) = (350f64.to_radians(), 10f64.to_radians());
        let (next, turning) = ease_bearing(from, to, 1.0 / 60.0);
        assert!(turning);
        let moved = (next - from + PI).rem_euclid(2.0 * PI) - PI;
        assert!(moved > 0.0 && moved < 20f64.to_radians(), "{}", moved.to_degrees());

        let mut b = from;
        for _ in 0..600 {
            let (n, t) = ease_bearing(b, to, 1.0 / 60.0);
            b = n;
            if !t {
                break;
            }
        }
        assert_eq!(b, to);
    }
}

#[cfg(test)]
mod footprint_tests {
    use super::*;
    use crate::tiles::TileBounds;

    fn quad(pts: [(f64, f64); 4]) -> [glam::DVec2; 4] {
        pts.map(|(x, y)| glam::DVec2::new(x, y))
    }

    #[test]
    fn overlapping_and_disjoint_boxes() {
        let f = quad([(0.0, 0.0), (100.0, 0.0), (100.0, 100.0), (0.0, 100.0)]);
        assert!(tile_meets_footprint(&TileBounds::new(50.0, 150.0, 50.0, 150.0), &f));
        assert!(tile_meets_footprint(&TileBounds::new(-50.0, 500.0, -50.0, 500.0), &f));
        assert!(!tile_meets_footprint(&TileBounds::new(200.0, 300.0, 0.0, 100.0), &f));
    }

    #[test]
    fn corner_outside_a_trapezium_is_rejected() {
        // The tilted footprint: narrow near edge, wide far edge. A tile off to
        // the side of the near edge is inside the bounding box but outside the
        // trapezium, and is exactly what the axis test has to exclude.
        let f = quad([(40.0, 0.0), (60.0, 0.0), (200.0, 200.0), (-100.0, 200.0)]);
        assert!(!tile_meets_footprint(&TileBounds::new(-90.0, -70.0, 0.0, 20.0), &f));
        assert!(tile_meets_footprint(&TileBounds::new(-90.0, -70.0, 180.0, 200.0), &f));
    }
}

#[cfg(test)]
mod fallback_tests {
    use super::*;

    /// A zoom change must not blank the map: until the new level is built, each
    /// missing tile is covered by the nearest coarser one that exists.
    #[test]
    fn nearest_ancestor_walks_up_the_pyramid() {
        let tile = TileId { z: 15, x: 17514, y: 10264 };
        let parent = TileId { z: 14, x: 8757, y: 5132 };
        let grandparent = TileId { z: 13, x: 4378, y: 2566 };

        assert_eq!(nearest_resident_ancestor(tile, |t| t == parent), Some(parent));
        // The parent is missing too, so it keeps climbing.
        assert_eq!(
            nearest_resident_ancestor(tile, |t| t == grandparent),
            Some(grandparent)
        );
        // Nothing cached anywhere above it.
        assert_eq!(nearest_resident_ancestor(tile, |_| false), None);
        // Four levels is the limit: the great-great-grandparent still serves,
        // a 5x-removed ancestor is too coarse to use.
        let fourth = TileId { z: 11, x: 1094, y: 641 };
        assert_eq!(nearest_resident_ancestor(tile, |t| t == fourth), Some(fourth));
        let far = TileId { z: 10, x: 547, y: 320 };
        assert_eq!(nearest_resident_ancestor(tile, |t| t == far), None);
        // The nearest wins when several are built.
        assert_eq!(
            nearest_resident_ancestor(tile, |t| t == grandparent || t == fourth),
            Some(grandparent)
        );
        // The top of the pyramid has nothing above it, however near.
        let near_top = TileId { z: 1, x: 1, y: 0 };
        assert_eq!(
            nearest_resident_ancestor(near_top, |t| t == TileId { z: 0, x: 0, y: 0 }),
            Some(TileId { z: 0, x: 0, y: 0 })
        );
        assert_eq!(nearest_resident_ancestor(TileId { z: 0, x: 0, y: 0 }, |_| true), None);
        // It never offers the tile itself — the caller has already established
        // that one is missing.
        assert_eq!(nearest_resident_ancestor(tile, |t| t == tile), None);
    }
}

#[cfg(test)]
mod sample_grid_tests {
    use super::*;

    fn camera_at(cx: f64, cy: f64, zoom: f32) -> Camera {
        Camera::new(cx, cy, zoom, 1400.0, 900.0)
    }

    fn area() -> egui::Rect {
        egui::Rect::from_min_max(egui::pos2(0.0, 40.0), egui::pos2(1400.0, 800.0))
    }

    /// The bug this replaced: the samples used to step from the window's own
    /// corner, so the whole field stood still while the chart slid under it.
    /// Pan the camera and every sample must travel with the chart, by exactly
    /// the distance the chart moved.
    #[test]
    fn the_field_travels_with_the_chart_under_a_pan() {
        let zoom = 50.0;
        let a = sample_grid_for(&camera_at(1_380_000.0, 7_540_000.0, zoom), 1.0, 64.0, area(), Octave::Nearest);
        // Shift the camera by a whole number of world units.
        let shift_world = 500.0f64;
        let b = sample_grid_for(
            &camera_at(1_380_000.0 + shift_world, 7_540_000.0, zoom),
            1.0,
            64.0,
            area(),
            Octave::Nearest,
        );
        assert!(!a.is_empty() && !b.is_empty());
        // Moving the camera east moves the chart west on screen, and the
        // lattice with it.
        let expected = -(shift_world as f32) / zoom;

        // Find a sample in `b` that is the same point of the earth as a
        // sample in `a`, and check where it landed.
        let (i, j) = a
            .geo
            .iter()
            .enumerate()
            .find_map(|(i, ga)| {
                b.geo
                    .iter()
                    .position(|gb| (gb.0 - ga.0).abs() < 1e-9 && (gb.1 - ga.1).abs() < 1e-9)
                    .map(|j| (i, j))
            })
            .expect("the two lattices share no point of the earth");
        let moved = b.screen[j][0] - a.screen[i][0];
        assert!(
            (moved - expected).abs() < 0.01,
            "the same point of sea moved {moved} points, expected {expected}"
        );
        assert!(
            (b.screen[j][1] - a.screen[i][1]).abs() < 0.01,
            "a pure east-west pan moved the field vertically"
        );
    }

    /// Zoom must not re-cut the lattice on every wheel click: the spacing is
    /// quantised to octaves, so a small change of zoom keeps the same points
    /// of sea and only the gaps between them grow.
    #[test]
    fn the_lattice_holds_its_ground_through_a_small_zoom() {
        let here = (1_380_000.0, 7_540_000.0);
        let a = sample_grid_for(&camera_at(here.0, here.1, 50.0), 1.0, 64.0, area(), Octave::Nearest);
        let b = sample_grid_for(&camera_at(here.0, here.1, 55.0), 1.0, 64.0, area(), Octave::Nearest);
        // The same latitudes are sampled, because the world step did not change.
        let shared = a
            .geo
            .iter()
            .filter(|ga| {
                b.geo
                    .iter()
                    .any(|gb| (gb.0 - ga.0).abs() < 1e-9 && (gb.1 - ga.1).abs() < 1e-9)
            })
            .count();
        assert!(
            shared > a.geo.len() / 2,
            "only {shared} of {} points survived a 10% zoom",
            a.geo.len()
        );
    }

    /// Spacing is honoured to within the octave rounding, so the barbs stay
    /// far enough apart for their feathers not to collide.
    #[test]
    fn the_samples_land_about_as_far_apart_as_asked() {
        let g = sample_grid_for(&camera_at(1_380_000.0, 7_540_000.0, 50.0), 1.0, 64.0, area(), Octave::Nearest);
        let gap = (g.screen[1][0] - g.screen[0][0]).abs();
        assert!(
            (45.0..=91.0).contains(&gap),
            "asked for 64 points between samples, got {gap}"
        );
    }

    /// The lattice's size tracks the window, not the zoom: the step is
    /// derived from the same zoom that sets the extent, so the two cancel and
    /// the count stays near `area / spacing` at every scale. Worth pinning,
    /// because it is the reason this can be rebuilt every frame at all.
    #[test]
    fn the_cost_does_not_run_away_with_the_zoom() {
        for zoom in [0.05f32, 5.0, 500.0, 50_000.0, 5_000_000.0] {
            let g = sample_grid_for(&camera_at(1_380_000.0, 7_540_000.0, zoom), 1.0, 64.0, area(), Octave::Nearest);
            assert!(!g.is_empty(), "no lattice at {zoom} m/px");
            let n = g.cols * g.rows;
            assert!(n < 2_000, "{n} samples at {zoom} m/px");
        }
    }

    /// A camera that cannot answer must produce nothing rather than a lattice
    /// of NaNs, which would take the whole draw call down with it.
    #[test]
    fn a_broken_camera_is_refused_rather_than_drawn() {
        // A viewport of no size, before the first resize has arrived.
        let g = sample_grid_for(
            &camera_at(0.0, 0.0, 50.0),
            1.0,
            64.0,
            egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(0.0, 0.0)),
            Octave::Nearest,
        );
        assert!(g.is_empty());
        // A zoom of nothing, and a zoom that is not a number.
        assert!(sample_grid_for(&camera_at(0.0, 0.0, 0.0), 1.0, 64.0, area(), Octave::Nearest).is_empty());
        assert!(sample_grid_for(&camera_at(0.0, 0.0, f32::NAN), 1.0, 64.0, area(), Octave::Nearest).is_empty());
        // Every point of a good lattice is a real number.
        let g = sample_grid_for(&camera_at(1_380_000.0, 7_540_000.0, 50.0), 1.0, 64.0, area(), Octave::Nearest);
        assert!(g
            .screen
            .iter()
            .all(|p| p[0].is_finite() && p[1].is_finite()));
        assert!(g.geo.iter().all(|(la, lo)| la.is_finite() && lo.is_finite()));
    }

    /// Zooming out through an octave must not make the barbs jump. Just
    /// before the lattice doubles, what shows (at any strength worth
    /// counting) must be the same points of sea that show just after.
    #[test]
    fn the_faded_field_thins_without_a_jump_at_the_octave() {
        let here = (1_380_000.0, 7_540_000.0);
        // 64 points of spacing at 1 m/pt wants 64 m; 64 is an octave, so the
        // lattice changes between these two zooms.
        let before = sample_grid_for(&camera_at(here.0, here.1, 0.999), 1.0, 64.0, area(), Octave::Finer);
        let after = sample_grid_for(&camera_at(here.0, here.1, 1.001), 1.0, 64.0, area(), Octave::Finer);
        assert!(after.gap > before.gap * 1.9, "the octave did not change");
        let shown = |g: &SampleGrid| -> Vec<(i64, i64)> {
            // On screen only: the lattice's one-cell margin is wider after the
            // octave doubles, and what lies off the glass is drawn for nobody.
            (0..g.geo.len())
                .filter(|&k| g.fade(k, 64.0) > 0.05)
                .filter(|&k| area().shrink(2.0).contains(egui::pos2(g.screen[k][0], g.screen[k][1])))
                .map(|k| ((g.geo[k].0 * 1e6).round() as i64, (g.geo[k].1 * 1e6).round() as i64))
                .collect()
        };
        let (a, b) = (shown(&before), shown(&after));
        assert!(!a.is_empty());
        let missing = a.iter().filter(|p| !b.contains(p)).count();
        let extra = b.iter().filter(|p| !a.contains(p)).count();
        // The two views differ by a thousandth of zoom, so only the edges may
        // gain or lose a point.
        assert!(missing * 10 < a.len() && extra * 10 < b.len(), "{missing} vanished, {extra} appeared of {}", a.len());
    }

    /// The finest points fade out as their gap closes, and the ones a coarser
    /// lattice keeps never fade at all.
    #[test]
    fn fine_points_fade_and_coarse_ones_hold() {
        assert_eq!(lod_fade(0.5), 0.0);
        assert_eq!(lod_fade(1.0), 1.0);
        assert!(lod_fade(0.7) > 0.0 && lod_fade(0.7) < 1.0);
        let g = sample_grid_for(&camera_at(1_380_000.0, 7_540_000.0, 0.6), 1.0, 64.0, area(), Octave::Finer);
        // gap ≈ 32/0.6 ≈ 53 points: fine points part-way faded.
        let fine = (0..g.level.len()).find(|&k| g.level[k] == 0).unwrap();
        let coarse = (0..g.level.len()).find(|&k| g.level[k] >= 1).unwrap();
        let f = g.fade(fine, 64.0);
        assert!(f > 0.0 && f < 1.0, "fine point fade {f}");
        assert_eq!(g.fade(coarse, 64.0), 1.0);
    }
}
