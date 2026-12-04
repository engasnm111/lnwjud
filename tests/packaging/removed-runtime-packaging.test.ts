import { readFileSync } from 'node:fs';
import { expect, it } from 'vitest';

it('excludes ECC and Ponytail dependencies from desktop packaging and startup', () => {
  const read = (relative: string): string => readFileSync(new URL(`../../${relative}`, import.meta.url), 'utf8');
  const desktopPackage = read('apps/desktop/package.json');
  expect(desktopPackage).not.toMatch(/ecc-universal|ecc-agentshield|prepare-ecc-runtime/);
  expect(read('apps/desktop/scripts/package-native.mjs')).not.toContain('prepare-ecc-runtime');
  expect(read('apps/desktop/electron-builder.yml')).not.toMatch(/ecc-runtime|agent-skills\/ponytail/);
  expect(read('apps/desktop/src/main/main.ts')).not.toContain('resolveDesktopEccRuntimeOptions');
  expect(read('native/windows-setup/setup.nsi')).not.toMatch(/ecc-runtime|ponytail/);
});
