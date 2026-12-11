# F4 document fidelity pilot

This pilot measures the review, letterhead and pagination paths present at `4ae5c55`. It runs the shipped `docx` CLI against three generated ISO/IEC 29500 documents. Each document starts every run from its committed SHA-256.

| Fixture | Coverage | Independent edits |
| --- | --- | --- |
| `fixture_01_review_comments.docx` | Two bookmarks, range and point comments, a reply, resolved state, seven tracked revisions including a deleted row | Set a paragraph, add a comment, accept one insertion |
| `fixture_02_letterhead_table_cjk_emoji.docx` | Header and body each use `rId1` for a distinct inline PNG. A specification table places Korean and ASCII near U+E123, U+E000 and 🔴. | Append a row |
| `fixture_03_flow_toc_multipage.docx` | Cached TOC, two heading levels, 64 log entries with three line-spacing rules, keep and widow settings, repeatable header row | Update the TOC |

BiteFoundry contributors authored all three fixtures under the repository's MIT license. The builder draws both MIT-licensed PNGs. The manifest records individual document and asset hashes, provenance and expected anchors. [Fixture manifest](../tests/fixtures/fidelity/MANIFEST.json)

## What the measurements mean

1. **Schema.** Open XML SDK 3.5.1 validates each source for Microsoft 365 with an unlimited error count. The source must have zero errors. Each edit starts from a new copy. Any new `part|id|path` error identity fails the run.
2. **Package and reopen.** For each edit the harness compares the union of ZIP member names, CRC32, compression methods and compressed bytes outside that edit's expected write set. The source XML uses DEFLATE blocks that expose recompression even when the XML stays identical. LibreOffice then saves the original and each edit to separate DOCX files. The CLI opens the timed outputs and checks the expected paragraph text and bookmark names against the LibreOffice-only control.
3. **PDF and PNG.** The CLI exports PDF and renders native PNGs. LibreOffice exports a reference PDF. Poppler rasterizes both at 96 DPI and extracts UTF-8 text. The CLI PDF must contain the manifest's text anchors, including `NEIGHBOR_CELL_OK` and `검토 완료`. Normalized word-multiset Dice similarity must reach 0.80. The pilot reports page counts, the signed delta (CLI minus LibreOffice), unmatched pages and global luminance SSIM per matched page. SSIM pairs pages by index and pads smaller images with white at the bottom and right. Pagination and SSIM are observations for later waves.

Times are elapsed milliseconds. PDF export starts one process for the cold observation and three more for the warm median. DOCX reopen records the first conversion and one warm conversion. Every LibreOffice invocation gets a new profile and output directory. “Warm” refers to the system's file and font caches.

## Run locally

From the repository root, with Node, Poppler and the pinned Rust toolchain on `PATH`, run the following in PowerShell. `--check` rebuilds the expected bytes in memory and checks the committed files and manifest. Omit it when intentionally regenerating the corpus.

```powershell
node scripts/fidelity/build-fixtures.mjs --check
cargo build --locked --bin docx
cargo test --locked --test v0110_fidelity_pilot
node scripts/fidelity/verify-fidelity.mjs --docx target/debug/docx.exe --local-smoke --out-dir target/fidelity-local --out-json target/fidelity-local/report.json --out-md target/fidelity-local/report.md
```

To include schema and reference-renderer results on Windows, put the .NET 8 SDK and LibreOffice's `program` directory on `PATH`. Place the Python interpreter with Pillow ahead of LibreOffice's bundled Python for SSIM. Build the validator before running the same harness command. It discovers the DLL at the path produced below.

```powershell
dotnet build scripts/fidelity/openxml-validator -c Release --artifacts-path target/validator
```

The local smoke report labels unavailable comparisons `skipped`. Poppler, manifest verification, CLI rendering, OPC identity and the CLI PDF text checks run in smoke mode as well.

## CI environment

The workflow builds the locked release binary on `ubuntu-24.04` and executes the harness in `ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391`. Its APT source is the signed Ubuntu archive snapshot at `20261210T000000Z`. It uses `C.UTF-8`, Liberation, Carlito, Caladea and Noto CJK. It omits Noto Color Emoji to exercise missing-glyph handling. Both neighboring cells must remain extractable when a symbol has no mapped glyph. [Fidelity workflow](../.github/workflows/fidelity-baseline.yml)

