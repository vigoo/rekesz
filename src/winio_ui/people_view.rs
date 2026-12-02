//! People workspace `Canvas` renderer (Overview, Face Review Grid, Rapid
//! Keyboard Triage) and 3-OS `accesskit` tree snapshot builder (`winio` M2 + M3 + M9).

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    accessibility::{
        ControlAccessibilityItem, FaceAccessibilityItem, PeopleAccessibilityAction,
        PeopleAccessibilitySnapshot, PersonAccessibilityItem, people_faces_snapshot,
        people_overview_snapshot,
    },
    catalog::people::{FaceReviewItem, PeopleSort, PersonPage, PersonSummary},
    controller::{
        PeopleDecision, PeopleFaceKey, PeopleFaceSelection, PeopleTriageState, TriageQueueSource,
        path_display_name,
    },
    preview::{PreviewCache, PreviewState},
    rendering::{RenderIdentity, RenderVariant},
    ui::{self, ThemePalette},
};

use super::canvas_cache::{CanvasImageCache, draw_badge, draw_truncated_text, fitted_rect};

pub const PEOPLE_CARD_SIZE: f64 = 168.0;
pub const PEOPLE_CARD_GAP: f64 = 14.0;
pub const PEOPLE_PADDING: f64 = 16.0;

#[derive(Clone, Debug)]
pub enum PeopleSubView {
    Overview,
    PersonDetail { person_id: i64, person_name: String },
    ReviewQueue,
    UnnamedFaces,
    Triage(PeopleTriageState),
}

#[derive(Clone, Debug)]
pub enum PeopleHitTarget {
    OpenReviewQueue,
    OpenUnnamedFaces,
    OpenPerson(i64),
    FaceTile(usize),
}

pub struct PeopleViewState {
    pub subview: PeopleSubView,
    pub sort: PeopleSort,
    pub whole_library: bool,
    pub search_query: String,
    pub overview: Option<PersonPage>,
    pub faces: Vec<FaceReviewItem>,
    pub faces_total: u64,
    pub faces_offset: u64,
    pub grid_context_mode: bool,
    pub face_context_overrides: HashSet<PeopleFaceKey>,
    pub face_selection: PeopleFaceSelection,
    pub scroll_y: f64,
    pub hit_regions: Vec<(Rect, PeopleHitTarget)>,
    pub undo_available: bool,
    pub status_banner: Option<String>,
}

impl Default for PeopleViewState {
    fn default() -> Self {
        Self {
            subview: PeopleSubView::Overview,
            sort: PeopleSort::Confirmed,
            whole_library: true,
            search_query: String::new(),
            overview: None,
            faces: Vec::new(),
            faces_total: 0,
            faces_offset: 0,
            grid_context_mode: false,
            face_context_overrides: HashSet::new(),
            face_selection: PeopleFaceSelection::default(),
            scroll_y: 0.0,
            hit_regions: Vec::new(),
            undo_available: false,
            status_banner: None,
        }
    }
}

impl PeopleViewState {
    pub fn filtered_people(&self) -> Vec<&PersonSummary> {
        let Some(page) = &self.overview else {
            return Vec::new();
        };
        let q = self.search_query.trim().to_lowercase();
        page.items
            .iter()
            .filter(|p| q.is_empty() || p.name.to_lowercase().contains(&q))
            .collect()
    }

