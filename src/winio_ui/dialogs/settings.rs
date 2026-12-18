//! Native modal Settings Dialog (`winio` M5).

use std::path::PathBuf;

use anyhow::Result;
use winio::prelude::*;

use rekesz::{
    config::{
        AppSettings, FaceCropDiskCachePolicy, FaceGpuPolicy, FaceRecognitionSensitivity,
        HardwareProfile, MAX_JOB_PARALLELISM, OnlineMapPermission, PairPreference,
        format_render_cache_limit, render_cache_slider_stops,
    },
    controller::{SETTINGS_CATEGORIES, settings_row_visible},
    ui,
};

pub struct SettingsDialogInit<'a> {
    pub owner: BorrowedWindow<'a>,
    pub settings: AppSettings,
    pub initial_category: Option<&'static str>,
    pub notice: Option<String>,
}

#[derive(Clone, Debug)]
pub enum SettingsDialogResult {
    Saved(Box<AppSettings>),
    Cancelled,
}

pub struct SettingsDialog {
    draft: AppSettings,
    active_category: &'static str,
    search_query: String,
    has_notice: bool,
    notice_len: usize,
    error_text_len: usize,
    initial_render_cache_bytes: u64,
    render_cache_bytes: u64,
    render_cache_stops: Vec<u64>,
    synced_slider_pos: usize,

    notice_label: Child<Label>,
    category_list: Child<ListBox>,
    search_edit: Child<Edit>,

    // Settings controls inside ScrollView
    section_heading: Child<Label>,
    lib_label: Child<Label>,
    lib_path_edit: Child<Edit>,
    lib_browse_btn: Child<Button>,

    cache_label: Child<Label>,
    cache_path_edit: Child<Edit>,
    cache_browse_btn: Child<Button>,

    pair_label: Child<Label>,
    pair_combo: Child<ComboBox>,

    img_cache_label: Child<Label>,
    img_cache_edit: Child<Edit>,
    render_cache_label: Child<Label>,
    render_cache_slider: Child<Slider>,
    render_cache_value_label: Child<Label>,
    job_par_label: Child<Label>,
    job_par_edit: Child<Edit>,
    raw_par_label: Child<Label>,
    raw_par_edit: Child<Edit>,
    hw_defaults_hint: Child<Label>,
    hw_defaults_btn: Child<Button>,

    auto_face_check: Child<CheckBox>,
    face_workers_label: Child<Label>,
    face_workers_edit: Child<Edit>,
    face_mem_label: Child<Label>,
    face_mem_edit: Child<Edit>,
    face_cache_label: Child<Label>,
    face_cache_combo: Child<ComboBox>,
    face_gpu_label: Child<Label>,
    face_gpu_combo: Child<ComboBox>,
    face_sens_label: Child<Label>,
    face_sens_combo: Child<ComboBox>,

    map_perm_label: Child<Label>,
    map_perm_combo: Child<ComboBox>,
    map_cache_label: Child<Label>,
    map_cache_edit: Child<Edit>,

    import_dups_check: Child<CheckBox>,

    scroll: Child<ScrollView>,
    error_label: Child<Label>,
    save_btn: Child<Button>,
    cancel_btn: Child<Button>,

    // Last field for Qt destructor safety.
    dialog: Child<Dialog>,
}

#[derive(Debug)]
pub enum SettingsDialogMessage {
    Redraw,
    CategoryChanged,
    SearchChanged,
    BrowseRoot,
    BrowseCache,
    RenderCacheSliderChanged,
    ResetToDefaults,
    Save,
    Cancel,
}

impl SettingsDialog {
    fn sync_render_cache_slider(&mut self, bytes: u64) -> Result<()> {
        if bytes > 0 && !self.render_cache_stops.contains(&bytes) {
            self.render_cache_stops.push(bytes);
            self.render_cache_stops.sort_unstable();
            self.render_cache_slider
                .set_maximum(self.render_cache_stops.len().saturating_sub(1))?;
        }
        let pos = self
            .render_cache_stops
            .iter()
            .position(|&stop| stop == bytes)
            .unwrap_or(0);
        self.render_cache_bytes = bytes;
        self.synced_slider_pos = pos;
        self.render_cache_slider.set_pos(pos)?;
        self.render_cache_value_label
            .set_text(format_render_cache_limit(bytes))?;
        Ok(())
    }

    fn populate_hardware_controls(&mut self, s: &AppSettings) -> Result<()> {
        self.img_cache_edit
            .set_text(s.image_cache_size.to_string())?;
        self.sync_render_cache_slider(s.render_cache_bytes)?;
        self.job_par_edit.set_text(s.job_parallelism.to_string())?;
        self.raw_par_edit.set_text(s.raw_parallelism.to_string())?;
        self.face_workers_edit
            .set_text(s.face_workers.to_string())?;
        self.face_mem_edit
            .set_text((s.face_worker_memory_bytes / (1024 * 1024)).to_string())?;
        self.map_cache_edit.set_text(
            (s.map_cache_bytes / (1024 * 1024 * 1024))
                .max(1)
                .to_string(),
        )?;
        Ok(())
    }

