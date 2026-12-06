//! Validation for the explicitly versioned native Office profile, not paged documents.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::OnceLock;

use base64::Engine;
use image::{ImageFormat, ImageReader, Limits};
use regex::Regex;
use serde_json::{Map, Value};
use yichen_contracts::{NotebookOfficeKind, NotebookOfficeRecord};

use crate::{NotebookError, Result, invalid, validate_revision};

const MAX_ASSETS: usize = 128;
const MAX_ASSET_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_ASSET_BYTES: u64 = 24 * 1024 * 1024;
const MAX_ASSET_DIMENSION: u32 = 16_384;
const MAX_ASSET_PIXELS: u64 = 32_000_000;
const MAX_TOTAL_ASSET_PIXELS: u64 = 64_000_000;
const MAX_SHEETS: usize = 32;
const MAX_ROWS: u64 = 100_000;
const MAX_COLUMNS: u64 = 1_000;
const MAX_POPULATED_CELLS: usize = 250_000;
const MAX_PAGES: usize = 200;
const MAX_ELEMENTS: usize = 500;
const MAX_CHARACTERS: usize = 1_000_000;

pub(crate) fn is_office_record(value: &Value) -> bool {
    matches!(value["kind"].as_str(), Some("workbook" | "deck"))
        || value.get("recordVersion").is_some()
        || value.get("nativeDocument").is_some()
}

pub(crate) fn validate_office_record(id: &str, value: &Value) -> Result<()> {
    if value["recordVersion"] != 1 {
        return Err(version());
    }
    let record: NotebookOfficeRecord =
        serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    if record.id != id {
        return Err(invalid());
    }
    validate_revision(Some(record.revision))?;
    bounded_string(&value["updatedAt"], 256)?;
    validate_native_document(&record.native_document)?;
    let kind = match record.kind {
        NotebookOfficeKind::Workbook => "workbook",
        NotebookOfficeKind::Deck => "deck",
    };
    if record.native_document["id"] != record.id
        || record.native_document["title"] != record.title
        || record.native_document["kind"] != kind
    {
        return Err(invalid());
    }
    Ok(())
}

fn validate_native_document(value: &Value) -> Result<()> {
    object(value)?;
    if value["format"] != "yichen.office" {
        return Err(invalid());
    }
    if value["formatVersion"] != 1 {
        return Err(version());
    }
    validate_json_tree(value)?;
    identifier(&value["id"])?;
    bounded_string(&value["title"], 256)?;
    let assets = value["assets"]
        .as_array()
        .filter(|assets| assets.len() <= MAX_ASSETS)
        .ok_or_else(invalid)?;
    let mut asset_ids = HashSet::new();
    let (mut total_bytes, mut total_pixels) = (0, 0);
    for asset in assets {
        object(asset)?;
        if !asset_ids.insert(identifier(&asset["id"])?) {
            return Err(invalid());
        }
        let (bytes, pixels) = validate_asset(asset)?;
        total_bytes += bytes;
        total_pixels += pixels;
    }
    if total_bytes > MAX_TOTAL_ASSET_BYTES || total_pixels > MAX_TOTAL_ASSET_PIXELS {
        return Err(budget());
    }
    object(&value["engine"])?;
    object(&value["model"])?;
    match value["kind"].as_str() {
        Some("workbook") => {
            validate_engine(&value["engine"], "univer.sheets", "1.2.0")?;
            validate_workbook(&value["model"])
        }
        Some("deck") => {
            validate_engine(&value["engine"], "yichen.finite-deck", "1.0.0")?;
            validate_deck(&value["model"], &asset_ids)
        }
        _ => Err(feature()),
    }
}

fn validate_engine(value: &Value, id: &str, version: &str) -> Result<()> {
    if value["id"] != id || value["version"] != version || value["snapshotVersion"] != 1 {
        return Err(NotebookError::new("notebook.office_engine_unsupported"));
    }
    Ok(())
}

