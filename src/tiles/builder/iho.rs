//! Puts what the IHO's S-101 rules want drawn (`crate::iho`) into a tile.

use s101::{Draw, Item, LineKind, Stroke};

use super::*;
use crate::iho::{category, DREDGED_AREA, priority, tint_name, Drawn, PREFIX};
use crate::render::sectors::{SectorInstance, SECTOR_ARC, SECTOR_LEG};

/// The unit of S-52 line widths, in millimetres. S-101 kept its multiples.
const LINE_WIDTH_MM: f64 = 0.32;
/// A line of text, in millimetres: the unit S-101 offsets come in.
const TEXT_LINE_MM: f64 = 3.51;

/// The width of a letter in the texts of dredged areas, in millimetres.
const LETTER_MM: f64 = 2.0;
/// A contour shorter than this on the screen gets no label.
const CONTOUR_LABEL_MM: f64 = 25.0;

/// The lists of a tile that its charts add to.
pub(super) struct Lists<'a> {
    pub packet: &'a mut TilePacket,
    pub areas: &'a mut Vec<(u8, bool, usize, usize, usize, usize)>,
    pub lines: &'a mut HashMap<LineBatchKey, Vec<Vec<[f32; 2]>>>,
    pub styled_lines: &'a mut LcPolylines,
    pub symbols: &'a mut Vec<(u8, usize)>,
    pub labels: &'a mut Vec<TextParams>,
}

fn line_key(stroke: &Stroke) -> LineStyleKey {
    let pattern = match stroke.kind {
        LineKind::Solid => LinePattern::Solid,
        LineKind::Dashed => LinePattern::Dashed,
        LineKind::Dotted => LinePattern::Dotted,
    };
    LineStyleKey::new(pattern, (stroke.width / LINE_WIDTH_MM).round().clamp(1.0, 255.0) as u8, stroke.colour.as_str())
}

