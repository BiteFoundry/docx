# `@bitefoundry/docx`

**ISO/IEC 29500 (`.docx` / `.docm`) terminal document workspace & AI agent toolkit** — write and
edit documents in a WYSIWYG terminal editor, inspect and review tracked changes and comments, style
paragraphs and tables, mail-merge CSV/JSON records, sanitize review copies, and export to PDF,
Markdown or RTF without disturbing untouched formatting, bookmarks, revisions, fonts or macros. One
engine ([`bitefoundry-docx`](https://github.com/BiteFoundry/bitefoundry-ooxml)) behind four
interfaces: CLI, TUI, HTTP API and MCP.

## Install

```sh
npm install -g @bitefoundry/docx
```

The npm package ships a prebuilt binary for Windows, macOS and Linux (x64 / arm64).

## Quick start

```console
# 1. Inspect styles, style a paragraph, add a watermark, and export to PDF
$ docx styles contract.docx
$ docx set contract.docx /body/p[1] --style Quote --shading F0F4F8 --border-box single:6:1F4E79
$ docx watermark contract.docx set "CONFIDENTIAL"
$ docx export contract.docx -o contract.pdf

# 2. Review a contract and produce a clean external copy
$ docx comments contract.docx add /body/p[2] --start-char 0 --end-char 7 --text "Confirm payment deadline"
$ docx comments contract.docx list
$ docx sanitize contract.docx -o contract_clean.docx

# 3. Mail-merge a template ({{key}} placeholders and Word MERGEFIELD fields) from CSV or JSON
$ docx merge template.docx --data clients.csv --out-dir ./out --name-field company --pdf

# 4. Write a report: headings and mixed-format paragraphs, then a table of contents
$ docx insert report.docx --after /body/p[1] --text "Results" --heading 1
$ docx insert report.docx --after /body/p[2] --runs '[{"text":"Total: "},{"text":"42","bold":true}]'
$ docx toc insert report.docx --after /body/p[1]
```

## Editor

`docx` opens a blank untitled document and `docx <file>` opens an existing one (requires an
interactive terminal; use subcommands or `docx new <file> --no-open` in scripts). On terminals that
draw pixels (Sixel, Kitty or iTerm2 graphics) the document appears as a WYSIWYG A4 page set in real
fonts. Other terminals use the text editor, which you can also select with `--text-ui`.
On pixel-capable terminals, `F6` carries the document, unsaved edits and current paragraph or table
cell between Canvas and Text. Starting with `--text-ui` keeps the session text-only.

Press `Ctrl+O` or click the filename (or `Open` in Canvas) to open the file browser. `Tab`
switches between browsing the current directory and searching indexed filenames and document text.
Type a query in Canvas, or press `/` in Text to type it. Select a result to preview its matching
text and folder, then click it or press `Enter` to open it. The browser indexes the current
directory in the background on opening. Refresh it with `Ctrl+R` in Canvas or `r` in Text.

| Key | Action |
| :--- | :--- |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / save as |
| `Ctrl+P` | Export current document to PDF |
| `Ctrl+Shift+P` / `F9` | Command palette: find and run any command by name |
| `F10` | Reload the document from disk after another program changed it |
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
| `Alt+]` / `Alt+[`, `Alt+L` | Left indent / line spacing (1.0, 1.15, 1.5, 2.0) |
| `Alt+U` / `Alt+1` | Bulleted / numbered list |
| `Alt+T` / `Alt+I` / `Ctrl+K` | Tables / inline image / hyperlink |
| `Alt+V`, `Alt+=` `Alt+-` `Alt+0` | Paginated Print Layout view & zoom |
| `Alt+D` / `F8` | Dark paper canvas / formatting marks (invisibles) |
| `Alt+G` / `Alt+E` (or click header/footer) | Page setup / header & footer editor |
| `Alt+N` / `Alt+Shift+N` | Add footnote / Notes panel |
| `Alt+2` / `Alt+Q` | Watermark / Equation (`LaTeX` -> OMML) |
| `Alt+4`, `Space` / `Enter`, `Tab` | Focus & edit content controls (works under `forms` protection) |
| `Ctrl+C` `Ctrl+X` `Ctrl+V`, `Ctrl+A` | Copy, cut, paste, select all |
| `Ctrl+F` / `Ctrl+H` | Find / find and replace |
| `Ctrl+Shift+E` | Toggle tracking of paragraph text insertions and deletions |
| `Alt+R` / `Alt+Shift+A` `R` `Y` `X`, `Alt+M` | Revisions panel, accept/reject one or all, markup view |
| `Alt+O` / `Alt+C` / `Alt+Shift+C` / `Alt+W` | Outline, Comments, add comment, document stats |
| `F2` / `Shift+Space` | Korean 2-beolsik Hangul input (`--ko` starts with it on) |
| `F6` / `F1` / `Ctrl+Q` | Switch to text editor / Help (`PgUp`/`PgDn` or wheel scrolls) / Quit |

A paragraph with existing tracked changes automatically records text insertions and deletions
under your name (`--author` defaults to the OS user name). Use `Ctrl+Shift+E` in Canvas or `t`
in the text editor to track text changes in other paragraphs and record paragraph insertions
and deletions. Style, paragraph properties, run formatting and table structure change directly.

### Text editor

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
| `Ctrl+S` / `F10` | Save / reload. If the file changed on disk, saving asks whether to overwrite or reload |
| `/`, `n` / `N` | Search (`Enter` jumps, `Esc` clears), next / previous match |
| `F6` / `?` / `q` | WYSIWYG canvas / Help / Quit (press `q` twice to discard edits) |

## Commands

All paths are 1-based: `/body`, `/body/p[2]`, `/body/tbl[1]`, `/body/tbl[1]/tr[1]/tc[2]`,
`/body/tbl[1]/tr[1]/tc[2]/p[1]`. Most mutating commands save in place by default, accept
`-o <out.docx>` to write a copy, and accept `--author <name>`, `--strip-signatures`,
`--force-unprotect` and `--json`.

### Inspect & read

| Command | What it does |
| :--- | :--- |
| `docx [file] [--text-ui] [--ko] [--author <name>]` / `docx open <file>` | Open the interactive editor |
| `docx index [dir] [--depth <N>]` | Index local documents for search. Use `--status` to show index counts |
| `docx search <query> [--dir <dir>] [--limit <N>] [--json]` | Search indexed names, paths and document text |
| `docx outline <file> [--json]` | Headings, counts, digital-signature and document-protection status |
| `docx stats <file> [--json]` | Paragraph, word, character (with/without spaces), Hangul and table counts |
| `docx get <file> [path] [--text\|--json\|--annotated-md]` | Read the body or one element (`--md` alias for `--annotated-md`) |
| `docx styles <file> [--json]` | List paragraph styles with heading level, font, size and colour |
| `docx fields <file> [--json]` | List fields (`MERGEFIELD`, `DATE`, `TOC`, `PAGE`, ...) and TOC metadata |
| `docx diff <old> <new> [--json]` | List paragraphs and table cells that differ between two documents |
| `docx charts <file> [--json]` | List charts with their type, title, categories and series, from the data each chart caches |

### Create, edit & style

`--track-changes` records, as revisions you can accept or reject:

- `set`: text insertions and deletions from `--text` or `--runs`, paragraph style, properties
  and list (`w:pPrChange`) and run formatting (`w:rPrChange`). Setting a value the paragraph
  already has records nothing, and a second tracked edit joins the pending `w:pPrChange`.
- `insert` and `delete`: paragraph insertions and deletions. `delete <tbl_path>` marks every
  row of the table deleted (`w:trPr/w:del`).
- `table <tbl_path> del-row <R>`: marks the row deleted (`w:trPr/w:del`). The other table
  actions (`del-col`, `add-row`, `add-col`, `merge`, `split`, `style-cell`, `set-widths`,
  `row-props`) are not tracked: `docx table` refuses them with `--track-changes`, and in a
  tracked `batch` they apply directly.

A deleted paragraph, row or table stays in the XML until the revision is accepted, so it keeps
its path: `get --json` still lists the row with `"deleted": true`, while `get --text` and the
Markdown exports leave it out. A tracked `batch` therefore addresses the document physically:
two `delete_row` ops with `"at": 2` mark row 2 once.

| Command | What it does |
| :--- | :--- |
| `docx new [file] [--from <template.dotx\|.dotm>] [--no-open] [--json]` | Create a blank A4 document or instantiate a template (`.docm` keeps macros) |
| `docx set <file> <path> [--text <text>] [--style <id\|name>] [--shading RRGGBB\|clear] [--border-box STYLE[:SZ[:RGB]]\|clear] [--tab POS_MM:ALIGN[:LEADER]] [--clear-tabs] [--font ...] [--size ...] [--color ...] [--bold\|--italic\|--underline\|--strike] [--highlight ...] [--run-shading RRGGBB] [--caps\|--small-caps] [--align ...] [--list ...] [--track-changes]` | Replace a paragraph's text and formatting, or omit `--text` to change only paragraph style, borders, shading, tabs, spacing, indent or list while preserving existing runs |
| `docx set <file> <path> --runs <JSON\|-\|@file>` | Replace a paragraph's text with several runs, each with its own formatting: `[{"text":"Total: "},{"text":"42","bold":true,"color":"C00000"}]` (instead of `--text` and the single-run flags) |
| `docx insert <file> [--after <path>] [--text <text>\|--runs <JSON>] [--heading <N>] [--style <id\|name>] [--align ...] [--list bullet\|decimal\|ganada] [--track-changes]` | Insert one paragraph after a block (default: start of the body) and print its path; spacing, borders and tabs go on with `docx set` |
| `docx delete <file> <path> [--track-changes]` | Remove one paragraph or one whole table |
| `docx batch <file> --ops <JSON\|-\|@file> [--track-changes]` | Apply several edits in order and save once, all or none: each op is `{"op": "set_paragraph"\|"insert_paragraph"\|"delete_block"\|"table", ...}` with that command's arguments; a failing op is named as `ops[i]` |
| `docx table <file> insert [--after <path>] --rows <R> --cols <C>` | Insert an empty table |
| `docx table <file> style-cell <cell_path> [--shading RRGGBB\|--clear-shading] [--v-align top\|center\|bottom] [--border-style <ST_Border>] [--border-color RRGGBB\|auto]` | Style one table cell |
| `docx set <file> <path> [--keep-next [BOOL]] [--keep-lines [BOOL]] [--widow-control [BOOL]]` | Keep a paragraph on the page of the next one, keep its lines on one page, or switch widow/orphan control (a bare flag means `true`); pages break accordingly |
| `docx table <file> <tbl_path> add-row\|del-row\|add-col\|del-col\|merge\|split` | Modify table structure or merge/split cell regions (`del-row <R> --track-changes` records the deletion as a revision) |
| `docx table <file> <tbl_path> set-widths [--width-mm <N>\|--width-pct <N>] [--col-widths-mm W1,W2,...]` | Set the width of a table and of its columns |
| `docx table <file> <tbl_path> row-props --row <R> [--cant-split [BOOL]] [--repeat-header [BOOL]]` | Keep a row on one page, or repeat it as a header row on each page |
| `docx image <file> insert <image> [--after <path>] [--width-mm <N>] [--alt <name>]` | Insert an inline image |
| `docx image <file> resize <target> [--index <N>] [--width-mm <N>] [--height-mm <N>]` | Resize an inline image (preserving aspect ratio when one dimension is given) |

### Review & sanitize

| Command | What it does |
| :--- | :--- |
| `docx compare <old> <new> -o <redline.docx> [--author <name>]` | Save `<new>` with its differences from `<old>` as tracked changes |
| `docx revisions <file> list\|accept <id>\|reject <id>\|accept-all\|reject-all` | List body revisions and accept or reject them by ID or all at once |
| `docx comments <file> list\|add\|reply\|resolve\|delete` | List comments, anchor a comment to a paragraph or character range, reply, resolve or reopen a comment, or delete it with its replies |
| `docx sanitize <file> -o <clean.docx> [--keep-properties] [--remove-thumbnail] [--keep-rsids] [--keep-hidden] [--remove-web-hidden] [--keep-comments] [--keep-revisions]` | Write a clean copy without document properties, comments, hidden text and `rsid`s, with tracked changes accepted |

`comments add` anchors the whole target paragraph by default. To select text within or across
runs, use zero-based character offsets with an inclusive `--start-char` and exclusive `--end-char`.
Use `--end-target <paragraph>` to end in another paragraph. `commentsExtended.xml` stores reply
links and resolution state, and a new comment also gets the `commentsIds.xml` and
`commentsExtensible.xml` entries current Word 365 writes. Use the IDs from `list` with
`reply <id> --text "..."`, `resolve <id>` (`--reopen` to reopen), or `delete <id>`.

`comments list --json` gives the range back as `anchor_path` and `start_char` for the start,
`end_path` (what `--end-target` wrote) and `end_char` for the end, the commented text as
`quoted_text`, and the Word 365 identifiers `para_id` and `durable_id`. Without `--json` each
line is `#id`, author, anchor path and text separated by tabs, followed when they apply by
`resolved`, `reply-to:#<id>` and `quote:"..."` (the commented text on one line, cut to 40 characters).

Body review covers insertions (`w:ins`), deletions (`w:del`), named move pairs (`w:moveFrom`
and `w:moveTo`, reviewed together), run, paragraph, table and section formatting (`*PrChange`),
and row insertions or deletions (`w:ins` or `w:del` inside `w:trPr`). `revisions list` marks
table grid changes (`w:tblGridChange`) as `grid~` and row-level table property exceptions
(`w:tblPrExChange`) as `row-tbl~`. By default, `sanitize`
accepts supported revisions across the body, headers, footers, footnotes and endnotes.

### Page layout, notes & rich content

| Command | What it does |
| :--- | :--- |
| `docx page-setup <file> [--paper a4\|letter\|legal] [--landscape\|--portrait] [--margin-*-mm <N>] [--different-first-page] [--page-num-start <N>] [--page-num-fmt ...]` | Configure section paper size, margins and page numbering |
| `docx header\|footer <file> --text <TEXT>\|--page-numbers plain-center\|page-of-total\|--clear\|--inherit [--slot default\|first\|even] [--section <N>]` | Set, clear or inherit section headers and footers |
| `docx notes <file> list\|add\|edit\|delete [--kind footnote\|endnote]` | Manage footnotes and endnotes |
| `docx watermark <file> get\|set <TEXT> [--font ...] [--color RRGGBB] [--horizontal] [--opaque]\|clear` | Inspect, set (preserving existing letterhead) or clear text watermarks |
| `docx sdt <file> list\|set <selector> (--checked\|--dropdown\|--date\|--text)` | List or fill content controls (`path`, `id:<N>` or `tag:<name>`) |
| `docx sdt <file> insert --kind checkbox\|dropdown\|combobox\|date\|plain-text\|rich-text [--after <path>\|--in <para_path> [--at-char <N>]] [--alias ...] [--tag ...] [--placeholder ...] [--option <display[=value]>...] [--date-format ...] [--lock unlocked\|content\|sdt\|both] [--checked\|--dropdown\|--date [--display-text]\|--text]` | Add a content control in a new paragraph after a block, or among the text of a paragraph (`--in`, before character `--at-char`), optionally with its first value; prints the control's path |
| `docx columns <file> --num <1..12> [--space-mm <N>] [--sep] [--widths-mm W1,W2,...]` | Configure single- or multi-column section layouts |
| `docx textbox <file> list\|set <target> --text <para>...` | List or update text boxes (synchronising DrawingML and VML branches) |
| `docx equation <file> list\|insert <path> --latex <expr> [--display]\|set <target> --latex <expr>` | List, insert or replace Office Math (OMML) equations from LaTeX |

### Mail merge, TOC & import / export

| Command | What it does |
| :--- | :--- |
| `docx fill <template> --data <vars.json> -o <out.docx>` | Replace `{{key}}` placeholders from a JSON object into one output file |
| `docx merge <template> --data <records.csv\|.json> --out-dir <dir> [--name-field <col>] [--date <ISO8601>] [--allow-missing] [--pdf\|--pdf-only] [--markup none\|simple\|all]` | Mail-merge one document per CSV (UTF-8 / Excel BOM) or JSON record, replacing `{{key}}` placeholders and Word `MERGEFIELD` fields across body, tables, headers and footers. `--pdf` also writes each record as a PDF beside its document, `--pdf-only` the PDFs alone; `--markup` is as in `docx export` |
| `docx toc insert <file> [--after <path>] [--min-level 1] [--max-level 3] [--no-hyperlinks] [-o <out.docx>]` | Add a table of contents (default: at the start of the body) listing the headings of those levels with the page each one is on; refused when the document already has one |
| `docx toc update <file> [-o <out.docx>]` | Rebuild an existing TOC field's entries and converged paginated page numbers |
| `docx export <file> -o <out.pdf> [--markup none\|simple\|all]` (alias: `export-pdf`) | Export paginated document to searchable PDF with embedded subset fonts, heading bookmarks and the document's title, author, subject and keywords. `--markup simple` adds a bar beside each paragraph with tracked changes; `all` also shows insertions and deletions (default `none`: as if every change was accepted) |
| `docx render <file> --out-dir <dir> [--pages 1,3-5] [--markup none\|simple\|all]` | Render pages as 96 dpi PNGs (`page-001.png`, ...), each as it prints |
| `docx import-md <file.md> -o <out.docx>` | Create a styled `.docx` from GitHub-flavored Markdown |
| `docx export-md <file> [-o <out.md>] [--revisions accepted\|original\|marked]` | Export clean GitHub-flavored Markdown |
| `docx export-rtf <file> [-o <out.rtf>]` | Export Word-compatible RTF (with CJK/Unicode escapes) |

The page view of the editor, `docx render` and `docx export` draw a table nested in a table cell
in its place between the cell's paragraphs, and each chart of a body paragraph as a summary card
below it: `Chart (column): Quarterly Sales`, its categories, and its first 6 series with their
first 8 values each. The chart is not plotted. PDF and PNG export use installed system fonts
with runtime fallback. If no font covers a character, export continues with the missing glyph
(`.notdef`). Both formats omit tables and images in headers and footers, and images in table cells.
See [docs/BENCHMARKS.md](docs/BENCHMARKS.md) for the reproducible Open XML SDK, OPC raw-copy and
LibreOffice cross-verification baseline.

### Servers

| Command | What it does |
| :--- | :--- |
| `docx mcp [--read-only] [--root <dir>] [--max-output-chars <N>]` | Run the MCP server on stdio |
| `docx serve [--host 127.0.0.1] [--port 0] [--read-only] [--root <dir>]` | Run the loopback HTTP API + Streamable HTTP `/mcp` |

Runtime failures exit `1`. With `--json`, command errors are printed to stdout as
`{"ok": false, "error": {"code": ..., "message": ...}}`.

## MCP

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

The MCP server exposes **46 tools** (17 read-only, 29 write) with `structuredContent` on every
successful result:

- **Read-only (17):** `docx_search`, `docx_outline`, `docx_get`, `docx_stats`, `docx_diff`, `docx_styles_list`,
  `docx_revisions_list`, `docx_comments_list`, `docx_notes_list`, `docx_fields_list`,
  `docx_sdt_list`, `docx_watermark_get`, `docx_textboxes_list`, `docx_equations_list`,
  `docx_charts_list`, `docx_export_md`, `docx_export_rtf`
- **Create / transform to new file (10):** `docx_new`, `docx_fill`, `docx_compare`, `docx_sanitize`,
  `docx_merge`, `docx_export_pdf`, `docx_render_pages`, `docx_import_md`, `docx_export_md_file`,
  `docx_export_rtf_file`
- **Edit document in place or `-o` copy (19):** `docx_set_paragraph`, `docx_insert_paragraph`,
  `docx_delete_block`, `docx_batch`, `docx_table_edit`, `docx_image_insert`,
  `docx_revisions_review`, `docx_comments_edit`, `docx_page_setup`, `docx_header_footer`,
  `docx_notes_edit`, `docx_toc_insert`, `docx_toc_update`, `docx_sdt_insert`, `docx_sdt_set`,
  `docx_watermark_set`, `docx_columns_set`, `docx_textbox_set`, `docx_equation_edit`

`docx_set_paragraph` and `docx_insert_paragraph` take `runs` in place of `text`; `docx_merge`
takes `pdf`, `pdf_only` and `markup`.

`--read-only` hides all 29 write tools and refuses calls to them. `--root <dir>` restricts every
input and output path inside that directory. `--max-output-chars <N>` truncates oversized responses
cleanly to valid JSON.

## HTTP API

`docx serve` binds to `127.0.0.1` by default and prints its address and a fresh random bearer token
on stderr. Authenticate every request with `Authorization: Bearer <token>`.

- **GET (17):** `/api/search?q=<query>`, `/api/outline`, `/api/stats`, `/api/get`, `/api/diff`, `/api/styles`,
  `/api/revisions`, `/api/comments`, `/api/notes`, `/api/fields`, `/api/sdt`, `/api/watermark`,
  `/api/textboxes`, `/api/equations`, `/api/charts`, `/api/export/md`, `/api/export/rtf`
- **POST (29 + `/mcp`):** `/api/new`, `/api/fill`, `/api/set`, `/api/insert`, `/api/delete`,
  `/api/batch`, `/api/table`, `/api/image`, `/api/compare`, `/api/revisions/review`,
  `/api/comments/edit`, `/api/notes/edit`, `/api/page-setup`, `/api/header-footer`,
  `/api/sanitize`, `/api/export/pdf`, `/api/render/png`, `/api/import/md`, `/api/export/md`,
  `/api/export/rtf`, `/api/merge`, `/api/toc/insert`, `/api/toc/update`, `/api/sdt`,
  `/api/sdt/insert`, `/api/watermark`, `/api/columns`, `/api/textbox`, `/api/equation`, and
  Streamable HTTP `POST /mcp`

Status codes: `401` missing/invalid bearer token; `403` write route under `--read-only` or path
outside `--root`; `404` missing file or target; `400` validation error (invalid path, unknown
`ST_Border` style, same input/output, protected or signed document without opt-in).

## Security & Privacy

- **100% local and offline:** `docx` never phones home, sends telemetry, uploads documents or
  contacts external APIs. Everything runs locally on your filesystem.
- **No persistent credentials or hidden caches:** `docx` stores no accounts, API keys or background
  databases. Saves are written atomically via a temporary file beside the destination and renamed
  into place; failed edits leave existing files untouched.
- **Document integrity guards:** Digitally signed documents are refused on write unless you pass
  `--strip-signatures`. Protected documents (`readOnly`, `comments`, `trackedChanges`, `forms`)
  enforce their locks unless you explicitly opt in with `--force-unprotect` (which removes
  document protection from the written output).
- **Agent containment:** Use `--root <dir>` and `--read-only` with `docx mcp` and `docx serve` to
  confine AI agents to a workspace directory and block mutations. `docx serve` binds to loopback
  with a per-process random bearer token printed only to stderr.
- **XML & archive hardening:** DTDs/external entities are rejected on open, ZIP bombs are refused
  while streaming, and mail-merge output filenames are sanitized to prevent directory traversal.

## License

MIT
