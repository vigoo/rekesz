use std::{collections::HashMap, path::PathBuf, sync::OnceLock};

use geojson::{FeatureCollection, GeoJson, GeometryValue};
use rayon::prelude::*;
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

use super::labels::{GlyphAtlas, LabelPlacer, LabelRect};
use super::network::NetworkStatsSnapshot;
use super::{Camera, MapTheme};

const COUNTRIES: &str = include_str!("../../assets/map/ne_110m_admin_0_countries.geojson");
const BORDERS: &str = include_str!("../../assets/map/ne_110m_admin_0_boundary_lines_land.geojson");
const COASTLINES: &str = include_str!("../../assets/map/ne_110m_coastline.geojson");
const LAKES: &str = include_str!("../../assets/map/ne_110m_lakes.geojson");
const PLACES: &str = include_str!("../../assets/map/ne_110m_populated_places.geojson");
const STYLE: &str = include_str!("../../assets/map/rekesz-style.json");
const GLYPHS_0_255: &[u8] = include_bytes!("../../assets/map/glyphs/Noto_Sans_Regular/0-255.pbf");
const SPRITE_INDEX: &str = include_str!("../../assets/map/sprites/rekesz.json");
const SPRITE_IMAGE: &[u8] = include_bytes!("../../assets/map/sprites/rekesz.png");
static COUNTRIES_DATA: OnceLock<Result<FeatureCollection, String>> = OnceLock::new();
static BORDERS_DATA: OnceLock<Result<FeatureCollection, String>> = OnceLock::new();
static COASTLINES_DATA: OnceLock<Result<FeatureCollection, String>> = OnceLock::new();
static LAKES_DATA: OnceLock<Result<FeatureCollection, String>> = OnceLock::new();
static PLACES_DATA: OnceLock<Result<FeatureCollection, String>> = OnceLock::new();
static STYLE_DATA: OnceLock<Result<BundledStyle, String>> = OnceLock::new();
static TILE_DOWNLOAD_POOL: OnceLock<Result<rayon::ThreadPool, String>> = OnceLock::new();

#[derive(serde::Deserialize)]
struct BundledStyle {
    version: u32,
    background: String,
    land: String,
    water: String,
    coastline: LineStyle,
    boundary: LineStyle,
    place: PlaceStyle,
    font_stack: String,
    glyphs: String,
    sprite: String,
}

#[derive(serde::Deserialize)]
struct LineStyle {
    color: String,
    width: f32,
}

#[derive(serde::Deserialize)]
struct PlaceStyle {
    color: String,
    radius: f32,
    maximum_scalerank: i64,
}

pub struct RenderedMap {
    pub image: image::RgbaImage,
    pub network: NetworkStatsSnapshot,
    pub detail_tiles: usize,
    pub detail_error: Option<String>,
}

struct Projection {
    center: (f64, f64),
    world: f64,
    size: (f64, f64),
    zoom: f64,
    theme: MapTheme,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TileId {
    zoom: u8,
    x: u32,
    y: u32,
}

type TileDownload = (
    TileId,
    Result<Option<super::network::CachedResource>, String>,
);

impl Projection {
    #[cfg(test)]
    fn new(camera: Camera, width: u32, height: u32) -> Self {
        Self::with_theme(camera, width, height, MapTheme::Dark)
    }

    fn with_theme(camera: Camera, width: u32, height: u32, theme: MapTheme) -> Self {
        Self {
            center: super::mercator_project(camera.center),
            world: 256.0 * 2_f64.powf(camera.zoom),
            size: (f64::from(width), f64::from(height)),
            zoom: camera.zoom,
            theme,
        }
    }

    fn point(&self, coordinate: &[f64]) -> Option<(f32, f32)> {
        let longitude = *coordinate.first()?;
        let latitude = *coordinate.get(1)?;
        if !longitude.is_finite() || !latitude.is_finite() {
            return None;
        }
        let latitude = latitude.clamp(-85.051_13, 85.051_13).to_radians();
        let x = (longitude + 180.0) / 360.0;
        let y = (1.0 - latitude.tan().asinh() / std::f64::consts::PI) / 2.0;
        let wrapped_x = (x - self.center.0 + 0.5).rem_euclid(1.0) - 0.5;
        Some((
            (self.size.0 / 2.0 + wrapped_x * self.world) as f32,
            (self.size.1 / 2.0 + (y - self.center.1) * self.world) as f32,
        ))
    }
}

fn collection(data: &str, name: &str) -> Result<FeatureCollection, String> {
    match data.parse::<GeoJson>().map_err(|error| error.to_string())? {
        GeoJson::FeatureCollection(value) => Ok(value),
        _ => Err(format!("bundled {name} is not a feature collection")),
    }
}

fn cached_collection(
    cache: &'static OnceLock<Result<FeatureCollection, String>>,
    data: &'static str,
    name: &'static str,
) -> Result<&'static FeatureCollection, String> {
    cache
        .get_or_init(|| collection(data, name))
        .as_ref()
        .map_err(Clone::clone)
}

