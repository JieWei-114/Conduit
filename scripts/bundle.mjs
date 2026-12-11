// `pnpm bundle`: tauri build for every Mac (one universal app, Apple Silicon and Intel), made to
// survive the DMG step's known flake. Its AppleScript, which
// lays out the DMG window in Finder, sometimes fails ("Can't get disk (-1728)") and leaves its
// half-made image mounted, which then fails every build after it. So: images an earlier build
// left mounted are detached first, and a failed build is cleaned up and tried once more.
import { execFileSync, spawnSync } from 'node:child_process';
import { readdirSync, rmSync } from 'node:fs';
import { join } from 'node:path';

// a universal build writes under its target's folder; a host-only build (an older checkout) under release/
const target = join(import.meta.dirname, '..', 'src-tauri', 'target');
const bundles = [join(target, 'universal-apple-darwin', 'release', 'bundle', 'macos'), join(target, 'release', 'bundle', 'macos')];

function cleanUp() {
  let info = '';
  try {
    info = execFileSync('hdiutil', ['info'], { encoding: 'utf8' });
  } catch {
    return;
  }
  // each image's block: its path, then its devices; detach those of our half-made images
  for (const block of info.split('================================================')) {
    if (!/image-path\s*:.*\/bundle\/macos\/rw\.\d+\..*\.dmg/.test(block)) continue;
    const dev = block.match(/^(\/dev\/disk\d+)\s/m)?.[1];
    if (dev) spawnSync('hdiutil', ['detach', dev, '-force', '-quiet']);
  }
  for (const macos of bundles) {
    try {
      for (const f of readdirSync(macos)) if (/^rw\.\d+\..*\.dmg$/.test(f)) rmSync(join(macos, f));
    } catch {
      /* no bundle folder yet */
    }
  }
}

const build = () => spawnSync('pnpm', ['tauri', 'build', '--features', 'app', '--target', 'universal-apple-darwin'], { stdio: 'inherit' }).status === 0;

cleanUp();
if (build()) process.exit(0);
console.error('\nbundle: the build failed; cleaning up and trying once more (the DMG step is known to flake)\n');
cleanUp();
if (build()) process.exit(0);
cleanUp();
process.exit(1);
