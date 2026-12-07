'use strict';

const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');

async function verify(name) {
  const gateway = new URL(process.env['SEP_BOT_' + name + '_URL']);
  const bucket = new URL(process.env['SEP_BOT_' + name + '_BUCKET_URL']);
  for (const url of [gateway, bucket]) {
    assert.ok(['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname));
  }

  const payload = Buffer.from([0, 219, 255, 1, 11, 0]);
  const form = new FormData();
  form.append(
    'document',
    new Blob([payload], { type: 'application/octet-stream' }),
    'sample.bin'
  );
  const upload = await fetch(new URL('/api/s3/upload', gateway), {
    method: 'POST',
    body: form
  });
  assert.equal(upload.status, 201);
  const { id } = await upload.json();
  assert.match(id, /^[0-9a-f-]{36}\.bin$/);
  const file = await fetch(new URL(id, bucket));
  assert.equal(file.status, 200);
  assert.equal(file.headers.get('content-type'), 'application/octet-stream');
  assert.equal(
    file.headers.get('x-amz-meta-hash'),
    createHash('sha256').update(payload).digest('hex')
  );
  assert.deepEqual(Buffer.from(await file.arrayBuffer()), payload);
}

(async () => {
  for (const name of ['NODE', 'RUST']) await verify(name);
  console.log(
    'Both gateways returned the uploaded bytes, MIME type and SHA-256 metadata from separate fixture buckets.'
  );
})().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
