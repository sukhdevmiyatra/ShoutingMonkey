//! Post-crawl analysis: figures that need the whole crawl, worked out once
//! it has finished and written back to the `urls` table.
//!
//! - near duplicates: pages whose main content SimHash is within
//!   `NEAR_DUPLICATE_BITS` bits of another page's
//! - link score: a 0–100 PageRank over internal, followed links
//! - redirect loops: redirects whose chain comes back to a URL already on it
//! - title template: the brand most titles share (" | Brand"), and the
//!   pages whose title is only that brand or leaves the template

use std::collections::HashMap;

use rusqlite::params;

use crate::store::{Store, value_text};

/// Hashes this many bits apart or fewer count as near duplicates (about 95%
/// similar for 64-bit SimHash).
pub const NEAR_DUPLICATE_BITS: u32 = 3;
/// Pages with less main content than this are too short to compare.
const MIN_WORDS: i64 = 50;
const DAMPING: f64 = 0.85;
const ITERATIONS: usize = 25;

pub fn run(store: &Store) -> anyhow::Result<()> {
    let near = near_duplicates(store)?;
    let score = link_scores(store)?;
    let loops = redirect_loops(store)?;
    let t = store.table("SELECT url, title FROM urls WHERE internal = 1 AND resource_type = 'html' AND status = 200 AND title IS NOT NULL AND depth > 0")?;
    let titles: Vec<(String, String)> = t.rows.iter().map(|r| (value_text(&r[0]), value_text(&r[1]))).collect();
    let (brand_only, off_template) = title_template(&titles);
    let tx = store.conn().unchecked_transaction()?;
    tx.execute("UPDATE urls SET near_duplicates = NULL, link_score = NULL, redirect_loop = NULL, title_brand_only = NULL, title_off_template = NULL", [])?;
    {
        let mut set = tx.prepare("UPDATE urls SET title_brand_only = 1 WHERE url = ?1")?;
        for url in &brand_only {
            set.execute([url])?;
        }
        let mut set = tx.prepare("UPDATE urls SET title_off_template = 1 WHERE url = ?1")?;
        for url in &off_template {
            set.execute([url])?;
        }
        let mut set_loop = tx.prepare("UPDATE urls SET redirect_loop = 1 WHERE url = ?1")?;
        for url in &loops {
            set_loop.execute([url])?;
        }
        let mut set_near = tx.prepare("UPDATE urls SET near_duplicates = ?2 WHERE url = ?1")?;
        for (url, n) in &near {
            set_near.execute(params![url, *n as i64])?;
        }
        let mut set_score = tx.prepare("UPDATE urls SET link_score = ?2 WHERE url = ?1")?;
        for (url, s) in &score {
            set_score.execute(params![url, (s * 10.0).round() / 10.0])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Redirects whose chain, followed through the crawl's own records, comes
/// back to a URL already on it (A -> B -> A). Every URL on the loop is
/// reported; a chain that only leads into a loop is a redirect chain.
fn redirect_loops(store: &Store) -> anyhow::Result<Vec<String>> {
    let t = store.table("SELECT url, redirect_to FROM urls WHERE status BETWEEN 300 AND 399 AND redirect_to IS NOT NULL")?;
    let next: HashMap<String, String> = t.rows.iter().map(|r| (value_text(&r[0]), value_text(&r[1]))).collect();
    let mut on_loop = std::collections::HashSet::new();
    for start in next.keys() {
        let mut path = vec![start.as_str()];
        let mut at = start.as_str();
        while let Some(to) = next.get(at) {
            if let Some(i) = path.iter().position(|p| *p == to.as_str()) {
                on_loop.extend(path[i..].iter().map(|s| s.to_string()));
                break;
            }
            if path.len() > 50 {
                break;
            }
            path.push(to.as_str());
            at = to.as_str();
        }
    }
    let mut v: Vec<String> = on_loop.into_iter().collect();
    v.sort();
    Ok(v)
}

const TITLE_SEPARATORS: &[&str] = &[" | ", " - ", " – ", " — ", " · ", " • ", " :: ", " » ", " : "];

/// The part of a title after its last separator, and before its first.
fn title_affixes(title: &str) -> Option<(&str, &str)> {
    let last = TITLE_SEPARATORS.iter().filter_map(|s| title.rfind(s).map(|i| (i, s.len()))).max_by_key(|x| x.0)?;
    let first = TITLE_SEPARATORS.iter().filter_map(|s| title.find(s)).min()?;
    Some((title[last.0 + last.1..].trim(), title[..first].trim()))
}

/// Pages (other than the start page) whose title is nothing but the brand
/// most titles share, and, when nearly all titles follow one template,
/// those that do not.
fn title_template(titles: &[(String, String)]) -> (Vec<String>, Vec<String>) {
    let mut counts: HashMap<(bool, String), usize> = HashMap::new();
    for (_, t) in titles {
        if let Some((suffix, prefix)) = title_affixes(t) {
            *counts.entry((true, suffix.to_lowercase())).or_default() += 1;
            *counts.entry((false, prefix.to_lowercase())).or_default() += 1;
        }
    }
    let Some(((is_suffix, brand), n)) = counts.into_iter().filter(|((_, a), _)| !a.is_empty()).max_by_key(|(k, n)| (*n, k.0)) else {
        return (vec![], vec![]);
    };
    if n < 5 || n * 2 < titles.len() {
        return (vec![], vec![]);
    }
    let strict = n >= 10 && n * 10 >= titles.len() * 8;
    // Another affix several pages share is a second template, such as a
    // section's own name ("| Python Software Foundation"), not a mistake.
    let mut shared: HashMap<String, usize> = HashMap::new();
    for (_, t) in titles {
        if let Some((s, p)) = title_affixes(t) {
            *shared.entry(s.to_lowercase()).or_default() += 1;
            if p.to_lowercase() != s.to_lowercase() {
                *shared.entry(p.to_lowercase()).or_default() += 1;
            }
        }
    }
    let judged: Vec<(&String, String, bool, bool)> = titles
        .iter()
        .map(|(url, t)| {
            let affixes = title_affixes(t).map(|(s, p)| (s.to_lowercase(), p.to_lowercase()));
            let follows = affixes.as_ref().is_some_and(|(s, p)| if is_suffix { *s == brand } else { *p == brand });
            let other = !follows && affixes.as_ref().is_some_and(|(s, p)| shared.get(s).is_some_and(|c| *c >= 3) || shared.get(p).is_some_and(|c| *c >= 3));
            (url, t.trim().to_lowercase(), follows, other)
        })
        .collect();
    // Nearly all pages outside the other templates follow the main one.
    let considered = judged.iter().filter(|j| !j.3 && j.1 != brand).count();
    let strict = strict || (n >= 10 && n * 10 >= considered * 8);
    let (mut only, mut off) = (vec![], vec![]);
    for (url, lower, follows, other_template) in judged {
        if lower == brand {
            // A language's home page (/de/, /pt-br/) may carry the brand alone.
            if !language_home(url) {
                only.push(url.clone());
            }
        } else if strict && !follows && !other_template {
            off.push(url.clone());
        }
    }
    (only, off)
}

/// A URL whose path is only a language code, like /it/ or /pt-br/.
fn language_home(url: &str) -> bool {
    let Ok(u) = url::Url::parse(url) else { return false };
    let seg = u.path().trim_matches('/');
    let mut parts = seg.split(['-', '_']);
    let lang = parts.next().unwrap_or("");
    (2..=3).contains(&lang.len())
        && lang.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|p| (2..=4).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
        && !seg.contains('/')
}

/// For every comparable page, how many other pages are near duplicates.
fn near_duplicates(store: &Store) -> anyhow::Result<Vec<(String, usize)>> {
    let t = store.table(&format!(
        "SELECT url, simhash FROM urls WHERE internal = 1 AND resource_type = 'html' AND status = 200
         AND simhash IS NOT NULL AND word_count >= {MIN_WORDS}"
    ))?;
    let pages: Vec<(String, u64)> = t
        .rows
        .iter()
        .filter_map(|r| Some((value_text(&r[0]), u64::from_str_radix(&value_text(&r[1]), 16).ok()?)))
        .filter(|(_, h)| *h != 0)
        .collect();
    // Hashes within 3 bits agree on at least one of four 16-bit bands, so
    // only pages sharing a band need comparing.
    let mut matches: Vec<std::collections::HashSet<usize>> = vec![Default::default(); pages.len()];
    for band in 0..4 {
        let mut buckets: HashMap<u16, Vec<usize>> = HashMap::new();
        for (i, (_, h)) in pages.iter().enumerate() {
            buckets.entry((h >> (band * 16)) as u16).or_default().push(i);
        }
        for members in buckets.values() {
            for (a, &i) in members.iter().enumerate() {
                for &j in &members[a + 1..] {
                    if (pages[i].1 ^ pages[j].1).count_ones() <= NEAR_DUPLICATE_BITS {
                        matches[i].insert(j);
                        matches[j].insert(i);
                    }
                }
            }
        }
    }
    Ok(pages.into_iter().zip(matches).map(|((url, _), m)| (url, m.len())).collect())
}

/// PageRank over internal followed anchor links between crawled pages,
/// scaled logarithmically to 0–100 (the best-linked page scores 100).
fn link_scores(store: &Store) -> anyhow::Result<Vec<(String, f64)>> {
    let nodes = store.table("SELECT url FROM urls WHERE internal = 1 AND resource_type = 'html' AND status = 200")?;
    let urls: Vec<String> = nodes.rows.iter().map(|r| value_text(&r[0])).collect();
    let n = urls.len();
    if n == 0 {
        return Ok(vec![]);
    }
    let index: HashMap<&str, usize> = urls.iter().enumerate().map(|(i, u)| (u.as_str(), i)).collect();
    let edges = store.table("SELECT DISTINCT from_url, to_url FROM links WHERE kind = 'a' AND nofollow = 0 AND to_internal = 1")?;
    let mut out: Vec<Vec<usize>> = vec![vec![]; n];
    for r in &edges.rows {
        if let (Some(&a), Some(&b)) = (index.get(value_text(&r[0]).as_str()), index.get(value_text(&r[1]).as_str()))
            && a != b
        {
            out[a].push(b);
        }
    }
    let mut rank = vec![1.0 / n as f64; n];
    for _ in 0..ITERATIONS {
        let dangling: f64 = rank.iter().zip(&out).filter(|(_, o)| o.is_empty()).map(|(r, _)| r).sum();
        let mut next = vec![(1.0 - DAMPING) / n as f64 + DAMPING * dangling / n as f64; n];
        for (i, targets) in out.iter().enumerate() {
            if targets.is_empty() {
                continue;
            }
            let share = DAMPING * rank[i] / targets.len() as f64;
            for &t in targets {
                next[t] += share;
            }
        }
        rank = next;
    }
    let max = rank.iter().cloned().fold(0.0, f64::max);
    let scale = |r: f64| 100.0 * (1.0 + r * n as f64).ln() / (1.0 + max * n as f64).ln();
    Ok(urls.into_iter().zip(rank).map(|(u, r)| (u, if max > 0.0 { scale(r) } else { 0.0 })).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::PageData;
    use crate::store::{LinkRecord, UrlRecord};

    #[test]
    fn near_duplicates_and_scores() {
        let dir = std::env::temp_dir().join(format!("sm-analysis-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.db");
        let _ = std::fs::remove_file(&path);
        let mut s = Store::open(&path).unwrap();
        let text = "word ".repeat(80);
        let page = |url: &str, simhash: u64| UrlRecord {
            url: url.into(),
            internal: true,
            status: Some(200),
            resource_type: "html",
            found_via: "link",
            page: Some(PageData { word_count: 80, content_simhash: simhash, title: Some(text.clone()), ..Default::default() }),
            ..Default::default()
        };
        let to = |u: &str| LinkRecord { to_url: u.into(), kind: "a", anchor: "x".into(), nofollow: false, internal: true, flags: 0 };
        s.record(&page("https://a/", 0xF0F0_F0F0_F0F0_F0F0), &[to("https://a/b"), to("https://a/c")]).unwrap();
        s.record(&page("https://a/b", 0xF0F0_F0F0_F0F0_F0F1), &[to("https://a/")]).unwrap();
        s.record(&page("https://a/c", 0x0F0F_0F0F_0F0F_0F0F), &[to("https://a/")]).unwrap();
        run(&s).unwrap();
        let t = s.table("SELECT url, near_duplicates, link_score FROM urls ORDER BY url").unwrap();
        let near: Vec<String> = t.rows.iter().map(|r| value_text(&r[1])).collect();
        assert_eq!(near, ["1", "1", "0"], "only / and /b are near duplicates");
        let home: f64 = value_text(&t.rows[0][2]).parse().unwrap();
        assert_eq!(home, 100.0, "the page everything links to scores highest");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod title_tests {
    use super::*;

    #[test]
    fn title_templates() {
        let titles: Vec<(String, String)> = (0..10).map(|i| (format!("/p{i}"), format!("Page {i} | Acme"))).collect();
        let mut titles: Vec<(String, String)> = titles.into_iter().map(|(u, t)| (format!("https://acme.test{u}"), t)).collect();
        titles.push(("https://acme.test/brand".into(), "Acme".into()));
        titles.push(("https://acme.test/fr/".into(), "Acme".into()));
        titles.push(("https://acme.test/odd".into(), "Something else entirely".into()));
        for i in 0..3 {
            titles.push((format!("https://acme.test/club/{i}"), format!("Event {i} | Acme Club")));
        }
        let (only, off) = title_template(&titles);
        assert_eq!(only, vec!["https://acme.test/brand".to_string()], "a language home page may be the brand alone");
        assert_eq!(off, vec!["https://acme.test/odd".to_string()], "the Acme Club section is its own template");
        // No shared brand: nothing to say.
        let mixed: Vec<(String, String)> = (0..10).map(|i| (format!("/{i}"), format!("Title {i}"))).collect();
        assert_eq!(title_template(&mixed), (vec![], vec![]));
    }
}
