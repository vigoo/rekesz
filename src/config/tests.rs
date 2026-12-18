use super::*;
use test_r::test;

fn dirs() -> (tempfile::TempDir, directories::ProjectDirs) {
    let temp = tempfile::tempdir().unwrap();
    let dirs = directories::ProjectDirs::from_path(temp.path().join("project")).unwrap();
    (temp, dirs)
}

#[test]
fn persisted_settings_are_loaded_and_cli_values_override_them() {
    let (_temp, dirs) = dirs();
    let path = dirs.config_dir().join("settings.json");
    let stored = AppSettings {
        import_scan_dpi: 300,
        import_scan_color: crate::config::ScanColorMode::Rgb,
        root: "/stored".into(),
        image_cache_size: 12,
        pair_preference: PairPreference::Raw,
        cache_root: "/stored-cache".into(),
        render_cache_bytes: DEFAULT_RENDER_CACHE_BYTES,
        job_parallelism: 6,
        raw_parallelism: 2,
        online_map_permission: OnlineMapPermission::Unknown,
        map_cache_bytes: DEFAULT_MAP_CACHE_BYTES,
        map_switcher_placement: MapSwitcherPlacement::Header,
        automatic_face_analysis: true,
        face_workers: default_face_workers(),
        face_worker_memory_bytes: default_face_worker_memory_bytes(),
        face_crop_disk_cache: FaceCropDiskCachePolicy::default(),
        face_gpu: FaceGpuPolicy::default(),
        face_recognition_sensitivity: FaceRecognitionSensitivity::default(),
        import_recent_sources: Vec::new(),
        import_destination_preset: Default::default(),
        import_include_duplicates: false,
        export: Default::default(),
    };
    save(&path, &stored).unwrap();
    let config = from_args_with_dirs(
        [
            "rekesz",
            "--image-cache-size",
            "3",
            "--cr3-jpeg-preference",
            "jpeg",
        ]
        .into_iter()
        .map(OsString::from),
        dirs,
    )
    .unwrap();
    assert_eq!(config.settings.image_cache_size, 3);
    assert_eq!(config.settings.pair_preference, PairPreference::Jpeg);
    assert_eq!(config.settings.job_parallelism, 6);
    // A drive-less "/stored" anchors to the current drive on Windows and the
    // loader normalizes separators, so compare the normalized tail instead of
    // exact PathBuf equality.
    assert!(
        config
            .settings
            .root
            .to_string_lossy()
            .replace('\\', "/")
            .ends_with("/stored"),
        "settings root did not survive the round trip: {:?}",
        config.settings.root
    );
}

#[test]
fn save_creates_the_platform_configuration_directory() {
    let (_temp, dirs) = dirs();
    let path = dirs.config_dir().join("settings.json");
    let settings = defaults(&dirs).unwrap();
    save(&path, &settings).unwrap();
    assert_eq!(
        serde_json::from_slice::<AppSettings>(&fs::read(path).unwrap()).unwrap(),
        settings
    );
}

#[test]
fn legacy_settings_receive_private_map_defaults() {
    let (_temp, dirs) = dirs();
    let path = dirs.config_dir().join("settings.json");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        &path,
        br#"{
            "root": "/pictures",
            "image_cache_size": 8,
            "pair_preference": "raw",
            "cache_root": "/cache",
            "job_parallelism": 4,
            "raw_parallelism": 2
        }"#,
    )
    .unwrap();
    let config = from_args_with_dirs(["rekesz"].map(OsString::from), dirs).unwrap();
    assert_eq!(
        config.settings.online_map_permission,
        OnlineMapPermission::Unknown
    );
    assert_eq!(config.settings.map_cache_bytes, DEFAULT_MAP_CACHE_BYTES);
    assert_eq!(
        config.settings.render_cache_bytes,
        DEFAULT_RENDER_CACHE_BYTES
    );
    assert_eq!(
        config.settings.map_switcher_placement,
        MapSwitcherPlacement::Header
    );
}

