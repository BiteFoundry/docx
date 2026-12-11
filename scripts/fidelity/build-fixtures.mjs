// SPDX-License-Identifier: MIT
// All text, artwork and packages below are authored for this corpus.
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { deflateSync } from 'node:zlib';

const dir = new URL('../../tests/fixtures/fidelity/', import.meta.url);
const sha = data => createHash('sha256').update(data).digest('hex');
function crc32(data) {
  let crc = -1;
  for (const byte of data) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) crc = (crc >>> 1) ^ (crc & 1 ? 0xedb88320 : 0);
  }
  return (crc ^ -1) >>> 0;
}

// XML uses a single uncompressed DEFLATE block. A normal recompressor changes its
// bytes, even when the XML and CRC match. PNG entries exercise the ZIP store method.
function zip(parts) {
  const records = [], directory = [];
  let offset = 0;
  for (const [path, bytes] of Object.entries(parts)) {
    const name = Buffer.from(path), data = Buffer.from(bytes);
    const deflated = !path.endsWith('.png');
    const block = Buffer.alloc(5);
    block[0] = 1;
    block.writeUInt16LE(data.length, 1);
    block.writeUInt16LE(0xffff - data.length, 3);
    const payload = deflated ? Buffer.concat([block, data]) : data;
    const local = Buffer.alloc(30);
    local.writeUInt32LE(0x04034b50);
    local.writeUInt16LE(20, 4);
    local.writeUInt16LE(deflated ? 8 : 0, 8);
    local.writeUInt16LE(0x21, 12); // 1980-01-01
    local.writeUInt32LE(crc32(data), 14);
    local.writeUInt32LE(payload.length, 18);
    local.writeUInt32LE(data.length, 22);
    local.writeUInt16LE(name.length, 26);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50);
    central.writeUInt16LE(20, 4);
    local.copy(central, 6, 4, 30);
    central.writeUInt32LE(offset, 42);
    directory.push(central, name);
    records.push(local, name, payload);
    offset += local.length + name.length + payload.length;
  }
  const index = Buffer.concat(directory), end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(directory.length / 2, 8);
  end.writeUInt16LE(directory.length / 2, 10);
  end.writeUInt32LE(index.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...records, index, end]);
}

function tile(rgb) {
  function chunk(type, data) {
    const bytes = Buffer.concat([Buffer.from(type), data]), len = Buffer.alloc(4), crc = Buffer.alloc(4);
    len.writeUInt32BE(data.length);
    crc.writeUInt32BE(crc32(bytes));
    return Buffer.concat([len, bytes, crc]);
  }
  const header = Buffer.from([0,0,0,8, 0,0,0,8, 8,2,0,0,0]);
  const pixels = Buffer.alloc(8 * 25);
  for (let y = 0; y < 8; y++)
    for (let x = 0; x < 8; x++)
      pixels.set(x === y ? [255,255,255] : rgb, y * 25 + 1 + x * 3);
  return Buffer.concat([Buffer.from('89504e470d0a1a0a','hex'), chunk('IHDR', header),
    chunk('IDAT', deflateSync(pixels, { level: 0 })), chunk('IEND', Buffer.alloc(0))]);
}

