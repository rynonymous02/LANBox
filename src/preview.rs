use std::path::Path;

pub fn is_previewable_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "cdr"
    )
}

pub fn mime_for_image_ext(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}

pub fn extract_preview_from_file(path: &Path) -> Option<(&'static str, Vec<u8>)> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if !is_previewable_ext(&ext) {
        return None;
    }

    let data = std::fs::read(path).ok()?;
    extract_preview_from_bytes(&ext, &data)
}

pub fn extract_preview_from_bytes(ext: &str, data: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    if ext == "cdr" {
        return extract_cdr_preview(data);
    }
    if is_previewable_ext(ext) {
        return Some((mime_for_image_ext(ext), data.to_vec()));
    }
    None
}

/// Extract embedded preview thumbnail from CorelDRAW (.cdr) files:
/// 1) Modern CorelDRAW (X4+): ZIP container with `thumbnail.png` / `previews/page1.png` / `thumbnail.bmp`
/// 2) Legacy CorelDRAW (RIFF): `DISP` DIB chunk converted to standard BMP.
fn extract_cdr_preview(data: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    if data.starts_with(b"PK\x03\x04") {
        if let Some(found) = extract_zip_stored_preview(data) {
            return Some(found);
        }
    }
    if data.len() > 12 && &data[0..4] == b"RIFF" {
        if let Some(bmp) = extract_riff_disp_bmp(data) {
            return Some(("image/bmp", bmp));
        }
    }
    None
}

fn extract_zip_stored_preview(data: &[u8]) -> Option<(&'static str, Vec<u8>)> {
    let mut offset = 0usize;
    while offset + 30 <= data.len() {
        if &data[offset..offset + 4] != b"PK\x03\x04" {
            break;
        }
        let method = u16::from_le_bytes([data[offset + 8], data[offset + 9]]);
        let comp_size = u32::from_le_bytes([
            data[offset + 18],
            data[offset + 19],
            data[offset + 20],
            data[offset + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[offset + 26], data[offset + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[offset + 28], data[offset + 29]]) as usize;

        let name_start = offset + 30;
        let name_end = name_start.checked_add(name_len)?;
        let data_start = name_end.checked_add(extra_len)?;
        let data_end = data_start.checked_add(comp_size)?;

        if data_end > data.len() {
            break;
        }

        let name = String::from_utf8_lossy(&data[name_start..name_end]).to_ascii_lowercase();
        let is_thumb = name.ends_with("thumbnail.png")
            || name.ends_with("page1.png")
            || name.ends_with("preview.png")
            || name.ends_with("thumbnail.bmp")
            || name.ends_with("preview.jpg");

        if is_thumb && method == 0 && comp_size > 0 {
            let mime = if name.ends_with(".bmp") {
                "image/bmp"
            } else if name.ends_with(".jpg") {
                "image/jpeg"
            } else {
                "image/png"
            };
            return Some((mime, data[data_start..data_end].to_vec()));
        }

        if comp_size == 0 {
            // Skip past data descriptor if present by scanning for next local header.
            if let Some(next_rel) = data[data_start..]
                .windows(4)
                .position(|w| w == b"PK\x03\x04" || w == b"PK\x01\x02")
            {
                offset = data_start + next_rel;
            } else {
                break;
            }
        } else {
            offset = data_end;
        }
    }
    None
}

fn extract_riff_disp_bmp(data: &[u8]) -> Option<Vec<u8>> {
    let mut pos = 12usize;
    while pos + 8 <= data.len() {
        let tag = &data[pos..pos + 4];
        let size = u32::from_le_bytes([
            data[pos + 4],
            data[pos + 5],
            data[pos + 6],
            data[pos + 7],
        ]) as usize;
        let payload_start = pos + 8;
        let payload_end = payload_start.checked_add(size)?;
        if payload_end > data.len() {
            break;
        }

        if tag == b"DISP" && size > 16 {
            // RIFF DISP payload starts with 4-byte clipboard format (CF_DIB = 8), followed by DIB header + pixels.
            let dib = &data[payload_start + 4..payload_end];
            if dib.len() >= 40 {
                return Some(wrap_dib_as_bmp(dib));
            }
        } else if tag == b"LIST" && size >= 4 {
            // Recurse into LIST subchunks.
            let mut sub = payload_start + 4;
            while sub + 8 <= payload_end {
                let stag = &data[sub..sub + 4];
                let ssize = u32::from_le_bytes([
                    data[sub + 4],
                    data[sub + 5],
                    data[sub + 6],
                    data[sub + 7],
                ]) as usize;
                let sp_start = sub + 8;
                let sp_end = sp_start.checked_add(ssize)?;
                if sp_end > payload_end {
                    break;
                }
                if stag == b"DISP" && ssize > 16 {
                    let dib = &data[sp_start + 4..sp_end];
                    if dib.len() >= 40 {
                        return Some(wrap_dib_as_bmp(dib));
                    }
                }
                sub = sp_end + (ssize & 1);
            }
        }

        pos = payload_end + (size & 1);
    }
    None
}

fn wrap_dib_as_bmp(dib: &[u8]) -> Vec<u8> {
    let header_size = u32::from_le_bytes([dib[0], dib[1], dib[2], dib[3]]) as usize;
    let bpp = u16::from_le_bytes([dib[14], dib[15]]) as usize;
    let colors_used = u32::from_le_bytes([dib[32], dib[33], dib[34], dib[35]]) as usize;
    let palette_entries = if bpp <= 8 {
        if colors_used > 0 {
            colors_used
        } else {
            1usize << bpp
        }
    } else {
        0
    };
    let pixel_offset = 14 + header_size + palette_entries * 4;
    let file_size = 14 + dib.len();

    let mut bmp = Vec::with_capacity(file_size);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&(file_size as u32).to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&(pixel_offset as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    bmp
}
