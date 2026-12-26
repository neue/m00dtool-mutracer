// Build MuTracer's native render core once, then link the worker with Cargo.
import { execFileSync, execSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const revision = '60ac81be70d04c319d9f460bfe8f272a9d8caa83';
const worker = fileURLToPath(new URL('.', import.meta.url));
const target = join(worker, 'target');
const source = join(target, 'mutracer');
const run = (program, args, options) =>
  execFileSync(program, args, { cwd: source, stdio: 'inherit', ...options });
mkdirSync(source, { recursive: true });
if (!existsSync(join(source, '.git'))) run('git', ['init', '-q']);
const head = spawnSync('git', ['rev-parse', '--verify', 'HEAD'], { cwd: source, encoding: 'utf8' });
if (head.stdout.trim() !== revision) {
  console.log('Fetching MuTracer', revision);
  run('git', ['fetch', '--depth=1', 'https://github.com/pissang/mutracer.git', revision]);
  run('git', ['checkout', '--detach', revision]);
}

const sdk = name => import(pathToFileURL(join(source, 'native/scripts', name)));
const { archiveName, nativeToolchainEnv } = await sdk('platform.mjs');
const output = join(target, revision, process.platform + '-' + process.arch);
const archive = join(output, archiveName('render-core'));
const stamp = join(output, 'ready');
if (!existsSync(stamp) || !existsSync(archive)) {
  // npm is a .cmd script under Windows.
  const ci = 'npm ci --ignore-scripts --no-audit --no-fund --include=optional';
  execSync(ci + ' --prefix native/toolchain', { cwd: source, stdio: 'inherit' });
  execSync(ci, { cwd: source, stdio: 'inherit' });
  console.log('Checking and compiling MuTracer’s native render core…');
  const { prepareViewerCore } = await sdk('viewer-core-build.mjs');
  await prepareViewerCore(output, target);
  writeFileSync(stamp, revision);
}
run('cargo', [process.argv[2] ?? 'build', '--release', '--locked', ...process.argv.slice(3)], {
  cwd: worker,
  env: { ...nativeToolchainEnv(), MUTRACER_AOT_ARCHIVE: archive, CARGO_TARGET_DIR: target },
});