    fn apply_visibility(&mut self) -> Result<()> {
        let heading = if self.search_query.trim().is_empty() {
            SETTINGS_CATEGORIES
                .iter()
                .find(|(id, _)| *id == self.active_category)
                .map(|(_, label)| *label)
                .unwrap_or("Settings")
        } else {
            "Search results"
        };
        self.section_heading.set_text(heading)?;
        let vis = |cat: &str, title: &str| {
            settings_row_visible(self.active_category, &self.search_query, cat, title)
        };
        let v_lib = vis("library", "Picture library");
        self.lib_label.set_visible(v_lib)?;
        self.lib_path_edit.set_visible(v_lib)?;
        self.lib_browse_btn.set_visible(v_lib)?;

        let v_cache = vis("library", "Cache directory");
        self.cache_label.set_visible(v_cache)?;
        self.cache_path_edit.set_visible(v_cache)?;
        self.cache_browse_btn.set_visible(v_cache)?;

        let v_pair = vis("library", "RAW + JPEG pair preference");
        self.pair_label.set_visible(v_pair)?;
        self.pair_combo.set_visible(v_pair)?;

        let v_ic = vis("performance", "Image cache size");
        self.img_cache_label.set_visible(v_ic)?;
        self.img_cache_edit.set_visible(v_ic)?;

        let v_rc = vis("performance", "Render disk cache limit");
        self.render_cache_label.set_visible(v_rc)?;
        self.render_cache_slider.set_visible(v_rc)?;
        self.render_cache_value_label.set_visible(v_rc)?;

        let v_jp = vis("performance", "Render worker threads");
        self.job_par_label.set_visible(v_jp)?;
        self.job_par_edit.set_visible(v_jp)?;

        let v_rp = vis("performance", "RAW decode concurrency");
        self.raw_par_label.set_visible(v_rp)?;
        self.raw_par_edit.set_visible(v_rp)?;

        let v_hw = vis(
            "performance",
            "Use recommended hardware defaults auto-detect thread counts cache limits",
        );
        self.hw_defaults_hint.set_visible(v_hw)?;
        self.hw_defaults_btn.set_visible(v_hw)?;

        let v_af = vis("faces", "Automatic face analysis");
        self.auto_face_check.set_visible(v_af)?;

        let v_fw = vis("faces", "Face workers");
        self.face_workers_label.set_visible(v_fw)?;
        self.face_workers_edit.set_visible(v_fw)?;

        let v_fm = vis("faces", "Memory per face worker (MiB)");
        self.face_mem_label.set_visible(v_fm)?;
        self.face_mem_edit.set_visible(v_fm)?;

        let v_fc = vis("faces", "Face crop disk cache");
        self.face_cache_label.set_visible(v_fc)?;
        self.face_cache_combo.set_visible(v_fc)?;

        let v_fg = vis("faces", "Face GPU acceleration");
        self.face_gpu_label.set_visible(v_fg)?;
        self.face_gpu_combo.set_visible(v_fg)?;

        let v_fs = vis("faces", "Face recognition sensitivity");
        self.face_sens_label.set_visible(v_fs)?;
        self.face_sens_combo.set_visible(v_fs)?;

        let v_mp = vis("map", "Online map detail");
        self.map_perm_label.set_visible(v_mp)?;
        self.map_perm_combo.set_visible(v_mp)?;

        let v_mc = vis("map", "Map cache limit (GiB)");
        self.map_cache_label.set_visible(v_mc)?;
        self.map_cache_edit.set_visible(v_mc)?;

        let v_id = vis("import", "Include duplicates by default");
        self.import_dups_check.set_visible(v_id)?;
        Ok(())
    }