In the pinned font set, OpenSymbol covers U+E123. The workflow checks that no installed face covers U+E000 or U+1F534 before starting the harness. The workflow file includes the full Docker invocation and package installation command.

```sh
cargo build --locked --release
# In the pinned container, from the mounted repository root
dotnet build scripts/fidelity/openxml-validator -c Release --artifacts-path target/validator
node scripts/fidelity/verify-fidelity.mjs --docx target/release/docx \
  --validator-dll target/validator/bin/OpenXmlValidatorTool/release/OpenXmlValidatorTool.dll \
  --out-dir target/fidelity
```

The `fidelity-pilot` artifact contains JSON and Markdown, rasterized and native page PNGs, and installed package versions. JSON includes resolved faces, font file paths and hashes, per-edit schema differences and OPC members, control and edit reopen timings, PDF export timings and per-page comparisons.

## Windows smoke baseline

Windows x64 build 26300 ran the debug CLI with LibreOffice 26.8.3.1, Poppler 25.07.0 and .NET SDK 8.0.428. All three gates ran. The SDK and `officecli validate` each found zero errors in all three sources. The five edits introduced zero schema errors, the raw-copy checks passed, and every reopened document retained its expected anchors.

| Fixture | Pages (CLI / LO) | Text Dice | Luminance SSIM by page | PDF warm median, ms (CLI / LO) |
| --- | --- | ---: | --- | --- |
| Review | 1 / 1 | 0.919 | 0.318 | 107 / 10,858 |
| Letterhead | 1 / 1 | 0.933 | 0.252 | 107 / 12,011 |
| Flow | 3 / 3 | 1.000 | 0.057, 0.066, 0.115 | 145 / 9,351 |

## Local replay of the pinned Ubuntu environment

The amd64 image ran under rootless Podman on WSL2 with the snapshot above, LibreOffice 24.2.7.2, Poppler 24.02.0 and .NET SDK 8.0.134. The local replay compiled the release binary inside the container. All three source schemas were clean. The five edits introduced zero validator errors and preserved 5, 3, 5, 8 and 3 untouched members respectively. All eight LibreOffice reopen checks passed.

| Fixture | Pages (CLI / LO) | Text Dice | Luminance SSIM by page | PDF warm median, ms (CLI / LO) |
| --- | --- | ---: | --- | --- |
| Review | 1 / 1 | 0.919 | 0.330 | 15 / 825 |
| Letterhead | 1 / 1 | 0.897 | 0.262 | 28 / 809 |
| Flow | 3 / 3 | 1.000 | 0.130, 0.155, 0.164 | 25 / 810 |

Both neighboring cells extracted from the letterhead PDF. The reference raster shows the blue header logo and “Foundry Instruments” above the table. The CLI raster omits that header and shows the orange body mark. This is a visible pre-F2 difference despite equal page counts.

## First hosted Ubuntu run