fn bundled_style() -> Result<&'static BundledStyle, String> {
    STYLE_DATA
        .get_or_init(|| {
            let style: BundledStyle = serde_json::from_str(STYLE).map_err(|e| e.to_string())?;
            if style.version != 1
                || style.font_stack != "Noto Sans Regular"
                || style.glyphs != "glyphs/{fontstack}/{range}.pbf"
                || style.sprite != "sprites/rekesz"
            {
                return Err("unsupported bundled map style resources".to_owned());
            }
            if !style.coastline.width.is_finite()
                || style.coastline.width <= 0.0
                || !style.boundary.width.is_finite()
                || style.boundary.width <= 0.0
                || !style.place.radius.is_finite()
                || style.place.radius <= 0.0
                || style.place.maximum_scalerank < 0
            {
                return Err("invalid numeric value in bundled map style".to_owned());
            }
            for color in [
                &style.background,
                &style.land,
                &style.water,
                &style.coastline.color,
                &style.boundary.color,
                &style.place.color,
            ] {
                style_color(color)?;
            }
            if GLYPHS_0_255.is_empty()
                || serde_json::from_str::<serde_json::Value>(SPRITE_INDEX).is_err()
                || image::load_from_memory_with_format(SPRITE_IMAGE, image::ImageFormat::Png)
                    .is_err()
            {
                return Err("invalid bundled glyph or sprite resource".to_owned());
            }
            Ok(style)
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn style_color(value: &str) -> Result<[u8; 4], String> {
    let value = value
        .strip_prefix('#')
        .ok_or_else(|| format!("invalid style color {value}"))?;
    if value.len() != 6 {
        return Err(format!("invalid style color #{value}"));
    }
    let color = u32::from_str_radix(value, 16).map_err(|error| error.to_string())?;
    Ok([
        ((color >> 16) & 0xff) as u8,
        ((color >> 8) & 0xff) as u8,
        (color & 0xff) as u8,
        255,
    ])
}

fn add_line(path: &mut PathBuilder, line: &[geojson::Position], projection: &Projection) {
    let mut started = false;
    let mut previous_x = 0.0_f32;
    for coordinate in line {
        let Some((mut x, y)) = projection.point(coordinate.as_slice()) else {
            continue;
        };
        if started {
            let world = projection.world as f32;
            while x - previous_x > world / 2.0 {
                x -= world;
            }
            while previous_x - x > world / 2.0 {
                x += world;
            }
            path.line_to(x, y)
        } else {
            path.move_to(x, y);
            started = true
        }
        previous_x = x;
    }
}

fn paint(color: [u8; 4]) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(color[0], color[1], color[2], color[3]);
    paint
}

fn visible_tiles(camera: Camera, viewport: (u32, u32), maximum_zoom: u8) -> Vec<TileId> {
    let zoom = (camera.zoom.floor().max(0.0) as u8).min(maximum_zoom);
    let count = 1_i64 << zoom;
    let (center_x, center_y) = super::mercator_project(camera.center);
    let render_world = 256.0 * 2_f64.powf(camera.zoom);
    let source_scale = count as f64;
    let half_x = f64::from(viewport.0) / (2.0 * render_world);
    let half_y = f64::from(viewport.1) / (2.0 * render_world);
    let min_x = ((center_x - half_x) * source_scale).floor() as i64;
    let max_x = ((center_x + half_x) * source_scale).floor() as i64;
    let min_y = (((center_y - half_y) * source_scale).floor() as i64).clamp(0, count - 1);
    let max_y = (((center_y + half_y) * source_scale).floor() as i64).clamp(0, count - 1);
    let mut tiles = Vec::new();
    let x_end = if max_x - min_x + 1 >= count {
        min_x + count - 1
    } else {
        max_x
    };
    for y in min_y..=max_y {
        for x in min_x..=x_end {
            tiles.push(TileId {
                zoom,
                x: x.rem_euclid(count) as u32,
                y: y as u32,
            });
        }
    }
    tiles
}

fn download_tiles(
    tiles: &[TileId],
    cancelled: &(impl Fn() -> bool + Sync),
    fetch: impl Fn(TileId) -> Result<Option<super::network::CachedResource>, String> + Sync,
) -> Result<Vec<TileDownload>, String> {
    let pool = TILE_DOWNLOAD_POOL
        .get_or_init(|| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(4)
                .thread_name(|index| format!("map-tile-{index}"))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(Clone::clone)?;
    Ok(pool.install(|| {
        tiles
            .par_iter()
            .map(|tile| {
                if cancelled() {
                    (*tile, Err("map render cancelled".to_owned()))
                } else {
                    (*tile, fetch(*tile))
                }
            })
            .collect()
    }))
}

fn tile_origin(projection: &Projection, tile: TileId) -> (f64, f64, f64) {
    let count = f64::from(1_u32 << tile.zoom);
    let tile_center_x = (f64::from(tile.x) + 0.5) / count;
    let wrapped_center_x = (tile_center_x - projection.center.0 + 0.5).rem_euclid(1.0) - 0.5;
    let tile_world_span = projection.world / count;
    let origin_x =
        projection.size.0 / 2.0 + wrapped_center_x * projection.world - 0.5 * tile_world_span;
    let origin_y = projection.size.1 / 2.0
        + (f64::from(tile.y) / count - projection.center.1) * projection.world;
    (origin_x, origin_y, tile_world_span)
}

fn tile_point(origin: (f64, f64, f64), extent: f64, x: i32, y: i32) -> (f32, f32) {
    let (origin_x, origin_y, span) = origin;
    (
        (origin_x + (f64::from(x) / extent) * span) as f32,
        (origin_y + (f64::from(y) / extent) * span) as f32,
    )
}

fn draw_mvt_line(
    builder: &mut PathBuilder,
    line: &fast_mvt::MvtLineString,
    origin: (f64, f64, f64),
    extent: f64,
) {
    for (index, coordinate) in line.0.iter().enumerate() {
        let (x, y) = tile_point(origin, extent, coordinate.x, coordinate.y);
        if index == 0 {
            builder.move_to(x, y);
        } else {
            builder.line_to(x, y);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LabelKind {
    Country,
    State,
    Capital,
    City,
    Town,
    Village,
    WaterSea,
    WaterBody,
    MountainPeak,
    Park,
}

#[derive(Clone, Debug)]
struct MapLabelCandidate {
    text: String,
    dedup_key: String,
    x: f32,
    y: f32,
    priority: i32,
    kind: LabelKind,
}

#[derive(Default)]
struct FeatureProps<'a> {
    class: Option<&'a str>,
    subclass: Option<&'a str>,
    name: Option<&'a str>,
    name_latin: Option<&'a str>,
    name_en: Option<&'a str>,
    admin_level: Option<i64>,
    maritime: bool,
    rank: Option<i64>,
    capital: Option<i64>,
    ele: Option<i64>,
}

impl<'a> FeatureProps<'a> {
    fn from_feature(feature: fast_mvt::MvtFeatureRef<'a>) -> Self {
        let mut props = Self::default();
        for item in feature.properties() {
            let Ok((key, value)) = item else {
                continue;
            };
            match key {
                "class" => props.class = value_as_str(value),
                "subclass" => props.subclass = value_as_str(value),
                "name" => props.name = value_as_str(value),
                "name:latin" => props.name_latin = value_as_str(value),
                "name:en" => props.name_en = value_as_str(value),
                "admin_level" => props.admin_level = value_as_i64(value),
                "maritime" => props.maritime = value_as_i64(value).unwrap_or(0) != 0,
                "rank" => props.rank = value_as_i64(value),
                "capital" => props.capital = value_as_i64(value),
                "ele" => props.ele = value_as_i64(value),
                _ => {}
            }
        }
        props
    }

    fn best_label_name(&self) -> Option<&'a str> {
        let atlas = GlyphAtlas::bundled();
        // Prefer `name:latin` (preserves local European accents), then `name:en`, then `name`.
        for candidate in [self.name_latin, self.name_en, self.name]
            .into_iter()
            .flatten()
        {
            let trimmed = candidate.trim();
            if !trimmed.is_empty() && atlas.renderable_ratio(trimmed) >= 0.75 {
                return Some(trimmed);
            }
        }
        None
    }
}

fn value_as_str<'a>(value: fast_mvt::MvtValueRef<'a>) -> Option<&'a str> {
    match value {
        fast_mvt::MvtValueRef::String(s) => Some(s),
        _ => None,
    }
}

fn value_as_i64(value: fast_mvt::MvtValueRef<'_>) -> Option<i64> {
    match value {
        fast_mvt::MvtValueRef::Int(v) | fast_mvt::MvtValueRef::SInt(v) => Some(v),
        fast_mvt::MvtValueRef::UInt(v) => i64::try_from(v).ok(),
        fast_mvt::MvtValueRef::Float(v) if v.is_finite() => Some(v.round() as i64),
        fast_mvt::MvtValueRef::Double(v) if v.is_finite() => Some(v.round() as i64),
        fast_mvt::MvtValueRef::Bool(b) => Some(i64::from(b)),
        fast_mvt::MvtValueRef::String(s) => s.trim().parse::<i64>().ok(),
        fast_mvt::MvtValueRef::Float(_)
        | fast_mvt::MvtValueRef::Double(_)
        | fast_mvt::MvtValueRef::Null => None,
    }
}

fn mvt_geometry_to_path(
    geometry: &fast_mvt::MvtGeometry,
    origin: (f64, f64, f64),
    extent: f64,
) -> Option<tiny_skia::Path> {
    let mut builder = PathBuilder::new();
    match geometry {
        fast_mvt::MvtGeometry::LineString(line) => {
            draw_mvt_line(&mut builder, line, origin, extent)
        }
        fast_mvt::MvtGeometry::MultiLineString(lines) => {
            for line in &lines.0 {
                draw_mvt_line(&mut builder, line, origin, extent);
            }
        }
        fast_mvt::MvtGeometry::Polygon(polygon) => {
            draw_mvt_line(&mut builder, polygon.exterior(), origin, extent);
            builder.close();
            for ring in polygon.interiors() {
                draw_mvt_line(&mut builder, ring, origin, extent);
                builder.close();
            }
        }
        fast_mvt::MvtGeometry::MultiPolygon(polygons) => {
            for polygon in &polygons.0 {
                draw_mvt_line(&mut builder, polygon.exterior(), origin, extent);
                builder.close();
                for ring in polygon.interiors() {
                    draw_mvt_line(&mut builder, ring, origin, extent);
                    builder.close();
                }
            }
        }
        _ => return None,
    }
    builder.finish()
}

fn mvt_point_screen(
    geometry: &fast_mvt::MvtGeometry,
    origin: (f64, f64, f64),
    extent: f64,
) -> Option<(f32, f32)> {
    match geometry {
        fast_mvt::MvtGeometry::Point(pt) => Some(tile_point(origin, extent, pt.0.x, pt.0.y)),
        fast_mvt::MvtGeometry::MultiPoint(pts) => pts
            .0
            .first()
            .map(|pt| tile_point(origin, extent, pt.0.x, pt.0.y)),
        fast_mvt::MvtGeometry::Polygon(poly) => {
            let coords = &poly.exterior().0;
            if coords.is_empty() {
                return None;
            }
            let (mut sx, mut sy) = (0.0_f64, 0.0_f64);
            for c in coords {
                sx += f64::from(c.x);
                sy += f64::from(c.y);
            }
            let n = coords.len() as f64;
            Some(tile_point(
                origin,
                extent,
                (sx / n).round() as i32,
                (sy / n).round() as i32,
            ))
        }
        _ => None,
    }
}

fn stroke_line_path(
    pixmap: &mut Pixmap,
    path: &tiny_skia::Path,
    color: [u8; 4],
    width: f32,
    casing: Option<([u8; 4], f32)>,
    mask: Option<&tiny_skia::Mask>,
) {
    if let Some((casing_color, casing_width)) = casing {
        let mut cpaint = paint(casing_color);
        cpaint.anti_alias = true;
        pixmap.stroke_path(
            path,
            &cpaint,
            &Stroke {
                width: casing_width,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                ..Default::default()
            },
            Transform::identity(),
            mask,
        );
    }
    let mut lpaint = paint(color);
    lpaint.anti_alias = true;
    pixmap.stroke_path(
        path,
        &lpaint,
        &Stroke {
            width,
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Default::default()
        },
        Transform::identity(),
        mask,
    );
}

#[derive(Clone, Copy)]
struct RoadStyle {
    tier: u8,
    color: [u8; 4],
    width: f32,
    casing: Option<([u8; 4], f32)>,
}

fn road_style_for(class: Option<&str>, zoom: f64, theme: MapTheme) -> Option<RoadStyle> {
    if theme == MapTheme::Light {
        return road_style_for_light(class, zoom);
    }
    let casing_dark = [20, 26, 28, 175];
    match class {
        Some("motorway") => {
            let w = if zoom >= 10.0 { 2.8 } else { 2.1 };
            Some(RoadStyle {
                tier: 5,
                color: [228, 184, 108, 242],
                width: w,
                casing: Some((casing_dark, w + 1.8)),
            })
        }
        Some("trunk") => {
            let w = if zoom >= 10.0 { 2.3 } else { 1.7 };
            Some(RoadStyle {
                tier: 4,
                color: [216, 194, 140, 232],
                width: w,
                casing: Some((casing_dark, w + 1.4)),
            })
        }
        Some("primary") => {
            if zoom < 5.5 {
                return None;
            }
            let w = if zoom >= 10.0 { 1.9 } else { 1.4 };
            Some(RoadStyle {
                tier: 3,
                color: [200, 194, 172, 220],
                width: w,
                casing: Some(([24, 30, 32, 130], w + 1.1)),
            })
        }
        Some("secondary") => {
            if zoom < 7.5 {
                return None;
            }
            let w = if zoom >= 11.0 { 1.45 } else { 1.05 };
            Some(RoadStyle {
                tier: 2,
                color: [158, 160, 148, 195],
                width: w,
                casing: None,
            })
        }
        Some("tertiary") => {
            if zoom < 9.0 {
                return None;
            }
            Some(RoadStyle {
                tier: 1,
                color: [136, 142, 134, 165],
                width: if zoom >= 12.0 { 1.2 } else { 0.85 },
                casing: None,
            })
        }
        Some("ferry") => Some(RoadStyle {
            tier: 1,
            color: [100, 152, 178, 72],
            width: 0.8,
            casing: None,
        }),
        Some("rail" | "transit") => {
            if zoom < 9.5 {
                return None;
            }
            Some(RoadStyle {
                tier: 0,
                color: [120, 124, 120, 140],
                width: 0.75,
                casing: None,
            })
        }
        Some("minor" | "service" | "track" | "path" | "raceway" | "bridleway") => {
            if zoom < 11.5 {
                return None;
            }
            Some(RoadStyle {
                tier: 0,
                color: [112, 118, 112, 135],
                width: 0.7,
                casing: None,
            })
        }
        // Unknown OpenMapTiles classes (busway, pier, aerialway, etc.): subtle at high zoom only.
        Some(_) => {
            if zoom < 11.5 {
                return None;
            }
            Some(RoadStyle {
                tier: 0,
                color: [112, 118, 112, 125],
                width: 0.7,
                casing: None,
            })
        }
        // Fallback for synthetic or untyped transportation features.
        None => Some(RoadStyle {
            tier: 2,
            color: [190, 181, 160, 230],
            width: 1.2,
            casing: None,
        }),
    }
}

fn road_style_for_light(class: Option<&str>, zoom: f64) -> Option<RoadStyle> {
    match class {
        Some("motorway") => {
            let w = if zoom >= 10.0 { 2.8 } else { 2.1 };
            Some(RoadStyle {
                tier: 5,
                color: [242, 176, 86, 250],
                width: w,
                casing: Some(([192, 132, 62, 210], w + 1.8)),
            })
        }
        Some("trunk") => {
            let w = if zoom >= 10.0 { 2.3 } else { 1.7 };
            Some(RoadStyle {
                tier: 4,
                color: [246, 200, 118, 245],
                width: w,
                casing: Some(([198, 156, 88, 195], w + 1.4)),
            })
        }
        Some("primary") => {
            if zoom < 5.5 {
                return None;
            }
            let w = if zoom >= 10.0 { 1.9 } else { 1.4 };
            Some(RoadStyle {
                tier: 3,
                color: [250, 224, 156, 240],
                width: w,
                casing: Some(([184, 174, 154, 185], w + 1.1)),
            })
        }
        Some("secondary") => {
            if zoom < 7.5 {
                return None;
            }
            let w = if zoom >= 11.0 { 1.45 } else { 1.05 };
            Some(RoadStyle {
                tier: 2,
                color: [252, 250, 244, 240],
                width: w,
                casing: Some(([192, 190, 182, 175], w + 0.9)),
            })
        }
        Some("tertiary") => {
            if zoom < 9.0 {
                return None;
            }
            Some(RoadStyle {
                tier: 1,
                color: [216, 212, 202, 210],
                width: if zoom >= 12.0 { 1.2 } else { 0.85 },
                casing: None,
            })
        }
        Some("ferry") => Some(RoadStyle {
            tier: 1,
            color: [112, 154, 184, 130],
            width: 0.85,
            casing: None,
        }),
        Some("rail" | "transit") => {
            if zoom < 9.5 {
                return None;
            }
            Some(RoadStyle {
                tier: 0,
                color: [168, 170, 168, 165],
                width: 0.75,
                casing: None,
            })
        }
        Some("minor" | "service" | "track" | "path" | "raceway" | "bridleway") => {
            if zoom < 11.5 {
                return None;
            }
            Some(RoadStyle {
                tier: 0,
                color: [204, 200, 192, 180],
                width: 0.7,
                casing: None,
            })
        }
        Some(_) => {
            if zoom < 11.5 {
                return None;
            }
            Some(RoadStyle {
                tier: 0,
                color: [200, 196, 188, 165],
                width: 0.7,
                casing: None,
            })
        }
        None => Some(RoadStyle {
            tier: 2,
            color: [216, 208, 192, 230],
            width: 1.2,
            casing: None,
        }),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VectorTilePass {
    /// Clipped polygon fills (landcover, landuse, park, water, building).
    Fills,
    /// Rivers, canals, and streams.
    Waterways,
    /// Road & rail network with casing hierarchy.
    Roads,
    /// Country & regional administrative borders.
    Boundaries,
    /// Point labels (place, water_name, mountain_peak).
    Labels,
    /// Full single-tile pass (used by unit tests).
    #[cfg(test)]
    All,
}

/// Computes the exact pixel bounding rectangle `(x0, y0, x1, y1)` of a vector tile
/// using a shared integer grid-edge projection so `x1(col) == x0(col + 1)` and
/// `y1(row) == y0(row + 1)` bit-for-bit across all adjacent tiles (including across
/// the antimeridian), eliminating 1px hairline gaps and double-blend seams.
fn tile_screen_rect(
    projection: &Projection,
    tile: TileId,
    width: u32,
    height: u32,
) -> (usize, usize, usize, usize) {
    let count = f64::from(1_u32 << tile.zoom);
    let tile_center_x = (f64::from(tile.x) + 0.5) / count;
    let wrapped_center_x = (tile_center_x - projection.center.0 + 0.5).rem_euclid(1.0) - 0.5;
    let col = (projection.center.0 * count + wrapped_center_x * count - 0.5).round() as i64;
    let row = i64::from(tile.y);
    let edge_x = |c: i64| -> usize {
        let px =
            projection.size.0 / 2.0 + (c as f64 / count - projection.center.0) * projection.world;
        ((px + 0.5).floor() as i64).clamp(0, i64::from(width)) as usize
    };
    let edge_y = |r: i64| -> usize {
        let py =
            projection.size.1 / 2.0 + (r as f64 / count - projection.center.1) * projection.world;
        ((py + 0.5).floor() as i64).clamp(0, i64::from(height)) as usize
    };
    (edge_x(col), edge_y(row), edge_x(col + 1), edge_y(row + 1))
}

fn tile_clip_mask(
    width: u32,
    height: u32,
    rect: (usize, usize, usize, usize),
) -> Option<tiny_skia::Mask> {
    let (x0, y0, x1, y1) = rect;
    let mut mask = tiny_skia::Mask::new(width, height)?;
    if x0 < x1 && y0 < y1 {
        let stride = width as usize;
        let data = mask.data_mut();
        for y in y0..y1 {
            let row = y * stride;
            data[row + x0..row + x1].fill(255);
        }
    }
    Some(mask)
}

struct PreparedVectorTile<'a> {
    layers: Vec<fast_mvt::MvtLayerRef<'a>>,
    origin: (f64, f64, f64),
    screen_rect: (usize, usize, usize, usize),
    clip_mask: Option<tiny_skia::Mask>,
}

fn prepare_vector_tile<'a>(
    reader: &'a fast_mvt::MvtReaderRef<'_>,
    projection: &Projection,
    tile: TileId,
    width: u32,
    height: u32,
    cancelled: &impl Fn() -> bool,
) -> Result<PreparedVectorTile<'a>, String> {
    let mut layers: Vec<fast_mvt::MvtLayerRef<'a>> = Vec::new();
    for layer in reader.layers() {
        if cancelled() {
            return Err("map render cancelled".to_owned());
        }
        match layer.name() {
            "landcover" | "landuse" | "park" | "water" | "waterway" | "building"
            | "transportation" | "boundary" | "place" | "water_name" | "mountain_peak" => {
                if layer.extent() == 0 {
                    return Err("vector tile layer declared zero extent".to_owned());
                }
                layers.push(layer);
            }
            _ => {}
        }
    }
    let origin = tile_origin(projection, tile);
    let screen_rect = tile_screen_rect(projection, tile, width, height);
    let clip_mask = tile_clip_mask(width, height, screen_rect);
    Ok(PreparedVectorTile {
        layers,
        origin,
        screen_rect,
        clip_mask,
    })
}