    fn collect_draft(&mut self) -> std::result::Result<AppSettings, String> {
        let mut next = self.draft.clone();
        let root_str = self
            .lib_path_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
        if root_str.is_empty() {
            return Err("Picture library path cannot be empty.".to_owned());
        }
        next.root = PathBuf::from(root_str);

        let cache_str = self
            .cache_path_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned();
        if cache_str.is_empty() {
            return Err("Cache directory cannot be empty.".to_owned());
        }
        next.cache_root = PathBuf::from(cache_str);

        next.pair_preference = match self.pair_combo.selection().map_err(|e| e.to_string())? {
            Some(1) => PairPreference::Raw,
            _ => PairPreference::Jpeg,
        };
        next.image_cache_size = self
            .img_cache_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .parse::<usize>()
            .map_err(|_| "Image cache size must be a positive integer.".to_owned())?
            .max(1);
        next.render_cache_bytes = self.render_cache_bytes;
        next.job_parallelism = self
            .job_par_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .parse::<usize>()
            .map_err(|_| "Render workers must be a positive integer.".to_owned())?
            .clamp(1, MAX_JOB_PARALLELISM);
        next.raw_parallelism = self
            .raw_par_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .parse::<usize>()
            .map_err(|_| "RAW decode concurrency must be a positive integer.".to_owned())?
            .clamp(1, next.job_parallelism);
        next.automatic_face_analysis = self
            .auto_face_check
            .is_checked()
            .map_err(|e| e.to_string())?;
        next.face_workers = self
            .face_workers_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .parse::<usize>()
            .map_err(|_| "Face workers must be a positive integer.".to_owned())?
            .clamp(1, next.job_parallelism);
        let mem_mib = self
            .face_mem_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .parse::<u64>()
            .map_err(|_| "Face worker memory must be a positive integer (MiB).".to_owned())?
            .max(128);
        next.face_worker_memory_bytes = mem_mib
            .checked_mul(1024 * 1024)
            .ok_or_else(|| "Face worker memory limit is too large.".to_owned())?;

        next.face_crop_disk_cache = match self
            .face_cache_combo
            .selection()
            .map_err(|e| e.to_string())?
        {
            Some(1) => FaceCropDiskCachePolicy::Disk,
            _ => FaceCropDiskCachePolicy::MemoryOnly,
        };
        next.face_gpu = match self.face_gpu_combo.selection().map_err(|e| e.to_string())? {
            Some(1) => FaceGpuPolicy::Off,
            _ => FaceGpuPolicy::Auto,
        };
        next.face_recognition_sensitivity = match self
            .face_sens_combo
            .selection()
            .map_err(|e| e.to_string())?
        {
            Some(0) => FaceRecognitionSensitivity::Conservative,
            Some(2) => FaceRecognitionSensitivity::Broad,
            _ => FaceRecognitionSensitivity::Balanced,
        };
        next.online_map_permission =
            match self.map_perm_combo.selection().map_err(|e| e.to_string())? {
                Some(1) => OnlineMapPermission::Enabled,
                Some(2) => OnlineMapPermission::Disabled,
                _ => OnlineMapPermission::Unknown,
            };
        let map_gib = self
            .map_cache_edit
            .text()
            .map_err(|e| e.to_string())?
            .trim()
            .parse::<u64>()
            .map_err(|_| "Map cache limit must be an integer (GiB).".to_owned())?
            .max(1);
        next.map_cache_bytes = map_gib
            .checked_mul(1024 * 1024 * 1024)
            .ok_or_else(|| "Map cache limit is too large.".to_owned())?;
        next.import_include_duplicates = self
            .import_dups_check
            .is_checked()
            .map_err(|e| e.to_string())?;
        Ok(next)
    }
}

impl Component for SettingsDialog {
    type Error = anyhow::Error;
    type Event = SettingsDialogResult;
    type Init<'a> = SettingsDialogInit<'a>;
    type Message = SettingsDialogMessage;

