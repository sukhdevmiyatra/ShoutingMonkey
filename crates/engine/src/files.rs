//! What can be read from non-HTML files without a full decoder: a PDF's
//! title, page count and whether it has a text layer, and an image's pixel
//! dimensions from its header.

use std::io::Read;

#[derive(Debug, Default, Clone, PartialEq)]
pub struct FileInfo {
    pub title: Option<String>,
    pub pages: Option<u32>,
    /// The PDF uses fonts, so it has selectable text; false for scans.
    pub has_text: Option<bool>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    hay.get(from..)?.windows(needle.len()).position(|w| w == needle).map(|p| p + from)
}

/// Most bytes inflated from all of a PDF's streams together, so a hostile
/// file cannot expand without limit.
const INFLATE_CAP: u64 = 16 << 20;

/// The data of a stream object, inflated when it is Flate-compressed.
fn stream_data(body: &[u8], budget: &mut u64) -> Option<Vec<u8>> {
    let s = find(body, b"stream", 0)?;
    let dict = &body[..s];
    let mut start = s + 6;
    while matches!(body.get(start), Some(b'\r' | b'\n')) {
        start += 1;
    }
    let end = body.windows(9).rposition(|w| w == b"endstream").filter(|e| *e >= start).unwrap_or(body.len());
    let data = &body[start..end];
    if find(dict, b"/FlateDecode", 0).is_some() {
        let mut out = vec![];
        let _ = flate2::read::ZlibDecoder::new(data).take(*budget).read_to_end(&mut out);
        *budget = budget.saturating_sub(out.len() as u64);
        Some(out)
    } else {
        Some(data.to_vec())
    }
}

/// Every object of a PDF by number, including those packed into object
/// streams (PDF 1.5+), with each object's dictionary text.
fn pdf_objects(pdf: &[u8]) -> (std::collections::HashMap<u32, Vec<u8>>, Vec<u8>) {
    use std::collections::HashMap;
    let header = regex::bytes::Regex::new(r"(\d+)\s+\d+\s+obj\b").expect("static regex");
    let mut objects: HashMap<u32, Vec<u8>> = HashMap::new();
    let mut xmp = vec![];
    let mut budget = INFLATE_CAP;
    let starts: Vec<(usize, usize, u32)> = header
        .captures_iter(pdf)
        .filter_map(|c| {
            let m = c.get(0)?;
            Some((m.start(), m.end(), std::str::from_utf8(&c[1]).ok()?.parse().ok()?))
        })
        .collect();
    for (k, (_, body_start, num)) in starts.iter().enumerate() {
        let next = starts.get(k + 1).map_or(pdf.len(), |n| n.0);
        let body = &pdf[*body_start..next];
        let body = find(body, b"endobj", 0).map_or(body, |e| &body[..e]);
        if find(body, b"/ObjStm", 0).is_some() {
            if let Some(data) = stream_data(body, &mut budget) {
                let first = number_after(body, b"/First").unwrap_or(0) as usize;
                let head = String::from_utf8_lossy(data.get(..first.min(data.len())).unwrap_or(&[])).into_owned();
                let pairs: Vec<u32> = head.split_whitespace().filter_map(|t| t.parse().ok()).collect();
                let offsets: Vec<(u32, usize)> = pairs.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0], first + c[1] as usize)).collect();
                for (n, (obj, at)) in offsets.iter().enumerate() {
                    let end = offsets.get(n + 1).map_or(data.len(), |o| o.1).min(data.len());
                    if *at < end {
                        objects.entry(*obj).or_insert_with(|| data[*at..end].to_vec());
                    }
                }
            }
        } else if (find(body, b"/Metadata", 0).is_some() || find(body, b"/XML", 0).is_some())
            && let Some(data) = stream_data(body, &mut budget)
        {
            xmp.extend_from_slice(&data);
        }
        // A later object with the same number is an incremental update.
        let dict_end = find(body, b"stream", 0).unwrap_or(body.len());
        objects.insert(*num, body[..dict_end].to_vec());
    }
    (objects, xmp)
}

/// The integer after `key` in a dictionary, such as `/Count 12`.
fn number_after(b: &[u8], key: &[u8]) -> Option<i64> {
    let mut at = 0;
    while let Some(p) = find(b, key, at) {
        at = p + key.len();
        if b.get(at).is_some_and(u8::is_ascii_alphabetic) {
            continue; // "/Counter", not "/Count"
        }
        let rest = &b[at..];
        let digits: Vec<u8> = rest.iter().copied().skip_while(u8::is_ascii_whitespace).take_while(|c| c.is_ascii_digit() || *c == b'-').collect();
        if let Some(n) = std::str::from_utf8(&digits).ok().and_then(|d| d.parse().ok()) {
            return Some(n);
        }
    }
    None
}