fn draw_vector_tile_pass(
    pixmap: &mut Pixmap,
    prepared: &PreparedVectorTile<'_>,
    projection: &Projection,
    pass: VectorTilePass,
    labels: &mut Vec<MapLabelCandidate>,
    cancelled: &impl Fn() -> bool,
) -> Result<usize, String> {
    let camera_zoom = projection.zoom;
    let origin = prepared.origin;
    let view_w = pixmap.width() as f32;
    let view_h = pixmap.height() as f32;
    let in_viewport = |x: f32, y: f32| -> bool {
        x.is_finite()
            && y.is_finite()
            && x >= -40.0
            && x <= view_w + 40.0
            && y >= -20.0
            && y <= view_h + 20.0
    };
    let mut painted_features = 0;

    let z_order: &[&str] = match pass {
        VectorTilePass::Fills => &["landcover", "landuse", "park", "water", "building"],
        VectorTilePass::Waterways => &["waterway"],
        VectorTilePass::Roads => &["transportation"],
        VectorTilePass::Boundaries => &["boundary"],
        VectorTilePass::Labels => &["place", "water_name", "mountain_peak"],
        #[cfg(test)]
        VectorTilePass::All => &[
            "landcover",
            "landuse",
            "park",
            "water",
            "waterway",
            "building",
            "transportation",
            "boundary",
            "place",
            "water_name",
            "mountain_peak",
        ],
    };

    // Clip all geometry passes to the exact tile screen rectangle so OpenMapTiles
    // buffer margins never double-blend fills/strokes or overpaint neighboring tiles.
    let tile_mask = prepared.clip_mask.as_ref();
    let mut tile_labels: Vec<MapLabelCandidate> = Vec::new();

    for &target_layer in z_order {
        for layer in prepared
            .layers
            .iter()
            .copied()
            .filter(|l| l.name() == target_layer)
        {
            if cancelled() {
                return Err("map render cancelled".to_owned());
            }
            let extent = f64::from(layer.extent());

            match target_layer {
                "landcover" | "landuse" | "park" => {
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        let color = match (projection.theme, target_layer) {
                            (MapTheme::Dark, "park") => [44, 76, 54, 155],
                            (MapTheme::Light, "park") => [207, 228, 200, 175],
                            (MapTheme::Dark, "landcover") => match props.class {
                                Some("wood" | "forest") => [42, 66, 48, 155],
                                Some("grass" | "meadow" | "farmland") => [54, 74, 54, 105],
                                Some("ice" | "glacier") => [156, 174, 184, 185],
                                Some("rock" | "bare_rock" | "scree") => [78, 82, 76, 155],
                                Some("sand" | "beach") => [98, 92, 74, 150],
                                Some("wetland") => [44, 72, 68, 145],
                                _ => [52, 72, 56, 100],
                            },
                            (MapTheme::Light, "landcover") => match props.class {
                                Some("wood" | "forest") => [210, 227, 202, 175],
                                Some("grass" | "meadow" | "farmland") => [232, 238, 218, 130],
                                Some("ice" | "glacier") => [238, 246, 250, 210],
                                Some("rock" | "bare_rock" | "scree") => [220, 218, 212, 165],
                                Some("sand" | "beach") => [242, 233, 206, 175],
                                Some("wetland") => [206, 224, 220, 160],
                                _ => [226, 233, 220, 120],
                            },
                            (MapTheme::Dark, _) => match props.class {
                                Some(
                                    "residential" | "suburb" | "neighbourhood" | "commercial"
                                    | "industrial",
                                ) => [64, 68, 64, 125],
                                Some("cemetery" | "pitch" | "stadium" | "park" | "wood") => {
                                    [46, 74, 54, 120]
                                }
                                _ => [56, 70, 58, 85],
                            },
                            (MapTheme::Light, _) => match props.class {
                                Some(
                                    "residential" | "suburb" | "neighbourhood" | "commercial"
                                    | "industrial",
                                ) => [232, 229, 222, 155],
                                Some("cemetery" | "pitch" | "stadium" | "park" | "wood") => {
                                    [214, 230, 206, 145]
                                }
                                _ => [235, 233, 226, 110],
                            },
                        };
                        if let Some(path) = mvt_geometry_to_path(&geometry, origin, extent) {
                            let paint = paint(color);
                            pixmap.fill_path(
                                &path,
                                &paint,
                                FillRule::EvenOdd,
                                Transform::identity(),
                                tile_mask,
                            );
                            painted_features += 1;
                        }
                        if target_layer == "park"
                            && camera_zoom >= 8.5
                            && let Some(name) = props.best_label_name()
                            && let Some((x, y)) = mvt_point_screen(&geometry, origin, extent)
                            && in_viewport(x, y)
                        {
                            tile_labels.push(MapLabelCandidate {
                                text: name.to_owned(),
                                dedup_key: name.to_lowercase(),
                                x,
                                y,
                                priority: 180 - props.rank.unwrap_or(10).clamp(0, 30) as i32,
                                kind: LabelKind::Park,
                            });
                        }
                    }
                }
                "water" => {
                    let water_rgba = match projection.theme {
                        MapTheme::Dark => [22, 56, 74, 255],
                        MapTheme::Light => [190, 217, 236, 255],
                    };
                    let paint = paint(water_rgba);
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        if let Some(path) = mvt_geometry_to_path(&geometry, origin, extent) {
                            pixmap.fill_path(
                                &path,
                                &paint,
                                FillRule::EvenOdd,
                                Transform::identity(),
                                tile_mask,
                            );
                            painted_features += 1;
                        }
                    }
                }
                "waterway" => {
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        if matches!(props.class, Some("stream" | "ditch" | "drain"))
                            && camera_zoom < 11.0
                        {
                            continue;
                        }
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        if let Some(path) = mvt_geometry_to_path(&geometry, origin, extent) {
                            let width = match props.class {
                                Some("river") => {
                                    if camera_zoom >= 9.0 {
                                        1.7
                                    } else {
                                        1.2
                                    }
                                }
                                Some("canal") => 1.2,
                                _ => 0.85,
                            };
                            let waterway_rgba = match projection.theme {
                                MapTheme::Dark => [46, 98, 126, 225],
                                MapTheme::Light => [138, 184, 214, 235],
                            };
                            stroke_line_path(pixmap, &path, waterway_rgba, width, None, tile_mask);
                            painted_features += 1;
                        }
                    }
                }
                "building" => {
                    if camera_zoom < 12.5 {
                        continue;
                    }
                    let bldg_rgba = match projection.theme {
                        MapTheme::Dark => [84, 86, 78, 185],
                        MapTheme::Light => [212, 208, 200, 200],
                    };
                    let paint = paint(bldg_rgba);
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        if let Some(path) = mvt_geometry_to_path(&geometry, origin, extent) {
                            pixmap.fill_path(
                                &path,
                                &paint,
                                FillRule::EvenOdd,
                                Transform::identity(),
                                tile_mask,
                            );
                            painted_features += 1;
                        }
                    }
                }
                "transportation" => {
                    // Bucket by tier so motorways & primaries paint cleanly on top of minor roads.
                    let mut tiered: Vec<(RoadStyle, tiny_skia::Path)> = Vec::new();
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        let Some(style) =
                            road_style_for(props.class, camera_zoom, projection.theme)
                        else {
                            continue;
                        };
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        if let Some(path) = mvt_geometry_to_path(&geometry, origin, extent) {
                            tiered.push((style, path));
                        }
                    }
                    tiered.sort_by_key(|(s, _)| s.tier);
                    for (style, path) in tiered {
                        stroke_line_path(
                            pixmap,
                            &path,
                            style.color,
                            style.width,
                            style.casing,
                            tile_mask,
                        );
                        painted_features += 1;
                    }
                }
                "boundary" => {
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        if props.maritime {
                            continue;
                        }
                        let level = props.admin_level.unwrap_or(2);
                        let (color, width, casing) = match (projection.theme, level) {
                            (MapTheme::Dark, ..=2) => (
                                [228, 224, 206, 232],
                                if camera_zoom >= 7.0 { 1.9 } else { 1.4 },
                                Some((
                                    [18, 24, 26, 150],
                                    if camera_zoom >= 7.0 { 3.3 } else { 2.4 },
                                )),
                            ),
                            (MapTheme::Light, ..=2) => (
                                [110, 116, 122, 220],
                                if camera_zoom >= 7.0 { 1.8 } else { 1.35 },
                                Some((
                                    [248, 246, 240, 185],
                                    if camera_zoom >= 7.0 { 3.2 } else { 2.3 },
                                )),
                            ),
                            (MapTheme::Dark, 3..=4) if camera_zoom >= 6.5 => {
                                ([158, 166, 158, 145], 0.9, None)
                            }
                            (MapTheme::Light, 3..=4) if camera_zoom >= 6.5 => {
                                ([148, 154, 152, 165], 0.9, None)
                            }
                            _ => continue,
                        };
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        if let Some(path) = mvt_geometry_to_path(&geometry, origin, extent) {
                            stroke_line_path(pixmap, &path, color, width, casing, tile_mask);
                            painted_features += 1;
                        }
                    }
                }
                "place" => {
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        let Some(name) = props.best_label_name() else {
                            continue;
                        };
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        let Some((x, y)) = mvt_point_screen(&geometry, origin, extent) else {
                            continue;
                        };
                        if !in_viewport(x, y) {
                            continue;
                        }
                        let rank = props.rank.unwrap_or(10).clamp(0, 30) as i32;
                        let is_national_capital = props.capital == Some(2);
                        let (kind, priority, display_text) = match props.class {
                            Some("country") => {
                                if camera_zoom > 9.5 {
                                    continue;
                                }
                                (LabelKind::Country, 1000 - rank * 8, name.to_uppercase())
                            }
                            Some("state" | "province") => {
                                if !(5.5..=9.5).contains(&camera_zoom) {
                                    continue;
                                }
                                (LabelKind::State, 420 - rank * 6, name.to_uppercase())
                            }
                            Some("city") => {
                                if is_national_capital {
                                    (LabelKind::Capital, 900 - rank * 5, name.to_owned())
                                } else {
                                    (LabelKind::City, 780 - rank * 10, name.to_owned())
                                }
                            }
                            Some("town") => {
                                if camera_zoom < 6.5 {
                                    continue;
                                }
                                (LabelKind::Town, 560 - rank * 8, name.to_owned())
                            }
                            Some("village" | "suburb" | "hamlet" | "island") => {
                                if camera_zoom < 8.5 {
                                    continue;
                                }
                                (LabelKind::Village, 320 - rank * 6, name.to_owned())
                            }
                            _ => continue,
                        };
                        tile_labels.push(MapLabelCandidate {
                            text: display_text,
                            dedup_key: format!("{:?}:{}", kind, name.to_lowercase()),
                            x,
                            y,
                            priority,
                            kind,
                        });
                        painted_features += 1;
                    }
                }
                "water_name" => {
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        let Some(name) = props.best_label_name() else {
                            continue;
                        };
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        let Some((x, y)) = mvt_point_screen(&geometry, origin, extent) else {
                            continue;
                        };
                        if !in_viewport(x, y) {
                            continue;
                        }
                        let is_sea = matches!(props.class, Some("ocean" | "sea"));
                        let (kind, priority, display_text) = if is_sea {
                            (LabelKind::WaterSea, 640, name.to_uppercase())
                        } else {
                            if camera_zoom < 7.5 {
                                continue;
                            }
                            (LabelKind::WaterBody, 380, name.to_owned())
                        };
                        tile_labels.push(MapLabelCandidate {
                            text: display_text,
                            dedup_key: format!("water:{}", name.to_lowercase()),
                            x,
                            y,
                            priority,
                            kind,
                        });
                        painted_features += 1;
                    }
                }
                "mountain_peak" => {
                    if camera_zoom < 7.0 {
                        continue;
                    }
                    let min_ele = if camera_zoom >= 9.5 { 400 } else { 900 };
                    for feature in layer.features() {
                        if cancelled() {
                            return Err("map render cancelled".to_owned());
                        }
                        let props = FeatureProps::from_feature(feature);
                        let Some(ele) = props.ele.filter(|&e| e >= min_ele && e <= 9000) else {
                            continue;
                        };
                        let Some(name) = props.best_label_name() else {
                            continue;
                        };
                        let geometry = feature.geometry().map_err(|error| error.to_string())?;
                        let Some((x, y)) = mvt_point_screen(&geometry, origin, extent) else {
                            continue;
                        };
                        if !in_viewport(x, y) {
                            continue;
                        }
                        let text = format!("{name} {ele} m");
                        let ele_bonus = (ele as i32 / 20).min(200);
                        let rank_pen = props.rank.unwrap_or(5).clamp(0, 20) as i32 * 5;
                        tile_labels.push(MapLabelCandidate {
                            text,
                            dedup_key: format!("peak:{}", name.to_lowercase()),
                            x,
                            y,
                            priority: 300 + ele_bonus - rank_pen,
                            kind: LabelKind::MountainPeak,
                        });
                        painted_features += 1;
                    }
                }
                _ => {}
            }
        }
    }
    labels.extend(tile_labels);
    Ok(painted_features)
}

