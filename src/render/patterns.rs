//! Pattern fill rendering for S-52 area features (AP instruction).
//!
//! Renders tiled patterns on area polygons using a texture atlas.
//! Supports both linear (grid) and staggered (brick) pattern layouts.

use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

/// Global pattern name to index lookup table
static PATTERN_LOOKUP: OnceLock<HashMap<String, u32>> = OnceLock::new();

/// Get the global pattern lookup table, loading it on first access
pub fn get_pattern_lookup() -> &'static HashMap<String, u32> {
    PATTERN_LOOKUP.get_or_init(|| {
        let (atlas_data, _) = atlas().expect("Failed to read the pattern atlas");

        // Sorted, not HashMap iteration order: the GPU metadata array in
        // PatternRenderer::new() is built from a *separate* parse of the same
        // JSON, and two HashMaps in one process have different hash seeds. With
        // raw keys() order the two index assignments disagreed, so AP() drew
        // whichever tile happened to land at that slot (DRGARE01 came out as a
        // fish-farm pattern). Both sides sort, so both agree.
        let mut names: Vec<&String> = atlas_data.patterns.keys().collect();
        names.sort();

        let mut lookup = HashMap::with_capacity(names.len());
        for (idx, name) in names.iter().enumerate() {
            lookup.insert((*name).clone(), idx as u32);
        }

        log::info!("Loaded {} patterns into atlas lookup", lookup.len());
        lookup
    })
}

/// Look up a pattern ID from its S-52 name (e.g., "DRGARE01", "DIAMOND1")
pub fn pattern_id_from_name(name: &str) -> Option<u32> {
    get_pattern_lookup().get(name).copied()
}

/// Per-vertex data for pattern-filled areas
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PatternVertex {
    /// Position in metres from the draw's origin: the tile centre in a tile
    /// packet (see `tiles::builder::tile_relative`), else the origin of the
    /// camera slot it is drawn with.
    pub position: [f32; 2],
    /// Pattern ID (index into metadata)
    pub pattern_id: u32,
    /// Pattern offset from object position (for seamless tiling)
    pub offset: [f32; 2],
    /// Display priority for depth sorting
    pub disp_prio: u32,
}

impl PatternVertex {
    const ATTRIBS: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![
        0 => Float32x2,  // position
        1 => Uint32,     // pattern_id
        2 => Float32x2,  // offset
        3 => Uint32,     // disp_prio
    ];

    pub fn desc() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Self>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &Self::ATTRIBS,
        }
    }
}

/// Pattern metadata for GPU (matches WGSL PatternMeta)
#[repr(C)]
#[derive(Debug, Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct PatternMetaGpu {
    /// [uv_min_x, uv_min_y, uv_max_x, uv_max_y]
    uv_rect: [f32; 4],
    /// [tile_width_px, tile_height_px, stagger_factor, _pad]
    tile_info: [f32; 4],
    /// [origin_x_px - pivot_x_px, origin_y_px - pivot_y_px, _pad, _pad]
    offset_info: [f32; 4],
}

/// Pattern atlas JSON format
#[derive(Deserialize, Clone)]
struct PatternAtlasJson {
    #[allow(dead_code)]
    version: u32,
    #[allow(dead_code)]
    atlas_size: [u32; 2],
    patterns: HashMap<String, PatternEntry>,
}

/// Pattern entry in atlas
#[derive(Deserialize, Clone)]
struct PatternEntry {
    /// [x, y, width, height] in atlas pixels
    rect: [u32; 4],
    /// [width, height] of original HPGL tile in plotting units
    #[allow(dead_code)]
    tile_size: [u32; 2],
    #[allow(dead_code)]
    pivot: [i32; 2],
    #[allow(dead_code)]
    origin: [i32; 2],
    /// "S" for staggered (brick), "L" for linear (grid)
    fill_type: String,
    /// The colour token it is painted in, "CHGRD" for one.
    colour: String,
    #[allow(dead_code)]
    min_dist: u32,
    #[allow(dead_code)]
    max_dist: u32,
}

