//! `libimobiledevice`-backed Apple File Conduit (AFC) access (Linux/macOS).
//!
//! Connects to USB-attached iPhones and iPads via `usbmuxd` and the
//! `com.apple.afc` service. Sessions are cached per UDID and serialized under
//! `DEVICE_LOCK` so directory listings and file streams reuse the open AFC
//! socket, while source-list polling uses `try_lock` and never blocks an
//! active transfer.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_int};
use std::io::{self, Write};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::sources::{SourceAccess, SourceBacking, SourceDirEntry};

use super::{AfcObjectRef, DetectedDevice, DeviceInfo, child_path, udid_of_device_id};

/// How long detection results are reused across source-list polls.
const DETECTION_CACHE: Duration = Duration::from_secs(10);

/// Chunk size for streaming reads over AFC.
const READ_CHUNK: usize = 1024 * 1024;

/// Preferred media root on iOS devices. Starting at `/DCIM` avoids walking
/// `/PhotoData` (iOS internal thumbnail/mutation caches) and `/iTunes_Control`.
const DCIM_ROOT: &str = "/DCIM";

/// Label sent to `lockdownd` when starting the AFC service.
const CLIENT_LABEL: &CStr = c"rekesz";

/// Serializes AFC operations across the process. Detection uses `try_lock`
/// so periodic source-list polling never stalls behind a running transfer.
static DEVICE_LOCK: Mutex<()> = Mutex::new(());

mod ffi {
    use std::ffi::{c_char, c_int};

    #[repr(C)]
    pub struct IdevicePrivate {
        _private: [u8; 0],
    }
    pub type IdeviceHandle = *mut IdevicePrivate;

    #[repr(C)]
    pub struct LockdowndClientPrivate {
        _private: [u8; 0],
    }
    pub type LockdowndClient = *mut LockdowndClientPrivate;

    #[repr(C)]
    pub struct AfcClientPrivate {
        _private: [u8; 0],
    }
    pub type AfcClient = *mut AfcClientPrivate;

    pub type IdeviceError = c_int;
    pub type LockdowndError = c_int;
    pub type AfcError = c_int;
    pub type AfcFileMode = c_int;

    pub const IDEVICE_E_SUCCESS: IdeviceError = 0;

    pub const LOCKDOWN_E_SUCCESS: LockdowndError = 0;
    pub const LOCKDOWN_E_PASSWORD_PROTECTED: LockdowndError = -17;
    pub const LOCKDOWN_E_USER_DENIED_PAIRING: LockdowndError = -18;
    pub const LOCKDOWN_E_PAIRING_DIALOG_RESPONSE_PENDING: LockdowndError = -19;

    pub const AFC_E_SUCCESS: AfcError = 0;
    pub const AFC_E_OBJECT_NOT_FOUND: AfcError = 8;
    pub const AFC_E_OBJECT_IS_DIR: AfcError = 9;
    pub const AFC_E_PERM_DENIED: AfcError = 10;
    pub const AFC_E_SERVICE_NOT_CONNECTED: AfcError = 11;
    pub const AFC_E_OP_TIMEOUT: AfcError = 12;
    pub const AFC_E_END_OF_DATA: AfcError = 14;
    pub const AFC_E_IO_ERROR: AfcError = 20;
    pub const AFC_E_MUX_ERROR: AfcError = 30;

    pub const AFC_FOPEN_RDONLY: AfcFileMode = 1;

