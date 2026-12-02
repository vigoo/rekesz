//! Interactive Slippy Map `Canvas` renderer, supercluster pin hit-testing, and
//! online-map consent modal `Dialog` (`winio` M2 + M3 + M5).

use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    config::OnlineMapPermission,
    controller::{
        MAP_GALLERY_PAGE_SIZE, MAP_RENDER_OVERSCAN, MapCard, MapCardItem, map_detail_status,
        map_screen_position, map_surface_geometry,
    },
    map::{self, Camera, ClusterMarker, PhotoClusters},
    metadata::GeoCoordinate,
    preview::{DecodedImage, PreviewCache, PreviewState},
    rendering::RenderIdentity,
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub struct MapViewState {
    pub camera: Camera,
    pub fitted_for_dir: Option<PathBuf>,
    pub rendered_camera: Option<Camera>,
    pub rendered_image: Option<Arc<DecodedImage>>,
    pub detail_tiles: Option<(usize, Option<String>)>,
    pub render_epoch: u64,
    pub in_flight_cancel: Option<Arc<AtomicBool>>,
    pub loading: bool,
    pub consent_prompted: bool,

    pub geotagged_photos: Vec<(PathBuf, GeoCoordinate)>,
    pub clusters: PhotoClusters,
    pub visible_markers: Vec<(ClusterMarker, Point)>,
    pub pan_drag: Option<(Point, Camera, bool)>,
    pub active_card: Option<MapCard>,
    pub card_hit_regions: Vec<(Rect, PathBuf)>,
    pub card_hovered: Option<usize>,
    pub last_viewport: Size,
    pub zoom_out_rect: Option<Rect>,
    pub zoom_in_rect: Option<Rect>,
    pub fit_rect: Option<Rect>,
}

