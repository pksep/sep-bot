'use strict';

// Both gateways run against separate ephemeral databases and virtual hosts.
const assert = require('node:assert/strict');
const { randomUUID, createHash, createDecipheriv } = require('node:crypto');
const { setTimeout: delay } = require('node:timers/promises');
const { Client } = require('pg');
const amqp = require('amqplib');
const { Queue } = require('bullmq');
const jwt = require('jsonwebtoken');
const { ApiClient } = require('@pksep/bot-api');

const owner = '10000000-0000-4000-8000-000000000001';
const foreign = '20000000-0000-4000-8000-000000000002';
const botUser = randomUUID();
const topic = randomUUID();
const text = 'Сообщение с проверочного стенда';
const date = '2026-01-12T12:30:00.000Z';

function localUrl(value) {
  const url = new URL(value);
  assert.ok(
    ['127.0.0.1', 'localhost', '[::1]'].includes(url.hostname),
    'Only loopback test fixtures are supported'
  );
  return url;
}
function settings(name) {
  const base = localUrl(process.env['SEP_BOT_' + name + '_URL']).origin;
  const database = localUrl(process.env['SEP_BOT_' + name + '_DB']).href;
  const rabbit = localUrl(process.env['SEP_BOT_' + name + '_AMQP']).href;
  const redis = localUrl(process.env['SEP_BOT_' + name + '_REDIS']);
  return { base, database, rabbit, redis };
}
function signed(id) {
  return jwt.sign({ id, type: 'access' }, process.env.SEP_BOT_TEST_JWT_SECRET, {
    issuer: 'chat-server',
    audience: 'sep-bot',
    noTimestamp: true
  });
}
async function http(base, path, method, body, headers = {}) {
  const response = await fetch(base + path, {
    method,
    headers: {
      'content-type': 'application/json',
      'x-request-id': 'comparison',
      ...headers
    },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(15000)
  });
  return { status: response.status, body: await response.json() };
}

async function deliveryFromStoredWebhook(
  target,
  db,
  wire,
  sdk,
  botId,
  event,
  offset
) {
  const connection = {
    host: target.redis.hostname,
    port: Number(target.redis.port),
    db: Number(target.redis.pathname.slice(1))
  };
  const queue = new Queue('webhook-delivery', { connection });
  try {
    // A legacy row must be revalidated by either worker before it opens a connection.
    await db.query('UPDATE bots SET webhook_config=$1 WHERE id=$2', [
      { url: 'http://fixture.invalid' },
      botId
    ]);
    const messageId = randomUUID();
    wire.publish(
      'chat.events',
      'message.new',
      Buffer.from(JSON.stringify(event)),
      { messageId }
    );
    const updates = await sdk.call('getUpdates', { offset, timeout: 6 });
    assert.equal(updates.length, 1);
    const update = updates[0];
    const deadline = Date.now() + 40000;
    while (Date.now() < deadline) {
      const jobs = await queue.getFailed(0, 99);
      const job = jobs.find(
        j => j.data.botId === botId && j.data.updateId === update.update_id
      );
      if (job) {
        assert.equal(job.attemptsMade, 3);
        assert.equal(job.name, 'deliver');
        assert.match(job.failedReason, /HTTPS/);
        assert.deepEqual(job.data.payload, update);
        return;
      }
      await delay(250);
    }
    throw Error('No terminal webhook job for the committed chat update');
  } finally {
    await queue.close();
    await db.query('UPDATE bots SET webhook_config=NULL WHERE id=$1', [botId]);
  }
}

