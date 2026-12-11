# Changelog

## Unreleased

- **Image sitemaps read correctly.** The image address inside `<image:image>` (and video and news extensions) was glued onto the page address, giving 404s like `/item/x/https://site/item/x/parts.svg`. Only the page's own `<loc>` is read now.
- **Honest user agent.** The crawler now identifies as `ShoutingMonkey/<version> (+github link)` instead of posing as Chrome. Cloudflare and similar services challenge a browser user agent that does not behave like a browser, so the old default got 403 on every page of some sites. Settings left at the old default move to the new one; a user agent you chose is kept.
- **Bot protection explained.** New check Response Codes > Blocked by Bot Protection (Cloudflare, Akamai, DataDome, AWS WAF, Imperva), and a crawl note the first time it happens. When it blocks the start page itself, the crawl stops there instead of requesting every sitemap URL only to be refused.
- **You can see a crawl running.** The Start button dims and reads "Running…" (or "Paused"), a spinner turns beside the progress, and the status text keeps its own space instead of running into the buttons.
- **Same results whichever address you type.** `example.com`, `www.example.com` and `http://...` now give identical crawls: the redirect from the typed address is a crawl note, not an extra URL. Links on the site to the old address are still reported as redirects.
- **Headings and titles read like a browser reads them.** Text split by `<br>` or block elements keeps its spaces, inline SVG `<title>` tooltips are no longer taken as the page title, and headings inside `<template>` are not counted.
- **New tabs: Pagination, AMP, Dates, PDFs and Custom Search (161 checks in all).** Pagination follows rel=next/prev and reports URLs not in a real link, broken sequences, loops, errors and canonicalised pages. AMP checks the amphtml target, the AMP page's canonical and its link back, and the AMP runtime. Dates reads datePublished/dateModified and article meta tags: invalid formats, future dates, modified before published, undated articles, stale content and sitemap lastmod behind the page. PDFs reports missing document titles, scans with no text layer and files over 10 MB.
- **Structured data**: rich-result types missing required properties (Product, Event, Recipe, JobPosting and more), @id references the page never defines, and FAQ markup whose questions are not on the page.
- **Titles**: pages whose title is only the site name, and pages that leave the title template most of the site follows.
- **Images**: pixel dimensions are read from PNG, JPEG, GIF and WebP headers, with a check for images over 2,500 pixels. `alt=""` now counts as decorative rather than missing.
- **Custom search**: phrases that must not, or must, appear on every page (Configuration > Custom Search, `--forbid` / `--require`, or the MCP `start_crawl` tool).
- **MCP**: `explain_check` tool, paging and a tab filter for `list_issues`, and the prompts `audit_site`, `verify_fixes` and `explain_url`.
- **22 new checks**: a Sitemap Files tab (file errors, malformed XML, empty, over 50,000 URLs or 50 MB, nested indexes, other hosts, mixed http/https, inconsistent trailing slashes, listed URLs not crawled); sitemap URLs blocked by robots.txt or listed twice; no readable sitemap; canonicals blocked by robots.txt; redirect loops; HTTPS redirects to HTTP; internal links mixing www and non-www or http and https; the same anchor text for different pages; empty H2-H6; slow time to first byte; pages that cannot be cached. No Response is broken down into DNS, SSL/TLS, timeout and refused.
- **MCP server**: `shoutingmonkey-cli mcp` lets AI agents run crawls and read issues, URL details and crawl comparisons.
- Sitemap URLs now obey the Include and Exclude patterns.

## 0.1.0 (first public release)

- Desktop app for Windows (`ShoutingMonkey.exe`) and command-line tool (`shoutingmonkey-cli.exe`) sharing one crawler.
- 107 technical SEO checks in 20 tabs, each with a stable id, what it means and how to fix it ([docs/CHECKS.md](docs/CHECKS.md)).
- Follows links, redirects, canonicals, hreflang and meta refresh; reads robots.txt and XML sitemaps; finds orphan URLs.
- `www` and bare hosts are one site, and the main address is picked automatically.
- Optional JavaScript rendering with the installed Edge or Chrome.
- Near-duplicate detection, link score, crawl depth and folder structure, response times.
- Crawl Compare, bulk exports, XML and image sitemap generation, list mode.
- CI mode: `--report` JSON and `--fail-on` exit codes.
