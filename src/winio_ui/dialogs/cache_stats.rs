//! Native modal Cache Statistics Dialog (`winio` M5) with themed `Canvas`
//! usage breakdown bars.

use std::path::PathBuf;

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    controller::{cache_capacity_fraction, compute_map_cache_usage, format_bytes},
    preview::PreviewRenderer,
    rendering::pipeline::DiskCacheUsage,
    ui::{self, ThemePalette},
};

use crate::winio_ui::async_bridge::{UiAsyncBridge, spawn_blocking_msg};

pub struct CacheStatsInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub cache_root: PathBuf,
    pub map_cache_capacity: u64,
    pub renderer: PreviewRenderer,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CacheStatsEvent {
    Closed,
}

pub struct CacheStatsDialog {
    cache_root: PathBuf,
    map_cache_capacity: u64,
    renderer: PreviewRenderer,
    disk_usage: Option<Result<DiskCacheUsage, String>>,
    map_usage: Option<u64>,
    status_text: String,
    async_bridge: UiAsyncBridge<CacheStatsMessage>,

    summary_label: Child<Label>,
    chart_canvas: Child<Canvas>,
    clear_render_btn: Child<Button>,
    clear_map_btn: Child<Button>,
    refresh_btn: Child<Button>,
    close_btn: Child<Button>,

    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum CacheStatsMessage {
    Redraw,
    Refresh,
    ClearRenderCache,
    ClearMapCache,
    UsageLoaded {
        disk: Result<DiskCacheUsage, String>,
        map_bytes: u64,
    },
    RenderCacheCleared(Result<(), String>),
    MapCacheCleared(Result<(), String>),
    Close,
}

impl CacheStatsDialog {
    fn trigger_refresh(&mut self) {
        self.status_text = "Measuring cache usage…".to_owned();
        let renderer = self.renderer.clone();
        let cache_root = self.cache_root.clone();
        let tx = self.async_bridge.sender();
        spawn_blocking_msg(tx, move || {
            let disk = renderer.disk_cache_usage();
            let map_bytes = compute_map_cache_usage(&cache_root);
            CacheStatsMessage::UsageLoaded { disk, map_bytes }
        });
    }