#[cfg(test)]
fn draw_vector_tile(
    pixmap: &mut Pixmap,
    bytes: &[u8],
    projection: &Projection,
    tile: TileId,
    _camera_zoom: f64,
    labels: &mut Vec<MapLabelCandidate>,
    cancelled: &impl Fn() -> bool,
) -> Result<usize, String> {
    let reader = fast_mvt::MvtReaderRef::new(bytes).map_err(|error| error.to_string())?;
    let prepared = prepare_vector_tile(
        &reader,
        projection,
        tile,
        pixmap.width(),
        pixmap.height(),
        cancelled,
    )?;
    draw_vector_tile_pass(
        pixmap,
        &prepared,
        projection,
        VectorTilePass::All,
        labels,
        cancelled,
    )
}

fn draw_map_labels(
    pixmap: &mut Pixmap,
    mut candidates: Vec<MapLabelCandidate>,
    zoom: f64,
    theme: MapTheme,
    cancelled: &impl Fn() -> bool,
) -> Result<(), String> {
    if candidates.is_empty() {
        return Ok(());
    }
    let width = pixmap.width();
    let height = pixmap.height();
    let w_f32 = width as f32;
    let h_f32 = height as f32;

    // Keep candidates inside or near the viewport.
    candidates.retain(|c| {
        c.x.is_finite()
            && c.y.is_finite()
            && c.x >= -40.0
            && c.x <= w_f32 + 40.0
            && c.y >= -20.0
            && c.y <= h_f32 + 20.0
    });

    // Deterministic priority sort (highest priority first; stable tie-breaking).
    candidates.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| a.text.cmp(&b.text))
            .then_with(|| a.x.total_cmp(&b.x))
            .then_with(|| a.y.total_cmp(&b.y))
    });

    // O(N) deduplication of identical labels repeated across adjacent tiles.
    let mut seen_by_key: HashMap<String, Vec<(f32, f32)>> = HashMap::new();
    let mut deduped: Vec<MapLabelCandidate> = Vec::with_capacity(candidates.len());
    for cand in candidates {
        if cancelled() {
            return Err("map render cancelled".to_owned());
        }
        let min_dist_sq = match cand.kind {
            LabelKind::Country | LabelKind::WaterSea | LabelKind::State => 220.0_f32 * 220.0,
            _ => 90.0_f32 * 90.0,
        };
        let positions = seen_by_key.entry(cand.dedup_key.clone()).or_default();
        let duplicate = positions.iter().any(|&(px, py)| {
            let dx = px - cand.x;
            let dy = py - cand.y;
            dx * dx + dy * dy < min_dist_sq
        });
        if !duplicate {
            positions.push((cand.x, cand.y));
            deduped.push(cand);
        }
    }

    let atlas = GlyphAtlas::bundled();
    let mut placer = LabelPlacer::new(width, height, 10.0);

    for cand in deduped {
        if cancelled() {
            return Err("map render cancelled".to_owned());
        }
        let (font_px, spacing, bold, fill, halo, halo_px, padding, marker) =
            label_style_for(cand.kind, zoom, theme);

        let (tw, th) = atlas.measure(&cand.text, font_px, spacing);
        if tw < 2.0 {
            continue;
        }

        let placed_pos = if marker == 1 || marker == 2 || marker == 3 {
            // Try right of marker, left of marker, above marker, below marker.
            let offset = if marker == 2 { 7.5 } else { 6.0 };
            let options = [
                (cand.x + offset, cand.y),
                (cand.x - offset - tw, cand.y),
                (cand.x - tw * 0.5, cand.y - th * 0.5 - offset),
                (cand.x - tw * 0.5, cand.y + th * 0.5 + offset),
            ];
            options.into_iter().find(|&(lx, cy)| {
                let rect = LabelRect::new(
                    lx.min(cand.x - 4.0),
                    (cy - th * 0.5).min(cand.y - 4.0),
                    (lx + tw).max(cand.x + 4.0),
                    (cy + th * 0.5).max(cand.y + 4.0),
                );
                placer.try_place(rect, padding)
            })
        } else {
            let lx = cand.x - tw * 0.5;
            let cy = cand.y;
            let rect = LabelRect::new(lx, cy - th * 0.5, lx + tw, cy + th * 0.5);
            placer.try_place(rect, padding).then_some((lx, cy))
        };

        let Some((lx, cy)) = placed_pos else {
            continue;
        };

        // Draw point marker if applicable.
        match (theme, marker) {
            (MapTheme::Dark, 1) => {
                draw_small_dot(pixmap, cand.x, cand.y, 2.8, [16, 22, 26, 210]);
                draw_small_dot(pixmap, cand.x, cand.y, 1.8, [238, 240, 236, 240]);
            }
            (MapTheme::Light, 1) => {
                draw_small_dot(pixmap, cand.x, cand.y, 2.9, [255, 255, 255, 230]);
                draw_small_dot(pixmap, cand.x, cand.y, 1.8, [56, 62, 68, 235]);
            }
            (MapTheme::Dark, 2) => {
                draw_small_dot(pixmap, cand.x, cand.y, 4.2, [16, 22, 26, 230]);
                draw_small_dot(pixmap, cand.x, cand.y, 3.0, [252, 250, 240, 255]);
                draw_small_dot(pixmap, cand.x, cand.y, 1.4, [34, 42, 46, 255]);
            }
            (MapTheme::Light, 2) => {
                draw_small_dot(pixmap, cand.x, cand.y, 4.2, [255, 255, 255, 240]);
                draw_small_dot(pixmap, cand.x, cand.y, 3.0, [34, 38, 44, 250]);
                draw_small_dot(pixmap, cand.x, cand.y, 1.4, [255, 255, 255, 255]);
            }
            (MapTheme::Dark, 3) => {
                draw_peak_triangle(
                    pixmap,
                    cand.x,
                    cand.y,
                    4.0,
                    [226, 214, 182, 235],
                    [18, 22, 20, 210],
                );
            }
            (MapTheme::Light, 3) => {
                draw_peak_triangle(
                    pixmap,
                    cand.x,
                    cand.y,
                    4.0,
                    [130, 104, 74, 235],
                    [250, 248, 242, 230],
                );
            }
            _ => {}
        }

        atlas.draw_text(
            pixmap, &cand.text, lx, cy, font_px, spacing, bold, fill, halo, halo_px,
        );
    }
    Ok(())
}

