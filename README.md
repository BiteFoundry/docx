# `@bitefoundry/docx`

**ISO/IEC 29500 (`.docx` / `.docm`) terminal document workspace & AI agent toolkit** — read tracked
changes and comments in a contract, and fill `{{placeholders}}` (even when split across runs) into a
new file without disturbing formatting, bookmarks, revisions, fonts or macros. One engine
([`bitefoundry-docx`](https://github.com/BiteFoundry/bitefoundry-ooxml)) behind four interfaces:
CLI, TUI, HTTP API and MCP.

## Install

```sh
npm install -g @bitefoundry/docx
```

The npm package ships a prebuilt binary for Windows, macOS and Linux (x64 / arm64).

## Commands

| Command | What it does |
| :--- | :--- |
| `docx <file>` / `docx open <file>` | Interactive viewer |
| `docx outline <file> [--json]` | Headings and paragraph, table, revision and comment counts |
| `docx get <file> [path] [--text\|--json]` | Read the body or one element (default `/body`) |
| `docx revisions <file> list [--json]` | Tracked insertions and deletions with author, date and path |
| `docx comments <file> list [--json]` | Comments with author, date and anchored paragraph |
| `docx fill <template> --data <vars.json> -o <out> [--json]` | Replace `{{key}}` placeholders and save a new document |
| `docx mcp [--read-only] [--root <dir>]` | MCP server on stdio |
| `docx serve [--host 127.0.0.1] [--port 0] [--read-only] [--root <dir>]` | HTTP API + `/mcp` |

Paths are 1-based: `/body`, `/body/p[2]`, `/body/tbl[1]`, `/body/tbl[1]/tr[1]/tc[2]`,
`/body/tbl[1]/tr[1]/tc[2]/p[1]` (nested tables repeat `tbl/tr/tc`). Every path printed by
`outline`, `revisions`, `comments` and `fill` can be passed back to `get`.

```console
$ docx get contract.docx /body/p[2]
지급 기한은 15일 이내입니다.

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

## TUI

Title bar with file name, `[signed]` and counts; Outline / Comments drawer on the left; the
document with inline insertions, deletions and comment markers in the middle.

| Key | Action |
| :--- | :--- |
| `j k` / `↑ ↓`, `PgUp` `PgDn`, `Home g` / `End G` | Scroll |
| `o` / `c` | Toggle the Outline / Comments drawer |
| `↑ ↓` + `Enter` (drawer open) | Jump to the heading or commented paragraph |
| `/` | Search (`Enter` jumps, `Esc` clears); `n` / `N` next / previous |
| `p` | Real-font A4 page preview (Sixel / Kitty / iTerm2 / Halfblock); `f` or `←` / `→` switches Sans / Serif / Mono, `+` / `-` / `0` zooms |
| `?` | Help |
| `q` / `Esc` | Quit |

Mouse: scroll with the wheel, click a drawer entry to jump, click a comment marker to open it.
Hotkeys also work while the Korean 2-beolsik input mode is on; Hangul typed after `/` is searched.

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
| `docx_fill` | `path`, `output_path`, `vars` (object of strings) — not offered with `--read-only` |

With `--root`, every `path` / `output_path` is resolved inside that directory; paths that escape it
are refused.

## HTTP API

`docx serve` binds to loopback and prints its address and bearer token on stderr. Send the token as
`Authorization: Bearer <token>`.

| Route | Input |
| :--- | :--- |
| `GET /api/outline` | `?path=` |
| `GET /api/get` | `?path=&target=` (default `/body`) |
| `GET /api/revisions` | `?path=` |
| `GET /api/comments` | `?path=` |
| `POST /api/fill` | JSON `{ "path", "output_path", "vars" }` |
| `POST /mcp` | Streamable HTTP MCP, same tools as `docx mcp` |

Status codes: `403` for `/api/fill` with `--read-only` or a path outside `--root`; `404` for a
missing document or target; `400` for anything else the request got wrong (bad path syntax, same
input and output, a placeholder crossing a boundary, signed document, malformed body).

## License

MIT
