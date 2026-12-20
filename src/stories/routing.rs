//! Road-transport route computation (Destinations → Path), GPX import, and
//! `tiny-skia` static map snapshot rendering for Story `Map` blocks.
//!
//! All outbound network access strictly requires [`OnlineMapAccess`] so
//! `OnlineMapPermission::Unknown` and `Disabled` cannot issue any HTTP requests.

use std::{
    collections::HashMap,
    fs,
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use image::codecs::jpeg::JpegEncoder;
use quick_xml::{Reader as XmlReader, events::Event as XmlEvent};
use serde::{Deserialize, Serialize};
use tiny_skia::{
    Color as SkiaColor, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::{
    map::{
        Camera, MapTheme, OnlineMapAccess, mercator_project,
        renderer::{MapRenderOptions, render_map_with_options},
    },
    metadata::GeoCoordinate,
    scheduler::{ResourceBroker, ResourceKind, TaskPriority, TrackedTaskKind, TrackedTaskStatus},
};

use super::{
    CachedRoute, MapBounds, MapStop, RouteProfile, RoutingProviderKind, RoutingSettings,
    StoryTheme, draft::haversine_km, media::write_atomic, story_attachments_dir, validate_block_id,
};

const SNAPSHOT_WIDTH: u32 = 1200;
const SNAPSHOT_HEIGHT: u32 = 900;
const GEOCODE_MIN_INTERVAL: Duration = Duration::from_millis(1100);
const HTTP_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_GPX_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PARSED_GPX_POINTS: usize = 250_000;

static LAST_GEOCODE_AT: Mutex<Option<Instant>> = Mutex::new(None);
static GEOCODE_CACHE_LOCK: Mutex<()> = Mutex::new(());
static SHARED_HTTP_CLIENT: OnceLock<std::result::Result<reqwest::blocking::Client, String>> =
    OnceLock::new();

/// Output of computing a road route or importing a GPX track.
#[derive(Clone, Debug)]
pub struct ComputedRouteOutcome {
    pub stops: Vec<MapStop>,
    pub cached_route: CachedRoute,
    pub bounds: Option<MapBounds>,
    pub snapshot_path: PathBuf,
}

/// Output of importing a local GPX track.
#[derive(Clone, Debug)]
pub struct GpxImportOutcome {
    pub gpx_relative_path: String,
    pub label: Option<String>,
    pub cached_route: CachedRoute,
    pub bounds: Option<MapBounds>,
    pub snapshot_path: PathBuf,
}

/// Output of caching an Area / Pins map and its static snapshot.
#[derive(Clone, Debug)]
pub struct AreaPinsOutcome {
    pub pins: Vec<MapStop>,
    pub center_lat: f64,
    pub center_lon: f64,
    pub zoom: f64,
    pub cached_route: CachedRoute,
    pub bounds: Option<MapBounds>,
    pub snapshot_path: PathBuf,
}

/// Parses direct `"lat, lon"` coordinates (offline, no network required).
pub fn parse_direct_lat_lon(raw: &str) -> Option<(f64, f64)> {
    let trimmed = raw.trim();
    let (a, b) = trimmed.split_once(',')?;
    let lat: f64 = a.trim().parse().ok()?;
    let lon: f64 = b.trim().parse().ok()?;
    if lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
    {
        Some((lat, lon))
    } else {
        None
    }
}

/// Geocodes a destination name via the configured provider (or direct `"lat, lon"`),
/// caching results locally under `<cache_dir>/story-geocode-cache.json`.
///
/// Requires [`OnlineMapAccess`] for any network call and throttles public
/// geocoders to `<= 1 req/s`.
pub fn geocode_stop(
    access: OnlineMapAccess,
    settings: &RoutingSettings,
    query: &str,
    cache_dir: &Path,
    cancel: &AtomicBool,
) -> Result<(f64, f64)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        bail!("destination name cannot be empty");
    }
    if let Some(coords) = parse_direct_lat_lon(trimmed) {
        return Ok(coords);
    }
    if cancel.load(Ordering::Acquire) {
        bail!("geocoding cancelled");
    }

    settings.validate()?;
    let custom_base = settings
        .geocoder_endpoint_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let cache_key = format!(
        "{}:{}",
        custom_base.unwrap_or("photon"),
        trimmed.to_lowercase()
    );
    let cache_path = cache_dir.join("story-geocode-cache.json");
    {
        let _guard = GEOCODE_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let cache = load_geocode_cache(&cache_path);
        if let Some(&(lat, lon)) = cache.get(&cache_key)
            && lat.is_finite()
            && lon.is_finite()
        {
            return Ok((lat, lon));
        }
    }

    throttle_geocode(cancel)?;
    let client = shared_http_client(access)?;
    let encoded_q = url_encode_component(trimmed);
    let coords = if let Some(base) = custom_base {
        let sep = if base.contains('?') { '&' } else { '?' };
        let url = format!("{base}{sep}q={encoded_q}&limit=1");
        let resp = client
            .get(&url)
            .header(reqwest::header::USER_AGENT, access.user_agent())
            .send()
            .map_err(|e| {
                anyhow::anyhow!(
                    "geocoding request failed for \"{trimmed}\": {}",
                    e.without_url()
                )
            })?;
        if !resp.status().is_success() {
            bail!(
                "geocoder returned HTTP {} for \"{trimmed}\"",
                resp.status().as_u16()
            );
        }
        let body = read_bounded_body(resp)?;
        parse_photon_response(&body)
            .ok()
            .flatten()
            .or_else(|| parse_nominatim_response(&body).ok().flatten())
    } else {
        // Default: Photon (Komoot), falling back to Nominatim if Photon returns no match.
        let photon_url = format!("https://photon.komoot.io/api/?q={encoded_q}&limit=1");
        let photon_coords = client
            .get(&photon_url)
            .header(reqwest::header::USER_AGENT, access.user_agent())
            .send()
            .ok()
            .filter(|r| r.status().is_success())
            .and_then(|r| read_bounded_body(r).ok())
            .and_then(|b| parse_photon_response(&b).ok().flatten());
        if photon_coords.is_some() {
            photon_coords
        } else {
            throttle_geocode(cancel)?;
            let nom_url = format!(
                "https://nominatim.openstreetmap.org/search?format=jsonv2&limit=1&q={encoded_q}"
            );
            let resp = client
                .get(&nom_url)
                .header(reqwest::header::USER_AGENT, access.user_agent())
                .send()
                .map_err(|e| {
                    anyhow::anyhow!(
                        "geocoding request failed for \"{trimmed}\": {}",
                        e.without_url()
                    )
                })?;
            if !resp.status().is_success() {
                bail!(
                    "geocoder returned HTTP {} for \"{trimmed}\"",
                    resp.status().as_u16()
                );
            }
            let body = read_bounded_body(resp)?;
            parse_nominatim_response(&body)?
        }
    }
    .with_context(|| format!("could not find destination \"{trimmed}\""))?;

    {
        let _guard = GEOCODE_CACHE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut cache = load_geocode_cache(&cache_path);
        cache.insert(cache_key, coords);
        let _ = save_geocode_cache(&cache_path, &cache);
    }
    Ok(coords)
}

fn throttle_geocode(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        bail!("geocoding cancelled");
    }
    let wait = {
        let mut guard = LAST_GEOCODE_AT
            .lock()
            .map_err(|_| anyhow::anyhow!("geocode throttle lock poisoned"))?;
        let now = Instant::now();
        let next_slot = guard.map_or(now, |prev| (prev + GEOCODE_MIN_INTERVAL).max(now));
        *guard = Some(next_slot);
        next_slot.saturating_duration_since(now)
    };
    let end = Instant::now() + wait;
    while Instant::now() < end {
        if cancel.load(Ordering::Acquire) {
            bail!("geocoding cancelled");
        }
        let step = end
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(50));
        std::thread::sleep(step);
    }
    Ok(())
}