    async fn init(init: Self::Init<'_>, _sender: &ComponentSender<Self>) -> Result<Self> {
        let s = init.settings.clone();
        let notice_text = init.notice.unwrap_or_default();
        let has_notice = !notice_text.trim().is_empty();
        let notice_len = notice_text.chars().count();
        let render_cache_stops = render_cache_slider_stops(&[s.render_cache_bytes]);
        let initial_render_cache_pos = render_cache_stops
            .iter()
            .position(|&stop| stop == s.render_cache_bytes)
            .unwrap_or(0);
        let initial_render_cache_label = format_render_cache_limit(s.render_cache_bytes);
        let dialog_height = if has_notice { 604.0 } else { 540.0 };
        let dialog_init = DialogInit::new(init.owner).modal(true).resizable(true);
        init! {
            dialog: Dialog = (dialog_init) => {
                text: "Settings",
                size: Size::new(760.0, dialog_height),
            },
            notice_label: Label = (&dialog) => {
                text: notice_text,
                word_wrap: true,
                visible: has_notice,
            },
            category_list: ListBox = (&dialog),
            search_edit: Edit = (&dialog) => {
                text: "",
                hint: "Search settings…",
            },
            scroll: ScrollView = (&dialog) => {
                vscroll: true,
                hscroll: false,
            },
            section_heading: Label = (&scroll) => { text: "Library" },
            lib_label: Label = (&scroll) => { text: "Picture library:" },
            lib_path_edit: Edit = (&scroll) => { text: &s.root.to_string_lossy() },
            lib_browse_btn: Button = (&scroll) => { text: "Browse…" },

            cache_label: Label = (&scroll) => { text: "Cache directory:" },
            cache_path_edit: Edit = (&scroll) => { text: &s.cache_root.to_string_lossy() },
            cache_browse_btn: Button = (&scroll) => { text: "Browse…" },

            pair_label: Label = (&scroll) => { text: "RAW + JPEG pair preference:" },
            pair_combo: ComboBox = (&scroll),

            img_cache_label: Label = (&scroll) => { text: "Image cache size (entries):" },
            img_cache_edit: Edit = (&scroll) => { text: s.image_cache_size.to_string() },
            render_cache_label: Label = (&scroll) => { text: "Render disk cache limit:" },
            render_cache_slider: Slider = (&scroll) => {
                minimum: 0,
                maximum: render_cache_stops.len().saturating_sub(1),
                pos: initial_render_cache_pos,
                freq: 1,
                tick_pos: TickPosition::BottomRight,
            },
            render_cache_value_label: Label = (&scroll) => {
                text: initial_render_cache_label,
                halign: HAlign::Right,
            },
            job_par_label: Label = (&scroll) => { text: "Render worker threads:" },
            job_par_edit: Edit = (&scroll) => { text: s.job_parallelism.to_string() },
            raw_par_label: Label = (&scroll) => { text: "RAW decode concurrency:" },
            raw_par_edit: Edit = (&scroll) => { text: s.raw_parallelism.to_string() },
            hw_defaults_hint: Label = (&scroll) => {
                text: "Auto-detect thread counts and cache limits for this computer (keeps library paths and preferences unchanged).",
                word_wrap: true,
            },
            hw_defaults_btn: Button = (&scroll) => { text: "Use Recommended Hardware Defaults" },

            auto_face_check: CheckBox = (&scroll) => {
                text: "Automatic background face analysis",
                checked: s.automatic_face_analysis,
            },
            face_workers_label: Label = (&scroll) => { text: "Face workers:" },
            face_workers_edit: Edit = (&scroll) => { text: s.face_workers.to_string() },
            face_mem_label: Label = (&scroll) => { text: "Memory per face worker (MiB):" },
            face_mem_edit: Edit = (&scroll) => { text: (s.face_worker_memory_bytes / (1024 * 1024)).to_string() },
            face_cache_label: Label = (&scroll) => { text: "Face crop disk cache:" },
            face_cache_combo: ComboBox = (&scroll),
            face_gpu_label: Label = (&scroll) => { text: "Face GPU acceleration:" },
            face_gpu_combo: ComboBox = (&scroll),
            face_sens_label: Label = (&scroll) => { text: "Face recognition sensitivity:" },
            face_sens_combo: ComboBox = (&scroll),

            map_perm_label: Label = (&scroll) => { text: "Online map detail:" },
            map_perm_combo: ComboBox = (&scroll),
            map_cache_label: Label = (&scroll) => { text: "Map cache limit (GiB):" },
            map_cache_edit: Edit = (&scroll) => { text: (s.map_cache_bytes / (1024 * 1024 * 1024)).max(1).to_string() },

            import_dups_check: CheckBox = (&scroll) => {
                text: "Include already-imported duplicates by default",
                checked: s.import_include_duplicates,
            },

            error_label: Label = (&dialog) => { text: "", word_wrap: true },
            save_btn: Button = (&dialog) => { text: "Save" },
            cancel_btn: Button = (&dialog) => { text: "Cancel" },
        }

        for (_, label) in SETTINGS_CATEGORIES {
            category_list.push(label)?;
        }
        let initial_cat = init
            .initial_category
            .filter(|id| SETTINGS_CATEGORIES.iter().any(|(c, _)| c == id))
            .unwrap_or("library");
        let initial_idx = SETTINGS_CATEGORIES
            .iter()
            .position(|(c, _)| *c == initial_cat)
            .unwrap_or(0);
        category_list.set_selected(initial_idx, true)?;
        let _ = section_heading.set_font(ui::canvas_font(15.0, FontWeight::SemiBold));

        pair_combo.set_items(["Prefer JPEG", "Prefer RAW"])?;
        pair_combo.set_selection(match s.pair_preference {
            PairPreference::Jpeg => 0,
            PairPreference::Raw => 1,
        })?;

        face_cache_combo.set_items(["Memory only", "Persistent disk cache"])?;
        face_cache_combo.set_selection(match s.face_crop_disk_cache {
            FaceCropDiskCachePolicy::MemoryOnly => 0,
            FaceCropDiskCachePolicy::Disk => 1,
        })?;

        face_gpu_combo.set_items(["Auto (CUDA when available)", "CPU only"])?;
        face_gpu_combo.set_selection(match s.face_gpu {
            FaceGpuPolicy::Auto => 0,
            FaceGpuPolicy::Off => 1,
        })?;

        face_sens_combo.set_items(["Conservative", "Balanced", "Broad"])?;
        face_sens_combo.set_selection(match s.face_recognition_sensitivity {
            FaceRecognitionSensitivity::Conservative => 0,
            FaceRecognitionSensitivity::Balanced => 1,
            FaceRecognitionSensitivity::Broad => 2,
        })?;

        map_perm_combo.set_items(["Ask before loading", "Enabled", "Disabled"])?;
        map_perm_combo.set_selection(match s.online_map_permission {
            OnlineMapPermission::Unknown => 0,
            OnlineMapPermission::Enabled => 1,
            OnlineMapPermission::Disabled => 2,
        })?;

        if has_notice {
            notice_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        }
        hw_defaults_hint.set_text_color(Some(ui::ThemePalette::current().system.secondary_text))?;
        error_label.set_text_color(Some(ui::ThemePalette::current().error_text()))?;
        dialog.set_default_button(Some(&save_btn))?;
        dialog.center_on_owner()?;

        let render_cache_bytes = s.render_cache_bytes;
        let mut dlg = Self {
            draft: s,
            active_category: initial_cat,
            search_query: String::new(),
            has_notice,
            notice_len,
            error_text_len: 0,
            initial_render_cache_bytes: render_cache_bytes,
            render_cache_bytes,
            render_cache_stops,
            synced_slider_pos: initial_render_cache_pos,
            notice_label,
            category_list,
            search_edit,
            section_heading,
            lib_label,
            lib_path_edit,
            lib_browse_btn,
            cache_label,
            cache_path_edit,
            cache_browse_btn,
            pair_label,
            pair_combo,
            img_cache_label,
            img_cache_edit,
            render_cache_label,
            render_cache_slider,
            render_cache_value_label,
            job_par_label,
            job_par_edit,
            raw_par_label,
            raw_par_edit,
            hw_defaults_hint,
            hw_defaults_btn,
            auto_face_check,
            face_workers_label,
            face_workers_edit,
            face_mem_label,
            face_mem_edit,
            face_cache_label,
            face_cache_combo,
            face_gpu_label,
            face_gpu_combo,
            face_sens_label,
            face_sens_combo,
            map_perm_label,
            map_perm_combo,
            map_cache_label,
            map_cache_edit,
            import_dups_check,
            scroll,
            error_label,
            save_btn,
            cancel_btn,
            dialog,
        };
        dlg.apply_visibility()?;
        dlg.dialog.show()?;
        Ok(dlg)
    }