#[test]
fn rejects_an_empty_map_cache() {
    let (_temp, dirs) = dirs();
    let mut settings = defaults(&dirs).unwrap();
    settings.map_cache_bytes = 0;
    assert!(save(&dirs.config_dir().join("settings.json"), &settings).is_err());
}

#[test]
fn rejects_an_empty_render_cache() {
    let (_temp, dirs) = dirs();
    let mut settings = defaults(&dirs).unwrap();
    settings.render_cache_bytes = 0;
    assert!(save(&dirs.config_dir().join("settings.json"), &settings).is_err());
}

#[test]
fn clap_rejects_zero_and_unknown_options() {
    let (_temp, project_dirs) = dirs();
    assert!(
        from_args_with_dirs(
            ["rekesz", "--job-parallelism", "0"].map(OsString::from),
            project_dirs,
        )
        .is_err()
    );
    let (_temp, project_dirs) = dirs();
    assert!(
        from_args_with_dirs(["rekesz", "--unknown"].map(OsString::from), project_dirs,).is_err()
    );
}

#[test]
fn automatic_raw_parallelism_respects_cpu_memory_and_job_limits() {
    assert_eq!(recommended_raw_parallelism(16, 16 * 1024_u64.pow(3), 8), 8);
    assert_eq!(recommended_raw_parallelism(16, 2 * 1024_u64.pow(3), 8), 1);
    assert_eq!(recommended_raw_parallelism(4, 16 * 1024_u64.pow(3), 8), 2);
    assert_eq!(recommended_raw_parallelism(32, 16 * 1024_u64.pow(3), 3), 3);
}

#[test]
fn export_settings_round_trip_and_normalize_in_config() {
    let (_temp, dirs) = dirs();
    let path = dirs.config_dir().join("settings.json");
    let mut settings = defaults(&dirs).unwrap();
    settings.export = crate::export::ExportSettings {
        destination: Some(PathBuf::from("/tmp/rekesz-exports")),
        naming_rule: crate::export::ExportNamingRule::Template,
        sequence_prefix: "trip".to_owned(),
        naming_template: "{album}_{index:04}".to_owned(),
        sequence_start: 10,
        conflict_policy: crate::export::ExportConflictPolicy::Overwrite,
        format: crate::export::ExportFormat::Webp,
        jpeg_quality: 82,
        apply_develop_edits: false,
        resize_enabled: true,
        resize_mode: crate::export::ExportResizeMode::FitBounds,
        resize_long_edge: 1600,
        resize_max_width: 1280,
        resize_max_height: 720,
        resize_percent: 60,
        dont_enlarge: false,
    };
    save(&path, &settings).unwrap();
    let loaded = from_args_with_dirs(["rekesz"].map(OsString::from), dirs).unwrap();
    assert_eq!(loaded.settings.export, settings.export);
}

