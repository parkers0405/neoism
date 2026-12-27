// Restore ignored binaries only. Never regenerate tracked metadata or mask drift.
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { buildFontAssets } from './generate-font-assets.mjs';

const gui = new URL('../', import.meta.url);
const syntax = new URL('public/syntax/', gui);
const hash = bytes => createHash('sha256').update(bytes).digest('hex');
const provenance = readFileSync(new URL('PROVENANCE.md', syntax), 'utf8');
const grammars = [...provenance.matchAll(/^- ([a-z]+)\.wasm: `([a-f0-9]{64})`/gm)];
assert.equal(grammars.length, 9, 'Incomplete syntax grammar checksums');
let archive;
for (const [, name, digest] of grammars) {
  const path = new URL(`${name}.wasm`, syntax);
  if (existsSync(path)) {
    assert.equal(hash(readFileSync(path)), digest, `Grammar drift: ${name}`);
    continue;
  }
  if (!archive) {
    const response = await fetch('https://registry.npmjs.org/tree-sitter-wasms/-/tree-sitter-wasms-0.1.13.tgz', { signal: AbortSignal.timeout(60000) });
    assert(response.ok, `Grammar download failed: HTTP ${response.status}`);
    archive = Buffer.from(await response.arrayBuffer());
    assert.equal(createHash('sha512').update(archive).digest('base64'), 'wT+cR6DwaIz80/vho3AvSF0N4txuNx/5bcRKoXouOfClpxh/qqrF4URNLQXbbt8MaAxeksZcZd1j8gcGjc+QxQ==');
  }
  const bytes = execFileSync('tar', ['-xzOf', '-', `package/out/tree-sitter-${name}.wasm`], { input: archive, maxBuffer: 8 << 20 });
  assert.equal(hash(bytes), digest, `Unexpected grammar: ${name}`);
  writeFileSync(path, bytes, { flag: 'wx' });
}

for (const [file, bytes] of buildFontAssets()) {
  if (!/\.(otf|ttf|woff2)$/.test(file)) continue;
  const path = new URL(file, gui);
  if (existsSync(path)) {
    assert(readFileSync(path).equals(bytes), `Font asset drift: ${file}`);
  } else {
    mkdirSync(new URL('.', path), { recursive: true });
    writeFileSync(path, bytes, { flag: 'wx' });
  }
}