    async fn start(&mut self, sender: &ComponentSender<Self>) -> ! {
        start! {
            sender,
            self.dialog => {
                DialogEvent::Resize => SettingsDialogMessage::Redraw,
                DialogEvent::Accept => SettingsDialogMessage::Save,
                DialogEvent::Cancel | DialogEvent::Close => SettingsDialogMessage::Cancel,
            },
            self.notice_label => {},
            self.category_list => {
                ListBoxEvent::Select => SettingsDialogMessage::CategoryChanged,
            },
            self.search_edit => {
                EditEvent::Change => SettingsDialogMessage::SearchChanged,
            },
            self.scroll => {},
            self.section_heading => {},
            self.lib_label => {},
            self.lib_path_edit => {},
            self.lib_browse_btn => { ButtonEvent::Click => SettingsDialogMessage::BrowseRoot },
            self.cache_label => {},
            self.cache_path_edit => {},
            self.cache_browse_btn => { ButtonEvent::Click => SettingsDialogMessage::BrowseCache },
            self.pair_label => {},
            self.pair_combo => {},
            self.img_cache_label => {},
            self.img_cache_edit => {},
            self.render_cache_label => {},
            self.render_cache_slider => {
                SliderEvent::Change => SettingsDialogMessage::RenderCacheSliderChanged,
            },
            self.render_cache_value_label => {},
            self.job_par_label => {},
            self.job_par_edit => {},
            self.raw_par_label => {},
            self.raw_par_edit => {},
            self.hw_defaults_hint => {},
            self.hw_defaults_btn => { ButtonEvent::Click => SettingsDialogMessage::ResetToDefaults },
            self.auto_face_check => {},
            self.face_workers_label => {},
            self.face_workers_edit => {},
            self.face_mem_label => {},
            self.face_mem_edit => {},
            self.face_cache_label => {},
            self.face_cache_combo => {},
            self.face_gpu_label => {},
            self.face_gpu_combo => {},
            self.face_sens_label => {},
            self.face_sens_combo => {},
            self.map_perm_label => {},
            self.map_perm_combo => {},
            self.map_cache_label => {},
            self.map_cache_edit => {},
            self.import_dups_check => {},
            self.error_label => {},
            self.save_btn => { ButtonEvent::Click => SettingsDialogMessage::Save },
            self.cancel_btn => { ButtonEvent::Click => SettingsDialogMessage::Cancel },
        }
    }