impl Default for MapViewState {
    fn default() -> Self {
        Self {
            camera: Camera::default(),
            fitted_for_dir: None,
            rendered_camera: None,
            rendered_image: None,
            detail_tiles: None,
            render_epoch: 0,
            in_flight_cancel: None,
            loading: false,
            consent_prompted: false,
            geotagged_photos: Vec::new(),
            clusters: PhotoClusters::new(&[]),
            visible_markers: Vec::new(),
            pan_drag: None,
            active_card: None,
            card_hit_regions: Vec::new(),
            card_hovered: None,
            last_viewport: Size::new(800.0, 600.0),
            zoom_out_rect: None,
            zoom_in_rect: None,
            fit_rect: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MapOverlayButton {
    ZoomOut,
    ZoomIn,
    Fit,
}

impl MapViewState {
    pub fn hit_test_overlay_button(&self, pos: Point) -> Option<MapOverlayButton> {
        if self.zoom_out_rect.is_some_and(|r| r.contains(pos)) {
            return Some(MapOverlayButton::ZoomOut);
        }
        if self.zoom_in_rect.is_some_and(|r| r.contains(pos)) {
            return Some(MapOverlayButton::ZoomIn);
        }
        if self.fit_rect.is_some_and(|r| r.contains(pos)) {
            return Some(MapOverlayButton::Fit);
        }
        None
    }

    pub fn fit_all_or_reset(&mut self) {
        let coords: Vec<GeoCoordinate> = self.geotagged_photos.iter().map(|(_, c)| *c).collect();
        let vp = (
            self.last_viewport.width.max(320.0) as u32,
            self.last_viewport.height.max(240.0) as u32,
        );
        if let Some(cam) = Camera::fit_viewport(&coords, vp, 48.0) {
            self.camera = cam;
        } else {
            self.camera = Camera::default();
        }
    }
}

impl MapViewState {
    pub fn set_geotagged_photos(&mut self, dir: PathBuf, photos: Vec<(PathBuf, GeoCoordinate)>) {
        let coords: Vec<GeoCoordinate> = photos.iter().map(|(_, c)| *c).collect();
        self.clusters = PhotoClusters::new(&coords);
        self.geotagged_photos = photos;
        if !coords.is_empty() && self.fitted_for_dir.as_ref() != Some(&dir) {
            let vp = (
                self.last_viewport.width.max(320.0) as u32,
                self.last_viewport.height.max(240.0) as u32,
            );
            if let Some(fitted) = Camera::fit_viewport(&coords, vp, 48.0) {
                self.camera = fitted;
                self.fitted_for_dir = Some(dir);
            }
        }
    }

    pub fn hit_test_card_photo(&self, pos: Point) -> Option<PathBuf> {
        self.card_hit_regions
            .iter()
            .rev()
            .find(|(r, _)| r.contains(pos))
            .map(|(_, p)| p.clone())
    }

    pub fn hit_test_card_index(&self, pos: Point) -> Option<usize> {
        self.card_hit_regions
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (r, _))| r.contains(pos))
            .map(|(idx, _)| idx)
    }

    pub fn cancel_in_flight(&mut self) {
        if let Some(flag) = self.in_flight_cancel.take() {
            flag.store(true, Ordering::Release);
        }
        self.loading = false;
    }

    pub fn pan_by_pixels(&mut self, start_camera: Camera, dx: f64, dy: f64) {
        let (cx, cy) = map::mercator_project(start_camera.center);
        let world = 256.0 * 2_f64.powf(start_camera.zoom);
        let nx = (cx - dx / world).rem_euclid(1.0);
        let ny = (cy - dy / world).clamp(0.0001, 0.9999);
        if let Some(coord) = map::mercator_unproject(nx, ny) {
            self.camera = Camera {
                center: coord,
                zoom: start_camera.zoom,
            };
        }
    }

    pub fn hit_test_marker(&self, pos: Point) -> Option<usize> {
        self.visible_markers
            .iter()
            .enumerate()
            .filter_map(|(idx, (_, pt))| {
                let d = (pos.x - pt.x).hypot(pos.y - pt.y);
                (d <= 20.0).then_some((idx, d))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(idx, _)| idx)
    }

    pub fn open_card_for_marker(&mut self, marker: &ClusterMarker) -> Option<&MapCard> {
        let indices: Vec<usize> = if let Some(cluster_id) = marker.cluster_id {
            self.clusters
                .cluster_leaves_page(cluster_id, MAP_GALLERY_PAGE_SIZE, 0)
        } else {
            marker
                .photo_indices
                .iter()
                .take(MAP_GALLERY_PAGE_SIZE)
                .copied()
                .collect()
        };
        let items: Vec<MapCardItem> = indices
            .into_iter()
            .filter_map(|i| self.geotagged_photos.get(i))
            .map(|(path, _)| MapCardItem { path: path.clone() })
            .collect();
        let mut card = MapCard::new(
            marker.coordinate,
            items,
            marker.count.max(marker.photo_indices.len()),
            marker.cluster_id,
            marker.expansion_zoom,
        )?;
        if marker.cluster_id.is_none() {
            card.direct_indices = Some(marker.photo_indices.clone());
        }
        self.active_card = Some(card);
        self.active_card.as_ref()
    }

    pub fn navigate_card_page(&mut self, delta: isize) {
        let Some(card) = &mut self.active_card else {
            return;
        };
        if card.page_count() <= 1 {
            return;
        }
        card.navigate(delta);
        let offset = card.page * MAP_GALLERY_PAGE_SIZE;
        let indices: Vec<usize> = if let Some(cluster_id) = card.cluster_id {
            self.clusters
                .cluster_leaves_page(cluster_id, MAP_GALLERY_PAGE_SIZE, offset)
        } else if let Some(direct) = &card.direct_indices {
            direct
                .iter()
                .skip(offset)
                .take(MAP_GALLERY_PAGE_SIZE)
                .copied()
                .collect()
        } else {
            Vec::new()
        };
        card.items = indices
            .into_iter()
            .filter_map(|i| self.geotagged_photos.get(i))
            .map(|(path, _)| MapCardItem { path: path.clone() })
            .collect();
    }

    pub fn render_dimensions(viewport: Size) -> (u32, u32) {
        let w = (viewport.width.round().max(320.0) as u32) + MAP_RENDER_OVERSCAN * 2;
        let h = (viewport.height.round().max(240.0) as u32) + MAP_RENDER_OVERSCAN * 2;
        (w.min(2560), h.min(1800))
    }
}

/// Paints the slippy map raster, supercluster photo pins, and status overlay.
/// Returns `device_lost`.
pub fn paint_map_view(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    state: &mut MapViewState,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
    permission: OnlineMapPermission,
) -> Result<bool> {
    state.last_viewport = viewport;
    ctx.clear(palette.photo_canvas_bg())?;
    ctx.set_interpolation_mode(InterpolationMode::Linear);

    let mut device_lost = false;
    let vp_u32 = (
        viewport.width.round().max(1.0) as u32,
        viewport.height.round().max(1.0) as u32,
    );

    ctx.push_clip(Rect::new(Point::zero(), viewport))?;

    if let (Some(rendered_cam), Some(decoded)) = (&state.rendered_camera, &state.rendered_image) {
        let raster_dims = decoded.dimensions();
        let geom = map_surface_geometry(*rendered_cam, state.camera, vp_u32, raster_dims);
        let dst = Rect::new(
            Point::new(f64::from(geom.left), f64::from(geom.top)),
            Size::new(f64::from(geom.width), f64::from(geom.height)),
        );
        match image_cache.get_or_upload(ctx, decoded) {
            Ok(img) => {
                if let Err(err) = ctx.draw_image(img, dst, None)
                    && err.is_device_lost()
                {
                    device_lost = true;
                }
            }
            Err(err) => {
                if err.is_device_lost() {
                    device_lost = true;
                }
            }
        }
    }

    // Project and render visible cluster pins
    state.visible_markers.clear();
    let zoom_u8 = state.camera.zoom.floor().clamp(0.0, 20.0) as u8;
    let mut all_markers = Vec::new();
    for bounds in state.camera.visible_bounds(vp_u32) {
        all_markers.extend(state.clusters.markers(bounds, zoom_u8));
    }

    let pin_font = ui::canvas_font(11.0, FontWeight::SemiBold);
    for marker in all_markers {
        let Some((nx, ny)) = map_screen_position(marker.coordinate, state.camera, vp_u32) else {
            continue;
        };
        let sx = f64::from(nx) * viewport.width;
        let sy = f64::from(ny) * viewport.height;
        if sx < -24.0 || sy < -24.0 || sx > viewport.width + 24.0 || sy > viewport.height + 24.0 {
            continue;
        }
        let pos = Point::new(sx, sy);
        let radius = if marker.count > 1 { 15.0 } else { 10.0 };
        let pin_rect = Rect::new(
            Point::new(sx - radius, sy - radius),
            Size::new(radius * 2.0, radius * 2.0),
        );
        ctx.fill_round_rect(
            SolidColorBrush::new(palette.accent()),
            pin_rect,
            Size::new(radius, radius),
        )?;
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(ui::rgb(ui::TEXT_EMPHASIS)), 2.0),
            pin_rect,
            Size::new(radius, radius),
        )?;
        if marker.count > 1 {
            let label = if marker.count > 999 {
                "999+".to_owned()
            } else {
                marker.count.to_string()
            };
            let measured = ctx.measure_str(pin_font.clone(), &label)?;
            ctx.draw_str(
                SolidColorBrush::new(ui::rgb(ui::TEXT_EMPHASIS)),
                pin_font.clone(),
                RelativePoint::zero(),
                Point::new(sx - measured.width / 2.0, sy - measured.height / 2.0),
                label,
            )?;
        }
        state.visible_markers.push((marker, pos));
    }