/// Atlas pixels to a unit of S-52 drawings, 0.01 mm.
const HPGL_SCALE: f32 = 0.1;

/// The atlas, with the IHO's S-101 patterns, where they are there, below the
/// S-52 ones.
fn atlas() -> Result<(PatternAtlasJson, image::RgbaImage), Box<dyn std::error::Error>> {
    let mut data: PatternAtlasJson = serde_json::from_str(include_str!("../../assets/patterns/atlas.json"))?;
    let mut sheet = image::load_from_memory(include_bytes!("../../assets/patterns/atlas.png"))?.to_rgba8();
    if let Some(drawings) = crate::iho::drawings() {
        let colours = crate::iho::palette("DAY_BRIGHT");
        let drawn: Vec<_> = drawings
            .patterns
            .iter()
            .filter_map(|(name, p)| Some((name, p, drawings.symbol(&p.symbol)?)))
            .map(|(name, p, symbol)| {
                let mut picture = crate::iho::picture(symbol, &colours, HPGL_SCALE as f64 * 100.0, 1).2;
                // This atlas has its first row at the bottom of the glyph.
                let row = picture.size[0] as usize * 4;
                picture.rgba = picture.rgba.chunks_exact(row).rev().flatten().copied().collect();
                (name, p, symbol, picture)
            })
            .collect();
        let places = crate::iho::extend_sheet(&mut sheet, &drawn.iter().map(|d| &d.3).collect::<Vec<_>>());
        for ((name, pattern, symbol, _), rect) in drawn.iter().zip(places) {
            let colour = symbol.shapes.iter().find_map(|s| s.fill.clone().or(s.stroke.as_ref().map(|s| s.0.clone())));
            let entry = PatternEntry {
                rect,
                tile_size: [pattern.across[0], pattern.down[1]].map(|mm| (mm * 100.0).round() as u32),
                pivot: [0; 2],
                origin: [0; 2],
                fill_type: if pattern.down[0] == 0.0 { "L" } else { "S" }.into(),
                colour: colour.unwrap_or_default(),
                min_dist: 0,
                max_dist: 0,
            };
            data.patterns.insert(format!("{}{name}", crate::iho::PREFIX), entry);
        }
        // Cells of one colour that leave no gap: a see-through fill.
        let tints = crate::iho::tints(&colours, 16);
        let places = crate::iho::extend_sheet(&mut sheet, &tints.iter().map(|t| &t.2).collect::<Vec<_>>());
        for ((name, colour, picture), rect) in tints.iter().zip(places) {
            let entry = PatternEntry {
                rect,
                tile_size: picture.size.map(|px| (px as f32 / HPGL_SCALE) as u32),
                pivot: [0; 2],
                origin: [0; 2],
                fill_type: "L".into(),
                colour: colour.to_string(),
                min_dist: 0,
                max_dist: 0,
            };
            data.patterns.insert(name.clone(), entry);
        }
    }
    Ok((data, sheet))
}

/// Maximum number of pattern types
const MAX_PATTERN_TYPES: usize = 64;
/// Maximum pattern vertices per frame
const MAX_VERTICES: usize = 65536;

