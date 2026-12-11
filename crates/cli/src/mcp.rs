//! `shoutingmonkey-cli mcp`: a Model Context Protocol server on stdin and
//! stdout, so an AI agent (Claude Desktop, Claude Code, Cursor, ...) can run
//! crawls and read their results.
//!
//! The protocol is JSON-RPC 2.0, one message per line. Only stdout carries
//! protocol messages; logs go to stderr.
//!
//! Crawls are kept in the same folder as the desktop app's
//! (`Documents\ShoutingMonkey crawls`), so a crawl an agent ran can be opened
//! in the app, and the other way round. A crawl is named by its folder.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, bail};
use engine::checks::{self, Severity, VIEWS};
use engine::config::{CrawlConfig, RobotsMode};
use engine::crawl::{CrawlControl, CrawlProgress};
use engine::store::Store;
use rusqlite::types::Value as Sql;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
/// Limits an agent cannot raise: a crawl is an audit, not a mirror.
const MAX_URLS_CAP: u64 = 100_000;
const DEFAULT_MAX_URLS: u64 = 500;
const MAX_ROWS: usize = 1000;

const INSTRUCTIONS: &str = "ShoutingMonkey crawls a website and audits it for technical SEO problems. \
Typical use: start_crawl, then crawl_status until it is finished, then crawl_summary and list_issues. \
issue_urls lists the pages behind one issue, and url_details explains a single URL (its inlinks show \
which pages to edit). Every issue carries advice on how to fix it. Use `latest` as the crawl id for \
the most recent crawl. explain_check describes any check, found or not. Only crawl sites the user \
owns or may audit.";

/// Ready-made workflows a client can offer the user (MCP prompts).
/// A prompt argument: name, description, required.
type PromptArg = (&'static str, &'static str, bool);
const PROMPTS: &[(&str, &str, &[PromptArg])] = &[
    ("audit_site", "Crawl a site and turn the findings into a prioritised fix list.", &[
        ("url", "The site to audit, e.g. example.com", true),
        ("max_urls", "URLs to crawl at most (default 500)", false),
    ]),
    ("verify_fixes", "Re-crawl a site and check which issues from an earlier crawl are fixed, still open, or new.", &[
        ("crawl", "The earlier crawl id (from list_crawls)", true),
    ]),
    ("explain_url", "Explain everything wrong with one page and what to change.", &[
        ("url", "The page address", true),
        ("crawl", "Crawl id (default latest)", false),
    ]),
];

fn prompt_text(name: &str, a: &Value) -> anyhow::Result<String> {
    let arg = |k: &str| a.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    Ok(match name {
        "audit_site" => {
            let url = arg("url").context("url is required")?;
            let max = arg("max_urls").map(|m| format!(" with max_urls {m}")).unwrap_or_default();
            format!(
                "Audit {url} for technical SEO problems with the ShoutingMonkey tools.\n\n\
                 1. start_crawl on {url}{max}, then call crawl_status every few seconds until it has finished.\n\
                 2. crawl_summary for the overview and its notes (robots.txt, sitemaps, redirects of the start address).\n\
                 3. list_issues, then issue_urls for each Error and the Warnings with high impact, to see which pages are affected.\n\
                 4. Where many URLs share one cause (a template, a navigation link, a sitemap generator), treat them as one fix. \
                 url_details on a sample URL shows the pages linking to it, which tells you where to edit.\n\n\
                 Report: a short summary of the site's health, then a numbered fix list ordered by severity and impact. \
                 For each item give the check id, how many URLs, two or three example URLs, the likely cause and the concrete change to make. \
                 Put notices in a brief 'worth a look' list at the end. Do not invent problems the tools did not report."
            )
        }
        "verify_fixes" => {
            let crawl = arg("crawl").context("crawl is required")?;
            format!(
                "Check whether the fixes since crawl {crawl} worked.\n\n\
                 1. crawl_summary on {crawl} to get the site's start address and settings.\n\
                 2. start_crawl on the same address, and wait with crawl_status until it has finished.\n\
                 3. compare_crawls with old {crawl} and the new crawl id.\n\n\
                 Report three lists: fixed, still open (with URL counts), and new problems (regressions), \
                 with issue_urls examples for anything new. End with what to do next."
            )
        }
        "explain_url" => {
            let url = arg("url").context("url is required")?;
            let crawl = arg("crawl").unwrap_or("latest");
            format!(
                "Use url_details on {url} in crawl {crawl}. Explain in plain language each issue the page has, \
                 why it matters and exactly what to change (in the page, its template, or the pages that link to it). \
                 Use explain_check for any check id you need more detail on. If the URL is not in the crawl, say so and suggest crawling it."
            )
        }
        _ => bail!("unknown prompt {name}"),
    })
}

struct Running {
    control: CrawlControl,
    progress: Arc<Mutex<Option<CrawlProgress>>>,
    /// Set when the crawl ends: how it ended, or why it failed.
    outcome: Arc<Mutex<Option<Result<String, String>>>>,
}

