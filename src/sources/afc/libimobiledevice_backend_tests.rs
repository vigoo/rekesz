use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use test_r::test;

use super::super::{AfcObjectRef, child_path, udid_of_device_id};
use super::{AfcDeviceInfo, AfcFileInfo, AfcSource, parse_device_info, parse_file_info};
use crate::sources::{SourceAccess, SourceBacking};

fn afc_backing(device_id: &str, path: &str) -> SourceBacking {
    SourceBacking::Afc(AfcObjectRef {
        device_id: Arc::from(device_id),
        path: Arc::from(path),
    })
}

#[test]
fn udid_extracts_from_afc_device_id() {
    assert_eq!(
        udid_of_device_id("afc:00008110-001064EC3C03801E"),
        Some("00008110-001064EC3C03801E")
    );
    assert_eq!(udid_of_device_id("afc:"), None);
    assert_eq!(udid_of_device_id("gphoto:usb:003,003"), None);
    assert_eq!(udid_of_device_id(""), None);
}

#[test]
fn afc_paths_join_cleanly() {
    assert_eq!(child_path("/", "DCIM"), "/DCIM");
    assert_eq!(child_path("/DCIM", "100APPLE"), "/DCIM/100APPLE");
    assert_eq!(
        child_path("/DCIM/100APPLE", "IMG_0001.HEIC"),
        "/DCIM/100APPLE/IMG_0001.HEIC"
    );
}

#[test]
fn parses_afc_device_info_dictionary() {
    let pairs = vec![
        ("Model".to_owned(), "iPhone14,2".to_owned()),
        ("FSTotalBytes".to_owned(), "247373340672".to_owned()),
        ("FSFreeBytes".to_owned(), "168029872128".to_owned()),
        ("FSBlockSize".to_owned(), "4096".to_owned()),
    ];
    assert_eq!(
        parse_device_info(&pairs),
        AfcDeviceInfo {
            model: Some("iPhone14,2".to_owned()),
            total: Some(247_373_340_672),
            available: Some(168_029_872_128),
        }
    );
}

#[test]
fn parses_afc_file_info_for_files_directories_and_skips_symlinks() {
    let file_pairs = vec![
        ("st_size".to_owned(), "3456789".to_owned()),
        ("st_ifmt".to_owned(), "S_IFREG".to_owned()),
        ("st_mtime".to_owned(), "1700000000123456789".to_owned()),
    ];
    assert_eq!(
        parse_file_info(&file_pairs),
        Some(AfcFileInfo {
            is_dir: false,
            size: 3_456_789,
            modified: UNIX_EPOCH.checked_add(Duration::from_nanos(1_700_000_000_123_456_789)),
        })
    );

    let dir_pairs = vec![
        ("st_size".to_owned(), "4096".to_owned()),
        ("st_ifmt".to_owned(), "S_IFDIR".to_owned()),
    ];
    assert_eq!(
        parse_file_info(&dir_pairs),
        Some(AfcFileInfo {
            is_dir: true,
            size: 0,
            modified: None,
        })
    );

    let symlink_pairs = vec![("st_ifmt".to_owned(), "S_IFLNK".to_owned())];
    assert_eq!(parse_file_info(&symlink_pairs), None);
}

#[test]
fn afc_source_rejects_foreign_and_non_afc_backings() {
    let source = AfcSource::new("afc:TEST-UDID".into());

    let error = source
        .list_dir(&SourceBacking::Path("/tmp".into()))
        .expect_err("path backing must fail");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);

    let foreign = afc_backing("afc:OTHER-UDID", "/DCIM");
    let error = source
        .list_dir(&foreign)
        .expect_err("foreign backing must fail");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);

    let mut sink = Vec::new();
    let error = source
        .read_file(&foreign, &mut sink, &AtomicBool::new(false), &mut |_| {})
        .expect_err("foreign backing must fail");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn afc_source_reports_disconnected_devices() {
    let source = AfcSource::new("afc:00000000-NONEXISTENT".into());
    let backing = afc_backing("afc:00000000-NONEXISTENT", "/DCIM");
    let error = source.list_dir(&backing).expect_err("no device");
    assert!(
        error.kind() == std::io::ErrorKind::NotFound || error.kind() == std::io::ErrorKind::Other,
        "unexpected kind: {error}"
    );
}

/// Live end-to-end check against a real USB-attached iPhone/iPad; run
/// explicitly with `cargo test live_afc_end_to_end -- --include-ignored --nocapture`.
#[test]
#[ignore = "requires a paired iOS device attached over USB"]
fn live_afc_end_to_end() {
    use std::time::Instant;

    let started = Instant::now();
    let devices = super::detect_devices();
    println!("detect: {:?} → {devices:?}", started.elapsed());
    assert!(!devices.is_empty(), "no iOS device detected via AFC");
    let device = &devices[0];

    let source = AfcSource::new(Arc::clone(&device.info.id));
    let root = SourceBacking::Afc(AfcObjectRef {
        device_id: Arc::clone(&device.info.id),
        path: Arc::clone(&device.root_path),
    });

    let started = Instant::now();
    let entries = source.list_dir(&root).expect("root listing");
    println!(
        "root {} listing: {:?} → {} entries",
        device.root_path,
        started.elapsed(),
        entries.len()
    );

    let started = Instant::now();
    let refreshed =
        crate::sources::SourceRegistry::new().refresh(&[], std::path::Path::new("/tmp"));
    println!("SourceRegistry::refresh: {:?}", started.elapsed());
    assert!(
        refreshed
            .iter()
            .any(|entry| matches!(entry.backing, SourceBacking::Afc(_))),
        "SourceRegistry::refresh must surface the iOS device via AFC"
    );
    assert!(
        !refreshed
            .iter()
            .any(|entry| matches!(entry.backing, SourceBacking::Ptp(_))
                && entry.label.to_ascii_lowercase().contains("iphone")),
        "PTP must not duplicate the iPhone when AFC is active"
    );

    if let Some(directory) = entries
        .iter()
        .find(|entry| entry.is_dir && !entry.name.starts_with('.'))
    {
        let started = Instant::now();
        let files = source.list_dir(&directory.backing).expect("folder listing");
        println!(
            "folder {}: {:?} → {} entries",
            directory.name,
            started.elapsed(),
            files.len()
        );
        if let Some(smallest) = files
            .iter()
            .filter(|entry| !entry.is_dir && entry.size > 0)
            .min_by_key(|entry| entry.size)
        {
            let mut out = Vec::new();
            let mut progress_calls = 0;
            let started = Instant::now();
            let written = source
                .read_file(
                    &smallest.backing,
                    &mut out,
                    &AtomicBool::new(false),
                    &mut |_| progress_calls += 1,
                )
                .expect("read file");
            println!(
                "download {} bytes of {}: {:?}, {} progress updates",
                written,
                smallest.name,
                started.elapsed(),
                progress_calls
            );
            assert_eq!(written, smallest.size, "downloaded size must match listing");
            assert_eq!(out.len() as u64, written);

            let cancel = AtomicBool::new(true);
            let mut cancelled_out = Vec::new();
            let err = source
                .read_file(&smallest.backing, &mut cancelled_out, &cancel, &mut |_| {})
                .expect_err("cancelled transfer must fail");
            assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);
        }
    }
}