/// Pattern renderer with atlas and tiling
pub struct PatternRenderer {
    pipeline: wgpu::RenderPipeline,
    bg_pipeline: wgpu::RenderPipeline,
    atlas_bind_group: wgpu::BindGroup,
    vertex_buffer: wgpu::Buffer,
    vertex_count: u32,
    camera_bind_group_layout: wgpu::BindGroupLayout,
    #[allow(dead_code)]
    metadata_buffer: wgpu::Buffer,
    /// Kept to be rewritten when the palette changes: the atlas is rendered
    /// in day colours only, and at night a bright day pattern over a dimmed
    /// chart is exactly what the night palette exists to prevent.
    atlas_texture: wgpu::Texture,
    atlas_size: [u32; 2],
    day_rgba: Vec<u8>,
    /// Where each pattern stands in the atlas and its colour token.
    colours: Vec<([u32; 4], String)>,
    /// Each pattern's cell size in pixels at a 2x display (`tile_info.xy`),
    /// kept on the CPU to compute the grid phase every frame.
    cell_px: Vec<[f32; 2]>,
    /// Where the camera anchor falls on each pattern's grid, rewritten per
    /// frame by [`PatternRenderer::update_phase`].
    phase_buffer: wgpu::Buffer,
}

/// Where a pattern grid anchored at the world origin puts `anchor`.
///
/// The shader lays each pattern on a grid of cells `cell` pixels across,
/// pinned to Mercator (0, 0) so that neighbouring tiles agree. At 8e6 m and a
/// few pixels per metre that grid coordinate is ~1e8 px — far past what f32
/// can hold to a pixel — so the whole-cell part is removed here, in f64, and
/// the shader only adds the (small) distance from the anchor. `x` is the
/// fraction of a cell; `y` is kept modulo *two* rows because a staggered
/// (brick) pattern offsets every other row.
pub fn pattern_grid_phase(anchor: [f64; 2], pixels_per_meter: f64, cell: [f64; 2]) -> [f32; 2] {
    let gx = anchor[0] * pixels_per_meter / cell[0];
    // Screen y runs down and world y north, as in the shader.
    let gy = -anchor[1] * pixels_per_meter / cell[1];
    [gx.rem_euclid(1.0) as f32, gy.rem_euclid(2.0) as f32]
}

/// Repaint the atlas: every pixel inside a pattern's rectangle takes that
/// pattern's colour. Alpha is kept, so shapes and soft edges stay.
/// `colour_of` returns `None` for a token the palette lacks, which leaves the
/// pattern as it was.
fn recolour_atlas(
    day: &[u8],
    atlas_width: u32,
    patterns: &[([u32; 4], String)],
    colour_of: impl Fn(&str) -> Option<[u8; 3]>,
) -> Vec<u8> {
    let mut out = day.to_vec();
    for ([x, y, w, h], token) in patterns {
        let Some(to) = colour_of(token) else { continue };
        for row in *y..y + h {
            let start = ((row * atlas_width + x) * 4) as usize;
            for px in out[start..start + (w * 4) as usize].chunks_exact_mut(4) {
                px[..3].copy_from_slice(&to);
            }
        }
    }
    out
}

