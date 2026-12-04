import { describe, expect, it } from 'vitest';
import { ToolRegistry } from './tool-registry.js';

const actor = { clientId: 'runtime-contract', clientName: 'runtime-contract' };

const required = [
  'prepare_scheduled_continuation',
  'record_scheduled_continuation_receipt',
  'claim_scheduled_continuation',
  'get_scheduled_continuation',
  'expedite_scheduled_continuation',
] as const;

describe('scheduled continuation runtime contract', () => {
  it('advertises input contracts for recurring delivery and one-time compatibility', () => {
    const registry = new ToolRegistry({}, actor);
    const tools = new Map(registry.list().map((tool) => [tool.name, tool]));
    for (const name of required) expect(tools.has(name), name).toBe(true);
    expect(tools.has('run_goal')).toBe(true);
    expect(tools.has('checkpoint_goal')).toBe(true);

    expect(registry.describeInputJsonSchema('claim_scheduled_continuation')).toMatchObject({
      type: 'object', additionalProperties: false, required: ['continuationId'],
    });
    expect(registry.describeInputJsonSchema('record_scheduled_continuation_receipt')).toMatchObject({
      anyOf: expect.arrayContaining([expect.objectContaining({
        additionalProperties: false,
        properties: expect.objectContaining({ outcome: { const: 'cancelled', type: 'string' } }),
      })]),
    });
  });
});