    unsafe extern "C" {
        pub fn idevice_get_device_list(
            devices: *mut *mut *mut c_char,
            count: *mut c_int,
        ) -> IdeviceError;
        pub fn idevice_device_list_free(devices: *mut *mut c_char) -> IdeviceError;
        pub fn idevice_new(device: *mut IdeviceHandle, udid: *const c_char) -> IdeviceError;
        pub fn idevice_free(device: IdeviceHandle) -> IdeviceError;

        pub fn lockdownd_client_new_with_handshake(
            device: IdeviceHandle,
            client: *mut LockdowndClient,
            label: *const c_char,
        ) -> LockdowndError;
        pub fn lockdownd_client_free(client: LockdowndClient) -> LockdowndError;
        pub fn lockdownd_get_device_name(
            client: LockdowndClient,
            device_name: *mut *mut c_char,
        ) -> LockdowndError;

        pub fn afc_client_start_service(
            device: IdeviceHandle,
            client: *mut AfcClient,
            label: *const c_char,
        ) -> AfcError;
        pub fn afc_client_free(client: AfcClient) -> AfcError;
        pub fn afc_get_device_info(
            client: AfcClient,
            device_information: *mut *mut *mut c_char,
        ) -> AfcError;
        pub fn afc_read_directory(
            client: AfcClient,
            path: *const c_char,
            directory_information: *mut *mut *mut c_char,
        ) -> AfcError;
        pub fn afc_get_file_info(
            client: AfcClient,
            path: *const c_char,
            file_information: *mut *mut *mut c_char,
        ) -> AfcError;
        pub fn afc_file_open(
            client: AfcClient,
            filename: *const c_char,
            file_mode: AfcFileMode,
            handle: *mut u64,
        ) -> AfcError;
        pub fn afc_file_read(
            client: AfcClient,
            handle: u64,
            data: *mut c_char,
            length: u32,
            bytes_read: *mut u32,
        ) -> AfcError;
        pub fn afc_file_close(client: AfcClient, handle: u64) -> AfcError;
        pub fn afc_dictionary_free(dictionary: *mut *mut c_char) -> AfcError;
    }
}

struct DeviceHandle(ffi::IdeviceHandle);

impl DeviceHandle {
    fn open(udid: &str) -> Result<Self, ffi::IdeviceError> {
        let c_udid = CString::new(udid).map_err(|_| -1)?;
        let mut handle: ffi::IdeviceHandle = ptr::null_mut();
        let err = unsafe { ffi::idevice_new(&mut handle, c_udid.as_ptr()) };
        if err == ffi::IDEVICE_E_SUCCESS && !handle.is_null() {
            Ok(Self(handle))
        } else {
            Err(err)
        }
    }
}

impl Drop for DeviceHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::idevice_free(self.0);
            }
        }
    }
}

struct LockdownHandle(ffi::LockdowndClient);

impl LockdownHandle {
    fn open(device: &DeviceHandle) -> Result<Self, ffi::LockdowndError> {
        let mut client: ffi::LockdowndClient = ptr::null_mut();
        let err = unsafe {
            ffi::lockdownd_client_new_with_handshake(device.0, &mut client, CLIENT_LABEL.as_ptr())
        };
        if err == ffi::LOCKDOWN_E_SUCCESS && !client.is_null() {
            Ok(Self(client))
        } else {
            Err(err)
        }
    }

    fn device_name(&self) -> Option<String> {
        let mut raw: *mut c_char = ptr::null_mut();
        let err = unsafe { ffi::lockdownd_get_device_name(self.0, &mut raw) };
        if err != ffi::LOCKDOWN_E_SUCCESS || raw.is_null() {
            return None;
        }
        let name = unsafe { CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        unsafe { libc::free(raw.cast()) };
        Some(name)
    }
}

impl Drop for LockdownHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::lockdownd_client_free(self.0);
            }
        }
    }
}

struct AfcHandle(ffi::AfcClient);

impl AfcHandle {
    fn start(device: &DeviceHandle) -> Result<Self, ffi::AfcError> {
        let mut client: ffi::AfcClient = ptr::null_mut();
        let err =
            unsafe { ffi::afc_client_start_service(device.0, &mut client, CLIENT_LABEL.as_ptr()) };
        if err == ffi::AFC_E_SUCCESS && !client.is_null() {
            Ok(Self(client))
        } else {
            Err(err)
        }
    }

    fn device_info(&self) -> Result<AfcDeviceInfo, ffi::AfcError> {
        let mut raw: *mut *mut c_char = ptr::null_mut();
        let err = unsafe { ffi::afc_get_device_info(self.0, &mut raw) };
        if err != ffi::AFC_E_SUCCESS {
            return Err(err);
        }
        let dict = AfcStringList(raw);
        Ok(parse_device_info(&dict.as_kv_pairs()))
    }

    fn file_info(&self, path: &str) -> Result<Option<AfcFileInfo>, ffi::AfcError> {
        let c_path = CString::new(path).map_err(|_| 7)?;
        let mut raw: *mut *mut c_char = ptr::null_mut();
        let err = unsafe { ffi::afc_get_file_info(self.0, c_path.as_ptr(), &mut raw) };
        if err != ffi::AFC_E_SUCCESS {
            return Err(err);
        }
        let dict = AfcStringList(raw);
        Ok(parse_file_info(&dict.as_kv_pairs()))
    }