impl PatternRenderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        surface_format: wgpu::TextureFormat,
        _camera_bind_group_layout: &wgpu::BindGroupLayout,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let (atlas_data, rgba) = atlas()?;
        let (width, height) = rgba.dimensions();

        // Create texture
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pattern_atlas"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // UNORM to match the UNORM surface — pass pattern atlas sRGB bytes
            // through verbatim (see symbols.rs for the full rationale).
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });

        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );

        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

        // Use Repeat address mode for pattern tiling
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("pattern_sampler"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        // Build metadata array indexed by pattern index
        let (atlas_w, atlas_h) = (width as f32, height as f32);

        // Must match get_pattern_lookup()'s ordering exactly — see the note there.
        let mut pattern_names: Vec<_> = atlas_data.patterns.keys().collect();
        pattern_names.sort();
        let pattern_count = pattern_names.len().min(MAX_PATTERN_TYPES);

        let mut metadata = vec![
            PatternMetaGpu {
                uv_rect: [0.0; 4],
                tile_info: [32.0, 32.0, 0.0, 0.0],
                offset_info: [0.0; 4],
            };
            MAX_PATTERN_TYPES
        ];

        for (idx, name) in pattern_names.iter().enumerate() {
            if idx >= MAX_PATTERN_TYPES {
                break;
            }
            let entry = &atlas_data.patterns[*name];
            let rect = entry.rect;

            // Tile pitch, following s52plib's CreatePatternBufferSpec: the
            // symbol's bounding box expanded to include its pivot, plus the
            // pattern's declared minimum distance. Tiling at the symbol's own
            // size instead — which is what this did — stamps the glyph edge to
            // edge: a fish-haven area came out as a solid mat of fish where the
            // reference shows two symbols, because FSHHAV02 asks for 20 mm of
            // clear space between them.
            let box_min = [
                entry.origin[0].min(entry.pivot[0]) as f32,
                entry.origin[1].min(entry.pivot[1]) as f32,
            ];
            let box_max = [
                (entry.origin[0] + entry.tile_size[0] as i32).max(entry.pivot[0]) as f32,
                (entry.origin[1] + entry.tile_size[1] as i32).max(entry.pivot[1]) as f32,
            ];
            let min_dist = entry.min_dist as f32;
            let tile_w_px = ((box_max[0] - box_min[0]) + min_dist).max(1.0) * HPGL_SCALE;
            let tile_h_px = ((box_max[1] - box_min[1]) + min_dist).max(1.0) * HPGL_SCALE;

            // Stagger factor: 0.5 for staggered (brick), 0.0 for linear (grid)
            let stagger = if entry.fill_type == "S" { 0.5 } else { 0.0 };

            metadata[idx] = PatternMetaGpu {
                uv_rect: [
                    rect[0] as f32 / atlas_w,             // uv_min_x
                    rect[1] as f32 / atlas_h,             // uv_min_y
                    (rect[0] + rect[2]) as f32 / atlas_w, // uv_max_x
                    (rect[1] + rect[3]) as f32 / atlas_h, // uv_max_y
                ],
                tile_info: [
                    tile_w_px, tile_h_px, stagger, 0.0, // padding
                ],
                offset_info: [
                    (entry.origin[0] - entry.pivot[0]) as f32 * HPGL_SCALE,
                    (entry.origin[1] - entry.pivot[1]) as f32 * HPGL_SCALE,
                    // The glyph's own size in pixels. It occupies this much of
                    // the tile and the rest is clear; where inside the tile it
                    // sits only shifts the whole grid, so it is placed at the
                    // origin.
                    rect[2] as f32,
                    rect[3] as f32,
                ],
            };
        }

        log::info!("Loaded {} pattern metadata entries", pattern_count);

        // Create metadata buffer
        let metadata_buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("pattern_metadata"),
            contents: bytemuck::cast_slice(&metadata),
            usage: wgpu::BufferUsages::STORAGE,
        });

        // Create camera bind group layout (group 0)
        let camera_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pattern_camera_layout"),
                entries: &[super::state::camera_layout_entry(0)],
            });

        // Create atlas bind group layout (group 1)
        let atlas_bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("pattern_atlas_layout"),
                entries: &[
                    // texture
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
                    // sampler
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                    // metadata storage buffer
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::VERTEX | wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Storage { read_only: true },
                            has_dynamic_offset: false,
                            min_binding_size: None,
                        },
                        count: None,
                    },
                    // per-frame grid phase, one vec4 per pattern
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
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

        let cell_px: Vec<[f32; 2]> = metadata
            .iter()
            .map(|m| [m.tile_info[0], m.tile_info[1]])
            .collect();
        let phase_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pattern_phase"),
            size: (MAX_PATTERN_TYPES * std::mem::size_of::<[f32; 4]>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // Create atlas bind group
        let atlas_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("pattern_atlas_bind_group"),
            layout: &atlas_bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: metadata_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: phase_buffer.as_entire_binding(),
                },
            ],
        });

        // Load shader
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pattern_shader"),
            source: wgpu::ShaderSource::Wgsl(
                include_str!("../../assets/shaders/pattern.wgsl").into(),
            ),
        });

        // Create pipeline layout
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("pattern_pipeline_layout"),
            bind_group_layouts: &[&camera_bind_group_layout, &atlas_bind_group_layout],
            push_constant_ranges: &[],
        });

        // Create vertex buffer (will be filled per-frame)
        let vertex_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pattern_vertex_buffer"),
            size: (MAX_VERTICES * std::mem::size_of::<PatternVertex>()) as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let make_pipeline = |label: &'static str, stencil: wgpu::StencilState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    buffers: &[PatternVertex::desc()],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: "fs_main",
                    targets: &[Some(wgpu::ColorTargetState {
                        format: surface_format,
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
                    stencil,
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState {
                count: super::msaa_samples(),
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
                multiview: None,
                cache: None,
            })
        };

        let pipeline = make_pipeline("pattern_pipeline", wgpu::StencilState::default());
        let bg_pipeline = make_pipeline(
            "bg_pattern_pipeline",
            wgpu::StencilState {
                front: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Equal,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Keep,
                },
                back: wgpu::StencilFaceState {
                    compare: wgpu::CompareFunction::Equal,
                    fail_op: wgpu::StencilOperation::Keep,
                    depth_fail_op: wgpu::StencilOperation::Keep,
                    pass_op: wgpu::StencilOperation::Keep,
                },
                read_mask: 0xff,
                write_mask: 0x00,
            },
        );

        Ok(Self {
            pipeline,
            bg_pipeline,
            atlas_bind_group,
            vertex_buffer,
            vertex_count: 0,
            camera_bind_group_layout,
            metadata_buffer,
            atlas_texture: texture,
            atlas_size: [width, height],
            day_rgba: rgba.into_raw(),
            colours: atlas_data.patterns.into_values().map(|e| (e.rect, e.colour)).collect(),
            cell_px,
            phase_buffer,
        })
    }

    /// Recompute every pattern's grid phase for this frame.
    ///
    /// `anchor` is the world point the per-draw camera slots measure
    /// `anchor_offset` from (the camera position); `px_per_point` is the
    /// display density the shader scales cells by.
    pub fn update_phase(
        &self,
        queue: &wgpu::Queue,
        anchor: [f64; 2],
        pixels_per_meter: f64,
        px_per_point: f32,
    ) {
        // Exactly the cell size the shader computes, f32 product included.
        let density = px_per_point * 0.5;
        let phases: Vec<[f32; 4]> = self
            .cell_px
            .iter()
            .map(|c| {
                let cell = [(c[0] * density) as f64, (c[1] * density) as f64];
                let [x, y] = pattern_grid_phase(anchor, pixels_per_meter, cell);
                [x, y, 0.0, 0.0]
            })
            .collect();
        queue.write_buffer(&self.phase_buffer, 0, bytemuck::cast_slice(&phases));
    }

    /// Repaint the atlas for a palette. `colour_of` gives a token's colour in
    /// that palette.
    pub fn switch_palette(
        &self,
        queue: &wgpu::Queue,
        colour_of: impl Fn(&str) -> Option<[u8; 3]>,
    ) {
        let [width, height] = self.atlas_size;
        let rgba = recolour_atlas(&self.day_rgba, width, &self.colours, colour_of);
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &self.atlas_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(4 * width),
                rows_per_image: Some(height),
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Get the camera bind group layout for external use
    pub fn camera_bind_group_layout(&self) -> &wgpu::BindGroupLayout {
        &self.camera_bind_group_layout
    }

    /// Update vertices for this frame
    pub fn update(&mut self, queue: &wgpu::Queue, vertices: &[PatternVertex]) {
        let count = vertices.len().min(MAX_VERTICES);
        if count > 0 {
            queue.write_buffer(
                &self.vertex_buffer,
                0,
                bytemuck::cast_slice(&vertices[..count]),
            );
        }
        self.vertex_count = count as u32;
    }

    /// Render all pattern-filled areas
    pub fn render<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        camera_bind_group: &'a wgpu::BindGroup,
        cam: u32,
    ) {
        if self.vertex_count == 0 {
            return;
        }

        render_pass.set_pipeline(&self.pipeline);
        render_pass.set_bind_group(0, camera_bind_group, &[cam]);
        render_pass.set_bind_group(1, &self.atlas_bind_group, &[]);
        render_pass.set_vertex_buffer(0, self.vertex_buffer.slice(..));
        render_pass.draw(0..self.vertex_count, 0..1);
    }

    /// Render pattern-filled areas using an external vertex buffer (for tile-based rendering)
    pub fn render_with_buffer<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        camera_bind_group: &'a wgpu::BindGroup,
        cam: u32,
        buffer: &'a wgpu::Buffer,
        vertex_count: u32,
    ) {
        if vertex_count == 0 {
            return;
        }

        render_pass.set_pipeline(&self.pipeline);
        render_pass.set_bind_group(0, camera_bind_group, &[cam]);
        render_pass.set_bind_group(1, &self.atlas_bind_group, &[]);
        render_pass.set_vertex_buffer(0, buffer.slice(..));
        render_pass.draw(0..vertex_count, 0..1);
    }

    /// Render a range of pattern-filled area vertices from an external buffer.
    pub fn render_range_with_buffer<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        camera_bind_group: &'a wgpu::BindGroup,
        cam: u32,
        buffer: &'a wgpu::Buffer,
        start: u32,
        count: u32,
    ) {
        if count == 0 {
            return;
        }

        render_pass.set_pipeline(&self.pipeline);
        render_pass.set_bind_group(0, camera_bind_group, &[cam]);
        render_pass.set_bind_group(1, &self.atlas_bind_group, &[]);
        render_pass.set_vertex_buffer(0, buffer.slice(..));
        render_pass.draw(start..start + count, 0..1);
    }

    /// Set pipeline and bind groups once (call before a batch of draw_range calls).
    pub fn set_state<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        camera_bind_group: &'a wgpu::BindGroup,
        cam: u32,
    ) {
        render_pass.set_pipeline(&self.pipeline);
        render_pass.set_bind_group(0, camera_bind_group, &[cam]);
        render_pass.set_bind_group(1, &self.atlas_bind_group, &[]);
    }

    /// Set the stencil-tested pipeline for background chart patterns.
    pub fn set_background_state<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        camera_bind_group: &'a wgpu::BindGroup,
        cam: u32,
    ) {
        render_pass.set_pipeline(&self.bg_pipeline);
        render_pass.set_bind_group(0, camera_bind_group, &[cam]);
        render_pass.set_bind_group(1, &self.atlas_bind_group, &[]);
    }

    /// Draw a range of pattern vertices (call set_state first).
    pub fn draw_range<'a>(
        &'a self,
        render_pass: &mut wgpu::RenderPass<'a>,
        buffer: &'a wgpu::Buffer,
        start: u32,
        count: u32,
    ) {
        if count == 0 {
            return;
        }
        render_pass.set_vertex_buffer(0, buffer.slice(..));
        render_pass.draw(start..start + count, 0..1);
    }
}

