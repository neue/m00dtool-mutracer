// Build MuTracer's native render core once, then link the worker with Cargo.
import { execFileSync, execSync, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const revision = '60ac81be70d04c319d9f460bfe8f272a9d8caa83';
const worker = fileURLToPath(new URL('.', import.meta.url));
const target = join(worker, 'target');
const source = join(target, 'mutracer');
const hostPatch = join(worker, 'resident-environment.patch');
const installedPatch = join(target, 'resident-environment.applied');
const run = (program, args, options) =>
  execFileSync(program, args, { cwd: source, stdio: 'inherit', ...options });
mkdirSync(source, { recursive: true });
if (!existsSync(join(source, '.git'))) run('git', ['init', '-q']);
const head = spawnSync('git', ['rev-parse', '--verify', 'HEAD'], { cwd: source, encoding: 'utf8' });
// Keep Rust sources patched between builds to preserve Cargo's cache. Undo
// only our previous patch before updating the SDK or changing the patch.
const hostChanged = !existsSync(installedPatch)
  || !readFileSync(installedPatch).equals(readFileSync(hostPatch));
if ((hostChanged || head.stdout.trim() !== revision) && existsSync(installedPatch)) {
  const reverse = ['apply', '--reverse', installedPatch];
  if (spawnSync('git', [...reverse, '--check'], { cwd: source }).status === 0) run('git', reverse);
}
if (head.stdout.trim() !== revision) {
  console.log('Fetching MuTracer', revision);
  run('git', ['fetch', '--depth=1', 'https://github.com/pissang/mutracer.git', revision]);
  run('git', ['checkout', '--detach', revision]);
}

const sdk = name => import(pathToFileURL(join(source, 'native/scripts', name)));
const { archiveName, nativeToolchainEnv } = await sdk('platform.mjs');
// Give each patch its own archive path so Cargo also relinks existing builds.
const patches = ['material-offset.patch', 'environment-power.patch'].map(name => join(worker, name));
const hash = createHash('sha256');
for (const patch of patches) hash.update(readFileSync(patch));
const patchId = hash.digest('hex').slice(0, 16);
function applyOnce(patch) {
  const reverse = ['apply', '--reverse', '--check', patch];
  if (spawnSync('git', reverse, { cwd: source }).status !== 0) {
    run('git', ['apply', patch]);
  }
}
const output = join(target, revision, process.platform + '-' + process.arch, patchId);
const archive = join(output, archiveName('render-core'));
const stamp = join(output, 'ready');
if (!existsSync(stamp) || !existsSync(archive)) {
  // npm is a .cmd script under Windows.
  const ci = 'npm ci --ignore-scripts --no-audit --no-fund --include=optional';
  execSync(ci + ' --prefix native/toolchain', { cwd: source, stdio: 'inherit' });
  execSync(ci, { cwd: source, stdio: 'inherit' });
  console.log('Checking and compiling MuTracer’s native render core…');
  // Apply only during AOT compilation. A previous interrupted build may
  // already have applied the patch to this private checkout.
  try {
    for (const patch of patches) applyOnce(patch);
    const { prepareViewerCore } = await sdk('viewer-core-build.mjs');
    await prepareViewerCore(output, target);
  } finally {
    for (const patch of patches.toReversed()) {
      const reverse = ['apply', '--reverse', patch];
      if (spawnSync('git', [...reverse, '--check'], { cwd: source }).status === 0) run('git', reverse);
    }
  }
  writeFileSync(stamp, revision);
}
applyOnce(hostPatch);
if (hostChanged) writeFileSync(installedPatch, readFileSync(hostPatch));
run('cargo', [process.argv[2] ?? 'build', '--release', '--locked', ...process.argv.slice(3)], {
  cwd: worker,
  env: { ...nativeToolchainEnv(), MUTRACER_AOT_ARCHIVE: archive, CARGO_TARGET_DIR: target },
});