    fn read_directory(&self, path: &str) -> Result<Vec<String>, ffi::AfcError> {
        let c_path = CString::new(path).map_err(|_| 7)?;
        let mut raw: *mut *mut c_char = ptr::null_mut();
        let err = unsafe { ffi::afc_read_directory(self.0, c_path.as_ptr(), &mut raw) };
        if err != ffi::AFC_E_SUCCESS {
            return Err(err);
        }
        let list = AfcStringList(raw);
        Ok(list.into_strings())
    }

    fn open_file_ro(&self, path: &str) -> Result<AfcOpenFile<'_>, ffi::AfcError> {
        let c_path = CString::new(path).map_err(|_| 7)?;
        let mut handle: u64 = 0;
        let err = unsafe {
            ffi::afc_file_open(self.0, c_path.as_ptr(), ffi::AFC_FOPEN_RDONLY, &mut handle)
        };
        if err != ffi::AFC_E_SUCCESS {
            return Err(err);
        }
        Ok(AfcOpenFile {
            client: self.0,
            handle,
            _lifetime: std::marker::PhantomData,
        })
    }
}

impl Drop for AfcHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::afc_client_free(self.0);
            }
        }
    }
}

struct AfcOpenFile<'a> {
    client: ffi::AfcClient,
    handle: u64,
    _lifetime: std::marker::PhantomData<&'a AfcHandle>,
}

impl AfcOpenFile<'_> {
    fn read(&self, buf: &mut [u8]) -> Result<usize, ffi::AfcError> {
        let mut bytes_read: u32 = 0;
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let err = unsafe {
            ffi::afc_file_read(
                self.client,
                self.handle,
                buf.as_mut_ptr().cast::<c_char>(),
                len,
                &mut bytes_read,
            )
        };
        if err == ffi::AFC_E_SUCCESS {
            Ok((bytes_read as usize).min(buf.len()))
        } else if err == ffi::AFC_E_END_OF_DATA {
            Ok(0)
        } else {
            Err(err)
        }
    }
}

impl Drop for AfcOpenFile<'_> {
    fn drop(&mut self) {
        unsafe {
            ffi::afc_file_close(self.client, self.handle);
        }
    }
}

struct AfcStringList(*mut *mut c_char);

impl AfcStringList {
    fn into_strings(self) -> Vec<String> {
        let mut result = Vec::new();
        if self.0.is_null() {
            return result;
        }
        let mut idx = 0;
        loop {
            let ptr = unsafe { *self.0.add(idx) };
            if ptr.is_null() {
                break;
            }
            let s = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            if s.is_empty() {
                break;
            }
            result.push(s);
            idx += 1;
        }
        result
    }

    fn as_kv_pairs(&self) -> Vec<(String, String)> {
        let mut result = Vec::new();
        if self.0.is_null() {
            return result;
        }
        let mut idx = 0;
        loop {
            let key_ptr = unsafe { *self.0.add(idx) };
            if key_ptr.is_null() {
                break;
            }
            let key = unsafe { CStr::from_ptr(key_ptr) }
                .to_string_lossy()
                .into_owned();
            if key.is_empty() {
                break;
            }
            let val_ptr = unsafe { *self.0.add(idx + 1) };
            if val_ptr.is_null() {
                break;
            }
            let val = unsafe { CStr::from_ptr(val_ptr) }
                .to_string_lossy()
                .into_owned();
            result.push((key, val));
            idx += 2;
        }
        result
    }
}