    pub fn hit_test(&self, pos: Point) -> Option<PeopleHitTarget> {
        self.hit_regions
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(pos))
            .map(|(_, target)| target.clone())
    }

    pub fn enter_triage(
        &mut self,
        person_id: Option<i64>,
        person_name: Option<String>,
        source: TriageQueueSource,
        faces: Vec<FaceReviewItem>,
        total: u64,
    ) {
        self.subview = PeopleSubView::Triage(PeopleTriageState {
            person_id,
            person_name,
            source,
            faces,
            cursor: 0,
            offset: 0,
            total,
            context_mode: false,
            decisions: HashMap::new(),
            switcher: Vec::new(),
            switcher_filter: String::new(),
        });
    }

    /// Builds a 3-OS `accesskit` snapshot for `Canvas::enable_accessibility` /
    /// `Canvas::update_accessibility` (`winio` M9).
    pub fn build_accessibility_snapshot(&self) -> PeopleAccessibilitySnapshot {
        match &self.subview {
            PeopleSubView::Overview => {
                let people = self.filtered_people();
                let items: Vec<PersonAccessibilityItem<'_>> = people
                    .iter()
                    .map(|p| PersonAccessibilityItem {
                        id: p.id,
                        name: &p.name,
                        confirmed: p.confirmed_faces,
                        suggested: p.suggested_faces,
                    })
                    .collect();
                let mut snapshot = people_overview_snapshot(&items);
                let review_count = self.overview.as_ref().map_or(0, |o| o.review_faces);
                let unnamed_count = self.overview.as_ref().map_or(0, |o| o.unnamed_faces);
                snapshot.append_controls(&[
                    ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::OpenReviewQueue,
                        label: format!("Review Queue ({review_count} suggestions)"),
                        role: accesskit::Role::Button,
                        disabled: review_count == 0,
                        busy: false,
                        toggled: None,
                    },
                    ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::OpenUnnamedFaces,
                        label: format!("Unnamed Faces ({unnamed_count})"),
                        role: accesskit::Role::Button,
                        disabled: unnamed_count == 0,
                        busy: false,
                        toggled: None,
                    },
                    ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::UseWholeLibrary(!self.whole_library),
                        label: "Whole library".to_owned(),
                        role: accesskit::Role::CheckBox,
                        disabled: false,
                        busy: false,
                        toggled: Some(self.whole_library),
                    },
                ]);
                snapshot
            }
            PeopleSubView::PersonDetail { person_id, .. } => {
                let mut snap = self.build_faces_a11y_snapshot(&self.faces);
                snap.append_controls(&[
                    ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::Back,
                        label: "Back to People Overview".to_owned(),
                        role: accesskit::Role::Button,
                        disabled: false,
                        busy: false,
                        toggled: None,
                    },
                    ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::RenamePerson(*person_id),
                        label: "Rename Person".to_owned(),
                        role: accesskit::Role::Button,
                        disabled: false,
                        busy: false,
                        toggled: None,
                    },
                    ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::MergePerson(*person_id),
                        label: "Merge Person".to_owned(),
                        role: accesskit::Role::Button,
                        disabled: false,
                        busy: false,
                        toggled: None,
                    },
                ]);
                snap
            }
            PeopleSubView::ReviewQueue | PeopleSubView::UnnamedFaces => {
                let mut snap = self.build_faces_a11y_snapshot(&self.faces);
                snap.append_controls(&[ControlAccessibilityItem {
                    action: PeopleAccessibilityAction::Back,
                    label: "Back to People Overview".to_owned(),
                    role: accesskit::Role::Button,
                    disabled: false,
                    busy: false,
                    toggled: None,
                }]);
                snap
            }
            PeopleSubView::Triage(triage) => {
                let mut snap = self.build_faces_a11y_snapshot(&triage.faces);
                let mut controls = vec![ControlAccessibilityItem {
                    action: PeopleAccessibilityAction::Back,
                    label: "Exit Triage".to_owned(),
                    role: accesskit::Role::Button,
                    disabled: false,
                    busy: false,
                    toggled: None,
                }];
                if self.undo_available {
                    controls.push(ControlAccessibilityItem {
                        action: PeopleAccessibilityAction::UndoReview,
                        label: "Undo Review".to_owned(),
                        role: accesskit::Role::Button,
                        disabled: false,
                        busy: false,
                        toggled: None,
                    });
                }
                snap.append_controls(&controls);
                snap
            }
        }
    }

    fn build_faces_a11y_snapshot(&self, faces: &[FaceReviewItem]) -> PeopleAccessibilitySnapshot {
        let names: Vec<String> = faces.iter().map(|f| path_display_name(&f.path)).collect();
        let items: Vec<FaceAccessibilityItem<'_>> = faces
            .iter()
            .zip(names.iter())
            .map(|(f, file_name)| {
                let key = PeopleFaceKey {
                    face_id: f.face_id,
                    person_id: f.person_id,
                };
                let ctx = self.grid_context_mode ^ self.face_context_overrides.contains(&key);
                FaceAccessibilityItem {
                    face_id: f.face_id,
                    person_id: f.person_id,
                    file_name,
                    person_name: f.person_name.as_deref(),
                    decision: "",
                    selected: self.face_selection.selected.contains(&key),
                    context: ctx,
                    pending: false,
                    can_accept: f.person_id > 0,
                    can_reject: f.person_id > 0,
                }
            })
            .collect();
        people_faces_snapshot(&items, self.grid_context_mode)
    }

    /// Returns desired `(path, variant)` pairs for visible People tiles so
    /// `RenderScheduler` can decode face crops / context frames on demand.
    pub fn desired_face_renders(&self) -> Vec<(PathBuf, RenderVariant)> {
        match &self.subview {
            PeopleSubView::Overview => self
                .filtered_people()
                .into_iter()
                .take(48)
                .filter_map(|p| {
                    let rep = p.representative.as_ref()?;
                    Some((
                        rep.path.clone(),
                        RenderVariant::face_crop(rep.face_id, rep.bounds, 224),
                    ))
                })
                .collect(),
            PeopleSubView::PersonDetail { .. }
            | PeopleSubView::ReviewQueue
            | PeopleSubView::UnnamedFaces => self
                .faces
                .iter()
                .take(48)
                .map(|f| {
                    let key = PeopleFaceKey {
                        face_id: f.face_id,
                        person_id: f.person_id,
                    };
                    let ctx = self.grid_context_mode ^ self.face_context_overrides.contains(&key);
                    let variant = if ctx {
                        RenderVariant::face_context(320)
                    } else {
                        RenderVariant::face_crop(f.face_id, f.bounds, 224)
                    };
                    (f.path.clone(), variant)
                })
                .collect(),
            PeopleSubView::Triage(triage) => {
                let mut out = Vec::new();
                let start = triage.cursor.saturating_sub(2);
                let end = (triage.cursor + 6).min(triage.faces.len());
                for (i, face) in triage.faces[start..end].iter().enumerate() {
                    let is_current = start + i == triage.cursor;
                    let variant = if is_current && triage.context_mode {
                        RenderVariant::face_context(800)
                    } else {
                        RenderVariant::face_crop(
                            face.face_id,
                            face.bounds,
                            if is_current { 480 } else { 160 },
                        )
                    };
                    out.push((face.path.clone(), variant));
                }
                out
            }
        }
    }
}

