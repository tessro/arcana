use anyhow::{Context, Result};
use serde::Deserialize;
use std::io::{Cursor, Read};
use std::path::Path;
use tiny_skia::{Color, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};

const PAGE_WIDTH: u32 = 1404;
const PAGE_HEIGHT: u32 = 1872;

pub fn export_pages(zip_data: &[u8], output_dir: &Path) -> Result<()> {
    let cursor = Cursor::new(zip_data);
    let mut archive = zip::ZipArchive::new(cursor)?;

    // Try to find page order from .content file
    let page_order = find_page_order(&mut archive);

    // Collect .rm file paths
    let mut rm_files: Vec<String> = Vec::new();
    for i in 0..archive.len() {
        let file = archive.by_index(i)?;
        let name = file.name().to_string();
        if name.ends_with(".rm") {
            rm_files.push(name);
        }
    }

    if rm_files.is_empty() {
        return export_thumbnails(&mut archive, output_dir);
    }

    // Order .rm files by page order if available
    let ordered = match &page_order {
        Some(order) => {
            let mut ordered = Vec::new();
            for uuid in order {
                if let Some(path) = rm_files.iter().find(|p| p.contains(uuid)) {
                    ordered.push(path.clone());
                }
            }
            // Append any .rm files not in the page order
            for path in &rm_files {
                if !ordered.contains(path) {
                    ordered.push(path.clone());
                }
            }
            ordered
        }
        None => {
            rm_files.sort();
            rm_files
        }
    };

    for (page_num, rm_path) in ordered.iter().enumerate() {
        let mut file = archive.by_name(rm_path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;

        match render_rm_to_png(&data) {
            Ok(png_data) => {
                let out_path = output_dir.join(format!("{:04}.png", page_num + 1));
                std::fs::write(&out_path, &png_data)?;
                println!("  Page {}", page_num + 1);
            }
            Err(e) => {
                eprintln!("  Warning: failed to render page {}: {e}", page_num + 1);
            }
        }
    }

    Ok(())
}

fn find_page_order(archive: &mut zip::ZipArchive<Cursor<&[u8]>>) -> Option<Vec<String>> {
    for i in 0..archive.len() {
        let Ok(file) = archive.by_index(i) else {
            continue;
        };
        if file.name().ends_with(".content") {
            let Ok(content): Result<ContentFile, _> = serde_json::from_reader(file) else {
                continue;
            };
            if let Some(pages) = content.pages
                && !pages.is_empty()
            {
                return Some(pages);
            }
            // Try cPages format (newer firmware)
            if let Some(cp) = content.c_pages
                && let Some(cp_pages) = cp.pages
            {
                let ids: Vec<String> = cp_pages.into_iter().filter_map(|p| p.id).collect();
                if !ids.is_empty() {
                    return Some(ids);
                }
            }
            break;
        }
    }
    None
}

fn export_thumbnails(
    archive: &mut zip::ZipArchive<Cursor<&[u8]>>,
    output_dir: &Path,
) -> Result<()> {
    let mut thumb_files: Vec<String> = Vec::new();
    for i in 0..archive.len() {
        let file = archive.by_index(i)?;
        let name = file.name().to_string();
        if name.contains("thumbnails") && (name.ends_with(".jpg") || name.ends_with(".png")) {
            thumb_files.push(name);
        }
    }
    thumb_files.sort();

    if thumb_files.is_empty() {
        anyhow::bail!("No .rm files or thumbnails found in document");
    }

    for (page_num, thumb_path) in thumb_files.iter().enumerate() {
        let mut file = archive.by_name(thumb_path)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;

        let ext = if thumb_path.ends_with(".png") {
            "png"
        } else {
            "jpg"
        };
        let out_path = output_dir.join(format!("{:04}.{ext}", page_num + 1));
        std::fs::write(&out_path, &data)?;
        println!("  Page {} (thumbnail)", page_num + 1);
    }

    Ok(())
}

fn render_rm_to_png(data: &[u8]) -> Result<Vec<u8>> {
    let page = parse_rm(data)?;
    let mut pixmap = Pixmap::new(PAGE_WIDTH, PAGE_HEIGHT).context("Failed to create pixmap")?;

    pixmap.fill(Color::WHITE);

    for layer in &page.layers {
        for line in &layer.lines {
            draw_line(&mut pixmap, line);
        }
    }

    pixmap.encode_png().context("Failed to encode PNG")
}

// --- Common types ---

#[derive(Debug)]
struct Page {
    layers: Vec<Layer>,
}

#[derive(Debug)]
struct Layer {
    lines: Vec<RmLine>,
}

#[derive(Debug)]
struct RmLine {
    brush_type: i32,
    color: i32,
    _brush_size: f32,
    points: Vec<Point>,
}

#[derive(Debug)]
struct Point {
    x: f32,
    y: f32,
    width: f32,
}

// --- Format dispatcher ---

const RM_HEADER_LEN: usize = 43;

fn parse_rm(data: &[u8]) -> Result<Page> {
    anyhow::ensure!(data.len() >= RM_HEADER_LEN, "File too short for .rm header");

    let header = std::str::from_utf8(&data[..RM_HEADER_LEN]).context("Invalid .rm header")?;

    anyhow::ensure!(
        header.contains("version=6"),
        "Unsupported .rm version (only v6 is supported): {}",
        header.trim()
    );

    parse_rm_v6(data)
}

// --- v6 (scene) parser ---

const BLOCK_TYPE_LINE: u8 = 0x05;

const TAG_TYPE_BYTE1: u8 = 0x1;
const TAG_TYPE_BYTE4: u8 = 0x4;
const TAG_TYPE_BYTE8: u8 = 0x8;
const TAG_TYPE_LENGTH4: u8 = 0xC;
const TAG_TYPE_ID: u8 = 0xF;

fn parse_rm_v6(data: &[u8]) -> Result<Page> {
    // Skip header (43 bytes + potential padding byte)
    let mut pos = RM_HEADER_LEN;
    // The header is typically 43 bytes but v6 files may have a trailing newline
    if pos < data.len() && data[pos] == b'\n' {
        pos += 1;
    }

    let mut lines = Vec::new();

    while pos < data.len() {
        if pos + 8 > data.len() {
            break;
        }

        let block_length = u32::from_le_bytes(data[pos..pos + 4].try_into()?) as usize;
        let _unknown = data[pos + 4];
        let _min_version = data[pos + 5];
        let current_version = data[pos + 6];
        let block_type = data[pos + 7];
        pos += 8;

        let block_end = pos + block_length;
        if block_end > data.len() {
            break;
        }

        if block_type == BLOCK_TYPE_LINE
            && let Ok(Some(line)) =
                parse_scene_line_block(data, &mut pos, block_end, current_version)
        {
            lines.push(line);
        }

        pos = block_end;
    }

    Ok(Page {
        layers: vec![Layer { lines }],
    })
}

fn parse_scene_line_block(
    data: &[u8],
    pos: &mut usize,
    block_end: usize,
    block_version: u8,
) -> Result<Option<RmLine>> {
    // Parse SceneItemBlock common prefix
    // tag 1: parent_id (ID)
    // tag 2: item_id (ID)
    // tag 3: left_id (ID)
    // tag 4: right_id (ID)
    // tag 5: deleted_length (Byte4)
    // tag 6: value subblock (Length4)

    let mut deleted = false;
    let mut value_start = None;
    let mut value_end = None;

    while *pos < block_end {
        let (index, tag_type) = match read_tag(data, pos) {
            Ok(t) => t,
            Err(_) => break,
        };

        match (index, tag_type) {
            (1..=4, TAG_TYPE_ID) => {
                // CrdtId: u8 + varuint
                skip_crdt_id(data, pos)?;
            }
            (5, TAG_TYPE_BYTE4) => {
                let val = read_u32_at(data, pos)?;
                deleted = val > 0;
            }
            (6, TAG_TYPE_LENGTH4) => {
                let len = read_u32_at(data, pos)? as usize;
                value_start = Some(*pos);
                value_end = Some(*pos + len);
                *pos += len;
            }
            _ => {
                skip_tag_value(data, pos, tag_type)?;
            }
        }
    }

    if deleted {
        return Ok(None);
    }

    let (Some(start), Some(end)) = (value_start, value_end) else {
        return Ok(None);
    };

    parse_line_value(data, start, end, block_version)
}

fn parse_line_value(
    data: &[u8],
    start: usize,
    end: usize,
    block_version: u8,
) -> Result<Option<RmLine>> {
    let mut pos = start;

    // First byte is item_type
    anyhow::ensure!(pos < end, "Empty line value");
    let item_type = data[pos];
    pos += 1;

    // item_type 3 = Line
    if item_type != 0x03 {
        return Ok(None);
    }

    let mut tool: i32 = 0;
    let mut color: i32 = 0;
    let mut thickness_scale: f64 = 1.0;
    let mut point_data: Option<(usize, usize)> = None;

    while pos < end {
        let (index, tag_type) = match read_tag(data, &mut pos) {
            Ok(t) => t,
            Err(_) => break,
        };

        match (index, tag_type) {
            (1, TAG_TYPE_BYTE4) => {
                tool = read_u32_at(data, &mut pos)? as i32;
            }
            (2, TAG_TYPE_BYTE4) => {
                color = read_u32_at(data, &mut pos)? as i32;
            }
            (3, TAG_TYPE_BYTE8) => {
                thickness_scale = read_f64_at(data, &mut pos)?;
            }
            (4, TAG_TYPE_BYTE4) => {
                // starting_length
                let _starting_length = read_f32_at(data, &mut pos)?;
            }
            (5, TAG_TYPE_LENGTH4) => {
                let len = read_u32_at(data, &mut pos)? as usize;
                point_data = Some((pos, pos + len));
                pos += len;
            }
            (6, TAG_TYPE_ID) => {
                skip_crdt_id(data, &mut pos)?;
            }
            (7, TAG_TYPE_ID) => {
                skip_crdt_id(data, &mut pos)?;
            }
            _ => {
                skip_tag_value(data, &mut pos, tag_type)?;
            }
        }
    }

    let Some((pt_start, pt_end)) = point_data else {
        return Ok(None);
    };

    let point_size: usize = if block_version >= 2 { 14 } else { 24 };
    let pt_data = &data[pt_start..pt_end];
    let num_points = pt_data.len() / point_size;
    let mut points = Vec::with_capacity(num_points);

    for i in 0..num_points {
        let off = i * point_size;
        let x = f32::from_le_bytes(pt_data[off..off + 4].try_into()?);
        let y = f32::from_le_bytes(pt_data[off + 4..off + 8].try_into()?);

        let width = if block_version >= 2 {
            // v2: u16 at offset 10
            let raw = u16::from_le_bytes(pt_data[off + 10..off + 12].try_into()?);
            (raw as f32 / 4.0) * thickness_scale as f32
        } else {
            // v1: f32 at offset 16
            let raw = f32::from_le_bytes(pt_data[off + 16..off + 20].try_into()?);
            raw * thickness_scale as f32
        };

        points.push(Point { x, y, width });
    }

    Ok(Some(RmLine {
        brush_type: tool,
        color,
        _brush_size: thickness_scale as f32,
        points,
    }))
}

// --- v6 tag helpers ---

fn read_varuint(data: &[u8], pos: &mut usize) -> Result<u64> {
    let mut result: u64 = 0;
    let mut shift = 0;
    loop {
        anyhow::ensure!(*pos < data.len(), "Unexpected end of data reading varuint");
        let byte = data[*pos];
        *pos += 1;
        result |= ((byte & 0x7F) as u64) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            break;
        }
    }
    Ok(result)
}