    async fn update_children(&mut self) -> Result<bool> {
        let a: Result<bool> = update_children!(
            self.dialog,
            self.notice_label,
            self.category_list,
            self.search_edit,
            self.scroll,
            self.section_heading,
            self.lib_label,
            self.lib_path_edit,
            self.lib_browse_btn,
            self.cache_label,
            self.cache_path_edit,
            self.cache_browse_btn,
            self.pair_label,
            self.pair_combo,
            self.img_cache_label,
            self.img_cache_edit,
            self.render_cache_label,
            self.render_cache_slider,
            self.render_cache_value_label,
            self.job_par_label,
            self.job_par_edit,
            self.raw_par_label,
            self.raw_par_edit,
            self.auto_face_check
        );
        let b: Result<bool> = update_children!(
            self.face_workers_label,
            self.face_workers_edit,
            self.face_mem_label,
            self.face_mem_edit,
            self.face_cache_label,
            self.face_cache_combo,
            self.face_gpu_label,
            self.face_gpu_combo,
            self.face_sens_label,
            self.face_sens_combo,
            self.map_perm_label,
            self.map_perm_combo,
            self.map_cache_label,
            self.map_cache_edit,
            self.import_dups_check,
            self.hw_defaults_hint,
            self.hw_defaults_btn,
            self.error_label,
            self.save_btn,
            self.cancel_btn
        );
        Ok(a? || b?)
    }

    async fn update(
        &mut self,
        message: Self::Message,
        sender: &ComponentSender<Self>,
    ) -> Result<bool> {
        match message {
            SettingsDialogMessage::Redraw => Ok(true),
            SettingsDialogMessage::CategoryChanged => {
                for (idx, (id, _)) in SETTINGS_CATEGORIES.iter().enumerate() {
                    if self.category_list.is_selected(idx)? {
                        self.active_category = id;
                        break;
                    }
                }
                let _ = self.scroll.set_scroll_pos(Point::zero());
                self.apply_visibility()?;
                Ok(true)
            }
            SettingsDialogMessage::SearchChanged => {
                self.search_query = self.search_edit.text()?;
                let _ = self.scroll.set_scroll_pos(Point::zero());
                self.apply_visibility()?;
                Ok(true)
            }
            SettingsDialogMessage::BrowseRoot => {
                if let Some(dir) = FileBox::new()
                    .title("Choose Picture Library Folder")
                    .open_folder(&self.dialog)?
                    .await?
                {
                    self.lib_path_edit
                        .set_text(PathBuf::from(dir).to_string_lossy().as_ref())?;
                }
                Ok(true)
            }
            SettingsDialogMessage::BrowseCache => {
                if let Some(dir) = FileBox::new()
                    .title("Choose Cache Folder")
                    .open_folder(&self.dialog)?
                    .await?
                {
                    self.cache_path_edit
                        .set_text(PathBuf::from(dir).to_string_lossy().as_ref())?;
                }
                Ok(true)
            }
            SettingsDialogMessage::RenderCacheSliderChanged => {
                let pos = self.render_cache_slider.pos()?;
                // Ignore programmatic `Slider::set_pos` notifications emitted
                // on Qt6 / Win32 when `pos` matches what we already synced.
                if pos == self.synced_slider_pos {
                    return Ok(false);
                }
                self.synced_slider_pos = pos;
                let bytes = self
                    .render_cache_stops
                    .get(pos)
                    .copied()
                    .or_else(|| self.render_cache_stops.last().copied())
                    .unwrap_or(self.render_cache_bytes);
                self.render_cache_bytes = bytes;
                self.render_cache_value_label
                    .set_text(format_render_cache_limit(bytes))?;
                Ok(true)
            }
            SettingsDialogMessage::ResetToDefaults => {
                if self.lib_path_edit.text()?.trim().is_empty() {
                    self.lib_path_edit
                        .set_text(self.draft.root.to_string_lossy().as_ref())?;
                }
                let cache_text = self.cache_path_edit.text()?.trim().to_owned();
                let cache_dir = if cache_text.is_empty() {
                    self.cache_path_edit
                        .set_text(self.draft.cache_root.to_string_lossy().as_ref())?;
                    self.draft.cache_root.clone()
                } else {
                    PathBuf::from(cache_text)
                };
                let profile = HardwareProfile::detect(&cache_dir);
                let mut next = self.draft.clone();
                next.apply_hardware_defaults(&profile);
                if self.has_notice {
                    // When opened from a cache-too-small warning, never lower
                    // the render disk cache limit below the initial limit that
                    // triggered the warning.
                    next.render_cache_bytes =
                        next.render_cache_bytes.max(self.initial_render_cache_bytes);
                }
                self.populate_hardware_controls(&next)?;
                let msg = format!(
                    "Applied recommended performance & cache defaults for {} — click Save to apply.",
                    profile.summary()
                );
                self.error_text_len = msg.chars().count();
                self.error_label
                    .set_text_color(Some(ui::ThemePalette::current().system.secondary_text))?;
                self.error_label.set_text(msg)?;
                Ok(true)
            }
            SettingsDialogMessage::Save => match self.collect_draft() {
                Ok(saved) => {
                    self.dialog.hide()?;
                    sender.output(SettingsDialogResult::Saved(Box::new(saved)));
                    Ok(false)
                }
                Err(err) => {
                    self.error_text_len = err.chars().count();
                    self.error_label
                        .set_text_color(Some(ui::ThemePalette::current().error_text()))?;
                    self.error_label.set_text(err)?;
                    Ok(true)
                }
            },
            SettingsDialogMessage::Cancel => {
                self.dialog.hide()?;
                sender.output(SettingsDialogResult::Cancelled);
                Ok(false)
            }
        }
    }

