import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import { basename, dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';

const { values: flags } = parseArgs({ options: {
  ...Object.fromEntries(['docx','out-dir','out-md','out-json','validator-dll'].map(key => [key, { type: 'string' }])),
  'local-smoke': { type: 'boolean' },
} });
const here = fileURLToPath(new URL('.', import.meta.url)), corpus = resolve(here, '../../tests/fixtures/fidelity');
const out = resolve(flags['out-dir'] ?? 'target/fidelity'), docx = resolve(flags.docx ?? 'target/release/docx');
const dll = flags['validator-dll'] ?? 'target/validator/bin/OpenXmlValidatorTool/release/OpenXmlValidatorTool.dll';
const office = process.platform === 'win32' ? 'soffice.com' : 'soffice';
const python = process.platform === 'win32' ? 'python' : 'python3';
function run(bin, args, { probe = false, version = false } = {}) {
  const r = spawnSync(bin, args, { encoding: 'utf8', windowsHide: true, maxBuffer: 32 * 1024 * 1024 });
  if (probe && r.error?.code === 'ENOENT') return null;
  if (r.error || r.status !== 0) throw Error(`${bin} ${args.join(' ')}: ${r.error ?? r.stderr}`);
  return (version ? r.stdout.trim() || r.stderr : r.stdout).trim();
}
const version = (bin, arg = '--version', probe = false) => run(bin, [arg], { version: true, probe })?.split(/\r?\n/)[0] ?? null;
const hash = data => createHash('sha256').update(data).digest('hex');
const env = { os: [os.platform(), os.release(), os.arch()].join(' '), docx: version(docx), soffice: version(office, '--version', true),
  pdftotext: version('pdftotext','-v'), pdftoppm: version('pdftoppm','-v'), dotnet: version('dotnet','--version', true),
  openXmlSdk: '3.5.1', locale: process.env.LC_ALL || process.env.LANG || Intl.DateTimeFormat().resolvedOptions().locale,
  dpi: 96, emojiPolicy: 'Pinned Linux omits Noto Color Emoji. A missing glyph may render as .notdef; both neighboring cells must extract.' };
const fonts = run('fc-list', ['-f','%{family}\\n'], { probe: true });
if (fonts && run('fc-match', ['-V'], { probe: true }) !== null) {
  env.fonts = { families: [...new Set(fonts.split(/\r?\n/))].sort(), matches: {} };
  for (const name of ['Calibri','Carlito','Liberation Sans','Malgun Gothic','Noto Sans CJK KR','DejaVu Sans']) {
    const [face, path] = run('fc-match', ['-f','%{family}|%{file}',name]).split('|');
    env.fonts.matches[name] = { face, path, sha256: hash(readFileSync(path)) };
  }
}
const validate = env.dotnet && existsSync(dll) ? path => JSON.parse(run('dotnet', [dll, path])) : null;
assert(validate || (flags['local-smoke'] && !flags['validator-dll']), 'A built --validator-dll and dotnet are required');
assert(env.soffice || flags['local-smoke'], 'LibreOffice is required');
const skipped = 'skipped';
const pillow = env.soffice && run(python, ['-c', "from importlib.util import find_spec; print(bool(find_spec('PIL')))"], { probe: true }) === 'True';
assert(!env.soffice || pillow || flags['local-smoke'], 'Python with Pillow is required for the pinned comparison');
const schemaKey = e => [e.part, e.id, e.path].join('|');
const norm = s => s.normalize('NFKC').replace(/\s+/gu,' ').trim();

// These pilot ZIP32 packages have an uncommented end record. Central sizes work with data descriptors.
function rawParts(path) {
  const b = readFileSync(path), end = b.length - 22, parts = new Map();
  assert.equal(b.readUInt32LE(end), 0x06054b50);
  let i = b.readUInt32LE(end+16);
  for (let n = b.readUInt16LE(end+10); n > 0; n--) {
    assert.equal(b.readUInt32LE(i), 0x02014b50);
    const nameEnd = i + 46 + b.readUInt16LE(i+28), local = b.readUInt32LE(i+42);
    assert.equal(b.readUInt32LE(local), 0x04034b50);
    assert.equal(b.readUInt16LE(local+8), b.readUInt16LE(i+10));
    if (!(b.readUInt16LE(local+6) & 8)) assert.equal(b.readUInt32LE(local+14), b.readUInt32LE(i+16));
    const start = local + 30 + b.readUInt16LE(local+26) + b.readUInt16LE(local+28);
    parts.set(b.toString('utf8', i+46, nameEnd), { crc: b.readUInt32LE(i+16), method: b.readUInt16LE(i+10),
      payload: b.subarray(start, start+b.readUInt32LE(i+20)) });
    i = nameEnd + b.readUInt16LE(i+30) + b.readUInt16LE(i+32);
  }
  return parts;
}
function rawDiff(before, after, allowed) {
  const a = rawParts(before), b = rawParts(after), checked = [];
  assert.notEqual(a.get('word/document.xml').crc, b.get('word/document.xml').crc, 'Edit left the body unchanged');
  for (const name of new Set([...a.keys(), ...b.keys()])) {
    if (allowed.includes(name)) continue;
    assert(a.has(name) && b.has(name), `OPC part set changed: ${name}`);
    assert.deepEqual(b.get(name), a.get(name), `CRC, method or compressed payload changed: ${name}`);
    checked.push(name);
  }
  return checked.sort();
}
const matrix = [
  [['set', ['set', '@', '/body/p[1]', '--text', 'Updated review record']],
   ['comment', ['comments', '@', 'add', '/body/p[1]', '--text', 'Check the record.', '--author', 'Pilot'], 'word/comments.xml', 'word/commentsExtended.xml',
    'word/commentsIds.xml', 'word/commentsExtensible.xml', 'word/_rels/document.xml.rels', '[Content_Types].xml'],
   ['accept', ['revisions', '@', 'accept', '4']],
   ['set-ppr-tracked', ['set', '@', '/body/p[1]', '--align', 'right', '--track-changes']],
   ['set-rpr-tracked', ['set', '@', '/body/p[1]', '--text', 'Review record', '--bold', '--track-changes']],
   // Row 1: row 2 of the fixture is already a tracked deletion.
   ['del-row-tracked', ['table', '@', '/body/tbl[1]', 'del-row', '1', '--track-changes']],
   ['del-tbl-tracked', ['delete', '@', '/body/tbl[1]', '--track-changes']]],
  [['row', ['table', '@', '/body/tbl[1]', 'add-row', '--cells', '["Gauge","Verified"]']]],
  [['toc', ['toc', 'update', '@'], 'word/styles.xml']],
];
function timed(action) {
  const start = performance.now(), result = action();
  return { ms: Math.round(performance.now()-start), result };
}
function measure(action) {
  const cold = timed(action), warm = Array.from({ length: 3 }, () => timed(action));
  return { coldMs: cold.ms, medianMs: warm.map(t => t.ms).sort((a,b) => a-b)[1], output: warm[2].result };
}
function convert(path, format, tmp) {
  const dir = mkdtempSync(join(tmp,'convert-')), profile = pathToFileURL(join(dir,'profile')).href;
  run(office, ['--headless', `-env:UserInstallation=${profile}`, '--convert-to',format,'--outdir',dir,path]);
  const output = join(dir, basename(path,'.docx') + '.' + format);
  assert(existsSync(output), `LibreOffice produced no ${format} for ${path}`);
  return output;
}
function reopen(path, anchors, tmp) {
  const cold = timed(() => convert(path,'docx',tmp)), warm = timed(() => convert(path,'docx',tmp));
  run(docx, ['outline',warm.result,'--json']);
  const { blocks } = JSON.parse(run(docx, ['get',warm.result,'--json']));
  const paragraphs = blocks.filter(b => b.kind === 'paragraph');
  const found = anchors.paragraphs.filter(s => paragraphs.some(p => norm(p.text) === norm(s)));
  const bookmarks = (anchors.bookmarks ?? []).filter(s => paragraphs.some(p => p.bookmark_names.includes(s)));
  return { coldMs: cold.ms, warmMs: warm.ms, anchors: { paragraphs: found, bookmarks } };
}
function similarity(left, right) {
  const a = norm(left).split(' '), b = norm(right).split(' '), counts = new Map();
  for (const word of a) counts.set(word,(counts.get(word) ?? 0)+1);
  let matches = 0;
  for (const word of b) if (counts.get(word) > 0) { matches++; counts.set(word,counts.get(word)-1); }
  return 2 * matches / (a.length + b.length);
}
const ssim = `from PIL import Image,ImageChops,ImageStat
import sys
a,b=[Image.open(p).convert('L') for p in sys.argv[1:]]
size=(max(a.width,b.width),max(a.height,b.height))
def pad(im):
    out=Image.new('L',size,255); out.paste(im); return out
a,b=pad(a),pad(b)
x,y=ImageStat.Stat(a),ImageStat.Stat(b)
u,v=x.mean[0],y.mean[0]
variance=x.var[0]+y.var[0]
twocov=variance+(u-v)**2-ImageStat.Stat(ImageChops.difference(a,b)).rms[0]**2
print((2*u*v+6.5025)*(twocov+58.5225)/((u*u+v*v+6.5025)*(variance+58.5225)))`;
function raster(pdf, prefix, images, tmp) {
  const dir = mkdtempSync(join(tmp,'pages-'));
  run('pdftoppm',['-png','-r','96',pdf,join(dir,prefix)]);
  const files = readdirSync(dir).sort((a,b) => a.localeCompare(b,'en',{ numeric: true }));
  assert(files.length > 0, `No pages in ${pdf}`);
  for (const name of files) copyFileSync(join(dir,name),join(images,name));
  return files;
}
function visual(src, fixture, images, tmp) {
  const pdf = join(tmp,'export.pdf'), timing = measure(() => run(docx,['export',src,'-o',pdf]));
  run(docx,['render',src,'--out-dir',join(images,'native')]);
  const extract = path => norm(run('pdftotext',['-enc','UTF-8',path,'-']));
  const text = extract(pdf), pages = raster(pdf,'docx',images,tmp);
  for (const s of [...fixture.expected_anchors.paragraphs, ...(fixture.expected_anchors.neighboring_table_text ?? [])])
    assert(text.includes(norm(s)), `Export PDF missing "${s}"`);
  const result = { docx: { coldMs: timing.coldMs, medianMs: timing.medianMs, pages }, libreOffice: skipped };
  if (!env.soffice) return result;
  const { coldMs, medianMs, output } = measure(() => convert(src,'pdf',tmp));
  const reference = raster(output,'lo',images,tmp), score = similarity(text,extract(output));
  const paired = Math.min(pages.length,reference.length);
  result.libreOffice = { coldMs, medianMs, pages: reference, pageDelta: pages.length-reference.length,
    unmatched: [...pages.slice(paired),...reference.slice(paired)], textDice: score,
    luminanceSSIM: pillow ? pages.slice(0,paired).map((page,i) => Number(run(python,['-c',ssim,join(images,page),join(images,reference[i])]))) : skipped };
  return result;
}

run(process.execPath,[join(here,'build-fixtures.mjs'),'--check']);
const fixtures = JSON.parse(readFileSync(join(corpus,'MANIFEST.json'))), report = { environment: env, fixtures: [] };
const tmp = mkdtempSync(join(os.tmpdir(),'docx-fidelity-')), failures = [];
try {
  for (const [i, fixture] of fixtures.entries()) {
    const src = join(corpus,fixture.filename), images = join(out,fixture.id), anchors = fixture.expected_anchors;
    const row = { id: fixture.id, sha256: fixture.sha256, edits: [] };
    report.fixtures.push(row);
    try {
      mkdirSync(images,{ recursive: true });
      row.baselineErrors = validate ? validate(src) : skipped;
      const baseline = new Set(validate ? row.baselineErrors.map(schemaKey) : []);
      if (baseline.size) failures.push(`${row.id}: source schema errors`);
      for (const [name,args,...mutable] of matrix[i]) {
        const edit = { name }, path = join(tmp,name+'.docx');
        row.edits.push(edit);
        copyFileSync(src,path);
        run(docx,args.map(arg => arg === '@' ? path : arg));
        edit.rawIdentical = rawDiff(src,path,['word/document.xml',...mutable]);
        edit.newErrors = validate ? validate(path).filter(e => !baseline.has(schemaKey(e))) : skipped;
        if (validate && edit.newErrors.length) failures.push(`${row.id}/${name}: new schema errors`);
      }
      row.control = env.soffice ? reopen(src,anchors,tmp) : skipped;
      if (env.soffice) assert.deepEqual(row.control.anchors, { paragraphs: anchors.paragraphs, bookmarks: anchors.bookmarks ?? [] });
      for (const edit of row.edits) {
        const result = env.soffice ? reopen(join(tmp,edit.name+'.docx'),anchors,tmp) : skipped;
        if (env.soffice) assert.deepEqual(result.anchors,row.control.anchors);
        edit.reopen = result;
      }
      row.visual = visual(src,fixture,images,tmp);
      if (env.soffice && row.visual.libreOffice.textDice < 0.80) failures.push(`${row.id}: PDF text Dice below 0.80`);
    } catch (error) { row.error = error.message; failures.push(`${row.id}: ${error.message}`); }
  }
} finally { rmSync(tmp,{ recursive: true, force: true }); }
report.failures = failures;
const md = ['# Fidelity pilot', '', `${env.os} · ${env.docx} · ${env.dpi} DPI`, '',
  '| Fixture | Schema errors | Edits (identical parts / new errors) | LO reopen | Pages (docx / LO / Δ) | Unmatched pages | Text Dice | SSIM by page | PDF cold / warm median, ms (docx · LO) |',
  '| --- | ---: | --- | --- | --- | --- | ---: | --- | --- |'];
for (const r of report.fixtures) {
  const v = r.visual, lo = v?.libreOffice, count = errors => Array.isArray(errors) ? errors.length : errors;
  const edits = r.edits.map(e => `${e.name} (${e.rawIdentical?.length ?? '—'}/${count(e.newErrors) ?? '—'})`).join(', ');
  const scores = Array.isArray(lo?.luminanceSSIM) ? lo.luminanceSSIM.map(n => n.toFixed(3)).join(', ') : skipped;
  const ms = t => t?.medianMs == null ? '—' : `${t.coldMs} / ${t.medianMs}`;
  const reopened = r.control === skipped ? skipped : r.edits.every(e => e.reopen?.anchors) && r.control?.anchors ? 'passed' : 'see results';
  md.push(`| ${r.id} | ${count(r.baselineErrors) ?? '—'} | ${edits} | ${reopened} | ${v?.docx.pages.length ?? '—'} / ${lo?.pages?.length ?? '—'} / ${lo?.pageDelta ?? '—'} | ${lo?.unmatched?.join(', ') || '—'} | ${lo?.textDice?.toFixed(3) ?? '—'} | ${scores} | ${ms(v?.docx)} · ${ms(lo)} |`);
}
md.push('', ...(failures.length ? failures : ['All required checks passed.']));
for (const [file,body] of [[flags['out-json'] ?? join(out,'report.json'), JSON.stringify(report,null,2)], [flags['out-md'] ?? join(out,'report.md'), md.join('\n')]]) {
  mkdirSync(dirname(file),{ recursive: true }); writeFileSync(file,body+'\n');
}
console.log(md.join('\n'));
process.exitCode = failures.length ? 1 : 0;
