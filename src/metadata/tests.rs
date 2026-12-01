use super::*;
use test_r::test;

#[test]
fn parses_fractional_xmp_capture_time() {
    assert!(parse_exif_time("2018:08:06 11:28:37.000").is_some());
    assert!(parse_exif_time("not a timestamp").is_none());
}

#[test]
fn validates_coordinates_and_converts_hemispheres() {
    assert_eq!(GeoCoordinate::new(90.0, -180.0).unwrap().latitude(), 90.0);
    assert!(GeoCoordinate::new(90.1, 0.0).is_none());
    assert!(GeoCoordinate::new(0.0, f64::NAN).is_none());
    assert_eq!(parse_xmp_angle("47,30,0N", ['N', 'S']), Some(47.5));
    assert_eq!(parse_xmp_angle("19 3 0 E", ['E', 'W']), Some(19.05));
    assert_eq!(parse_xmp_angle("33,15S", ['N', 'S']), Some(-33.25));
    assert_eq!(parse_xmp_angle("-122.5", ['E', 'W']), Some(-122.5));
    assert!(parse_xmp_angle("47,61N", ['N', 'S']).is_none());
    assert!(parse_xmp_angle("47E", ['N', 'S']).is_none());
    assert!(parse_xmp_angle("-47S", ['N', 'S']).is_none());
    for invalid in ["", "N", "NaN", "inf", "47,NaN,N"] {
        assert!(parse_xmp_angle(invalid, ['N', 'S']).is_none());
    }
}

fn embedded_gps_tiff(latitude_ref: u8, longitude_ref: u8, denominator: u32) -> Vec<u8> {
    fn short(value: u16, output: &mut Vec<u8>) {
        output.extend_from_slice(&value.to_le_bytes());
    }
    fn long(value: u32, output: &mut Vec<u8>) {
        output.extend_from_slice(&value.to_le_bytes());
    }
    fn entry(tag: u16, kind: u16, count: u32, value: u32, output: &mut Vec<u8>) {
        short(tag, output);
        short(kind, output);
        long(count, output);
        long(value, output);
    }
    fn rationals(values: [u32; 3], denominator: u32, output: &mut Vec<u8>) {
        for value in values {
            long(value, output);
            long(denominator, output);
        }
    }

    let mut bytes = b"II".to_vec();
    short(42, &mut bytes);
    long(8, &mut bytes);
    short(1, &mut bytes);
    entry(0x8825, 4, 1, 26, &mut bytes);
    long(0, &mut bytes);
    short(4, &mut bytes);
    entry(1, 2, 2, u32::from(latitude_ref), &mut bytes);
    entry(2, 5, 3, 80, &mut bytes);
    entry(3, 2, 2, u32::from(longitude_ref), &mut bytes);
    entry(4, 5, 3, 104, &mut bytes);
    long(0, &mut bytes);
    rationals([47, 30, 0], denominator, &mut bytes);
    rationals([19, 3, 0], denominator, &mut bytes);
    bytes
}

fn gps_jpeg(latitude_ref: u8, longitude_ref: u8) -> Vec<u8> {
    let tiff = embedded_gps_tiff(latitude_ref, longitude_ref, 1);
    let app1_length = u16::try_from(2 + 6 + tiff.len()).unwrap();
    let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe1];
    jpeg.extend_from_slice(&app1_length.to_be_bytes());
    jpeg.extend_from_slice(b"Exif\0\0");
    jpeg.extend_from_slice(&tiff);
    jpeg.extend_from_slice(&[0xff, 0xd9]);
    jpeg
}

#[test]
fn reads_generated_embedded_exif_gps_and_hemispheres() {
    let exif = exif::Reader::new()
        .read_raw(embedded_gps_tiff(b'S', b'W', 1))
        .unwrap();
    assert_eq!(
        coordinate_from_exif(&exif),
        GeoCoordinate::new(-47.5, -19.05)
    );
}