impl Drop for AfcStringList {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::afc_dictionary_free(self.0);
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AfcDeviceInfo {
    pub model: Option<String>,
    pub total: Option<u64>,
    pub available: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AfcFileInfo {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

pub(crate) fn parse_device_info(pairs: &[(String, String)]) -> AfcDeviceInfo {
    let mut info = AfcDeviceInfo::default();
    for (key, value) in pairs {
        match key.as_str() {
            "Model" if !value.trim().is_empty() => info.model = Some(value.clone()),
            "FSTotalBytes" => info.total = value.parse().ok(),
            "FSFreeBytes" => info.available = value.parse().ok(),
            _ => {}
        }
    }
    info
}

pub(crate) fn parse_file_info(pairs: &[(String, String)]) -> Option<AfcFileInfo> {
    let mut is_dir = None;
    let mut size = 0_u64;
    let mut modified = None;
    for (key, value) in pairs {
        match key.as_str() {
            "st_ifmt" => match value.as_str() {
                "S_IFDIR" => is_dir = Some(true),
                "S_IFREG" => is_dir = Some(false),
                _ => return None,
            },
            "st_size" => {
                size = value.parse().unwrap_or(0);
            }
            "st_mtime" => {
                if let Ok(nanos) = value.parse::<u64>() {
                    modified = UNIX_EPOCH.checked_add(Duration::from_nanos(nanos));
                }
            }
            _ => {}
        }
    }
    let is_dir = is_dir?;
    Some(AfcFileInfo {
        is_dir,
        size: if is_dir { 0 } else { size },
        modified,
    })
}

/// Enumerate USB-attached iOS device UDIDs via `usbmuxd`.
fn list_usb_udids() -> Vec<String> {
    struct DeviceListGuard(*mut *mut c_char);
    impl Drop for DeviceListGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    ffi::idevice_device_list_free(self.0);
                }
            }
        }
    }

    let mut raw_list: *mut *mut c_char = ptr::null_mut();
    let mut count: c_int = 0;
    let err = unsafe { ffi::idevice_get_device_list(&mut raw_list, &mut count) };
    let _guard = DeviceListGuard(raw_list);
    if err != ffi::IDEVICE_E_SUCCESS || count <= 0 || raw_list.is_null() {
        return Vec::new();
    }
    let mut udids = Vec::with_capacity(count as usize);
    for i in 0..(count as usize) {
        let ptr = unsafe { *raw_list.add(i) };
        if !ptr.is_null() {
            let udid = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            if !udid.is_empty() && !udids.contains(&udid) {
                udids.push(udid);
            }
        }
    }
    udids
}

/// An open AFC session for a single USB-connected iOS device. Raw libimobiledevice
/// handles are only ever touched while `DEVICE_LOCK` is held.
struct CachedSession {
    // Field order matters: `afc` must drop before `_device`.
    afc: AfcHandle,
    _device: DeviceHandle,
    name: String,
    model: String,
    root_path: Arc<str>,
    total: Option<u64>,
    available: Option<u64>,
}

// SAFETY: `CachedSession` is stored behind `SESSIONS: Mutex<_>` and only ever
// accessed while `DEVICE_LOCK` is held, serializing all C calls process-wide.
unsafe impl Send for CachedSession {}

static SESSIONS: LazyLock<Mutex<HashMap<Arc<str>, CachedSession>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn open_session(udid: &str) -> Result<CachedSession, String> {
    let device = DeviceHandle::open(udid)
        .map_err(|err| format!("cannot open device {udid} (idevice error {err})"))?;
    let name = match LockdownHandle::open(&device) {
        Ok(lockdown) => lockdown.device_name().unwrap_or_default(),
        Err(
            ffi::LOCKDOWN_E_PASSWORD_PROTECTED
            | ffi::LOCKDOWN_E_PAIRING_DIALOG_RESPONSE_PENDING
            | ffi::LOCKDOWN_E_USER_DENIED_PAIRING,
        ) => {
            return Err(format!(
                "device {udid} is locked or untrusted; unlock iPhone and tap Trust"
            ));
        }
        Err(_) => String::new(),
    };
    let afc = AfcHandle::start(&device)
        .map_err(|err| format!("cannot start AFC service on {udid}: {}", afc_error_str(err)))?;
    let info = afc.device_info().unwrap_or_default();
    let root_path: Arc<str> = match afc.file_info(DCIM_ROOT) {
        Ok(Some(meta)) if meta.is_dir => Arc::from(DCIM_ROOT),
        _ => Arc::from("/"),
    };
    Ok(CachedSession {
        afc,
        _device: device,
        name,
        model: info.model.unwrap_or_else(|| "iPhone".to_owned()),
        root_path,
        total: info.total,
        available: info.available,
    })
}