    // Top-left status card (matching master's map view)
    let status = map_detail_status(
        state.camera.zoom,
        permission,
        state.loading,
        state.detail_tiles.as_ref().map(|(n, e)| (*n, e.as_deref())),
    );
    let card_rect = Rect::new(Point::new(14.0, 14.0), Size::new(260.0, 48.0));
    ctx.fill_round_rect(
        SolidColorBrush::new(ui::rgba(ui::FLOATING_BAR)),
        card_rect,
        Size::new(6.0, 6.0),
    )?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(ui::rgb(ui::BORDER_STRONG)), 1.0),
        card_rect,
        Size::new(6.0, 6.0),
    )?;
    let located_line = format!(
        "Located {} geotagged {}",
        state.geotagged_photos.len(),
        if state.geotagged_photos.len() == 1 {
            "photo"
        } else {
            "photos"
        }
    );
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_EMPHASIS),
        ui::canvas_font(12.0, FontWeight::SemiBold),
        Point::new(card_rect.origin.x + 12.0, card_rect.origin.y + 8.0),
        card_rect.size.width - 24.0,
        &located_line,
    )?;
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_DIM),
        ui::canvas_font(11.0, FontWeight::Normal),
        Point::new(card_rect.origin.x + 12.0, card_rect.origin.y + 26.0),
        card_rect.size.width - 24.0,
        &status,
    )?;

    // Top-right `-` / `+` / `Fit` map controls (matching master)
    let btn_font = ui::canvas_font(12.5, FontWeight::SemiBold);
    let btn_y = 14.0;
    let fit_w = 42.0;
    let sq = 30.0;
    let gap = 6.0;
    let right_edge = (viewport.width - 14.0).max(160.0);
    let fit_rect = Rect::new(Point::new(right_edge - fit_w, btn_y), Size::new(fit_w, sq));
    let plus_rect = Rect::new(
        Point::new(fit_rect.origin.x - gap - sq, btn_y),
        Size::new(sq, sq),
    );
    let minus_rect = Rect::new(
        Point::new(plus_rect.origin.x - gap - sq, btn_y),
        Size::new(sq, sq),
    );
    for (r, lbl) in [(minus_rect, "−"), (plus_rect, "+"), (fit_rect, "Fit")] {
        draw_badge(
            ctx,
            r,
            ui::rgba(ui::FLOATING_BAR),
            ui::rgb(ui::BORDER_STRONG),
            ui::rgb(ui::TEXT_EMPHASIS),
            btn_font.clone(),
            lbl,
        )?;
    }
    state.zoom_out_rect = Some(minus_rect);
    state.zoom_in_rect = Some(plus_rect);
    state.fit_rect = Some(fit_rect);

    // Bottom-left attribution line (matching master)
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_DIM),
        ui::canvas_font(10.5, FontWeight::Normal),
        Point::new(14.0, (viewport.height - 22.0).max(8.0)),
        (viewport.width - 28.0).max(40.0),
        "Natural Earth · OpenFreeMap · OpenMapTiles · Data from OpenStreetMap contributors",
    )?;

    ctx.pop_clip()?;
    Ok(device_lost)
}

