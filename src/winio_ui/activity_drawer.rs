//! Collapsible in-flow Activity Drawer `Canvas` painter showing live
//! `ResourceBroker` pools, `TrackedTaskSnapshot`s, `RenderScheduler` queues,
//! and `MaintenanceAdmission` state (`winio` M1 + M3).

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    controller::path_display_name,
    scheduler::{
        BrokerSnapshot, JobSnapshotStatus, SchedulerSnapshot, SchedulerStats, TrackedTaskSnapshot,
        TrackedTaskStatus,
    },
    ui::{self, ThemePalette},
};

use super::canvas_cache::{draw_badge, draw_truncated_text};

pub struct ActivitySnapshot {
    pub broker: BrokerSnapshot,
    pub tracked_tasks: Vec<TrackedTaskSnapshot>,
    pub scheduler_stats: SchedulerStats,
    pub scheduler: SchedulerSnapshot,
    pub maintenance_paused: bool,
    pub active_export: Option<String>,
}

pub fn paint_activity_drawer(
    ctx: &mut DrawingContext<'_>,
    viewport: Size,
    snapshot: &ActivitySnapshot,
    palette: ThemePalette,
) -> Result<()> {
    let card_bg = palette.system.window_background;
    ctx.clear(card_bg)?;

    // Crisp outer border around the floating Activity card (left, right, bottom, top).
    let border_rect = Rect::new(
        Point::new(0.5, 0.5),
        Size::new(
            (viewport.width - 1.0).max(1.0),
            (viewport.height - 1.0).max(1.0),
        ),
    );
    ctx.draw_rect(
        BrushPen::new(SolidColorBrush::new(palette.system.border), 1.0),
        border_rect,
    )?;

    let body_font = ui::canvas_font(11.5, FontWeight::Normal);
    let badge_font = ui::canvas_font(10.5, FontWeight::SemiBold);
    let w = (viewport.width - 24.0).max(40.0);

    // Header separator below the native title + Pause/Cancel buttons (0..42px)
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
        Point::new(1.0, 42.0),
        Point::new((viewport.width - 1.0).max(1.0), 42.0),
    )?;

    // Compact resource-pool chips (matching master's Activity popup).
    let chips = [
        format!(
            "CPU {}/{}",
            snapshot.broker.cpu.active, snapshot.broker.cpu.capacity
        ),
        format!(
            "RAW {}/{}",
            snapshot.broker.raw_decode.active, snapshot.broker.raw_decode.capacity
        ),
        format!(
            "Disk {}/{}",
            snapshot.broker.disk_io.active, snapshot.broker.disk_io.capacity
        ),
        format!(
            "Renders {}/{}",
            snapshot.scheduler_stats.running, snapshot.scheduler_stats.queued
        ),
    ];
    let mut cx = 12.0;
    for chip in &chips {
        let tw = ctx
            .measure_str(badge_font.clone(), chip)
            .map(|s| s.width)
            .unwrap_or(56.0);
        let cw = (tw + 14.0).ceil();
        if cx + cw > viewport.width - 12.0 {
            break;
        }
        draw_badge(
            ctx,
            Rect::new(Point::new(cx, 50.0), Size::new(cw, 22.0)),
            palette.system.control_background,
            palette.system.border,
            palette.dim_text(),
            badge_font.clone(),
            chip,
        )?;
        cx += cw + 6.0;
    }
    if snapshot.maintenance_paused && cx + 76.0 <= viewport.width - 12.0 {
        draw_badge(
            ctx,
            Rect::new(Point::new(cx, 50.0), Size::new(76.0, 22.0)),
            palette.accent(),
            palette.accent(),
            palette.system.selection_text,
            badge_font.clone(),
            "Paused",
        )?;
    }

    // Divider separating pool chips from task list
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
        Point::new(1.0, 80.0),
        Point::new((viewport.width - 1.0).max(1.0), 80.0),
    )?;

    let mut y = 88.0;
    let footer_h = 28.0;
    let list_bottom = (viewport.height - footer_h - 4.0).max(y);
    let mut rows_drawn = 0usize;

    if let Some(export_msg) = &snapshot.active_export {
        draw_badge(
            ctx,
            Rect::new(Point::new(12.0, y), Size::new(58.0, 18.0)),
            palette.accent(),
            palette.accent(),
            palette.system.selection_text,
            badge_font.clone(),
            "EXPORT",
        )?;
        draw_truncated_text(
            ctx,
            palette.system.text,
            body_font.clone(),
            Point::new(78.0, y + 1.0),
            (w - 70.0).max(40.0),
            export_msg,
        )?;
        y += 22.0;
        rows_drawn += 1;
    }

    for task in &snapshot.tracked_tasks {
        if y + 20.0 > list_bottom {
            break;
        }
        let status_tag = match task.status {
            TrackedTaskStatus::Running => "RUN",
            TrackedTaskStatus::Queued => "WAIT",
        };
        let badge_bg = if task.status == TrackedTaskStatus::Running {
            palette.accent()
        } else {
            palette.system.control_background
        };
        let badge_fg = if task.status == TrackedTaskStatus::Running {
            palette.system.selection_text
        } else {
            palette.system.text
        };
        draw_badge(
            ctx,
            Rect::new(Point::new(12.0, y), Size::new(46.0, 18.0)),
            badge_bg,
            palette.system.border,
            badge_fg,
            badge_font.clone(),
            status_tag,
        )?;
        let line = format!("[{}] {}", task.kind.label(), task.label);
        draw_truncated_text(
            ctx,
            palette.system.text,
            body_font.clone(),
            Point::new(66.0, y + 1.0),
            (w - 58.0).max(40.0),
            &line,
        )?;
        y += 22.0;
        rows_drawn += 1;
    }

    for job in &snapshot.scheduler.jobs {
        if y + 20.0 > list_bottom {
            break;
        }
        let tag = match job.status {
            JobSnapshotStatus::Running => "RENDER",
            JobSnapshotStatus::Queued => "QUEUE",
            JobSnapshotStatus::PendingSuccessor => "NEXT",
        };
        draw_badge(
            ctx,
            Rect::new(Point::new(12.0, y), Size::new(58.0, 18.0)),
            palette.system.control_background,
            palette.system.border,
            palette.system.secondary_text,
            badge_font.clone(),
            tag,
        )?;
        let line = format!(
            "{} ({:?})",
            path_display_name(&job.key.path),
            job.key.variant
        );
        draw_truncated_text(
            ctx,
            palette.system.text,
            body_font.clone(),
            Point::new(78.0, y + 1.0),
            (w - 70.0).max(40.0),
            &line,
        )?;
        y += 22.0;
        rows_drawn += 1;
    }

    if rows_drawn == 0 {
        draw_truncated_text(
            ctx,
            palette.dim_text(),
            body_font.clone(),
            Point::new(12.0, ((y + list_bottom) * 0.5 - 8.0).max(y)),
            w,
            "No background jobs",
        )?;
    }

    // Compact summary footer strip matching master's Activity popup
    let footer_y = (viewport.height - footer_h).max(list_bottom);
    ctx.draw_line(
        BrushPen::new(SolidColorBrush::new(palette.system.separator), 1.0),
        Point::new(1.0, footer_y),
        Point::new((viewport.width - 1.0).max(1.0), footer_y),
    )?;
    let footer_font = ui::canvas_font(10.5, FontWeight::Normal);
    let summary = format!(
        "{} active · {} queued · {} completed · background {}",
        snapshot.scheduler_stats.running,
        snapshot.scheduler_stats.queued,
        snapshot.scheduler_stats.completed,
        if snapshot.maintenance_paused {
            "paused"
        } else {
            "idle"
        },
    );
    draw_truncated_text(
        ctx,
        palette.dim_text(),
        footer_font,
        Point::new(12.0, footer_y + 7.0),
        w,
        &summary,
    )?;

    Ok(())
}