fn read_tag(data: &[u8], pos: &mut usize) -> Result<(u32, u8)> {
    let val = read_varuint(data, pos)?;
    let tag_type = (val & 0xF) as u8;
    let index = (val >> 4) as u32;
    Ok((index, tag_type))
}

fn skip_crdt_id(data: &[u8], pos: &mut usize) -> Result<()> {
    anyhow::ensure!(*pos < data.len(), "Unexpected end reading CrdtId");
    *pos += 1; // part1 (u8)
    read_varuint(data, pos)?; // part2
    Ok(())
}

fn read_u32_at(data: &[u8], pos: &mut usize) -> Result<u32> {
    anyhow::ensure!(*pos + 4 <= data.len(), "Unexpected end reading u32");
    let val = u32::from_le_bytes(data[*pos..*pos + 4].try_into()?);
    *pos += 4;
    Ok(val)
}

fn read_f32_at(data: &[u8], pos: &mut usize) -> Result<f32> {
    anyhow::ensure!(*pos + 4 <= data.len(), "Unexpected end reading f32");
    let val = f32::from_le_bytes(data[*pos..*pos + 4].try_into()?);
    *pos += 4;
    Ok(val)
}

fn read_f64_at(data: &[u8], pos: &mut usize) -> Result<f64> {
    anyhow::ensure!(*pos + 8 <= data.len(), "Unexpected end reading f64");
    let val = f64::from_le_bytes(data[*pos..*pos + 8].try_into()?);
    *pos += 8;
    Ok(val)
}

