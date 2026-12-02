//! Map projection, camera zooming, photo card pagination, and status labels.

use std::path::PathBuf;

use crate::{config, map, metadata};

pub const MAP_RENDER_OVERSCAN: u32 = 128;
pub const MAP_GALLERY_PAGE_SIZE: usize = 6;

#[derive(Clone, Debug)]
pub struct MapCard {
    pub items: Vec<MapCardItem>,
    pub page: usize,
    pub total: usize,
    pub cluster_id: Option<usize>,
    pub direct_indices: Option<Vec<usize>>,
    pub coordinate: metadata::GeoCoordinate,
    pub expansion_zoom: Option<u8>,
}

#[derive(Clone, Debug)]
pub struct MapCardItem {
    pub path: PathBuf,
}

impl MapCard {
    pub fn new(
        coordinate: metadata::GeoCoordinate,
        items: Vec<MapCardItem>,
        total: usize,
        cluster_id: Option<usize>,
        expansion_zoom: Option<u8>,
    ) -> Option<Self> {
        (!items.is_empty()).then_some(Self {
            items,
            page: 0,
            total,
            cluster_id,
            direct_indices: None,
            coordinate,
            expansion_zoom,
        })
    }

    pub fn page_count(&self) -> usize {
        self.total.div_ceil(MAP_GALLERY_PAGE_SIZE)
    }

    pub fn page_items(&self) -> &[MapCardItem] {
        &self.items
    }

    pub fn navigate(&mut self, delta: isize) {
        self.page = ((self.page as isize + delta).rem_euclid(self.page_count() as isize)) as usize;
    }
}

#[derive(Clone, Copy, Debug)]
pub struct MapCacheStatistics {
    pub usage: u64,
    pub capacity: u64,
    pub network: map::network::NetworkStatsSnapshot,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MapJob {
    pub epoch: u64,
    pub label: String,
    pub status: MapJobStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapJobStatus {
    Queued,
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapSurfaceGeometry {
    pub left: f32,
    pub top: f32,
    pub width: f32,
    pub height: f32,
}

pub fn map_screen_position(
    coordinate: metadata::GeoCoordinate,
    camera: map::Camera,
    viewport: (u32, u32),
) -> Option<(f32, f32)> {
    fn mercator(coordinate: metadata::GeoCoordinate) -> (f64, f64) {
        let latitude = coordinate
            .latitude()
            .clamp(-85.051_13, 85.051_13)
            .to_radians();
        (
            (coordinate.longitude() + 180.0) / 360.0,
            (1.0 - latitude.tan().asinh() / std::f64::consts::PI) / 2.0,
        )
    }
    let (point_x, point_y) = mercator(coordinate);
    let (center_x, center_y) = mercator(camera.center);
    let world_pixels = 256.0 * 2_f64.powf(camera.zoom);
    let wrapped_x = (point_x - center_x + 0.5).rem_euclid(1.0) - 0.5;
    let x = 0.5 + wrapped_x * world_pixels / f64::from(viewport.0.max(1));
    let y = 0.5 + (point_y - center_y) * world_pixels / f64::from(viewport.1.max(1));
    (x.is_finite() && y.is_finite()).then_some((x as f32, y as f32))
}

pub fn map_surface_geometry(
    rendered: map::Camera,
    current: map::Camera,
    viewport: (u32, u32),
    raster: (u32, u32),
) -> MapSurfaceGeometry {
    let width = viewport.0.max(1) as f32;
    let height = viewport.1.max(1) as f32;
    let scale = 2_f64.powf(current.zoom - rendered.zoom) as f32;
    let (rendered_x, rendered_y) = map::mercator_project(rendered.center);
    let (current_x, current_y) = map::mercator_project(current.center);
    let wrapped_x = (rendered_x - current_x + 0.5).rem_euclid(1.0) - 0.5;
    let world = 256.0 * 2_f64.powf(current.zoom);
    MapSurfaceGeometry {
        left: width / 2.0 - raster.0 as f32 * scale / 2.0 + (wrapped_x * world) as f32,
        top: height / 2.0 - raster.1 as f32 * scale / 2.0
            + ((rendered_y - current_y) * world) as f32,
        width: raster.0 as f32 * scale,
        height: raster.1 as f32 * scale,
    }
}

pub fn zoom_map_camera(
    mut camera: map::Camera,
    zoom_delta: f64,
    anchor: (f64, f64),
    viewport: (u32, u32),
) -> map::Camera {
    let old_zoom = camera.zoom;
    camera.zoom_by(zoom_delta);
    let offset_x = anchor.0 - f64::from(viewport.0) / 2.0;
    let offset_y = anchor.1 - f64::from(viewport.1) / 2.0;
    let old_world = 256.0 * 2_f64.powf(old_zoom);
    let new_world = 256.0 * 2_f64.powf(camera.zoom);
    let (center_x, center_y) = map::mercator_project(camera.center);
    if let Some(center) = map::mercator_unproject(
        center_x + offset_x / old_world - offset_x / new_world,
        center_y + offset_y / old_world - offset_y / new_world,
    ) {
        camera.center = center;
    }
    camera
}

pub fn map_detail_status(
    zoom: f64,
    permission: config::OnlineMapPermission,
    loading: bool,
    completed: Option<(usize, Option<&str>)>,
) -> String {
    if let Some((tiles, error)) = completed {
        if tiles > 0 {
            return format!("Detailed map · {tiles} vector tiles");
        }
        if let Some(error) = error {
            return format!("Bundled map · online detail unavailable: {error}");
        }
    }
    if zoom <= map::BUNDLED_DETAIL_MAX_ZOOM {
        "Bundled map · zoom in for detail".to_owned()
    } else if permission != config::OnlineMapPermission::Enabled {
        "Bundled map · online detail disabled".to_owned()
    } else if loading {
        "Bundled map · loading online detail".to_owned()
    } else {
        "Bundled map · no supported detail in visible tiles".to_owned()
    }
}
