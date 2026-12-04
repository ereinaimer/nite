use crate::platform::MAX_DECODED_RGBA_BYTES;
use nite_core::db::crud::clipboard::MAX_IMAGE_PAYLOAD_BYTES;

fn read_u16_le(bytes: &[u8], offset: usize) -> Option<u16> {
    let slice = bytes.get(offset..offset + 2)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_i32_le(bytes: &[u8], offset: usize) -> Option<i32> {
    let slice = bytes.get(offset..offset + 4)?;
    Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn clean_html_fragment(raw_fragment: &str) -> Option<String> {
    let mut s = raw_fragment.trim_matches('\0').trim();
    if let Some((_, after)) = s.split_once("<!--StartFragment-->") {
        s = after;
    }
    if let Some((before, _)) = s.rsplit_once("<!--EndFragment-->") {
        s = before;
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Parses a Windows `HTML Format` (CF_HTML) clipboard payload into clean trimmed UTF-8 HTML.
pub fn parse_windows_html_clipboard(raw: &[u8]) -> Option<String> {
    let end = raw.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let raw = &raw[..end];
    if raw.is_empty() {
        return None;
    }

    let mut start_html: Option<usize> = None;
    let mut end_html: Option<usize> = None;
    let mut start_fragment: Option<usize> = None;
    let mut end_fragment: Option<usize> = None;

    for line in raw.split(|&b| b == b'\n') {
        let line_str = std::str::from_utf8(line).unwrap_or("").trim();
        if line_str.starts_with('<') {
            break;
        }
        if let Some((key, val)) = line_str.split_once(':') {
            let val = val.trim();
            match key.trim() {
                "StartHTML" => start_html = val.parse::<usize>().ok(),
                "EndHTML" => end_html = val.parse::<usize>().ok(),
                "StartFragment" => start_fragment = val.parse::<usize>().ok(),
                "EndFragment" => end_fragment = val.parse::<usize>().ok(),
                _ => {}
            }
        }
    }

    if let (Some(sf), Some(ef)) = (start_fragment, end_fragment)
        && sf < ef
        && ef <= raw.len()
    {
        let slice = String::from_utf8_lossy(&raw[sf..ef]);
        if let Some(cleaned) = clean_html_fragment(&slice) {
            return Some(cleaned);
        }
    }

    let lossy = String::from_utf8_lossy(raw);
    if let Some(start_idx) = lossy.find("<!--StartFragment-->") {
        let after_start = start_idx + "<!--StartFragment-->".len();
        if let Some(rel_end) = lossy[after_start..].find("<!--EndFragment-->") {
            let trimmed = lossy[after_start..after_start + rel_end].trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }

    if let (Some(sh), Some(eh)) = (start_html, end_html)
        && sh < eh
        && eh <= raw.len()
    {
        let slice = String::from_utf8_lossy(&raw[sh..eh]);
        let trimmed = slice.trim_matches('\0').trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }

    None
}

fn extract_mask_channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let shifted_mask = mask >> shift;
    if shifted_mask == 0 {
        return 0;
    }
    let raw = (pixel & mask) >> shift;
    if shifted_mask == 0xFF {
        raw as u8
    } else {
        ((u64::from(raw) * 255) / u64::from(shifted_mask)) as u8
    }
}

/// Converts a Windows `CF_DIB` / `CF_DIBV5` buffer into `(png_bytes, width, height)`.
///
/// Supports `biSize >= 40`, `BI_RGB` (24bpp with 4-byte padded row stride and 32bpp),
/// and `BI_BITFIELDS` (32bpp with optional 12-byte mask table when `biSize == 40`),
/// for both bottom-up (`biHeight > 0`) and top-down (`biHeight < 0`) layouts.
pub fn dib_to_png(dib_bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    const BI_RGB: u32 = 0;
    const BI_BITFIELDS: u32 = 3;

    if dib_bytes.len() < 40 {
        return None;
    }

    let bi_size = read_u32_le(dib_bytes, 0)? as usize;
    if bi_size < 40 || bi_size > dib_bytes.len() {
        return None;
    }

    let bi_width = read_i32_le(dib_bytes, 4)?;
    let bi_height = read_i32_le(dib_bytes, 8)?;
    if bi_width <= 0 || bi_height == 0 {
        return None;
    }

    let width = bi_width as u32;
    let top_down = bi_height < 0;
    let height = bi_height.unsigned_abs();
    let bi_bit_count = read_u16_le(dib_bytes, 14)?;
    let bi_compression = read_u32_le(dib_bytes, 16)?;
    let bi_clr_used = read_u32_le(dib_bytes, 32)?;

    let pixel_count = (width as usize).checked_mul(height as usize)?;
    let rgba_len = pixel_count.checked_mul(4)?;
    if rgba_len > MAX_DECODED_RGBA_BYTES {
        return None;
    }

    let (pixel_offset, r_mask, g_mask, b_mask, a_mask) = match (bi_compression, bi_bit_count) {
        (BI_RGB, 24) | (BI_RGB, 32) => {
            let palette_bytes = if bi_size == 40 && bi_clr_used > 0 && bi_clr_used <= 256 {
                (bi_clr_used as usize).checked_mul(4)?
            } else {
                0
            };
            (bi_size.checked_add(palette_bytes)?, 0u32, 0u32, 0u32, 0u32)
        }
        (BI_BITFIELDS, 32) => {
            let (r, g, b, a, offset) = if bi_size == 40 {
                if dib_bytes.len() < 52 {
                    return None;
                }
                (
                    read_u32_le(dib_bytes, 40)?,
                    read_u32_le(dib_bytes, 44)?,
                    read_u32_le(dib_bytes, 48)?,
                    0u32,
                    52usize,
                )
            } else if bi_size >= 52 {
                let a = if bi_size >= 56 {
                    read_u32_le(dib_bytes, 52)?
                } else {
                    0
                };
                (
                    read_u32_le(dib_bytes, 40)?,
                    read_u32_le(dib_bytes, 44)?,
                    read_u32_le(dib_bytes, 48)?,
                    a,
                    bi_size,
                )
            } else {
                return None;
            };
            (offset, r, g, b, a)
        }
        _ => return None,
    };

    let row_stride = match bi_bit_count {
        24 => (width as usize).checked_mul(3)?.checked_add(3)? & !3,
        32 => (width as usize).checked_mul(4)?,
        _ => return None,
    };
    let required_bytes = row_stride.checked_mul(height as usize)?;
    let pixel_end = pixel_offset.checked_add(required_bytes)?;
    if pixel_end > dib_bytes.len() {
        return None;
    }

    let pixels = &dib_bytes[pixel_offset..pixel_end];
    let width_usize = width as usize;
    let height_usize = height as usize;
    let mut rgba = vec![0u8; rgba_len];
    let mut alpha_or = 0u8;

    for dst_y in 0..height_usize {
        let src_y = if top_down {
            dst_y
        } else {
            height_usize - 1 - dst_y
        };
        let src_row = &pixels[src_y * row_stride..(src_y + 1) * row_stride];
        let dst_row = &mut rgba[dst_y * width_usize * 4..(dst_y + 1) * width_usize * 4];

        match (bi_compression, bi_bit_count) {
            (BI_RGB, 24) => {
                for x in 0..width_usize {
                    let s = x * 3;
                    let d = x * 4;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = 255;
                }
            }
            (BI_RGB, 32) => {
                for x in 0..width_usize {
                    let s = x * 4;
                    let d = x * 4;
                    let alpha = src_row[s + 3];
                    alpha_or |= alpha;
                    dst_row[d] = src_row[s + 2];
                    dst_row[d + 1] = src_row[s + 1];
                    dst_row[d + 2] = src_row[s];
                    dst_row[d + 3] = alpha;
                }
            }
            (BI_BITFIELDS, 32) => {
                for x in 0..width_usize {
                    let s = x * 4;
                    let d = x * 4;
                    let px = u32::from_le_bytes([
                        src_row[s],
                        src_row[s + 1],
                        src_row[s + 2],
                        src_row[s + 3],
                    ]);
                    dst_row[d] = extract_mask_channel(px, r_mask);
                    dst_row[d + 1] = extract_mask_channel(px, g_mask);
                    dst_row[d + 2] = extract_mask_channel(px, b_mask);
                    dst_row[d + 3] = if a_mask != 0 {
                        extract_mask_channel(px, a_mask)
                    } else {
                        255
                    };
                }
            }
            _ => return None,
        }
    }

    if bi_compression == BI_RGB && bi_bit_count == 32 && alpha_or == 0 {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 0xFF;
        }
    }

    let png = crate::platform::encode_rgba_to_png(width, height, &rgba).ok()?;
    if png.len() > MAX_IMAGE_PAYLOAD_BYTES {
        return None;
    }
    Some((png, width, height))
}

/// Parses a Win32 `CF_HDROP` (`DROPFILES`) payload into newline-separated file paths.
pub fn parse_hdrop_payload(bytes: &[u8]) -> Option<String> {
    const DROPFILES_SIZE: usize = 20;
    if bytes.len() < DROPFILES_SIZE {
        return None;
    }
    let p_files = read_u32_le(bytes, 0)? as usize;
    let f_wide = read_u32_le(bytes, 16)?;
    if p_files < DROPFILES_SIZE || p_files > bytes.len() {
        return None;
    }

    let data = &bytes[p_files..];
    let mut paths = Vec::new();

    if f_wide != 0 {
        let mut current = Vec::new();
        for chunk in data.as_chunks::<2>().0 {
            let unit = u16::from_le_bytes([chunk[0], chunk[1]]);
            if unit == 0 {
                if current.is_empty() {
                    break;
                }
                let path = String::from_utf16_lossy(&current);
                if !path.trim().is_empty() {
                    paths.push(path);
                }
                current.clear();
            } else {
                current.push(unit);
            }
        }
        if !current.is_empty() {
            let path = String::from_utf16_lossy(&current);
            if !path.trim().is_empty() {
                paths.push(path);
            }
        }
    } else {
        for segment in data.split(|&b| b == 0) {
            if segment.is_empty() {
                break;
            }
            let path = String::from_utf8_lossy(segment).into_owned();
            if !path.trim().is_empty() {
                paths.push(path);
            }
        }
    }

    if paths.is_empty() {
        None
    } else {
        Some(paths.join("\n"))
    }
}

pub use parse_hdrop_payload as parse_hdrop_paths_utf16;

#[cfg(test)]
mod tests {
    use super::*;

    fn build_dib_header(
        bi_size: u32,
        width: i32,
        height: i32,
        bit_count: u16,
        compression: u32,
        size_image: u32,
    ) -> Vec<u8> {
        let mut buf = Vec::with_capacity(bi_size as usize);
        buf.extend_from_slice(&bi_size.to_le_bytes());
        buf.extend_from_slice(&width.to_le_bytes());
        buf.extend_from_slice(&height.to_le_bytes());
        buf.extend_from_slice(&1u16.to_le_bytes());
        buf.extend_from_slice(&bit_count.to_le_bytes());
        buf.extend_from_slice(&compression.to_le_bytes());
        buf.extend_from_slice(&size_image.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&0i32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf
    }

    fn build_dib_32bpp(width: i32, height: i32, pixels_bgra: &[[u8; 4]]) -> Vec<u8> {
        let mut buf = build_dib_header(40, width, height, 32, 0, (pixels_bgra.len() * 4) as u32);
        for px in pixels_bgra {
            buf.extend_from_slice(px);
        }
        buf
    }

    #[test]
    fn test_parse_windows_html_clipboard_extracts_fragment() {
        let body = "<html><body><!--StartFragment--><b>bold</b><!--EndFragment--></body></html>";
        let frag_start = body.find("<b>").unwrap();
        let frag_end = body.find("<!--EndFragment-->").unwrap();
        let header_placeholder = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\nStartFragment:0000000000\r\nEndFragment:0000000000\r\n";
        let start_html = header_placeholder.len();
        let end_html = start_html + body.len();
        let start_fragment = start_html + frag_start;
        let end_fragment = start_html + frag_end;
        let payload = format!(
            "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{body}"
        );

        assert_eq!(
            parse_windows_html_clipboard(payload.as_bytes()),
            Some("<b>bold</b>".to_string())
        );
    }

    #[test]
    fn test_parse_windows_html_clipboard_fallbacks_and_edge_cases() {
        // Marker-inclusive StartFragment/EndFragment (as written by format_windows_html)
        let body = "<!DOCTYPE html>\n<html>\n<body>\n<!--StartFragment-->\n<i>hi</i>\n<!--EndFragment-->\n</body>\n</html>";
        let header_len = 105;
        let start_html = header_len;
        let end_html = start_html + body.len();
        let start_fragment = start_html + body.find("<!--StartFragment-->").unwrap();
        let end_fragment =
            start_html + body.find("<!--EndFragment-->").unwrap() + "<!--EndFragment-->".len();
        let payload = format!(
            "Version:0.9\r\nStartHTML:{start_html:010}\r\nEndHTML:{end_html:010}\r\nStartFragment:{start_fragment:010}\r\nEndFragment:{end_fragment:010}\r\n{body}"
        );
        assert_eq!(
            parse_windows_html_clipboard(payload.as_bytes()),
            Some("<i>hi</i>".to_string())
        );

        // StartHTML / EndHTML fallback without fragment markers or fragment headers
        let plain_html_body = "<p>café</p>";
        let hdr_len = "Version:0.9\r\nStartHTML:0000000000\r\nEndHTML:0000000000\r\n".len();
        let fallback_payload = format!(
            "Version:0.9\r\nStartHTML:{hdr_len:010}\r\nEndHTML:{:010}\r\n{plain_html_body}\0",
            hdr_len + plain_html_body.len()
        );
        assert_eq!(
            parse_windows_html_clipboard(fallback_payload.as_bytes()),
            Some("<p>café</p>".to_string())
        );

        assert_eq!(parse_windows_html_clipboard(b""), None);
        assert_eq!(
            parse_windows_html_clipboard(b"Version:0.9\r\nStartHTML:-1\r\n"),
            None
        );
    }

    #[test]
    fn test_dib_to_png_converts_top_down_and_bottom_up_32bpp() {
        // Top-down 2x2: row 0 = [Red, Green], row 1 = [Blue, White] in BGRA
        let top_down_bgra = [
            [0, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [255, 255, 255, 128],
        ];
        let dib_top_down = build_dib_32bpp(2, -2, &top_down_bgra);
        let (png_bytes, w, h) = dib_to_png(&dib_top_down).expect("top-down dib_to_png");
        assert_eq!((w, h), (2, 2));
        let decoded = image::load_from_memory(&png_bytes)
            .expect("valid png")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 255, 255, 128]);

        // Bottom-up 2x2: row 0 in DIB is bottom row, row 1 in DIB is top row
        let bottom_up_bgra = [
            [255, 0, 0, 255],
            [255, 255, 255, 128],
            [0, 0, 255, 255],
            [0, 255, 0, 255],
        ];
        let dib_bottom_up = build_dib_32bpp(2, 2, &bottom_up_bgra);
        let (png_bytes, w, h) = dib_to_png(&dib_bottom_up).expect("bottom-up dib_to_png");
        assert_eq!((w, h), (2, 2));
        let decoded = image::load_from_memory(&png_bytes)
            .expect("valid png")
            .to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 255, 255, 128]);
    }

    #[test]
    fn test_dib_to_png_24bpp_bitfields_and_bounds() {
        // 24bpp 3x2 bottom-up: row bytes = 9, padded stride = 12 (3 pad bytes per row)
        let mut dib24 = build_dib_header(40, 3, 2, 24, 0, 24);
        // Bottom row (y=1): Blue, Yellow, Cyan + 3 padding bytes
        dib24.extend_from_slice(&[255, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0]);
        // Top row (y=0): Red, Green, White + 3 padding bytes
        dib24.extend_from_slice(&[0, 0, 255, 0, 255, 0, 255, 255, 255, 0, 0, 0]);
        let (png24, w, h) = dib_to_png(&dib24).expect("24bpp dib_to_png");
        assert_eq!((w, h), (3, 2));
        let img24 = image::load_from_memory(&png24).unwrap().to_rgba8();
        assert_eq!(img24.get_pixel(0, 0).0, [255, 0, 0, 255]);
        assert_eq!(img24.get_pixel(1, 0).0, [0, 255, 0, 255]);
        assert_eq!(img24.get_pixel(2, 0).0, [255, 255, 255, 255]);
        assert_eq!(img24.get_pixel(0, 1).0, [0, 0, 255, 255]);
        assert_eq!(img24.get_pixel(1, 1).0, [255, 255, 0, 255]);
        assert_eq!(img24.get_pixel(2, 1).0, [0, 255, 255, 255]);

        // BI_BITFIELDS 32bpp with biSize == 40 + 12-byte mask table (top-down 1x1)
        let mut dib_bf = build_dib_header(40, 1, -1, 32, 3, 4);
        dib_bf.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
        dib_bf.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
        dib_bf.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
        dib_bf.extend_from_slice(&0x0012_3456u32.to_le_bytes()); // R=0x12, G=0x34, B=0x56
        let (png_bf, bw, bh) = dib_to_png(&dib_bf).expect("bitfields dib_to_png");
        assert_eq!((bw, bh), (1, 1));
        let img_bf = image::load_from_memory(&png_bf).unwrap().to_rgba8();
        assert_eq!(img_bf.get_pixel(0, 0).0, [0x12, 0x34, 0x56, 255]);

        // Oversized dimensions must be rejected cleanly before allocation
        let huge_header = build_dib_header(40, 100_000, 100_000, 32, 0, 0);
        assert_eq!(dib_to_png(&huge_header), None);
    }

    #[test]
    fn test_dib_to_png_4k_above_25mib_rgba_succeeds_under_25mib_png() {
        // 4K 3840x2160 32bpp DIB: raw RGBA is 33,177,600 bytes (> 25 MiB), but encodes to < 25 MiB PNG.
        let width: u32 = 3840;
        let height: u32 = 2160;
        let pixel_bytes = (width as usize) * (height as usize) * 4;
        let mut dib_4k = build_dib_header(
            40,
            width as i32,
            -(height as i32),
            32,
            0,
            pixel_bytes as u32,
        );
        dib_4k.resize(40 + pixel_bytes, 0x7F);
        // Set alpha of first pixel non-zero so we test pure size handling separately from BGRX alpha promotion.
        dib_4k[43] = 0xFF;

        let (png_bytes, out_w, out_h) = dib_to_png(&dib_4k)
            .expect("4K DIB (>25 MiB raw RGBA) must succeed when encoded PNG fits under 25 MiB");
        assert_eq!((out_w, out_h), (width, height));
        assert!(png_bytes.len() <= MAX_IMAGE_PAYLOAD_BYTES);

        let dims = image::ImageReader::with_format(
            std::io::Cursor::new(&png_bytes),
            image::ImageFormat::Png,
        )
        .into_dimensions()
        .expect("valid encoded PNG");
        assert_eq!(dims, (width, height));

        // >100 MiB RGBA (e.g. 6000x4500 = 108,000,000 bytes) must be rejected before allocation.
        let over_100mib_header = build_dib_header(40, 6000, 4500, 32, 0, 0);
        assert_eq!(dib_to_png(&over_100mib_header), None);
    }

    #[test]
    fn test_dib_to_png_32bpp_bgrx_all_zero_alpha_promotes_to_opaque() {
        // Legacy BGRX 32bpp BI_RGB where every pixel has alpha == 0 must promote alpha to 0xFF.
        let bgrx_pixels = [[10, 20, 30, 0], [40, 50, 60, 0]];
        let dib_bgrx = build_dib_32bpp(2, -1, &bgrx_pixels);
        let (png_bytes, w, h) = dib_to_png(&dib_bgrx).expect("bgrx dib_to_png");
        assert_eq!((w, h), (2, 1));
        let decoded = image::load_from_memory(&png_bytes)
            .expect("valid png")
            .to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [30, 20, 10, 0xFF]);
        assert_eq!(decoded.get_pixel(1, 0).0, [60, 50, 40, 0xFF]);

        // Genuine BGRA with mixed alpha (0 and non-zero) must preserve transparency.
        let mixed_alpha_pixels = [[10, 20, 30, 0], [40, 50, 60, 128]];
        let dib_bgra = build_dib_32bpp(2, -1, &mixed_alpha_pixels);
        let (png_mixed, _, _) = dib_to_png(&dib_bgra).expect("mixed alpha dib_to_png");
        let decoded_mixed = image::load_from_memory(&png_mixed)
            .expect("valid png")
            .to_rgba8();
        assert_eq!(decoded_mixed.get_pixel(0, 0).0, [30, 20, 10, 0]);
        assert_eq!(decoded_mixed.get_pixel(1, 0).0, [60, 50, 40, 128]);
    }

    #[test]
    fn test_parse_hdrop_payload_utf16_and_ansi() {
        let mut utf16_payload = Vec::new();
        utf16_payload.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        utf16_payload.extend_from_slice(&[0u8; 12]); // pt + fNC
        utf16_payload.extend_from_slice(&1u32.to_le_bytes()); // fWide = 1
        for unit in "C:\\one.txt\0D:\\two.png\0\0".encode_utf16() {
            utf16_payload.extend_from_slice(&unit.to_le_bytes());
        }
        assert_eq!(
            parse_hdrop_payload(&utf16_payload),
            Some("C:\\one.txt\nD:\\two.png".to_string())
        );
        assert_eq!(
            parse_hdrop_paths_utf16(&utf16_payload),
            Some("C:\\one.txt\nD:\\two.png".to_string())
        );

        let mut ansi_payload = Vec::new();
        ansi_payload.extend_from_slice(&20u32.to_le_bytes()); // pFiles
        ansi_payload.extend_from_slice(&[0u8; 12]); // pt + fNC
        ansi_payload.extend_from_slice(&0u32.to_le_bytes()); // fWide = 0
        ansi_payload.extend_from_slice(b"C:\\ansi.txt\0\0");
        assert_eq!(
            parse_hdrop_payload(&ansi_payload),
            Some("C:\\ansi.txt".to_string())
        );

        assert_eq!(parse_hdrop_payload(&[0u8; 10]), None);
    }
}