/// Paints the 3×2 paginated thumbnail gallery inside a clicked Map cluster
/// bubble popover (matching `master`'s `map-card.png`).
pub fn paint_map_card_gallery(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    state: &mut MapViewState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
    render_identity: impl Fn(&std::path::Path) -> RenderIdentity,
) -> Result<bool> {
    ctx.clear(palette.system.window_background)?;
    state.card_hit_regions.clear();
    let Some(card) = &state.active_card else {
        return Ok(false);
    };
    let items = card.page_items();
    if items.is_empty() {
        return Ok(false);
    }

    let mut device_lost = false;
    let cols = 3usize;
    let gap = 8.0;
    let pad = 4.0;
    let cell_w = ((viewport.width - pad * 2.0 - gap * (cols as f64 - 1.0)) / cols as f64).max(48.0);
    let rows = items.len().div_ceil(cols).max(1);
    let cell_h = ((viewport.height - pad * 2.0 - gap * (rows as f64 - 1.0)) / rows as f64)
        .min(cell_w)
        .max(48.0);
    let radius = Size::new(6.0, 6.0);
    let loading_font = ui::canvas_font(10.5, FontWeight::Normal);

    for (idx, item) in items.iter().enumerate() {
        let col = idx % cols;
        let row = idx / cols;
        let x = pad + (col as f64) * (cell_w + gap);
        let y = pad + (row as f64) * (cell_h + gap);
        let rect = Rect::new(Point::new(x, y), Size::new(cell_w, cell_h));
        let hovered = state.card_hovered == Some(idx);

        ctx.fill_round_rect(SolidColorBrush::new(palette.tile_surface()), rect, radius)?;

        let img_rect = Rect::new(
            Point::new(x + 2.0, y + 2.0),
            Size::new((cell_w - 4.0).max(1.0), (cell_h - 4.0).max(1.0)),
        );
        let identity = render_identity(&item.path);
        match thumbnails.state_for(&item.path, identity) {
            PreviewState::Loaded(preview) => match image_cache.get_or_upload(ctx, &preview.image) {
                Ok(img) => {
                    let (iw, ih) = preview.metadata.output_dimensions;
                    let dst = fitted_rect(img_rect, iw, ih);
                    if let Err(err) = ctx.draw_image(img, dst, None)
                        && err.is_device_lost()
                    {
                        device_lost = true;
                    }
                }
                Err(err) if err.is_device_lost() => device_lost = true,
                Err(_) => {}
            },
            PreviewState::Error(_) => {
                draw_truncated_text(
                    ctx,
                    palette.error_text(),
                    loading_font.clone(),
                    Point::new(x + 6.0, y + cell_h * 0.5 - 7.0),
                    (cell_w - 12.0).max(20.0),
                    "Error",
                )?;
            }
            _ => {
                draw_truncated_text(
                    ctx,
                    palette.dim_text(),
                    loading_font.clone(),
                    Point::new(x + 8.0, y + cell_h * 0.5 - 7.0),
                    (cell_w - 16.0).max(20.0),
                    "Loading…",
                )?;
            }
        }

        ctx.draw_round_rect(
            BrushPen::new(
                SolidColorBrush::new(if hovered {
                    palette.accent()
                } else {
                    palette.tile_border()
                }),
                if hovered { 2.0 } else { 1.0 },
            ),
            rect,
            radius,
        )?;
        state.card_hit_regions.push((rect, item.path.clone()));
    }

    Ok(device_lost)
}