fn skip_tag_value(data: &[u8], pos: &mut usize, tag_type: u8) -> Result<()> {
    match tag_type {
        TAG_TYPE_BYTE1 => {
            anyhow::ensure!(*pos < data.len(), "Unexpected end skipping Byte1");
            *pos += 1;
        }
        TAG_TYPE_BYTE4 => {
            anyhow::ensure!(*pos + 4 <= data.len(), "Unexpected end skipping Byte4");
            *pos += 4;
        }
        TAG_TYPE_BYTE8 => {
            anyhow::ensure!(*pos + 8 <= data.len(), "Unexpected end skipping Byte8");
            *pos += 8;
        }
        TAG_TYPE_LENGTH4 => {
            let len = read_u32_at(data, pos)? as usize;
            anyhow::ensure!(*pos + len <= data.len(), "Unexpected end skipping subblock");
            *pos += len;
        }
        TAG_TYPE_ID => {
            skip_crdt_id(data, pos)?;
        }
        _ => {
            anyhow::bail!("Unknown tag type: 0x{tag_type:x}");
        }
    }
    Ok(())
}

// --- Rendering ---

fn rm_color(color: i32) -> Color {
    match color {
        0 => Color::BLACK,
        1 => Color::from_rgba8(128, 128, 128, 255), // gray
        2 => Color::WHITE,
        3 => Color::from_rgba8(255, 215, 0, 255), // yellow
        4 => Color::from_rgba8(0, 160, 0, 255),   // green
        5 => Color::from_rgba8(255, 105, 180, 255), // pink
        6 => Color::from_rgba8(0, 0, 255, 255),   // blue
        7 => Color::from_rgba8(255, 0, 0, 255),   // red
        8 => Color::from_rgba8(128, 128, 128, 255), // gray overlap
        _ => Color::BLACK,
    }
}

