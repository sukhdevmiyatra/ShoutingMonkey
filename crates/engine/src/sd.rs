//! What a page's JSON-LD says beyond its types: references that lead
//! nowhere, rich-result types missing their required properties, FAQ
//! answers the visitor cannot see, and the page's publish and update dates.

use serde_json::{Map, Value};
use std::collections::HashSet;

/// Findings from a page's JSON-LD blocks.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Findings {
    /// `{"@id": ...}` references to nodes this page does not define.
    pub unresolved_ids: u32,
    /// "Type: property, property" for rich-result types missing required
    /// properties, joined with "; ". `None` when nothing is missing.
    pub missing: Option<String>,
    /// FAQPage questions whose text does not appear on the page.
    pub faq_hidden: u32,
    pub date_published: Option<String>,
    pub date_modified: Option<String>,
    /// Date values that are not ISO 8601 dates.
    pub date_invalid: u32,
}

/// Properties Google requires for a rich result of each type. `a|b` means
/// either will do.
const REQUIRED: &[(&str, &[&str])] = &[
    ("Product", &["name", "offers|review|aggregateRating"]),
    ("Recipe", &["name", "image"]),
    ("Event", &["name", "startDate", "location"]),
    ("JobPosting", &["title", "description", "datePosted", "hiringOrganization", "jobLocation|jobLocationType"]),
    ("LocalBusiness", &["name", "address"]),
    ("Restaurant", &["name", "address"]),
    ("Store", &["name", "address"]),
    ("BreadcrumbList", &["itemListElement"]),
    ("FAQPage", &["mainEntity"]),
    ("QAPage", &["mainEntity"]),
    ("VideoObject", &["name", "thumbnailUrl", "uploadDate"]),
    ("HowTo", &["name", "step"]),
    ("Course", &["name", "description"]),
    ("SoftwareApplication", &["name", "offers", "aggregateRating|review"]),
    ("Dataset", &["name", "description"]),
];

fn types(node: &Map<String, Value>) -> Vec<&str> {
    match node.get("@type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => vec![],
    }
}

fn present(node: &Map<String, Value>, key: &str) -> bool {
    match node.get(key) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.trim().is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(_) => true,
    }
}

/// A node that only points at another: `{"@id": "..."}`.
fn reference(node: &Map<String, Value>) -> Option<&str> {
    (node.len() == 1).then(|| node.get("@id")?.as_str()).flatten()
}

/// Every object in a JSON-LD value, depth first, with whether it is a
/// top-level entity (a block's root or an `@graph` member).
fn walk<'a>(v: &'a Value, top: bool, depth: u32, out: &mut Vec<(&'a Map<String, Value>, bool)>) {
    if depth > 12 {
        return;
    }
    match v {
        Value::Array(items) => items.iter().for_each(|i| walk(i, top, depth + 1, out)),
        Value::Object(map) => {
            out.push((map, top));
            for (k, child) in map {
                walk(child, k == "@graph", depth + 1, out);
            }
        }
        _ => {}
    }
}

/// A date value that is not ISO 8601.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BadDate;

/// `YYYY-MM-DD` from an ISO 8601 date or date-time; `Err` when the value is
/// not one. A bare year or year-month is valid but names no day.
pub fn iso_date(s: &str) -> Result<Option<String>, BadDate> {
    let s = s.trim();
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r.clone()).is_some_and(|x| x.iter().all(u8::is_ascii_digit));
    if b.len() == 4 && digits(0..4) || b.len() == 7 && digits(0..4) && b[4] == b'-' && digits(5..7) {
        return Ok(None);
    }
    if b.len() < 10 || !digits(0..4) || b[4] != b'-' || !digits(5..7) || b[7] != b'-' || !digits(8..10) {
        return Err(BadDate);
    }
    if b.len() > 10 && !matches!(b[10], b'T' | b't' | b' ') {
        return Err(BadDate);
    }
    let (y, m, d): (u32, u32, u32) = (s[0..4].parse().unwrap(), s[5..7].parse().unwrap(), s[8..10].parse().unwrap());
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let days = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(BadDate),
    };
    if d == 0 || d > days {
        return Err(BadDate);
    }
    Ok(Some(s[..10].to_string()))
}

/// Lowercase words only, so text compares however it was marked up.
pub fn words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if in_tag => {}
            c if c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => out.push(' '),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Examine the parsed JSON-LD blocks of a page whose visible text, reduced
