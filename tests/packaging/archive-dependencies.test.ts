import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join, resolve, sep } from 'node:path';
import { describe, expect, it } from 'vitest';

const desktop = createRequire(resolve(import.meta.dirname, '../../apps/desktop/package.json'));
const from = (parent: NodeJS.Require, name: string): NodeJS.Require => createRequire(parent.resolve(name));

describe('packaging dependency compatibility', () => {
  it('loads the archive and universal APIs used by app-builder-lib', async () => {
    const builder = from(from(desktop, 'electron-builder'), 'app-builder-lib');
    const universal = builder('@electron/universal') as { makeUniversalApp: unknown };
    expect(typeof universal.makeUniversalApp).toBe('function');
    const asar = builder('@electron/asar') as {
      createPackageFromStreams: unknown;
      createPackage(source: string, destination: string): Promise<void>;
      extractFile(archive: string, name: string): Buffer;
    };
    expect(typeof asar.createPackageFromStreams).toBe('function');
    const root = await mkdtemp(join(tmpdir(), 'lnwjud-archive-'));
    try {
      const source = await mkdtemp(join(root, 'src-'));
      const archive = join(root, 'bundle.asar');
      await writeFile(join(source, 'check.txt'), 'ทดสอบ');
      await asar.createPackage(source, archive);
      expect(asar.extractFile(archive, 'check.txt').toString()).toBe('ทดสอบ');
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });

  it('supports the temp cleanup callback and synchronous glob API through electron-winstaller', async () => {
    const installer = from(from(desktop, 'electron-builder-squirrel-windows'), 'electron-winstaller');
    const temp = from(installer, 'temp');
    const cleanup = temp('rimraf') as {
      (path: string, options: object, done: (error?: Error) => void): void;
      sync(path: string, options: object): void;
    };
    const cwd = await mkdtemp(join(tmpdir(), 'lnwjud-cleanup-'));
    try {
      const glob = from(temp, 'rimraf')('glob') as { escape(path: string): string };
      const prefix = glob.escape(cwd.split(sep).join('/'));
      for (const file of ['keep.txt', 'async.tmp', 'sync.tmp']) await writeFile(join(cwd, file), file);
      await new Promise<void>((ok, fail) =>
        cleanup(`${prefix}/async.*tmp`, {}, error => error ? fail(error) : ok()));
      cleanup.sync(`${prefix}/sync.*tmp`, {});
      await expect(readFile(join(cwd, 'async.tmp'))).rejects.toMatchObject({ code: 'ENOENT' });
      await expect(readFile(join(cwd, 'sync.tmp'))).rejects.toMatchObject({ code: 'ENOENT' });
      expect(await readFile(join(cwd, 'keep.txt'), 'utf8')).toBe('keep.txt');
    } finally {
      await rm(cwd, { recursive: true, force: true });
    }
  });
});