pub(crate) fn detect_devices() -> Vec<DetectedDevice> {
    static CACHE: Mutex<Option<(Instant, Vec<DetectedDevice>)>> = Mutex::new(None);
    let previous = {
        let cache = CACHE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((at, devices)) = cache.as_ref()
            && at.elapsed() < DETECTION_CACHE
        {
            return devices.clone();
        }
        cache
            .as_ref()
            .map(|(_, devices)| devices.clone())
            .unwrap_or_default()
    };
    let Ok(_lock) = DEVICE_LOCK.try_lock() else {
        return previous;
    };
    let devices = detect_devices_uncached();
    if let Ok(mut cache) = CACHE.lock() {
        if devices.is_empty() {
            *cache = None;
        } else {
            *cache = Some((Instant::now(), devices.clone()));
        }
    }
    devices
}

fn detect_devices_uncached() -> Vec<DetectedDevice> {
    let udids = list_usb_udids();
    let attached_ids: HashSet<Arc<str>> = udids
        .iter()
        .map(|udid| Arc::from(format!("afc:{udid}")))
        .collect();

    let mut sessions = SESSIONS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    // Evict disconnected devices.
    sessions.retain(|id, _| attached_ids.contains(id));

    // Keepalive + capacity refresh for open sessions; evict broken sessions
    // so the loop below can attempt a fresh open.
    let mut broken = Vec::new();
    for (id, session) in sessions.iter_mut() {
        match session.afc.device_info() {
            Ok(info) => {
                session.total = info.total;
                session.available = info.available;
                if let Some(model) = info.model {
                    session.model = model;
                }
            }
            Err(_) => {
                broken.push(Arc::clone(id));
            }
        }
    }
    for id in broken {
        sessions.remove(&id);
    }

    // Open newly attached devices.
    for udid in udids {
        let id: Arc<str> = Arc::from(format!("afc:{udid}"));
        if sessions.contains_key(&id) {
            continue;
        }
        match open_session(&udid) {
            Ok(session) => {
                sessions.insert(id, session);
            }
            Err(message) => {
                eprintln!("afc: {message}");
            }
        }
    }

    sessions
        .iter()
        .map(|(id, session)| DetectedDevice {
            info: DeviceInfo {
                id: Arc::clone(id),
                vendor: "Apple".to_owned(),
                model: session.model.clone(),
                name: session.name.clone(),
            },
            root_path: Arc::clone(&session.root_path),
            total: session.total,
            available: session.available,
        })
        .collect()
}

pub(crate) fn source_for(device_id: &Arc<str>) -> Option<Arc<dyn SourceAccess>> {
    Some(Arc::new(AfcSource::new(Arc::clone(device_id))))
}

/// Read access to one connected iOS device, addressed by `afc:<udid>`.
#[derive(Clone)]
pub(crate) struct AfcSource {
    device_id: Arc<str>,
}

impl AfcSource {
    pub(crate) fn new(device_id: Arc<str>) -> Self {
        Self { device_id }
    }

    fn with_afc<T>(
        &self,
        operation: impl FnOnce(&AfcHandle) -> Result<T, AfcOpError>,
    ) -> io::Result<T> {
        let udid =
            udid_of_device_id(&self.device_id).ok_or_else(|| invalid("malformed AFC device id"))?;
        let _lock = DEVICE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut sessions = SESSIONS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !sessions.contains_key(&self.device_id) {
            let session = open_session(udid).map_err(|msg| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("iOS device unavailable: {msg}"),
                )
            })?;
            sessions.insert(Arc::clone(&self.device_id), session);
        }
        let session = sessions.get(&self.device_id).expect("inserted above");
        match operation(&session.afc) {
            Ok(value) => Ok(value),
            Err(error) => {
                if error.drops_session {
                    sessions.remove(&self.device_id);
                }
                Err(error.io)
            }
        }
    }
}

struct AfcOpError {
    io: io::Error,
    drops_session: bool,
}

impl AfcOpError {
    fn from_afc(code: ffi::AfcError) -> Self {
        let kind = match code {
            ffi::AFC_E_OBJECT_NOT_FOUND => io::ErrorKind::NotFound,
            ffi::AFC_E_PERM_DENIED => io::ErrorKind::PermissionDenied,
            ffi::AFC_E_OP_TIMEOUT => io::ErrorKind::TimedOut,
            ffi::AFC_E_OBJECT_IS_DIR => io::ErrorKind::InvalidInput,
            _ => io::ErrorKind::Other,
        };
        let drops_session = matches!(
            code,
            ffi::AFC_E_MUX_ERROR
                | ffi::AFC_E_SERVICE_NOT_CONNECTED
                | ffi::AFC_E_OP_TIMEOUT
                | ffi::AFC_E_IO_ERROR
        );
        Self {
            io: io::Error::new(kind, afc_error_str(code)),
            drops_session,
        }
    }