/// Paints the active People workspace view (Overview, Faces Grid, or Rapid Triage).
/// Returns `device_lost`.
pub fn paint_people_view(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    state: &mut PeopleViewState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
) -> Result<bool> {
    ctx.clear(palette.photo_canvas_bg())?;
    ctx.set_interpolation_mode(InterpolationMode::Linear);
    state.hit_regions.clear();

    match state.subview.clone() {
        PeopleSubView::Overview => {
            paint_overview(ctx, viewport, state, thumbnails, image_cache, palette)
        }
        PeopleSubView::PersonDetail { person_name, .. } => paint_faces_grid(
            ctx,
            viewport,
            &format!("{person_name} ({} faces)", state.faces_total),
            state,
            thumbnails,
            image_cache,
            palette,
        ),
        PeopleSubView::ReviewQueue => paint_faces_grid(
            ctx,
            viewport,
            &format!("Review Queue ({} suggestions)", state.faces_total),
            state,
            thumbnails,
            image_cache,
            palette,
        ),
        PeopleSubView::UnnamedFaces => paint_faces_grid(
            ctx,
            viewport,
            &format!("Unnamed Faces ({})", state.faces_total),
            state,
            thumbnails,
            image_cache,
            palette,
        ),
        PeopleSubView::Triage(triage) => {
            paint_triage(ctx, viewport, &triage, thumbnails, image_cache, palette)
        }
    }
}

