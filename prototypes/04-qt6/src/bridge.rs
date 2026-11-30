//! Rust QObject bridge exposed to QML via `cxx-qt` 0.10.

use core::pin::Pin;
use cxx_qt::CxxQtType;
use cxx_qt_lib::QString;

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(QString, current_album)]
        #[qproperty(QString, status_text)]
        #[qproperty(i32, export_done)]
        #[qproperty(i32, export_total)]
        #[qproperty(bool, export_running)]
        type AppBridge = super::AppBridgeRust;

        #[qinvokable]
        fn begin_export(
            self: Pin<&mut AppBridge>,
            count: i32,
            dest: &QString,
            format: &QString,
            quality: i32,
        );

        #[qinvokable]
        fn tick_export(self: Pin<&mut AppBridge>);

        #[qinvokable]
        fn set_status(self: Pin<&mut AppBridge>, text: &QString);
    }
}

pub struct AppBridgeRust {
    current_album: QString,
    status_text: QString,
    export_done: i32,
    export_total: i32,
    export_running: bool,
    last_dest: String,
    last_format: String,
    last_quality: i32,
}

impl Default for AppBridgeRust {
    fn default() -> Self {
        Self {
            current_album: QString::from("Visegrád"),
            status_text: QString::from(
                "Qt 6 + QML (cxx-qt 0.10) · Right-click tiles or background to export",
            ),
            export_done: 0,
            export_total: 0,
            export_running: false,
            last_dest: String::new(),
            last_format: "JPEG".to_owned(),
            last_quality: 90,
        }
    }
}

impl qobject::AppBridge {
    pub fn begin_export(
        mut self: Pin<&mut Self>,
        count: i32,
        dest: &QString,
        format: &QString,
        quality: i32,
    ) {
        let total = count.max(1);
        {
            let mut rust = self.as_mut().rust_mut();
            rust.last_dest = dest.to_string();
            rust.last_format = format.to_string();
            rust.last_quality = quality;
        }
        self.as_mut().set_export_total(total);
        self.as_mut().set_export_done(0);
        self.as_mut().set_export_running(true);
        self.as_mut()
            .set_status_text(QString::from(&format!("Exporting… 0/{total} photos")));
    }

    pub fn tick_export(mut self: Pin<&mut Self>) {
        if !*self.export_running() {
            return;
        }
        let next = *self.export_done() + 1;
        let total = (*self.export_total()).max(1);
        self.as_mut().set_export_done(next);
        if next >= total {
            self.as_mut().set_export_running(false);
            let msg = {
                let r = self.rust();
                format!(
                    "Exported {total} photos to {} ({} {}%)",
                    r.last_dest, r.last_format, r.last_quality
                )
            };
            self.as_mut().set_status_text(QString::from(&msg));
        } else {
            self.as_mut()
                .set_status_text(QString::from(&format!("Exporting… {next}/{total} photos")));
        }
    }

    pub fn set_status(self: Pin<&mut Self>, text: &QString) {
        self.set_status_text(text.clone());
    }
}