#[test]
fn reads_gps_from_a_generated_jpeg_exif_container() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gps.jpg");
    fs::write(&path, gps_jpeg(b'N', b'E')).unwrap();
    assert_eq!(exif_coordinate(&path), GeoCoordinate::new(47.5, 19.05));
}

#[test]
fn xmp_gps_is_authoritative_over_embedded_exif_gps() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let image = root.path().join("gps.jpg");
    fs::write(&image, gps_jpeg(b'N', b'E')).unwrap();
    fs::write(
        root.path().join("gps.jpg.xmp"),
        br#"<rdf:Description exif:GPSLatitude="33,15S" exif:GPSLongitude="151,12E"/>"#,
    )
    .unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, ResourceBroker::new(1, 1, 1));
    let loaded = loader.load_directory(vec![image], Arc::new(AtomicBool::new(false)));
    assert_eq!(loaded[0].coordinate, GeoCoordinate::new(-33.25, 151.2));
}

#[test]
fn rejects_incomplete_or_non_finite_embedded_exif_gps() {
    let invalid = exif::Reader::new()
        .read_raw(embedded_gps_tiff(b'N', b'E', 0))
        .unwrap();
    assert_eq!(coordinate_from_exif(&invalid), None);
    assert_eq!(dms_coordinate([47.0, 60.0, 0.0], "N", ['N', 'S']), None);
    assert_eq!(dms_coordinate([47.0, 0.0, 0.0], "E", ['N', 'S']), None);
}

#[test]
fn reads_heif_exif_payload_offsets_and_raw_rationals() {
    let tiff = embedded_gps_tiff(b'N', b'E', 1);
    let mut payload = 0_u32.to_be_bytes().to_vec();
    payload.extend_from_slice(&tiff);
    assert_eq!(
        heif_exif_coordinate(&payload),
        GeoCoordinate::new(47.5, 19.05)
    );
    use rawler::formats::tiff::Rational;
    assert_eq!(
        raw_dms(
            [
                Rational { n: 47, d: 1 },
                Rational { n: 30, d: 1 },
                Rational { n: 0, d: 1 },
            ],
            "S",
            ['N', 'S'],
        ),
        Some(-47.5)
    );
}

#[test]
fn reads_gps_from_a_generated_heif_container() {
    use libheif_rs::{
        Channel, ColorSpace, CompressionFormat, HeifContext, Image, LibHeif, RgbChroma,
    };

    let mut image = Image::new(2, 2, ColorSpace::Rgb(RgbChroma::Rgb)).unwrap();
    image.create_plane(Channel::Interleaved, 2, 2, 24).unwrap();
    image.planes_mut().interleaved.unwrap().data.fill(128);
    let lib_heif = LibHeif::new();
    let mut context = HeifContext::new().unwrap();
    let mut encoder = lib_heif.encoder_for_format(CompressionFormat::Av1).unwrap();
    let handle = context.encode_image(&image, &mut encoder, None).unwrap();
    context
        .add_exif_metadata(&handle, &embedded_gps_tiff(b'N', b'E', 1))
        .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("gps.heic");
    fs::write(&path, context.write_to_bytes().unwrap()).unwrap();
    assert_eq!(heif_coordinate(&path), GeoCoordinate::new(47.5, 19.05));
}

#[test]
fn reads_xmp_coordinate_and_caches_it() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let image = root.path().join("photo.jpg");
    let xmp = root.path().join("photo.jpg.xmp");
    fs::write(&image, b"not actually an image").unwrap();
    fs::write(
        xmp,
        br#"<rdf:Description exif:GPSLatitude="47,30,0N" exif:GPSLongitude="19,3,0E"/>"#,
    )
    .unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, ResourceBroker::new(1, 1, 1));
    let loaded = loader.load_directory(vec![image.clone()], Arc::new(AtomicBool::new(false)));
    let coordinate = loaded[0].coordinate.unwrap();
    assert_eq!(coordinate, GeoCoordinate::new(47.5, 19.05).unwrap());

    let (cached, missing) =
        loader.load_cached_directory(vec![image], Arc::new(AtomicBool::new(false)));
    assert!(missing.is_empty());
    assert_eq!(cached[0].coordinate, Some(coordinate));
}