#[test]
fn hardware_profile_recommendations_scale_across_machine_tiers() {
    const GIB: u64 = 1024 * 1024 * 1024;
    const MIB: u64 = 1024 * 1024;

    // Modest 2C/4T laptop with 4 GiB RAM and tight 8 GiB free cache disk.
    let laptop = HardwareProfile {
        physical_cores: 2,
        logical_cpus: 4,
        total_memory_bytes: 4 * GIB,
        available_memory_bytes: 2 * GIB,
        cache_disk_available_bytes: Some(8 * GIB),
    };
    let rec_laptop = laptop.recommended();
    assert_eq!(rec_laptop.job_parallelism, 4);
    assert_eq!(rec_laptop.raw_parallelism, 2);
    assert_eq!(rec_laptop.image_cache_size, 8);
    assert_eq!(rec_laptop.render_cache_bytes, 2 * GIB);
    assert_eq!(rec_laptop.face_workers, 1);
    assert_eq!(rec_laptop.map_cache_bytes, GIB);

    // 8C/16T desktop with 32 GiB RAM and 250 GiB free cache disk.
    let desktop = HardwareProfile {
        physical_cores: 8,
        logical_cpus: 16,
        total_memory_bytes: 32 * GIB,
        available_memory_bytes: 20 * GIB,
        cache_disk_available_bytes: Some(250 * GIB),
    };
    let rec_desktop = desktop.recommended();
    assert_eq!(rec_desktop.job_parallelism, 16);
    assert_eq!(rec_desktop.raw_parallelism, 16);
    assert_eq!(rec_desktop.image_cache_size, 24);
    assert_eq!(rec_desktop.render_cache_bytes, 96 * GIB);
    assert_eq!(rec_desktop.face_workers, 4);
    assert_eq!(rec_desktop.map_cache_bytes, 2 * GIB);
    assert!(desktop.summary().contains("8 cores / 16 threads"));

    // 16C/32T workstation with 64 GiB RAM and 100 GiB free cache disk.
    let workstation = HardwareProfile {
        physical_cores: 16,
        logical_cpus: 32,
        total_memory_bytes: 64 * GIB,
        available_memory_bytes: 48 * GIB,
        cache_disk_available_bytes: Some(100 * GIB),
    };
    let rec_ws = workstation.recommended();
    assert_eq!(rec_ws.job_parallelism, 32);
    assert_eq!(rec_ws.raw_parallelism, 32);
    assert_eq!(rec_ws.render_cache_bytes, 32 * GIB);

    // 46 GiB free partition snaps cleanly to 16 GiB (leaving ~30 GiB free).
    let mid_disk = HardwareProfile {
        physical_cores: 8,
        logical_cpus: 16,
        total_memory_bytes: 32 * GIB,
        available_memory_bytes: 20 * GIB,
        cache_disk_available_bytes: Some(46 * GIB),
    };
    assert_eq!(mid_disk.recommended().render_cache_bytes, 16 * GIB);

    // Very large 128-thread server is bounded at 32 auto workers and 128 GiB auto cache.
    let huge_server = HardwareProfile {
        physical_cores: 64,
        logical_cpus: 128,
        total_memory_bytes: 256 * GIB,
        available_memory_bytes: 200 * GIB,
        cache_disk_available_bytes: Some(500 * GIB),
    };
    assert_eq!(huge_server.recommended().job_parallelism, 32);
    assert_eq!(huge_server.recommended().raw_parallelism, 32);
    assert_eq!(huge_server.recommended().render_cache_bytes, 128 * GIB);

    // Slider preset helpers map round GiB stops cleanly and format values.
    assert_eq!(
        render_cache_preset_bytes(nearest_render_cache_preset_index(4 * GIB)),
        4 * GIB
    );
    assert_eq!(
        render_cache_preset_bytes(nearest_render_cache_preset_index(10 * GIB)),
        10 * GIB
    );
    assert_eq!(
        render_cache_preset_bytes(nearest_render_cache_preset_index(16 * GIB)),
        16 * GIB
    );
    assert_eq!(nearest_render_cache_preset_index(64 * 1024), 0);
    assert_eq!(
        nearest_render_cache_preset_index(1024 * GIB),
        RENDER_CACHE_PRESETS_GIB.len() - 1
    );
    assert_eq!(format_render_cache_limit(16 * GIB), "16 GiB");
    assert_eq!(format_render_cache_limit(64 * 1024), "64 KiB");
    assert_eq!(format_render_cache_limit_ceil(16 * GIB + MIB), "16.1 GiB");
    assert_eq!(next_render_cache_preset_above(16 * GIB), 24 * GIB);
    assert_eq!(next_render_cache_preset_above(512 * GIB), 576 * GIB);
    let custom_stops = render_cache_slider_stops(&[64 * 1024, 1024 * GIB]);
    assert_eq!(custom_stops[0], 64 * 1024);
    assert_eq!(custom_stops[1], GIB);
    assert_eq!(*custom_stops.last().unwrap(), 1024 * GIB);

    // Singular core / thread wording & degenerate zero-CPU / zero-RAM profile.
    let single_core_ht = HardwareProfile {
        physical_cores: 1,
        logical_cpus: 2,
        total_memory_bytes: 4 * GIB,
        available_memory_bytes: 2 * GIB,
        cache_disk_available_bytes: None,
    };
    assert!(single_core_ht.summary().contains("1 core / 2 threads"));
    assert_eq!(
        single_core_ht.recommended().render_cache_bytes,
        DEFAULT_RENDER_CACHE_BYTES
    );
    let zero_profile = HardwareProfile {
        physical_cores: 0,
        logical_cpus: 0,
        total_memory_bytes: 0,
        available_memory_bytes: 0,
        cache_disk_available_bytes: Some(0),
    };
    let rec_zero = zero_profile.recommended();
    assert_eq!(rec_zero.job_parallelism, 1);
    assert_eq!(rec_zero.raw_parallelism, 1);
    assert_eq!(rec_zero.face_workers, 1);
    assert_eq!(rec_zero.render_cache_bytes, 256 * MIB);

    // Tight 1 GiB disk clamps render cache safely to 256 MiB.
    let tiny_disk = HardwareProfile {
        physical_cores: 2,
        logical_cpus: 2,
        total_memory_bytes: 2 * GIB,
        available_memory_bytes: GIB,
        cache_disk_available_bytes: Some(500 * MIB),
    };
    assert_eq!(tiny_disk.recommended().render_cache_bytes, 256 * MIB);
    assert_eq!(tiny_disk.recommended().raw_parallelism, 1);

    // `apply_hardware_defaults` preserves root, cache_root, and user preferences
    // while resetting hardware-dependent performance and cache fields.
    let (_temp, dirs) = dirs();
    let mut settings = defaults(&dirs).unwrap();
    settings.root = PathBuf::from("/custom/library");
    settings.cache_root = PathBuf::from("/custom/cache");
    settings.job_parallelism = 2;
    settings.raw_parallelism = 1;
    settings.pair_preference = PairPreference::Jpeg;
    settings.online_map_permission = OnlineMapPermission::Disabled;
    settings.apply_hardware_defaults(&desktop);
    assert_eq!(settings.root, PathBuf::from("/custom/library"));
    assert_eq!(settings.cache_root, PathBuf::from("/custom/cache"));
    assert_eq!(settings.pair_preference, PairPreference::Jpeg);
    assert_eq!(
        settings.online_map_permission,
        OnlineMapPermission::Disabled
    );
    assert_eq!(settings.job_parallelism, 16);
    assert_eq!(settings.raw_parallelism, 16);
    assert_eq!(settings.image_cache_size, 24);
    assert_eq!(settings.render_cache_bytes, 96 * GIB);
    assert_eq!(settings.map_cache_bytes, 2 * GIB);

    // Live hardware detection via `sysinfo` handles both existing and
    // not-yet-created nested cache directories.
    let nested_tmp = _temp.path().join("deep/nonexistent/cache");
    let live_tmp = HardwareProfile::detect(&nested_tmp);
    assert!(live_tmp.logical_cpus >= 1);
    assert!(live_tmp.physical_cores >= 1 && live_tmp.physical_cores <= live_tmp.logical_cpus);
    assert!(live_tmp.total_memory_bytes > 0);

    // A nonexistent nested path under a mounted volume must resolve free space
    // the same way as its existing ancestor directory (even on tmpfs/overlay CI).
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let live_manifest = HardwareProfile::detect(&manifest_dir);
    let live_nested = HardwareProfile::detect(&manifest_dir.join("target/nonexistent/cache"));
    assert_eq!(
        live_nested.cache_disk_available_bytes.is_some(),
        live_manifest.cache_disk_available_bytes.is_some()
    );
}
