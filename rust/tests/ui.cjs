'use strict';

const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');

async function routes(base) {
  const url = new URL(base);
  assert.ok(['localhost', '127.0.0.1', '[::1]'].includes(url.hostname));
  const results = [];
  for (const path of [
    '/api/docs', '/api/docs-json', '/api/docs-yaml', '/api/docs/swagger-ui.css',
    '/api/docs/swagger-ui-bundle.js', '/api/queues', '/api/queues/api/queues',
    '/api/queues/api/redis/stats', '/bot-tester.html', '/vendor/pksep-bot-api.mjs'
  ]) {
    const response = await fetch(new URL(path, url));
    assert.equal(response.status, 200, path);
    const body = Buffer.from(await response.arrayBuffer());
    assert.ok(body.length > 0, path);
    results.push([path, createHash('sha256').update(body).digest('hex')]);
  }
  return results;
}

(async () => {
  const original = await routes(process.env.SEP_BOT_NODE_URL);
  const rust = await routes(process.env.SEP_BOT_RUST_URL);
  assert.deepEqual(rust, original);
  console.log(original.length + ' documentation, queue dashboard, tester and SDK responses matched byte for byte.');
})().catch(error => { console.error(error); process.exitCode = 1; });