async function readSnapshotWithOtherServer(sourceDb, other, id, token, auth) {
  const snapshot = (
    await sourceDb.query(
      'SELECT row_to_json(bots)::text AS row FROM bots WHERE id=$1',
      [id]
    )
  ).rows[0].row;
  const targetDb = new Client({ connectionString: other.database });
  await targetDb.connect();
  let inserted = false;
  try {
    await targetDb.query(
      'INSERT INTO bots SELECT * FROM json_populate_record(NULL::bots,$1::json)',
      [snapshot]
    );
    inserted = true;
    const sdk = new ApiClient(token, other.base + '/api', 15000);
    assert.equal((await sdk.call('getMe')).id, id);
    assert.equal((await sdk.call('getMyCommands'))[0].command, '/help');
    await sdk.call('setMyCommands', {
      commands: [{ command: 'rollover', description: 'After switch' }]
    });
    const after = (
      await targetDb.query('SELECT commands FROM bots WHERE id=$1', [id])
    ).rows[0];
    assert.deepEqual(after.commands, [
      { command: '/rollover', description: 'After switch' }
    ]);
    const rotation = await http(
      other.base,
      '/api/bots/' + id + '/regenerate-token',
      'POST',
      {},
      auth
    );
    assert.equal(rotation.status, 201);
    assert.equal(
      (await http(other.base, '/api/bot' + token + '/getMe', 'POST', {}))
        .status,
      401
    );
    assert.equal(
      (
        await new ApiClient(
          rotation.body.result.token,
          other.base + '/api'
        ).call('getMe')
      ).id,
      id
    );
  } finally {
    if (inserted)
      await targetDb.query('DELETE FROM bots WHERE id=$1 AND chat_user_id=$2', [
        id,
        botUser
      ]);
    await targetDb.end();
  }
}