type LabelStyleTuple = (f32, f32, bool, [u8; 4], [u8; 4], f32, f32, u8);

fn label_style_for(kind: LabelKind, zoom: f64, theme: MapTheme) -> LabelStyleTuple {
    match (theme, kind) {
        (MapTheme::Dark, LabelKind::Country) => (
            if zoom >= 6.5 { 15.0 } else { 13.0 },
            2.2,
            true,
            [238, 232, 208, 215],
            [16, 24, 28, 200],
            1.8,
            10.0,
            0,
        ),
        (MapTheme::Light, LabelKind::Country) => (
            if zoom >= 6.5 { 15.0 } else { 13.0 },
            2.2,
            true,
            [92, 98, 106, 225],
            [250, 248, 242, 225],
            1.8,
            10.0,
            0,
        ),
        (MapTheme::Dark, LabelKind::State) => (
            11.0,
            1.6,
            false,
            [194, 204, 192, 185],
            [16, 24, 28, 175],
            1.4,
            8.0,
            0,
        ),
        (MapTheme::Light, LabelKind::State) => (
            11.0,
            1.6,
            false,
            [116, 122, 118, 205],
            [250, 248, 242, 205],
            1.4,
            8.0,
            0,
        ),
        (MapTheme::Dark, LabelKind::Capital) => (
            14.5,
            0.3,
            true,
            [252, 252, 248, 250],
            [14, 20, 24, 225],
            1.9,
            7.0,
            2,
        ),
        (MapTheme::Light, LabelKind::Capital) => (
            14.5,
            0.3,
            true,
            [24, 28, 34, 250],
            [255, 255, 255, 240],
            1.9,
            7.0,
            2,
        ),
        (MapTheme::Dark, LabelKind::City) => (
            if zoom >= 8.5 { 13.5 } else { 12.5 },
            0.2,
            true,
            [244, 246, 242, 245],
            [14, 20, 24, 220],
            1.7,
            6.0,
            1,
        ),
        (MapTheme::Light, LabelKind::City) => (
            if zoom >= 8.5 { 13.5 } else { 12.5 },
            0.2,
            true,
            [36, 42, 48, 245],
            [255, 255, 255, 235],
            1.7,
            6.0,
            1,
        ),
        (MapTheme::Dark, LabelKind::Town) => (
            11.5,
            0.15,
            false,
            [230, 235, 230, 238],
            [14, 20, 24, 215],
            1.5,
            9.0,
            1,
        ),
        (MapTheme::Light, LabelKind::Town) => (
            11.5,
            0.15,
            false,
            [62, 68, 74, 238],
            [255, 255, 255, 225],
            1.5,
            9.0,
            1,
        ),
        (MapTheme::Dark, LabelKind::Village) => (
            10.5,
            0.1,
            false,
            [208, 215, 208, 215],
            [14, 20, 24, 195],
            1.3,
            14.0,
            0,
        ),
        (MapTheme::Light, LabelKind::Village) => (
            10.5,
            0.1,
            false,
            [88, 94, 98, 220],
            [255, 255, 255, 215],
            1.3,
            14.0,
            0,
        ),
        (MapTheme::Dark, LabelKind::WaterSea) => (
            if zoom >= 6.5 { 13.0 } else { 11.5 },
            2.0,
            false,
            [144, 202, 228, 220],
            [14, 38, 52, 205],
            1.6,
            10.0,
            0,
        ),
        (MapTheme::Light, LabelKind::WaterSea) => (
            if zoom >= 6.5 { 13.0 } else { 11.5 },
            2.0,
            false,
            [68, 114, 148, 225],
            [220, 236, 248, 215],
            1.6,
            10.0,
            0,
        ),
        (MapTheme::Dark, LabelKind::WaterBody) => (
            11.0,
            0.4,
            false,
            [150, 206, 232, 220],
            [14, 38, 52, 200],
            1.4,
            8.0,
            0,
        ),
        (MapTheme::Light, LabelKind::WaterBody) => (
            11.0,
            0.4,
            false,
            [74, 122, 156, 220],
            [224, 238, 248, 210],
            1.4,
            8.0,
            0,
        ),
        (MapTheme::Dark, LabelKind::MountainPeak) => (
            10.5,
            0.1,
            false,
            [224, 214, 188, 230],
            [18, 22, 20, 210],
            1.4,
            20.0,
            3,
        ),
        (MapTheme::Light, LabelKind::MountainPeak) => (
            10.5,
            0.1,
            false,
            [106, 86, 62, 235],
            [250, 248, 242, 225],
            1.4,
            20.0,
            3,
        ),
        (MapTheme::Dark, LabelKind::Park) => (
            10.5,
            0.3,
            false,
            [162, 214, 170, 215],
            [16, 28, 20, 195],
            1.4,
            18.0,
            0,
        ),
        (MapTheme::Light, LabelKind::Park) => (
            10.5,
            0.3,
            false,
            [62, 108, 66, 225],
            [244, 248, 240, 220],
            1.4,
            18.0,
            0,
        ),
    }
}

