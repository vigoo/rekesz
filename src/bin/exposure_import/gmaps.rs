//! Google Maps embed `pb=` protobuf-tree parser and Exposure HTML-to-Markdown
//! converter.

use anyhow::{Result, bail};
use rekesz::stories::{MapStop, RouteProfile};

/// Decoded geography from a Google Maps `https://www.google.com/maps/embed?pb=...` iframe.
#[derive(Clone, Debug, PartialEq)]
pub enum ParsedGoogleMap {
    RoadRoute {
        stops: Vec<MapStop>,
        profile: RouteProfile,
    },
    AreaView {
        center_lat: f64,
        center_lon: f64,
        zoom: f64,
        pins: Vec<MapStop>,
    },
}

/// One node in Google's `!{field_id}{type_char}{value}` serialization.
#[derive(Clone, Debug)]
enum PbNode {
    Message {
        field: u32,
        children: Vec<PbNode>,
    },
    Scalar {
        field: u32,
        kind: char,
        value: String,
    },
}

/// Parses a Google Maps embed iframe HTML snippet or `src` URL into either a
/// multi-stop [`ParsedGoogleMap::RoadRoute`] or [`ParsedGoogleMap::AreaView`].
pub fn parse_google_maps_embed(html_or_url: &str) -> Result<ParsedGoogleMap> {
    let iframe_srcs = extract_iframe_srcs(html_or_url);
    let raw_url = iframe_srcs
        .iter()
        .copied()
        .find(|s| {
            let lower = s.to_ascii_lowercase();
            lower.contains("pb=") || lower.contains("/maps/embed")
        })
        .or_else(|| iframe_srcs.first().copied())
        .or_else(|| find_src_attr(html_or_url))
        .unwrap_or(html_or_url);
    let url = decode_html_entities(raw_url);
    let pb = extract_pb_param(&url)
        .ok_or_else(|| anyhow::anyhow!("Google Maps embed URL is missing `pb=` parameter"))?;

    let tokens: Vec<&str> = pb.split('!').filter(|t| !t.is_empty()).collect();
    let mut cursor = 0usize;
    let mut roots = Vec::new();
    while cursor < tokens.len() {
        roots.push(parse_pb_node(&tokens, &mut cursor)?);
    }

    // Look for a route container (field 4 inside root field 1, containing !3e<mode>
    // and repeated !4m<n> waypoint messages).
    let mut travel_mode: Option<u32> = None;
    let mut stops: Vec<MapStop> = Vec::new();
    let mut view_center: Option<(f64, f64, f64)> = None; // (lat, lon, distance_m)
    let mut pin_stops: Vec<MapStop> = Vec::new();

    for root in &roots {
        if let PbNode::Message {
            field: 1, children, ..
        } = root
        {
            for child in children {
                match child {
                    // Viewport camera: !1m12!1m3!1d<dist>!2d<lon>!3d<lat>...
                    PbNode::Message {
                        field: 1,
                        children: cam_children,
                    } => {
                        if let Some(center) = extract_viewport_center(cam_children) {
                            view_center = Some(center);
                        }
                    }
                    // Directions / Route block: !4m<n>!3e<mode>!4m5...!4m5...
                    PbNode::Message {
                        field: 4,
                        children: route_children,
                    } => {
                        for rc in route_children {
                            match rc {
                                PbNode::Scalar {
                                    field: 3,
                                    kind: 'e',
                                    value,
                                } => {
                                    travel_mode = value.parse::<u32>().ok();
                                }
                                PbNode::Message {
                                    field: 4,
                                    children: wp_children,
                                } => {
                                    if let Some(stop) = extract_waypoint(wp_children) {
                                        stops.push(stop);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    // Single place / pin block: !1m18... or !3m... containing place name/coords
                    PbNode::Message {
                        field: 3,
                        children: place_children,
                    } => {
                        if let Some(pin) = extract_place_pin(place_children) {
                            pin_stops.push(pin);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    if stops.len() >= 2 {
        let profile = match travel_mode {
            Some(1) => RouteProfile::Cycling,
            Some(2) => RouteProfile::Walking,
            // 0 = driving, 3 = transit (fallback driving), 6 = driving/auto
            _ => RouteProfile::Driving,
        };
        return Ok(ParsedGoogleMap::RoadRoute { stops, profile });
    }

    if let Some((center_lat, center_lon, distance_m)) = view_center {
        let mut pins = if !stops.is_empty() { stops } else { pin_stops };
        if pins.is_empty() {
            pins.push(MapStop {
                label: format!("{center_lat:.4}, {center_lon:.4}"),
                lat: Some(center_lat),
                lon: Some(center_lon),
            });
        }
        let zoom = distance_meters_to_zoom(distance_m, center_lat);
        return Ok(ParsedGoogleMap::AreaView {
            center_lat,
            center_lon,
            zoom,
            pins,
        });
    }

    bail!("could not extract route stops or map center from Google Maps `pb=` payload");
}

const MAX_PB_DEPTH: usize = 64;

fn parse_pb_node(tokens: &[&str], cursor: &mut usize) -> Result<PbNode> {
    parse_pb_node_depth(tokens, cursor, 0)
}

fn parse_pb_node_depth(tokens: &[&str], cursor: &mut usize, depth: usize) -> Result<PbNode> {
    if depth > MAX_PB_DEPTH {
        bail!("Google Maps pb nesting depth exceeded limit ({MAX_PB_DEPTH})");
    }
    if *cursor >= tokens.len() {
        bail!("unexpected end of Google Maps pb payload");
    }
    let token = tokens[*cursor];
    *cursor += 1;

    let type_pos = token
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| anyhow::anyhow!("malformed pb token: {token:?}"))?;
    let field: u32 = token[..type_pos]
        .parse()
        .map_err(|_| anyhow::anyhow!("invalid pb field number in {token:?}"))?;
    let mut chars = token[type_pos..].chars();
    let kind = chars
        .next()
        .ok_or_else(|| anyhow::anyhow!("missing pb type in {token:?}"))?;
    let rest = chars.as_str();

    if kind == 'm' {
        let descendant_count: usize = rest
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid pb message length in {token:?}"))?;
        let end_target = (*cursor).saturating_add(descendant_count).min(tokens.len());
        let mut children = Vec::new();
        while *cursor < end_target {
            children.push(parse_pb_node_depth(tokens, cursor, depth + 1)?);
        }
        Ok(PbNode::Message { field, children })
    } else {
        Ok(PbNode::Scalar {
            field,
            kind,
            value: rest.to_owned(),
        })
    }
}

fn extract_viewport_center(children: &[PbNode]) -> Option<(f64, f64, f64)> {
    for node in children {
        if let PbNode::Message {
            field: 1,
            children: sub,
        } = node
        {
            let mut dist = None;
            let mut lon = None;
            let mut lat = None;
            for leaf in sub {
                if let PbNode::Scalar {
                    field,
                    kind: 'd',
                    value,
                } = leaf
                {
                    match field {
                        1 => dist = value.parse::<f64>().ok(),
                        2 => lon = value.parse::<f64>().ok(),
                        3 => lat = value.parse::<f64>().ok(),
                        _ => {}
                    }
                }
            }
            if let (Some(lat), Some(lon), Some(dist)) = (lat, lon, dist)
                && (-90.0..=90.0).contains(&lat)
                && (-180.0..=180.0).contains(&lon)
            {
                return Some((lat, lon, dist));
            }
        }
    }
    None
}

fn extract_waypoint(children: &[PbNode]) -> Option<MapStop> {
    let mut name: Option<String> = None;
    let mut lat: Option<f64> = None;
    let mut lon: Option<f64> = None;

    for node in children {
        match node {
            PbNode::Scalar {
                field: 2,
                kind: 's',
                value,
            } => {
                let decoded = percent_decode_plus(value);
                if !decoded.trim().is_empty() {
                    name = Some(decoded.trim().to_owned());
                }
            }
            PbNode::Scalar {
                field: 2,
                kind: 'z',
                value,
            } => {
                if let Some(decoded) = decode_urlsafe_base64_utf8(value)
                    && !decoded.trim().is_empty()
                {
                    name = Some(decoded.trim().to_owned());
                }
            }
            PbNode::Message {
                field: 3,
                children: coord_children,
            } => {
                for c in coord_children {
                    if let PbNode::Scalar {
                        field,
                        kind: 'd',
                        value,
                    } = c
                    {
                        match field {
                            1 => lat = value.parse::<f64>().ok(),
                            2 => lon = value.parse::<f64>().ok(),
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }

    match (lat, lon) {
        (Some(lat), Some(lon))
            if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) =>
        {
            let label = name.unwrap_or_else(|| format!("{lat:.4}, {lon:.4}"));
            Some(MapStop {
                label,
                lat: Some(lat),
                lon: Some(lon),
            })
        }
        _ => name.map(|label| MapStop {
            label,
            lat: None,
            lon: None,
        }),
    }
}

fn extract_place_pin(children: &[PbNode]) -> Option<MapStop> {
    extract_place_pin_depth(children, 0)
}

fn extract_place_pin_depth(children: &[PbNode], depth: usize) -> Option<MapStop> {
    if depth > MAX_PB_DEPTH {
        return None;
    }
    let mut name: Option<String> = None;
    let mut lat: Option<f64> = None;
    let mut lon: Option<f64> = None;
    let mut nested_found: Option<MapStop> = None;
    for node in children {
        match node {
            PbNode::Scalar {
                field: 2,
                kind: 's',
                value,
            } => {
                let decoded = percent_decode_plus(value);
                if !decoded.trim().is_empty() {
                    name = Some(decoded.trim().to_owned());
                }
            }
            PbNode::Scalar {
                field: 2,
                kind: 'z',
                value,
            } => {
                if let Some(decoded) = decode_urlsafe_base64_utf8(value)
                    && !decoded.trim().is_empty()
                {
                    name = Some(decoded.trim().to_owned());
                }
            }
            PbNode::Scalar {
                field: 3,
                kind: 'd',
                value,
            } => lat = value.parse().ok(),
            PbNode::Scalar {
                field: 4,
                kind: 'd',
                value,
            } => lon = value.parse().ok(),
            PbNode::Message { children: sub, .. } if nested_found.is_none() => {
                nested_found = extract_place_pin_depth(sub, depth + 1);
            }
            _ => {}
        }
    }
    if let (Some(lat), Some(lon)) = (lat, lon)
        && (-90.0..=90.0).contains(&lat)
        && (-180.0..=180.0).contains(&lon)
    {
        return Some(MapStop {
            label: name.unwrap_or_else(|| format!("{lat:.4}, {lon:.4}")),
            lat: Some(lat),
            lon: Some(lon),
        });
    }
    if let Some(mut pin) = nested_found {
        if let Some(n) = name
            && pin.label.contains(',')
            && pin.label.split_once(',').is_some_and(|(a, b)| {
                a.trim().parse::<f64>().is_ok() && b.trim().parse::<f64>().is_ok()
            })
        {
            pin.label = n;
        }
        return Some(pin);
    }
    None
}

/// Converts Google Maps embed viewport camera distance (`!1d<meters>`) into a
/// Web Mercator zoom level suitable for Rekesz's AreaPins map.
fn distance_meters_to_zoom(distance_m: f64, lat_deg: f64) -> f64 {
    if !distance_m.is_finite() || distance_m <= 1.0 {
        return 10.0;
    }
    // Empirically, Google's embed `!1d` approximates the camera altitude/span
    // where ~100km corresponds to zoom ~9-10 at mid-latitudes.
    let cos_lat = lat_deg.to_radians().cos().abs().max(0.1);
    let meters_per_world = 40_075_016.686 * cos_lat;
    let zoom = (meters_per_world / (distance_m * 1.6)).log2();
    zoom.clamp(2.0, 16.0)
}

/// Extracts the `src` attributes of all `<iframe ...>` tags in `html`, respecting
/// tag boundaries and quoted attributes containing `>`.
pub fn extract_iframe_srcs(html: &str) -> Vec<&str> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut srcs = Vec::new();
    let mut search_iframe = 0usize;
    while let Some(rel) = lower[search_iframe..].find("<iframe") {
        let start = search_iframe + rel;
        let after_name = start + "<iframe".len();
        let boundary_ok = after_name < bytes.len()
            && (bytes[after_name].is_ascii_whitespace()
                || bytes[after_name] == b'>'
                || bytes[after_name] == b'/');
        if !boundary_ok {
            search_iframe = after_name;
            continue;
        }
        let Some(tag_end) = find_html_tag_end(html, start) else {
            break;
        };
        let tag = &html[start..=tag_end];
        if let Some(src) = find_src_attr(tag).filter(|s| !s.trim().is_empty()) {
            srcs.push(src);
        }
        search_iframe = tag_end + 1;
    }
    srcs
}

pub fn extract_iframe_src(html: &str) -> Option<&str> {
    extract_iframe_srcs(html)
        .into_iter()
        .next()
        .or_else(|| find_src_attr(html))
}

fn find_html_tag_end(html: &str, start: usize) -> Option<usize> {
    let bytes = html.as_bytes();
    let mut quote: Option<u8> = None;
    for (idx, &b) in bytes.iter().enumerate().skip(start + 1) {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            return Some(idx);
        }
    }
    None
}

fn find_src_attr(html: &str) -> Option<&str> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find("src=") {
        let idx = search + rel;
        let boundary_ok =
            idx == 0 || bytes[idx - 1].is_ascii_whitespace() || bytes[idx - 1] == b'<';
        if boundary_ok {
            let after = &html[idx + 4..];
            if let Some(&quote) = after.as_bytes().first() {
                if quote == b'"' || quote == b'\'' {
                    let rest = &after[1..];
                    if let Some(end) = rest.find(quote as char) {
                        return Some(&rest[..end]);
                    }
                } else {
                    let end = after
                        .find(|c: char| c.is_whitespace() || c == '>')
                        .unwrap_or(after.len());
                    return Some(&after[..end]);
                }
            }
        }
        search = idx + 4;
    }
    None
}

fn extract_pb_param(url: &str) -> Option<&str> {
    let without_frag = url.split('#').next().unwrap_or(url);
    let (_, query) = without_frag.split_once('?')?;
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("pb=") {
            return Some(val);
        }
    }
    None
}

/// Decodes percent-encoding (treating `+` as space, matching Google Maps `!2s`).
pub fn percent_decode_plus(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_urlsafe_base64_utf8(input: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(input.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        if b == b'=' {
            break;
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a' + 26) as u32,
            b'0'..=b'9' => (b - b'0' + 52) as u32,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | val;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buf.push(((acc >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(buf).ok()
}

/// Decodes common HTML character references (`&amp;`, `&lt;`, `&gt;`, `&quot;`,
/// `&#39;`, `&nbsp;`, numeric `&#NNN;` and `&#xHHH;`).
pub fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp + 1..];
        if let Some(semi) = rest.find(';') {
            let entity = &rest[..semi];
            let decoded = match entity {
                "amp" => Some("&".to_owned()),
                "lt" => Some("<".to_owned()),
                "gt" => Some(">".to_owned()),
                "quot" => Some("\"".to_owned()),
                "apos" => Some("'".to_owned()),
                "nbsp" => Some(" ".to_owned()),
                "ndash" => Some("\u{2013}".to_owned()),
                "mdash" => Some("\u{2014}".to_owned()),
                "lsquo" => Some("\u{2018}".to_owned()),
                "rsquo" => Some("\u{2019}".to_owned()),
                "ldquo" => Some("\u{201C}".to_owned()),
                "rdquo" => Some("\u{201D}".to_owned()),
                "hellip" => Some("\u{2026}".to_owned()),
                s if s.starts_with("#x") || s.starts_with("#X") => u32::from_str_radix(&s[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                s if s.starts_with('#') => s[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(&ch);
                rest = &rest[semi + 1..];
                continue;
            }
        }
        out.push('&');
    }
    out.push_str(rest);
    out
}

/// Converts Exposure Quill rich-text HTML (`<p>`, `<em>`, `<strong>`, `<a href>`,
/// `<br>`, `<span>`) into clean Rekesz Story Markdown.
///
/// Returns `None` if the resulting text is empty (e.g. `<p><br></p>`).
pub fn html_to_markdown(html: &str) -> Option<String> {
    let mut out = String::with_capacity(html.len());
    let mut link_stack: Vec<String> = Vec::new();
    let mut blockquote_depth = 0usize;
    let mut i = 0usize;
    let bytes = html.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(close_rel) = html[i..].find('>')
        {
            let tag_raw = &html[i + 1..i + close_rel];
            let tag_trim = tag_raw.trim();
            let is_closing = tag_trim.starts_with('/');
            let name_part = tag_trim
                .trim_start_matches('/')
                .split(|c: char| c.is_whitespace() || c == '/')
                .next()
                .unwrap_or("")
                .to_ascii_lowercase();

            match (name_part.as_str(), is_closing) {
                ("blockquote", false) => {
                    blockquote_depth += 1;
                    if !out.is_empty() && !out.ends_with("\n\n") {
                        while out.ends_with('\n') {
                            out.pop();
                        }
                        out.push_str("\n\n");
                    }
                    out.push_str("> ");
                }
                ("blockquote", true) => {
                    blockquote_depth = blockquote_depth.saturating_sub(1);
                    if !out.is_empty() && !out.ends_with("\n\n") {
                        while out.ends_with('\n') {
                            out.pop();
                        }
                        out.push_str("\n\n");
                    }
                }
                ("p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                    if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with("> ") {
                        while out.ends_with('\n') {
                            out.pop();
                        }
                        out.push_str("\n\n");
                    }
                    if blockquote_depth > 0 && !out.ends_with("> ") {
                        out.push_str("> ");
                    }
                }
                ("p" | "div" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => {
                    if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with("> ") {
                        while out.ends_with('\n') {
                            out.pop();
                        }
                        out.push_str("\n\n");
                    }
                }
                ("li", false) => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                    out.push_str("- ");
                }
                ("li", true) => {
                    if !out.is_empty() && !out.ends_with('\n') {
                        out.push('\n');
                    }
                }
                ("br", false) => {
                    if !out.ends_with("\n\n") && !out.is_empty() && !out.ends_with("> ") {
                        out.push('\n');
                        if blockquote_depth > 0 {
                            out.push_str("> ");
                        }
                    }
                }
                ("strong" | "b", _) => out.push_str("**"),
                ("em" | "i", _) => out.push('*'),
                ("a", false) => {
                    let href = extract_attr(tag_raw, "href").unwrap_or_default();
                    let href = decode_html_entities(&href);
                    out.push('[');
                    link_stack.push(href);
                }
                ("a", true) => {
                    if let Some(href) = link_stack.pop() {
                        if href.is_empty() {
                            out.push(']');
                        } else {
                            out.push_str("](");
                            out.push_str(&href);
                            out.push(')');
                        }
                    }
                }
                _ => {}
            }
            i += close_rel + 1;
            continue;
        }

        // Handle unclosed '<' (e.g. "<p>2 < 3") without spinning forever.
        if bytes[i] == b'<' {
            out.push('<');
            i += 1;
            continue;
        }

        let next_tag = html[i..].find('<').map_or(html.len(), |p| i + p);
        let text = decode_html_entities(&html[i..next_tag]).replace('\u{00A0}', " ");
        out.push_str(&text);
        i = next_tag;
    }

    // Normalize paragraphs: trim trailing whitespace on lines, drop empty or quote-marker-only lines.
    let paragraphs: Vec<String> = out
        .split("\n\n")
        .map(|p| {
            p.lines()
                .map(str::trim)
                .filter(|l| !l.trim_start_matches('>').trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|p| !p.is_empty())
        .collect();

    if paragraphs.is_empty() {
        None
    } else {
        Some(paragraphs.join("\n\n"))
    }
}

fn extract_attr(tag_inner: &str, attr_name: &str) -> Option<String> {
    let lower = tag_inner.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = format!("{attr_name}=");
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(&needle) {
        let idx = search + rel;
        let boundary_ok = idx == 0 || bytes[idx - 1].is_ascii_whitespace();
        if boundary_ok {
            let after = &tag_inner[idx + needle.len()..];
            let first = after.as_bytes().first().copied()?;
            if first == b'"' || first == b'\'' {
                let rest = &after[1..];
                let end = rest.find(first as char)?;
                return Some(rest[..end].to_owned());
            }
            let end = after
                .find(|c: char| c.is_whitespace() || c == '/')
                .unwrap_or(after.len());
            return Some(after[..end].to_owned());
        }
        search = idx + needle.len();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_r::test;

    #[test]
    fn parses_multi_stop_google_maps_route_including_base64_and_coord_only_stops() {
        let html = r#"<iframe src="https://www.google.com/maps/embed?pb=!1m38!1m12!1m3!1d1378707.529!2d16.142!3d47.552!2m3!1f0!2f0!3f0!3m2!1i1024!2i768!4f13.1!4m23!3e0!4m3!3m2!1d47.8028!2d19.1775!4m5!1s0x47402!2zR8O2c2NoZW5lbiwgU3bDoWpj!3m2!1d46.6681!2d8.5895!4m5!1s0x1234!2sSopron%2C%20Hungary!3m2!1d47.6817!2d16.5845!5e0"></iframe>"#;
        let parsed = parse_google_maps_embed(html).unwrap();
        match parsed {
            ParsedGoogleMap::RoadRoute { stops, profile } => {
                assert_eq!(profile, RouteProfile::Driving);
                assert_eq!(stops.len(), 3);
                assert_eq!(stops[0].lat, Some(47.8028));
                assert_eq!(stops[0].lon, Some(19.1775));
                assert_eq!(stops[1].label, "Göschenen, Svájc");
                assert_eq!(stops[2].label, "Sopron, Hungary");
            }
            other => panic!("expected RoadRoute, got {other:?}"),
        }
    }

    #[test]
    fn parses_route_with_html_entity_apostrophe_in_stop_name() {
        let html = r#"<iframe src="https://www.google.com/maps/embed?pb=!1m34!1m12!1m3!1d745285.56!2d12.08!3d43.14!2m3!1f0!2f0!3f0!3m2!1i1024!2i768!4f13.1!4m19!3e0!4m5!1s0x132f!2sPoggio%20Picenze%2C%20L&#39;Aquila!3m2!1d42.3221785!2d13.5420779!4m5!1s0x132e!2sTerni!3m2!1d42.5636168!2d12.6426604!4m5!1s0x132c!2sSan%20Marino!3m2!1d43.94236!2d12.457777!5e0"></iframe>"#;
        let parsed = parse_google_maps_embed(html).unwrap();
        match parsed {
            ParsedGoogleMap::RoadRoute { stops, profile } => {
                assert_eq!(profile, RouteProfile::Driving);
                assert_eq!(stops.len(), 3);
                assert_eq!(stops[0].label, "Poggio Picenze, L'Aquila");
                assert_eq!(stops[1].label, "Terni");
                assert_eq!(stops[2].label, "San Marino");
            }
            other => panic!("expected RoadRoute, got {other:?}"),
        }
    }

    #[test]
    fn parses_area_view_google_maps_embed() {
        let html = r#"<iframe src="https://www.google.com/maps/embed?pb=!1m14!1m12!1m3!1d96849.87833451641!2d14.4625613416573!3d40.66165727517424!2m3!1f0!2f0!3f0!3m2!1i1024!2i768!4f13.1!5e0"></iframe>"#;
        let parsed = parse_google_maps_embed(html).unwrap();
        match parsed {
            ParsedGoogleMap::AreaView {
                center_lat,
                center_lon,
                zoom,
                pins,
            } => {
                assert!((center_lat - 40.661657).abs() < 1e-4);
                assert!((center_lon - 14.462561).abs() < 1e-4);
                assert!((7.0..=11.0).contains(&zoom));
                assert_eq!(pins.len(), 1);
            }
            other => panic!("expected AreaView, got {other:?}"),
        }
    }

    #[test]
    fn converts_exposure_html_to_clean_markdown() {
        assert_eq!(html_to_markdown("<p style=\"\"><br></p>"), None);
        let md = html_to_markdown(
            r#"<p>Hello <strong>world</strong> &amp; <em>friends</em>.</p><p>Visit <a href="https://example.com">here</a>!</p>"#,
        )
        .unwrap();
        assert_eq!(
            md,
            "Hello **world** & *friends*.\n\nVisit [here](https://example.com)!"
        );
        // Must not infinite-loop on unclosed '<' and must ignore data-src before src=.
        assert_eq!(
            html_to_markdown("<p>2 < 3 and unclosed <span").as_deref(),
            Some("2 < 3 and unclosed <span")
        );
        assert_eq!(
            extract_iframe_src(
                r#"<iframe data-src="wrong" src="https://example.com/ok"></iframe>"#
            ),
            Some("https://example.com/ok")
        );
        // Must prefer explicit <iframe> src over an earlier <script src=...> or <img src=...>.
        assert_eq!(
            extract_iframe_src(
                r#"<script src="https://cdn.example/widget.js"></script><iframe src="https://www.google.com/maps/embed?pb=!1m1"></iframe>"#
            ),
            Some("https://www.google.com/maps/embed?pb=!1m1")
        );
        // Nested <p> inside <blockquote>, multi-paragraph, <br>, and empty blockquotes.
        assert_eq!(
            html_to_markdown("<blockquote><p>Quoted line</p></blockquote>").as_deref(),
            Some("> Quoted line")
        );
        assert_eq!(
            html_to_markdown("<blockquote><p>First</p><p>Second</p></blockquote>").as_deref(),
            Some("> First\n\n> Second")
        );
        assert_eq!(
            html_to_markdown("<blockquote>Line 1<br>Line 2</blockquote>").as_deref(),
            Some("> Line 1\n> Line 2")
        );
        assert_eq!(
            html_to_markdown("<blockquote><p><br></p></blockquote>"),
            None
        );
        // Quoted '>' inside an attribute and multiple iframes (e.g. analytics before Maps).
        assert_eq!(
            extract_iframe_srcs(
                r#"<iframe title="A > B" src="https://pixel.example/t"></iframe><iframe src="https://www.google.com/maps/embed?pb=!1m1"></iframe>"#
            ),
            vec![
                "https://pixel.example/t",
                "https://www.google.com/maps/embed?pb=!1m1"
            ]
        );
        // Deeply nested pb payload must fail cleanly instead of overflowing the stack.
        let deep = format!(
            r#"<iframe src="https://www.google.com/maps/embed?pb={}"></iframe>"#,
            "!1m200".repeat(120)
        );
        assert!(parse_google_maps_embed(&deep).is_err());
    }
}
