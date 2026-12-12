import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { test } from 'node:test';
import { URL } from 'node:url';
import { parseArgs } from 'node:util';

const { values } = parseArgs({ options: { schemas: { type: 'string' } } });
const prompt = await readFile(new URL('../docs/development/lnwjud-6.0.8-test-prompt-th.txt', import.meta.url), 'utf8');
const catalog = JSON.parse(await readFile(new URL('../config/native-tool-catalog.json', import.meta.url), 'utf8'));
const names = new Set(catalog.tools.map(tool => tool.name));
const examples = Array.from(prompt.matchAll(/^ {2}([a-z_]+) (\{.*\})\r?$/gm), ([, tool, input]) => ({
  tool, input: JSON.parse(input),
}));
const calls = tool => examples.filter(example => example.tool === tool).map(example => example.input);
const scoped = { workspaceId: '<W>' };

function includes(...terms) {
  for (const term of terms) assert.ok(prompt.includes(term), `Missing prompt guidance for ${term}`);
}

test('select the registered sibling by real root and verify the fixture before project work', () => {
  includes(String.raw`E:\lnwjud-acceptance-608`, 'realRootPath', 'เพิ่มโปรเจกต์', 'ตั้งเป็นโปรเจกต์หลัก');
  assert.ok(!prompt.includes(String.raw`E:\lnwjud\lnwjud-acceptance-608`));
  assert.deepEqual(calls('workspace_list'), [{}]);
  assert.deepEqual(calls('workspace_info'), [scoped]);
  assert.deepEqual(calls('read_file')[0], { ...scoped, path: 'fixture.json' });
  assert.deepEqual(examples.filter(({ input }) => input.workspaceId).slice(0, 2).map(e => e.tool),
    ['workspace_info', 'read_file']);
  assert.equal(calls('workspace_register').length, 0);
});

test('separate the live MCP host, service image, chat discovery and paged catalog', () => {
  assert.deepEqual(calls('service_context'), ['lnwjud', 'LnwjudContainment'].map(service => ({ ...scoped, service })));
  assert.deepEqual(calls('tool_schema_list'), [{ compact: true, limit: 40, offset: 0 }]);
  includes('imageVerified', 'running=null', 'diagnosticCode', '76', '233', '285', 'nextOffset',
    'catalogInputSchemaSha256', 'duplicateNames', 'unclassified', 'visibleTools', 'writerLease');
  assert.ok(/\b[0-9a-f]{64}\b/.test(prompt), 'Missing reference catalog SHA-256');
});

test('bind approval previews, leaf reads and Goal changes to the test project', () => {
  includes('APPROVAL_REQUIRED', 'approvalId', 'userConfirmed', 'sideEffectsStarted', 'full_bypass',
    'expectedRevision', 'expectedUserIntentRevision', 'resumeContext', 'update_goal_acceptance');
  for (const tool of ['dry_run', 'permission_check']) {
    const [preview] = calls(tool);
    assert.equal(preview.tool, 'write_file');
    assert.deepEqual(preview.input, calls('write_file')[0]);
    assert.ok(preview.input.path.startsWith('scratch/'));
  }
  const [batch] = calls('tool_batch');
  assert.ok(batch.calls.length > 1 && batch.calls.length <= 12);
  assert.equal(new Set(batch.calls.map(c => c.id)).size, batch.calls.length);
  for (const child of batch.calls) {
    assert.ok(['read_file', 'search_text', 'find_definition', 'git_status'].includes(child.tool));
    assert.equal(child.arguments.workspaceId, scoped.workspaceId);
  }
  assert.equal(calls('run_goal')[0].scheduledContinuation, 'off');
});

test('guard every desktop example with the correct selector and account for untested actions', () => {
  const selector = { window_id: '<H>' };
  assert.deepEqual(calls('window'), [{ ...scoped, operation: 'get_active' },
    { ...scoped, operation: 'get_bounds', parameters: selector }]);
  assert.deepEqual(calls('accessibility'), [{ ...scoped, action: 'inspect_elements', parameters: selector }]);
  assert.deepEqual(calls('computer_use'), [{ ...scoped, action: 'inspect', app: selector }]);
  assert.deepEqual(calls('vision'), ['capture_window', 'ocr'].map(action => ({ ...scoped, action, app: selector })));
  assert.deepEqual(calls('input_event'), [{ ...scoped, operation: 'type_text', expected_window_id: '<H>',
    parameters: { text: 'LNWJUD-<T>' } }]);
  const [record] = calls('screen_record');
  assert.equal(record.window_id, selector.window_id);
  assert.ok(record.output_path.startsWith('scratch/'));
  includes('PASS 42', 'HELLO 123', 'action=click', 'expected_window_id', 'FAIL', 'BLOCKED',
    'PREVIEW_ONLY', 'NOT_RUN', 'GO', 'NO-GO');
});

test('all executable examples name known tools and use the same workspace where applicable', () => {
  for (const { tool, input } of examples) {
    assert.ok(names.has(tool), tool);
    if (!['health', 'system_info', 'permission_profile', 'workspace_list', 'tool_schema_list', 'tool_describe',
      'permission_check', 'dry_run'].includes(tool)) assert.equal(input.workspaceId, scoped.workspaceId, tool);
  }
});

if (values.schemas) {
  test('installed Windows snapshot matches the catalog digest and documented request fields', async () => {
    const schemas = JSON.parse(await readFile(values.schemas, 'utf8'));
    const ids = Object.keys(schemas).sort();
    assert.deepEqual(ids, [...names].sort());
    const ordered = Object.fromEntries(ids.map(id => [id, schemas[id]]));
    includes(createHash('sha256').update(JSON.stringify(ordered)).digest('hex'));
    function check(tool, input) {
      const schema = schemas[tool];
      for (const key of schema.required ?? []) assert.ok(key in input, `${tool} requires ${key}`);
      for (const [key, value] of Object.entries(input)) {
        const def = schema.properties?.[key];
        assert.ok(def, `${tool} has no ${key}`);
        const allowed = def.enum ?? schema.$defs?.[def.$ref?.split('/').at(-1)]?.enum;
        if (allowed) assert.ok(allowed.includes(value), `${tool} invalid ${key}=${value}`);
      }
      if (tool === 'tool_batch') for (const child of input.calls) check(child.tool, child.arguments);
      if (tool === 'dry_run' || tool === 'permission_check') check(input.tool, input.input);
    }
    for (const { tool, input } of examples) check(tool, input);
  });
}
