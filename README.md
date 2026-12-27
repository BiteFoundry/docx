<div align="center">

# docx

**ISO/IEC 29500 (`.docx` / `.docm`) terminal document studio, `--json` CLI, local HTTP API & 6-tool MCP server in pure Rust.**

[![CI](https://github.com/BiteFoundry/docx/actions/workflows/ci.yml/badge.svg)](https://github.com/BiteFoundry/docx/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/BiteFoundry/docx?color=2563eb)](https://github.com/BiteFoundry/docx/releases/latest)
[![npm](https://img.shields.io/npm/v/@bitefoundry/docx?color=cb3837)](https://www.npmjs.com/package/@bitefoundry/docx)
[![Tests](https://img.shields.io/badge/tests-879%20passing-10b981)](https://github.com/BiteFoundry/docx/actions/workflows/ci.yml)
[![MCP](https://img.shields.io/badge/MCP-6%20tools-3b82f6)](#mcp-6-tools)
[![License](https://img.shields.io/badge/license-MIT-64748b)](https://github.com/BiteFoundry/docx/blob/main/LICENSE)
[![BiteFoundry/docx MCP server](https://glama.ai/mcp/servers/BiteFoundry/docx/badges/score.svg)](https://glama.ai/mcp/servers/BiteFoundry/docx)

[Website](https://bitefoundry.dev/docx) · [Install](#install) · [Studio Showcase](#studio-showcase) · [Benchmarks](https://github.com/BiteFoundry/docx/blob/main/docs/BENCHMARKS.md) · [Quick Start](#quick-start) · [CLI Reference](#cli-reference) · [MCP (6 Tools)](#mcp-6-tools) · [HTTP API](#http-api) · [Security](#security-privacy-and-font-transparency)

<br />

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/studio-dark.png">
  <source media="(prefers-color-scheme: light)" srcset="docs/assets/studio-light.png">
  <img alt="BiteFoundry docx HiDPI Pixel Studio running in the terminal" src="https://raw.githubusercontent.com/BiteFoundry/docx/main/docs/assets/studio-light.png" width="100%">
</picture>

*Real 1:1 HiDPI compositor output rendered directly inside the terminal over Kitty, Sixel, or iTerm2 graphics — press `F6` anytime to switch instantaneously to `--text-ui` without losing edits or cursor position.*

</div>

---

## Why `docx`?

| Pillar | What You Get |
| :--- | :--- |
| **Pixel-Rendered Studio Chrome + `F6` `--text-ui`** | Full interactive document studio in the terminal — ribbon, pixel ruler, 44dp icon rail with live comment and revision count badges, floating popovers, and instant `F6` hand-off to `--text-ui` over SSH or plain terminals. |
| **HiDPI Direct Glyph Rasterization** | Direct target-scale glyph rasterization with linear-light stem darkening, 1:1 Kitty band streaming, zero-dither Sixel palettes, and iTerm2 graphics — crisp at desktop and Retina densities. |
| **OS/2 Metric-Faithful Pagination & EN/KR Typography** | `skrifa` OS/2 + `hhea` vertical line metrics, `f64` cumulative pagination, Canvas/PDF/PNG layout parity, and built-in 2-beolsik Hangul input (`F2` / `Shift+Space` / `--ko`) for bilingual documents. |
| **Lossless Surgical OOXML + Digital Signature Guard** | Built on [`bitefoundry-ooxml`](https://github.com/BiteFoundry/bitefoundry-ooxml) (`v0.22.0`); mutates only targeted XML nodes while leaving untouched styles, headers, bookmarks, VBA macros (`.docm`), and OPC parts byte-intact, with strict signature and protection guards. |
| **4 Interfaces in One 17–24 MiB Binary** | Terminal Studio TUI, scriptable `--json` CLI, loopback HTTP API (`docx serve`), and 6-tool MCP server (`docx mcp`) in a single native Rust executable — zero Node, Python, or LibreOffice runtime dependencies, backed by `879` automated Rust tests. |
| **100% Local Offline & No Bundled Fonts** | Runs completely offline with zero telemetry, zero bundled fonts (rasterizes from locally installed OS system fonts, and any in `--font-dir`, via `fontdb` + `skrifa`), and strict `--root` / `--read-only` containment for AI agents. |

---

## Studio Showcase

<table>
  <tr>
    <td width="50%">
      <img src="https://raw.githubusercontent.com/BiteFoundry/docx/main/docs/assets/studio-light.png" alt="Studio Light — ribbon, pixel ruler, 44dp icon rail, and HiDPI document" width="100%" />
      <br />
      <strong>Studio Light</strong> — Top bar, Home ribbon, pixel ruler, 44dp icon rail with live badges, and HiDPI bilingual document.
    </td>
    <td width="50%">
      <img src="https://raw.githubusercontent.com/BiteFoundry/docx/main/docs/assets/studio-dark.png" alt="Studio Dark (Dark Paper) — obsidian chrome and #1B202C dark paper" width="100%" />
      <br />
      <strong>Studio Dark (Dark Paper)</strong> — Obsidian chrome + <code>#1B202C</code> dark paper mode toggled live via <code>Alt+D</code>.
    </td>
  </tr>
  <tr>
    <td width="50%">
      <img src="https://raw.githubusercontent.com/BiteFoundry/docx/main/docs/assets/studio-table-grid.png" alt="Interactive Popovers and 10x8 Table Grid under the Insert ribbon" width="100%" />
      <br />
      <strong>Interactive Popovers &amp; 10×8 Table Grid</strong> — Live hover grid (<code>4 × 3</code> preview) and inline Insert ribbon controls.
    </td>
    <td width="50%">
      <img src="https://raw.githubusercontent.com/BiteFoundry/docx/main/docs/assets/studio-review.png" alt="Docked Comments and Tracked Changes review drawer alongside live page" width="100%" />
      <br />
      <strong>Comments &amp; Tracked Changes Drawer</strong> — Docked review threads, unread badges, and inline redline workflow.
    </td>
  </tr>
</table>

<details>
<summary><strong>More Studio screenshots: Floating Color Swatches popover</strong></summary>
<br />
<p align="center">
  <img src="https://raw.githubusercontent.com/BiteFoundry/docx/main/docs/assets/studio-popover.png" alt="Floating visual Color Swatches popover anchored under the Text Color split button" width="90%" />
  <br />
  <em>Floating visual Color Swatches popover anchored directly under the Text Color split button with custom <code>#RRGGBB</code> input.</em>
</p>
</details>

---

## Install

Prebuilt single native binaries (17–24 MiB depending on platform, zero runtime dependencies) ship for **6 targets**: Windows (x64 / ARM64), macOS (Apple Silicon / Intel), and Linux (x64 / ARM64).

```sh
# npm (Windows / macOS / Linux)
npm install -g @bitefoundry/docx

# Homebrew (macOS & Linux)
brew install bitefoundry/tap/docx

# Shell installer (macOS & Linux, SHA256-verified)
curl -fsSL https://bitefoundry.dev/i | sh -s docx
```

```powershell
# Windows PowerShell (no Node.js required)
& ([scriptblock]::Create((irm https://bitefoundry.dev/w))) docx
```

```sh
# From source with Cargo
cargo install --git https://github.com/BiteFoundry/docx --locked
```

Standalone archives are also published on [GitHub Releases](https://github.com/BiteFoundry/docx/releases/latest).

---

## Quick Start

### Terminal Studio & CLI

```console
# Open the HiDPI Pixel Studio (blank untitled doc, or an existing .docx/.docm)
$ docx
$ docx contract.docx

# 1. Inspect styles, style a paragraph, add a watermark, and export to PDF
$ docx styles contract.docx
$ docx set contract.docx /body/p[1] --style Quote --shading F0F4F8 --border-box single:6:1F4E79
$ docx watermark contract.docx set "CONFIDENTIAL"
$ docx export contract.docx -o contract.pdf

# 2. Review a contract and produce a clean external copy
$ docx comments contract.docx add /body/p[2] --start-char 0 --end-char 7 --text "Confirm payment deadline"
$ docx comments contract.docx list
$ docx sanitize contract.docx -o contract_clean.docx

# 3. Mail-merge a template ({{key}} placeholders and MERGEFIELD fields) from CSV or JSON
$ docx merge template.docx --data clients.csv --out-dir ./out --name-field company --pdf

# 4. Write a report: headings and mixed-format paragraphs, then a table of contents
$ docx insert report.docx --after /body/p[1] --text "Results" --heading 1
$ docx insert report.docx --after /body/p[2] --runs '[{"text":"Total: "},{"text":"42","bold":true}]'
$ docx toc insert report.docx --after /body/p[1]
```

### Connect to AI Agents (Claude Code / Codex / Cursor MCP)

Add `docx` to your MCP client configuration (6 tools with workspace containment and JSON-safe output truncation):

```json
{
  "mcpServers": {
    "docx": {
      "command": "docx",
      "args": ["mcp", "--root", "/path/to/documents", "--max-output-chars", "24000"]
    }
  }
}
```

Pass `--read-only` in `args` to expose only the 3 read-only tools and block all document mutations.

---

## Terminal Studio & Controls

`docx` opens a blank untitled document and `docx <file>` opens an existing one (requires an interactive terminal; use subcommands or `docx new <file> --no-open` in scripts).

| Terminal / Mode | Protocol | Experience |
| :--- | :--- | :--- |
| **Kitty**, **WezTerm**, **Ghostty** | Kitty Graphics | 1:1 HiDPI Pixel Studio with band streaming, ribbon, pixel ruler, icon rail & floating popovers |
| **Windows Terminal**, **foot**, **mlterm**, Sixel terminals | Sixel (`DCS q`) | Pixel Studio with zero-dither Sixel palettes and tail-band height clipping |
| **iTerm2** | iTerm2 Inline Images | Pixel Studio with direct HiDPI RGBA rendering |
| **Any terminal / SSH** (`--text-ui`) | Text TUI | Full-featured keyboard text editor & review UI |

On pixel-capable terminals, **`F6`** carries the document, unsaved edits, and current paragraph or table cell between the Pixel Studio Canvas and the Text Editor. Starting with `--text-ui` keeps the session text-only.

**File browser & instant search:** Press `Ctrl+O` or click the filename (or `Open` in Canvas) to open the file browser. `Tab` switches between browsing the current directory and searching indexed filenames and document text. Type a query in Canvas, or press `/` in Text to type it. Select a result to preview its matching text and folder, then click it or press `Enter` to open it. The browser indexes the current directory in the background on opening; refresh it with `Ctrl+R` in Canvas or `r` in Text.

**Interactive Track Changes:** A paragraph with existing tracked changes automatically records text insertions and deletions under your name (`--author` defaults to the OS user name). Use `Ctrl+Shift+E` in Canvas or `t` in the Text Editor to track text changes in other paragraphs and record paragraph insertions and deletions. Style, paragraph properties, run formatting, and table structure change directly.

<details>
<summary><strong>Complete Studio Canvas &amp; Text Editor keyboard and mouse shortcuts</strong></summary>

### Pixel Studio Canvas

| Key | Action |
| :--- | :--- |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / save as |
| `Ctrl+P` | Export current document to PDF |
| `Ctrl+Shift+P` / `F9` | Command palette: find and run any command by name |
| `F10` | Reload the document from disk. A file that another program changed reloads by itself; with unsaved edits, `F10` asks: `R` reloads, `K` keeps your edits |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo |
| `Ctrl+B` `Ctrl+I` `Ctrl+U` / `Ctrl+Shift+X` (`Alt+S`) | Bold, italic, underline, strikethrough |
| `Ctrl+L` `Ctrl+E` `Ctrl+R` `Ctrl+J` | Align left, centre, right, justify |
| `Ctrl+]` / `Ctrl+[`, `F4` / `F3` | Larger / smaller text |
| `Ctrl+=` / `Ctrl+Shift+=`, `Alt+,` / `Alt+.` | Subscript / superscript |
| `Ctrl+Space` | Clear run formatting of the selection |
| `F5` / `F7` | Font picker / Paragraph style gallery |
| `Alt+F` | Format painter (arm, then click a word or drag; `Esc` cancels) |
| `Alt+B` | Paragraph borders, shading and tab stops |
| `Alt+K` / `Alt+H` | Text colour / highlight |
| `Alt+]` / `Alt+[`, `Alt+L` | Left indent / line spacing (`1.0`, `1.15`, `1.5`, `2.0`) |
| `Alt+U` / `Alt+1` | Bulleted / numbered list |
| `Alt+T` / `Alt+I` / `Ctrl+K` | Tables / inline image / hyperlink |
| `Alt+V`, `Alt+=` `Alt+-` `Alt+0` | Paginated Print Layout view & zoom |
| `Alt+D` / `F8` | Dark paper canvas / formatting marks (invisibles) |
| `Alt+G` / `Alt+E` (or click header/footer) | Page setup / header & footer editor |
| `Alt+N` / `Alt+Shift+N` | Add footnote / Notes panel |
| `Alt+2` / `Alt+Q` | Watermark / Equation (`LaTeX` → OMML) |
| `Alt+4`, `Space` / `Enter`, `Tab` | Focus & edit content controls (works under `forms` protection) |
| `Ctrl+C` `Ctrl+X` `Ctrl+V`, `Ctrl+A` | Copy, cut, paste, select all |
| `Ctrl+F` / `Ctrl+H` | Find / find and replace |
| `Ctrl+Shift+E` | Toggle tracking of paragraph text insertions and deletions |
| `Alt+R` / `Alt+Shift+A` `R` `Y` `X`, `Alt+M` | Revisions panel, accept/reject one or all, markup view |
| `Alt+O` / `Alt+C` / `Alt+Shift+C` / `Alt+W` | Outline, Comments, add comment, document stats |
| `F2` / `Shift+Space` | Korean 2-beolsik Hangul input (`--ko` starts with it on) |
| `F6` / `F1` / `Ctrl+Q` | Switch to text editor / Help (`PgUp`/`PgDn` or wheel scrolls) / Quit |

### Text Editor (`--text-ui` or `F6`)

| Key | Action |
| :--- | :--- |
| `j k` / `↑ ↓` | Select a paragraph |
| `PgUp` / `PgDn`, `Home g` / `End G` | Scroll by page or jump to top / bottom |
| `e` or `Enter`, `i`, `d` | Edit, insert after, or delete the selected paragraph |
| `u` or `Ctrl+Z`, `Ctrl+Y` | Undo / redo |
| `t` | Toggle Track Changes |
| `o` / `c` / `v` | Toggle Outline / Comments / Revisions. Pick an entry with `↑ ↓` and press `Enter` to jump to it |
| `a` / `r` / `x` / `d` in Comments | Add at the current paragraph, reply, resolve or reopen, or delete |
| `a` / `x`, `A` / `X` in Revisions | Accept / reject the selected revision, or accept / reject all |
| `Ctrl+S` / `F10` | Save / reload. A file that another program changed reloads by itself; with unsaved edits, `R` reloads and `K` keeps your edits, and saving asks before it overwrites the file |
| `/`, `n` / `N` | Search (`Enter` jumps, `Esc` clears), next / previous match |
| `F6` / `?` / `q` | Switch to Pixel Studio / Help / Quit (press `q` twice to discard edits) |

</details>

---

## CLI Reference

All element paths are **1-based**: `/body`, `/body/p[2]`, `/body/tbl[1]`, `/body/tbl[1]/tr[1]/tc[2]`, `/body/tbl[1]/tr[1]/tc[2]/p[1]`. Most mutating commands save in place by default, accept `-o <out.docx>` to write a copy, and accept `--author <name>`, `--strip-signatures`, `--force-unprotect`, and `--json`.

Runtime failures exit `1`. With `--json`, command errors are printed to stdout as `{"ok": false, "error": {"code": ..., "message": ...}}`.

### Everyday Commands

| Command | What It Does |
| :--- | :--- |
| `docx [file] [--text-ui] [--ko] [--author <name>] [--no-bridge]` | Launch the Pixel Studio or Text Editor (`--no-bridge`: local agents cannot read the selection or move the cursor) |
| `docx outline <file> [--json]` | Headings, counts, digital-signature, and protection status |
| `docx get <file> [path] [--text\|--json\|--annotated-md]` | Read the body or one target element (`--md` alias for `--annotated-md`) |
| `docx set <file> <path> [--text ...\|--runs <JSON>] [...]` | Update text, runs, style, shading, borders, tabs, spacing, or list properties |
| `docx batch <file> --ops <JSON\|-\|@file> [--track-changes]` | Apply ordered document edits atomically in one save (all or none) |
| `docx compare <old> <new> -o <redline.docx>` | Generate a tracked-changes redline between two documents |
| `docx sanitize <file> -o <clean.docx>` | Strip properties, comments, hidden text & `rsid`s and accept tracked changes |
| `docx merge <template> --data <csv\|json> --out-dir <dir>` | Mail-merge `{{key}}` placeholders & `MERGEFIELD` fields (optional `--pdf` / `--pdf-only`) |
| `docx export <file> -o <out.pdf> [--markup ...]` | Pure-Rust searchable PDF export with subset OS fonts & heading bookmarks |
| `docx mcp` / `docx serve` | Start the 6-tool stdio MCP server or loopback HTTP API + `/mcp` |

<details>
<summary><strong>Full CLI command reference (inspect, edit, review, layout, authoring, import/export &amp; servers)</strong></summary>

### Inspect & Read

| Command | What It Does |
| :--- | :--- |
| `docx [file] [--text-ui] [--ko] [--author <name>] [--no-bridge]` / `docx open <file>` | Open the interactive Studio / Text editor |
| `docx index [dir] [--depth <N>] [--status\|--clear [--all]]` | Index local documents for search, inspect index counts, or clear the index |
| `docx search <query> [--dir <dir>] [--limit <N>] [--json]` | Search indexed names, paths, and document text |
| `docx info <file> [--json]` | Read document properties, track-revisions state, protection, and floating drawing anchors |
| `docx outline <file> [--json]` | Headings, counts, digital-signature, and document-protection status |
| `docx stats <file> [--json]` | Paragraph, word, character (with/without spaces), Hangul, and table counts |
| `docx get <file> [path] [--text\|--json [--include-table-format]\|--annotated-md]` | Read the body or one element (`--md` alias for `--annotated-md`) |
| `docx styles <file> [--json]` / `docx styles list <file> [--detail]` | List paragraph styles (with `--detail`: character styles and document defaults) |
| `docx fields <file> [--json]` / `docx fields list <file>` | List fields (`MERGEFIELD`, `DATE`, `TOC`, `PAGE`, ...) and TOC metadata |
| `docx bookmarks list <file> [--json]` | List named bookmarks and their ranges |
| `docx properties get <file> [--json]` | Read core document properties (`title`, `creator`, `subject`, `keywords`, ...) |
| `docx page-setup get <file> [--json]` | Inspect section paper size, margins, decorations, and background |
| `docx diff <old> <new> [--json]` | List paragraphs and table cells that differ between two documents |
| `docx charts <file> [--json]` / `docx charts list <file>` | List charts with type, title, dimensions, categories, and cached series |
| `docx audit <file> [--json]` | Check a document before it goes out: runs of empty paragraphs, unfilled placeholders, skipped heading levels, broken style bases, clipped pictures, missing alternative text, unevaluated or stale fields, missing glyphs, charts not drawn, and how full the cover and last page are |

### Create, Edit, Style & Authoring

`--track-changes` records, as revisions you can accept or reject:

- `set`: text insertions and deletions from `--text` or `--runs`, paragraph style, properties and list (`w:pPrChange`), and run formatting (`w:rPrChange`). Setting a value the paragraph already has records nothing, and a second tracked edit joins the pending `w:pPrChange`.
- `insert` and `delete`: paragraph insertions and deletions. `delete <tbl_path>` marks every row of the table deleted (`w:trPr/w:del`).
- `table <tbl_path> del-row <R>`: marks the row deleted (`w:trPr/w:del`). Other table actions (`del-col`, `add-row`, `add-col`, `merge`, `split`, `style-cell`, `set-widths`, `row-props`, `set-props`) are not tracked: `docx table` refuses them with `--track-changes`, and in a tracked `batch` they apply directly.

A deleted paragraph, row, or table stays in the XML until the revision is accepted, so it keeps its path: `get --json` still lists the row with `"deleted": true`, while `get --text` and the Markdown exports leave it out. A tracked `batch` therefore addresses the document physically: two `delete_row` ops with `"at": 2` mark row 2 once.

| Command | What It Does |
| :--- | :--- |
| `docx new [file] [--from <template.dotx\|.dotm>] [--no-open] [--json]` | Create a blank A4 document or instantiate a template (`.docm` keeps macros) |
| `docx set <file> <path> [--text <text>] [--style <id\|name>] [--shading RRGGBB\|clear] [--border-box STYLE[:SZ[:RGB]]\|clear] [--tab POS_MM:ALIGN[:LEADER]] [--clear-tabs] [--font ...] [--size ...] [--color ...] [--bold\|--italic\|--underline\|--strike] [--highlight ...] [--run-shading RRGGBB] [--caps\|--small-caps] [--align ...] [--list ...] [--track-changes]` | Replace a paragraph's text and formatting, or omit `--text` to change only paragraph style, borders, shading, tabs, spacing, indent, or list while preserving existing runs |
| `docx set <file> <path> --runs <JSON\|-\|@file>` | Replace a paragraph's text with several runs, each with its own formatting: `[{"text":"Total: "},{"text":"42","bold":true,"color":"C00000"}]` |
| `docx set <file> <path> [--keep-next [BOOL]] [--keep-lines [BOOL]] [--widow-control [BOOL]]` | Keep a paragraph with the next one, keep lines together, or toggle widow/orphan control (a bare flag means `true`) |
| `docx insert <file> [--after <path>] [--text <text>\|--runs <JSON>] [--heading <N>] [--style <id\|name>] [--align ...] [--list ...] [--track-changes]` | Insert one paragraph after a block (default: start of body) and print its path; spacing, borders, and tabs go on with `docx set` |
| `docx delete <file> <path> [--track-changes]` | Remove one paragraph or one whole table |
| `docx batch <file> --ops <JSON\|-\|@file> [--track-changes]` | Apply several edits in order and save once, all or none; a failing op is named as `ops[i]` |
| `docx table <file> insert [--after <path>] --rows <R> --cols <C>` | Insert an empty table |
| `docx table <file> style-cell <cell_path> [--shading RRGGBB\|--clear-shading] [--v-align top\|center\|bottom] [--border-style <ST_Border>] [--border-color RRGGBB\|auto]` | Style one table cell |
| `docx table <file> <tbl_path> add-row\|del-row\|add-col\|del-col\|merge\|split` | Modify table structure or merge/split cell regions (`del-row <R> --track-changes` records deletion as a revision) |
| `docx table <file> <tbl_path> set-widths [--width-mm <N>\|--width-pct <N>] [--col-widths-mm W1,W2,...]` | Set the width of a table and its columns |
| `docx table <file> <tbl_path> row-props --row <R> [--cant-split [BOOL]] [--repeat-header [BOOL]] [--height <JSON>]` | Control page breaks, repeating headers, and row height (`auto`, `at_least`, `exact`) |
| `docx table <file> <tbl_path> set-props [--align ...] [--tbl-style ...] [--borders <JSON>] [--cell-margins <JSON>] [--look <JSON>] [--layout-fixed <BOOL>]` | Configure table-level formatting, alignment, borders, margins, look flags, and widths |
| `docx image <file> insert <image> [--after <path>] [--width-mm <N>] [--alt <name>]` | Insert a block image (`PNG`, `JPEG`, `GIF`) |
| `docx image <file> inline <target> <image> [--at-char <N>] [--width-mm <N>] [--height-mm <N>]` | Insert an inline image inside a paragraph at a character offset |
| `docx image <file> replace\|resize <target> [--index <N>] [--width-mm <N>] [--height-mm <N>]` | Replace or resize an image (preserving aspect ratio when one dimension is given) |
| `docx styles upsert <file> --style-id <id> [--name ...] [--character] [--para-props <JSON>] [--run-props <JSON>]` | Create or update a paragraph or character style |
| `docx styles defaults <file> [--font ...] [--east-asia-font ...] [--font-size-half-pt <N>] [--color RRGGBB] [--align ...]` | Update default run and paragraph formatting |
| `docx properties set <file> [--title ...] [--creator ...] [--subject ...] [--keywords ...] [--clear-*]` | Patch or clear core OOXML document properties |
| `docx bookmarks add\|delete <file> --name <name> [--start-path <path>] [--start-char <N>] [--end-path <path>] [--end-char <N>]` | Add or delete named bookmarks |
| `docx fields insert\|update <file> [...]` | Insert a field at a character offset or refresh cached results of supported fields |
| `docx charts insert <file> --target <para_path> --kind bar\|column\|line\|area\|pie\|scatter --series <JSON> [--title ...] [--legend] [--data-labels] [...]` | Insert a 2D chart with its data in an embedded workbook |
| `docx charts update\|delete <file> --target <target> [...]` | Update cached chart title/categories/series (and optional embedded `.xlsx`) or delete a chart |
| `docx track-revisions set <file> --enabled <true\|false>` | Toggle the document's saved track-revisions setting |
| `docx protection set <file> [--kind read_only\|comments\|tracked_changes\|forms\|none\|--clear]` | Set or clear passwordless document protection |

### Review & Sanitize

| Command | What It Does |
| :--- | :--- |
| `docx compare <old> <new> -o <redline.docx> [--author <name>]` | Save `<new>` with its differences from `<old>` as tracked changes |
| `docx revisions <file> list\|accept <id>\|reject <id>\|accept-all\|reject-all` | List body revisions and accept or reject them by ID or all at once |
| `docx comments <file> list\|add\|edit\|reply\|resolve\|delete` | List comments, anchor a comment to a paragraph or character range, edit, reply, resolve/reopen, or delete with replies |
| `docx sanitize <file> -o <clean.docx> [--keep-properties] [--remove-thumbnail] [--keep-rsids] [--keep-hidden] [--remove-web-hidden] [--keep-comments] [--keep-revisions]` | Write a clean copy without document properties, comments, hidden text, and `rsid`s, with tracked changes accepted |

`comments add` anchors the whole target paragraph by default. To select text within or across runs, use zero-based character offsets with an inclusive `--start-char` and exclusive `--end-char`. Use `--end-target <paragraph>` to end in another paragraph. `commentsExtended.xml` stores reply links and resolution state, and a new comment also writes the modern OOXML `commentsIds.xml` and `commentsExtensible.xml` entries. Use the IDs from `list` with `edit <id> --text "..."`, `reply <id> --text "..."`, `resolve <id>` (`--reopen` to reopen), or `delete <id>`.

`comments list --json` returns the range as `anchor_path` and `start_char` for the start, `end_path` (written by `--end-target`) and `end_char` for the end, the commented text as `quoted_text`, and the identifiers `para_id` and `durable_id`. Without `--json`, each line prints `#id`, author, anchor path, and text separated by tabs, followed when applicable by `resolved`, `reply-to:#<id>`, and `quote:"..."` (single-line excerpt truncated to 40 characters).

Body review covers insertions (`w:ins`), deletions (`w:del`), named move pairs (`w:moveFrom` and `w:moveTo`, reviewed together), run, paragraph, table, and section formatting (`*PrChange`), and row insertions or deletions (`w:ins` or `w:del` inside `w:trPr`). `revisions list` marks table grid changes (`w:tblGridChange`) as `grid~` and row-level table property exceptions (`w:tblPrExChange`) as `row-tbl~`. By default, `sanitize` accepts supported revisions across the body, headers, footers, footnotes, and endnotes.

### Page Layout, Notes & Rich Content

| Command | What It Does |
| :--- | :--- |
| `docx page-setup <file> [--paper a4\|letter\|a5\|legal] [--landscape\|--portrait] [--margin-*-mm <N>] [--different-first-page] [--page-num-start <N>] [--page-num-fmt ...]` | Configure section paper size, margins, section breaks, decorations, background, and page numbering |
| `docx header\|footer <file> --text <TEXT>\|--page-numbers plain-center\|page-of-total\|--clear\|--inherit [--slot default\|first\|even] [--section <N>]` | Set, clear, or inherit section headers and footers |
| `docx notes <file> list\|add\|edit\|delete [--kind footnote\|endnote]` | Manage footnotes and endnotes |
| `docx watermark <file> get\|set <TEXT> [--font ...] [--color RRGGBB] [--horizontal] [--opaque]\|clear` | Inspect, set (preserving existing letterhead), or clear text watermarks |
| `docx sdt <file> list\|set <selector> (--checked\|--dropdown\|--date\|--text)` | List or fill content controls (`path`, `id:<N>`, or `tag:<name>`) |
| `docx sdt <file> insert --kind checkbox\|dropdown\|combobox\|date\|plain-text\|rich-text [--after <path>\|--in <para_path> [--at-char <N>]] [--alias ...] [--tag ...] [--placeholder ...] [--option <display[=value]>...] [--date-format ...] [--lock unlocked\|content\|sdt\|both] [--checked\|--dropdown\|--date [--display]\|--text]` | Insert a block or inline content control, optionally with an initial value; prints the control's path |
| `docx columns <file> --num <1..12> [--space-mm <N>] [--sep] [--widths-mm W1,W2,...]` | Configure single- or multi-column section layouts |
| `docx textbox <file> list\|insert\|set\|delete ...` | List, insert, update (synchronizing DrawingML and VML branches), or delete floating text boxes |
| `docx equation <file> list\|insert <path> --latex <expr> [--display]\|set <target> --latex <expr>\|delete <target>` | List, insert, replace, or delete Office Math (OMML) equations from LaTeX |

### Mail Merge, TOC & Import / Export

| Command | What It Does |
| :--- | :--- |
| `docx fill <template> --data <vars.json> -o <out.docx>` | Replace `{{key}}` placeholders (including split-run placeholders) from a JSON object into a new output file |
| `docx merge <template> --data <records.csv\|.json> --out-dir <dir> [--name-field <col>] [--date <ISO8601>] [--allow-missing] [--pdf\|--pdf-only] [--markup none\|simple\|all\|original]` | Mail-merge one document per CSV (UTF-8 / BOM) or JSON record, replacing `{{key}}` placeholders and OOXML `MERGEFIELD` fields across body, tables, headers, and footers |
| `docx toc insert <file> [--after <path>] [--min-level 1] [--max-level 3] [--no-hyperlinks] [-o <out.docx>]` | Add a table of contents (default: start of body) with converged paginated page numbers; refused if one already exists |
| `docx toc update <file> [-o <out.docx>]` | Rebuild an existing TOC field's entries and converged paginated page numbers |
| `docx refresh <file> [-o <out.docx>]` | Store the laid-out values of `PAGE`, `NUMPAGES`, `PAGEREF`, `SEQ`, `DATE` and `REF` fields and of the TOC, offline; writes nothing if the page numbers do not settle in 5 passes |
| `docx export <file> -o <out.pdf> [--markup none\|simple\|all\|original]` (alias: `export-pdf`) | Export paginated document to searchable PDF with embedded subset OS fonts, heading bookmarks, and core metadata (`none` prints accepted view, `simple` adds change bars, `all` shows inline insertions/deletions, `original` shows pre-edit text) |
| `docx render <file> --out-dir <dir> [--pages 1,3-5] [--markup none\|simple\|all\|original]` | Render selected pages as 96 dpi PNGs (`page-001.png`, ...) |
| `docx import-md <file.md> -o <out.docx>` | Create a styled `.docx` from GitHub-flavored Markdown |
| `docx export-md <file> [-o <out.md>] [--revisions accepted\|original\|marked]` | Export clean GitHub-flavored Markdown |
| `docx export-rtf <file> [-o <out.rtf>]` | Export standard RTF (with CJK/Unicode escapes) |

**Rendering & export fidelity:** The Studio Canvas, `docx render`, and `docx export` share the same pagination and layout engine (`skrifa` OS/2 vertical metrics + `cosmic-text` shaping). They render nested tables inside table cells, ordered tables and inline images inside headers and footers (with part-local relationship isolation), inline images inside table cells, floating anchors (including table-anchored floats), and exact row-height clipping (`w:trHeight/@w:hRule="exact"`). 2D bar, column, line, area, pie and scatter charts are drawn as vectors at their recorded size, table cells included; 3D and extended (ChartEx) charts render as summary cards (chart type, title, categories, and up to 6 cached series × 8 values). PDF (`krilla`) and PNG output resolve locally installed OS system fonts, plus those in `--font-dir <dir>` (or `BITEFOUNDRY_FONT_DIR`), with runtime fallback; characters no font covers are reported once as a `missing_glyphs` warning, and an export with no usable font at all fails. See [docs/BENCHMARKS.md](https://github.com/BiteFoundry/docx/blob/main/docs/BENCHMARKS.md) for the reproducible Open XML SDK, OPC byte-identity, and LibreOffice cross-verification baseline.

### Servers

| Command | What It Does |
| :--- | :--- |
| `docx mcp [--read-only] [--root <dir>] [--max-output-chars <N>]` | Run the 6-tool MCP server on stdio |
| `docx serve [--host 127.0.0.1] [--port 0] [--read-only] [--root <dir>]` | Run the loopback HTTP API + Streamable HTTP `/mcp` |

</details>

---

## MCP (6 Tools)

The MCP server (`docx mcp` on stdio, or Streamable HTTP `POST /mcp` under `docx serve`) exposes **6 tools** (**3 read-only**, **3 write**) with `structuredContent` on every successful response:

| Tool | What It Does |
| :--- | :--- |
| `docx_help` | List the operations of `docx_inspect` and `docx_edit`, or return the parameters and a full example of one |
| `docx_get` | Read the text of a document or one element as JSON or annotated Markdown |
| `docx_inspect` | Run one read-only operation: outline, properties, lists, diff, index search, inline Markdown or RTF |
| `docx_new` | Create a blank document, or one from a template or Markdown; never replaces a file |
| `docx_edit` | Apply one or more operations in order and save once, in place or to `output_path`; if one fails, nothing is written |
| `docx_export` | Write PDF, PNG pages or one PNG contact sheet (`grid`), Markdown or RTF |

An agent reads the operation list from `docx_help` and asks for the schema of the one it needs, so the tool list itself stays under 6,500 characters. A `docx_edit` call looks like this:

```json
{
  "path": "report.docx",
  "ops": [
    { "op": "set_paragraph", "params": { "target": "/body/p[2]", "text": "Approved", "bold": true } },
    { "op": "table", "action": "add_row", "params": { "target": "/body/tbl[1]", "cells": ["Total", "12"] } },
    { "op": "toc_update" }
  ]
}
```

- **`docx_inspect` operations:** `info`, `outline`, `stats`, `search`, `diff`, `list_revisions`, `list_comments`, `list_notes`, `list_styles`, `list_fields`, `list_sdt`, `list_textboxes`, `list_equations`, `list_charts`, `list_bookmarks`, `get_watermark`, `get_page_setup`, `export_md`, `export_rtf`, `preview` (page metadata, or PNG images with `inline_image` or `grid`), `audit`, `selection` (what is selected in the Studio that has the file open)
- **`docx_edit` operations that share a request:**
  - *Content and tables:* `set_paragraph`, `insert_paragraph`, `delete_block`, `fill`, `table`
  - *Objects and controls:* `insert_image`, `insert_inline_image`, `replace_image`, `resize_image`, `delete_image`, `chart` (`insert`), `update_chart`, `delete_chart`, `textbox_set`, `equation_edit`, `sdt_set`, `sdt_insert`
  - *References and review:* `insert_field`, `fields_update`, `fields` (`refresh`), `toc_insert`, `toc_update`, `add_bookmark`, `delete_bookmark`, `notes_edit`, `revisions_review`, `comments_edit`
  - *Layout and document:* `page_setup`, `header_footer`, `columns_set`, `watermark_set`, `style_upsert`, `doc_defaults`, `properties_set`, `track_revisions_set`, `protection_set`
- **`docx_edit` operations that go alone:** `compare`, `sanitize` (needs `confirm: true`), `merge`, `index`, `goto` (moves the cursor of the Studio that has the file open; writes nothing)

A `.dotm` template that would lose its macros needs `allow_macro_loss: true` in `docx_new` and `merge`. The 58 tools of 0.18 and earlier are gone; the CLI and `/api/*` are unchanged.

**Safety flags:**
- `--read-only` hides the **3** write tools and refuses calls to them.
- `--root <dir>` confines every input and output path inside that directory.
- `--max-output-chars <N>` truncates oversized responses cleanly to valid JSON.

---

## HTTP API

`docx serve` binds to `127.0.0.1` by default, enforces Host and Origin checks, and prints its bound address plus a fresh per-process random bearer token to `stderr`. Authenticate every request with `Authorization: Bearer <token>`.

- **GET (20):** `/api/search?q=<query>`, `/api/outline`, `/api/stats`, `/api/get`, `/api/diff`, `/api/styles`, `/api/revisions`, `/api/comments`, `/api/notes`, `/api/fields`, `/api/sdt`, `/api/watermark`, `/api/textboxes`, `/api/equations`, `/api/charts`, `/api/bookmarks`, `/api/page-setup`, `/api/properties`, `/api/export/md`, `/api/export/rtf`
- **POST (39 + `/mcp`):** `/api/new`, `/api/fill`, `/api/set`, `/api/insert`, `/api/delete`, `/api/batch`, `/api/table`, `/api/image`, `/api/compare`, `/api/revisions/review`, `/api/comments/edit`, `/api/notes/edit`, `/api/page-setup`, `/api/header-footer`, `/api/properties`, `/api/styles/upsert`, `/api/styles/defaults`, `/api/track-revisions`, `/api/protection`, `/api/bookmarks/edit`, `/api/fields/insert`, `/api/fields/update`, `/api/charts/update`, `/api/charts/delete`, `/api/sanitize`, `/api/export/pdf`, `/api/render/png`, `/api/import/md`, `/api/export/md`, `/api/export/rtf`, `/api/merge`, `/api/toc/insert`, `/api/toc/update`, `/api/sdt`, `/api/sdt/insert`, `/api/watermark`, `/api/columns`, `/api/textbox`, `/api/equation`, and Streamable HTTP `POST /mcp`

**Status codes:** `401` missing or invalid bearer token; `403` write route under `--read-only` or path outside `--root`; `404` missing file or target; `400` validation error (invalid path, unknown `ST_Border` style, same input/output path, or protected/signed document without opt-in).

---

## Security, Privacy, and Font Transparency

- **100% local and offline:** `docx` never phones home, sends telemetry, uploads documents, or contacts external APIs. Everything runs locally on your filesystem.
- **Zero bundled fonts:** `docx` bundles **zero** font files. All glyph shaping, `skrifa` OS/2 metric computation, HiDPI canvas rasterization, and PDF font subsetting read directly from fonts already installed on your operating system, or in the directory you name with `--font-dir`, via `fontdb` — eliminating font redistribution licensing risk while matching native desktop typography.
- **Atomic saves & no cloud credentials:** `docx` stores no accounts, API keys, or remote sync state. Saves are written atomically via a temporary file beside the destination and renamed into place; failed edits leave existing files untouched. (Local search indexing via `docx index` or the file browser is stored strictly on disk and can be inspected or cleared with `docx index --clear --all`.)
- **Document integrity guards:** Digitally signed documents are refused on write unless you explicitly pass `--strip-signatures`. Protected documents (`readOnly`, `comments`, `trackedChanges`, `forms`) enforce their locks unless you explicitly opt in with `--force-unprotect` (which removes document protection from the written output).
- **Agent containment:** Use `--root <dir>` and `--read-only` with `docx mcp` and `docx serve` to confine AI agents to a workspace directory and block mutations. `docx serve` binds to loopback with a per-process random bearer token printed only to `stderr`.
- **XML & archive hardening:** DTDs and external entities are rejected on open, ZIP bombs are refused while streaming, and mail-merge output filenames are sanitized to prevent directory traversal.

---

## License

[MIT](https://github.com/BiteFoundry/docx/blob/main/LICENSE) · Built on [`bitefoundry-ooxml`](https://github.com/BiteFoundry/bitefoundry-ooxml) (`v0.22.0`) and [`bitefoundry-kit`](https://github.com/BiteFoundry/bitefoundry-kit) (`v0.16.2`) · Part of the [BiteFoundry Suite](https://bitefoundry.dev) ([bitefoundry.dev/docx](https://bitefoundry.dev/docx))