    fn render(&mut self, _sender: &ComponentSender<Self>) -> Result<()> {
        let csize = self.dialog.client_size()?;
        let mut sidebar = layout! {
            Grid::from_str("1*", "1*,auto").unwrap(),
            self.category_list => { column: 0, row: 0, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(0.0, 0.0, 0.0, 8.0) },
            self.search_edit => { column: 0, row: 1, halign: HAlign::Stretch },
        };
        let mut buttons = layout! {
            Grid::from_str("1*,auto,auto", "auto").unwrap(),
            self.cancel_btn => { column: 1, row: 0, width: 88.0, valign: VAlign::Center, margin: ui::margin_ltrb(0.0, 0.0, 8.0, 0.0) },
            self.save_btn => { column: 2, row: 0, width: 88.0, valign: VAlign::Center },
        };
        let avail_w = (csize.width - 28.0).max(200.0);
        let chars_per_line = (avail_w / 7.0).max(20.0);
        // Reserve explicit multi-line height because winio-layout's `"auto"`
        // row does not perform height-for-width re-measurement on wrapped Labels.
        let error_row_spec = if self.error_text_len > 0 {
            let err_lines = ((self.error_text_len as f64) / chars_per_line)
                .ceil()
                .max(1.0);
            let err_h = (err_lines * 20.0 + 8.0).clamp(24.0, 96.0);
            format!("{err_h:.0}")
        } else {
            "auto".to_owned()
        };
        if self.has_notice {
            let lines = ((self.notice_len as f64) / chars_per_line).ceil().max(2.0);
            let notice_row_h = (lines * 21.0 + 28.0).clamp(64.0, 160.0);
            let rows_spec = format!("{notice_row_h:.0},1*,{error_row_spec},auto");
            let mut root = layout! {
                Grid::from_str("180,1*", &rows_spec).unwrap(),
                self.notice_label => { column: 0, row: 0, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 14.0, 14.0, 4.0) },
                sidebar => { column: 0, row: 1, margin: ui::margin_ltrb(14.0, 8.0, 10.0, 8.0) },
                self.scroll => { column: 1, row: 1, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(4.0, 8.0, 14.0, 8.0) },
                self.error_label => { column: 0, row: 2, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 4.0) },
                buttons => { column: 0, row: 3, column_span: 2, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
            };
            root.set_size(csize)?;
        } else {
            let rows_spec = format!("1*,{error_row_spec},auto");
            let mut root = layout! {
                Grid::from_str("180,1*", &rows_spec).unwrap(),
                sidebar => { column: 0, row: 0, margin: ui::margin_ltrb(14.0, 14.0, 10.0, 8.0) },
                self.scroll => { column: 1, row: 0, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(4.0, 14.0, 14.0, 8.0) },
                self.error_label => { column: 0, row: 1, column_span: 2, halign: HAlign::Stretch, valign: VAlign::Stretch, margin: ui::margin_ltrb(14.0, 0.0, 14.0, 4.0) },
                buttons => { column: 0, row: 2, column_span: 2, margin: ui::margin_ltrb(14.0, 4.0, 14.0, 14.0) },
            };
            root.set_size(csize)?;
        }

        // Position visible rows linearly inside the ScrollView.
        let scroll_w = (self.scroll.size()?.width - 24.0).max(240.0);
        let mut y = 8.0;
        let row_h = 30.0;
        let gap = 12.0;

        self.section_heading.set_loc(Point::new(8.0, y))?;
        self.section_heading.set_size(Size::new(scroll_w, 26.0))?;
        y += 34.0;

        let place_browse_row = |y: &mut f64,
                                label: &mut Child<Label>,
                                edit: &mut Child<Edit>,
                                btn: &mut Child<Button>|
         -> Result<()> {
            if !label.is_visible()? {
                return Ok(());
            }
            label.set_loc(Point::new(8.0, *y))?;
            label.set_size(Size::new(scroll_w, 20.0))?;
            *y += 22.0;
            edit.set_loc(Point::new(8.0, *y))?;
            edit.set_size(Size::new((scroll_w - 96.0).max(120.0), row_h))?;
            btn.set_loc(Point::new(scroll_w - 82.0, *y))?;
            btn.set_size(Size::new(84.0, row_h))?;
            *y += row_h + gap;
            Ok(())
        };

