use quick_xml::Reader;
use quick_xml::events::Event;

/// Locations listed by one sitemap document: page URLs from a `<urlset>`
/// and child sitemaps from a `<sitemapindex>`.
#[derive(Debug, Default, PartialEq)]
pub struct SitemapDoc {
    pub urls: Vec<String>,
    /// `<lastmod>` of each entry in `urls`, when given.
    pub lastmods: Vec<Option<String>>,
    pub sitemaps: Vec<String>,
    /// The XML could not be read to the end.
    pub malformed: bool,
}

/// Parse a sitemap or sitemap index. Malformed XML yields whatever was
/// read before the error, with `malformed` set.
pub fn parse(xml: &str) -> SitemapDoc {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut doc = SitemapDoc::default();
    // The element enclosing the current <loc>: "url" or "sitemap".
    let mut parent: Option<Vec<u8>> = None;
    // How deep inside that element the reader is: 1 for its own children.
    // Only those count, so the <image:loc> inside <image:image> (and video,
    // news and similar extensions) is never read as the page address.
    let mut depth = 0usize;
    // The text element being read: "loc" or "lastmod".
    let mut field: Option<&'static str> = None;
    let (mut loc, mut lastmod) = (String::new(), String::new());

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name();
                if parent.is_none() && matches!(name.as_ref(), b"url" | b"sitemap") {
                    parent = Some(name.as_ref().to_vec());
                    depth = 0;
                    loc.clear();
                    lastmod.clear();
                } else if parent.is_some() {
                    depth += 1;
                    if depth == 1 {
                        match name.as_ref() {
                            b"loc" if loc.is_empty() => field = Some("loc"),
                            b"lastmod" => field = Some("lastmod"),
                            _ => {}
                        }
                    }
                }
            }
            Ok(Event::Text(t)) => {
                if let (Some(f), Ok(text)) = (field, t.unescape()) {
                    if f == "loc" { loc.push_str(&text) } else { lastmod.push_str(&text) }
                }
            }
            Ok(Event::CData(t)) => {
                let text = String::from_utf8_lossy(&t);
                match field {
                    Some("loc") => loc.push_str(&text),
                    Some(_) => lastmod.push_str(&text),
                    None => {}
                }
            }
            Ok(Event::End(e)) => {
                if depth > 0 {
                    depth -= 1;
                    field = None;
                } else if parent.as_deref() == Some(e.local_name().as_ref()) {
                    let v = loc.trim().to_string();
                    if !v.is_empty() {
                        match parent.as_deref() {
                            Some(b"sitemap") => doc.sitemaps.push(v),
                            _ => {
                                doc.urls.push(v);
                                let m = lastmod.trim();
                                doc.lastmods.push((!m.is_empty()).then(|| m.to_string()));
                            }
                        }
                    }
                    parent = None;
                    field = None;
                }
            }
            Ok(Event::Eof) => break,
            Err(_) => {
                doc.malformed = true;
                break;
            }
            _ => {}
        }
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urlset() {
        let d = parse(
            r#"<?xml version="1.0"?><urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
            <url><loc> https://example.com/a?x=1&amp;y=2 </loc><lastmod>2024-01-01</lastmod></url>
            <url><loc><![CDATA[https://example.com/b]]></loc></url></urlset>"#,
        );
        assert_eq!(d.urls, vec!["https://example.com/a?x=1&y=2", "https://example.com/b"]);
        assert_eq!(d.lastmods, vec![Some("2024-01-01".to_string()), None]);
        assert!(!d.malformed);
        assert!(d.sitemaps.is_empty());
    }

    #[test]
    fn image_and_video_extensions_are_not_page_addresses() {
        let d = parse(
            r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9" xmlns:image="http://www.google.com/schemas/sitemap-image/1.1" xmlns:video="http://www.google.com/schemas/sitemap-video/1.1">
            <url><loc>https://example.com/item/a</loc>
              <image:image><image:loc>https://example.com/item/a/parts.svg</image:loc></image:image>
              <image:image><image:loc>https://example.com/item/a/photo.png</image:loc></image:image>
              <lastmod>2026-09-27</lastmod></url>
            <url><image:image><image:loc>https://example.com/i.png</image:loc></image:image><loc>https://example.com/b</loc>
              <video:video><video:content_loc>https://example.com/v.mp4</video:content_loc></video:video></url>
            <url><loc>https://example.com/c</loc><xhtml:link rel="alternate" hreflang="de" href="https://example.com/de/c"/></url>
            </urlset>"#,
        );
        assert_eq!(d.urls, vec!["https://example.com/item/a", "https://example.com/b", "https://example.com/c"]);
        assert_eq!(d.lastmods[0].as_deref(), Some("2026-09-27"));
        assert!(!d.malformed);
    }

    #[test]
    fn index() {
        let d = parse(
            r#"<sitemapindex><sitemap><loc>https://example.com/s1.xml</loc></sitemap></sitemapindex>"#,
        );
        assert_eq!(d.sitemaps, vec!["https://example.com/s1.xml"]);
        assert!(d.urls.is_empty());
    }
}
