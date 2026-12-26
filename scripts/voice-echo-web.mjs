// Teams web baseline for the voice measurement (#816): the Echo test call in a signed-in, headless Chrome.
// The mic is a speech file (no Chrome audio processing), the received audio is tapped before playout
// and written as 48 kHz mono 16-bit WAV, so it compares one to one with `echo_call --wav` in file mode.
// Chrome: headless, own profile, CDP on OWN_CDP (default http://127.0.0.1:9222), signed in to Teams.
// Usage: node scripts/voice-echo-web.mjs <speech.wav> <received.wav> [seconds]
import { readFileSync, writeFileSync } from 'node:fs';
import { Browser, FAKE_MEDIA, NO_L16, PEER_HOOK } from './teams-web-cdp.mjs';

const ENDPOINT = process.env.OWN_CDP ?? 'http://127.0.0.1:9222';
const TEAMS_URL = 'https://teams.cloud.microsoft/';
const SAMPLE_RATE = 48_000;
const LOAD_LIMIT_MS = 90_000;
const CONNECT_LIMIT_MS = 45_000;
const APP_SETTLE_MS = 8_000;
const MENU_STEPS = ['settings and more', 'settings', 'devices', 'make a test call'];

const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const log = (message) => console.error(`[${new Date().toISOString().slice(11, 19)}] ${message}`);

// Keeps every received audio frame (channel 0) per track until the page is asked for it.
const RECORDER = `(() => {
  window.__received = [];
  const tapped = new WeakSet();
  const tap = async (track) => {
    tapped.add(track);
    const recording = { chunks: [], length: 0, sampleRates: new Set() };
    window.__received.push(recording);
    const reader = new MediaStreamTrackProcessor({ track }).readable.getReader();
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      const samples = new Float32Array(value.numberOfFrames);
      value.copyTo(samples, { planeIndex: 0, format: 'f32-planar' });
      recording.sampleRates.add(value.sampleRate);
      value.close();
      recording.chunks.push(samples);
      recording.length += samples.length;
    }
  };
  setInterval(() => {
    for (const peer of window.__pcs || []) {
      for (const receiver of peer.getReceivers()) {
        if (receiver.track && receiver.track.kind === 'audio' && !tapped.has(receiver.track)) tap(receiver.track).catch(() => {});
      }
    }
  }, 200);
})();`;

// The track that carried the call is the longest one; a renegotiation leaves short ones behind.
const RECEIVED_PCM = `(() => {
  const recording = window.__received.reduce((longest, candidate) => (!longest || candidate.length > longest.length ? candidate : longest), null);
  if (!recording || recording.length === 0) return { base64: '', sampleRates: [] };
  const { chunks, length } = recording;
  const pcm = new Int16Array(length);
  let offset = 0;
  for (const chunk of chunks) for (const sample of chunk) pcm[offset++] = Math.max(-32768, Math.min(32767, Math.round(sample * 32768)));
  let binary = '';
  const bytes = new Uint8Array(pcm.buffer);
  for (let index = 0; index < bytes.length; index += 0x8000) binary += String.fromCharCode(...bytes.subarray(index, index + 0x8000));
  return { base64: btoa(binary), sampleRates: [...recording.sampleRates] };
})()`;

const INBOUND_AUDIO = `(async () => {
  const out = [];
  for (const peer of window.__pcs || []) {
    const stats = await peer.getStats();
    stats.forEach((entry) => {
      if (entry.type !== 'inbound-rtp' || entry.kind !== 'audio') return;
      const codec = entry.codecId && stats.get(entry.codecId);
      out.push({ codec: codec ? codec.mimeType + ' ' + (codec.sdpFmtpLine || '') : null, packets: entry.packetsReceived, lost: entry.packetsLost, samples: entry.totalSamplesReceived, concealed: entry.concealedSamples, bytes: entry.bytesReceived });
    });
  }
  return out;
})()`;

const CONNECTED = `(window.__pcs || []).some((peer) => peer.connectionState === 'connected')`;
const ALL_CLOSED = `(window.__pcs || []).length > 0 && (window.__pcs || []).every((peer) => ['closed', 'failed'].includes(peer.connectionState))`;

const FIND = (label) => `(() => {
  const wanted = ${JSON.stringify(label)};
  const text = (node) => ((node.getAttribute('aria-label') || '') + ' ' + (node.innerText || '')).trim().toLowerCase();
  const roles = [...document.querySelectorAll('button, [role=button], [role=menuitem], [role=tab], [role=option], a')].filter((node) => node.getClientRects().length);
  let node = roles.find((candidate) => text(candidate) === wanted)
    || [...document.querySelectorAll('body *')].filter((candidate) => candidate.getClientRects().length && (candidate.innerText || '').trim().toLowerCase() === wanted).pop();
  if (!node) return null;
  node.scrollIntoView({ block: 'center' });
  const rect = node.getBoundingClientRect();
  return { x: rect.x + rect.width / 2, y: rect.y + rect.height / 2 };
})()`;