/// Parses a Photon GeoJSON response (`{"features":[{"geometry":{"coordinates":[lon,lat]}}]}`).
pub fn parse_photon_response(body: &[u8]) -> Result<Option<(f64, f64)>> {
    let v: serde_json::Value = serde_json::from_slice(body).context("invalid Photon JSON")?;
    let Some(coords) = v
        .get("features")
        .and_then(|f| f.as_array())
        .and_then(|arr| arr.first())
        .and_then(|feat| feat.get("geometry"))
        .and_then(|g| g.get("coordinates"))
        .and_then(|c| c.as_array())
    else {
        return Ok(None);
    };
    let (Some(lon), Some(lat)) = (
        coords.first().and_then(serde_json::Value::as_f64),
        coords.get(1).and_then(serde_json::Value::as_f64),
    ) else {
        return Ok(None);
    };
    if lat.is_finite()
        && lon.is_finite()
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
    {
        Ok(Some((lat, lon)))
    } else {
        Ok(None)
    }
}

/// Parses a Nominatim JSONv2 response (`[{"lat":"46.54","lon":"11.83"}]`).
pub fn parse_nominatim_response(body: &[u8]) -> Result<Option<(f64, f64)>> {
    let v: serde_json::Value = serde_json::from_slice(body).context("invalid Nominatim JSON")?;
    let Some(first) = v.as_array().and_then(|arr| arr.first()) else {
        return Ok(None);
    };
    let lat = first.get("lat").and_then(|x| {
        x.as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| x.as_f64())
    });
    let lon = first.get("lon").and_then(|x| {
        x.as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| x.as_f64())
    });
    match (lat, lon) {
        (Some(lat), Some(lon))
            if lat.is_finite()
                && lon.is_finite()
                && (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon) =>
        {
            Ok(Some((lat, lon)))
        }
        _ => Ok(None),
    }
}

/// Parsed road-transport route from any routing provider.
#[derive(Clone, Debug)]
pub struct RouteGeometry {
    /// Ordered `(lat, lon)` vertices along the road path.
    pub points: Vec<(f64, f64)>,
    pub distance_meters: f64,
    pub duration_seconds: f64,
}

/// Resolves any un-geocoded stops, queries the configured road-transport router,
/// simplifies the geometry, writes permanent GeoJSON + static map snapshot, and
/// returns the updated stops & [`CachedRoute`].
#[allow(clippy::too_many_arguments)]
pub fn compute_and_cache_road_route(
    library_root: &Path,
    story_uuid: &str,
    block_id: &str,
    mut stops: Vec<MapStop>,
    profile: RouteProfile,
    routing_settings: &RoutingSettings,
    map_cache_root: &Path,
    map_cache_bytes: u64,
    theme: StoryTheme,
    access: OnlineMapAccess,
    broker: &ResourceBroker,
    cancel: &Arc<AtomicBool>,
) -> Result<ComputedRouteOutcome> {
    validate_block_id(block_id)?;
    if stops.len() < 2 {
        bail!("enter at least 2 destinations to compute a road route");
    }

    let _task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        format!("Computing route ({} stops)", stops.len()),
        TaskPriority::Visible,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancel)),
    );

    // 1. Geocode any stop missing coordinates (cached in `<map_cache_root>/story-geocode-cache.json`).
    for stop in &mut stops {
        if cancel.load(Ordering::Acquire) {
            bail!("route computation cancelled");
        }
        if stop.lat.is_none() || stop.lon.is_none() {
            let (lat, lon) = geocode_stop(
                access,
                routing_settings,
                &stop.label,
                map_cache_root,
                cancel,
            )?;
            stop.lat = Some(lat);
            stop.lon = Some(lon);
        }
        stop.validate()?;
    }

    // 2. Request road-transport route from configured provider.
    let raw_route = request_road_route(access, routing_settings, &stops, profile, cancel)?;
    if raw_route.points.len() < 2 {
        bail!("routing provider returned an empty route geometry");
    }

    // 3. Simplify polyline with Douglas-Peucker under Cpu permit so GeoJSON stays compact & crisp.
    let simplified = {
        let _cpu = broker
            .acquire(ResourceKind::Cpu, TaskPriority::Visible, cancel)
            .context("route computation cancelled")?;
        simplify_route_for_budget_cancellable(&raw_route.points, 1500, cancel)?
    };

    // 4. Write permanent GeoJSON and render 1200x900 static map snapshot.
    let (cached_route, bounds, snapshot_path) = persist_route_and_snapshot(
        library_root,
        story_uuid,
        block_id,
        &simplified,
        &stops,
        raw_route.distance_meters,
        raw_route.duration_seconds,
        &map_cache_root.join("ambient.sqlite3"),
        map_cache_bytes,
        theme,
        Some(access),
        broker,
        cancel,
    )?;

    Ok(ComputedRouteOutcome {
        stops,
        cached_route,
        bounds,
        snapshot_path,
    })
}

/// Imports a local GPX file, parses `<trkpt>` / `<rtept>` / `<wpt>` via
/// `quick-xml`, computes total Haversine distance, writes permanent GeoJSON +
/// 1200×900 static map snapshot (works completely offline!).
#[allow(clippy::too_many_arguments)]
pub fn import_gpx_and_cache(
    library_root: &Path,
    story_uuid: &str,
    block_id: &str,
    gpx_source_path: &Path,
    map_cache_root: &Path,
    map_cache_bytes: u64,
    theme: StoryTheme,
    online_access: Option<OnlineMapAccess>,
    broker: &ResourceBroker,
    cancel: &Arc<AtomicBool>,
) -> Result<GpxImportOutcome> {
    validate_block_id(block_id)?;
    let _task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        "Importing GPX track for story map",
        TaskPriority::Visible,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancel)),
    );
    let xml = {
        use std::io::Read as _;
        let _io = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::Visible, cancel)
            .context("GPX import cancelled")?;
        let file = fs::File::open(gpx_source_path).context("cannot open GPX file")?;
        let meta = file.metadata().context("cannot stat GPX file")?;
        if !meta.is_file() {
            bail!("GPX path must be a regular file");
        }
        if meta.len() > MAX_GPX_BYTES {
            bail!("GPX file exceeds 32 MiB limit");
        }
        let mut buf = Vec::with_capacity((meta.len() as usize).min(1024 * 1024));
        file.take(MAX_GPX_BYTES + 1)
            .read_to_end(&mut buf)
            .context("cannot read GPX file")?;
        if buf.len() as u64 > MAX_GPX_BYTES {
            bail!("GPX file exceeds 32 MiB limit");
        }
        String::from_utf8(buf).context("GPX file is not valid UTF-8")?
    };

    let (simplified, distance_km) = {
        let _cpu = broker
            .acquire(ResourceKind::Cpu, TaskPriority::Visible, cancel)
            .context("GPX import cancelled")?;
        let (points, distance_km) = parse_gpx_track_cancellable(&xml, cancel)?;
        let simplified = simplify_route_for_budget_cancellable(&points, 1500, cancel)?;
        (simplified, distance_km)
    };
    let label = gpx_source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    // Save a copy of the GPX under `<attachments>/routes/<block-id>.gpx`.
    let gpx_rel = format!("routes/{block_id}.gpx");
    {
        let _io = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::Visible, cancel)
            .context("GPX import cancelled")?;
        let attach_dir = story_attachments_dir(library_root, story_uuid)?;
        let routes_dir = attach_dir.join("routes");
        fs::create_dir_all(&routes_dir)?;
        write_atomic(&routes_dir.join(format!("{block_id}.gpx")), xml.as_bytes())?;
    }

    let endpoints = vec![
        MapStop {
            label: "Start".to_owned(),
            lat: Some(simplified[0].0),
            lon: Some(simplified[0].1),
        },
        MapStop {
            label: "Finish".to_owned(),
            lat: Some(simplified[simplified.len() - 1].0),
            lon: Some(simplified[simplified.len() - 1].1),
        },
    ];

    let (cached_route, bounds, snapshot_path) = persist_route_and_snapshot(
        library_root,
        story_uuid,
        block_id,
        &simplified,
        &endpoints,
        distance_km * 1000.0,
        0.0,
        &map_cache_root.join("ambient.sqlite3"),
        map_cache_bytes,
        theme,
        online_access,
        broker,
        cancel,
    )?;

    Ok(GpxImportOutcome {
        gpx_relative_path: gpx_rel,
        label,
        cached_route,
        bounds,
        snapshot_path,
    })
}

