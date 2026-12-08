'use strict';

const assert = require('node:assert/strict');
const { Queue, Worker } = require('bullmq');
const { once } = require('node:events');

async function main() {
  const [action, id, raw] = process.argv.slice(2);
  const url = new URL(raw);
  const connection = {
    host: url.hostname,
    port: Number(url.port),
    db: Number(url.pathname.slice(1))
  };
  const queue = new Queue('webhook-delivery', { connection });

  try {
    if (action === 'produce') {
      await queue.add(
        'deliver',
        { webhookUrl: 'http://fixture.invalid', payload: {}, updateId: id },
        {
          jobId: 'legacy-' + id,
          attempts: 3,
          backoff: { type: 'exponential', delay: 75 }
        }
      );
    } else if (action === 'verify') {
      const job = await queue.getJob('legacy-' + id);
      assert.equal(await job.getState(), 'failed');
      assert.equal(job.attemptsMade, 3);
      assert.match(job.failedReason, /HTTPS/);
    } else {
      const worker = new Worker(
        queue.name,
        async job => {
          assert.equal(job.id, 'update-' + id);
          assert.equal(job.name, 'deliver');
          assert.equal(job.data.payload.update_id, id);
          assert.equal(job.opts.attempts, 3);
          return true;
        },
        { connection, autorun: false }
      );
      try {
        const completed = once(worker, 'completed', {
          signal: AbortSignal.timeout(10000)
        });
        void worker.run();
        await completed;
        const job = await queue.getJob('update-' + id);
        assert.equal(job.attemptsMade, 1);
        assert.equal(await job.getState(), 'completed');
      } finally {
        await worker.close();
      }
    }
  } finally {
    await queue.close();
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