fn draw_small_dot(pixmap: &mut Pixmap, x: f32, y: f32, radius: f32, rgba: [u8; 4]) {
    if let Some(circle) = PathBuilder::from_circle(x, y, radius) {
        let mut p = paint(rgba);
        p.anti_alias = true;
        pixmap.fill_path(&circle, &p, FillRule::Winding, Transform::identity(), None);
    }
}

fn draw_peak_triangle(
    pixmap: &mut Pixmap,
    x: f32,
    y: f32,
    size: f32,
    rgba: [u8; 4],
    halo_rgba: [u8; 4],
) {
    let mut pb = PathBuilder::new();
    pb.move_to(x, y - size);
    pb.line_to(x + size * 0.9, y + size * 0.7);
    pb.line_to(x - size * 0.9, y + size * 0.7);
    pb.close();
    if let Some(tri) = pb.finish() {
        let mut halo = paint(halo_rgba);
        halo.anti_alias = true;
        pixmap.stroke_path(
            &tri,
            &halo,
            &Stroke {
                width: 2.0,
                ..Default::default()
            },
            Transform::identity(),
            None,
        );
        let mut fill = paint(rgba);
        fill.anti_alias = true;
        pixmap.fill_path(&tri, &fill, FillRule::Winding, Transform::identity(), None);
    }
}

fn collect_bundled_labels(
    countries: &FeatureCollection,
    places: &FeatureCollection,
    projection: &Projection,
    camera_zoom: f64,
    max_scalerank: i64,
) -> Vec<MapLabelCandidate> {
    let mut out = Vec::new();
    if camera_zoom <= 9.5 {
        for feature in &countries.features {
            let name = feature
                .property("NAME_EN")
                .or_else(|| feature.property("NAME"))
                .and_then(serde_json::Value::as_str);
            let lx = feature
                .property("LABEL_X")
                .and_then(serde_json::Value::as_f64);
            let ly = feature
                .property("LABEL_Y")
                .and_then(serde_json::Value::as_f64);
            let (Some(name), Some(lon), Some(lat)) = (name, lx, ly) else {
                continue;
            };
            let Some((x, y)) = projection.point(&[lon, lat]) else {
                continue;
            };
            let rank = feature
                .property("LABELRANK")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(5)
                .clamp(0, 10) as i32;
            out.push(MapLabelCandidate {
                text: name.to_uppercase(),
                dedup_key: format!("country:{}", name.to_lowercase()),
                x,
                y,
                priority: 1000 - rank * 15,
                kind: LabelKind::Country,
            });
        }
    }
    for feature in &places.features {
        let scalerank = feature
            .property("SCALERANK")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(i64::MAX);
        let limit = if camera_zoom >= 4.0 {
            max_scalerank.max(6)
        } else {
            max_scalerank
        };
        if scalerank > limit {
            continue;
        }
        let Some(name) = feature
            .property("NAME_EN")
            .or_else(|| feature.property("NAME"))
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let Some(GeometryValue::Point { coordinates }) =
            feature.geometry.as_ref().map(|v| &v.value)
        else {
            continue;
        };
        let Some((x, y)) = projection.point(coordinates.as_slice()) else {
            continue;
        };
        let is_cap = feature
            .property("ADM0CAP")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0)
            == 1;
        out.push(MapLabelCandidate {
            text: name.to_owned(),
            dedup_key: format!("place:{}", name.to_lowercase()),
            x,
            y,
            priority: if is_cap {
                860 - scalerank as i32 * 10
            } else {
                700 - scalerank as i32 * 12
            },
            kind: if is_cap {
                LabelKind::Capital
            } else {
                LabelKind::City
            },
        });
    }
    out
}

fn draw_polygons(
    pixmap: &mut Pixmap,
    data: &FeatureCollection,
    projection: &Projection,
    color: [u8; 4],
) {
    let paint = paint(color);
    for feature in &data.features {
        let Some(geometry) = &feature.geometry else {
            continue;
        };
        let polygons = match &geometry.value {
            GeometryValue::Polygon { coordinates } => std::slice::from_ref(coordinates),
            GeometryValue::MultiPolygon { coordinates } => coordinates.as_slice(),
            _ => continue,
        };
        let mut builder = PathBuilder::new();
        for polygon in polygons {
            for ring in polygon {
                add_line(&mut builder, ring, projection);
                builder.close();
            }
        }
        if let Some(path) = builder.finish() {
            pixmap.fill_path(
                &path,
                &paint,
                FillRule::EvenOdd,
                Transform::identity(),
                None,
            );
        }
    }
}

