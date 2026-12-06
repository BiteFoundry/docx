# `@bitefoundry/docx`

**ISO/IEC 29500 (`.docx` / `.docm`) terminal document workspace & AI agent toolkit** — write and
edit documents in a WYSIWYG terminal editor, read tracked changes and comments in a contract, edit
paragraphs, tables and images, and fill `{{placeholders}}` (even when split across runs) without
disturbing formatting, bookmarks, revisions, fonts or macros. One engine
([`bitefoundry-docx`](https://github.com/BiteFoundry/bitefoundry-ooxml)) behind four interfaces:
CLI, TUI, HTTP API and MCP.

## Install

```sh
npm install -g @bitefoundry/docx
```

The npm package ships a prebuilt binary for Windows, macOS and Linux (x64 / arm64).

## Editor

`docx` opens a blank untitled document and `docx <file>` opens an existing one. On terminals that
draw pixels (Sixel, Kitty or iTerm2 graphics) the document appears as a WYSIWYG A4 page set in real
fonts; elsewhere, or with `--text-ui`, it opens in the text viewer. `F6` switches between the two
while the document is open.

| Key | Action |
| :--- | :--- |
| `Ctrl+S` / `Ctrl+Shift+S` | Save / save as |
| `Ctrl+Z` / `Ctrl+Y` | Undo / redo |
| `Ctrl+B` `Ctrl+I` `Ctrl+U` | Bold, italic, underline: off when all of the selection has it, else on |
| `Ctrl+Shift+X` / `Alt+S` | Strikethrough |
| `Ctrl+L` `Ctrl+E` `Ctrl+R` `Ctrl+J` | Align left, centre, right, justify: the paragraph, the table cell or every selected paragraph |
| `Ctrl+]` / `Ctrl+[`, `Ctrl+Shift+>` / `<`, `F4` / `F3` | Larger / smaller text |
| `Ctrl+=` / `Ctrl+Shift+=` (`Ctrl++`) | Subscript / superscript |
| `Ctrl+Space` | Clear the formatting of the selection |
| `F5` | Font picker listing the fonts installed on this machine |
| `Alt+K` | Text colour |
| `Alt+T` | Tables: insert a table, add or delete rows and columns |
| `Alt+I` | Insert an inline image |
| `Ctrl+C` `Ctrl+X` `Ctrl+V`, `Ctrl+A` | Copy, cut, paste; select the whole body (in a table, the cell) |
| `Shift+arrows`, `Ctrl+Shift+Home` / `End`, mouse drag | Select, across paragraphs too |
| `Ctrl+←` / `Ctrl+→`, `Ctrl+Shift+←` / `→` | Move / select by word |
| `Ctrl+Backspace` / `Ctrl+Delete` | Delete the word before / after the caret |
| `Ctrl+F` / `Ctrl+H` | Find / find and replace |
| `Alt+H` | Highlight: yellow, green, cyan, magenta, off |
| `Alt+.` / `Alt+,` | Superscript / subscript |
| `Alt+]` / `Alt+[` | Increase / decrease the paragraph's left indent |
| `Alt+L` | Line spacing: 1.0, 1.15, 1.5, 2.0 |
| `Ctrl+Shift+E` | Track Changes for every edit, on / off |
| `Ctrl+Shift+G` / `Alt+W` | Document statistics |
| `Alt+O` / `Alt+C` | Outline / Comments sidebar |
| `F2` / `Shift+Space` | Korean 2-beolsik Hangul input (`--ko` starts with it on) |
| `F6` | Switch to the text viewer and back |
| `F1` | Help |
| `Ctrl+Q` | Quit |

Track Changes is automatic and per paragraph: editing a paragraph that already carries tracked
changes records your edit as a tracked insertion and deletion under your name (`--author`, default:
OS user name). Other paragraphs are edited directly, unless `Ctrl+Shift+E` has turned Track Changes
on for every edit.

### Text viewer

Title bar with file name, `[signed]` and counts; Outline / Comments drawer on the left; the
document with inline insertions, deletions and comment markers in the middle.

| Key | Action |
| :--- | :--- |
| `j k` / `↑ ↓`, `PgUp` `PgDn`, `Home g` / `End G` | Scroll |
| `o` / `c` | Toggle the Outline / Comments drawer |
| `↑ ↓` + `Enter` (drawer open) | Jump to the heading or commented paragraph |
| `/` | Search (`Enter` jumps, `Esc` clears); `n` / `N` next / previous |
| `F6` | WYSIWYG canvas (pixel terminals) |
| `?` | Help |
| `q` / `Esc` | Quit |

Mouse: scroll with the wheel, click a drawer entry to jump, click a comment marker to open it.
Hotkeys also work while the Korean 2-beolsik input mode is on; Hangul typed after `/` is searched.

## Commands

| Command | What it does |
| :--- | :--- |
| `docx [file] [--text-ui] [--ko] [--author <name>]` / `docx open <file>` | Open the editor; `--ko` starts in Hangul input |
| `docx new [file] [--ko] [--no-open] [--json]` | Create a blank A4 document and open it; `--no-open` / `--json` only create the file |
| `docx set <file> <path> --text <text> [--font <name>] [--size <pt>] [--color RRGGBB] [--bold] [--italic] [--underline] [--highlight <color>] [--vert-align baseline\|superscript\|subscript] [--space-before-pt <pt>] [--space-after-pt <pt>] [--line-spacing <mult>] [--indent-left-pt <pt>] [--track-changes]` | Replace one paragraph's text and style |
| `docx table <file> insert [--after <path>] --rows <R> --cols <C>` | Insert an empty table |
| `docx table <file> <tbl_path> add-row [--at <R>] [--cells '["A","B"]']` | Add a row (default: at the end), optionally with cell texts |
| `docx table <file> <tbl_path> del-row <R>` | Delete row `R` |
| `docx table <file> <tbl_path> add-col [--at <C>]` | Add a column (default: at the end) |
| `docx table <file> <tbl_path> del-col <C>` | Delete column `C` |
| `docx image <file> insert <image> [--after <path>] [--width-mm <N>] [--alt <name>]` | Insert an image as an inline picture |
| `docx outline <file> [--json]` | Headings and paragraph, table, revision and comment counts |
| `docx stats <file> [--json]` | Paragraph, word, character (with / without spaces), Hangul and table counts |
| `docx get <file> [path] [--text\|--json]` | Read the body or one element (default `/body`) |
| `docx revisions <file> list [--json]` | Tracked insertions and deletions with author, date and path |
| `docx comments <file> list [--json]` | Comments with author, date and anchored paragraph |
| `docx fill <template> --data <vars.json> -o <out> [--json]` | Replace `{{key}}` placeholders and save a new document |
| `docx mcp [--read-only] [--root <dir>]` | MCP server on stdio |
| `docx serve [--host 127.0.0.1] [--port 0] [--read-only] [--root <dir>]` | HTTP API + `/mcp` |

Paths are 1-based: `/body`, `/body/p[2]`, `/body/tbl[1]`, `/body/tbl[1]/tr[1]/tc[2]`,
`/body/tbl[1]/tr[1]/tc[2]/p[1]` (nested tables repeat `tbl/tr/tc`). Every path printed by
`outline`, `revisions`, `comments`, `fill`, `table` and `image` can be passed back to `get`. Row
and column numbers are 1-based too.

`set`, `table` and `image` save in place, or to another file with `-o <out.docx>`; all three also
take `--author <name>`, `--strip-signatures` and `--json`. A digitally signed document is refused
unless `--strip-signatures` removes its signatures. `table` refuses tables with merged cells.
`--width-mm` sets the picture width (up to 500) and the height keeps the aspect ratio.

`set` formatting: `--highlight` takes a Word highlight name (`yellow`, `green`, `cyan`, `magenta`,
...); `--space-before-pt` / `--space-after-pt` take 0 to 1584 pt; `--line-spacing` is a multiple of
single spacing from 0.5 to 10 (`1.5`); `--indent-left-pt` takes -720 to 720 pt (negative values as
`--indent-left-pt=-18`). `--track-changes` records the edit as a tracked change even when the
paragraph has none yet.

```console
$ docx get contract.docx /body/p[2]
지급 기한은 15일 이내입니다.

$ docx table contract.docx insert --after /body/p[2] --rows 2 --cols 3
Updated contract.docx (/body/tbl[2])
$ docx table contract.docx /body/tbl[2] add-row --cells '["품목","수량","단가"]'
$ docx image contract.docx insert logo.png --width-mm 80

$ cat vars.json
{ "회사명": "바이트파운드리", "대표자": "홍길동" }
$ docx fill contract.docx --data vars.json -o out.docx
filled 2 placeholder(s)  (saved out.docx)
```

`fill` never overwrites the template (`-o` must be a different file) and writes nothing when a
placeholder crosses a tracked change, field, hyperlink or similar boundary. Digitally signed
documents are refused. `--data` is a JSON object whose values are strings.

Every failure exits `1`. With `--json`, errors are printed to stdout as
`{"ok": false, "error": {"code": ..., "message": ...}}`.

## MCP

```json
{
  "mcpServers": {
    "docx": { "command": "docx", "args": ["mcp", "--root", "/path/to/documents"] }
  }
}
```

| Tool | Arguments |
| :--- | :--- |
| `docx_outline` | `path` |
| `docx_get` | `path`, `target` (default `"/body"`) |
| `docx_revisions_list` | `path` |
| `docx_comments_list` | `path` |
| `docx_stats` | `path` |
| `docx_fill` | `path`, `output_path`, `vars` (object of strings) |
| `docx_new` | `output_path` |
| `docx_set_paragraph` | `path`, `target`, `text`, optional `font`, `size_pt`, `color`, `bold`, `italic`, `underline`, `highlight`, `vert_align`, `space_before_pt`, `space_after_pt`, `line_spacing`, `indent_left_pt`, `track_changes`, `author`, `strip_signatures`, `output_path` |
| `docx_table_edit` | `path`, `action` (`insert_table`, `add_row`, `delete_row`, `add_col`, `delete_col`), optional `target` (the table; every action except `insert_table`), `after`, `rows`, `cols` (`insert_table`), `at` (1-based row or column), `cells` (`add_row`), `author`, `strip_signatures`, `output_path` |
| `docx_image_insert` | `path`, `image_path`, optional `after`, `width_mm`, `alt_name`, `author`, `strip_signatures`, `output_path` |

The last five tools write; `--read-only` hides them and refuses calls to them. With `--root`, every
`path`, `image_path` and `output_path` is resolved inside that directory; paths that escape it are
refused.

## HTTP API

`docx serve` binds to loopback and prints its address and bearer token on stderr. Send the token as
`Authorization: Bearer <token>`.

| Route | Input |
| :--- | :--- |
| `GET /api/outline` | `?path=` |
| `GET /api/stats` | `?path=` |
| `GET /api/get` | `?path=&target=` (default `/body`) |
| `GET /api/revisions` | `?path=` |
| `GET /api/comments` | `?path=` |
| `POST /api/fill` | JSON `{ "path", "output_path", "vars" }` |
| `POST /api/new` | JSON `{ "output_path" }` |
| `POST /api/set` | JSON `{ "path", "target", "text", ... }` — same fields as `docx_set_paragraph` |
| `POST /api/table` | JSON `{ "path", "action", ... }` — same fields as `docx_table_edit` |
| `POST /api/image` | JSON `{ "path", "image_path", ... }` — same fields as `docx_image_insert` |
| `POST /mcp` | Streamable HTTP MCP, same tools as `docx mcp` |

Status codes: `403` for a `POST /api/*` route with `--read-only` or any path outside `--root`;
`404` for a missing document, image file or target; `400` for anything else the request got wrong
(bad path syntax, bad action or arguments, a file that is not an image, a table with merged cells,
same input and output for `fill`, a placeholder crossing a boundary, signed document, malformed
body).

## License

MIT