/// The object a dictionary entry points at, e.g. `/Pages 3 0 R`.
fn reference_after(b: &[u8], key: &[u8]) -> Option<u32> {
    let re = regex::bytes::Regex::new(&format!(r"{}\s+(\d+)\s+\d+\s+R", regex::escape(std::str::from_utf8(key).ok()?))).ok()?;
    re.captures_iter(b).last().and_then(|c| std::str::from_utf8(&c[1]).ok()?.parse().ok())
}

/// A PDF literal `(...)` or hex `<...>` string starting at `b[i]`.
fn pdf_string(b: &[u8], mut i: usize) -> Option<String> {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    let bytes: Vec<u8> = match *b.get(i)? {
        b'(' => {
            let (mut depth, mut out, mut j) = (1, vec![], i + 1);
            while let Some(&c) = b.get(j) {
                match c {
                    b'\\' => {
                        j += 1;
                        match b.get(j) {
                            Some(b'n') => out.push(b'\n'),
                            Some(b'r') => out.push(b'\r'),
                            Some(b't') => out.push(b'\t'),
                            Some(d @ b'0'..=b'7') => {
                                let mut v = (d - b'0') as u32;
                                for _ in 0..2 {
                                    match b.get(j + 1) {
                                        Some(d @ b'0'..=b'7') => {
                                            v = v * 8 + (d - b'0') as u32;
                                            j += 1;
                                        }
                                        _ => break,
                                    }
                                }
                                out.push(v as u8);
                            }
                            Some(&o) => out.push(o),
                            None => break,
                        }
                    }
                    b'(' => {
                        depth += 1;
                        out.push(c);
                    }
                    b')' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                        out.push(c);
                    }
                    _ => out.push(c),
                }
                j += 1;
            }
            out
        }
        b'<' => {
            let end = find(b, b">", i)?;
            let hex: Vec<u8> = b[i + 1..end].iter().copied().filter(u8::is_ascii_hexdigit).collect();
            hex.chunks(2)
                .filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok().map(|v| if c.len() == 1 { v << 4 } else { v }))
                .collect()
        }
        _ => return None,
    };
    // UTF-16BE with a byte order mark, else PDFDocEncoding (close to Latin-1).
    let text = if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..].chunks(2).filter(|c| c.len() == 2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&units)
    } else {
        bytes.iter().map(|&c| c as char).collect()
    };
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then_some(t)
}

/// The text of the first XMP `<dc:title>` entry.
fn xmp_title(b: &[u8]) -> Option<String> {
    let s = find(b, b"<dc:title", 0)?;
    let e = find(b, b"</dc:title>", s)?;
    let inner = String::from_utf8_lossy(&b[s..e]);
    let mut text = String::new();
    let mut in_tag = false;
    for c in inner.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => text.push(c),
            _ => {}
        }
    }
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!t.is_empty()).then_some(t)
}

/// Inspect a PDF. `complete` is false when only the start of the file was
/// read: then nothing is concluded from what was not found.
pub fn pdf(bytes: &[u8], complete: bool) -> FileInfo {
    if !bytes.starts_with(b"%PDF") {
        return FileInfo::default();
    }
    let (objects, xmp) = pdf_objects(bytes);
    // The document title lives in the Info dictionary the trailer names
    // (outline entries have /Title too, so a plain search would mislead),
    // or in the XMP metadata.
    let title = reference_after(bytes, b"/Info")
        .and_then(|n| objects.get(&n))
        .and_then(|info| find(info, b"/Title", 0).and_then(|p| pdf_string(info, p + 6)))
        .or_else(|| xmp_title(&xmp));
    // Page count: /Count of the page tree the catalog names.
    let is_type = |o: &[u8], t: &[u8]| {
        [b"/Type /".as_slice(), b"/Type/".as_slice()].iter().any(|k| {
            let mut needle = k.to_vec();
            needle.extend_from_slice(t);
            let mut at = 0;
            while let Some(p) = find(o, &needle, at) {
                at = p + needle.len();
                if !o.get(at).is_some_and(u8::is_ascii_alphanumeric) {
                    return true;
                }
            }
            false
        })
    };
    let root = objects
        .values()
        .find(|o| is_type(o, b"Catalog"))
        .and_then(|c| reference_after(c, b"/Pages"))
        .and_then(|n| objects.get(&n))
        .and_then(|p| number_after(p, b"/Count"));
    let pages = root
        .or_else(|| objects.values().filter(|o| is_type(o, b"Pages")).filter_map(|o| number_after(o, b"/Count")).max())
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| Some(objects.values().filter(|o| is_type(o, b"Page")).count() as u32).filter(|n| *n > 0));
    let fonts = objects.values().any(|o| find(o, b"/Font", 0).is_some());
    FileInfo {
        title,
        pages: pages.or(complete.then_some(0)),
        has_text: (fonts || complete).then_some(fonts),
        ..Default::default()
    }
}