#[test]
fn caches_explicit_coordinate_absence() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let image = root.path().join("no-location.jpg");
    fs::write(&image, b"not actually an image").unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, ResourceBroker::new(1, 1, 1));
    let loaded = loader.load_directory(vec![image.clone()], Arc::new(AtomicBool::new(false)));
    assert_eq!(loaded[0].coordinate, None);
    let (cached, missing) =
        loader.load_cached_directory(vec![image], Arc::new(AtomicBool::new(false)));
    assert!(missing.is_empty());
    assert_eq!(cached[0].coordinate, None);
}

#[test]
fn coordinate_cache_version_does_not_reuse_pre_coordinate_rows() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let legacy = cache.path().join("metadata-v1.sqlite3");
    fs::write(&legacy, b"legacy cache remains isolated").unwrap();
    let image = root.path().join("gps.jpg");
    fs::write(&image, gps_jpeg(b'N', b'E')).unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, ResourceBroker::new(1, 1, 1));
    let loaded = loader.load_directory(vec![image], Arc::new(AtomicBool::new(false)));
    assert_eq!(loaded[0].coordinate, GeoCoordinate::new(47.5, 19.05));
    assert_eq!(fs::read(legacy).unwrap(), b"legacy cache remains isolated");
    assert!(
        cache
            .path()
            .join(format!("{CACHE_VERSION}.sqlite3"))
            .is_file()
    );
}

#[test]
fn reads_capture_time_from_the_cr3_regression_sample() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test/IMG_0052.CR3");
    if path.exists() {
        assert!(embedded_capture_time(&path).is_some());
    }
}

#[test]
#[ignore = "requires an external GPS-bearing CR3 sample; point at one and update the expected coordinate"]
fn reads_gps_from_the_external_cr3_regression_sample() {
    let path = Path::new("/mnt/reference-pictures/manual/gps-sample.CR3");
    let coordinate = embedded_coordinate(path).unwrap();
    assert!((coordinate.latitude() - 1.0).abs() < 0.000_01);
    assert!((coordinate.longitude() - 2.0).abs() < 0.000_01);
}

#[test]
fn xmp_is_authoritative_and_persistently_cached() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let image = root.path().join("photo.nef");
    fs::write(&image, b"not actually a raw file").unwrap();
    fs::write(
        root.path().join("photo.nef.xmp"),
        br#"<rdf:Description exif:DateTimeOriginal="2018:08:06 11:28:37.000"/>"#,
    )
    .unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, ResourceBroker::new(1, 1, 1));
    let result = loader.load_directory(vec![image.clone()], Arc::new(AtomicBool::new(false)));
    assert!(result[0].capture_time.is_some());
    assert!(
        cache
            .path()
            .join(format!("{CACHE_VERSION}.sqlite3"))
            .is_file()
    );

    // A cache hit must not attempt to decode the invalid source file.
    let result = loader.load_directory(vec![image.clone()], Arc::new(AtomicBool::new(false)));
    assert!(result[0].capture_time.is_some());
    let (cached, missing) =
        loader.load_cached_directory(vec![image], Arc::new(AtomicBool::new(false)));
    assert!(missing.is_empty());
    assert!(cached[0].capture_time.is_some());
}

#[test]
fn parses_iso8601_element_xmp_and_caches_pre_1970_timestamps() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let image = root.path().join("vintage.jpg");
    fs::write(&image, b"vintage").unwrap();
    fs::write(
        root.path().join("vintage.jpg.xmp"),
        br#"<rdf:Description><exif:DateTimeOriginal>1965-07-20T14:30:00Z</exif:DateTimeOriginal></rdf:Description>"#,
    )
    .unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, ResourceBroker::new(1, 1, 1));
    let first = loader.load_directory(vec![image.clone()], Arc::new(AtomicBool::new(false)));
    let capture = first[0]
        .capture_time
        .expect("ISO-8601 element XMP time should parse");
    assert!(capture < UNIX_EPOCH, "1965 timestamp must precede 1970");
    let (cached, missing) =
        loader.load_cached_directory(vec![image], Arc::new(AtomicBool::new(false)));
    assert!(missing.is_empty());
    assert_eq!(cached[0].capture_time, Some(capture));
}