function wav(pcmBytes) {
  const header = Buffer.alloc(44);
  header.write('RIFF', 0);
  header.writeUInt32LE(36 + pcmBytes.length, 4);
  header.write('WAVEfmt ', 8);
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20);
  header.writeUInt16LE(1, 22);
  header.writeUInt32LE(SAMPLE_RATE, 24);
  header.writeUInt32LE(SAMPLE_RATE * 2, 28);
  header.writeUInt16LE(2, 32);
  header.writeUInt16LE(16, 34);
  header.write('data', 36);
  header.writeUInt32LE(pcmBytes.length, 40);
  return Buffer.concat([header, pcmBytes]);
}

class Tab {
  constructor(browser) { this.browser = browser; }
  async open(speechPath) {
    const { targetId } = await this.browser.send('Target.createTarget', { url: 'about:blank' });
    this.targetId = targetId;
    this.sessionId = (await this.browser.send('Target.attachToTarget', { targetId, flatten: true })).sessionId;
    const speechUrl = `data:audio/wav;base64,${readFileSync(speechPath).toString('base64')}`;
    await this.send('Page.enable');
    await this.send('Runtime.enable');
    for (const source of [PEER_HOOK, NO_L16, RECORDER, FAKE_MEDIA(speechUrl)]) await this.send('Page.addScriptToEvaluateOnNewDocument', { source });
    await this.send('Emulation.setFocusEmulationEnabled', { enabled: true }).catch(() => {});
    await this.send('Page.navigate', { url: TEAMS_URL });
  }
  send(method, params = {}) { return this.browser.send(method, params, this.sessionId); }
  async evaluate(expression) {
    const result = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? 'evaluate failed');
    return result.result.value;
  }
  async waitFor(expression, limitMs) {
    const started = Date.now();
    while (Date.now() - started < limitMs) {
      const value = await this.evaluate(expression).catch(() => null);
      if (value) return value;
      await delay(500);
    }
    return null;
  }
  async click(label) {
    const point = await this.waitFor(FIND(label), 20_000);
    if (!point) throw new Error(`no "${label}" on the page`);
    for (const type of ['mouseMoved', 'mousePressed', 'mouseReleased']) {
      await this.send('Input.dispatchMouseEvent', { type, x: point.x, y: point.y, button: 'left', clickCount: 1 });
    }
    await delay(1_500);
  }
  close() { return this.browser.send('Target.closeTarget', { targetId: this.targetId }).catch(() => {}); }
}

const [speechPath, outputPath, secondsText] = process.argv.slice(2);
if (!speechPath || !outputPath) {
  console.error('usage: node scripts/voice-echo-web.mjs <speech.wav> <received.wav> [seconds]');
  process.exit(2);
}
const listenMs = Number(secondsText ?? 45) * 1_000;
const browser = await new Browser(ENDPOINT).connect();
const tab = new Tab(browser);
try {
  await tab.open(speechPath);
  if (!(await tab.waitFor(FIND('settings and more'), LOAD_LIMIT_MS))) throw new Error('Teams web did not load signed in');
  log('Teams web loaded');
  await delay(APP_SETTLE_MS);
  for (const step of MENU_STEPS) await tab.click(step);
  if (!(await tab.waitFor(CONNECTED, CONNECT_LIMIT_MS))) throw new Error('test call did not connect');
  log('test call connected');
  const started = Date.now();
  let inbound = [];
  while (Date.now() - started < listenMs && !(await tab.evaluate(ALL_CLOSED))) {
    const current = await tab.evaluate(INBOUND_AUDIO);
    if (current.length) inbound = current;
    await delay(1_000);
  }
  log(`listened ${Math.round((Date.now() - started) / 1000)} s`);
  console.log(JSON.stringify(inbound));
  const { base64, sampleRates } = await tab.evaluate(RECEIVED_PCM);
  if (!base64) throw new Error('no audio received');
  if (sampleRates.some((rate) => rate !== SAMPLE_RATE)) throw new Error(`received audio at ${sampleRates} Hz, expected ${SAMPLE_RATE}`);
  writeFileSync(outputPath, wav(Buffer.from(base64, 'base64')));
  log(`wrote ${outputPath}`);
} catch (error) {
  log(`failed: ${error.message}`);
  process.exitCode = 1;
} finally {
  await tab.close();
  process.exit(process.exitCode ?? 0);
}