        let place_pair = |y: &mut f64,
                          label: &mut Child<Label>,
                          control_loc: &mut dyn FnMut(Point, Size) -> Result<()>|
         -> Result<()> {
            if !label.is_visible()? {
                return Ok(());
            }
            label.set_loc(Point::new(8.0, *y + 4.0))?;
            label.set_size(Size::new(236.0, 22.0))?;
            control_loc(
                Point::new(252.0, *y),
                Size::new((scroll_w - 252.0).max(120.0), row_h),
            )?;
            *y += row_h + gap;
            Ok(())
        };

        place_browse_row(
            &mut y,
            &mut self.lib_label,
            &mut self.lib_path_edit,
            &mut self.lib_browse_btn,
        )?;
        place_browse_row(
            &mut y,
            &mut self.cache_label,
            &mut self.cache_path_edit,
            &mut self.cache_browse_btn,
        )?;
        place_pair(&mut y, &mut self.pair_label, &mut |p, s| {
            self.pair_combo.set_loc(p)?;
            self.pair_combo.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.img_cache_label, &mut |p, s| {
            self.img_cache_edit.set_loc(p)?;
            self.img_cache_edit.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.render_cache_label, &mut |p, s| {
            let value_w = 92.0;
            let gap_x = 8.0;
            let slider_w = (s.width - value_w - gap_x).max(40.0);
            self.render_cache_slider.set_loc(p)?;
            self.render_cache_slider
                .set_size(Size::new(slider_w, s.height))?;
            let value_x = (p.x + s.width - value_w).max(p.x + slider_w + gap_x);
            self.render_cache_value_label
                .set_loc(Point::new(value_x, p.y + 4.0))?;
            self.render_cache_value_label
                .set_size(Size::new(value_w, 22.0))?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.job_par_label, &mut |p, s| {
            self.job_par_edit.set_loc(p)?;
            self.job_par_edit.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.raw_par_label, &mut |p, s| {
            self.raw_par_edit.set_loc(p)?;
            self.raw_par_edit.set_size(s)?;
            Ok(())
        })?;
        if self.hw_defaults_btn.is_visible()? {
            y += 4.0;
            let hint_chars_per_line = (scroll_w / 6.3).max(20.0);
            let hint_lines = (109.0_f64 / hint_chars_per_line).ceil().max(1.0);
            let hint_h = (hint_lines * 20.0 + 8.0).clamp(24.0, 120.0);
            self.hw_defaults_hint.set_loc(Point::new(8.0, y))?;
            self.hw_defaults_hint
                .set_size(Size::new(scroll_w, hint_h))?;
            y += hint_h + 6.0;
            let btn_w = self
                .hw_defaults_btn
                .measure()
                .map(|m| m.preferred.width + 16.0)
                .unwrap_or(310.0)
                .max(300.0)
                .min(scroll_w);
            self.hw_defaults_btn.set_loc(Point::new(8.0, y))?;
            self.hw_defaults_btn.set_size(Size::new(btn_w, row_h))?;
            y += row_h + gap;
        }
        if self.auto_face_check.is_visible()? {
            self.auto_face_check.set_loc(Point::new(8.0, y))?;
            self.auto_face_check.set_size(Size::new(scroll_w, 26.0))?;
            y += 34.0;
        }
        place_pair(&mut y, &mut self.face_workers_label, &mut |p, s| {
            self.face_workers_edit.set_loc(p)?;
            self.face_workers_edit.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.face_mem_label, &mut |p, s| {
            self.face_mem_edit.set_loc(p)?;
            self.face_mem_edit.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.face_cache_label, &mut |p, s| {
            self.face_cache_combo.set_loc(p)?;
            self.face_cache_combo.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.face_gpu_label, &mut |p, s| {
            self.face_gpu_combo.set_loc(p)?;
            self.face_gpu_combo.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.face_sens_label, &mut |p, s| {
            self.face_sens_combo.set_loc(p)?;
            self.face_sens_combo.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.map_perm_label, &mut |p, s| {
            self.map_perm_combo.set_loc(p)?;
            self.map_perm_combo.set_size(s)?;
            Ok(())
        })?;
        place_pair(&mut y, &mut self.map_cache_label, &mut |p, s| {
            self.map_cache_edit.set_loc(p)?;
            self.map_cache_edit.set_size(s)?;
            Ok(())
        })?;
        if self.import_dups_check.is_visible()? {
            self.import_dups_check.set_loc(Point::new(8.0, y))?;
            self.import_dups_check.set_size(Size::new(scroll_w, 26.0))?;
        }
        // Re-measure ScrollView AFTER positioning visible children so Qt's
        // inner QScrollArea viewport expands to fit newly-shown tabs.
        let _ = self.scroll.measure();
        Ok(())
    }
}