/// Renders an Area/Pins static map snapshot and GeoJSON pin collection (works
/// offline for pre-geocoded pins, or geocodes text-only pins when `online_access`
/// is provided).
#[allow(clippy::too_many_arguments)]
pub fn cache_area_pins_and_snapshot(
    library_root: &Path,
    story_uuid: &str,
    block_id: &str,
    mut pins: Vec<MapStop>,
    routing_settings: &RoutingSettings,
    map_cache_root: &Path,
    map_cache_bytes: u64,
    theme: StoryTheme,
    online_access: Option<OnlineMapAccess>,
    broker: &ResourceBroker,
    cancel: &Arc<AtomicBool>,
) -> Result<AreaPinsOutcome> {
    validate_block_id(block_id)?;
    if pins.is_empty() {
        bail!("add at least one place or coordinate for Area / Pins map");
    }

    let _task = broker.track_task(
        TrackedTaskKind::StoryBuild,
        format!("Rendering area map ({} pins)", pins.len()),
        TaskPriority::Visible,
        TrackedTaskStatus::Running,
        Some(Arc::clone(cancel)),
    );

    for pin in &mut pins {
        if cancel.load(Ordering::Acquire) {
            bail!("area map cancelled");
        }
        if pin.lat.is_none() || pin.lon.is_none() {
            if let Some((lat, lon)) = parse_direct_lat_lon(&pin.label) {
                pin.lat = Some(lat);
                pin.lon = Some(lon);
            } else if let Some(access) = online_access {
                let (lat, lon) =
                    geocode_stop(access, routing_settings, &pin.label, map_cache_root, cancel)?;
                pin.lat = Some(lat);
                pin.lon = Some(lon);
            } else {
                bail!("online maps must be enabled to geocode \"{}\"", pin.label);
            }
        }
        pin.validate()?;
    }

    let pin_coords: Vec<GeoCoordinate> = pins
        .iter()
        .filter_map(|p| GeoCoordinate::new(p.lat?, p.lon?))
        .collect();
    let cam = Camera::fit_viewport(&pin_coords, (SNAPSHOT_WIDTH, SNAPSHOT_HEIGHT), 96.0)
        .unwrap_or_default();
    let view = (
        cam.center.latitude(),
        cam.center.longitude(),
        cam.zoom.clamp(1.0, 14.0),
    );

    let (cached_route, bounds, snapshot_path) = persist_route_and_snapshot(
        library_root,
        story_uuid,
        block_id,
        &[],
        &pins,
        0.0,
        0.0,
        &map_cache_root.join("ambient.sqlite3"),
        map_cache_bytes,
        theme,
        online_access,
        broker,
        cancel,
    )?;

    Ok(AreaPinsOutcome {
        pins,
        center_lat: view.0,
        center_lon: view.1,
        zoom: view.2,
        cached_route,
        bounds,
        snapshot_path,
    })
}

#[allow(clippy::too_many_arguments)]
fn persist_route_and_snapshot(
    library_root: &Path,
    story_uuid: &str,
    block_id: &str,
    route_points: &[(f64, f64)],
    stops: &[MapStop],
    distance_meters: f64,
    duration_seconds: f64,
    map_cache_root: &Path,
    map_cache_bytes: u64,
    theme: StoryTheme,
    online_access: Option<OnlineMapAccess>,
    broker: &ResourceBroker,
    cancel: &AtomicBool,
) -> Result<(CachedRoute, Option<MapBounds>, PathBuf)> {
    let geojson_str = build_route_geojson(route_points, stops);
    let attach_dir = story_attachments_dir(library_root, story_uuid)?;
    let routes_dir = attach_dir.join("routes");
    let maps_dir = attach_dir.join("maps");
    let geojson_rel = format!("routes/{block_id}.geojson");
    let snapshot_path = maps_dir.join(format!("{block_id}.jpg"));

    {
        let _io = broker
            .acquire(ResourceKind::DiskIo, TaskPriority::Visible, cancel)
            .context("route save cancelled")?;
        fs::create_dir_all(&routes_dir)?;
        fs::create_dir_all(&maps_dir)?;
        write_atomic(
            &routes_dir.join(format!("{block_id}.geojson")),
            geojson_str.as_bytes(),
        )?;
    }

    render_story_map_snapshot(
        route_points,
        stops,
        &snapshot_path,
        map_cache_root,
        map_cache_bytes,
        MapTheme::from(theme),
        online_access,
        broker,
        cancel,
    )?;

    let bounds = compute_bounds(route_points, stops);
    let cached_route = CachedRoute {
        geojson_relative_path: geojson_rel,
        distance_meters: if distance_meters.is_finite() && distance_meters >= 0.0 {
            distance_meters
        } else {
            0.0
        },
        duration_seconds: if duration_seconds.is_finite() && duration_seconds >= 0.0 {
            duration_seconds
        } else {
            0.0
        },
        resolved_stops: stops.to_vec(),
        computed_at: chrono::Utc::now().to_rfc3339(),
        snapshot_theme: Some(theme),
    };
    Ok((cached_route, bounds, snapshot_path))
}