    fn paint_chart(&mut self) -> Result<()> {
        let palette = ThemePalette::current();
        let size = self.chart_canvas.size()?;
        let mut ctx = self.chart_canvas.context()?;
        ctx.clear(palette.system.control_background)?;

        let font = ui::canvas_font(12.0, FontWeight::Normal);
        let bold = ui::canvas_font(12.0, FontWeight::SemiBold);
        let bar_w = (size.width - 32.0).max(40.0);
        let mut y = 16.0;

        if let Some(Ok(disk)) = &self.disk_usage {
            let frac = f64::from(cache_capacity_fraction(disk.used_bytes, disk.max_bytes));
            ctx.draw_str(
                SolidColorBrush::new(palette.system.text),
                bold.clone(),
                RelativePoint::zero(),
                Point::new(16.0, y),
                format!(
                    "Render disk cache: {} / {} ({} entries)",
                    format_bytes(disk.used_bytes),
                    format_bytes(disk.max_bytes),
                    disk.entries,
                ),
            )?;
            y += 18.0;
            let track = Rect::new(Point::new(16.0, y), Size::new(bar_w, 12.0));
            ctx.fill_round_rect(
                SolidColorBrush::new(palette.track_bg()),
                track,
                Size::new(4.0, 4.0),
            )?;
            if frac > 0.0 {
                let fill = Rect::new(
                    Point::new(16.0, y),
                    Size::new((bar_w * frac).max(4.0), 12.0),
                );
                ctx.fill_round_rect(
                    SolidColorBrush::new(palette.accent()),
                    fill,
                    Size::new(4.0, 4.0),
                )?;
            }
            y += 32.0;
        } else {
            ctx.draw_str(
                SolidColorBrush::new(palette.system.secondary_text),
                font.clone(),
                RelativePoint::zero(),
                Point::new(16.0, y),
                &self.status_text,
            )?;
            y += 28.0;
        }

        if let Some(map_bytes) = self.map_usage {
            let frac = f64::from(cache_capacity_fraction(map_bytes, self.map_cache_capacity));
            ctx.draw_str(
                SolidColorBrush::new(palette.system.text),
                bold,
                RelativePoint::zero(),
                Point::new(16.0, y),
                format!(
                    "Map tile cache: {} / {}",
                    format_bytes(map_bytes),
                    format_bytes(self.map_cache_capacity)
                ),
            )?;
            y += 18.0;
            let track = Rect::new(Point::new(16.0, y), Size::new(bar_w, 12.0));
            ctx.fill_round_rect(
                SolidColorBrush::new(palette.track_bg()),
                track,
                Size::new(4.0, 4.0),
            )?;
            let fill_color = if frac >= 0.9 {
                ui::rgb(ui::CAPACITY_WARN)
            } else {
                palette.accent()
            };
            if frac > 0.0 {
                let fill = Rect::new(
                    Point::new(16.0, y),
                    Size::new((bar_w * frac).max(3.0), 10.0),
                );
                ctx.fill_round_rect(SolidColorBrush::new(fill_color), fill, Size::new(3.0, 3.0))?;
            }
        }
        Ok(())
    }
}

impl Component for CacheStatsDialog {
    type Error = anyhow::Error;
    type Event = CacheStatsEvent;
    type Init<'a> = CacheStatsInit<'a>;
    type Message = CacheStatsMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(true);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Cache Statistics",
                size: Size::new(540.0, 380.0),
            },
            summary_label: Label = (&dialog) => {
                text: format!("Cache directory: {}", init.cache_root.display()),
            },
            chart_canvas: Canvas = (&dialog),
            clear_render_btn: Button = (&dialog) => {
                text: "Clear Render Cache",
            },
            clear_map_btn: Button = (&dialog) => {
                text: "Clear Map Cache",
            },
            refresh_btn: Button = (&dialog) => {
                text: "Refresh",
            },
            close_btn: Button = (&dialog) => {
                text: "Close",
            },
        }
        let _ = summary_label.set_trimming(TextTrimming::EndEllipsis);
        dialog.set_default_button(Some(&close_btn))?;
        dialog.center_on_owner()?;
        dialog.show()?;

        let mut dlg = Self {
            cache_root: init.cache_root,
            map_cache_capacity: init.map_cache_capacity,
            renderer: init.renderer,
            disk_usage: None,
            map_usage: None,
            status_text: "Measuring cache usage…".to_owned(),
            async_bridge: UiAsyncBridge::new(),
            summary_label,
            chart_canvas,
            clear_render_btn,
            clear_map_btn,
            refresh_btn,
            close_btn,
            dialog,
        };
        dlg.trigger_refresh();
        Ok(dlg)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        let ui_fut = async {
            start! {
                sender,
                self.dialog => {
                    DialogEvent::Resize => CacheStatsMessage::Redraw,
                    DialogEvent::Accept | DialogEvent::Cancel | DialogEvent::Close => CacheStatsMessage::Close,
                },
                self.summary_label => {},
                self.chart_canvas => {},
                self.clear_render_btn => { ButtonEvent::Click => CacheStatsMessage::ClearRenderCache },
                self.clear_map_btn => { ButtonEvent::Click => CacheStatsMessage::ClearMapCache },
                self.refresh_btn => { ButtonEvent::Click => CacheStatsMessage::Refresh },
                self.close_btn => { ButtonEvent::Click => CacheStatsMessage::Close },
            }
        };
        let bridge_fut = self.async_bridge.drive(sender);
        futures::future::join(ui_fut, bridge_fut).await;
        unreachable!()
    }

    async fn update_children(&mut self) -> Result<bool> {
        update_children!(
            self.dialog,
            self.summary_label,
            self.chart_canvas,
            self.clear_render_btn,
            self.clear_map_btn,
            self.refresh_btn,
            self.close_btn
        )
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            CacheStatsMessage::Redraw => Ok(true),
            CacheStatsMessage::Refresh => {
                self.trigger_refresh();
                Ok(true)
            }
            CacheStatsMessage::ClearRenderCache => {
                self.status_text = "Clearing render cache…".to_owned();
                let renderer = self.renderer.clone();
                let tx = self.async_bridge.sender();
                spawn_blocking_msg(tx, move || {
                    CacheStatsMessage::RenderCacheCleared(renderer.clear_disk_cache())
                });
                Ok(true)
            }
            CacheStatsMessage::ClearMapCache => {
                self.status_text = "Clearing map cache…".to_owned();
                let cache_root = self.cache_root.clone();
                let tx = self.async_bridge.sender();
                spawn_blocking_msg(tx, move || {
                    let map_dir = cache_root.join("map");
                    let res = if map_dir.exists() {
                        std::fs::remove_dir_all(&map_dir).map_err(|e| e.to_string())
                    } else {
                        Ok(())
                    };
                    CacheStatsMessage::MapCacheCleared(res)
                });
                Ok(true)
            }
            CacheStatsMessage::UsageLoaded { disk, map_bytes } => {
                if let Ok(usage) = &disk {
                    self.summary_label.set_text(format!(
                        "Render cache: {} / {} ({} entries) · Map cache: {}",
                        format_bytes(usage.used_bytes),
                        format_bytes(usage.max_bytes),
                        usage.entries,
                        format_bytes(map_bytes),
                    ))?;
                } else if let Err(err) = &disk {
                    self.summary_label
                        .set_text(format!("Cache stats error: {err}"))?;
                }
                self.disk_usage = Some(disk);
                self.map_usage = Some(map_bytes);
                Ok(true)
            }
            CacheStatsMessage::RenderCacheCleared(res) => {
                if let Err(err) = res {
                    self.summary_label
                        .set_text(format!("Could not clear render cache: {err}"))?;
                }
                self.trigger_refresh();
                Ok(true)
            }
            CacheStatsMessage::MapCacheCleared(res) => {
                if let Err(err) = res {
                    self.summary_label
                        .set_text(format!("Could not clear map cache: {err}"))?;
                }
                self.trigger_refresh();
                Ok(true)
            }
            CacheStatsMessage::Close => {
                self.dialog.hide()?;
                sender.output(CacheStatsEvent::Closed);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut buttons = layout! {
            Grid::from_str("auto,auto,1*,auto,auto", "auto").unwrap(),
            self.clear_render_btn => { column: 0, row: 0, width: 140.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.clear_map_btn => { column: 1, row: 0, width: 128.0, valign: VAlign::Center },
            self.refresh_btn => { column: 3, row: 0, width: 84.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.close_btn => { column: 4, row: 0, width: 84.0, valign: VAlign::Center },
        };
        let mut root = layout! {
            Grid::from_str("1*", "auto,1*,auto").unwrap(),
            self.summary_label => { column: 0, row: 0, halign: HAlign::Stretch, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 8.0) },
            self.chart_canvas => { column: 0, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 10.0) },
            buttons => { column: 0, row: 2, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
        };
        root.set_size(csize)?;
        self.paint_chart()?;
        Ok(())
    }
}