fn paint_overview(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    state: &mut PeopleViewState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
) -> Result<bool> {
    let mut device_lost = false;
    let heading_font = ui::canvas_font(14.0, FontWeight::SemiBold);
    let card_font = ui::canvas_font(12.5, FontWeight::SemiBold);
    let meta_font = ui::canvas_font(11.0, FontWeight::Normal);
    let radius = Size::new(8.0, 8.0);

    let review_faces = state.overview.as_ref().map_or(0, |o| o.review_faces);
    let unnamed_faces = state.overview.as_ref().map_or(0, |o| o.unnamed_faces);

    // Special queue cards row
    let q_y = PEOPLE_PADDING - state.scroll_y;
    let q_w = 240.0;
    let q_h = 64.0;
    let review_rect = Rect::new(Point::new(PEOPLE_PADDING, q_y), Size::new(q_w, q_h));
    ctx.fill_round_rect(
        SolidColorBrush::new(palette.tile_surface()),
        review_rect,
        radius,
    )?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(palette.accent()), 1.5),
        review_rect,
        radius,
    )?;
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_EMPHASIS),
        card_font.clone(),
        Point::new(review_rect.origin.x + 12.0, review_rect.origin.y + 12.0),
        q_w - 24.0,
        "Review Queue",
    )?;
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_DIM),
        meta_font.clone(),
        Point::new(review_rect.origin.x + 12.0, review_rect.origin.y + 34.0),
        q_w - 24.0,
        &format!("{review_faces} suggestions ready"),
    )?;
    state
        .hit_regions
        .push((review_rect, PeopleHitTarget::OpenReviewQueue));

    let unnamed_rect = Rect::new(
        Point::new(PEOPLE_PADDING + q_w + PEOPLE_CARD_GAP, q_y),
        Size::new(q_w, q_h),
    );
    ctx.fill_round_rect(
        SolidColorBrush::new(palette.tile_surface()),
        unnamed_rect,
        radius,
    )?;
    ctx.draw_round_rect(
        BrushPen::new(SolidColorBrush::new(palette.tile_border()), 1.0),
        unnamed_rect,
        radius,
    )?;
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_EMPHASIS),
        card_font.clone(),
        Point::new(unnamed_rect.origin.x + 12.0, unnamed_rect.origin.y + 12.0),
        q_w - 24.0,
        "Unnamed Faces",
    )?;
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_DIM),
        meta_font.clone(),
        Point::new(unnamed_rect.origin.x + 12.0, unnamed_rect.origin.y + 34.0),
        q_w - 24.0,
        &format!("{unnamed_faces} unnamed faces"),
    )?;
    state
        .hit_regions
        .push((unnamed_rect, PeopleHitTarget::OpenUnnamedFaces));

    // People cards grid
    let people: Vec<PersonSummary> = state.filtered_people().into_iter().cloned().collect();
    if people.is_empty() {
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            heading_font,
            Point::new(PEOPLE_PADDING, q_y + q_h + 28.0),
            (viewport.width - PEOPLE_PADDING * 2.0).max(40.0),
            if state.overview.is_none() {
                "Loading people catalog…"
            } else {
                "No named people yet. Import a Lightroom catalog or draw face regions in the viewer (press F, Shift+Drag)."
            },
        )?;
        return Ok(false);
    }

    let avail_w = (viewport.width - PEOPLE_PADDING * 2.0).max(PEOPLE_CARD_SIZE);
    let cols = ((avail_w + PEOPLE_CARD_GAP) / (PEOPLE_CARD_SIZE + PEOPLE_CARD_GAP))
        .floor()
        .max(1.0) as usize;
    let card_h = PEOPLE_CARD_SIZE + 44.0;
    let start_y = q_y + q_h + 20.0;

    for (idx, person) in people.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let x = PEOPLE_PADDING + (col as f64) * (PEOPLE_CARD_SIZE + PEOPLE_CARD_GAP);
        let y = start_y + (row as f64) * (card_h + PEOPLE_CARD_GAP);
        if y + card_h < 0.0 || y > viewport.height {
            continue;
        }
        let rect = Rect::new(Point::new(x, y), Size::new(PEOPLE_CARD_SIZE, card_h));
        ctx.fill_round_rect(SolidColorBrush::new(palette.tile_surface()), rect, radius)?;
        ctx.draw_round_rect(
            BrushPen::new(SolidColorBrush::new(palette.tile_border()), 1.0),
            rect,
            radius,
        )?;
        let img_rect = Rect::new(
            Point::new(x + 8.0, y + 8.0),
            Size::new(PEOPLE_CARD_SIZE - 16.0, PEOPLE_CARD_SIZE - 16.0),
        );
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS)), img_rect)?;

        if let Some(rep) = &person.representative {
            let variant = RenderVariant::face_crop(rep.face_id, rep.bounds, 224);
            if let PreviewState::Loaded(preview) =
                thumbnails.state_for_variant(&rep.path, RenderIdentity::default(), variant)
            {
                match image_cache.get_or_upload(ctx, &preview.image) {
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
                }
            }
        }

        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_EMPHASIS),
            card_font.clone(),
            Point::new(x + 8.0, y + PEOPLE_CARD_SIZE - 2.0),
            PEOPLE_CARD_SIZE - 16.0,
            &person.name,
        )?;
        let sub = if person.suggested_faces > 0 {
            format!(
                "{} confirmed · {} to review",
                person.confirmed_faces, person.suggested_faces
            )
        } else {
            format!("{} confirmed", person.confirmed_faces)
        };
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            meta_font.clone(),
            Point::new(x + 8.0, y + PEOPLE_CARD_SIZE + 17.0),
            PEOPLE_CARD_SIZE - 16.0,
            &sub,
        )?;

        state
            .hit_regions
            .push((rect, PeopleHitTarget::OpenPerson(person.id)));
    }
    Ok(device_lost)
}