const office = 'http://schemas.openxmlformats.org/officeDocument/2006/relationships';
const w = 'http://schemas.openxmlformats.org/wordprocessingml/2006/main';
const w14 = 'http://schemas.microsoft.com/office/word/2010/wordml';
const w15 = 'http://schemas.microsoft.com/office/word/2012/wordml';
const wp = 'http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing';
const a = 'http://schemas.openxmlformats.org/drawingml/2006/main';
const pic = 'http://schemas.openxmlformats.org/drawingml/2006/picture';
const ns = `xmlns:w="${w}" xmlns:r="${office}"`;
const rels = entries => `<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">${entries.map(
  ([id, type, target]) => `<Relationship Id="rId${id}" Type="${type.includes('://') ? type : office + '/' + type}" Target="${target}"/>`
).join('')}</Relationships>`;
const run = text => `<w:r><w:t xml:space="preserve">${text}</w:t></w:r>`;
const para = (content, props = '') => `<w:p>${props && '<w:pPr>' + props + '</w:pPr>'}${content}</w:p>`;
const p = text => para(run(text));
const row = (cells, props = '') => `<w:tr>${props && '<w:trPr>' + props + '</w:trPr>'}${cells.map(cell => `<w:tc>${cell}</w:tc>`).join('')}</w:tr>`;
const table = (rows, style = '') => `<w:tbl><w:tblPr>${style}<w:tblW w:w="8640" w:type="dxa"/></w:tblPr><w:tblGrid><w:gridCol w:w="4320"/><w:gridCol w:w="4320"/></w:tblGrid>${rows.join('')}</w:tbl>`;
const bookmark = (id, name, content) => `<w:bookmarkStart w:id="${id}" w:name="${name}"/>${content}<w:bookmarkEnd w:id="${id}"/>`;
const stamp = id => `w:id="${id}" w:author="Mira" w:date="2026-01-01T00:00:00Z"`;
const ref = id => `<w:r><w:commentReference w:id="${id}"/></w:r>`;
const review = [
  p('Review record'),
  para(bookmark(20, 'bm_intro', run('Check ') + '<w:commentRangeStart w:id="1"/>' + run('delivery window') + '<w:commentRangeEnd w:id="1"/>' + ref(1) + ref(3) + run(' before issue.'))),
  para(bookmark(21, 'bm_clause', run('Clause B')) + ref(2)),
  para(`<w:ins ${stamp(4)}>${run('Approved')}</w:ins><w:del ${stamp(5)}><w:r><w:delText>Draft</w:delText></w:r></w:del>`),
  ...['From', 'To'].map((type, i) => para(`<w:move${type}RangeStart ${stamp(6 + 2*i)} w:name="relocated"/><w:move${type} ${stamp(7 + 2*i)}>${type === 'From' ? '<w:r><w:delText>Dispatch</w:delText></w:r>' : run('Dispatch')}</w:move${type}><w:move${type}RangeEnd w:id="${6 + 2*i}"/>`)),
  para(`<w:r><w:rPr><w:b/><w:rPrChange ${stamp(10)}><w:rPr/></w:rPrChange></w:rPr><w:t>Record owner</w:t></w:r>`,
    `<w:jc w:val="left"/><w:pPrChange ${stamp(11)}><w:pPr/></w:pPrChange>`),
  table([row([p('Measure'), p('Result')]), row([p('Old rate'), p('Retired')], `<w:del ${stamp(12)}/>`)]),
].join('');
const comments = ['Confirm the date.', 'Ready to issue.', 'Confirmed.'].map((text, i) =>
  `<w:comment ${stamp(i+1)}><w:p w14:paraId="0000000${i+1}">${run(text)}</w:p></w:comment>`).join('');

function drawing(id, name) {
  return `<w:r><w:drawing><wp:inline xmlns:wp="${wp}" xmlns:a="${a}" xmlns:pic="${pic}">
<wp:extent cx="228600" cy="228600"/><wp:docPr id="${id}" name="${name}" descr="${name}"/>
<a:graphic><a:graphicData uri="${pic}"><pic:pic><pic:nvPicPr><pic:cNvPr id="${id}" name="${name}"/><pic:cNvPicPr/></pic:nvPicPr>
<pic:blipFill><a:blip r:embed="rId1"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill>
<pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="228600" cy="228600"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr>
</pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>`;
}
const neighbors = ['NEIGHBOR_CELL_OK', '검토 완료'];
const letter = p('Specification release') + table([
  row([p('2026 제품 사양서'), p('Inspection')]), row([p('Signal \uE123 \uE000 🔴'), p(neighbors[0])]),
  row([p('결과'), p(neighbors[1])]),
], '<w:tblStyle w:val="SpecGrid"/>') + para(drawing(2, 'Inspection mark'));
const field = kind => `<w:r><w:fldChar w:fldCharType="${kind}"/></w:r>`;
const headings = [1,2].map(n => `<w:style w:type="paragraph" w:styleId="Heading${n}"><w:name w:val="heading ${n}"/><w:pPr><w:keepNext/><w:outlineLvl w:val="${n-1}"/></w:pPr></w:style>`).join('');
const flow = [p('Production notes'), para(field('begin') + '<w:r><w:instrText xml:space="preserve"> TOC \\o "1-3" \\h \\z \\u </w:instrText></w:r>' + field('separate') + run('Preparation    1') + field('end')),
  para(run('Preparation'), '<w:pStyle w:val="Heading1"/><w:keepNext/>'),
  table([row([p('Station'), p('Operation')], '<w:cantSplit/><w:tblHeader/>'), row([p('A'), p('Alignment')], '<w:cantSplit/>')]),
  para(run('Inspection log'), '<w:pStyle w:val="Heading2"/>'),
  ...Array.from({ length: 64 }, (_, i) => para(run(`Station ${i+1}. Measure the guide spacing and record the result before releasing the batch.`),
    `<w:keepLines/><w:widowControl/><w:spacing w:after="80" w:line="${[300,320,280][i%3]}" w:lineRule="${['auto','exact','atLeast'][i%3]}"/>`)),
].join('');