    fn from_io(io: io::Error) -> Self {
        Self {
            io,
            drops_session: false,
        }
    }
}

impl SourceAccess for AfcSource {
    fn list_dir(&self, dir: &SourceBacking) -> io::Result<Vec<SourceDirEntry>> {
        let reference = reference_for(&self.device_id, dir)?;
        self.with_afc(|afc| {
            let names = afc
                .read_directory(&reference.path)
                .map_err(AfcOpError::from_afc)?;
            let mut entries = Vec::with_capacity(names.len());
            for name in names {
                if name == "." || name == ".." {
                    continue;
                }
                let full_path = child_path(&reference.path, &name);
                let meta = match afc.file_info(&full_path) {
                    Ok(Some(meta)) => meta,
                    Ok(None) | Err(ffi::AFC_E_OBJECT_NOT_FOUND | ffi::AFC_E_PERM_DENIED) => {
                        continue;
                    }
                    Err(err) => return Err(AfcOpError::from_afc(err)),
                };
                entries.push(SourceDirEntry {
                    name,
                    is_dir: meta.is_dir,
                    backing: SourceBacking::Afc(AfcObjectRef {
                        device_id: Arc::clone(&reference.device_id),
                        path: Arc::from(full_path),
                    }),
                    size: meta.size,
                    modified: meta.modified,
                });
            }
            Ok(crate::sources::sort_source_entries(entries))
        })
    }

    fn read_file(
        &self,
        file: &SourceBacking,
        out: &mut dyn Write,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> io::Result<u64> {
        let reference = reference_for(&self.device_id, file)?;
        self.with_afc(|afc| {
            if cancel.load(Ordering::Acquire) {
                return Err(AfcOpError::from_io(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "import cancelled",
                )));
            }
            let handle = afc
                .open_file_ro(&reference.path)
                .map_err(AfcOpError::from_afc)?;
            let mut buf = vec![0_u8; READ_CHUNK];
            let mut copied = 0_u64;
            loop {
                if cancel.load(Ordering::Acquire) {
                    return Err(AfcOpError::from_io(io::Error::new(
                        io::ErrorKind::Interrupted,
                        "import cancelled",
                    )));
                }
                let read = handle.read(&mut buf).map_err(AfcOpError::from_afc)?;
                if read == 0 {
                    return Ok(copied);
                }
                out.write_all(&buf[..read]).map_err(AfcOpError::from_io)?;
                copied += read as u64;
                progress(copied);
            }
        })
    }
}

fn afc_error_str(code: ffi::AfcError) -> String {
    match code {
        ffi::AFC_E_SUCCESS => "success".to_owned(),
        ffi::AFC_E_OBJECT_NOT_FOUND => "object not found".to_owned(),
        ffi::AFC_E_OBJECT_IS_DIR => "object is a directory".to_owned(),
        ffi::AFC_E_PERM_DENIED => "permission denied".to_owned(),
        ffi::AFC_E_SERVICE_NOT_CONNECTED => "AFC service not connected".to_owned(),
        ffi::AFC_E_OP_TIMEOUT => "AFC operation timed out".to_owned(),
        ffi::AFC_E_END_OF_DATA => "end of data".to_owned(),
        ffi::AFC_E_IO_ERROR => "AFC I/O error".to_owned(),
        ffi::AFC_E_MUX_ERROR => "usbmuxd communication error".to_owned(),
        other => format!("AFC error {other}"),
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn reference_for<'a>(
    device_id: &Arc<str>,
    backing: &'a SourceBacking,
) -> io::Result<&'a AfcObjectRef> {
    match backing {
        SourceBacking::Afc(reference) if &reference.device_id == device_id => Ok(reference),
        SourceBacking::Afc(_) => Err(invalid("backing belongs to another iOS device")),
        SourceBacking::Mtp(_) => Err(invalid("iOS source cannot address MTP objects")),
        SourceBacking::Ptp(_) => Err(invalid("iOS source cannot address PTP objects")),
        SourceBacking::Path(_) => Err(invalid("iOS source cannot address paths")),
    }
}

#[cfg(test)]
#[path = "libimobiledevice_backend_tests.rs"]
mod tests;
