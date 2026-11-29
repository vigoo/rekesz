use super::*;
use test_r::test;

#[test]
fn parses_and_flattens_lightroom_table() {
    let value = Parser::new(
            r#"s = { Exposure2012 = 1.25, Enabled = true, Name = "Custom", Curve = { 0, 10, 255, 250, }, }"#,
        )
        .parse_assignment()
        .unwrap();
    let mut properties = BTreeMap::new();
    flatten_value("", &value, &mut properties);
    assert_eq!(properties["Exposure2012"].numeric_min, Some(1.25));
    assert_eq!(properties["Curve"].tables, 1);
    assert_eq!(properties["Curve.[2]"].numeric_min, Some(255.0));
}

#[test]
fn parses_lightroom_bracketed_string_keys() {
    let value = Parser::new(r#"s = { Group = { ["x-default"] = "Profiles" } }"#)
        .parse_assignment()
        .unwrap();
    let mut properties = BTreeMap::new();
    flatten_value("", &value, &mut properties);
    assert_eq!(properties["Group.x-default"].strings, 1);
}

#[test]
fn latest_catalog_skips_corrupt_catalogs_directory() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("valid.lrcat"), []).unwrap();
    let corrupt = temp.path().join("Corrupt Catalogs");
    fs::create_dir(&corrupt).unwrap();
    fs::write(corrupt.join("newer.lrcat"), []).unwrap();
    assert_eq!(
        newest_catalog(temp.path()).unwrap(),
        temp.path().join("valid.lrcat")
    );
}

#[test]
fn rejects_deeply_nested_lua_tables() {
    let nested = format!(
        "s = {}{}",
        "{ a = ".repeat(MAX_LUA_TABLE_DEPTH + 4),
        "1".to_owned() + &" }".repeat(MAX_LUA_TABLE_DEPTH + 4)
    );
    let err = Parser::new(&nested)
        .parse_assignment()
        .expect_err("over-nested table must fail cleanly");
    assert!(
        err.to_string().contains("depth"),
        "expected depth error, got: {err}"
    );
}

#[test]
fn empty_adobe_images_table_reports_zero_virtual_copies() {
    let temp = tempfile::tempdir().unwrap();
    let catalog = temp.path().join("empty.lrcat");
    let conn = Connection::open(&catalog).unwrap();
    conn.execute_batch(
        "CREATE TABLE Adobe_images (rootFile INTEGER, masterImage INTEGER);
         CREATE TABLE Adobe_imageDevelopSettings (processVersion TEXT, hasDevelopAdjustmentsEx REAL, text TEXT);",
    )
    .unwrap();
    drop(conn);
    let report = inventory(&catalog, false, &[]).unwrap();
    assert_eq!(report.images, 0);
    assert_eq!(report.root_files, 0);
    assert_eq!(report.virtual_copies, 0);
}
