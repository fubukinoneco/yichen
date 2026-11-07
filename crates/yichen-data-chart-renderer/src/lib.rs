//! Private, one-shot offline chart renderer protocol. No application identity or tools.
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

pub type Result<T> = std::result::Result<T, &'static str>;
pub const MAX_REQUEST: u64 = 32 * 1024;
pub const MAX_DOCUMENT: u64 = 32 * 1024 * 1024;
pub const MAX_IMAGE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_IMAGE_EDGE: u32 = 16384;
pub const MAX_IMAGE_PIXELS: u64 = 64 * 1024 * 1024;

pub fn raster_budget(width: u32, height: u32) -> Result<(u32, u32)> {
    let width = width.checked_mul(2).ok_or("render/size")?;
    let height = height.checked_mul(2).ok_or("render/size")?;
    if width == 0
        || height == 0
        || width > MAX_IMAGE_EDGE
        || height > MAX_IMAGE_EDGE
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
    {
        return Err("render/size");
    }
    Ok((width, height))
}

pub fn document_policy(document: &[u8]) -> Result<String> {
    let text = std::str::from_utf8(document).map_err(|_| "request/document")?;
    let marker = "<meta http-equiv=\"Content-Security-Policy\" content=\"";
    let start = text.find(marker).ok_or("request/csp")?;
    let policy = text[start + marker.len()..]
        .split('"')
        .next()
        .ok_or("request/csp")?;
    let nonce_and_tail = policy
        .strip_prefix("default-src 'none'; script-src 'nonce-")
        .ok_or("request/csp")?;
    let (nonce, tail) = nonce_and_tail.split_once('\'').ok_or("request/csp")?;
    if nonce.len() != 24
        || !nonce
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/'))
        || tail
            != " 'unsafe-eval'; script-src-attr 'none'; style-src 'unsafe-inline'; font-src data:; img-src 'none'; connect-src 'none'; frame-src 'none'; object-src 'none'; media-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'"
    {
        return Err("request/csp");
    }
    Ok(policy.to_owned())
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub document_path: PathBuf,
    pub output_path: PathBuf,
    pub workspace_root: PathBuf,
    pub program_root: PathBuf,
}

pub fn read_request(reader: impl Read) -> Result<Request> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_REQUEST + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "request/read")?;
    if bytes.len() as u64 > MAX_REQUEST {
        return Err("request/size");
    }
    let request: Request = serde_json::from_slice(&bytes).map_err(|_| "request/schema")?;
    if request.schema_version != 1 {
        return Err("request/version");
    }
    Ok(request)
}

pub fn plain_path(path: &Path, directory: bool) -> Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return Err("request/path");
    }
    for ancestor in path.ancestors() {
        let meta = fs::symlink_metadata(ancestor).map_err(|_| "request/path")?;
        if meta.file_type().is_symlink() {
            return Err("request/link");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err("request/link");
            }
        }
        if ancestor != path || directory {
            if !meta.is_dir() {
                return Err("request/path");
            }
        } else if !meta.is_file() {
            return Err("request/path");
        }
    }
    Ok(())
}

