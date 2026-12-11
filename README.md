<div align="center">

<img src="docs/logo.svg" alt="ShoutingMonkey logo" width="96" height="96">

# ShoutingMonkey

**Free, open-source SEO crawler for Windows.**<br>
Crawl a website, find its technical SEO problems, and export the results.

[![Release](https://img.shields.io/github/v/release/sukhdevmiyatra/ShoutingMonkey?label=release)](https://github.com/sukhdevmiyatra/ShoutingMonkey/releases)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)
![Platform: Windows](https://img.shields.io/badge/platform-Windows-0078d4)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-b7410e)

[Download](https://github.com/sukhdevmiyatra/ShoutingMonkey/releases) · [User guide](docs/USER_GUIDE.md) · [Check reference](docs/CHECKS.md) · [Report a bug](https://github.com/sukhdevmiyatra/ShoutingMonkey/issues)

</div>

![ShoutingMonkey showing crawl results and URL details](docs/screenshots/main-window.png)

ShoutingMonkey is a native desktop crawler for technical SEO audits. Give it an address and it fetches every page it can reach, then reports what needs fixing: broken links, redirect chains, missing or duplicate titles, canonical mistakes, sitemap problems and more than a hundred other issues. It runs locally, needs no account or subscription, and ships as a single portable `.exe`.

## Download

Download `ShoutingMonkey.exe` from [Releases](https://github.com/sukhdevmiyatra/ShoutingMonkey/releases) and run it. It is portable, so there is nothing to install.

The release also includes `shoutingmonkey-cli.exe`, the same crawler for scripts, CI pipelines and AI agents. Windows may show a SmartScreen warning the first time, because the executables are not code-signed.

## What it covers

- **Crawling**: internal pages, external links, images and other resources, XML sitemaps, canonicals, hreflang, redirects and meta refreshes. Optional JavaScript rendering with the Edge or Chrome already on your PC.
- **160 checks** across response codes, indexability, titles, descriptions, headings, content, images, links, sitemaps, canonicals, hreflang, pagination, AMP, structured data, dates, PDFs, security and performance.
- **Custom search**: flag pages that contain a phrase they should not (placeholder text, an old brand name) or lack one they should (a tracking code).
- **Investigation**: inlinks, outlinks and anchor text, response headers, page source, redirect chains, SERP snippet preview with pixel widths, near-duplicate groups and crawl notes.
- **Crawl Compare**: run the site again and see which issues were fixed and which are new.
- **Exports**: tables, issue reports, links, redirects, saved HTML, and generated XML and image sitemaps.
- **Command line and CI**: the same crawler without the window, with a JSON report and a non-zero exit code at the severity you choose.
- **AI agents**: a built-in [MCP](https://modelcontextprotocol.io) server, so any MCP-compatible assistant can run crawls and work through the results.

Every issue explains what it means and how to fix it, and has a stable id such as `page_titles.duplicate` that reports, exports and Crawl Compare use. See the [check reference](docs/CHECKS.md) for the full list, and the [user guide](docs/USER_GUIDE.md) for settings, workflow and exports.

`example.com`, `www.example.com` and `http://example.com` all give the same crawl. The redirect from the address you typed is recorded as a crawl note. Links on the site that still point to an old address are reported as redirects, so you know which ones to update.

## Screenshots

| | |
|---|---|
| ![Response Codes tab and URL details](docs/screenshots/response-codes.png) | ![SERP snippet preview](docs/screenshots/serp-snippet.png) |
| Response codes, filters and URL details | SERP snippet preview with pixel widths |
| ![Crawl Compare](docs/screenshots/crawl-compare.png) | ![Configuration dialog](docs/screenshots/configuration.png) |
| Crawl Compare shows issues and URLs added or removed | Crawl configuration for scope, limits, speed, rendering and robots.txt |
| ![Command palette](docs/screenshots/command-palette.png) | ![Dark mode](docs/screenshots/dark-mode.png) |
| Command palette (Ctrl+K) for fast navigation | Dark theme |

## Command line

```bat
shoutingmonkey-cli crawl https://example.com --max-urls 5000 -o out
shoutingmonkey-cli problems out\crawl.db
shoutingmonkey-cli export out\crawl.db -o exports
```

To fail a CI job when a staging site has errors:

```bat
shoutingmonkey-cli crawl https://staging.example.com --report problems.json --fail-on error
```

Run `shoutingmonkey-cli crawl --help` for all options.

## AI agents (MCP)

`shoutingmonkey-cli mcp` runs ShoutingMonkey as a Model Context Protocol server over stdio. It works with any MCP client, including Claude, ChatGPT/Codex, Cursor, VS Code Copilot, Windsurf, Gemini CLI, Cline and Zed. Once it is connected, you can ask your assistant something like *"crawl example.com and list the pages that link to redirects"*, and it will run the crawl and read the results itself.

Most clients take the same entry. Replace the path with wherever you saved the executable:

```json
{
  "mcpServers": {
    "shoutingmonkey": {
      "command": "C:\\Tools\\shoutingmonkey-cli.exe",
      "args": ["mcp"]
    }
  }
}
```

| Client | Where it goes |
|---|---|
| Claude Desktop | `claude_desktop_config.json` (Settings → Developer → Edit Config) |
| Cursor | `.cursor\mcp.json` in the project, or `%USERPROFILE%\.cursor\mcp.json` |
| Windsurf | `%USERPROFILE%\.codeium\windsurf\mcp_config.json` |
| Gemini CLI | `%USERPROFILE%\.gemini\settings.json` |
| Cline, Roo Code | MCP Servers → Configure, same `mcpServers` format |
| VS Code (Copilot) | `.vscode\mcp.json`, with `"servers"` instead of `"mcpServers"` and `"type": "stdio"` added |
| Codex CLI | `%USERPROFILE%\.codex\config.toml`: `[mcp_servers.shoutingmonkey]` with `command` and `args = ["mcp"]` |
| Claude Code | `claude mcp add shoutingmonkey -- C:\Tools\shoutingmonkey-cli.exe mcp` |

Any other client that can start a local stdio server works the same way: command `shoutingmonkey-cli.exe`, argument `mcp`.

Tools the assistant gets:

| Tool | Purpose |
|---|---|
| `start_crawl`, `crawl_status`, `stop_crawl` | Run a crawl in the background |
| `list_crawls`, `crawl_summary` | Find saved crawls; totals, top issues and crawl notes |
| `list_issues`, `issue_urls` | Every issue with its fix, and the URLs affected, a page at a time |
| `explain_check` | What any check means and how to fix it, by id or by searching |
| `url_details` | One URL in full: issues, inlinks with anchor text, redirect chain |
| `compare_crawls` | Fixed and new issues between two crawls |
| `query` | Read-only SQL on the crawl database |

The server also offers three ready-made prompts, which clients show as slash commands or in a prompt menu: `audit_site` (crawl a site and produce a prioritised fix list), `verify_fixes` (re-crawl and report what was fixed, what is still open and what is new) and `explain_url` (everything wrong with one page).

To try the server without a client, run the official inspector, which lists the tools and lets you call them by hand:

```bat
npx @modelcontextprotocol/inspector C:\Tools\shoutingmonkey-cli.exe mcp
```

Agent crawls are limited to 500 URLs by default (100,000 at most), respect robots.txt and are rate-limited to 5 requests per second. They are saved in `Documents\ShoutingMonkey crawls`, so you can open them in the desktop app afterwards. Add `--no-crawl` to the arguments to let the assistant read existing crawls without starting new ones.

## Build from source

Install [Rust](https://rustup.rs) and a C compiler for the bundled SQLite: Visual Studio C++ Build Tools for the MSVC toolchain, or MinGW for the GNU toolchain.

```bat
build.bat
cargo test --workspace
```

The executables and the third-party licence notice are written to `dist\`.

## Project status

ShoutingMonkey is an independent hobby project under active development. Verify important findings before acting on them, and only crawl sites you own or have permission to test. Bug reports and pull requests are welcome; please read [CONTRIBUTING.md](CONTRIBUTING.md) first.

## Licence

Released under the [MIT Licence](LICENSE).
