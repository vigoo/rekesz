import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import com.rekesz.proto

ApplicationWindow {
    id: root
    width: 1040
    height: 680
    visible: true
    title: "Rekesz Prototype — Qt 6 + QML (cxx-qt 0.10)"

    property bool mapMode: false
    property bool developed: true
    property bool showDetails: false
    property int photoCount: 60
    property var selectedMap: ({ 0: true, 1: true })
    property int selectedCount: 2
    property int anchorIndex: 0
    property int exportCount: 2

    AppBridge {
        id: bridge
    }

    Timer {
        interval: 120
        repeat: true
        running: bridge.export_running
        onTriggered: bridge.tick_export()
    }

    function isSelected(idx) {
        return !!selectedMap[idx];
    }

    function updateSelection(nextMap) {
        selectedMap = nextMap;
        var count = 0;
        for (var k in nextMap) {
            if (nextMap[k]) count++;
        }
        selectedCount = count;
    }

    function clickPhoto(idx, shiftKey, ctrlKey) {
        var next = {};
        if (shiftKey) {
            var lo = Math.min(anchorIndex, idx);
            var hi = Math.max(anchorIndex, idx);
            for (var i = lo; i <= hi; i++) next[i] = true;
        } else if (ctrlKey) {
            for (var k in selectedMap) if (selectedMap[k]) next[k] = true;
            if (next[idx]) delete next[idx]; else next[idx] = true;
            anchorIndex = idx;
        } else {
            next[idx] = true;
            anchorIndex = idx;
        }
        updateSelection(next);
    }

    function rightClickPhoto(idx, item, mx, my) {
        if (!isSelected(idx)) {
            var next = {};
            next[idx] = true;
            anchorIndex = idx;
            updateSelection(next);
        }
        photoContextMenu.popup(item, mx, my);
    }

    function openExport(count) {
        root.exportCount = Math.max(1, count);
        exportDialog.show();
        exportDialog.raise();
        exportDialog.requestActivate();
    }

    menuBar: MenuBar {
        Menu {
            title: qsTr("&File")
            Action {
                text: qsTr("&Export Selected…")
                shortcut: "Ctrl+Shift+E"
                onTriggered: root.openExport(root.selectedCount)
            }
            Action {
                text: qsTr("Export &All…")
                onTriggered: root.openExport(root.photoCount)
            }
            MenuSeparator {}
            Action {
                text: qsTr("&Quit")
                shortcut: StandardKey.Quit
                onTriggered: Qt.quit()
            }
        }
        Menu {
            title: qsTr("&View")
            Action {
                text: qsTr("&Developed")
                checkable: true
                checked: root.developed
                onTriggered: root.developed = checked
            }
            Action {
                text: qsTr("Activity &Details")
                checkable: true
                checked: root.showDetails
                onTriggered: root.showDetails = checked
            }
        }
    }

    header: ToolBar {
        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 12
            anchors.rightMargin: 12
            spacing: 10

            Label {
                text: "Pictures › 2026 › " + bridge.current_album
                font.bold: true
            }
            Label {
                text: root.photoCount + " photos · " + root.selectedCount + " selected"
                opacity: 0.7
            }

            Item { Layout.fillWidth: true }

            Button {
                text: "Grid"
                highlighted: !root.mapMode
                onClicked: root.mapMode = false
            }
            Button {
                text: "Map"
                highlighted: root.mapMode
                onClicked: root.mapMode = true
            }
            CheckBox {
                text: "Developed"
                checked: root.developed
                onToggled: root.developed = checked
            }
            Button {
                text: "Export…"
                highlighted: true
                onClicked: root.openExport(root.selectedCount)
            }
        }
    }

    ListModel {
        id: albumModel
        ListElement { name: "▸ 2025"; depth: 0; count: 18 }
        ListElement { name: "▾ 2026"; depth: 0; count: 60 }
        ListElement { name: "Visegrád"; depth: 1; count: 60 }
        ListElement { name: "Alpok túra"; depth: 1; count: 42 }
        ListElement { name: "Ázsia 2026"; depth: 1; count: 95 }
    }

    SplitView {
        anchors.fill: parent
        orientation: Qt.Horizontal

        // Left album tree sidebar
        ListView {
            id: albumList
            SplitView.preferredWidth: 220
            SplitView.minimumWidth: 160
            model: albumModel
            currentIndex: 2
            clip: true
            ScrollBar.vertical: ScrollBar {}

            delegate: ItemDelegate {
                width: albumList.width
                highlighted: ListView.isCurrentItem
                contentItem: RowLayout {
                    Item { width: depth * 14 }
                    Label {
                        text: name
                        Layout.fillWidth: true
                        elide: Text.ElideRight
                    }
                    Label {
                        text: count
                        opacity: 0.65
                        font.pixelSize: 11
                    }
                }
                onClicked: {
                    albumList.currentIndex = index;
                    bridge.current_album = name;
                }
            }
        }

        // Main photo grid / map workspace
        Rectangle {
            SplitView.fillWidth: true
            color: "#0b0d10"
            clip: true

            // Grid background right-click handler
            MouseArea {
                anchors.fill: parent
                visible: !root.mapMode
                acceptedButtons: Qt.RightButton
                onClicked: function(mouse) {
                    bgContextMenu.popup(this, mouse.x, mouse.y);
                }
            }

            GridView {
                id: photoGrid
                anchors.fill: parent
                anchors.margins: 10
                visible: !root.mapMode
                cellWidth: 196
                cellHeight: 194
                model: root.photoCount
                clip: true
                ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }

                delegate: Item {
                    id: tileRoot
                    width: 184
                    height: 182
                    property bool sel: root.isSelected(index)

                    Rectangle {
                        anchors.fill: parent
                        radius: 6
                        color: tileRoot.sel ? "#243045" : "#171b22"
                        border.width: tileRoot.sel ? 2 : 1
                        border.color: tileRoot.sel ? "#4f7cd9" : "#2c3340"

                        ColumnLayout {
                            anchors.fill: parent
                            anchors.margins: 8
                            spacing: 6

                            Rectangle {
                                Layout.fillWidth: true
                                Layout.fillHeight: true
                                radius: 4
                                gradient: Gradient {
                                    GradientStop { position: 0.0; color: Qt.hsla(((index * 37) % 360) / 360.0, 0.55, 0.36, 1.0) }
                                    GradientStop { position: 1.0; color: Qt.hsla((((index * 37) + 90) % 360) / 360.0, 0.45, 0.22, 1.0) }
                                }
                            }

                            RowLayout {
                                Layout.fillWidth: true
                                Label {
                                    text: "IMG_" + (1400 + index) + ".CR3"
                                    color: "#cdd3dc"
                                    font.pixelSize: 11
                                    elide: Text.ElideRight
                                    Layout.fillWidth: true
                                }
                                Rectangle {
                                    visible: root.developed && (index % 3 === 0)
                                    width: 18
                                    height: 16
                                    radius: 3
                                    color: "#2c4a7c"
                                    Label {
                                        anchors.centerIn: parent
                                        text: "D"
                                        color: "#eef2f8"
                                        font.pixelSize: 10
                                    }
                                }
                            }
                        }

                        MouseArea {
                            anchors.fill: parent
                            acceptedButtons: Qt.LeftButton | Qt.RightButton
                            cursorShape: Qt.PointingHandCursor
                            onClicked: function(mouse) {
                                if (mouse.button === Qt.RightButton) {
                                    root.rightClickPhoto(index, tileRoot, mouse.x, mouse.y);
                                } else {
                                    root.clickPhoto(
                                        index,
                                        (mouse.modifiers & Qt.ShiftModifier) !== 0,
                                        (mouse.modifiers & (Qt.ControlModifier | Qt.MetaModifier)) !== 0
                                    );
                                }
                            }
                        }
                    }
                }
            }

            // Placeholder Map view
            Canvas {
                anchors.fill: parent
                visible: root.mapMode
                onPaint: {
                    var ctx = getContext("2d");
                    ctx.fillStyle = "#162230";
                    ctx.fillRect(0, 0, width, height);
                    ctx.strokeStyle = "#2e3e52";
                    for (var x = 0; x < width; x += 40) {
                        ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, height); ctx.stroke();
                    }
                    for (var y = 0; y < height; y += 40) {
                        ctx.beginPath(); ctx.moveTo(0, y); ctx.lineTo(width, y); ctx.stroke();
                    }
                    ctx.fillStyle = "#366c48";
                    ctx.beginPath();
                    ctx.arc(width / 2, height / 2, 90, 0, Math.PI * 2);
                    ctx.fill();
                }
            }
        }
    }

    Menu {
        id: photoContextMenu
        MenuItem {
            text: root.selectedCount === 1
                ? "Export photo…"
                : "Export " + root.selectedCount + " selected photos…"
            onTriggered: root.openExport(root.selectedCount)
        }
        MenuSeparator {}
        MenuItem {
            text: "Copy Absolute Path"
            onTriggered: bridge.set_status("Copied path to clipboard")
        }
    }

    Menu {
        id: bgContextMenu
        MenuItem {
            text: "Export all " + root.photoCount + " photos…"
            onTriggered: root.openExport(root.photoCount)
        }
    }

    // Real OS modal dialog window (native macOS/Windows/KDE dialog chrome
    // rather than an in-window QML Overlay popup).
    Window {
        id: exportDialog
        title: "Export " + root.exportCount + " photos (Qt 6)"
        flags: Qt.Dialog
        modality: Qt.WindowModal
        transientParent: root
        color: root.palette.window
        width: 520
        height: 360
        minimumWidth: 460
        minimumHeight: 330
        visible: false

        Shortcut {
            sequence: StandardKey.Cancel
            onActivated: exportDialog.close()
        }

        ColumnLayout {
            anchors.fill: parent
            anchors.margins: 18
            spacing: 12

            Label {
                text: "Native modal Qt dialog window — try double-click, drag-select, Ctrl/Cmd+A/C/V, and Tab."
                wrapMode: Text.WordWrap
                opacity: 0.75
                Layout.fillWidth: true
            }

            GridLayout {
                columns: 2
                columnSpacing: 12
                rowSpacing: 10
                Layout.fillWidth: true

                Label { text: "Destination:" }
                TextField {
                    id: destField
                    text: "/home/user/Pictures/Rekesz Exports"
                    selectByMouse: true
                    Layout.fillWidth: true
                }

                Label { text: "Filename prefix:" }
                TextField {
                    id: prefixField
                    text: "visegrad"
                    selectByMouse: true
                    Layout.fillWidth: true
                }

                Label { text: "Format:" }
                ComboBox {
                    id: formatCombo
                    model: ["JPEG", "PNG", "WebP", "TIFF"]
                    Layout.fillWidth: true
                }

                Label { text: "JPEG Quality:" }
                RowLayout {
                    Layout.fillWidth: true
                    Slider {
                        id: qualitySlider
                        from: 1
                        to: 100
                        stepSize: 1
                        value: 90
                        Layout.fillWidth: true
                    }
                    Label {
                        text: Math.round(qualitySlider.value) + "%"
                        Layout.preferredWidth: 40
                    }
                }
            }

            CheckBox {
                id: applyDevCheck
                text: "Apply develop edits"
                checked: true
            }
            CheckBox {
                id: resizeCheck
                text: "Resize to 2048 px long edge"
                checked: false
            }

            Item { Layout.fillHeight: true }

            DialogButtonBox {
                Layout.fillWidth: true
                standardButtons: DialogButtonBox.Cancel | DialogButtonBox.Ok
                onAccepted: {
                    exportDialog.close();
                    bridge.begin_export(
                        root.exportCount,
                        destField.text,
                        formatCombo.currentText,
                        Math.round(qualitySlider.value)
                    );
                }
                onRejected: exportDialog.close()
            }
        }
    }

    Popup {
        visible: root.showDetails
        x: root.width - width - 16
        y: root.height - height - 42
        width: 360
        padding: 12
        ColumnLayout {
            anchors.fill: parent
            Label { text: "Activity Details"; font.bold: true }
            Label {
                text: bridge.status_text
                wrapMode: Text.WordWrap
                Layout.fillWidth: true
            }
        }
    }

    footer: ToolBar {
        RowLayout {
            anchors.fill: parent
            anchors.leftMargin: 12
            anchors.rightMargin: 12
            spacing: 10

            Label {
                text: bridge.status_text
                elide: Text.ElideRight
                Layout.fillWidth: true
            }
            ProgressBar {
                visible: bridge.export_running
                from: 0
                to: Math.max(1, bridge.export_total)
                value: bridge.export_done
                Layout.preferredWidth: 130
            }
            ToolButton {
                text: root.showDetails ? "details ▾" : "details ▴"
                onClicked: root.showDetails = !root.showDetails
            }
        }
    }
}