fn is_highlighter(brush_type: i32) -> bool {
    matches!(brush_type, 5 | 18)
}

fn is_eraser(brush_type: i32) -> bool {
    matches!(brush_type, 6 | 8)
}

fn draw_line(pixmap: &mut Pixmap, line: &RmLine) {
    if line.points.len() < 2 || is_eraser(line.brush_type) {
        return;
    }

    let color = rm_color(line.color);

    let alpha = if is_highlighter(line.brush_type) {
        0.3
    } else {
        1.0
    };

    let mut paint = Paint::default();
    paint.set_color(
        Color::from_rgba(color.red(), color.green(), color.blue(), alpha).unwrap_or(color),
    );
    paint.anti_alias = true;

    for pair in line.points.windows(2) {
        let p0 = &pair[0];
        let p1 = &pair[1];

        let mut pb = PathBuilder::new();
        let x_offset = PAGE_WIDTH as f32 / 2.0;
        pb.move_to(p0.x + x_offset, p0.y);
        pb.line_to(p1.x + x_offset, p1.y);

        let Some(path) = pb.finish() else {
            continue;
        };

        let width = ((p0.width + p1.width) / 2.0).max(0.5);
        let stroke = Stroke {
            width,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };

        pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

#[derive(Deserialize)]
struct ContentFile {
    pages: Option<Vec<String>>,
    #[serde(rename = "cPages")]
    c_pages: Option<CPages>,
}

#[derive(Deserialize)]
struct CPages {
    pages: Option<Vec<CPage>>,
}

#[derive(Deserialize)]
struct CPage {
    id: Option<String>,
}