/// Pixel size from a PNG, GIF, JPEG or WebP header.
pub fn image_size(b: &[u8]) -> FileInfo {
    let be16 = |i: usize| b.get(i..i + 2).map(|x| u16::from_be_bytes([x[0], x[1]]) as u32);
    let le16 = |i: usize| b.get(i..i + 2).map(|x| u16::from_le_bytes([x[0], x[1]]) as u32);
    let be32 = |i: usize| b.get(i..i + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    let le24 = |i: usize| b.get(i..i + 3).map(|x| x[0] as u32 | (x[1] as u32) << 8 | (x[2] as u32) << 16);
    let size = if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        be32(16).zip(be32(20))
    } else if b.starts_with(b"GIF8") {
        le16(6).zip(le16(8))
    } else if b.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        let mut found = None;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = b[i + 1];
            if marker == 0xFF {
                i += 1;
                continue;
            }
            // Start-of-frame markers, except DHT (C4), JPG (C8) and DAC (CC).
            if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
                found = be16(i + 7).zip(be16(i + 5));
                break;
            }
            if matches!(marker, 0xD8 | 0x01 | 0xD0..=0xD7) {
                i += 2;
                continue;
            }
            match be16(i + 2) {
                Some(len) => i += 2 + len as usize,
                None => break,
            }
        }
        found
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        match b.get(12..16) {
            Some(b"VP8 ") => le16(26).zip(le16(28)).map(|(w, h)| (w & 0x3FFF, h & 0x3FFF)),
            Some(b"VP8L") => b.get(21..25).map(|x| {
                let v = u32::from_le_bytes([x[0], x[1], x[2], x[3]]);
                ((v & 0x3FFF) + 1, ((v >> 14) & 0x3FFF) + 1)
            }),
            Some(b"VP8X") => le24(24).zip(le24(27)).map(|(w, h)| (w + 1, h + 1)),
            _ => None,
        }
    } else {
        None
    };
    FileInfo { width: size.map(|s| s.0), height: size.map(|s| s.1), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn pdf_basics() {
        let plain = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R /Outlines 7 0 R >> endobj\n2 0 obj << /Type /Pages /Count 2 >> endobj\n3 0 obj << /Type /Page /Resources << /Font << /F1 4 0 R >> >> >> endobj\n5 0 obj << /Type /Page >> endobj\n7 0 obj << /Title (A bookmark) /Count 3 >> endobj\n6 0 obj << /Title (Annual \\(2024\\) report) >> endobj\ntrailer << /Root 1 0 R /Info 6 0 R >>\n%%EOF";
        let i = pdf(plain, true);
        assert_eq!((i.title.as_deref(), i.pages, i.has_text), (Some("Annual (2024) report"), Some(2), Some(true)));

        // Info and page objects packed in a compressed object stream, the
        // title in UTF-16 hex; an outline entry's /Title must not be taken,
        // and there are no fonts (a scan).
        let objs = "<< /Title <FEFF00480069> >> << /Type /Page /Resources << /XObject << /Im1 9 0 R >> >> >>";
        let header = format!("4 0 5 {} ", objs.find(" << /Type").unwrap() + 1);
        let mut z = flate2::write::ZlibEncoder::new(vec![], flate2::Compression::default());
        z.write_all(format!("{header}{objs}").as_bytes()).unwrap();
        let packed = z.finish().unwrap();
        let mut scan = b"%PDF-1.7\n1 0 obj << /Title (Chapter one) /Parent 2 0 R >> endobj\n".to_vec();
        scan.extend_from_slice(format!("7 0 obj << /Type /ObjStm /N 2 /First {} /Filter /FlateDecode >>\nstream\n", header.len()).as_bytes());
        scan.extend_from_slice(&packed);
        scan.extend_from_slice(b"\nendstream\nendobj\n8 0 obj << /Type /XRef /Info 4 0 R /Root 9 0 R >> endobj\n%%EOF");
        let i = pdf(&scan, true);
        assert_eq!((i.title.as_deref(), i.pages, i.has_text), (Some("Hi"), Some(1), Some(false)));

        assert_eq!(pdf(b"%PDF-1.4\n", false), FileInfo { pages: None, has_text: None, ..Default::default() });
        assert_eq!(pdf(b"%PDF-1.4\n", true).pages, Some(0));
        assert_eq!(pdf(b"<html>", true), FileInfo::default());
    }

    #[test]
    fn image_headers() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&3000u32.to_be_bytes());
        png.extend_from_slice(&200u32.to_be_bytes());
        assert_eq!((image_size(&png).width, image_size(&png).height), (Some(3000), Some(200)));
        let gif = b"GIF89a\x40\x01\xf0\x00";
        assert_eq!((image_size(gif).width, image_size(gif).height), (Some(320), Some(240)));
        // JPEG: SOI, an APP0 segment, then SOF0 with height 480, width 640.
        let jpg = [0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC0, 0, 11, 8, 0x01, 0xE0, 0x02, 0x80, 3, 0, 0, 0];
        assert_eq!((image_size(&jpg).width, image_size(&jpg).height), (Some(640), Some(480)));
        assert_eq!(image_size(b"<svg/>").width, None);
    }
}