#[test]
fn interactive_cached_metadata_is_not_starved_by_cpu_blocked_enrichment() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let uncached = root.path().join("uncached.jpg");
    let interactive_img = root.path().join("selected.jpg");
    fs::write(&uncached, b"uncached").unwrap();
    fs::write(&interactive_img, b"selected").unwrap();

    // Cpu = 1 (held by foreground render), DiskIo = 2 (available for Interactive).
    let broker = ResourceBroker::new(1, 1, 2);
    let cancelled = Arc::new(AtomicBool::new(false));
    let held_cpu = broker
        .acquire(ResourceKind::Cpu, TaskPriority::Interactive, &cancelled)
        .unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 1, broker.clone());

    let bg_cancelled = Arc::new(AtomicBool::new(false));
    let bg_handle = {
        let loader = loader.clone();
        let uncached = uncached.clone();
        let bg_cancelled = Arc::clone(&bg_cancelled);
        std::thread::spawn(move || loader.load_directory(vec![uncached], bg_cancelled))
    };

    // Wait until background enrichment is gated on DiskIo by the active Interactive Cpu permit.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while broker.snapshot().disk_io.waiters == 0 {
        assert!(
            std::time::Instant::now() < deadline,
            "background metadata enrichment did not wait on DiskIo permit"
        );
        std::thread::sleep(Duration::from_millis(5));
    }

    let started = std::time::Instant::now();
    let (entries, missing) = loader.load_cached_directory_with_priority(
        vec![interactive_img],
        Arc::new(AtomicBool::new(false)),
        TaskPriority::Interactive,
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(missing.len(), 1);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "Interactive cached metadata must not wait behind Cpu-blocked enrichment"
    );

    bg_cancelled.store(true, Ordering::Release);
    drop(held_cpu);
    let _ = bg_handle.join().unwrap();
}

#[test]
fn interactive_raw_gates_metadata_storm_until_complete() {
    let root = tempfile::tempdir().unwrap();
    let cache = tempfile::tempdir().unwrap();
    let paths: Vec<PathBuf> = (0..64)
        .map(|i| {
            let path = root.path().join(format!("photo_{i:03}.jpg"));
            fs::write(&path, b"not-a-jpeg-header").unwrap();
            path
        })
        .collect();

    let broker = ResourceBroker::new(8, 2, 6);
    let cancelled = Arc::new(AtomicBool::new(false));
    let held_raw = broker
        .acquire(
            ResourceKind::RawDecode,
            TaskPriority::Interactive,
            &cancelled,
        )
        .unwrap();
    let loader = MetadataLoader::new(cache.path().to_path_buf(), 4, broker.clone());

    let bg_cancelled = Arc::new(AtomicBool::new(false));
    let worker = {
        let loader = loader.clone();
        let paths = paths.clone();
        let bg_cancelled = Arc::clone(&bg_cancelled);
        std::thread::spawn(move || loader.load_directory(paths, bg_cancelled))
    };

    // Wait until metadata workers park on DiskIo, then verify zero DiskIo
    // permits are admitted while the Interactive RAW permit is held.
    let wait_deadline = std::time::Instant::now() + Duration::from_secs(2);
    while broker.snapshot().disk_io.waiters == 0 {
        assert!(
            std::time::Instant::now() < wait_deadline,
            "metadata storm did not queue on DiskIo"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        broker.snapshot().disk_io.active,
        0,
        "NearViewport metadata storm must not claim DiskIo while Interactive RAW is active"
    );

    drop(held_raw);
    let loaded = worker.join().unwrap();
    assert_eq!(loaded.len(), 64);
}