async function exercise(target, name, other) {
  const db = new Client({ connectionString: target.database });
  await db.connect();
  const conn = await amqp.connect(target.rabbit);
  const wire = await conn.createChannel();
  const records = [];
  const rpc = [];
  try {
    await wire.assertExchange('bot.commands', 'topic', { durable: true });
    const q = await wire.assertQueue('', { exclusive: true });
    await wire.bindQueue(q.queue, 'bot.commands', 'bot.#');
    await wire.consume(q.queue, request => {
      if (!request) return;
      const key = request.fields.routingKey;
      const data = JSON.parse(request.content);
      if (key !== 'bot.health_check') rpc.push({ key, data });
      let result;
      switch (key) {
        case 'bot.create_user':
        case 'bot.update_user':
          result = { id: botUser };
          break;
        case 'bot.get_user_topics':
          result = [topic];
          break;
        case 'bot.get_topic_members':
          result = [owner, botUser];
          break;
        case 'bot.get_topic_info':
          result = { id: topic, type: 'GROUP' };
          break;
        case 'bot.get_upload_url':
          result = {
            objectName: 'images/test.png',
            uploadUrl: 'https://upload.example/test',
            publicUrl: 'https://media.example/test'
          };
          break;
        case 'bot.send_message':
        case 'bot.edit_message':
          result = {
            id: 'fixture-message',
            topicId: topic,
            senderUserId: botUser,
            createdAt: date,
            text: data.text,
            replyMessageId: data.replyMessageId,
            media: data.medias
          };
          break;
        default:
          result = true;
      }
      const reply =
        data.topicId === 'forbidden'
          ? { ok: false, error: 'Нет доступа к топику' }
          : { ok: true, result };
      wire.sendToQueue(
        request.properties.replyTo,
        Buffer.from(JSON.stringify(reply)),
        { correlationId: request.properties.correlationId }
      );
      wire.ack(request);
    });
    const ready = await http(target.base, '/api/health/ready', 'GET');
    assert.equal(ready.status, 200, JSON.stringify(ready));
    records.push(ready);
    const validAuth = await http(target.base, '/api/auth/check', 'POST', {
      token: signed(owner)
    });
    assert.equal(validAuth.status, 201);
    records.push(validAuth);
    const invalidAuth = await http(target.base, '/api/auth/check', 'POST', {
      token: 'invalid'
    });
    assert.equal(invalidAuth.status, 401);
    records.push(invalidAuth);
    const form = new FormData();
    form.append('document', new Blob(['sample']), 'photo.png');
    const upload = await fetch(target.base + '/api/s3/upload', {
      method: 'POST',
      body: form
    });
    assert.equal(upload.status, 201);
    assert.match((await upload.json()).id, /^[a-f0-9-]{36}\.png$/);
    const auth = { authorization: 'Bearer ' + signed(owner) };
    const fAuth = { authorization: 'Bearer ' + signed(foreign) };
    const profile = { username: name, displayName: 'Проверка' };
    const missing = await http(target.base, '/api/bots', 'GET', undefined, {
      'x-owner-id': owner
    });
    assert.equal(missing.status, 401);
    records.push(missing);
    const created = await http(target.base, '/api/bots', 'POST', profile, auth);
    assert.equal(created.status, 201, JSON.stringify(created));
    const bot = created.body.result;
    assert.equal(bot.chat_user_id, botUser);
    assert.match(bot.token, new RegExp('^' + bot.id + ':[a-f0-9]{64}$'));
    const { id, token, ...publicData } = bot;
    records.push(publicData);
    const listed = await http(target.base, '/api/bots', 'GET', undefined, {
      ...auth,
      'x-owner-id': foreign
    });
    assert.ok(listed.body.result.some(entry => entry.chat_user_id === botUser));
    const others = await http(target.base, '/api/bots', 'GET', undefined, {
      ...fAuth,
      'x-owner-id': owner
    });
    assert.ok(
      others.body.result.every(entry => entry.chat_user_id !== botUser)
    );
    for (const [body, status] of [
      [profile, 409],
      [{ username: 'a', displayName: '' }, 400],
      [{ ...profile, unknown: 1 }, 400]
    ]) {
      const rejected = await http(target.base, '/api/bots', 'POST', body, auth);
      assert.equal(rejected.status, status);
      records.push(rejected);
    }
    const row = (
      await db.query('SELECT api_token,api_token_hash FROM bots WHERE id=$1', [
        id
      ])
    ).rows[0];
    assert.equal(
      row.api_token_hash,
      createHash('sha256').update(token).digest('hex')
    );
    if (process.env.SEP_BOT_TEST_CIPHER_KEY) {
      const [iv, tag, cipher] = row.api_token
        .split(':')
        .map(s => Buffer.from(s, 'hex'));
      const dec = createDecipheriv(
        'aes-256-gcm',
        Buffer.from(process.env.SEP_BOT_TEST_CIPHER_KEY, 'hex'),
        iv
      );
      dec.setAuthTag(tag);
      assert.equal(
        Buffer.concat([dec.update(cipher), dec.final()]).toString(),
        token
      );
    }
    const sdk = new ApiClient(token, target.base + '/api', 15000);
    const me = await sdk.call('getMe');
    assert.equal(me.id, id);
    delete me.id;
    records.push(me);
    const cases = [
      [
        'setMyCommands',
        { commands: [{ command: 'help', description: 'Справка' }] }
      ],
      ['getMyCommands', {}],
      [
        'sendMessage',
        {
          chat_id: topic,
          text,
          reply_to_message_id: 'reply',
          reply_markup: { buttons: [] }
        }
      ],
      [
        'editMessageText',
        {
          chat_id: topic,
          message_id: 'fixture-message',
          text: 'Изменённый текст'
        }
      ],
      ['getUploadUrl', { file_name: 'test.png', mime_type: 'image/png' }],
      [
        'sendDocument',
        {
          chat_id: topic,
          file_id: 'file1',
          file_name: 'a.txt',
          file_size: 8,
          mime_type: 'text/plain'
        }
      ],
      [
        'sendPhoto',
        {
          chat_id: topic,
          file_id: 'file2',
          file_name: 'b.png',
          file_size: 16,
          caption: 'Фото'
        }
      ],
      ['deleteMessage', { chat_id: topic, message_id: 'fixture-message' }],
      ['getChat', { chat_id: topic }],
      ['getChatMembersCount', { chat_id: topic }],
      ['getWebhookInfo', {}],
      ['deleteWebhook', {}]
    ];
    for (const [method, body] of cases)
      records.push([method, await sdk.call(method, body)]);
    for (const [method, body] of [
      ['setWebhook', { url: 'http://fixture.invalid' }],
      [
        'setWebhook',
        { url: 'https://fixture.invalid', secret: '', allowed_updates: 3 }
      ],
      [
        'setMyCommands',
        { commands: [{ command: 'bad space', description: '' }] }
      ]
    ]) {
      const rejected = await http(
        target.base,
        '/api/bot' + token + '/' + method,
        'POST',
        body
      );
      assert.equal(rejected.status, 400);
      records.push(rejected);
    }
    const denied = await http(
      target.base,
      '/api/bot' + token + '/getChat',
      'POST',
      { chat_id: 'forbidden' }
    );
    assert.equal(denied.body.ok, false);
    records.push(denied);
    const foreignEdit = await http(
      target.base,
      '/api/bots/' + id,
      'PATCH',
      { displayName: 'Чужой' },
      fAuth
    );
    assert.equal(foreignEdit.status, 404);
    records.push(foreignEdit);
    const profileUpdate = await http(
      target.base,
      '/api/bots/' + id,
      'PATCH',
      { displayName: 'Проверка 2', description: 'Описание' },
      auth
    );
    assert.equal(profileUpdate.status, 200);
    delete profileUpdate.body.result.id;
    records.push(profileUpdate);
    const commandInfo = await http(
      target.base,
      '/api/bots/chat-users/' + botUser + '/commands',
      'GET',
      undefined,
      fAuth
    );
    assert.equal(commandInfo.status, 200);
    delete commandInfo.body.result.id;
    records.push(commandInfo);
    const evt = {
      topicId: topic,
      message: {
        id: randomUUID(),
        topicId: topic,
        senderUserId: owner,
        createdAt: date,
        text,
        senderUser: { initials: 'Тест' }
      },
      senderUserId: owner
    };
    let offset = 0;
    for (const [key, field] of [
      ['message.new', 'message'],
      ['message.edit', 'edited_message'],
      ['message.delete', 'deleted_message']
    ]) {
      wire.publish('chat.events', key, Buffer.from(JSON.stringify(evt)), {
        contentType: 'application/json',
        messageId: randomUUID()
      });
      const changes = await sdk.call('getUpdates', { timeout: 6, offset });
      assert.equal(changes.length, 1, key);
      const item = changes[0];
      assert.equal(item[field].message_id, evt.message.id);
      offset = Number(item.update_id) + 1;
      item[field].message_id = 'fixture-id';
      records.push([key, typeof item.update_id, item[field]]);
    }
    assert.deepEqual(await sdk.call('getUpdates', { timeout: 0, offset }), []);
    await deliveryFromStoredWebhook(target, db, wire, sdk, id, evt, offset);
    await readSnapshotWithOtherServer(db, other, id, token, auth);
    const rotated = await http(
      target.base,
      '/api/bots/' + id + '/regenerate-token',
      'POST',
      {},
      auth
    );
    assert.notEqual(rotated.body.result.token, token);
    assert.equal(
      (await http(target.base, '/api/bot' + token + '/getMe', 'POST', {}))
        .status,
      401
    );
    assert.equal(
      (
        await http(
          target.base,
          '/api/bot' + rotated.body.result.token + '/getMe',
          'POST',
          {}
        )
      ).status,
      201
    );
    assert.equal(
      (
        await http(
          target.base,
          '/api/bots/' + id + '/activate',
          'POST',
          {},
          auth
        )
      ).status,
      201
    );
    assert.equal(
      (
        await http(
          target.base,
          '/api/bots/' + id + '/deactivate',
          'POST',
          {},
          auth
        )
      ).status,
      201
    );
    assert.equal(
      (await db.query('SELECT count(*) AS n FROM bots WHERE id=$1', [id]))
        .rows[0].n,
      '0'
    );
    assert.equal(
      (
        await db.query('SELECT count(*) AS n FROM updates WHERE bot_id=$1', [
          id
        ])
      ).rows[0].n,
      '0'
    );
    // Membership lookup is an internal cache detail. Compare actual business messages on the wire.
    const businessRpc = rpc
      .filter(
        x => !['bot.get_topic_members', 'bot.get_user_topics'].includes(x.key)
      )
      .map(({ key, data }) => {
        if (data.ex?.botId) data.ex.botId = 1;
        return { key, data };
      });
    records.push(businessRpc);
    return records;
  } finally {
    await wire.close();
    await conn.close();
    await db.end();
  }
}

(async () => {
  const a = settings('NODE'),
    b = settings('RUST');
  assert.notEqual(a.database, b.database);
  assert.notEqual(a.rabbit, b.rabbit);
  assert.notEqual(a.base, b.base);
  const name = 'parity_' + randomUUID().replaceAll('-', '').slice(0, 12);
  const first = await exercise(a, name, b);
  const second = await exercise(b, name, a);
  assert.deepStrictEqual(second, first);
  console.log(
    'Matched ' +
      first.length +
      ' responses, update payloads and RPC records, including SDK, rotation and database effects.'
  );
})().catch(err => {
  console.error(err.message.replace(/\b\d+:[0-9a-f]{64}/g, '[redacted]'));
  process.exitCode = 1;
});
