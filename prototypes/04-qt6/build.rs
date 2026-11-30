use cxx_qt_build::{CxxQtBuilder, QmlModule};

fn main() {
    CxxQtBuilder::new_qml_module(
        QmlModule::new("com.rekesz.proto").qml_file("qml/Main.qml"),
    )
    .file("src/bridge.rs")
    .build();
}