fn request_road_route(
    access: OnlineMapAccess,
    settings: &RoutingSettings,
    stops: &[MapStop],
    profile: RouteProfile,
    cancel: &AtomicBool,
) -> Result<RouteGeometry> {
    if cancel.load(Ordering::Acquire) {
        bail!("route request cancelled");
    }
    let coords: Vec<(f64, f64)> = stops
        .iter()
        .map(|s| {
            let lat = s.lat.context("missing latitude on stop")?;
            let lon = s.lon.context("missing longitude on stop")?;
            Ok((lat, lon))
        })
        .collect::<Result<Vec<_>>>()?;

    settings.validate()?;
    let client = shared_http_client(access)?;
    let ua = access.user_agent();
    match settings.provider {
        RoutingProviderKind::PublicOsm | RoutingProviderKind::CustomOsrm => {
            let prof = match profile {
                RouteProfile::Driving => "driving",
                RouteProfile::Cycling => "cycling",
                RouteProfile::Walking => "foot",
            };
            let coord_list = coords
                .iter()
                .map(|(lat, lon)| format!("{lon:.6},{lat:.6}"))
                .collect::<Vec<_>>()
                .join(";");
            let base = if settings.provider == RoutingProviderKind::CustomOsrm {
                settings
                    .endpoint_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .context("Custom OSRM requires an endpoint URL in Site Settings")?
                    .trim_end_matches('/')
            } else {
                "https://router.project-osrm.org"
            };
            let url =
                format!("{base}/route/v1/{prof}/{coord_list}?overview=full&geometries=geojson");
            let resp = client
                .get(&url)
                .header(reqwest::header::USER_AGENT, ua)
                .send()
                .map_err(|e| anyhow::anyhow!("OSRM request failed: {}", e.without_url()))?;
            if !resp.status().is_success() {
                bail!("OSRM returned HTTP {}", resp.status().as_u16());
            }
            let body = read_bounded_body(resp)?;
            parse_osrm_route_response(&body)
        }
        RoutingProviderKind::OpenRouteService => {
            let api_key = settings
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .context("OpenRouteService requires an API key in Site Settings")?;
            let prof = match profile {
                RouteProfile::Driving => "driving-car",
                RouteProfile::Cycling => "cycling-regular",
                RouteProfile::Walking => "foot-walking",
            };
            let url = format!("https://api.openrouteservice.org/v2/directions/{prof}/geojson");
            let payload = serde_json::json!({
                "coordinates": coords.iter().map(|(lat, lon)| [*lon, *lat]).collect::<Vec<_>>(),
            });
            let resp = client
                .post(&url)
                .header(reqwest::header::USER_AGENT, ua)
                .header("Authorization", api_key)
                .json(&payload)
                .send()
                .map_err(|e| {
                    anyhow::anyhow!("OpenRouteService request failed: {}", e.without_url())
                })?;
            if !resp.status().is_success() {
                bail!("OpenRouteService returned HTTP {}", resp.status().as_u16());
            }
            let body = read_bounded_body(resp)?;
            parse_ors_geojson_response(&body)
        }
        RoutingProviderKind::StadiaValhalla | RoutingProviderKind::CustomValhalla => {
            let url = if settings.provider == RoutingProviderKind::CustomValhalla {
                let base = settings
                    .endpoint_override
                    .as_deref()
                    .map(str::trim)
                    .filter(|u| !u.is_empty())
                    .context("Custom Valhalla requires an endpoint URL in Site Settings")?;
                format!("{}/route", base.trim_end_matches('/'))
            } else {
                let api_key = settings
                    .api_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|k| !k.is_empty())
                    .context("Stadia Valhalla requires an API key in Site Settings")?;
                format!(
                    "https://api.stadiamaps.com/route/v1?api_key={}",
                    url_encode_component(api_key)
                )
            };
            let costing = match profile {
                RouteProfile::Driving => "auto",
                RouteProfile::Cycling => "bicycle",
                RouteProfile::Walking => "pedestrian",
            };
            let locations: Vec<serde_json::Value> = coords
                .iter()
                .map(|(lat, lon)| serde_json::json!({ "lat": *lat, "lon": *lon }))
                .collect();
            let payload = serde_json::json!({
                "locations": locations,
                "costing": costing,
                "units": "kilometers",
            });
            let resp = client
                .post(&url)
                .header(reqwest::header::USER_AGENT, ua)
                .json(&payload)
                .send()
                .map_err(|e| {
                    anyhow::anyhow!("Valhalla routing request failed: {}", e.without_url())
                })?;
            if !resp.status().is_success() {
                bail!("Valhalla returned HTTP {}", resp.status().as_u16());
            }
            let body = read_bounded_body(resp)?;
            parse_valhalla_route_response(&body)
        }
        RoutingProviderKind::GraphHopper => {
            let api_key = settings
                .api_key
                .as_deref()
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .context("GraphHopper requires an API key in Site Settings")?;
            let vehicle = match profile {
                RouteProfile::Driving => "car",
                RouteProfile::Cycling => "bike",
                RouteProfile::Walking => "foot",
            };
            let mut url = format!(
                "https://graphhopper.com/api/1/route?vehicle={vehicle}&points_encoded=false&key={}",
                url_encode_component(api_key)
            );
            for (lat, lon) in &coords {
                url.push_str(&format!("&point={lat:.6},{lon:.6}"));
            }
            let resp = client
                .get(&url)
                .header(reqwest::header::USER_AGENT, ua)
                .send()
                .map_err(|e| anyhow::anyhow!("GraphHopper request failed: {}", e.without_url()))?;
            if !resp.status().is_success() {
                bail!("GraphHopper returned HTTP {}", resp.status().as_u16());
            }
            let body = read_bounded_body(resp)?;
            parse_graphhopper_route_response(&body)
        }
    }
}

/// Parses an OSRM `/route/v1/...?geometries=geojson` JSON response.
pub fn parse_osrm_route_response(body: &[u8]) -> Result<RouteGeometry> {
    let v: serde_json::Value = serde_json::from_slice(body).context("invalid OSRM JSON")?;
    let route = v
        .get("routes")
        .and_then(|r| r.as_array())
        .and_then(|arr| arr.first())
        .context("OSRM response contains no routes")?;
    let coords = route
        .get("geometry")
        .and_then(|g| g.get("coordinates"))
        .and_then(|c| c.as_array())
        .context("OSRM response missing geometry.coordinates")?;
    let points = extract_lon_lat_pairs(coords);
    let distance_meters = route
        .get("distance")
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or_else(|| polyline_distance_km(&points) * 1000.0);
    let duration_seconds = route
        .get("duration")
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);
    Ok(RouteGeometry {
        points,
        distance_meters,
        duration_seconds,
    })
}

/// Parses an OpenRouteService `/v2/directions/.../geojson` JSON response.
pub fn parse_ors_geojson_response(body: &[u8]) -> Result<RouteGeometry> {
    let v: serde_json::Value = serde_json::from_slice(body).context("invalid ORS JSON")?;
    let feat = v
        .get("features")
        .and_then(|f| f.as_array())
        .and_then(|arr| arr.first())
        .context("ORS response contains no features")?;
    let coords = feat
        .get("geometry")
        .and_then(|g| g.get("coordinates"))
        .and_then(|c| c.as_array())
        .context("ORS response missing geometry.coordinates")?;
    let points = extract_lon_lat_pairs(coords);
    let summary = feat.get("properties").and_then(|p| p.get("summary"));
    let distance_meters = summary
        .and_then(|s| s.get("distance"))
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or_else(|| polyline_distance_km(&points) * 1000.0);
    let duration_seconds = summary
        .and_then(|s| s.get("duration"))
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);
    Ok(RouteGeometry {
        points,
        distance_meters,
        duration_seconds,
    })
}

/// Parses a Valhalla `/route` JSON response (concatenating all leg `shape`s
/// encoded with Polyline6).
pub fn parse_valhalla_route_response(body: &[u8]) -> Result<RouteGeometry> {
    let v: serde_json::Value = serde_json::from_slice(body).context("invalid Valhalla JSON")?;
    let trip = v.get("trip").context("Valhalla response missing trip")?;
    let legs = trip
        .get("legs")
        .and_then(|l| l.as_array())
        .context("Valhalla response missing trip.legs")?;
    let mut points = Vec::new();
    for leg in legs {
        if let Some(shape) = leg.get("shape").and_then(serde_json::Value::as_str) {
            let leg_pts = decode_polyline6(shape)?;
            if !points.is_empty() && !leg_pts.is_empty() && points.last() == leg_pts.first() {
                points.extend_from_slice(&leg_pts[1..]);
            } else {
                points.extend(leg_pts);
            }
        }
    }
    let summary = trip.get("summary");
    let distance_meters = summary
        .and_then(|s| s.get("length"))
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .map_or_else(|| polyline_distance_km(&points) * 1000.0, |km| km * 1000.0);
    let duration_seconds = summary
        .and_then(|s| s.get("time"))
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);
    Ok(RouteGeometry {
        points,
        distance_meters,
        duration_seconds,
    })
}

/// Parses a GraphHopper `/api/1/route?points_encoded=false` JSON response.
pub fn parse_graphhopper_route_response(body: &[u8]) -> Result<RouteGeometry> {
    let v: serde_json::Value = serde_json::from_slice(body).context("invalid GraphHopper JSON")?;
    let path = v
        .get("paths")
        .and_then(|p| p.as_array())
        .and_then(|arr| arr.first())
        .context("GraphHopper response contains no paths")?;
    let coords = path
        .get("points")
        .and_then(|p| p.get("coordinates"))
        .and_then(|c| c.as_array())
        .context("GraphHopper response missing points.coordinates")?;
    let points = extract_lon_lat_pairs(coords);
    let distance_meters = path
        .get("distance")
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or_else(|| polyline_distance_km(&points) * 1000.0);
    let duration_seconds = path
        .get("time")
        .and_then(serde_json::Value::as_f64)
        .filter(|d| d.is_finite() && *d >= 0.0)
        .map_or(0.0, |ms| ms / 1000.0);
    Ok(RouteGeometry {
        points,
        distance_meters,
        duration_seconds,
    })
}

/// Decodes a Valhalla precision-6 encoded polyline into `(lat, lon)` pairs.
pub fn decode_polyline6(encoded: &str) -> Result<Vec<(f64, f64)>> {
    let bytes = encoded.as_bytes();
    let mut index = 0usize;
    let mut lat: i64 = 0;
    let mut lon: i64 = 0;
    let mut out = Vec::new();

    while index < bytes.len() {
        lat = lat
            .checked_add(decode_varint(bytes, &mut index)?)
            .context("encoded polyline latitude overflow")?;
        lon = lon
            .checked_add(decode_varint(bytes, &mut index)?)
            .context("encoded polyline longitude overflow")?;
        let lat_f = lat as f64 * 1e-6;
        let lon_f = lon as f64 * 1e-6;
        if (-90.0..=90.0).contains(&lat_f) && (-180.0..=180.0).contains(&lon_f) {
            out.push((lat_f, lon_f));
        }
    }
    Ok(out)
}