struct Server {
    dir: PathBuf,
    allow_crawl: bool,
    running: Mutex<HashMap<String, Running>>,
}

pub async fn serve(dir: PathBuf, allow_crawl: bool) -> anyhow::Result<()> {
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let server = Arc::new(Server { dir, allow_crawl, running: Mutex::new(HashMap::new()) });
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => server.clone().handle(msg).await,
            Err(e) => Some(error_reply(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(reply) = reply {
            let mut out = serde_json::to_string(&reply)?;
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    // stdin closed: the client is gone. Stop crawls rather than orphan them.
    for r in server.running.lock().unwrap().values() {
        r.control.cancel();
    }
    Ok(())
}

fn error_reply(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

impl Server {
    /// The reply to one message, or `None` for a notification.
    async fn handle(self: Arc<Self>, msg: Value) -> Option<Value> {
        let id = msg.get("id").cloned()?;
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => {
                let asked = params.get("protocolVersion").and_then(Value::as_str).unwrap_or("");
                let version = PROTOCOL_VERSIONS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOL_VERSIONS[0]);
                json!({
                    "protocolVersion": version,
                    "capabilities": { "tools": { "listChanged": false }, "prompts": { "listChanged": false } },
                    "serverInfo": { "name": "shoutingmonkey", "version": env!("CARGO_PKG_VERSION") },
                    "instructions": INSTRUCTIONS,
                })
            }
            "ping" => json!({}),
            "tools/list" => json!({ "tools": self.tool_list() }),
            "prompts/list" => json!({ "prompts": PROMPTS.iter()
                .filter(|(name, _, _)| self.allow_crawl || *name == "explain_url")
                .map(|(name, about, args)| json!({
                    "name": name,
                    "description": about,
                    "arguments": args.iter().map(|(n, d, r)| json!({ "name": n, "description": d, "required": r })).collect::<Vec<_>>(),
                })).collect::<Vec<_>>() }),
            "prompts/get" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let known = PROMPTS.iter().find(|(n, _, _)| *n == name);
                match known.map(|(_, about, _)| (about, prompt_text(name, &args))) {
                    Some((about, Ok(text))) => json!({
                        "description": about,
                        "messages": [{ "role": "user", "content": { "type": "text", "text": text } }],
                    }),
                    Some((_, Err(e))) => return Some(error_reply(id, -32602, &format!("{e:#}"))),
                    None => return Some(error_reply(id, -32602, &format!("unknown prompt {name}"))),
                }
            }
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let server = self.clone();
                // SQLite work blocks: keep it off the reader loop's thread.
                let outcome = tokio::task::spawn_blocking(move || server.call(&name, &args)).await;
                let (text, is_error) = match outcome {
                    Ok(Ok(v)) => (serde_json::to_string_pretty(&v).unwrap_or_default(), false),
                    Ok(Err(e)) => (format!("{e:#}"), true),
                    Err(e) => (format!("the tool failed: {e}"), true),
                };
                json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
            }
            _ => return Some(error_reply(id, -32601, &format!("unknown method {method}"))),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn tool_list(&self) -> Vec<Value> {
        let crawl = json!({ "type": "string", "description": "Crawl id from list_crawls or start_crawl, or `latest`." });
        let read = json!({ "readOnlyHint": true, "openWorldHint": false });
        let mut tools = vec![];
        if self.allow_crawl {
            tools.push(json!({
                "name": "start_crawl",
                "description": "Start crawling a website in the background. Returns a crawl id; poll crawl_status until it is finished. Respects robots.txt.",
                "inputSchema": { "type": "object", "required": ["url"], "properties": {
                    "url": { "type": "string", "description": "Start address, e.g. https://example.com or example.com." },
                    "max_urls": { "type": "integer", "description": format!("URLs to crawl at most (default {DEFAULT_MAX_URLS}, up to {MAX_URLS_CAP}).") },
                    "max_depth": { "type": "integer", "description": "Clicks from the start page to follow at most." },
                    "render_js": { "type": "boolean", "description": "Render pages in a headless Edge or Chrome (slower). For JavaScript-built sites." },
                    "requests_per_second": { "type": "number", "description": "Speed limit per host (default 5)." },
                    "include": { "type": "array", "items": { "type": "string" }, "description": "Only crawl URLs matching one of these regexes." },
                    "exclude": { "type": "array", "items": { "type": "string" }, "description": "Skip URLs matching any of these regexes." },
                    "report_robots_blocked": { "type": "boolean", "description": "Crawl URLs robots.txt disallows too, reporting them as blocked (only for your own site)." },
                    "forbidden_phrases": { "type": "array", "items": { "type": "string" }, "description": "Custom search: report pages containing any of these (case-insensitive regex; prefix html: to search the HTML)." },
                    "required_phrases": { "type": "array", "items": { "type": "string" }, "description": "Custom search: report pages missing any of these, e.g. html:GTM-ABC123." }
                }},
                "annotations": { "readOnlyHint": false, "openWorldHint": true }
            }));
            tools.push(json!({
                "name": "stop_crawl",
                "description": "Stop a running crawl. What was crawled so far is kept.",
                "inputSchema": { "type": "object", "required": ["crawl"], "properties": { "crawl": crawl } },
                "annotations": { "readOnlyHint": false, "destructiveHint": false, "openWorldHint": false }
            }));
        }
        tools.extend([
            json!({
                "name": "crawl_status",
                "description": "Progress of a crawl: running (with counts) or finished.",
                "inputSchema": { "type": "object", "required": ["crawl"], "properties": { "crawl": crawl } },
                "annotations": read
            }),
            json!({
                "name": "list_crawls",
                "description": "Saved crawls, newest first, with their start address and status.",
                "inputSchema": { "type": "object", "properties": {
                    "site": { "type": "string", "description": "Only crawls of this host, e.g. example.com." },
                    "limit": { "type": "integer", "description": "How many (default 20)." }
                }},
                "annotations": read
            }),
            json!({
                "name": "crawl_summary",
                "description": "Overview of a crawl: URL totals by status and type, problems by severity, the biggest issues, and notes about robots.txt, sitemaps and redirects of the start address.",
                "inputSchema": { "type": "object", "required": ["crawl"], "properties": { "crawl": crawl } },
                "annotations": read
            }),
            json!({
                "name": "list_issues",
                "description": "Problems found, worst first: check id, severity, impact, how many URLs it affects, what it means and how to fix it. `total` says how many there are in all.",
                "inputSchema": { "type": "object", "required": ["crawl"], "properties": {
                    "crawl": crawl,
                    "min_severity": { "type": "string", "enum": ["error", "warning", "notice"], "description": "Default notice (everything)." },
                    "tab": { "type": "string", "description": "Only issues of one tab, by its id: the part of a check id before the dot (page_titles, sitemaps, pagination, ...)." },
                    "limit": { "type": "integer", "description": "Default 100." },
                    "offset": { "type": "integer" }
                }},
                "annotations": read
            }),
            json!({
                "name": "issue_urls",
                "description": "The URLs affected by one issue (a check id from list_issues), with the columns that explain it.",
                "inputSchema": { "type": "object", "required": ["crawl", "check"], "properties": {
                    "crawl": crawl,
                    "check": { "type": "string", "description": "Check id, e.g. page_titles.duplicate." },
                    "limit": { "type": "integer", "description": "Default 100." },
                    "offset": { "type": "integer" }
                }},
                "annotations": read
            }),
            json!({
                "name": "explain_check",
                "description": "What a check looks for, its severity and impact, and how to fix it, whether or not a crawl found it. Give a check id, or words to search the check names and descriptions.",
                "inputSchema": { "type": "object", "properties": {
                    "check": { "type": "string", "description": "A check id, e.g. canonicals.non_indexable." },
                    "search": { "type": "string", "description": "Words to look for, e.g. hreflang or redirect." }
                }},
                "annotations": read
            }),
            json!({
                "name": "url_details",
                "description": "Everything about one URL: response, on-page data, the issues it has, the pages linking to it (with anchor text), its outlinks and its redirect chain.",
                "inputSchema": { "type": "object", "required": ["crawl", "url"], "properties": {
                    "crawl": crawl,
                    "url": { "type": "string" }
                }},
                "annotations": read
            }),
            json!({
                "name": "compare_crawls",
                "description": "Compare two crawls of a site: for each issue, the URL counts before and after, and how many were fixed or are new.",
                "inputSchema": { "type": "object", "required": ["old", "new"], "properties": {
                    "old": { "type": "string", "description": "The earlier crawl id." },
                    "new": { "type": "string", "description": "The later crawl id, or `latest`." }
                }},
                "annotations": read
            }),
            json!({
                "name": "query",
                "description": "Run one read-only SQL SELECT on a crawl's SQLite database, for questions the other tools do not cover. Tables: urls (one row per URL: url, status, internal, resource_type, title, h1, meta_description, canonical, indexable, indexability, depth, word_count, response_ms, redirect_to, in_sitemap, ...), links (from_url, to_url, kind, anchor, nofollow, to_internal), inlinks (url, total, anchors), sitemap_entries (sitemap, url, lastmod, in_scope), meta (key, value).",
                "inputSchema": { "type": "object", "required": ["crawl", "sql"], "properties": {
                    "crawl": crawl,
                    "sql": { "type": "string" },
                    "limit": { "type": "integer", "description": format!("Rows at most (default 200, up to {MAX_ROWS}).") }
                }},
                "annotations": read
            }),
        ]);
        tools
    }

    fn call(&self, name: &str, a: &Value) -> anyhow::Result<Value> {
        match name {
            "start_crawl" if self.allow_crawl => self.start_crawl(a),
            "stop_crawl" if self.allow_crawl => self.stop_crawl(a),
            "crawl_status" => self.crawl_status(a),
            "list_crawls" => self.list_crawls(a),
            "crawl_summary" => self.crawl_summary(a),
            "list_issues" => self.list_issues(a),
            "explain_check" => explain_check(a),
            "issue_urls" => self.issue_urls(a),
            "url_details" => self.url_details(a),
            "compare_crawls" => self.compare_crawls(a),
            "query" => self.query(a),
            _ => bail!("unknown tool {name}"),
        }
    }

    // ---- crawls ------------------------------------------------------------

    fn start_crawl(&self, a: &Value) -> anyhow::Result<Value> {
        let address = str_arg(a, "url")?;
        let seed = normalize_address(address)?;
        let host = seed.host_str().unwrap_or("site").to_string();
        let mut cfg = CrawlConfig {
            max_urls: a.get("max_urls").and_then(Value::as_u64).unwrap_or(DEFAULT_MAX_URLS).clamp(1, MAX_URLS_CAP),
            rps_per_host: a.get("requests_per_second").and_then(Value::as_f64).map_or(5.0, |v| v.clamp(0.1, 20.0) as f32),
            render_js: a.get("render_js").and_then(Value::as_bool).unwrap_or(false),
            ..CrawlConfig::default()
        };
        if let Some(d) = a.get("max_depth").and_then(Value::as_u64) {
            cfg.max_depth = d as u32;
        }
        if a.get("report_robots_blocked").and_then(Value::as_bool).unwrap_or(false) {
            cfg.robots_mode = RobotsMode::IgnoreButReport;
        }
        cfg.include_patterns = strings(a, "include");
        cfg.exclude_patterns = strings(a, "exclude");
        cfg.forbidden_phrases = strings(a, "forbidden_phrases");
        cfg.required_phrases = strings(a, "required_phrases");
        cfg.validate()?;
        cfg.compile_patterns()?;

        let folder = new_crawl_dir(&self.dir, &host);
        std::fs::create_dir_all(&folder)?;
        let id = folder.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let db = folder.join("crawl.db");

        let control = CrawlControl::new();
        let progress = Arc::new(Mutex::new(None));
        let outcome = Arc::new(Mutex::new(None));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<CrawlProgress>();
        {
            let progress = progress.clone();
            tokio::spawn(async move {
                while let Some(p) = rx.recv().await {
                    *progress.lock().unwrap() = Some(p);
                }
            });
        }
        {
            let outcome = outcome.clone();
            let control = control.clone();
            let seeds = vec![seed.to_string()];
            tokio::spawn(async move {
                let r = engine::crawl::run(cfg, db, seeds, Some(tx), control).await;
                *outcome.lock().unwrap() = Some(match r {
                    Ok(s) => Ok(format!(
                        "{} URLs crawled, {} errors{}",
                        s.crawled,
                        s.errors,
                        if s.cancelled { " (stopped)" } else { "" }
                    )),
                    Err(e) => Err(format!("{e:#}")),
                });
            });
        }
        self.running.lock().unwrap().insert(id.clone(), Running { control, progress, outcome });
        Ok(json!({ "crawl": id, "url": seed.as_str(), "status": "running", "folder": folder }))
    }

    fn stop_crawl(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        match self.running.lock().unwrap().get(&id) {
            Some(r) => {
                r.control.cancel();
                Ok(json!({ "crawl": id, "status": "stopping" }))
            }
            None => bail!("crawl {id} is not running"),
        }
    }

    fn crawl_status(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        if let Some(r) = self.running.lock().unwrap().get(&id) {
            match r.outcome.lock().unwrap().clone() {
                Some(Ok(done)) => return Ok(json!({ "crawl": id, "status": "finished", "result": done })),
                Some(Err(e)) => return Ok(json!({ "crawl": id, "status": "failed", "error": e })),
                None => {
                    let p = r.progress.lock().unwrap().clone();
                    return Ok(match p {
                        Some(p) => json!({
                            "crawl": id, "status": "running", "phase": format!("{:?}", p.phase),
                            "crawled": p.crawled, "queued": p.queued, "errors": p.errors, "current_url": p.current_url
                        }),
                        None => json!({ "crawl": id, "status": "starting" }),
                    });
                }
            }
        }
        let store = self.open(&id)?;
        let status = store.get_meta("status")?.unwrap_or_else(|| "unknown".into());
        Ok(json!({ "crawl": id, "status": status, "urls": store.url_count()? }))
    }

    fn list_crawls(&self, a: &Value) -> anyhow::Result<Value> {
        let site = a.get("site").and_then(Value::as_str).map(str::to_ascii_lowercase);
        let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
        let mut out = vec![];
        for (id, _) in self.crawls()? {
            if site.as_deref().is_some_and(|s| !id.to_ascii_lowercase().starts_with(s)) {
                continue;
            }
            let Ok(store) = self.open(&id) else { continue };
            let seeds: Vec<String> = store.get_meta("seeds")?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
            let running = self.running.lock().unwrap().get(&id).is_some_and(|r| r.outcome.lock().unwrap().is_none());
            out.push(json!({
                "crawl": id,
                "start": seeds.first(),
                "status": if running { "running".into() } else { store.get_meta("status")?.unwrap_or_default() },
                "urls": store.url_count()?,
            }));
            if out.len() >= limit {
                break;
            }
        }
        Ok(json!({ "crawls": out, "folder": self.dir }))
    }

    // ---- results -------------------------------------------------------------

    fn crawl_summary(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        let store = self.open(&id)?;
        let one = |sql: &str| -> anyhow::Result<i64> { Ok(store.conn().query_row(sql, [], |r| r.get(0))?) };
        let seeds: Value = store.get_meta("seeds")?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        let notes: Value = store.get_meta("diagnostics")?.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
        let issues = issue_counts(&store, Severity::Notice)?;
        let mut tally = serde_json::Map::new();
        for s in Severity::ALL {
            let urls: i64 = issues.iter().filter(|i| i.severity == s).map(|i| i.count).sum();
            let checks = issues.iter().filter(|i| i.severity == s).count();
            tally.insert(s.plural().to_lowercase(), json!({ "checks": checks, "url_problems": urls }));
        }
        Ok(json!({
            "crawl": id,
            "start": seeds,
            "status": store.get_meta("status")?,
            "urls": {
                "total": one("SELECT COUNT(*) FROM urls")?,
                "internal": one("SELECT COUNT(*) FROM urls WHERE internal = 1")?,
                "external": one("SELECT COUNT(*) FROM urls WHERE internal = 0")?,
                "internal_html_pages_200": one("SELECT COUNT(*) FROM urls WHERE internal = 1 AND resource_type = 'html' AND status = 200")?,
                "indexable_pages": one("SELECT COUNT(*) FROM urls WHERE internal = 1 AND resource_type = 'html' AND indexable = 1")?,
                "redirects_3xx": one("SELECT COUNT(*) FROM urls WHERE internal = 1 AND status BETWEEN 300 AND 399")?,
                "client_errors_4xx": one("SELECT COUNT(*) FROM urls WHERE internal = 1 AND status BETWEEN 400 AND 499")?,
                "server_errors_5xx": one("SELECT COUNT(*) FROM urls WHERE internal = 1 AND status >= 500")?,
                "no_response": one("SELECT COUNT(*) FROM urls WHERE internal = 1 AND status IS NULL AND robots_blocked = 0")?,
            },
            "problems": tally,
            "biggest_issues": issues.iter().take(10).map(Issue::brief).collect::<Vec<_>>(),
            "notes": notes,
        }))
    }

    fn list_issues(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        let min = a.get("min_severity").and_then(Value::as_str).and_then(Severity::parse).unwrap_or(Severity::Notice);
        let store = self.open(&id)?;
        let tab = a.get("tab").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
        let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        let offset = a.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let issues: Vec<Issue> = issue_counts(&store, min)?
            .into_iter()
            .filter(|i| tab.is_none_or(|t| i.slug.split('.').next() == Some(t)))
            .collect();
        Ok(json!({
            "crawl": id,
            "total": issues.len(),
            "issues": issues.iter().skip(offset).take(limit).map(Issue::full).collect::<Vec<_>>(),
        }))
    }

    fn issue_urls(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        let slug = str_arg(a, "check")?;
        let (vi, fi) = checks::find(slug).with_context(|| format!("no check {slug}; list_issues gives the ids"))?;
        let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(100).min(MAX_ROWS as u64);
        let offset = a.get("offset").and_then(Value::as_u64).unwrap_or(0);
        let store = self.open(&id)?;
        let cond = checks::condition(vi, fi);
        let total: i64 = store.conn().query_row(&format!("SELECT COUNT(*) FROM urls WHERE {cond}"), [], |r| r.get(0))?;
        let cols: Vec<&checks::Col> = VIEWS[vi].columns.iter().map(|c| checks::col(c)).collect();
        let select = cols.iter().map(|c| c.expr).collect::<Vec<_>>().join(", ");
        let t = store.table(&format!("SELECT {select} FROM urls WHERE {cond} ORDER BY url LIMIT {limit} OFFSET {offset}"))?;
        let rows: Vec<Value> = t
            .rows
            .iter()
            .map(|r| Value::Object(cols.iter().zip(r).map(|(c, v)| (c.title.to_string(), sql_json(v))).collect()))
            .collect();
        let filter = &VIEWS[vi].filters[fi];
        Ok(json!({
            "crawl": id,
            "check": slug,
            "name": checks::problem_name(vi, fi),
            "how_to_fix": filter.problem.as_ref().map(|p| p.fix),
            "total": total,
            "urls": rows,
        }))
    }

    fn url_details(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        let asked = str_arg(a, "url")?.trim();
        let store = self.open(&id)?;
        // Accept the address as typed, or in the crawl's normalized form.
        let url = [asked.to_string(), url::Url::parse(asked).map(|u| u.to_string()).unwrap_or_default()]
            .into_iter()
            .find(|u| !u.is_empty() && store.conn().query_row("SELECT 1 FROM urls WHERE url = ?1", [u], |_| Ok(())).is_ok())
            .with_context(|| format!("{asked} is not in crawl {id}"))?;
        let t = store.query("SELECT * FROM urls WHERE url = ?1", &[&url])?;
        let mut row = serde_json::Map::new();
        for (c, v) in t.columns.iter().zip(&t.rows[0]) {
            // Raw HTML is large and the hashes mean nothing to a reader.
            if matches!(c.as_str(), "html" | "id" | "dup_hash" | "simhash") || matches!(v, Sql::Null) {
                continue;
            }
            row.insert(c.clone(), sql_json(v));
        }
        let mut issues = vec![];
        for (vi, fi, p) in checks::problems() {
            let sql = format!("SELECT 1 FROM urls WHERE url = ?1 AND {}", checks::condition(vi, fi));
            if store.conn().query_row(&sql, [&url], |_| Ok(())).is_ok() {
                issues.push(json!({
                    "check": VIEWS[vi].filters[fi].slug, "name": checks::problem_name(vi, fi),
                    "severity": p.severity.label(), "how_to_fix": p.fix
                }));
            }
        }
        let inlinks = rows_json(&store.query(
            "SELECT from_url, kind, anchor, nofollow FROM links WHERE to_url = ?1 ORDER BY kind, from_url LIMIT 200",
            &[&url],
        )?);
        let outlinks = rows_json(&store.query(
            "SELECT l.to_url, l.kind, l.anchor, l.nofollow, l.to_internal AS internal, u.status
             FROM links l LEFT JOIN urls u ON u.url = l.to_url WHERE l.from_url = ?1 ORDER BY l.kind, l.to_url LIMIT 300",
            &[&url],
        )?);
        // Follow the redirect chain through the crawl's records.
        let mut chain = vec![];
        let mut seen = HashSet::new();
        let mut at = url.clone();
        while seen.insert(at.clone()) {
            let hop: Option<(Option<i64>, Option<String>)> = store
                .conn()
                .query_row("SELECT status, redirect_to FROM urls WHERE url = ?1", [&at], |r| Ok((r.get(0)?, r.get(1)?)))
                .ok();
            let Some((status, next)) = hop else { break };
            chain.push(json!({ "url": at, "status": status }));
            match next {
                Some(n) if status.is_some_and(|s| (300..400).contains(&s)) => at = n,
                _ => break,
            }
        }
        Ok(json!({
            "crawl": id,
            "url": url,
            "data": row,
            "issues": issues,
            "inlinks": inlinks,
            "outlinks": outlinks,
            "redirect_chain": if chain.len() > 1 { json!(chain) } else { Value::Null },
        }))
    }

    fn compare_crawls(&self, a: &Value) -> anyhow::Result<Value> {
        let old_id = self.resolve(str_arg(a, "old")?)?;
        let new_id = self.resolve(str_arg(a, "new")?)?;
        let (old, new) = (self.open(&old_id)?, self.open(&new_id)?);
        let mut out = vec![];
        for (vi, fi, p) in checks::problems() {
            let sql = format!("SELECT url FROM urls WHERE {}", checks::condition(vi, fi));
            let set = |s: &Store| -> anyhow::Result<HashSet<String>> {
                Ok(s.table(&sql)?.rows.iter().map(|r| engine::store::value_text(&r[0])).collect())
            };
            let (before, after) = (set(&old)?, set(&new)?);
            if before.is_empty() && after.is_empty() {
                continue;
            }
            out.push(json!({
                "check": VIEWS[vi].filters[fi].slug,
                "name": checks::problem_name(vi, fi),
                "severity": p.severity.label(),
                "before": before.len(),
                "after": after.len(),
                "fixed": before.difference(&after).count(),
                "new": after.difference(&before).count(),
            }));
        }
        Ok(json!({ "old": old_id, "new": new_id, "issues": out }))
    }

    fn query(&self, a: &Value) -> anyhow::Result<Value> {
        let id = self.resolve(str_arg(a, "crawl")?)?;
        let sql = str_arg(a, "sql")?;
        let limit = a.get("limit").and_then(Value::as_u64).unwrap_or(200).min(MAX_ROWS as u64) as usize;
        let store = self.open(&id)?;
        let mut st = store.conn().prepare(sql)?;
        // The database is opened read-only as well; this gives a clear message.
        anyhow::ensure!(st.readonly(), "only read-only statements (SELECT) are allowed");
        let columns: Vec<String> = st.column_names().iter().map(|c| c.to_string()).collect();
        let n = columns.len();
        let mut rows = st.query([])?;
        let mut out = vec![];
        let mut truncated = false;
        while let Some(r) = rows.next()? {
            if out.len() >= limit {
                truncated = true;
                break;
            }
            let vals: Vec<Sql> = (0..n).map(|i| r.get::<_, Sql>(i)).collect::<Result<_, _>>()?;
            out.push(Value::Object(columns.iter().cloned().zip(vals.iter().map(sql_json)).collect()));
        }
        Ok(json!({ "crawl": id, "rows": out, "truncated": truncated }))
    }

    // ---- helpers -------------------------------------------------------------

    /// Crawl folders that hold a database, newest first.
    fn crawls(&self) -> anyhow::Result<Vec<(String, std::time::SystemTime)>> {
        let mut v = vec![];
        for e in std::fs::read_dir(&self.dir)?.flatten() {
            let db = e.path().join("crawl.db");
            if let Ok(meta) = std::fs::metadata(&db) {
                let when = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                v.push((e.file_name().to_string_lossy().into_owned(), when));
            }
        }
        v.sort_by_key(|e| std::cmp::Reverse(e.1));
        Ok(v)
    }

    /// A crawl id as given, or the newest for `latest`. Ids are folder
    /// names inside the crawls folder; paths are refused.
    fn resolve(&self, id: &str) -> anyhow::Result<String> {
        let id = id.trim();
        if self.running.lock().unwrap().contains_key(id) {
            return Ok(id.to_string());
        }
        if id.eq_ignore_ascii_case("latest") {
            return self.crawls()?.into_iter().next().map(|(id, _)| id).context("there are no crawls yet");
        }
        anyhow::ensure!(
            !id.is_empty() && !id.contains(['/', '\\']) && id != "." && id != "..",
            "a crawl id is a folder name from list_crawls"
        );
        anyhow::ensure!(self.dir.join(id).join("crawl.db").is_file(), "no crawl {id}; list_crawls shows the ids");
        Ok(id.to_string())
    }

    fn open(&self, id: &str) -> anyhow::Result<Store> {
        Store::open_readonly(&self.dir.join(id).join("crawl.db"))
    }
}

/// One check's result in a crawl.
struct Issue {
    slug: &'static str,
    name: String,
    severity: Severity,
    impact: &'static str,
    about: &'static str,
    fix: &'static str,
    count: i64,
}

impl Issue {
    fn brief(&self) -> Value {
        json!({ "check": self.slug, "name": self.name, "severity": self.severity.label(), "urls": self.count })
    }

    fn full(&self) -> Value {
        json!({
            "check": self.slug, "name": self.name, "severity": self.severity.label(), "impact": self.impact,
            "urls": self.count, "about": self.about, "how_to_fix": self.fix
        })
    }
}

/// One check, or every check matching some words, from the catalogue.
fn explain_check(a: &Value) -> anyhow::Result<Value> {
    let describe = |vi: usize, fi: usize, p: &checks::Problem| {
        json!({
            "check": VIEWS[vi].filters[fi].slug,
            "name": checks::problem_name(vi, fi),
            "severity": p.severity.label(),
            "impact": p.impact.label(),
            "about": p.about,
            "how_to_fix": p.fix,
        })
    };
    if let Some(slug) = a.get("check").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let (vi, fi) = checks::find(slug).with_context(|| format!("no check {slug}; search by words instead"))?;
        let f = &VIEWS[vi].filters[fi];
        return Ok(match &f.problem {
            Some(p) => describe(vi, fi, p),
            None => json!({ "check": slug, "name": checks::problem_name(vi, fi), "about": "A filter for browsing, not a problem." }),
        });
    }
    let words: Vec<String> = a.get("search").and_then(Value::as_str).unwrap_or("").split_whitespace().map(str::to_lowercase).collect();
    anyhow::ensure!(!words.is_empty(), "give a check id or search words");
    let found: Vec<Value> = checks::problems()
        .filter(|(vi, fi, p)| {
            let hay = format!("{} {} {}", VIEWS[*vi].filters[*fi].slug, checks::problem_name(*vi, *fi), p.about).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .map(|(vi, fi, p)| describe(vi, fi, p))
        .collect();
    Ok(json!({ "total": found.len(), "checks": found.into_iter().take(40).collect::<Vec<_>>() }))
}

/// Checks with at least one URL, worst first, then by URL count.
fn issue_counts(store: &Store, min: Severity) -> anyhow::Result<Vec<Issue>> {
    let mut v = vec![];
    for (vi, fi, p) in checks::problems() {
        if p.severity > min {
            continue;
        }
        let count: i64 = store.conn().query_row(&format!("SELECT COUNT(*) FROM urls WHERE {}", checks::condition(vi, fi)), [], |r| r.get(0))?;
        if count > 0 {
            v.push(Issue {
                slug: VIEWS[vi].filters[fi].slug,
                name: checks::problem_name(vi, fi),
                severity: p.severity,
                impact: p.impact.label(),
                about: p.about,
                fix: p.fix,
                count,
            });
        }
    }
    v.sort_by(|a, b| a.severity.cmp(&b.severity).then(b.count.cmp(&a.count)));
    Ok(v)
}

fn sql_json(v: &Sql) -> Value {
    match v {
        Sql::Null => Value::Null,
        Sql::Integer(i) => json!(i),
        Sql::Real(f) => json!(f),
        Sql::Text(s) => json!(s),
        Sql::Blob(b) => json!(String::from_utf8_lossy(b)),
    }
}

fn rows_json(t: &engine::store::Table) -> Vec<Value> {
    t.rows.iter().map(|r| Value::Object(t.columns.iter().cloned().zip(r.iter().map(sql_json)).collect())).collect()
}

fn str_arg<'a>(a: &'a Value, key: &str) -> anyhow::Result<&'a str> {
    a.get(key).and_then(Value::as_str).with_context(|| format!("missing argument `{key}`"))
}

fn strings(a: &Value, key: &str) -> Vec<String> {
    a.get(key)
        .and_then(Value::as_array)
        .map(|v| v.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

/// An address as people type it ("example.com") as a crawlable URL.
fn normalize_address(s: &str) -> anyhow::Result<url::Url> {
    let s = s.trim();
    let with_scheme = if s.contains("://") { s.to_string() } else { format!("https://{s}") };
    let u = url::Url::parse(&with_scheme).with_context(|| format!("{s:?} is not a website address"))?;
    anyhow::ensure!(matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| h.contains('.') || h == "localhost"), "{s:?} is not a website address");
    Ok(u)
}

/// A new crawl folder, named like the desktop app's: "example.com 2026-12-11 101500".
fn new_crawl_dir(dir: &Path, host: &str) -> PathBuf {
    let stamp = chrono::Local::now().format("%Y-%m-%d %H%M%S");
    let safe: String = host.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' }).collect();
    let mut path = dir.join(format!("{safe} {stamp}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("{safe} {stamp}-{n}"));
        n += 1;
    }
    path
}

/// The desktop app's crawls folder (`SHOUTINGMONKEY_HOME` overrides it).
pub fn default_crawls_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("SHOUTINGMONKEY_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join("crawls");
    }
    dirs::document_dir()
        .or_else(dirs::data_local_dir)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("ShoutingMonkey crawls")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_ids() {
        assert_eq!(normalize_address(" krawler.com ").unwrap().as_str(), "https://krawler.com/");
        assert!(normalize_address("not an address").is_err());
        let s = Server { dir: std::env::temp_dir(), allow_crawl: false, running: Mutex::new(HashMap::new()) };
        assert!(s.resolve("../etc").is_err(), "paths are refused");
        assert!(s.resolve("a/b").is_err());
    }

    #[tokio::test]
    async fn speaks_the_protocol() {
        let s = Arc::new(Server { dir: std::env::temp_dir(), allow_crawl: false, running: Mutex::new(HashMap::new()) });
        let init = s.clone().handle(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}})).await.unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(s.clone().handle(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).await.is_none());
        let list = s.clone().handle(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await.unwrap();
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"list_issues") && !names.contains(&"start_crawl"), "{names:?}");
        let bad = s.clone().handle(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"crawl_summary","arguments":{"crawl":"nope"}}})).await.unwrap();
        assert_eq!(bad["result"]["isError"], true);
        let prompts = s.clone().handle(json!({"jsonrpc":"2.0","id":5,"method":"prompts/list"})).await.unwrap();
        let names: Vec<&str> = prompts["result"]["prompts"].as_array().unwrap().iter().map(|p| p["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["explain_url"], "crawling workflows are hidden with --no-crawl");
        let got = s.clone().handle(json!({"jsonrpc":"2.0","id":6,"method":"prompts/get","params":{"name":"explain_url","arguments":{"url":"https://example.com/a"}}})).await.unwrap();
        assert!(got["result"]["messages"][0]["content"]["text"].as_str().unwrap().contains("https://example.com/a"));
        let missing = s.clone().handle(json!({"jsonrpc":"2.0","id":7,"method":"prompts/get","params":{"name":"explain_url"}})).await.unwrap();
        assert_eq!(missing["error"]["code"], -32602);
        let explained = s.clone().handle(json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"explain_check","arguments":{"search":"rel=next"}}})).await.unwrap();
        assert!(explained["result"]["content"][0]["text"].as_str().unwrap().contains("pagination."), "{explained}");
        let unknown = s.handle(json!({"jsonrpc":"2.0","id":4,"method":"what"})).await.unwrap();
        assert_eq!(unknown["error"]["code"], -32601);
    }
}
