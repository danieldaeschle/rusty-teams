import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {setImmediate} from 'node:timers/promises';
import {runInNewContext} from 'node:vm';

const worker = readFileSync(new URL('../assets/trouter.js', import.meta.url), 'utf8');

async function connectedWorker() {
  let now = 0, socket, maintain;
  const timers = new Map();
  const statuses = [];
  const window = {__chatsvcRealtime: (payload) => {
    const event = JSON.parse(payload);
    if (event.channel === 'status') statuses.push(event.kind);
  }};
  window.top = window;
  const context = {
    window, location: {origin: 'https://teams.live.com'}, Date: {now: () => now},
    crypto: {randomUUID: () => 'test'}, fetch: async () => ({ok: true}),
    setInterval: (callback) => { maintain = callback; }, clearInterval() {},
    setTimeout: (callback, delay) => { timers.set(delay, callback); return delay; },
    clearTimeout: (delay) => timers.delete(delay),
    WebSocket: class {
      constructor() { socket = this; this.readyState = 1; }
      send() {}
      close() { this.readyState = 3; this.onclose(); }
    },
  };
  runInNewContext(worker, context);
  window.__chatsvcTrouter.ensure({host: 'example.invalid', token: 'test'});
  const connected = async () => {
    socket.onmessage({data: '5:::{"name":"trouter.connected","args":[{"surl":"test"}]}'});
    await setImmediate();
    assert.equal(statuses.at(-1), 'connected');
  };
  await connected();
  return {
    statuses, get socket() { return socket; },
    async tick(minutes, response) {
      now += minutes * 60_000;
      socket.onmessage({data: '2::'});
      context.fetch = async () => response;
      maintain();
      await setImmediate();
    },
    async reconnect() {
      context.fetch = async () => ({ok: true});
      timers.get(2000)();
      await connected();
    },
  };
}

test('only a failed renewal reconnects a responsive socket', async () => {
  const worker = await connectedWorker();
  await worker.tick(41, {ok: true});
  await worker.tick(1, {ok: false, status: 503});
  assert.deepEqual(worker.statuses, ['connected']);
  await worker.tick(40, {ok: false, status: 503});
  assert.deepEqual(worker.statuses, ['connected', 'error', 'disconnected']);
  await worker.reconnect();
});

test('a late renewal failure cannot disconnect the replacement socket', async () => {
  const worker = await connectedWorker();
  let fail;
  await worker.tick(41, new Promise((_, reject) => { fail = reject; }));
  worker.socket.close();
  await worker.reconnect();
  fail(new Error('offline'));
  await setImmediate();
  assert.deepEqual(worker.statuses, ['connected', 'disconnected', 'connected']);
  assert.equal(worker.socket.readyState, 1);
});

test('a late failure cannot undo a successful renewal on the same socket', async () => {
  const worker = await connectedWorker();
  let fail;
  await worker.tick(41, new Promise((_, reject) => { fail = reject; }));
  await worker.tick(0.5, {ok: true});
  fail(new Error('offline'));
  await setImmediate();
  assert.deepEqual(worker.statuses, ['connected']);
});

test('a late success cannot postpone renewal on the replacement socket', async () => {
  const worker = await connectedWorker();
  let finish;
  await worker.tick(41, new Promise((resolve) => { finish = resolve; }));
  worker.socket.close();
  await worker.reconnect();
  await worker.tick(2, {ok: true});
  finish({ok: true});
  await setImmediate();
  await worker.tick(39, {ok: false, status: 503});
  assert.deepEqual(worker.statuses, ['connected', 'disconnected', 'connected', 'error', 'disconnected']);
});
