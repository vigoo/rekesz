//! Apple File Conduit (AFC) support for iPhone and iPad devices over USB.
//!
//! Detection and file access come from `libimobiledevice` (`usbmuxd` +
//! `com.apple.afc`) on Linux and macOS; Windows reaches iOS devices through
//! the WPD stack. Both are hidden behind [`backend`].

use std::sync::Arc;

use super::{SourceBacking, SourceCapacity, SourceEntry, SourceId, SourceKind};

/// Identifies one object (file or directory) on an iOS device accessed over
/// AFC. `path` is an absolute AFC path (for example `/DCIM` or
/// `/DCIM/100APPLE/IMG_0001.HEIC`).
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct AfcObjectRef {
    pub device_id: Arc<str>,
    pub path: Arc<str>,
}

/// Static description of a connected iOS device. `id` (`afc:<udid>`) stays
/// stable across source-list refreshes and replugs.
#[derive(Clone, Debug)]
pub(crate) struct DeviceInfo {
    pub id: Arc<str>,
    pub vendor: String,
    pub model: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub(crate) struct DetectedDevice {
    pub info: DeviceInfo,
    pub root_path: Arc<str>,
    pub total: Option<u64>,
    pub available: Option<u64>,
}

#[cfg(all(unix, feature = "afc"))]
pub(crate) mod libimobiledevice_backend;
#[cfg(all(unix, feature = "afc"))]
pub(crate) use libimobiledevice_backend as backend;

#[cfg(not(all(unix, feature = "afc")))]
pub(crate) mod backend {
    use super::DetectedDevice;
    use crate::sources::SourceAccess;
    use std::sync::Arc;

    pub(crate) fn detect_devices() -> Vec<DetectedDevice> {
        Vec::new()
    }

    pub(crate) fn source_for(_device_id: &Arc<str>) -> Option<Arc<dyn SourceAccess>> {
        None
    }
}

/// Join a child name onto an AFC directory path.
#[cfg(all(unix, feature = "afc"))]
pub(crate) fn child_path(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
}

/// Extract the device UDID from an `afc:<udid>` device id.
#[cfg(all(unix, feature = "afc"))]
pub(crate) fn udid_of_device_id(id: &str) -> Option<&str> {
    let udid = id.strip_prefix("afc:")?;
    if udid.is_empty() { None } else { Some(udid) }
}

pub struct DeviceProvider;

impl DeviceProvider {
    /// One entry per connected iOS device, labeled by its user-chosen device
    /// name (falling back to the hardware model).
    pub fn collect(&self) -> Vec<SourceEntry> {
        backend::detect_devices()
            .into_iter()
            .map(device_entry)
            .collect()
    }

    /// The reader for a detected iOS device's contents.
    pub fn access_for(
        &self,
        device_id: &Arc<str>,
    ) -> Option<Arc<dyn crate::sources::SourceAccess>> {
        backend::source_for(device_id)
    }
}

fn device_entry(device: DetectedDevice) -> SourceEntry {
    let label = if !device.info.name.trim().is_empty() {
        device.info.name.clone()
    } else if !device.info.model.trim().is_empty() {
        device.info.model.clone()
    } else {
        "iOS Device".to_owned()
    };
    SourceEntry {
        id: SourceId::new(format!("device:{}", device.info.id)),
        label,
        kind: SourceKind::Device {
            vendor: device.info.vendor,
            model: device.info.model,
        },
        backing: SourceBacking::Afc(AfcObjectRef {
            device_id: device.info.id,
            path: device.root_path,
        }),
        capacity: match (device.total, device.available) {
            (Some(total), Some(available)) if total > 0 => {
                Some(SourceCapacity { total, available })
            }
            _ => None,
        },
    }
}
