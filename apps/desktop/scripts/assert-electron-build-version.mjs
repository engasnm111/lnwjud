import { readFile } from 'node:fs/promises';
import { URL } from 'node:url';

const { version } = JSON.parse(await readFile(new URL('../package.json', import.meta.url), 'utf8'));
const major = Number.parseInt(version, 10);
if (!Number.isSafeInteger(major) || major >= 6) {
  throw new Error('lnwjud 6 packages use the Rust desktop host. Build the native renderer and use the native platform packaging scripts.');
}
