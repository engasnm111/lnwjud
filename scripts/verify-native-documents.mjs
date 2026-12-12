import assert from 'node:assert/strict';
import {writeFile} from 'node:fs/promises';
import {join} from 'node:path';

// Two real text pages, with a known change on the second page. Construct an
// ASCII PDF with an explicit cross-reference table, independent of the reader.
export function samplePdf(quantity) {
  const content = rows => {
    const commands = 'BT /F1 12 Tf 72 700 Td 15 TL (' + rows.join(") Tj T* (") + ') Tj ET\n';
    return '<< /Length ' + commands.length + ' >>\nstream\n' + commands + 'endstream';
  };
  const page = id =>
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents ' + id + ' 0 R >>';
  const objects = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    '<< /Type /Pages /Count 2 /Kids [4 0 R 6 0 R] >>',
    '<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>',
    page(5), content(['Reader fixture']),
    page(7), content(['Item | Qty', 'Tea | ' + quantity, 'Coffee | 4']),
  ];
  let data = '%PDF-1.4\n';
  const offsets = [];
  for (const object of objects) {
    offsets.push(data.length);
    data += offsets.length + ' 0 obj\n' + object + '\nendobj\n';
  }
  const start = data.length;
  const size = offsets.length + 1;
  data += 'xref\n0 ' + size + '\n0000000000 65535 f \n';
  for (const offset of offsets) data += String(offset).padStart(10, '0') + ' 00000 n \n';
  return data + 'trailer\n<< /Size ' + size + ' /Root 1 0 R >>\nstartxref\n' + start + '\n%%EOF\n';
}

// Only invoked in verify-native-read-contract's disposable workspace.
export async function verifyDocuments({call, workspace, workspaceId, reject}) {
  const baseline = 'documents-baseline.pdf';
  const actual = 'documents-actual.pdf';
  await writeFile(join(workspace, baseline), samplePdf(1), {flag: 'wx'});
  await writeFile(join(workspace, actual), samplePdf(2), {flag: 'wx'});
  await call('inspect_pdf', {workspaceId, file_path: baseline}, result => {
    assert.equal(result.pages, 2);
    assert.equal(result.truncated, false);
    assert.match(result.pageText[0], /Reader fixture/);
    assert.match(result.pageText[1], /Tea \| 1/);
  });
  await call('pdf_extract_tables', {workspaceId, file_path: actual, start_page: 2, max_pages: 1}, result => {
    assert.equal(result.pagesRead, 1);
    assert.equal(result.tables.length, 1);
    assert.equal(result.tables[0].page, 2);
    assert.deepEqual(result.tables[0].rows, [['Item', 'Qty'], ['Tea', '2'], ['Coffee', '4']]);
  });
  await call('compare_pdf_pages', {workspaceId, baseline_path: baseline, actual_path: actual}, result => {
    assert.equal(result.complete, true);
    assert.equal(result.pageCountEqual, true);
    assert.equal(result.equal, false);
    assert.deepEqual(result.pages.map(page => page.textEqual), [true, false]);
    assert.match(result.pages[1].baselineSha256, /^[0-9a-f]{64}$/);
    assert.notEqual(result.pages[1].baselineSha256, result.pages[1].actualSha256);
  });
  await reject('inspect_pdf', {workspaceId, file_path: '../outside.pdf'}, 'PATH_OUTSIDE_WORKSPACE');
  await reject('pdf_extract_tables', {workspaceId, file_path: actual, start_page: 3}, 'INVALID_INPUT');
  await reject('compare_pdf_pages', {workspaceId, baseline_path: baseline, actual_path: actual, max_pages: 17}, 'INVALID_INPUT');
}
