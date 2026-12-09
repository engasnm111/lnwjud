import { readFile } from 'node:fs/promises';
import path from 'node:path';
import { describe, expect, it } from 'vitest';
import { adoptRemoteMcpOrigin } from '../src/renderer/features/settings/remote-mcp-origin-draft.js';

const SETTINGS_SOURCE = path.resolve(
  import.meta.dirname, '..', 'src', 'renderer', 'features', 'settings', 'SettingsPage.tsx',
);

describe('remote MCP public origin draft', () => {
  it('adopts a host origin while the operator has not edited the field', () => {
    expect(adoptRemoteMcpOrigin('old.example.com', 'old.example.com', 'new.example.com')).toBe('new.example.com');
  });

  it('never overwrites a draft the operator is still editing', () => {
    expect(adoptRemoteMcpOrigin('typing.example.com', 'old.example.com', 'new.example.com')).toBe('typing.example.com');
  });

  it('treats a missing host origin as an empty one when the draft is clean', () => {
    expect(adoptRemoteMcpOrigin('old.example.com', 'old.example.com', null)).toBe('');
  });

  it('syncs the field from the host dashboard and from saved values', async () => {
    const source = await readFile(SETTINGS_SOURCE, 'utf8');
    // The old field was a one-shot useState initializer, so a portable import
    // or external change left the stale origin on screen.
    expect(source).toContain('setRemoteMcpPublicOrigin((draft) => adoptRemoteMcpOrigin(draft, synced, hostOrigin));');
    expect(source).toContain('}, [remoteMcp.configuredPublicOrigin]);');
    expect(source.split('applyRemoteMcpOrigin(status.configuredPublicOrigin);').length - 1).toBe(2);
    expect(source).not.toContain("setRemoteMcpPublicOrigin(status.configuredPublicOrigin ?? '')");
  });
});
