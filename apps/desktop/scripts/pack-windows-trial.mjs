import { spawnSync } from 'node:child_process';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import path from 'node:path';
import process from 'node:process';
import { fileURLToPath, URL } from 'node:url';
import './assert-electron-build-version.mjs';

const desktop = fileURLToPath(new URL('..', import.meta.url));
const require = createRequire(import.meta.url);
const builderPackage = require.resolve('electron-builder/package.json');
const builderRequire = createRequire(builderPackage);
const builderYaml = createRequire(builderRequire.resolve('app-builder-lib/package.json'))('js-yaml');
const output = process.argv[2];
if (process.platform !== 'win32' || process.arch !== 'x64' || output === undefined || !path.isAbsolute(output)) {
  throw new Error('Provide an absolute output directory on Windows x64');
}

const config = builderYaml.load(await readFile(path.join(desktop, 'electron-builder.yml'), 'utf8'));
// The trial deploys the branded Electron application into an immutable Setup
// release directory. The official packaging hooks own the separate A/B updater layout.
delete config.beforePack;
delete config.afterPack;
delete config.afterSign;
config.directories.output = output;
config.extraResources = config.extraResources.filter((entry) => entry.to !== 'tunnel-client');
config.win.extraFiles = config.win.extraFiles.filter((entry) => entry.to !== 'lnwjud-update-launcher.exe');
for (const entry of config.win.extraResources) {
  if (entry.to === 'windows-ocr') entry.filter = ['lnwjud-windows-ocr.exe'];
}

await mkdir(output, { recursive: true });
const configPath = path.join(output, 'trial-builder.json');
await writeFile(configPath, JSON.stringify(config), { encoding: 'utf8', flag: 'wx' });
const cli = path.resolve(path.dirname(builderPackage), require(builderPackage).bin['electron-builder']);
const build = spawnSync(process.execPath, [cli, '--dir', '--win', '--x64', '--publish', 'never', '--config', configPath], {
  cwd: desktop,
  env: process.env,
  stdio: 'inherit',
  windowsHide: true,
});
if (build.error !== undefined) throw build.error;
process.exitCode = build.status ?? 1;
