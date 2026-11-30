//! Prototype 5: Official Qt Bridge for Rust (`qtbridge 0.4.1`) + Qt 6 Quick / QML.
//!
//! Notice how much cleaner this is than `04-qt6` (`cxx-qt`):
//! - No `build.rs` needed
//! - No `Pin<&mut Self>`, no `QString`, no `#[cxx_qt::bridge]` module
//! - Plain Rust `String`, `i32`, `bool`, and `&mut self` methods exposed as a QML Singleton

use qtbridge::{QApp, qobject};

pub struct AppBridge {
    current_album: String,
    export_running: bool,
    export_done: i32,
    export_total: i32,
    status_text: String,
    last_dest: String,
    last_format: String,
}

impl Default for AppBridge {
    fn default() -> Self {
        Self {
            current_album: "Visegrád".to_owned(),
            export_running: false,
            export_done: 0,
            export_total: 0,
            status_text: "Ready · 60 photos · 2 selected".to_owned(),
            last_dest: String::new(),
            last_format: "JPEG".to_owned(),
        }
    }
}

#[qobject(Singleton)]
impl AppBridge {
    qproperty!("current_album", Member = current_album, Notify = current_album_changed);
    qproperty!("export_running", Member = export_running, Notify = export_running_changed);
    qproperty!("export_done", Member = export_done, Notify = export_done_changed);
    qproperty!("export_total", Member = export_total, Notify = export_total_changed);
    qproperty!("status_text", Member = status_text, Notify = status_text_changed);

    #[qsignal]
    fn current_album_changed(&mut self);

    #[qsignal]
    fn export_running_changed(&mut self);

    #[qsignal]
    fn export_done_changed(&mut self);

    #[qsignal]
    fn export_total_changed(&mut self);

    #[qsignal]
    fn status_text_changed(&mut self);

    #[qslot]
    fn begin_export(&mut self, count: i32, dest: String, format: String, quality: i32) {
        let total = count.max(1);
        self.last_dest = dest.clone();
        self.last_format = format.clone();
        self.export_done = 0;
        self.export_total = total;
        self.export_running = true;
        self.status_text = format!("Exporting 0/{total} ({format} {quality}%) → {dest}");
        self.export_done_changed();
        self.export_total_changed();
        self.export_running_changed();
        self.status_text_changed();
    }

    #[qslot]
    fn tick_export(&mut self) {
        if !self.export_running {
            return;
        }
        let next = self.export_done + 1;
        let total = self.export_total.max(1);
        self.export_done = next;
        self.export_done_changed();

        if next >= total {
            self.export_running = false;
            self.status_text = format!(
                "Exported {total} photos to {} ({})",
                self.last_dest, self.last_format
            );
            self.export_running_changed();
            self.status_text_changed();
        } else {
            self.status_text = format!("Exporting {next}/{total}…");
            self.status_text_changed();
        }
    }

    #[qslot]
    fn set_status(&mut self, text: String) {
        self.status_text = text;
        self.status_text_changed();
    }
}

fn main() {
    QApp::new()
        .register::<AppBridge>()
        .load_qml(include_bytes!("../qml/Main.qml"))
        .run();
}