fn paint_faces_grid(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    heading: &str,
    state: &mut PeopleViewState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    palette: ThemePalette,
) -> Result<bool> {
    let mut device_lost = false;
    let heading_font = ui::canvas_font(14.0, FontWeight::SemiBold);
    let meta_font = ui::canvas_font(11.0, FontWeight::Normal);
    let radius = Size::new(6.0, 6.0);

    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_EMPHASIS),
        heading_font,
        Point::new(PEOPLE_PADDING, PEOPLE_PADDING - state.scroll_y),
        (viewport.width - PEOPLE_PADDING * 2.0).max(40.0),
        heading,
    )?;

    let avail_w = (viewport.width - PEOPLE_PADDING * 2.0).max(PEOPLE_CARD_SIZE);
    let cols = ((avail_w + PEOPLE_CARD_GAP) / (PEOPLE_CARD_SIZE + PEOPLE_CARD_GAP))
        .floor()
        .max(1.0) as usize;
    let card_h = PEOPLE_CARD_SIZE + 34.0;
    let start_y = PEOPLE_PADDING + 30.0 - state.scroll_y;

    for (idx, face) in state.faces.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let x = PEOPLE_PADDING + (col as f64) * (PEOPLE_CARD_SIZE + PEOPLE_CARD_GAP);
        let y = start_y + (row as f64) * (card_h + PEOPLE_CARD_GAP);
        if y + card_h < 0.0 || y > viewport.height {
            continue;
        }
        let key = PeopleFaceKey {
            face_id: face.face_id,
            person_id: face.person_id,
        };
        let selected = state.face_selection.selected.contains(&key);
        let rect = Rect::new(Point::new(x, y), Size::new(PEOPLE_CARD_SIZE, card_h));
        ctx.fill_round_rect(
            SolidColorBrush::new(if selected {
                palette.selection_fill()
            } else {
                palette.tile_surface()
            }),
            rect,
            radius,
        )?;
        ctx.draw_round_rect(
            BrushPen::new(
                SolidColorBrush::new(if selected {
                    palette.accent()
                } else {
                    palette.tile_border()
                }),
                if selected { 2.0 } else { 1.0 },
            ),
            rect,
            radius,
        )?;

        let img_rect = Rect::new(
            Point::new(x + 6.0, y + 6.0),
            Size::new(PEOPLE_CARD_SIZE - 12.0, PEOPLE_CARD_SIZE - 12.0),
        );
        ctx.fill_rect(SolidColorBrush::new(ui::rgb(ui::CANVAS)), img_rect)?;
        let use_ctx = state.grid_context_mode ^ state.face_context_overrides.contains(&key);
        let variant = if use_ctx {
            RenderVariant::face_context(320)
        } else {
            RenderVariant::face_crop(face.face_id, face.bounds, 224)
        };
        if let PreviewState::Loaded(preview) =
            thumbnails.state_for_variant(&face.path, RenderIdentity::default(), variant)
        {
            match image_cache.get_or_upload(ctx, &preview.image) {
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
            }
        }

        let caption = face
            .person_name
            .clone()
            .unwrap_or_else(|| path_display_name(&face.path));
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_EMPHASIS),
            meta_font.clone(),
            Point::new(x + 8.0, y + PEOPLE_CARD_SIZE + 4.0),
            PEOPLE_CARD_SIZE - 16.0,
            &caption,
        )?;
        state
            .hit_regions
            .push((rect, PeopleHitTarget::FaceTile(idx)));
    }
    Ok(device_lost)
}