- **Run:** [GitHub Actions `#48806143255`](https://github.com/BiteFoundry/docx/actions/runs/48806143255) (`2026-12-11`, `ubuntu-24.04` runner + pinned `ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391`, total job wall time `5m27s`).
- **Source commit:** `af691f398852c0262e44b4a4f0a0ecf72c0a3654` (`docx 0.10.1` binary containing `4ae5c55`).
- **Artifact:** `fidelity-pilot` (`report.json`, `report.md`, `packages.tsv`, native & rasterized page PNGs).
- **Schema & package gates:** `0` OpenXmlValidator 3.5.1 errors across all 3 source fixtures and all 5 independent edits; `5 / 3 / 5 / 8 / 3` untouched OPC parts verified byte-identical; all 8 LibreOffice 24.2.7.2 reopen checks passed (`794–806 ms`).
- **Missing-glyph & font observations:** `U+E000` and `🔴` (`U+1F534`) were verified absent from `fc-list` before the run, yet `NEIGHBOR_CELL_OK` and `검토 완료` extracted cleanly from the `docx` PDF. In this pinned Linux font set, `Calibri` resolved to `Carlito` while `Malgun Gothic` (currently the CLI default font) fell back via `fontconfig` to `Liberation Mono`, producing a `5` vs `3` (`+2`) page delta on `fixture_03_flow_toc_multipage` — directly quantifying the top pre-F2 layout gap.

| Fixture | Schema errors (src / edits) | LO reopen | Pages (CLI / LO / Δ) | Unmatched pages | Text Dice | Luminance SSIM by page | PDF cold / warm median, ms (CLI · LO) |
| --- | --- | --- | --- | --- | ---: | --- | --- |
| `fixture_01_review_comments` | `0` / `0, 0, 0` | passed | `1 / 1 / 0` | — | `0.919` | `0.307` | `7 / 7` · `793 / 763` |
| `fixture_02_letterhead_table_cjk_emoji` | `0` / `0` | passed | `1 / 1 / 0` | — | `0.897` | `0.241` | `22 / 22` · `799 / 785` |
| `fixture_03_flow_toc_multipage` | `0` / `0` | passed | `5 / 3 / +2` | `docx-4.png, docx-5.png` | `1.000` | `0.079, 0.066, 0.061` | `25 / 25` · `797 / 785` |

## Post-F2 hosted Ubuntu run (`v0.11.2`)

- **Wave 1 intermediate run (F2.1 typography/print-mode + F2.2 per-page header/footer clearance & story images):** [GitHub Actions `#48829417521`](https://github.com/BiteFoundry/docx/actions/runs/48829417521) (`a932fe10a824a99cf0c02aaa43d4391aa483a33e`, wall time `22m19s`) — closed the `fixture_03` page delta from `+2` (`5 / 3`) to `0` (`3 / 3`) and lifted `fixture_03` luminance SSIM from `0.079, 0.066, 0.061` to `0.158, 0.166, 0.233`.
- **Full Wave F2 run (F2.1 + F2.2 + F2.3a cell inline images + F2.3b ordered header/footer tables):** [GitHub Actions `#48834377792`](https://github.com/BiteFoundry/docx/actions/runs/48834377792) (`2026-12-11`, `7feac638b95334416ed3c9bf83b089fb58def35e`, `ubuntu-24.04` runner + pinned `ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391`, wall time `23m44s`).
- **Schema & package gates:** `0` OpenXmlValidator 3.5.1 errors across all 3 source fixtures and all 5 independent edits; `5 / 3 / 5 / 8 / 3` untouched OPC parts verified byte-identical; all 8 LibreOffice 24.2.7.2 reopen checks passed (`909–1,021 ms`).
- **Visual & layout improvements vs pre-F2 (`#48806143255`):**
  - `fixture_01_review_comments`: page parity maintained (`1 / 1 / 0`), luminance SSIM `0.307` → `0.330` (`+0.023`).
  - `fixture_02_letterhead_table_cjk_emoji`: header letterhead table (`word/header1.xml`) now renders both the part-local blue `rId1` logo (`word/media/logo.png`) and `"Foundry Instruments"` above the body while keeping the body's orange `rId1` mark (`word/media/mark.png`) distinct; Text Dice `0.897` → `0.968` (`+0.071`), luminance SSIM `0.241` → `0.284` (`+0.043`); neighboring cells `NEIGHBOR_CELL_OK` and `검토 완료` continue to extract cleanly despite absent `U+E000` / `🔴` glyphs.
  - `fixture_03_flow_toc_multipage`: proportional font resolution (`Carlito` / `Liberation Sans` instead of `Liberation Mono`) and `atLeast` line-height flooring eliminated the `+2` page overflow (`5 / 3` → `3 / 3 / 0`, `0` unmatched pages), increased luminance SSIM 2.0×–3.8× (`0.079, 0.066, 0.061` → `0.158, 0.166, 0.233`), and reduced warm PDF median from `25 ms` to `19 ms`.

| Fixture | Schema errors (src / edits) | LO reopen | Pages (CLI / LO / Δ) | Unmatched pages | Text Dice (pre → post) | Luminance SSIM by page (pre → post) | PDF cold / warm median, ms (CLI · LO) |
| --- | --- | --- | --- | --- | ---: | --- | --- |
| `fixture_01_review_comments` | `0` / `0, 0, 0` | passed | `1 / 1 / 0` | — | `0.919` → `0.919` | `0.307` → `0.330` | `9 / 9` · `920 / 1266` |
| `fixture_02_letterhead_table_cjk_emoji` | `0` / `0` | passed | `1 / 1 / 0` | — | `0.897` → `0.968` | `0.241` → `0.284` | `26 / 27` · `1014 / 938` |
| `fixture_03_flow_toc_multipage` | `0` / `0` | passed | `3 / 3 / 0` | — | `1.000` → `1.000` | `0.079, 0.066, 0.061` → `0.158, 0.166, 0.233` | `19 / 19` · `933 / 940` |

## Post-Phase-4 hosted Ubuntu run (`v0.12.0`)

- **Run:** [GitHub Actions `#48866808115`](https://github.com/BiteFoundry/docx/actions/runs/48866808115) (`2026-12-11`, `4f04f7e52a5fb70d1d0e5dee0f061054949fbca7`, `bitefoundry-docx v0.9.0`, `ubuntu-24.04` runner + pinned `ubuntu@sha256:168a88cc61bdd95c8f871e3903d4e0a525e340c2b28a70dadd6d1503ecc7c391`, wall time `6m33s`).
- **Expanded Phase 4 edit matrix (9 independent edits across 3 fixtures):**
  - `fixture_01_review_comments` (7 edits): `set` (`5/0`), `comment` creating `word/commentsIds.xml` + `word/commentsExtensible.xml` + rels/overrides (`1/0`), `accept` (`5/0`), `set-ppr-tracked` (`w:pPrChange`, `5/0`), `set-rpr-tracked` (`w:rPrChange`, `5/0`), `del-row-tracked` (`<w:trPr><w:del/>`, `5/0`), `del-tbl-tracked` (whole-table `<w:trPr><w:del/>`, `5/0`).
  - `fixture_02_letterhead_table_cjk_emoji` (`row`, `8/0`) and `fixture_03_flow_toc_multipage` (`toc`, `3/0`).
- **Schema & package gates:** `0` OpenXmlValidator 3.5.1 (`Microsoft365`) errors across all 3 source fixtures and all 9 edits (including new `w16cid`, `w16cex`, `pPrChange`, `rPrChange`, and `trPr/del` outputs); every untouched OPC part verified byte-identical; all 12 LibreOffice 24.2.7.2 reopen checks passed (`1,069–1,118 ms`).
- **Accepted-view (`NoMarkup`) observation on `fixture_01_review_comments`:** `docx export` now omits pending-deleted table rows (`Old rate`, `Retired`) in default `NoMarkup` mode, increasing luminance SSIM (`0.330` → `0.345`) while Text Dice against LibreOffice's default All-Markup PDF shifts from `0.919` to `0.824` (expected because LibreOffice prints unaccepted redlines including `Draft`, `Dispatch`, `Old rate`, and `Retired` by default).

| Fixture | Schema errors (src / edits) | LO reopen | Pages (CLI / LO / Δ) | Unmatched pages | Text Dice | Luminance SSIM by page | PDF cold / warm median, ms (CLI · LO) |
| --- | --- | --- | --- | --- | ---: | --- | --- |
| `fixture_01_review_comments` | `0` / `0×7` | passed (8/8) | `1 / 1 / 0` | — | `0.824` | `0.345` | `10 / 10` · `1089 / 1083` |
| `fixture_02_letterhead_table_cjk_emoji` | `0` / `0` | passed (2/2) | `1 / 1 / 0` | — | `0.968` | `0.284` | `28 / 28` · `1074 / 1101` |
| `fixture_03_flow_toc_multipage` | `0` / `0` | passed (2/2) | `3 / 3 / 0` | — | `1.000` | `0.158, 0.166, 0.233` | `23 / 22` · `1100 / 1102` |