impl Request {
    pub fn validate_paths(&self) -> Result<()> {
        plain_path(&self.workspace_root, true)?;
        plain_path(&self.program_root, true)?;
        if self.document_path != self.workspace_root.join("document.html")
            || self.output_path != self.workspace_root.join("capture.png")
        {
            return Err("request/path");
        }
        plain_path(&self.document_path, false)?;
        if fs::symlink_metadata(&self.output_path).is_ok() {
            return Err("output/exists");
        }
        if fs::symlink_metadata(self.workspace_root.join("webview-profile")).is_ok() {
            return Err("request/existing");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Plot {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Geometry {
    pub width: u32,
    pub height: u32,
    pub plot: Plot,
    pub svg_count: u32,
    pub svg_texts: u32,
    pub svg_shapes: u32,
    pub mindmap_cards: u32,
    pub line_path_move_commands: u32,
    pub invalid_coordinates: bool,
    pub overflow: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_line_segments: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<DocumentGeometry>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DocumentGeometry {
    pub kind: String,
    pub page_index: u32,
    pub page_count: u32,
    pub source_units: u32,
    pub visible_units: u32,
    pub text_nodes: u32,
    pub source_characters: u32,
    pub visible_characters: u32,
    pub minimum_font_size: f64,
    pub content_complete: bool,
    pub content_exact: bool,
    pub table_columns: u32,
    pub table_rows: u32,
    pub header_count: u32,
    pub position_markers: u32,
}
impl DocumentGeometry {
    fn validate(&self) -> Result<()> {
        if !matches!(self.kind.as_str(), "text_custom" | "reading" | "table")
            || !(1..=2).contains(&self.page_count)
            || !(1..=self.page_count).contains(&self.page_index)
            || self.source_units == 0
            || self.visible_units == 0
            || self.text_nodes == 0
            || !self.content_complete
            || !self.content_exact
            || !self.minimum_font_size.is_finite()
            || self.minimum_font_size < 22.0
            || self.source_characters > 250000
        {
            return Err("document/integrity");
        }
        if self.kind == "table" {
            if !(1..=12).contains(&self.table_columns)
                || self.table_rows != self.visible_units
                || self.header_count != self.table_columns
                || self.position_markers != 0
                || self.text_nodes < self.table_columns * (self.table_rows + 1)
            {
                return Err("document/integrity");
            }
        } else if self.table_columns != 0
            || self.table_rows != 0
            || self.header_count != 0
            || self.visible_characters == 0
            || self.visible_characters > self.source_characters
            || self.text_nodes != self.visible_units
            || self.position_markers
                != if self.kind == "reading" {
                    self.visible_units
                } else {
                    0
                }
        {
            return Err("document/integrity");
        }
        Ok(())
    }
}
impl Geometry {
    pub fn validate(&self) -> Result<()> {
        let p = &self.plot;
        if !(1280..=3200).contains(&self.width)
            || !(1..=12000).contains(&self.height)
            || ![p.x, p.y, p.width, p.height]
                .into_iter()
                .all(f64::is_finite)
            || p.x < 0.0
            || p.y < 0.0
            || p.width <= 0.0
            || p.height <= 0.0
            || p.x + p.width > self.width as f64 + 1.0
            || p.y + p.height > self.height as f64 + 1.0
            || self.overflow
            || self.invalid_coordinates
            || self
                .expected_line_segments
                .is_some_and(|n| n == 0 || self.line_path_move_commands < n)
        {
            return Err("render/geometry");
        }
        if let Some(document) = &self.document {
            raster_budget(self.width, self.height)?;
            if self.svg_count != 0
                || self.svg_texts != 0
                || self.svg_shapes != 0
                || self.mindmap_cards != 0
                || self.line_path_move_commands != 0
                || self.expected_line_segments.is_some()
            {
                return Err("document/integrity");
            }
            document.validate()?;
        } else if self.svg_count == 0
            || self.svg_shapes == 0
            || (self.svg_texts == 0 && self.mindmap_cards == 0)
        {
            return Err("render/geometry");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Audit {
    pub browser_documents: u32,
    pub browser_external_requests: u32,
    pub template_invocations: u32,
    pub vega_compile_invocations: u32,
    pub browser_library_scripts: u32,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "phase", deny_unknown_fields)]
pub enum Message {
    #[serde(rename = "layout")]
    Layout {
        width: u32,
        height: u32,
        geometry: Geometry,
    },
    #[serde(rename = "ready", rename_all = "camelCase")]
    Ready {
        geometry: Geometry,
        audit: Audit,
        browser_errors: Vec<Value>,
        external_requests: Vec<Value>,
    },
    #[serde(rename = "error")]
    Error {
        code: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<DocumentDiagnostic>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentDiagnostic {
    pub code: String,
    pub path: String,
}

#[derive(Default)]
pub struct Handshake {
    layout: Option<Geometry>,
    ready: bool,
}
impl Handshake {
    pub fn accept(&mut self, text: &str) -> Result<Message> {
        if text.len() > 32768 || self.ready {
            return Err("render/protocol");
        }
        let message: Message = serde_json::from_str(text).map_err(|_| "render/protocol")?;
        match &message {
            Message::Layout {
                width,
                height,
                geometry,
            } => {
                geometry.validate()?;
                if self.layout.is_some() || *width != geometry.width || *height != geometry.height {
                    return Err("render/protocol");
                }
                self.layout = Some(geometry.clone());
            }
            Message::Ready {
                geometry,
                audit,
                browser_errors,
                external_requests,
            } => {
                geometry.validate()?;
                if self.layout.as_ref() != Some(geometry)
                    || !browser_errors.is_empty()
                    || !external_requests.is_empty()
                    || audit.browser_documents != 1
                    || audit.browser_external_requests != 0
                    || !matches!(
                        (
                            audit.template_invocations,
                            audit.vega_compile_invocations,
                            audit.browser_library_scripts
                        ),
                        (0, 0, 0) | (1, 0, 0) | (0, 1, 3)
                    )
                {
                    return Err("render/protocol");
                }
                self.ready = true;
            }
            Message::Error { code, diagnostics } => {
                if !matches!(code.as_str(), "document/too-large" | "document/integrity") {
                    return Err("render/browser");
                }
                if diagnostics.len() > 128
                    || diagnostics.iter().any(|item| {
                        item.code != "document/text-overflow"
                            || item
                                .path
                                .strip_prefix("/data/layout/blocks/")
                                .is_none_or(|index| {
                                    index.is_empty()
                                        || index.len() > 4
                                        || !index.bytes().all(|c| c.is_ascii_digit())
                                })
                    })
                {
                    return Err("render/protocol");
                }
                self.ready = true;
            }
        }
        Ok(message)
    }
}

pub fn inspect_png(
    path: &Path,
    width: u32,
    height: u32,
    geometry: &Geometry,
    scale: f64,
) -> Result<Value> {
    if fs::metadata(path).map_err(|_| "render/png")?.len() > MAX_IMAGE_BYTES as u64 {
        return Err(if geometry.document.is_some() {
            "document/bytes"
        } else {
            "render/size"
        });
    }
    let bytes = fs::read(path).map_err(|_| "render/png")?;
    inspect_png_bytes(&bytes, width, height, geometry, scale)
}

fn inspect_png_bytes(
    bytes: &[u8],
    width: u32,
    height: u32,
    geometry: &Geometry,
    scale: f64,
) -> Result<Value> {
    geometry.validate()?;
    if !scale.is_finite()
        || (geometry.document.is_some() && scale != 2.0)
        || !(0.5..=4.0).contains(&scale)
    {
        return Err("render/scale");
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(if geometry.document.is_some() {
            "document/bytes"
        } else {
            "render/size"
        });
    }
    if bytes.len() < 128 {
        return Err("render/png");
    }
    let mut decoder = png::Decoder::new(bytes);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|_| "render/png")?;
    #[cfg(feature = "exit-diagnostics")]
    eprintln!(
        "YICHEN-CHART-PNG-DIAGNOSTIC {}",
        serde_json::json!({
        "expected_width":width,"expected_height":height,
        "actual_width":reader.info().width,"actual_height":reader.info().height,
        "output_buffer_bytes":reader.output_buffer_size(),"scale":scale})
    );
    if reader.info().width != width
        || reader.info().height != height
        || width > MAX_IMAGE_EDGE
        || height > MAX_IMAGE_EDGE
        || u64::from(width) * u64::from(height) > MAX_IMAGE_PIXELS
        || reader.output_buffer_size() > 256 * 1024 * 1024
    {
        return Err("render/png-size");
    }
    let mut output = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut output).map_err(|_| "render/png")?;
    let channels = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => return Err("render/png-color"),
    };
    let mut buckets = std::collections::BTreeSet::new();
    let mut colored = 0_u64;
    let mut samples = 0_u64;
    let x0 = (geometry.plot.x * scale).ceil() as u32;
    let y0 = (geometry.plot.y * scale).ceil() as u32;
    let x1 = ((geometry.plot.x + geometry.plot.width) * scale)
        .floor()
        .min(width as f64) as u32;
    let y1 = ((geometry.plot.y + geometry.plot.height) * scale)
        .floor()
        .min(height as f64) as u32;
    for (index, pixel) in output[..info.buffer_size()]
        .chunks_exact(channels)
        .enumerate()
    {
        let x = index as u32 % width;
        let y = index as u32 / width;
        if x < x0 || x >= x1 || y < y0 || y >= y1 {
            continue;
        }
        samples += 1;
        if channels == 4 && pixel[3] < 240 {
            continue;
        }
        if pixel[..3].iter().any(|v| *v < 245) {
            colored += 1;
        }
        buckets.insert((pixel[0] / 16, pixel[1] / 16, pixel[2] / 16));
    }
    if samples == 0 || colored * 1000 < samples || buckets.len() < 3 {
        return Err("render/png-blank");
    }
    Ok(
        serde_json::json!({"width":width,"height":height,"bytes":bytes.len(),"non_white_pixels":colored,"color_buckets":buckets.len(),"plot_samples":samples}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn csp_rejects_widening_and_accepts_only_fixed_nonce_policy() {
        let policy = "default-src 'none'; script-src 'nonce-abcdefghijklmnopqrstuvwx' 'unsafe-eval'; script-src-attr 'none'; style-src 'unsafe-inline'; font-src data:; img-src 'none'; connect-src 'none'; frame-src 'none'; object-src 'none'; media-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'";
        let document =
            format!("<meta http-equiv=\"Content-Security-Policy\" content=\"{policy}\">");
        assert_eq!(document_policy(document.as_bytes()).unwrap(), policy);
        for widened in [
            document.replace("connect-src 'none'", "connect-src *"),
            document.replace("script-src-attr 'none'", "script-src-attr 'unsafe-inline'"),
            document.replace("nonce-abc", "nonce-'abc"),
        ] {
            assert!(document_policy(widened.as_bytes()).is_err());
        }
    }
    #[test]
    fn png_checks_the_plot_not_the_caption_and_rejects_wrong_dimensions() {
        let geometry: Geometry = serde_json::from_value(geometry()).unwrap();
        let mut pixels = vec![255_u8; 1280 * 600 * 3];
        for y in 0..80 {
            for x in 0..1280 {
                let i = (y * 1280 + x) * 3;
                pixels[i] = 0;
                pixels[i + 1] = (x % 256) as u8;
            }
        }
        fn encode(pixels: &[u8]) -> Vec<u8> {
            let mut bytes = Vec::new();
            {
                let mut encoder = png::Encoder::new(&mut bytes, 1280, 600);
                encoder.set_color(png::ColorType::Rgb);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()
                    .unwrap()
                    .write_image_data(pixels)
                    .unwrap();
            }
            bytes
        }
        assert_eq!(
            inspect_png_bytes(&encode(&pixels), 1280, 600, &geometry, 1.0),
            Err("render/png-blank")
        );
        for y in 150..180 {
            for x in 50..1200 {
                let i = (y * 1280 + x) * 3;
                pixels[i] = 0;
                pixels[i + 1] = (x % 256) as u8;
            }
        }
        let png = encode(&pixels);
        assert!(inspect_png_bytes(&png, 1280, 600, &geometry, 1.0).is_ok());
        assert_eq!(
            inspect_png_bytes(&png, 1280, 601, &geometry, 1.0),
            Err("render/png-size")
        );
    }
    fn geometry() -> Value {
        serde_json::json!({"width":1280,"height":600,"plot":{"x":40,"y":100,"width":1200,"height":400},"svgCount":1,"svgTexts":2,"svgShapes":3,"mindmapCards":0,"linePathMoveCommands":0,"invalidCoordinates":false,"overflow":false})
    }
    fn layout() -> String {
        serde_json::json!({"phase":"layout","width":1280,"height":600,"geometry":geometry()})
            .to_string()
    }
    fn ready() -> String {
        serde_json::json!({"phase":"ready","geometry":geometry(),"browserErrors":[],"externalRequests":[],"audit":{"browserDocuments":1,"browserExternalRequests":0,"templateInvocations":0,"vegaCompileInvocations":1,"browserLibraryScripts":3}}).to_string()
    }
    #[test]
    fn handshake_is_ordered_and_single_use() {
        assert!(Handshake::default().accept(&ready()).is_err());
        let mut state = Handshake::default();
        state.accept(&layout()).unwrap();
        assert!(state.accept(&layout()).is_err());
        state.accept(&ready()).unwrap();
        assert!(state.accept(&ready()).is_err());
    }
    #[test]
    fn messages_and_requests_are_closed() {
        let mut value: Value = serde_json::from_str(&layout()).unwrap();
        value["command"] = Value::Bool(true);
        assert!(Handshake::default().accept(&value.to_string()).is_err());
        assert!(read_request(b"{\"schema_version\":2}".as_slice()).is_err());
        assert!(read_request(vec![b' '; MAX_REQUEST as usize + 1].as_slice()).is_err());
        let valid = serde_json::json!({"schema_version":1,"document_path":"C:/owned/document.html","output_path":"C:/owned/capture.png","workspace_root":"C:/owned","program_root":"C:/app"});
        assert!(read_request(valid.to_string().as_bytes()).is_ok());
        let mut extra = valid.clone();
        extra["url"] = serde_json::json!("https://example.org");
        assert!(read_request(extra.to_string().as_bytes()).is_err());
        let mut version = valid;
        version["schema_version"] = serde_json::json!(2);
        assert_eq!(
            read_request(version.to_string().as_bytes()).unwrap_err(),
            "request/version"
        );
    }
    #[test]
    fn oversized_and_outside_plot_rejected() {
        for (key, value) in [
            ("width", serde_json::json!(3201)),
            ("height", serde_json::json!(12001)),
            ("overflow", serde_json::json!(true)),
        ] {
            let mut g = geometry();
            g[key] = value;
            assert!(
                serde_json::from_value::<Geometry>(g)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
    }
    #[test]
    fn document_geometry_is_separate_from_the_unchanged_svg_contract() {
        let mut value = geometry();
        value["svgCount"] = serde_json::json!(0);
        value["svgTexts"] = serde_json::json!(0);
        value["svgShapes"] = serde_json::json!(0);
        assert!(
            serde_json::from_value::<Geometry>(value.clone())
                .unwrap()
                .validate()
                .is_err()
        );
        value["document"] = serde_json::json!({"kind":"reading","pageIndex":1,"pageCount":2,
            "sourceUnits":3,"visibleUnits":2,"textNodes":2,"sourceCharacters":100,"visibleCharacters":60,
            "minimumFontSize":24,"contentComplete":true,"contentExact":true,"tableColumns":0,
            "tableRows":0,"headerCount":0,"positionMarkers":2});
        assert!(
            serde_json::from_value::<Geometry>(value.clone())
                .unwrap()
                .validate()
                .is_ok()
        );
        for (key, invalid) in [
            ("contentComplete", serde_json::json!(false)),
            ("minimumFontSize", serde_json::json!(12)),
            ("pageCount", serde_json::json!(3)),
            ("positionMarkers", serde_json::json!(0)),
        ] {
            let mut bad = value.clone();
            bad["document"][key] = invalid;
            assert!(
                serde_json::from_value::<Geometry>(bad)
                    .unwrap()
                    .validate()
                    .is_err()
            );
        }
        value["svgCount"] = serde_json::json!(1);
        assert!(
            serde_json::from_value::<Geometry>(value)
                .unwrap()
                .validate()
                .is_err()
        );
    }
    #[test]
    fn final_raster_budget_uses_the_intersection_of_pixel_and_edge_limits() {
        assert_eq!(raster_budget(1280, 8192), Ok((2560, 16384)));
        assert_eq!(raster_budget(1280, 8193), Err("render/size"));
        assert_eq!(raster_budget(3200, 5242), Ok((6400, 10484)));
        assert_eq!(raster_budget(3200, 5243), Err("render/size"));
        assert_eq!(raster_budget(8193, 1), Err("render/size"));
    }
}