fn decode_varint(bytes: &[u8], index: &mut usize) -> Result<i64> {
    let mut result: i64 = 0;
    let mut shift: u32 = 0;
    loop {
        if *index >= bytes.len() {
            bail!("truncated encoded polyline");
        }
        let b = bytes[*index] as i64 - 63;
        *index += 1;
        if !(0..=63).contains(&b) || shift >= 60 {
            bail!("invalid encoded polyline byte");
        }
        result |= (b & 0x1f) << shift;
        shift += 5;
        if b < 0x20 {
            break;
        }
    }
    Ok(if (result & 1) != 0 {
        !(result >> 1)
    } else {
        result >> 1
    })
}

/// Parses a GPX XML file using `quick-xml`, extracting `<trkpt>`, `<rtept>`, or
/// `<wpt>` coordinates in order and computing total Haversine distance in km.
pub fn parse_gpx_track(xml: &str) -> Result<(Vec<(f64, f64)>, f64)> {
    let never = AtomicBool::new(false);
    parse_gpx_track_cancellable(xml, &never)
}

/// Cancellable GPX track parser with bounded memory (`MAX_PARSED_GPX_POINTS`).
pub fn parse_gpx_track_cancellable(
    xml: &str,
    cancel: &AtomicBool,
) -> Result<(Vec<(f64, f64)>, f64)> {
    let mut reader = XmlReader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut buf = Vec::new();
    let mut trk_pts = Vec::new();
    let mut rte_pts = Vec::new();
    let mut wpt_pts = Vec::new();
    let mut events = 0usize;

    loop {
        events += 1;
        if events.is_multiple_of(1024) && cancel.load(Ordering::Acquire) {
            bail!("GPX parsing cancelled");
        }
        match reader.read_event_into(&mut buf) {
            Ok(XmlEvent::Start(ref e) | XmlEvent::Empty(ref e)) => {
                let local = e.local_name();
                let name = local.as_ref();
                if matches!(name, "trkpt" | "rtept" | "wpt") {
                    let mut lat = None;
                    let mut lon = None;
                    for attr in e.attributes().flatten() {
                        let key = attr.key.local_name();
                        if key.as_ref() == "lat" {
                            lat = attr.value.trim().parse::<f64>().ok();
                        } else if key.as_ref() == "lon" {
                            lon = attr.value.trim().parse::<f64>().ok();
                        }
                    }
                    if let (Some(lat), Some(lon)) = (lat, lon)
                        && lat.is_finite()
                        && lon.is_finite()
                        && (-90.0..=90.0).contains(&lat)
                        && (-180.0..=180.0).contains(&lon)
                    {
                        match name {
                            "trkpt" if trk_pts.len() < MAX_PARSED_GPX_POINTS => {
                                trk_pts.push((lat, lon));
                            }
                            "rtept" if rte_pts.len() < MAX_PARSED_GPX_POINTS => {
                                rte_pts.push((lat, lon));
                            }
                            "wpt" if wpt_pts.len() < MAX_PARSED_GPX_POINTS => {
                                wpt_pts.push((lat, lon));
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(XmlEvent::Eof) => break,
            Err(err) => bail!("invalid GPX XML: {err}"),
            _ => {}
        }
        buf.clear();
    }

    let pts = if !trk_pts.is_empty() {
        trk_pts
    } else if !rte_pts.is_empty() {
        rte_pts
    } else {
        wpt_pts
    };

    if pts.len() < 2 {
        bail!("GPX file contains fewer than 2 valid track/route points");
    }
    let distance_km = polyline_distance_km(&pts);
    Ok((pts, distance_km))
}

/// Simplifies a polyline with Douglas-Peucker so it stays within `max_points`
/// while preserving start/end vertices and salient road curves.
pub fn simplify_route_for_budget(points: &[(f64, f64)], max_points: usize) -> Vec<(f64, f64)> {
    let never = AtomicBool::new(false);
    simplify_route_for_budget_cancellable(points, max_points, &never).unwrap_or_default()
}

/// Cancellable polyline simplifier guaranteeing `<= max_points.max(2)` points.
pub fn simplify_route_for_budget_cancellable(
    points: &[(f64, f64)],
    max_points: usize,
    cancel: &AtomicBool,
) -> Result<Vec<(f64, f64)>> {
    let budget = max_points.max(2);
    if points.len() <= budget {
        return Ok(points.to_vec());
    }
    // Pre-stride ultra-dense tracks (> 16 * budget) so iterative DP stays fast.
    let working: Vec<(f64, f64)> = if points.len() > budget.saturating_mul(16) {
        stride_polyline(points, budget.saturating_mul(8))
    } else {
        points.to_vec()
    };

    let mut epsilon = 0.00005; // ~5 m
    let mut best = working.clone();
    for _ in 0..16 {
        if cancel.load(Ordering::Acquire) {
            bail!("route simplification cancelled");
        }
        best = simplify_route_dp_cancellable(&working, epsilon, cancel)?;
        if best.len() <= budget {
            return Ok(best);
        }
        epsilon *= 2.0;
    }
    Ok(stride_polyline(&best, budget))
}

fn stride_polyline(points: &[(f64, f64)], max_points: usize) -> Vec<(f64, f64)> {
    let budget = max_points.max(2);
    if points.len() <= budget {
        return points.to_vec();
    }
    let mut out = Vec::with_capacity(budget);
    let last = points.len() - 1;
    for i in 0..budget {
        let idx = (i * last) / (budget - 1);
        out.push(points[idx]);
    }
    out
}

/// Iterative Douglas-Peucker polyline simplification (stack-safe for large tracks).
pub fn simplify_route_dp(points: &[(f64, f64)], epsilon: f64) -> Vec<(f64, f64)> {
    let never = AtomicBool::new(false);
    simplify_route_dp_cancellable(points, epsilon, &never).unwrap_or_default()
}

fn simplify_route_dp_cancellable(
    points: &[(f64, f64)],
    epsilon: f64,
    cancel: &AtomicBool,
) -> Result<Vec<(f64, f64)>> {
    let n = points.len();
    if n <= 2 || epsilon <= 0.0 {
        return Ok(points.to_vec());
    }
    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;
    let mut stack = vec![(0usize, n - 1)];
    let mut iters = 0usize;

    while let Some((start, end)) = stack.pop() {
        iters += 1;
        if iters.is_multiple_of(512) && cancel.load(Ordering::Acquire) {
            bail!("route simplification cancelled");
        }
        if end <= start + 1 {
            continue;
        }
        let mut max_dist = 0.0;
        let mut max_idx = start;
        let (ax, ay) = points[start];
        let (bx, by) = points[end];
        for (i, &(px, py)) in points.iter().enumerate().take(end).skip(start + 1) {
            let d = point_segment_distance(px, py, ax, ay, bx, by);
            if d > max_dist {
                max_dist = d;
                max_idx = i;
            }
        }
        if max_dist > epsilon {
            keep[max_idx] = true;
            stack.push((start, max_idx));
            stack.push((max_idx, end));
        }
    }

    Ok(points
        .iter()
        .enumerate()
        .filter_map(|(i, &pt)| keep[i].then_some(pt))
        .collect())
}

fn point_segment_distance(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let dx = bx - ax;
    let dy = by - ay;
    let len_sq = dx * dx + dy * dy;
    if len_sq <= f64::EPSILON {
        return ((px - ax).powi(2) + (py - ay).powi(2)).sqrt();
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / len_sq).clamp(0.0, 1.0);
    let proj_x = ax + t * dx;
    let proj_y = ay + t * dy;
    ((px - proj_x).powi(2) + (py - proj_y).powi(2)).sqrt()
}

/// Serializes route vertices + stop markers as a standard GeoJSON FeatureCollection.
pub fn build_route_geojson(route_points: &[(f64, f64)], stops: &[MapStop]) -> String {
    let mut features = Vec::new();
    if route_points.len() >= 2 {
        let coords: Vec<[f64; 2]> = route_points
            .iter()
            .map(|&(lat, lon)| [round6(lon), round6(lat)])
            .collect();
        features.push(serde_json::json!({
            "type": "Feature",
            "properties": { "kind": "route" },
            "geometry": {
                "type": "LineString",
                "coordinates": coords,
            }
        }));
    }
    for (idx, stop) in stops.iter().enumerate() {
        if let (Some(lat), Some(lon)) = (stop.lat, stop.lon) {
            features.push(serde_json::json!({
                "type": "Feature",
                "properties": {
                    "kind": "stop",
                    "index": idx,
                    "label": stop.label,
                },
                "geometry": {
                    "type": "Point",
                    "coordinates": [round6(lon), round6(lat)],
                }
            }));
        }
    }
    serde_json::json!({
        "type": "FeatureCollection",
        "features": features,
    })
    .to_string()
}

/// Extracts `(route_points, geocoded_stops)` for preview/fallback map
/// rendering whenever a `StoryBlock::Map` has geocoded coordinates (even
/// before `Compute Route` has persisted a snapped road polyline).
pub fn extract_map_preview_geometry(
    mode: &super::MapMode,
    cached_route: Option<&CachedRoute>,
) -> (Vec<(f64, f64)>, Vec<MapStop>) {
    match mode {
        super::MapMode::RoadRoute { stops, .. } => {
            let geocoded: Vec<MapStop> = stops
                .iter()
                .filter(|s| s.lat.is_some() && s.lon.is_some())
                .cloned()
                .collect();
            let pts: Vec<(f64, f64)> = geocoded
                .iter()
                .filter_map(|s| Some((s.lat?, s.lon?)))
                .collect();
            (pts, geocoded)
        }
        super::MapMode::AreaPins {
            pins,
            center_lat,
            center_lon,
            ..
        } => {
            let mut geocoded: Vec<MapStop> = pins
                .iter()
                .filter(|s| s.lat.is_some() && s.lon.is_some())
                .cloned()
                .collect();
            if geocoded.is_empty() && GeoCoordinate::new(*center_lat, *center_lon).is_some() {
                geocoded.push(MapStop {
                    label: String::new(),
                    lat: Some(*center_lat),
                    lon: Some(*center_lon),
                });
            }
            (Vec::new(), geocoded)
        }
        super::MapMode::GpxTrack { .. } => {
            let geocoded = cached_route
                .map(|r| {
                    r.resolved_stops
                        .iter()
                        .filter(|s| s.lat.is_some() && s.lon.is_some())
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            (Vec::new(), geocoded)
        }
    }
}

/// Extracts snapped route polyline points (`(lat, lon)`) from a previously cached
/// story route GeoJSON file so theme changes can re-render snapshots offline without
/// calling any routing service.
pub fn load_route_points_from_geojson(geojson_path: &Path) -> Option<Vec<(f64, f64)>> {
    use std::io::Read as _;
    let file = fs::File::open(geojson_path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_HTTP_RESPONSE_BYTES as u64 {
        return None;
    }
    let mut text = String::new();
    file.take(MAX_HTTP_RESPONSE_BYTES as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > MAX_HTTP_RESPONSE_BYTES {
        return None;
    }
    let parsed: geojson::GeoJson = text.parse().ok()?;
    let geojson::GeoJson::FeatureCollection(fc) = parsed else {
        return None;
    };
    let mut pts = Vec::new();
    for feat in fc.features {
        let Some(geom) = feat.geometry else {
            continue;
        };
        match geom.value {
            geojson::GeometryValue::LineString { coordinates } => {
                for pos in coordinates {
                    let s = pos.as_slice();
                    if let (Some(&lon), Some(&lat)) = (s.first(), s.get(1))
                        && GeoCoordinate::new(lat, lon).is_some()
                    {
                        pts.push((lat, lon));
                    }
                }
            }
            geojson::GeometryValue::MultiLineString { coordinates } => {
                for line in coordinates {
                    for pos in line {
                        let s = pos.as_slice();
                        if let (Some(&lon), Some(&lat)) = (s.first(), s.get(1))
                            && GeoCoordinate::new(lat, lon).is_some()
                        {
                            pts.push((lat, lon));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    (!pts.is_empty()).then_some(pts)
}

/// Renders a 4:3 (`1200×900`) static map snapshot stroking the route polyline
/// and stop pins on top of Rekesz's vector/Natural-Earth basemap renderer,
/// returning JPEG bytes in memory.
#[allow(clippy::too_many_arguments)]
pub fn render_story_map_snapshot_jpeg_bytes(
    route_points: &[(f64, f64)],
    stops: &[MapStop],
    map_cache_root: &Path,
    map_cache_bytes: u64,
    theme: MapTheme,
    online_access: Option<OnlineMapAccess>,
    broker: &ResourceBroker,
    cancel: &AtomicBool,
) -> Result<Vec<u8>> {
    let mut all_coords: Vec<GeoCoordinate> = route_points
        .iter()
        .filter_map(|&(lat, lon)| GeoCoordinate::new(lat, lon))
        .collect();
    for s in stops {
        if let (Some(lat), Some(lon)) = (s.lat, s.lon)
            && let Some(c) = GeoCoordinate::new(lat, lon)
        {
            all_coords.push(c);
        }
    }
    let mut camera = Camera::fit_viewport(&all_coords, (SNAPSHOT_WIDTH, SNAPSHOT_HEIGHT), 96.0)
        .unwrap_or_default();
    if all_coords.len() == 1 {
        camera.zoom = camera.zoom.min(11.0);
    } else {
        camera.zoom = camera.zoom.min(13.5);
    }

    if let Some(parent) = map_cache_root.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let rendered = render_map_with_options(
        MapRenderOptions {
            width: SNAPSHOT_WIDTH,
            height: SNAPSHOT_HEIGHT,
            camera,
            cache_path: map_cache_root.to_path_buf(),
            cache_capacity: map_cache_bytes,
            online_access,
            theme,
            broker: Some(broker),
            cancel_flag: Some(cancel),
        },
        || cancel.load(Ordering::Acquire),
    )
    .map_err(|e| anyhow::anyhow!("static map basemap render failed: {e}"))?;

    let _cpu = broker
        .acquire(ResourceKind::Cpu, TaskPriority::NearViewport, cancel)
        .context("map snapshot encode cancelled")?;

    // Copy rendered RGBA into a tiny-skia Pixmap (premultiplied alpha).
    let mut pixmap =
        Pixmap::new(SNAPSHOT_WIDTH, SNAPSHOT_HEIGHT).context("cannot allocate map pixmap")?;
    let src_raw = rendered.image.as_raw();
    let dst_raw = pixmap.data_mut();
    for (src_px, dst_px) in src_raw
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst_raw.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = u16::from(src_px[3]);
        dst_px[0] = ((u16::from(src_px[0]) * a + 127) / 255) as u8;
        dst_px[1] = ((u16::from(src_px[1]) * a + 127) / 255) as u8;
        dst_px[2] = ((u16::from(src_px[2]) * a + 127) / 255) as u8;
        dst_px[3] = src_px[3];
    }

    let (cx, cy) = mercator_project(camera.center);
    let world = 256.0 * 2_f64.powf(camera.zoom);
    let project = |lat: f64, lon: f64| -> Option<(f32, f32)> {
        let coord = GeoCoordinate::new(lat, lon)?;
        let (mx, my) = mercator_project(coord);
        let mut dx = mx - cx;
        if dx > 0.5 {
            dx -= 1.0;
        } else if dx < -0.5 {
            dx += 1.0;
        }
        let x = f64::from(SNAPSHOT_WIDTH) * 0.5 + dx * world;
        let y = f64::from(SNAPSHOT_HEIGHT) * 0.5 + (my - cy) * world;
        Some((x as f32, y as f32))
    };

    // Stroke road route polyline (dark casing + bright coral/amber line),
    // unwrapping X relative to previous vertex across the antimeridian.
    if route_points.len() >= 2 {
        let mut pb = PathBuilder::new();
        let mut prev_x: Option<f32> = None;
        let world_f32 = world as f32;
        for &(lat, lon) in route_points {
            if let Some((mut x, y)) = project(lat, lon) {
                if let Some(px) = prev_x {
                    while x - px > world_f32 * 0.5 {
                        x -= world_f32;
                    }
                    while x - px < -world_f32 * 0.5 {
                        x += world_f32;
                    }
                    pb.line_to(x, y);
                } else {
                    pb.move_to(x, y);
                }
                prev_x = Some(x);
            }
        }
        if let Some(path) = pb.finish() {
            let (casing_rgba, route_rgba) = match theme {
                MapTheme::Dark => ([18, 22, 30, 210], [232, 108, 60, 255]),
                MapTheme::Light => ([255, 255, 255, 245], [214, 72, 42, 255]),
            };
            let mut casing_paint = Paint {
                anti_alias: true,
                ..Paint::default()
            };
            casing_paint.set_color(SkiaColor::from_rgba8(
                casing_rgba[0],
                casing_rgba[1],
                casing_rgba[2],
                casing_rgba[3],
            ));
            let casing_stroke = Stroke {
                width: 8.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &path,
                &casing_paint,
                &casing_stroke,
                Transform::identity(),
                None,
            );

            let mut route_paint = Paint {
                anti_alias: true,
                ..Paint::default()
            };
            route_paint.set_color(SkiaColor::from_rgba8(
                route_rgba[0],
                route_rgba[1],
                route_rgba[2],
                route_rgba[3],
            ));
            let route_stroke = Stroke {
                width: 4.5,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(
                &path,
                &route_paint,
                &route_stroke,
                Transform::identity(),
                None,
            );
        }
    }

    // Draw circular stop pins (outer dark halo, crisp white ring, coral/green/blue fill)
    // and collect callout badges to render cleanly without overlapping pins or each other.
    let mut stop_placer =
        crate::map::labels::LabelPlacer::new(SNAPSHOT_WIDTH, SNAPSHOT_HEIGHT, 12.0);
    let mut pending_callouts: Vec<(usize, f32, f32, [u8; 4], String)> = Vec::new();
    for (idx, stop) in stops.iter().enumerate() {
        let (Some(lat), Some(lon)) = (stop.lat, stop.lon) else {
            continue;
        };
        let Some((x, y)) = project(lat, lon) else {
            continue;
        };
        let accent = if idx == 0 {
            [34, 197, 94, 255] // Start: green
        } else if idx + 1 == stops.len() && stops.len() > 1 {
            [239, 68, 68, 255] // End: red
        } else {
            [232, 108, 60, 255] // Mid-stop: amber-coral
        };
        let fill = SkiaColor::from_rgba8(accent[0], accent[1], accent[2], accent[3]);
        let pin_halo = match theme {
            MapTheme::Dark => SkiaColor::from_rgba8(15, 18, 24, 190),
            MapTheme::Light => SkiaColor::from_rgba8(30, 38, 48, 115),
        };
        draw_circle(&mut pixmap, x, y, 12.0, pin_halo);
        draw_circle(
            &mut pixmap,
            x,
            y,
            10.0,
            SkiaColor::from_rgba8(255, 255, 255, 255),
        );
        draw_circle(&mut pixmap, x, y, 7.0, fill);
        stop_placer.reserve(crate::map::labels::LabelRect::new(
            x - 12.0,
            y - 12.0,
            x + 12.0,
            y + 12.0,
        ));
        if (0.0..=SNAPSHOT_WIDTH as f32).contains(&x)
            && (0.0..=SNAPSHOT_HEIGHT as f32).contains(&y)
            && let Some(short_label) = crate::map::labels::concise_stop_callout_label(&stop.label)
        {
            pending_callouts.push((idx, x, y, accent, short_label));
        }
    }

    // Prioritize start & end stop callouts before intermediate waypoints,
    // skipping duplicate identical labels within 36px (e.g. round-trip start/end).
    let last_stop_idx = stops.len().saturating_sub(1);
    pending_callouts.sort_by_key(|(idx, _, _, _, _)| {
        if *idx == 0 {
            0usize
        } else if *idx == last_stop_idx {
            1usize
        } else {
            2 + *idx
        }
    });
    let mut placed_stop_labels: Vec<(String, f32, f32)> = Vec::new();
    for (_, x, y, accent, label) in pending_callouts {
        let lower = label.to_lowercase();
        let dup_near = placed_stop_labels.iter().any(|(prev, px, py)| {
            *prev == lower && {
                let dx = px - x;
                let dy = py - y;
                dx * dx + dy * dy <= 36.0 * 36.0
            }
        });
        if dup_near {
            continue;
        }
        if crate::map::labels::draw_stop_callout_badge(
            &mut pixmap,
            &mut stop_placer,
            x,
            y,
            &label,
            accent,
            theme,
        ) {
            placed_stop_labels.push((lower, x, y));
        }
    }

    // Convert premultiplied RGBA pixmap -> RGB8 JPEG.
    let mut rgb = Vec::with_capacity((SNAPSHOT_WIDTH * SNAPSHOT_HEIGHT * 3) as usize);
    for px in pixmap.data().as_chunks::<4>().0 {
        rgb.push(px[0]);
        rgb.push(px[1]);
        rgb.push(px[2]);
    }
    let mut jpeg_bytes = Vec::with_capacity(96 * 1024);
    {
        let mut writer = BufWriter::new(&mut jpeg_bytes);
        let mut enc = JpegEncoder::new_with_quality(&mut writer, 88);
        enc.encode(
            &rgb,
            SNAPSHOT_WIDTH,
            SNAPSHOT_HEIGHT,
            image::ExtendedColorType::Rgb8,
        )?;
        std::io::Write::flush(&mut writer)?;
    }
    Ok(jpeg_bytes)
}

/// Renders a 4:3 (`1200×900`) static map snapshot stroking the route polyline
/// and stop pins on top of Rekesz's vector/Natural-Earth basemap renderer,
/// writing an atomic JPEG to `output_jpg`.
#[allow(clippy::too_many_arguments)]
pub fn render_story_map_snapshot(
    route_points: &[(f64, f64)],
    stops: &[MapStop],
    output_jpg: &Path,
    map_cache_root: &Path,
    map_cache_bytes: u64,
    theme: MapTheme,
    online_access: Option<OnlineMapAccess>,
    broker: &ResourceBroker,
    cancel: &AtomicBool,
) -> Result<()> {
    let jpeg_bytes = render_story_map_snapshot_jpeg_bytes(
        route_points,
        stops,
        map_cache_root,
        map_cache_bytes,
        theme,
        online_access,
        broker,
        cancel,
    )?;

    let _io = broker
        .acquire(ResourceKind::DiskIo, TaskPriority::Visible, cancel)
        .context("map snapshot write cancelled")?;
    if let Some(parent) = output_jpg.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic(output_jpg, &jpeg_bytes)
}

fn draw_circle(pixmap: &mut Pixmap, cx: f32, cy: f32, r: f32, color: SkiaColor) {
    if let Some(path) = PathBuilder::from_circle(cx, cy, r) {
        let mut paint = Paint {
            anti_alias: true,
            ..Paint::default()
        };
        paint.set_color(color);
        pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn extract_lon_lat_pairs(coords: &[serde_json::Value]) -> Vec<(f64, f64)> {
    coords
        .iter()
        .filter_map(|item| {
            let arr = item.as_array()?;
            let lon = arr.first()?.as_f64()?;
            let lat = arr.get(1)?.as_f64()?;
            (lat.is_finite()
                && lon.is_finite()
                && (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon))
            .then_some((lat, lon))
        })
        .collect()
}

fn polyline_distance_km(points: &[(f64, f64)]) -> f64 {
    points
        .windows(2)
        .map(|w| haversine_km(w[0].0, w[0].1, w[1].0, w[1].1))
        .sum()
}

fn compute_bounds(route_points: &[(f64, f64)], stops: &[MapStop]) -> Option<MapBounds> {
    let mut min_lat = f64::INFINITY;
    let mut max_lat = f64::NEG_INFINITY;
    let mut min_lon = f64::INFINITY;
    let mut max_lon = f64::NEG_INFINITY;
    let mut count = 0usize;

    for &(lat, lon) in route_points {
        min_lat = min_lat.min(lat);
        max_lat = max_lat.max(lat);
        min_lon = min_lon.min(lon);
        max_lon = max_lon.max(lon);
        count += 1;
    }
    for s in stops {
        if let (Some(lat), Some(lon)) = (s.lat, s.lon) {
            min_lat = min_lat.min(lat);
            max_lat = max_lat.max(lat);
            min_lon = min_lon.min(lon);
            max_lon = max_lon.max(lon);
            count += 1;
        }
    }
    if count > 0 {
        Some(MapBounds {
            min_lat,
            min_lon,
            max_lat,
            max_lon,
        })
    } else {
        None
    }
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
}

fn shared_http_client(_access: OnlineMapAccess) -> Result<&'static reqwest::blocking::Client> {
    SHARED_HTTP_CLIENT
        .get_or_init(|| {
            reqwest::blocking::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|e| format!("cannot initialize routing HTTP client: {e}"))
        })
        .as_ref()
        .map_err(|msg| anyhow::anyhow!("{msg}"))
}

fn read_bounded_body(mut resp: reqwest::blocking::Response) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let mut buf = Vec::new();
    let mut limited = resp.by_ref().take((MAX_HTTP_RESPONSE_BYTES + 1) as u64);
    limited.read_to_end(&mut buf)?;
    if buf.len() > MAX_HTTP_RESPONSE_BYTES {
        bail!("routing response exceeds size limit");
    }
    Ok(buf)
}

fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Serialize, Deserialize, Default)]
struct GeocodeCacheFile {
    entries: HashMap<String, (f64, f64)>,
}

fn load_geocode_cache(path: &Path) -> HashMap<String, (f64, f64)> {
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<GeocodeCacheFile>(&bytes).ok())
        .map(|f| f.entries)
        .unwrap_or_default()
}

fn save_geocode_cache(path: &Path, entries: &HashMap<String, (f64, f64)>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec(&GeocodeCacheFile {
        entries: entries.clone(),
    })?;
    write_atomic(path, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn parses_photon_and_nominatim_geocoder_responses() {
        let photon =
            br#"{"features":[{"geometry":{"type":"Point","coordinates":[11.835,46.5405]}}]}"#;
        let (lat, lon) = parse_photon_response(photon).unwrap().unwrap();
        assert!((lat - 46.5405).abs() < 1e-6);
        assert!((lon - 11.835).abs() < 1e-6);

        let nominatim = br#"[{"lat":"47.2692","lon":"11.4041"}]"#;
        let (lat, lon) = parse_nominatim_response(nominatim).unwrap().unwrap();
        assert!((lat - 47.2692).abs() < 1e-6);
        assert!((lon - 11.4041).abs() < 1e-6);

        assert_eq!(
            parse_direct_lat_lon("46.5405, 11.8350"),
            Some((46.5405, 11.835))
        );
        assert_eq!(parse_direct_lat_lon("95.0, 11.0"), None);
    }

    #[test]
    fn parses_osrm_ors_valhalla_and_graphhopper_routes() {
        let osrm = br#"{"routes":[{"distance":125400.0,"duration":7200.0,"geometry":{"type":"LineString","coordinates":[[11.4,47.26],[11.6,46.9],[11.83,46.54]]}}]}"#;
        let r = parse_osrm_route_response(osrm).unwrap();
        assert_eq!(r.points.len(), 3);
        assert!((r.distance_meters - 125_400.0).abs() < 1.0);
        assert!((r.duration_seconds - 7200.0).abs() < 0.1);

        let ors = br#"{"features":[{"properties":{"summary":{"distance":84000.0,"duration":5400.0}},"geometry":{"type":"LineString","coordinates":[[11.4,47.26],[11.83,46.54]]}}]}"#;
        let r = parse_ors_geojson_response(ors).unwrap();
        assert_eq!(r.points.len(), 2);
        assert!((r.distance_meters - 84_000.0).abs() < 1.0);
        assert!((r.duration_seconds - 5400.0).abs() < 0.1);

        let gh = br#"{"paths":[{"distance":52000.0,"time":3600000.0,"points":{"type":"LineString","coordinates":[[11.4,47.26],[11.83,46.54]]}}]}"#;
        let r = parse_graphhopper_route_response(gh).unwrap();
        assert_eq!(r.points.len(), 2);
        assert!((r.distance_meters - 52_000.0).abs() < 1.0);
        assert!((r.duration_seconds - 3600.0).abs() < 0.1);
    }

    #[test]
    fn parses_gpx_and_simplifies_polyline_with_douglas_peucker() {
        let gpx = r#"<?xml version="1.0" encoding="UTF-8"?>
<gpx version="1.1">
  <trk><name>Stelvio</name><trkseg>
    <trkpt lat="46.5286" lon="10.4531"><ele>2757</ele></trkpt>
    <trkpt lat="46.5300" lon="10.4550"></trkpt>
    <trkpt lat="46.5350" lon="10.4600"></trkpt>
    <trkpt lat="46.5800" lon="10.5200"></trkpt>
  </trkseg></trk>
</gpx>"#;
        let (pts, dist) = parse_gpx_track(gpx).unwrap();
        assert_eq!(pts.len(), 4);
        assert!(dist > 5.0 && dist < 15.0);

        let line: Vec<(f64, f64)> = (0..100).map(|i| (46.0 + i as f64 * 0.001, 11.0)).collect();
        let simp = simplify_route_dp(&line, 0.0001);
        assert_eq!(simp.len(), 2);
        assert_eq!(simp[0], line[0]);
        assert_eq!(simp[1], line[99]);

        // Budget simplification guarantees <= max_points even on noisy tracks.
        let zigzag: Vec<(f64, f64)> = (0..200)
            .map(|i| {
                let lat = 46.0 + i as f64 * 0.01;
                let lon = 11.0 + if i % 2 == 0 { 0.5 } else { -0.5 };
                (lat, lon)
            })
            .collect();
        let capped = simplify_route_for_budget(&zigzag, 12);
        assert!(capped.len() <= 12);
        assert_eq!(capped[0], zigzag[0]);
        assert_eq!(*capped.last().unwrap(), *zigzag.last().unwrap());

        // Hostile polyline6 varint shift overflow is rejected cleanly without panicking.
        assert!(decode_polyline6("~~~~~~~~~~~~~~~~~~~~~~~~~").is_err());
    }

    #[test]
    fn renders_offline_static_map_snapshot_jpeg_with_route_and_pins() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tempfile::tempdir().unwrap();
        let out = tmp.path().join("maps/route.jpg");
        let pts = vec![(47.2692, 11.4041), (46.9000, 11.6000), (46.5405, 11.8350)];
        let stops = vec![
            MapStop {
                label: "Innsbruck".to_owned(),
                lat: Some(47.2692),
                lon: Some(11.4041),
            },
            MapStop {
                label: "Cortina".to_owned(),
                lat: Some(46.5405),
                lon: Some(11.8350),
            },
        ];
        let broker = ResourceBroker::new(2, 1, 2);
        let cancel = AtomicBool::new(false);
        render_story_map_snapshot(
            &pts,
            &stops,
            &out,
            &cache.path().join("ambient.sqlite3"),
            16 * 1024 * 1024,
            MapTheme::Light,
            None, // offline Natural Earth basemap!
            &broker,
            &cancel,
        )
        .unwrap();

        let bytes = fs::read(&out).unwrap();
        assert!(bytes.len() > 2000);
        assert_eq!(&bytes[..2], &[0xFF, 0xD8]); // Valid JPEG SOI
        assert_eq!(
            image::image_dimensions(&out).unwrap(),
            (SNAPSHOT_WIDTH, SNAPSHOT_HEIGHT)
        );
    }
}