const wordType = name => `application/vnd.openxmlformats-officedocument.wordprocessingml.${name}+xml`;
function fixture(id, body, anchors, links, extras, overrides, section = '') {
  const sect = `<w:sectPr>${section}<w:pgSz w:w="12240" w:h="15840"/><w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/></w:sectPr>`;
  const types = { 'document.xml': wordType('document.main'), ...overrides };
  const parts = {
    '[Content_Types].xml': `<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="png" ContentType="image/png"/>${Object.entries(types).map(([path, mime]) => `<Override PartName="/word/${path}" ContentType="${mime}"/>`).join('')}</Types>`,
    '_rels/.rels': rels([[1, 'officeDocument', 'word/document.xml']]),
    'word/document.xml': `<w:document ${ns}><w:body>${body}${sect}</w:body></w:document>`,
    'word/_rels/document.xml.rels': rels(links), ...extras,
  };
  const bytes = zip(parts), filename = id + '.docx';
  const embedded_assets = Object.entries(extras).filter(([name]) => name.endsWith('.png'))
    .map(([part, data]) => ({ part, sha256: sha(data), license: 'MIT — programmatically generated' }));
  if (check) assert.equal(sha(readFileSync(new URL(filename, dir))), sha(bytes), filename);
  else writeFileSync(new URL(filename, dir), bytes);
  return { id, filename, origin: 'self-authored in BiteFoundry/docx', authoring_tool: 'scripts/fidelity/build-fixtures.mjs',
    sha256: sha(bytes), license: 'MIT — contributor-owned', embedded_assets, expected_anchors: anchors };
}

const check = process.argv.includes('--check');
if (!check) mkdirSync(dir, { recursive: true });
const manifest = [
  fixture('fixture_01_review_comments', review, { paragraphs: ['Clause B', 'Record owner'], bookmarks: ['bm_intro', 'bm_clause'] },
    [[1, 'comments', 'comments.xml'], [2, 'http://schemas.microsoft.com/office/2011/relationships/commentsExtended', 'commentsExtended.xml']], {
      'word/comments.xml': `<w:comments ${ns} xmlns:w14="${w14}" xmlns:mc="http://schemas.openxmlformats.org/markup-compatibility/2006" mc:Ignorable="w14">${comments}</w:comments>`,
      'word/commentsExtended.xml': `<w15:commentsEx xmlns:w15="${w15}"><w15:commentEx w15:paraId="00000001"/><w15:commentEx w15:paraId="00000002" w15:done="1"/><w15:commentEx w15:paraId="00000003" w15:paraIdParent="00000001"/></w15:commentsEx>`,
    }, { 'comments.xml': wordType('comments'), 'commentsExtended.xml': 'application/vnd.openxmlformats-officedocument.wordprocessingml.commentsExtended+xml' }),
  fixture('fixture_02_letterhead_table_cjk_emoji', letter, { paragraphs: ['Specification release'], neighboring_table_text: neighbors },
    [[1, 'image', 'media/mark.png'], [2, 'header', 'header1.xml'], [3, 'styles', 'styles.xml']], {
      'word/media/mark.png': tile([184,74,36]), 'word/media/logo.png': tile([36,88,112]),
      'word/header1.xml': `<w:hdr ${ns}>${table([row([para(drawing(1, 'Foundry logo')), p('Foundry Instruments')])])}</w:hdr>`,
      'word/_rels/header1.xml.rels': rels([[1, 'image', 'media/logo.png']]),
      'word/styles.xml': `<w:styles ${ns}><w:style w:type="table" w:styleId="SpecGrid"><w:name w:val="Spec Grid"/><w:tblPr><w:tblBorders><w:insideH w:val="single" w:sz="6" w:color="245870"/></w:tblBorders></w:tblPr></w:style></w:styles>`,
    }, { 'styles.xml': wordType('styles'), 'header1.xml': wordType('header') }, '<w:headerReference w:type="default" r:id="rId2"/>'),
  fixture('fixture_03_flow_toc_multipage', flow, { paragraphs: ['Preparation', 'Inspection log', 'Station 64. Measure the guide spacing and record the result before releasing the batch.'] },
    [[1, 'styles', 'styles.xml']], { 'word/styles.xml': `<w:styles ${ns}>${headings}</w:styles>` }, { 'styles.xml': wordType('styles') }),
];
const manifestPath = new URL('MANIFEST.json', dir);
if (check) assert.deepEqual(JSON.parse(readFileSync(manifestPath)), manifest);
else writeFileSync(manifestPath, JSON.stringify(manifest, null, 2) + '\n');
console.log(`${check ? 'Verified' : 'Built'} ${manifest.length} fidelity fixtures.`);