/// Native modal dialog requesting one-time user consent before downloading
/// online vector tiles from OpenFreeMap.
pub struct OnlineMapConsentInit<'a> {
    pub owner: BorrowedWindow<'a>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnlineMapConsentResult {
    Enabled,
    Disabled,
    Dismissed,
}

pub struct OnlineMapConsentDialog {
    body_label: Child<Label>,
    enable_btn: Child<Button>,
    offline_btn: Child<Button>,
    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum OnlineMapConsentMsg {
    Redraw,
    Enable,
    Disable,
    Cancel,
}

impl Component for OnlineMapConsentDialog {
    type Error = anyhow::Error;
    type Event = OnlineMapConsentResult;
    type Init<'a> = OnlineMapConsentInit<'a>;
    type Message = OnlineMapConsentMsg;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(false);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Enable Online Map Detail?",
                size: Size::new(460.0, 190.0),
            },
            body_label: Label = (&dialog) => {
                text: "Rekesz includes an offline world map. To show streets and detailed place names when zoomed in, Rekesz can download vector tiles from OpenFreeMap (cached locally). You can change this anytime in Settings.",
                word_wrap: true,
            },
            enable_btn: Button = (&dialog) => {
                text: "Enable Online Maps",
            },
            offline_btn: Button = (&dialog) => {
                text: "Stay Offline",
            },
        }
        dialog.set_default_button(Some(&enable_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;
        Ok(Self {
            body_label,
            enable_btn,
            offline_btn,
            dialog,
        })
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => OnlineMapConsentMsg::Redraw,
                DialogEvent::Accept => OnlineMapConsentMsg::Enable,
                DialogEvent::Cancel | DialogEvent::Close => OnlineMapConsentMsg::Cancel,
            },
            self.body_label => {},
            self.enable_btn => { ButtonEvent::Click => OnlineMapConsentMsg::Enable },
            self.offline_btn => { ButtonEvent::Click => OnlineMapConsentMsg::Disable },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.body_label,
            self.enable_btn,
            self.offline_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            OnlineMapConsentMsg::Redraw => Ok(true),
            OnlineMapConsentMsg::Enable => {
                self.dialog.hide()?;
                sender.output(OnlineMapConsentResult::Enabled);
                Ok(false)
            }
            OnlineMapConsentMsg::Disable => {
                self.dialog.hide()?;
                sender.output(OnlineMapConsentResult::Disabled);
                Ok(false)
            }
            OnlineMapConsentMsg::Cancel => {
                self.dialog.hide()?;
                sender.output(OnlineMapConsentResult::Dismissed);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut btns = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.offline_btn => { column: 1, row: 0, width: 112.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.enable_btn => { column: 2, row: 0, width: 148.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "1*,auto").unwrap(),
            self.body_label => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(16.0, 16.0, 16.0, 8.0) },
            btns => { column: 0, row: 1, margin: ui::margin_ltrb(16.0, 4.0, 16.0, 14.0) },
        };
        root.set_size(csize)?;
        Ok(())
    }
}