fn paint_triage(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    triage: &PeopleTriageState,
    thumbnails: &PreviewCache,
    image_cache: &mut CanvasImageCache,
    _palette: ThemePalette,
) -> Result<bool> {
    let mut device_lost = false;
    let heading_font = ui::canvas_font(14.0, FontWeight::SemiBold);
    let body_font = ui::canvas_font(12.0, FontWeight::Normal);
    let badge_font = ui::canvas_font(11.0, FontWeight::SemiBold);

    let header = format!(
        "Rapid Triage {} · {} remaining ({}/{})",
        triage.scope_label(),
        triage.remaining(),
        (triage.cursor + 1).min(triage.faces.len()),
        triage.faces.len()
    );
    draw_truncated_text(
        ctx,
        ui::rgb(ui::TEXT_EMPHASIS),
        heading_font.clone(),
        Point::new(20.0, 14.0),
        (viewport.width - 40.0).max(40.0),
        &header,
    )?;

    if let Some(face) = triage.current() {
        let stage = Rect::new(
            Point::new(40.0, 48.0),
            Size::new(
                (viewport.width - 80.0).max(120.0),
                (viewport.height - 130.0).max(120.0),
            ),
        );
        ctx.fill_round_rect(
            SolidColorBrush::new(ui::rgb(ui::CANVAS)),
            stage,
            Size::new(8.0, 8.0),
        )?;

        let variant = if triage.context_mode {
            RenderVariant::face_context(800)
        } else {
            RenderVariant::face_crop(face.face_id, face.bounds, 480)
        };
        if let PreviewState::Loaded(preview) =
            thumbnails.state_for_variant(&face.path, RenderIdentity::default(), variant)
        {
            match image_cache.get_or_upload(ctx, &preview.image) {
                Ok(img) => {
                    let (iw, ih) = preview.metadata.output_dimensions;
                    let dst = fitted_rect(stage, iw, ih);
                    if let Err(err) = ctx.draw_image(img, dst, None)
                        && err.is_device_lost()
                    {
                        device_lost = true;
                    }
                }
                Err(err) if err.is_device_lost() => device_lost = true,
                Err(_) => {}
            }
        }

        // Provenance & decision badge
        let decision_tag = match triage.decisions.get(&face.face_id) {
            Some(PeopleDecision::Confirm) => " · ACCEPTED",
            Some(PeopleDecision::Reject) => " · REJECTED",
            Some(PeopleDecision::NotFace) => " · NOT A FACE",
            None => "",
        };
        let prov = format!(
            "{} · {} · {}{}",
            face.person_name.as_deref().unwrap_or("Unnamed"),
            path_display_name(&face.path),
            face.provenance,
            decision_tag
        );
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            body_font,
            Point::new(20.0, (viewport.height - 68.0).max(48.0)),
            (viewport.width - 40.0).max(40.0),
            &prov,
        )?;
    } else {
        draw_truncated_text(
            ctx,
            ui::rgb(ui::TEXT_DIM),
            heading_font,
            Point::new(24.0, viewport.height / 2.0 - 8.0),
            (viewport.width - 48.0).max(40.0),
            &triage.empty_label(),
        )?;
    }

    // Discoverable keyboard shortcut bar (design/ui-guidelines.md)
    let shortcut_bar = Rect::new(
        Point::new(16.0, (viewport.height - 38.0).max(60.0)),
        Size::new((viewport.width - 32.0).max(200.0), 26.0),
    );
    draw_badge(
        ctx,
        shortcut_bar,
        ui::rgba(ui::FLOATING_BAR),
        ui::rgb(ui::BORDER_STRONG),
        ui::rgb(ui::TEXT_EMPHASIS),
        badge_font,
        "Y Accept   ·   N Reject   ·   E Not a face   ·   Space Context   ·   ← / → Step   ·   Cmd+Z Undo   ·   Esc Exit",
    )?;

    Ok(device_lost)
}
