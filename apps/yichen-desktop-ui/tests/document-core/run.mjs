import {build} from 'esbuild';
import {mkdir, readdir} from 'node:fs/promises';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const tests = fileURLToPath(new URL('.', import.meta.url));
const output = fileURLToPath(new URL('../../../../.notebook-build/document-core-tests/', import.meta.url));
await mkdir(output, {recursive: true});
const available = (await readdir(tests)).filter(file => file.endsWith('.test.ts')).sort();
const requested = process.argv.slice(2);
if (requested.some(file => !available.includes(file))) throw new Error('Unknown document-core test file');
const files = requested.length ? requested : available;
for (const file of files) {
  await build({entryPoints: [`${tests}/${file}`], bundle: true, platform: 'node', format: 'cjs', target: 'node20', outfile: `${output}/${file.replace(/\.ts$/, '.cjs')}`, packages: 'external'});
}
const result = spawnSync(process.execPath, ['--test', ...files.map(file => `${output}/${file.replace(/\.ts$/, '.cjs')}`)], {stdio: 'inherit'});
process.exitCode = result.status ?? 1;
