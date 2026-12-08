'use strict';

const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { createHash } = require('node:crypto');
const fs = require('node:fs');

async function extract(lock, name, dir, files) {
  const entry = lock
    .split('\n')
    .find(line => line.trimStart().startsWith(JSON.stringify(name) + ':'));
  assert.ok(entry, 'Missing lock entry for ' + name);
  const version = entry.match(/@([\d.]+)"/)[1];
  const integrity = entry.match(/"sha512-([^"]+)"/)[1];
  const archive = name.split('/').pop() + '-' + version + '.tgz';
  const response = await fetch(
    'https://registry.npmjs.org/' + name + '/-/' + archive
  );
  assert.equal(response.status, 200);
  const payload = Buffer.from(await response.arrayBuffer());
  assert.equal(
    createHash('sha512').update(payload).digest('base64'),
    integrity
  );
  fs.mkdirSync(dir, { recursive: true });
  execFileSync(
    'tar',
    [
      '-xz',
      '-C',
      dir,
      '--strip-components=1',
      ...files.map(file => 'package/' + file)
    ],
    { input: payload }
  );
}

async function main() {
  const lock = fs.readFileSync('bun.lock', 'utf8');
  await extract(lock, 'swagger-ui-dist', 'swagger', [
    'swagger-ui.css',
    'swagger-ui-bundle.js',
    'swagger-ui-standalone-preset.js',
    'oauth2-redirect.html',
    'favicon-16x16.png',
    'favicon-32x32.png',
    'LICENSE',
    'NOTICE'
  ]);
  await extract(lock, '@bull-board/ui', 'board', ['dist/static']);
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