fn draw_lines(
    pixmap: &mut Pixmap,
    data: &FeatureCollection,
    projection: &Projection,
    color: [u8; 4],
    width: f32,
) {
    let paint = paint(color);
    let stroke = Stroke {
        width,
        ..Stroke::default()
    };
    for feature in &data.features {
        let Some(geometry) = &feature.geometry else {
            continue;
        };
        let mut builder = PathBuilder::new();
        match &geometry.value {
            GeometryValue::LineString { coordinates } => {
                add_line(&mut builder, coordinates, projection)
            }
            GeometryValue::MultiLineString { coordinates: lines } => {
                for line in lines {
                    add_line(&mut builder, line, projection)
                }
            }
            _ => continue,
        }
        if let Some(path) = builder.finish() {
            pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
}

pub fn render_map(
    width: u32,
    height: u32,
    camera: Camera,
    cache_path: PathBuf,
    cache_capacity: u64,
    online_access: Option<super::OnlineMapAccess>,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<RenderedMap, String> {
    render_map_with_broker(
        width,
        height,
        camera,
        cache_path,
        cache_capacity,
        online_access,
        None,
        None,
        cancelled,
    )
}

/// Options for [`render_map_with_options`].
pub struct MapRenderOptions<'a> {
    pub width: u32,
    pub height: u32,
    pub camera: Camera,
    pub cache_path: PathBuf,
    pub cache_capacity: u64,
    pub online_access: Option<super::OnlineMapAccess>,
    pub theme: MapTheme,
    pub broker: Option<&'a crate::scheduler::ResourceBroker>,
    pub cancel_flag: Option<&'a std::sync::atomic::AtomicBool>,
}

#[allow(clippy::too_many_arguments)]
pub fn render_map_with_broker(
    width: u32,
    height: u32,
    camera: Camera,
    cache_path: PathBuf,
    cache_capacity: u64,
    online_access: Option<super::OnlineMapAccess>,
    broker: Option<&crate::scheduler::ResourceBroker>,
    cancel_flag: Option<&std::sync::atomic::AtomicBool>,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<RenderedMap, String> {
    render_map_with_options(
        MapRenderOptions {
            width,
            height,
            camera,
            cache_path,
            cache_capacity,
            online_access,
            theme: MapTheme::Dark,
            broker,
            cancel_flag,
        },
        cancelled,
    )
}

pub fn render_map_with_options(
    opts: MapRenderOptions<'_>,
    cancelled: impl Fn() -> bool + Sync,
) -> Result<RenderedMap, String> {
    let MapRenderOptions {
        width,
        height,
        camera,
        cache_path,
        cache_capacity,
        online_access,
        theme,
        broker,
        cancel_flag,
    } = opts;
    let fallback_cancel = std::sync::atomic::AtomicBool::new(false);
    let cancel_flag = cancel_flag.unwrap_or(&fallback_cancel);
    let mut network = NetworkStatsSnapshot::default();
    let detail_tiles;
    let mut detail_error = None;
    let mut tile_source = None;
    if cancelled() {
        return Err("map render cancelled".to_owned());
    }
    if camera.zoom > super::BUNDLED_DETAIL_MAX_ZOOM {
        match super::network::fetch_tilejson(&cache_path, cache_capacity, online_access) {
            Ok(Some((tilejson, stats))) => {
                network.hits = network.hits.saturating_add(stats.hits);
                network.misses = network.misses.saturating_add(stats.misses);
                network.downloads = network.downloads.saturating_add(stats.downloads);
                network.errors = network.errors.saturating_add(stats.errors);
                network.not_modified = network.not_modified.saturating_add(stats.not_modified);
                tile_source = Some(tilejson);
            }
            Ok(None) => {}
            Err(error) => {
                network.errors = 1;
                detail_error = Some(error);
            }
        }
    }
    let style = bundled_style()?;
    let mut pixmap =
        Pixmap::new(width, height).ok_or_else(|| "invalid map dimensions".to_owned())?;
    let projection = Projection::with_theme(camera, width, height, theme);
    {
        // Hold a Cpu permit only around base-map rasterization, never across
        // network tilejson/tile downloads.
        let _cpu_permit = if let Some(broker) = broker {
            let Some(permit) = broker.acquire(
                crate::scheduler::ResourceKind::Cpu,
                crate::scheduler::TaskPriority::Visible,
                cancel_flag,
            ) else {
                return Err("map render cancelled".to_owned());
            };
            Some(permit)
        } else {
            None
        };
        if cancelled() {
            return Err("map render cancelled".to_owned());
        }
        let (background, land, water, coastline, boundary) = match theme {
            MapTheme::Dark => (
                style_color(&style.background)?,
                style_color(&style.land)?,
                style_color(&style.water)?,
                style_color(&style.coastline.color)?,
                style_color(&style.boundary.color)?,
            ),
            MapTheme::Light => (
                [200, 223, 240, 255],
                [243, 241, 234, 255],
                [190, 217, 236, 255],
                [136, 168, 190, 255],
                [164, 168, 162, 255],
            ),
        };
        pixmap.fill(tiny_skia::Color::from_rgba8(
            background[0],
            background[1],
            background[2],
            background[3],
        ));
        draw_polygons(
            &mut pixmap,
            cached_collection(&COUNTRIES_DATA, COUNTRIES, "countries")?,
            &projection,
            land,
        );
        draw_polygons(
            &mut pixmap,
            cached_collection(&LAKES_DATA, LAKES, "lakes")?,
            &projection,
            water,
        );
        draw_lines(
            &mut pixmap,
            cached_collection(&COASTLINES_DATA, COASTLINES, "coastlines")?,
            &projection,
            coastline,
            style.coastline.width,
        );
        draw_lines(
            &mut pixmap,
            cached_collection(&BORDERS_DATA, BORDERS, "borders")?,
            &projection,
            boundary,
            style.boundary.width,
        );
    }
    let mut vector_labels: Vec<MapLabelCandidate> = Vec::new();
    let mut loaded_tiles: Vec<(TileId, super::network::CachedResource)> = Vec::new();
    let mut expected_tile_count = 0usize;
    if let Some(tilejson) = tile_source {
        let tiles = visible_tiles(camera, (width, height), tilejson.maxzoom);
        expected_tile_count = tiles.len();
        let resources = download_tiles(&tiles, &cancelled, |tile| {
            tilejson
                .tile_url(tile.zoom, tile.x, tile.y)
                .and_then(|url| {
                    super::network::load_resource(&cache_path, cache_capacity, &url, online_access)
                })
        })?;
        for (tile, resource) in resources {
            if cancelled() {
                return Err("map render cancelled".to_owned());
            }
            match resource {
                Ok(Some(resource)) => {
                    network.hits = network.hits.saturating_add(resource.stats.hits);
                    network.misses = network.misses.saturating_add(resource.stats.misses);
                    network.downloads = network.downloads.saturating_add(resource.stats.downloads);
                    network.errors = network.errors.saturating_add(resource.stats.errors);
                    network.not_modified = network
                        .not_modified
                        .saturating_add(resource.stats.not_modified);
                    loaded_tiles.push((tile, resource));
                }
                Ok(None) => {}
                Err(error) => {
                    network.errors = network.errors.saturating_add(1);
                    detail_error = Some(error);
                }
            }
        }
    }
    {
        // Hold a Cpu permit across vector-tile rasterization and label SDF blitting.
        let _cpu_permit = if let Some(broker) = broker {
            let Some(permit) = broker.acquire(
                crate::scheduler::ResourceKind::Cpu,
                crate::scheduler::TaskPriority::Visible,
                cancel_flag,
            ) else {
                return Err("map render cancelled".to_owned());
            };
            Some(permit)
        } else {
            None
        };
        if cancelled() {
            return Err("map render cancelled".to_owned());
        }
        // Parse each loaded MVT protobuf + build its exact clip mask once, then run
        // layer-ordered passes across all tiles so adjacent tile buffers never double-blend
        // fills/strokes or let lower-z strokes overpaint higher-z roads/borders.
        let mut readers: Vec<Option<fast_mvt::MvtReaderRef<'_>>> =
            Vec::with_capacity(loaded_tiles.len());
        let mut tile_painted = vec![0usize; loaded_tiles.len()];
        let mut tile_failed = vec![false; loaded_tiles.len()];
        for (idx, (_, resource)) in loaded_tiles.iter().enumerate() {
            if cancelled() {
                return Err("map render cancelled".to_owned());
            }
            match fast_mvt::MvtReaderRef::new(&resource.body) {
                Ok(reader) => readers.push(Some(reader)),
                Err(error) => {
                    network.errors = network.errors.saturating_add(1);
                    detail_error = Some(error.to_string());
                    tile_failed[idx] = true;
                    readers.push(None);
                }
            }
        }
        let mut prepared_tiles: Vec<Option<PreparedVectorTile<'_>>> =
            Vec::with_capacity(loaded_tiles.len());
        for (idx, ((tile, _), reader_opt)) in loaded_tiles.iter().zip(readers.iter()).enumerate() {
            if cancelled() {
                return Err("map render cancelled".to_owned());
            }
            let Some(reader) = reader_opt.as_ref() else {
                prepared_tiles.push(None);
                continue;
            };
            match prepare_vector_tile(reader, &projection, *tile, width, height, &cancelled) {
                Ok(prepared) => prepared_tiles.push(Some(prepared)),
                Err(error) => {
                    if cancelled() || error == "map render cancelled" {
                        return Err("map render cancelled".to_owned());
                    }
                    network.errors = network.errors.saturating_add(1);
                    detail_error = Some(error);
                    tile_failed[idx] = true;
                    prepared_tiles.push(None);
                }
            }
        }
        let passes = [
            VectorTilePass::Fills,
            VectorTilePass::Waterways,
            VectorTilePass::Roads,
            VectorTilePass::Boundaries,
            VectorTilePass::Labels,
        ];
        for pass in passes {
            for (idx, prepared_opt) in prepared_tiles.iter().enumerate() {
                if tile_failed[idx] {
                    continue;
                }
                let Some(prepared) = prepared_opt.as_ref() else {
                    continue;
                };
                if cancelled() {
                    return Err("map render cancelled".to_owned());
                }
                match draw_vector_tile_pass(
                    &mut pixmap,
                    prepared,
                    &projection,
                    pass,
                    &mut vector_labels,
                    &cancelled,
                ) {
                    Ok(painted) => tile_painted[idx] += painted,
                    Err(error) => {
                        if cancelled() || error == "map render cancelled" {
                            return Err("map render cancelled".to_owned());
                        }
                        network.errors = network.errors.saturating_add(1);
                        detail_error = Some(error);
                        tile_failed[idx] = true;
                    }
                }
            }
        }
        let rendered_rects: Vec<(usize, usize, usize, usize)> = prepared_tiles
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| {
                let prep = slot.as_ref()?;
                if !tile_failed[idx] && tile_painted[idx] > 0 {
                    Some(prep.screen_rect)
                } else {
                    None
                }
            })
            .collect();
        detail_tiles = rendered_rects.len();
        let all_tiles_rendered = expected_tile_count > 0
            && detail_tiles == expected_tile_count
            && !tile_failed.iter().any(|&f| f);
        if !all_tiles_rendered || vector_labels.is_empty() {
            let mut bundled_labels = collect_bundled_labels(
                cached_collection(&COUNTRIES_DATA, COUNTRIES, "countries")?,
                cached_collection(&PLACES_DATA, PLACES, "places")?,
                &projection,
                camera.zoom,
                style.place.maximum_scalerank,
            );
            if detail_tiles > 0 {
                // Keep bundled fallback labels only for viewport regions not covered by a rendered vector tile.
                bundled_labels.retain(|cand| {
                    let cx = cand.x;
                    let cy = cand.y;
                    !rendered_rects.iter().any(|&(x0, y0, x1, y1)| {
                        cx >= x0 as f32 && cx < x1 as f32 && cy >= y0 as f32 && cy < y1 as f32
                    })
                });
            }
            vector_labels.extend(bundled_labels);
        }
        draw_map_labels(&mut pixmap, vector_labels, camera.zoom, theme, &cancelled)?;
    }
    let image = image::RgbaImage::from_raw(width, height, pixmap.take())
        .ok_or_else(|| "invalid rendered image".to_owned())?;
    Ok(RenderedMap {
        image,
        network,
        detail_tiles,
        detail_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use test_r::test;

    // CI runners are slower and more contended than dev machines;
    // REKESZ_TEST_TIMING_SCALE stretches the timing guard without weakening it
    // locally.
    fn scaled_budget(budget: Duration) -> Duration {
        let scale = std::env::var("REKESZ_TEST_TIMING_SCALE")
            .ok()
            .and_then(|value| value.parse::<f64>().ok())
            .unwrap_or(1.0)
            .max(1.0);
        budget.mul_f64(scale)
    }

    fn protobuf_varint(mut value: u64, output: &mut Vec<u8>) {
        while value >= 0x80 {
            output.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        output.push(value as u8);
    }

    fn protobuf_field(tag: u8, body: &[u8], output: &mut Vec<u8>) {
        output.push(tag << 3 | 2);
        protobuf_varint(body.len() as u64, output);
        output.extend_from_slice(body);
    }

    fn diagonal_line_tile(layer_name: &[u8]) -> Vec<u8> {
        let mut geometry = Vec::new();
        for value in [9, 0, 0, 10, 8192, 8192] {
            protobuf_varint(value, &mut geometry);
        }
        let mut feature = vec![3 << 3, 2];
        protobuf_field(4, &geometry, &mut feature);
        let mut layer = Vec::new();
        layer.extend_from_slice(&[15 << 3, 2]);
        protobuf_field(1, layer_name, &mut layer);
        protobuf_field(2, &feature, &mut layer);
        layer.extend_from_slice(&[5 << 3]);
        protobuf_varint(4096, &mut layer);
        let mut tile = Vec::new();
        protobuf_field(3, &layer, &mut tile);
        tile
    }

    #[test]
    fn pure_rust_renderer_smoke_test() {
        let rendered = render_map(320, 200, Camera::default(), PathBuf::new(), 0, None, || {
            false
        })
        .unwrap();
        assert_eq!(rendered.image.dimensions(), (320, 200));
        assert!(
            rendered
                .image
                .pixels()
                .any(|pixel| pixel.0 != [23, 43, 54, 255])
        );
    }

    #[test]
    fn bundled_datasets_parse() {
        let style = bundled_style().unwrap();
        assert_eq!(style.version, 1);
        assert!(style_color(&style.background).is_ok());
        for (name, data) in [
            ("countries", COUNTRIES),
            ("borders", BORDERS),
            ("coastlines", COASTLINES),
            ("lakes", LAKES),
            ("places", PLACES),
        ] {
            assert!(!collection(data, name).unwrap().features.is_empty());
        }
    }

    #[test]
    fn deterministic_vector_tile_changes_the_rendered_surface() {
        let camera = Camera {
            center: crate::metadata::GeoCoordinate::new(0.0, 0.0).unwrap(),
            zoom: 0.0,
        };
        let projection = Projection::new(camera, 256, 256);
        let mut pixmap = Pixmap::new(256, 256).unwrap();
        pixmap.fill(tiny_skia::Color::from_rgba8(23, 43, 54, 255));
        let before = pixmap.data().to_vec();
        let mut labels = Vec::new();
        let painted = draw_vector_tile(
            &mut pixmap,
            &diagonal_line_tile(b"transportation"),
            &projection,
            TileId {
                zoom: 0,
                x: 0,
                y: 0,
            },
            0.0,
            &mut labels,
            &|| false,
        )
        .unwrap();
        assert_eq!(painted, 1);
        let changed = pixmap
            .data()
            .iter()
            .zip(before)
            .filter(|(after, before)| **after != *before)
            .count();
        assert!(changed > 500, "only {changed} vector-tile bytes changed");
    }

    #[test]
    fn unsupported_vector_layers_do_not_claim_visible_detail() {
        let camera = Camera::default();
        let projection = Projection::new(camera, 256, 256);
        let mut pixmap = Pixmap::new(256, 256).unwrap();
        let mut labels = Vec::new();
        assert_eq!(
            draw_vector_tile(
                &mut pixmap,
                &diagonal_line_tile(b"unknown-layer"),
                &projection,
                TileId {
                    zoom: 0,
                    x: 0,
                    y: 0,
                },
                0.0,
                &mut labels,
                &|| false,
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn cancelled_render_stops_before_cache_or_network_work() {
        let error = render_map(320, 200, Camera::default(), PathBuf::new(), 0, None, || {
            true
        })
        .err()
        .unwrap();
        assert_eq!(error, "map render cancelled");
    }

    #[test]
    fn visible_tiles_wrap_at_the_antimeridian_and_stay_in_latitude_range() {
        let camera = Camera {
            center: crate::metadata::GeoCoordinate::new(85.0, 179.9).unwrap(),
            zoom: 3.5,
        };
        let tiles = visible_tiles(camera, (1200, 800), 14);
        assert!(!tiles.is_empty());
        assert!(tiles.iter().all(|tile| tile.zoom == 3));
        assert!(tiles.iter().all(|tile| tile.x < 8 && tile.y < 8));
        assert!(tiles.iter().any(|tile| tile.x == 0));
        assert!(tiles.iter().any(|tile| tile.x == 7));
    }

    #[test]
    fn tile_downloads_use_bounded_parallelism() {
        let tiles = (0..8)
            .map(|x| TileId { zoom: 4, x, y: 0 })
            .collect::<Vec<_>>();
        let active = AtomicUsize::new(0);
        let maximum = AtomicUsize::new(0);
        let started = std::time::Instant::now();
        let downloaded = download_tiles(&tiles, &|| false, |_| {
            let active_now = active.fetch_add(1, Ordering::AcqRel) + 1;
            maximum.fetch_max(active_now, Ordering::AcqRel);
            std::thread::sleep(std::time::Duration::from_millis(30));
            active.fetch_sub(1, Ordering::AcqRel);
            Ok(None)
        })
        .unwrap();
        assert_eq!(downloaded.len(), tiles.len());
        assert!((2..=4).contains(&maximum.load(Ordering::Acquire)));
        assert!(started.elapsed() < scaled_budget(Duration::from_millis(220)));
    }

    #[test]
    fn adjacent_vector_tiles_share_an_exact_screen_seam() {
        let projection = Projection::new(Camera::default(), 800, 600);
        let left = TileId {
            zoom: 2,
            x: 1,
            y: 1,
        };
        let right = TileId {
            zoom: 2,
            x: 2,
            y: 1,
        };
        assert_eq!(
            tile_point(tile_origin(&projection, left), 4096.0, 4096, 2048),
            tile_point(tile_origin(&projection, right), 4096.0, 0, 2048)
        );
    }

    #[test]
    fn malformed_vector_tile_is_rejected_without_modifying_pixels() {
        let projection = Projection::new(Camera::default(), 64, 64);
        let mut pixmap = Pixmap::new(64, 64).unwrap();
        let before = pixmap.data().to_vec();
        let mut labels = Vec::new();
        assert!(
            draw_vector_tile(
                &mut pixmap,
                b"not an mvt",
                &projection,
                TileId {
                    zoom: 0,
                    x: 0,
                    y: 0,
                },
                0.0,
                &mut labels,
                &|| false,
            )
            .is_err()
        );
        assert_eq!(pixmap.data(), before);
    }

    #[test]
    fn bundled_renderer_supports_a_large_viewport() {
        let rendered = render_map(
            1920,
            1080,
            Camera::default(),
            PathBuf::new(),
            0,
            None,
            || false,
        )
        .unwrap();
        assert_eq!(rendered.image.dimensions(), (1920, 1080));
        assert_eq!(rendered.image.as_raw().len(), 1920 * 1080 * 4);
    }

    #[test]
    #[ignore = "requires explicit network access to OpenFreeMap"]
    fn online_vector_renderer_and_offline_cache_smoke_test() {
        let directory = tempfile::tempdir().unwrap();
        let cache = directory.path().join("ambient.sqlite3");
        let camera = Camera {
            center: crate::metadata::GeoCoordinate::new(47.4979, 19.0402).unwrap(),
            zoom: 8.0,
        };
        let access = super::super::OnlineMapAccess::from_permission(
            crate::config::OnlineMapPermission::Enabled,
        );
        let online = render_map(
            512,
            384,
            camera,
            cache.clone(),
            64 * 1024 * 1024,
            access,
            || false,
        )
        .unwrap();
        assert!(
            online.network.downloads > 0,
            "network={:?}, detail_error={:?}",
            online.network,
            online.detail_error
        );
        let offline =
            render_map(512, 384, camera, cache, 64 * 1024 * 1024, None, || false).unwrap();
        assert!(offline.network.hits > 0);
        assert_eq!(online.image.dimensions(), offline.image.dimensions());
        assert_eq!(online.image, offline.image);
        let bundled = render_map(512, 384, camera, PathBuf::new(), 0, None, || false).unwrap();
        let changed_pixels = online
            .image
            .pixels()
            .zip(bundled.image.pixels())
            .filter(|(online, bundled)| online != bundled)
            .count();
        eprintln!("online detail changed {changed_pixels} pixels");
        assert!(changed_pixels > 10_000);
    }

    #[test]
    fn tile_screen_rect_edges_match_bit_for_bit_across_adjacent_tiles() {
        let cases = [
            (1200u32, 800u32, 42.5, 13.0, 6.3, 6u8),
            (801u32, 600u32, 47.0, 0.0, 8.2, 8u8),
            (801u32, 600u32, 47.0, 0.0, 8.7, 8u8),
            (801u32, 600u32, 47.0, 0.0, 9.2, 9u8),
            (1200u32, 800u32, 0.0, 179.9, 6.5, 6u8), // antimeridian seam
        ];
        for (w, h, lat, lon, zoom, tz) in cases {
            let camera = Camera {
                center: crate::metadata::GeoCoordinate::new(lat, lon).unwrap(),
                zoom,
            };
            let proj = Projection::new(camera, w, h);
            let tiles = visible_tiles(camera, (w, h), tz);
            let count = 1u32 << tz;
            for &t in &tiles {
                let (_, ty0, tx1, ty1) = tile_screen_rect(&proj, t, w, h);
                let right = TileId {
                    zoom: tz,
                    x: (t.x + 1) % count,
                    y: t.y,
                };
                if tiles.contains(&right) {
                    let (rx0, _, _, _) = tile_screen_rect(&proj, right, w, h);
                    assert_eq!(
                        tx1, rx0,
                        "horizontal tile seam mismatch at w={w} zoom={zoom} tile={t:?} right={right:?}"
                    );
                }
                if t.y + 1 < count {
                    let down = TileId {
                        zoom: tz,
                        x: t.x,
                        y: t.y + 1,
                    };
                    if tiles.contains(&down) {
                        let (_, dy0, _, _) = tile_screen_rect(&proj, down, w, h);
                        assert_eq!(
                            ty1, dy0,
                            "vertical tile seam mismatch at w={w} zoom={zoom} tile={t:?} down={down:?}"
                        );
                    }
                }
                let _ = ty0;
            }
        }
    }

    #[test]
    fn light_map_theme_renders_bright_editorial_palette_distinct_from_dark() {
        let camera = Camera {
            center: crate::metadata::GeoCoordinate::new(45.5, 12.5).unwrap(),
            zoom: 4.5,
        };
        let dark = render_map_with_options(
            MapRenderOptions {
                width: 320,
                height: 200,
                camera,
                cache_path: PathBuf::new(),
                cache_capacity: 0,
                online_access: None,
                theme: MapTheme::Dark,
                broker: None,
                cancel_flag: None,
            },
            || false,
        )
        .unwrap();
        let light = render_map_with_options(
            MapRenderOptions {
                width: 320,
                height: 200,
                camera,
                cache_path: PathBuf::new(),
                cache_capacity: 0,
                online_access: None,
                theme: MapTheme::Light,
                broker: None,
                cancel_flag: None,
            },
            || false,
        )
        .unwrap();
        let mean_luma = |img: &image::RgbaImage| -> f64 {
            let sum: f64 = img
                .pixels()
                .map(|p| {
                    0.299 * f64::from(p[0]) + 0.587 * f64::from(p[1]) + 0.114 * f64::from(p[2])
                })
                .sum();
            sum / f64::from(img.width() * img.height())
        };
        let dark_luma = mean_luma(&dark.image);
        let light_luma = mean_luma(&light.image);
        assert!(
            dark_luma < 90.0,
            "expected dark map luma < 90, got {dark_luma}"
        );
        assert!(
            light_luma > 185.0,
            "expected light map luma > 185, got {light_luma}"
        );
    }
}