fn validate_json_tree(value: &Value) -> Result<()> {
    fn visit(value: &Value, depth: usize, nodes: &mut usize) -> Result<()> {
        *nodes += 1;
        if *nodes > 1_500_000 || depth > 64 {
            return Err(budget());
        }
        match value {
            Value::Array(values) => {
                for value in values {
                    visit(value, depth + 1, nodes)?;
                }
            }
            Value::Object(values) => {
                for (key, child) in values {
                    if matches!(key.as_str(), "__proto__" | "prototype" | "constructor") {
                        return Err(invalid());
                    }
                    if matches!(
                        key.to_ascii_lowercase().as_str(),
                        "url"
                            | "href"
                            | "src"
                            | "imagesource"
                            | "hyperlink"
                            | "externallink"
                            | "externaltarget"
                    ) {
                        if let Some(text) = child.as_str() {
                            let text = text.trim().to_ascii_lowercase();
                            if ["http:", "https:", "file:", "javascript:", "data:text", "//"]
                                .iter()
                                .any(|prefix| text.starts_with(prefix))
                            {
                                return Err(feature());
                            }
                        }
                    }
                    visit(child, depth + 1, nodes)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    visit(value, 0, &mut 0)
}

fn validate_asset(value: &Value) -> Result<(u64, u64)> {
    let byte_length = integer(&value["byteLength"], 1, MAX_ASSET_BYTES as u64)?;
    let encoded = value["dataBase64"].as_str().ok_or_else(invalid)?;
    if encoded.len() > MAX_ASSET_BYTES.div_ceil(3) * 4 || encoded.len() % 4 != 0 {
        return Err(invalid());
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| invalid())?;
    if bytes.len() as u64 != byte_length {
        return Err(invalid());
    }
    let format = match value["mime"].as_str() {
        Some("image/png") => ImageFormat::Png,
        Some("image/jpeg") => ImageFormat::Jpeg,
        Some("image/webp") => ImageFormat::WebP,
        _ => return Err(feature()),
    };
    if image::guess_format(&bytes).map_err(|_| invalid())? != format {
        return Err(invalid());
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_ASSET_DIMENSION);
    limits.max_image_height = Some(MAX_ASSET_DIMENSION);
    limits.max_alloc = Some(16 * 1024 * 1024);
    reader.limits(limits);
    let (width, height) = reader.into_dimensions().map_err(|_| invalid())?;
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_ASSET_DIMENSION
        || height > MAX_ASSET_DIMENSION
        || pixels > MAX_ASSET_PIXELS
    {
        return Err(budget());
    }
    Ok((byte_length, pixels))
}

fn validate_workbook(model: &Value) -> Result<()> {
    identifier(&model["id"])?;
    let order = model["sheetOrder"]
        .as_array()
        .filter(|order| !order.is_empty() && order.len() <= MAX_SHEETS)
        .ok_or_else(invalid)?;
    let sheets = object(&model["sheets"])?;
    if sheets.len() != order.len() {
        return Err(invalid());
    }
    let mut sheet_ids = HashSet::new();
    let mut cells = 0;
    for sheet_id in order {
        let id = identifier(sheet_id)?;
        if !sheet_ids.insert(id) {
            return Err(invalid());
        }
        let sheet = sheets.get(id).ok_or_else(invalid)?;
        object(sheet)?;
        if sheet["id"] != id {
            return Err(invalid());
        }
        let rows = integer(&sheet["rowCount"], 1, MAX_ROWS)?;
        let columns = integer(&sheet["columnCount"], 1, MAX_COLUMNS)?;
        bounded_string(&sheet["name"], 128)?;
        if let Some(data) = sheet.get("cellData") {
            for (row_key, row) in object(data)? {
                index(row_key, rows)?;
                for (column_key, cell) in object(row)? {
                    index(column_key, columns)?;
                    if cell.is_null() {
                        continue;
                    }
                    object(cell)?;
                    cells += 1;
                    if cells > MAX_POPULATED_CELLS {
                        return Err(budget());
                    }
                    if let Some(formula) = cell.get("f").filter(|formula| !formula.is_null()) {
                        validate_formula(bounded_string(formula, 32_767)?)?;
                    }
                    if cell["v"].is_string() {
                        bounded_string(&cell["v"], 32_767)?;
                    }
                }
            }
        }
    }
    if let Some(resources) = model.get("resources") {
        let resources = resources
            .as_array()
            .filter(|resources| resources.len() <= 16)
            .ok_or_else(invalid)?;
        for resource in resources {
            object(resource)?;
            if resource["name"] != "SHEET_FILTER_PLUGIN" {
                return Err(feature());
            }
            let data: Value = serde_json::from_str(resource["data"].as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
            validate_json_tree(&data)?;
        }
    }
    Ok(())
}

fn validate_formula(formula: &str) -> Result<()> {
    static QUOTED: OnceLock<Regex> = OnceLock::new();
    static UNSAFE: OnceLock<Regex> = OnceLock::new();
    let quoted = QUOTED
        .get_or_init(|| Regex::new(r#""(?:[^"]|"")*""#).expect("fixed formula literal regex"));
    let unsafe_formula = UNSAFE.get_or_init(|| Regex::new(r"(?i)\[|(?:^|[^A-Z0-9_])(?:_XLFN\.)?(?:WEBSERVICE|HYPERLINK|IMPORTRANGE|IMPORTXML|IMPORTHTML|IMPORTDATA|RTD|DDE)\s*\(").expect("fixed formula safety regex"));
    if unsafe_formula.is_match(&quoted.replace_all(formula, "\"\"")) {
        return Err(feature());
    }
    Ok(())
}

fn validate_deck(model: &Value, assets: &HashSet<&str>) -> Result<()> {
    let width = finite(&model["width"], 100.0, 10_000.0)?;
    let height = finite(&model["height"], 100.0, 10_000.0)?;
    let pages = model["pages"]
        .as_array()
        .filter(|pages| !pages.is_empty() && pages.len() <= MAX_PAGES)
        .ok_or_else(invalid)?;
    let mut page_ids = HashSet::new();
    let mut characters = 0;
    for page in pages {
        object(page)?;
        if !page_ids.insert(identifier(&page["id"])?) {
            return Err(invalid());
        }
        bounded_string(&page["name"], 256)?;
        bounded_string(&page["background"], 32)?;
        characters += bounded_string(&page["notes"], MAX_CHARACTERS)?
            .encode_utf16()
            .count();
        let elements = page["elements"]
            .as_array()
            .filter(|elements| elements.len() <= MAX_ELEMENTS)
            .ok_or_else(invalid)?;
        let mut element_ids = HashSet::new();
        for element in elements {
            object(element)?;
            if !element_ids.insert(identifier(&element["id"])?) {
                return Err(invalid());
            }
            finite(&element["x"], -width * 4.0, width * 4.0)?;
            finite(&element["y"], -height * 4.0, height * 4.0)?;
            finite(&element["width"], 0.1, width * 8.0)?;
            finite(&element["height"], 0.1, height * 8.0)?;
            finite(&element["rotation"], -360_000.0, 360_000.0)?;
            finite(&element["opacity"], 0.0, 1.0)?;
            match element["type"].as_str() {
                Some("text") => {
                    characters += bounded_string(&element["text"], MAX_CHARACTERS)?
                        .encode_utf16()
                        .count();
                    bounded_string(&element["fontFamily"], 128)?;
                    finite(&element["fontSize"], 1.0, 1_000.0)?;
                    bounded_string(&element["color"], 32)?;
                    if !["bold", "italic", "underline"]
                        .iter()
                        .all(|key| element[*key].is_boolean())
                        || !matches!(element["align"].as_str(), Some("left" | "center" | "right"))
                        || !matches!(
                            element["verticalAlign"].as_str(),
                            Some("top" | "middle" | "bottom")
                        )
                    {
                        return Err(invalid());
                    }
                }
                Some("image") => {
                    if !element["assetId"]
                        .as_str()
                        .is_some_and(|id| assets.contains(id))
                        || !matches!(element["fit"].as_str(), Some("contain" | "cover"))
                    {
                        return Err(invalid());
                    }
                }
                Some("shape") => {
                    if !matches!(
                        element["shape"].as_str(),
                        Some("rectangle" | "ellipse" | "line")
                    ) {
                        return Err(feature());
                    }
                    bounded_string(&element["fill"], 32)?;
                    bounded_string(&element["stroke"], 32)?;
                    finite(&element["strokeWidth"], 0.0, 100.0)?;
                }
                _ => return Err(feature()),
            }
        }
    }
    if characters > MAX_CHARACTERS {
        return Err(budget());
    }
    Ok(())
}

fn object(value: &Value) -> Result<&Map<String, Value>> {
    value.as_object().ok_or_else(invalid)
}

fn bounded_string(value: &Value, max: usize) -> Result<&str> {
    value
        .as_str()
        .filter(|text| !text.contains('\0') && text.encode_utf16().count() <= max)
        .ok_or_else(invalid)
}

fn identifier(value: &Value) -> Result<&str> {
    let text = bounded_string(value, 128)?;
    if text.is_empty()
        || text
            .chars()
            .any(|character| character.is_whitespace() || matches!(character, '/' | '\\'))
        || matches!(text, "__proto__" | "constructor" | "prototype")
    {
        return Err(invalid());
    }
    Ok(text)
}

fn finite(value: &Value, min: f64, max: f64) -> Result<f64> {
    value
        .as_f64()
        .filter(|value| value.is_finite() && *value >= min && *value <= max)
        .ok_or_else(invalid)
}

fn integer(value: &Value, min: u64, max: u64) -> Result<u64> {
    value
        .as_u64()
        .filter(|value| *value >= min && *value <= max)
        .ok_or_else(invalid)
}

fn index(value: &str, limit: u64) -> Result<()> {
    if value.is_empty()
        || !value.bytes().all(|byte| byte.is_ascii_digit())
        || value.parse::<u64>().ok().is_none_or(|value| value >= limit)
    {
        return Err(invalid());
    }
    Ok(())
}

fn version() -> NotebookError {
    NotebookError::new("notebook.office_version_unsupported")
}
fn feature() -> NotebookError {
    NotebookError::new("notebook.office_feature_unsupported")
}
fn budget() -> NotebookError {
    NotebookError::new("notebook.office_budget_exceeded")
}