/// by `words`, is `page_words`.
pub fn examine(blocks: &[Value], page_words: &str) -> Findings {
    let mut nodes = vec![];
    for b in blocks {
        walk(b, true, 0, &mut nodes);
    }
    let mut f = Findings::default();

    let defined: HashSet<&str> = nodes
        .iter()
        .filter(|(n, _)| reference(n).is_none())
        .filter_map(|(n, _)| n.get("@id")?.as_str())
        .collect();
    f.unresolved_ids = nodes
        .iter()
        .filter_map(|(n, _)| reference(n))
        .filter(|id| !defined.contains(id))
        .collect::<HashSet<_>>()
        .len() as u32;

    let mut missing: Vec<String> = vec![];
    for (n, top) in &nodes {
        if !top {
            continue;
        }
        for t in types(n) {
            let Some((_, req)) = REQUIRED.iter().find(|(name, _)| *name == t) else { continue };
            let lacking: Vec<&str> = req.iter().filter(|r| !r.split('|').any(|k| present(n, k))).copied().collect();
            if !lacking.is_empty() {
                let line = format!("{t}: {}", lacking.iter().map(|l| l.replace('|', " or ")).collect::<Vec<_>>().join(", "));
                if !missing.contains(&line) {
                    missing.push(line);
                }
            }
        }
    }
    f.missing = (!missing.is_empty()).then(|| missing.join("; "));

    for (n, _) in &nodes {
        if !types(n).contains(&"FAQPage") {
            continue;
        }
        let questions: Vec<&Value> = match n.get("mainEntity") {
            Some(Value::Array(a)) => a.iter().collect(),
            Some(v @ Value::Object(_)) => vec![v],
            _ => vec![],
        };
        for q in questions {
            let Some(name) = q.get("name").and_then(Value::as_str) else { continue };
            let w = words(name);
            // A long question need only be shown in part: its first 80 characters.
            let probe: String = w.chars().take(80).collect();
            let probe = probe.rsplit_once(' ').filter(|_| w.len() > 80).map_or(probe.as_str(), |(a, _)| a).to_string();
            if !probe.is_empty() && !page_words.contains(&probe) {
                f.faq_hidden += 1;
            }
        }
    }

    for (n, _) in &nodes {
        for (key, slot) in [("datePublished", &mut f.date_published), ("dateModified", &mut f.date_modified)] {
            if let Some(Value::String(s)) = n.get(key) {
                match iso_date(s) {
                    Ok(d) => {
                        if slot.is_none() {
                            *slot = d;
                        }
                    }
                    Err(BadDate) => f.date_invalid += 1,
                }
            }
        }
    }
    f
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(iso_date("2024-02-29T10:00:00+01:00"), Ok(Some("2024-02-29".into())));
        assert_eq!(iso_date(" 2023-12-01 "), Ok(Some("2023-12-01".into())));
        assert_eq!(iso_date("2024"), Ok(None));
        assert_eq!(iso_date("2023-02-29"), Err(BadDate));
        assert_eq!(iso_date("01/02/2024"), Err(BadDate));
        assert_eq!(iso_date("March 3, 2024"), Err(BadDate));
        assert_eq!(iso_date("2024-13-01"), Err(BadDate));
    }

    #[test]
    fn findings() {
        let blocks: Vec<Value> = vec![
            serde_json::json!({"@context": "https://schema.org", "@graph": [
                {"@type": "WebPage", "@id": "#page", "publisher": {"@id": "#org"}, "isPartOf": {"@id": "#site"},
                 "datePublished": "2024-05-01", "dateModified": "yesterday"},
                {"@type": "WebSite", "@id": "#site"},
                {"@type": "Product", "name": "Mug", "offers": {"@type": "Offer", "price": "5"}},
                {"@type": "Event", "name": "Launch"}
            ]}),
            serde_json::json!({"@type": "FAQPage", "mainEntity": [
                {"@type": "Question", "name": "Is it <b>free</b>?", "acceptedAnswer": {"text": "Yes"}},
                {"@type": "Question", "name": "Where is the secret answer?"}
            ]}),
        ];
        let f = examine(&blocks, &words("Questions. Is it free? Yes, it is."));
        assert_eq!(f.unresolved_ids, 1, "#org is referenced but never defined");
        assert_eq!(f.missing.as_deref(), Some("Event: startDate, location"));
        assert_eq!(f.faq_hidden, 1);
        assert_eq!((f.date_published.as_deref(), f.date_modified, f.date_invalid), (Some("2024-05-01"), None, 1));
    }
}