/// Calculate pattern offset from object world position for seamless tiling
/// This ensures patterns on adjacent features align correctly
pub fn calculate_pattern_offset(
    world_x: f32,
    world_y: f32,
    tile_width: f32,
    tile_height: f32,
) -> [f32; 2] {
    // Simple modulo to get offset within tile
    let x_offset = world_x % tile_width;
    let y_offset = world_y % tile_height;
    [x_offset, y_offset]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shader adds the (small) distance from the anchor to the phase and
    /// takes the fraction. That has to agree with the grid a full-precision
    /// world coordinate would give — in x to within a hair of a cell, and in
    /// y including which row (odd or even) a point is in, which is what the
    /// stagger of a brick pattern depends on.
    #[test]
    fn grid_phase_reproduces_the_world_anchored_grid() {
        let anchor = [1_404_812.37, 7_503_991.81];
        let cell = [23.5, 17.25];
        for ppm in [10.0, 1.0 / 3.3, 0.02] {
            let phase = pattern_grid_phase(anchor, ppm, cell);
            for d in [[0.0, 0.0], [3.7, -12.9], [-250.0, 480.5]] {
                // What the shader computes, in f32.
                let gx = phase[0] + (d[0] as f32 * ppm as f32) / cell[0] as f32;
                let gy = phase[1] + (-d[1] as f32 * ppm as f32) / cell[1] as f32;
                // The truth, in f64 from the world origin.
                let wx = (anchor[0] + d[0]) * ppm / cell[0];
                let wy = -(anchor[1] + d[1]) * ppm / cell[1];
                let dx = (gx as f64 - wx).rem_euclid(1.0);
                assert!(dx.min(1.0 - dx) < 1e-3, "x off by {dx} cells at ppm {ppm}");
                let dy = (gy as f64 - wy).rem_euclid(2.0);
                assert!(dy.min(2.0 - dy) < 1e-3, "y off by {dy} cells at ppm {ppm}");
            }
        }
    }

    /// Each pattern takes its own token's colour; transparency and alpha
    /// survive, so the pattern keeps its shape and its soft edges.
    #[test]
    fn recolouring_paints_each_pattern_in_its_own_colour() {
        // Two patterns side by side in a 3 px wide atlas, one pixel spare.
        let day = [1, 2, 3, 255, 1, 2, 3, 0, 9, 9, 9, 128];
        let patterns = [([0, 0, 1, 1], "CHGRD".into()), ([2, 0, 1, 1], "CHMGD".into())];
        let night = |token: &str| (token == "CHGRD").then_some([40, 30, 20]);
        let out = recolour_atlas(&day, 3, &patterns, night);
        assert_eq!(out, [40, 30, 20, 255, 1, 2, 3, 0, 9, 9, 9, 128]);
    }

    /// Every pattern in the library has a picture, in the colour the library
    /// gives it. FOULAR01 (foul ground) and CROSSX01 were missing, so those
    /// areas were drawn without their pattern, and every colour was a guess.
    #[test]
    fn the_atlas_holds_every_pattern_in_its_own_colour() {
        let atlas: PatternAtlasJson =
            serde_json::from_str(include_str!("../../assets/patterns/atlas.json")).unwrap();
        let img = image::load_from_memory(include_bytes!("../../assets/patterns/atlas.png"))
            .unwrap()
            .to_rgba8();
        let engine = crate::s52::S52Engine::load("assets/s52/chartsymbols.xml").unwrap();
        for def in crate::s52::patterns::PATTERNS {
            // PRTSUR01 is drawn as strokes by tiles::builder, and no chart
            // object asks for OVERSC01: it is for the display's own use.
            if matches!(def.name, "PRTSUR01" | "OVERSC01") {
                continue;
            }
            let entry = atlas.patterns.get(def.name).unwrap_or_else(|| panic!("no {}", def.name));
            assert!(def.color_ref.ends_with(&entry.colour), "{}: {}", def.name, entry.colour);
            let want = engine.tables.get_color_f32(&entry.colour).expect("a known colour");
            let want = [0, 1, 2].map(|i| (want[i] * 255.0).round() as u8);
            let [x, y, w, h] = entry.rect;
            let mut ink = 0;
            for (px, py) in (y..y + h).flat_map(|py| (x..x + w).map(move |px| (px, py))) {
                let p = img.get_pixel(px, py).0;
                if p[3] > 0 {
                    ink += 1;
                    assert_eq!(p[..3], want, "{}", def.name);
                }
            }
            assert!(ink > 0, "{} is empty", def.name);
        }
    }
}
