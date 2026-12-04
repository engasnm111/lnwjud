import { createHash } from 'node:crypto';
import { lstat, mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import process from 'node:process';
import { URL } from 'node:url';

const desktopRequire = createRequire(new URL('../package.json', import.meta.url));
const builderRequire = createRequire(desktopRequire.resolve('electron-builder'));
const libraryRequire = createRequire(builderRequire.resolve('app-builder-lib'));
const { getNsisPluginsPath } = libraryRequire('./toolsets/windows.js');

// Use the same pinned Unicode x86 plugin as the legacy electron-builder Setup.
const plugins = await getNsisPluginsPath('0.0.0');
const plugin = join(plugins, 'x86-unicode', 'StdUtils.dll');
const metadata = await lstat(plugin);
if (!metadata.isFile() || metadata.size > 1024 * 1024) throw new Error('The native Setup shell launcher is not an ordinary plugin file');
const bytes = await readFile(plugin);
const sha256 = createHash('sha256').update(bytes).digest('hex');
if (sha256 !== 'b72e9013a6204e9f01076dc38dabbf30870d44dfc66962adbf73619d4331601e') {
  throw new Error('The native Setup shell launcher plugin failed integrity verification');
}
const isolated = await mkdtemp(join(tmpdir(), 'lnwjud-setup-plugin-'));
await writeFile(join(isolated, 'StdUtils.dll'), bytes, { flag: 'wx' });
process.stdout.write(isolated + '\n');