impl TileBuilder<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_drawn(
        &self,
        drawn: &Drawn,
        ctx: &LoadedChartContext<'_>,
        bounds: &TileBounds,
        detailed_coverages: &[[[f64; 2]; 3]],
        finer: &Finer,
        is_background: bool,
        to: &mut Lists<'_>,
    ) {
        // Room for a symbol or a text that starts outside the tile.
        let margin = (bounds.max_x - bounds.min_x) * 0.05;
        let mut order: Vec<usize> = Vec::new();
        for (i, feature) in ctx.chart.features.iter().enumerate() {
            let near = match (&feature.area_geometry, &feature.line_geometry, &feature.point_geometry) {
                (Some(g), ..) => bbox_is_degenerate(g.extent) || g.extent.intersects_tile(bounds),
                (_, Some(g), _) => g.extent.intersects_tile(bounds),
                (.., Some(p)) => {
                    let (x, y) = crate::tiles::latlon_to_mercator(p.x, p.y);
                    (bounds.min_x - margin..=bounds.max_x + margin).contains(&x)
                        && (bounds.min_y - margin..=bounds.max_y + margin).contains(&y)
                }
                _ => false,
            };
            if near && !drawn.features[i].is_empty() {
                order.push(i);
            }
        }
        // Two S-101 priorities can be one of Manx's: the lower one first.
        order.sort_by_key(|&i| drawn.features[i].iter().map(|item| item.priority).min());
        for i in order {
            self.build_drawn_feature(drawn, i, ctx, bounds, detailed_coverages, finer, is_background, to);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_drawn_feature(
        &self,
        drawn: &Drawn,
        index: usize,
        ctx: &LoadedChartContext<'_>,
        bounds: &TileBounds,
        detailed_coverages: &[[[f64; 2]; 3]],
        finer: &Finer,
        is_background: bool,
        to: &mut Lists<'_>,
    ) {
        let Some(engine) = self.s52_engine else { return };
        let feature = &ctx.chart.features[index];
        let is_point = feature.point_geometry.is_some();
        // A symbol out of its scale range first shrinks, then goes.
        let scale_of = |item: &Item| {
            should_render_at_scale_ex(
                feature,
                self.view_scale_denominator(),
                item.at_every_scale || category(item) == DisplayCategory::Displaybase,
                is_point,
                self.super_scamin_scale(ctx.info),
            )
        };
        let items: Vec<(&Item, f32)> =
            drawn.features[index].iter().map(|item| (item, scale_of(item))).filter(|(_, scale)| *scale > 0.0).collect();
        if items.is_empty() {
            return;
        }
        let colour = |token: &str| engine.get_color_index(token).unwrap_or(0) as u32;

        self.fill(&items, feature, ctx, bounds, finer, is_background, to);

        let polylines = |edges: &[u32], above: u8| -> Vec<Vec<[f64; 2]>> {
            let refs = match (&feature.area_geometry, &feature.line_geometry) {
                (Some(g), _) => &g.edge_refs,
                (_, Some(g)) => &g.edge_refs,
                _ => return Vec::new(),
            };
            // The pieces of the object between the edges that are left out.
            let left_out = |e: &crate::senc::EdgeRef| {
                !edges.is_empty() && !edges.contains(&e.index()) || drawn.gives_way(e.index(), above)
            };
            refs.split(left_out)
                .filter(|run| !run.is_empty())
                .flat_map(|run| {
                    let part = crate::senc::LineGeometry { extent: Default::default(), edge_refs: run.to_vec() };
                    part.resolve_global(&ctx.chart.edge_table, ctx.info.ref_lat, ctx.info.ref_lon)
                })
                .collect()
        };
        let simplify = self.view_meters_per_pixel as f64 * 0.5;
        let local = |line: &[[f64; 2]]| line.iter().map(|p| self.global_to_vertex(*p, bounds)).collect::<Vec<_>>();

        // Where the symbols and the texts of the object stand.
        let place = match (&feature.point_geometry, &feature.area_geometry) {
            (Some(p), _) => {
                let (x, y) = crate::tiles::latlon_to_mercator(p.x, p.y);
                Some([x, y])
            }
            (_, Some(g)) => {
                let e = area_bounds_global(g, ctx.info.ref_lat, ctx.info.ref_lon);
                e.map(|e| point_in_area(g, ctx.info, [(e.min_x + e.max_x) / 2.0, (e.min_y + e.max_y) / 2.0]))
            }
            _ => polylines(&[], u8::MAX).iter().max_by_key(|l| l.len()).and_then(|l| polyline_midpoint(l)).map(|(x, y)| [x, y]),
        };
        // A place outside the tile is another tile's to draw, and one under a
        // more detailed chart is that chart's.
        let place = place.filter(|p| {
            (bounds.min_x..bounds.max_x).contains(&p[0])
                && (bounds.min_y..bounds.max_y).contains(&p[1])
                && !point_in_any_triangle(*p, detailed_coverages)
        });
        // How long the object is on the screen.
        let extent = match (&feature.area_geometry, &feature.line_geometry) {
            (Some(g), _) => area_bounds_global(g, ctx.info.ref_lat, ctx.info.ref_lon).map(|e| [e.max_x - e.min_x, e.max_y - e.min_y]),
            (_, Some(g)) => {
                let [a, b] = [(g.extent.min_y, g.extent.min_x), (g.extent.max_y, g.extent.max_x)]
                    .map(|(lat, lon)| crate::tiles::latlon_to_mercator(lat, lon));
                Some([b.0 - a.0, b.1 - a.1])
            }
            _ => None,
        };
        let length_mm = extent.map_or(0.0, |[w, h]| w.max(h)) / (self.view_meters_per_pixel * self.view_ppmm) as f64;
        // Whether the area is as wide as a text at the place where it stands.
        let has_room = |mm: f64| {
            let (Some([x, y]), Some(g)) = (place, &feature.area_geometry) else { return false };
            let half = mm / 2.0 * (self.view_meters_per_pixel * self.view_ppmm) as f64;
            let mut ends = [false; 2];
            g.for_each_triangle_global(ctx.info.ref_lat, ctx.info.ref_lon, |t| {
                for (end, x) in ends.iter_mut().zip([x - half, x + half]) {
                    *end = *end || point_in_any_triangle([x, y], &[t]);
                }
            });
            ends == [true; 2]
        };
        let position = place.map(|p| self.global_to_vertex(p, bounds));
        let mut sounding = false;
        let skip_name = is_point && self.skip_buoy_name(s57_code_to_acronym(feature.type_code));

        for (pass, (item, scale)) in items.iter().enumerate() {
            let prio = priority(item);
            let key = |style| LineBatchKey::new_with_priority(prio, pass.min(255) as u8, style, 0, is_background);
            match &item.draw {
                Draw::Fill { .. } | Draw::Pattern(_) => {}
                Draw::Stroke { stroke, edges } => {
                    for line in polylines(edges, item.priority) {
                        for piece in cut(finer, clip_polyline(&line, bounds)) {
                            let piece = crate::tiles::clip::simplify_polyline(&piece, simplify);
                            if piece.len() > 1 {
                                to.lines.entry(key(line_key(stroke))).or_default().push(local(&piece));
                            }
                        }
                    }
                }
                Draw::LineStyle(name) => {
                    let Some(symbol) = crate::render::lc_symbol_index(&format!("{PREFIX}{name}")) else {
                        log::warn!("S-101 line style {name} is not in the table");
                        continue;
                    };
                    let colour = get_line_style_table().and_then(|t| t.get(&format!("{PREFIX}{name}"))).map_or("CHBLK", |s| s.color_ref.as_str());
                    for line in polylines(&[], item.priority) {
                        for (piece, start) in cut_arc(finer, clip_polyline_arc(&lc_direction(line), bounds)) {
                            if piece.len() > 1 {
                                let key = key(LineStyleKey::complex(symbol, colour));
                                to.styled_lines.entry(key).or_default().push((local(&piece), start as f32));
                            }
                        }
                    }
                }
                Draw::Symbol { name, rotation, true_north } => {
                    let Some(position) = position else { continue };
                    // The digits of a depth, or of a contour. Manx writes
                    // depths as text, in the mariner's unit.
                    let contour = name.starts_with("SAFCON");
                    if contour && length_mm < CONTOUR_LABEL_MM {
                        continue;
                    }
                    if contour || name.starts_with("SOUND") {
                        let depth = feature.attribute_float(if contour { "VALDCO" } else { "VALSOU" });
                        if let (false, Some(depth)) = (sounding, depth) {
                            // Zero would be written as a drying height.
                            let depth = if contour && depth == 0.0 { f64::MIN_POSITIVE } else { depth };
                            let info = sndfrm02(depth, feature, &engine.settings);
                            to.packet.text_instances.push(SoundingInstance {
                                position,
                                depth: depth as f32,
                                flags: info.to_flags(),
                                scale: if contour { 1.3 } else { 1.8 },
                                color_index: colour(info.color_token()),
                            });
                            sounding = true;
                        }
                        continue;
                    }
                    let Some(symbol_id) = symbol_or_question_mark(&format!("{PREFIX}{name}")) else { continue };
                    to.symbols.push((prio, to.packet.symbol_instances.len()));
                    to.packet.symbol_instances.push(SymbolInstance {
                        position,
                        symbol_id,
                        rotation: rotation.to_radians() as f32,
                        disp_prio: prio as u32,
                        scale: *scale,
                        true_bearing: *true_north as u32,
                    });
                }
                Draw::Text(text) => {
                    let group = item.groups.iter().find(|g| **g < 100).map_or(0, |g| *g as u8);
                    let (Some(position), false) = (position, self.should_skip_text(group) || skip_name && item.groups.contains(&21)) else { continue };
                    // The depth of a dredged area only when it fits in there:
                    // a channel is a chain of small ones.
                    if item.groups.contains(&DREDGED_AREA) && !has_room(text.text.len() as f64 * LETTER_MM) {
                        continue;
                    }
                    let lines = |mm: f64| (mm / TEXT_LINE_MM).round() as i32;
                    to.labels.push(TextParams {
                        position,
                        text: sanitize_bitmap_text(&text.text),
                        color: engine.get_color(&text.colour).unwrap_or([0.0, 0.0, 0.0, 1.0]),
                        color_index: colour(&text.colour),
                        scale: s52_text_scale(text.size as u8, 5, self.view_ppmm),
                        bold: false,
                        space: crate::render::text_layout::SPACE_STANDARD,
                        hjust: [HJust::Left, HJust::Center, HJust::Right][(text.horizontal + 1) as usize],
                        vjust: [VJust::Top, VJust::Center, VJust::Bottom][(text.vertical + 1) as usize],
                        xoffs: lines(text.offset[0]),
                        yoffs: lines(text.offset[1]),
                        disp_prio: prio,
                        dis: group,
                    });
                }
                Draw::Ray { stroke, bearing, length } => {
                    let bearing = bearing.to_radians() as f32;
                    to.packet.sector_instances.extend(self.sector(position, stroke, SECTOR_LEG, *length, [bearing; 2], prio));
                }
                Draw::Arc { stroke, radius, start, sweep } => {
                    let bearings = [start, &(start + sweep)].map(|b| b.to_radians() as f32);
                    to.packet.sector_instances.extend(self.sector(position, stroke, SECTOR_ARC, *radius, bearings, prio));
                }
            }
        }
    }

    fn sector(
        &self,
        position: Option<[f32; 2]>,
        stroke: &Stroke,
        kind: u32,
        radius_mm: f64,
        bearings: [f32; 2],
        prio: u8,
    ) -> Option<SectorInstance> {
        let ppmm = self.view_ppmm.max(1.0);
        let style = crate::render::s52_styles::style_for_key(&line_key(stroke), ppmm, self.s52_engine.map(|e| &e.tables));
        Some(SectorInstance {
            position: position?,
            // Half size, as in `light_sector_instances`: the two engines
            // are to be compared.
            radius_px: (radius_mm * 0.5) as f32 * ppmm,
            width_px: style.width_px,
            bearings,
            dash_px: [style.dash_on_px, style.dash_off_px],
            color_index: style.color_index,
            kind,
            disp_prio: prio as u32,
        })
    }

    /// The colour and the pattern of an area.
    #[allow(clippy::too_many_arguments)]
    fn fill(
        &self,
        items: &[(&Item, f32)],
        feature: &Feature,
        ctx: &LoadedChartContext<'_>,
        bounds: &TileBounds,
        finer: &Finer,
        is_background: bool,
        to: &mut Lists<'_>,
    ) {
        let (Some(geom), Some(engine)) = (&feature.area_geometry, self.s52_engine) else { return };
        for (item, _) in items {
            let prio = priority(item);
            let mut colour = None;
            let mut no_data = false;
            let pattern;
            match &item.draw {
                Draw::Fill { colour: token, transparency } => {
                    no_data = token == "NODTA";
                    pattern = tint_name(token, *transparency).and_then(|name| crate::render::pattern_id_from_name(&name));
                    if pattern.is_none() {
                        colour = engine.get_color_index(token).map(u32::from);
                    }
                }
                Draw::Pattern(name) => pattern = crate::render::pattern_id_from_name(&format!("{PREFIX}{name}")),
                _ => continue,
            }
            if colour.is_none() && pattern.is_none() {
                continue;
            }
            let packet = &mut *to.packet;
            let (from, pattern_from) = (packet.area_vertices.len(), packet.pattern_vertices.len());
            let mut triangle = |points: &[[f64; 2]]| {
                for p in points {
                    push_area_and_pattern_vertex(packet, self.global_to_vertex(*p, bounds), colour, pattern, prio);
                }
            };
            geom.for_each_triangle_global(ctx.info.ref_lat, ctx.info.ref_lon, |tri| {
                let codes = tri.map(|p| outcode(p, bounds));
                if self.below_min_triangle_area_f64(&tri) || codes[0] & codes[1] & codes[2] != 0 {
                } else if codes == [0; 3] {
                    triangle(&tri);
                } else {
                    triangle(&triangulate_fan(&clip_triangle(tri, bounds)));
                }
            });
            // As in `build_areas`: over a finer chart only the depths and the
            // land beneath it, and not that nothing is known there.
            if !finer.is_empty() && (prio >= 2 || no_data) {
                cut_away(finer, bounds, &mut to.packet.area_vertices, from, |v| (v.position, v.shade), |v, position, shade| {
                    AreaVertex { position, shade, ..v }
                });
                cut_away(finer, bounds, &mut to.packet.pattern_vertices, pattern_from, |v| (v.position, 0.0), |v, position, _| {
                    crate::render::PatternVertex { position, ..v }
                });
            }
            to.areas.push((
                prio,
                is_background,
                from,
                to.packet.area_vertices.len(),
                pattern_from,
                to.packet.pattern_vertices.len(),
            ));
        }
    }
}
