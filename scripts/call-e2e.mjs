// Call end-to-end test with Daniel's real account and the deployed Windows app, no second person needed.
// The Windows app hosts a fresh Meet now without lobby through `teams.exe --join`; its mic is VB-CABLE fed with a speech file.
// An anonymous Teams web guest (own incognito context) joins with a second speech file as its mic,
// and process loopback records what the app plays. Both directions must show speech with pauses.
// After audio it runs the video, screen share, mute and rejoin scenarios and judges each from both sides' stats.
// The video the guest receives is recorded to <work dir>/guest-video-*.webm with a contact sheet and frame times.
// Usage: node scripts/call-e2e.mjs <work dir> [meeting link]
// VIDEO_ONLY=1 checks only the camera picture and leaves the default mic and speaker alone.
// The default speaker is muted during the run (AUDIBLE=1 keeps it); start the guest browser with --mute-audio too.
// On Linux and macOS the app's sign-in Chrome talks over a private pipe and has no port: start the
// app with TEAMS_DEBUG_PORT=1 for OWN_CDP (anything on the computer can then drive that session).
import { spawn, execFileSync } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { guestNow, measureFrames, saveRecordings, VIDEO_RECORDER } from './guest-video.mjs';
import { Browser, FAKE_MEDIA, NO_L16, PEER_HOOK, PEER_STATS } from './teams-web-cdp.mjs';

const [workDir, givenLink] = process.argv.slice(2);
const OWN_ENDPOINT = process.env.OWN_CDP ?? 'http://127.0.0.1:9222';
const PROBE_DIR = process.env.PROBE_DIR ?? '/mnt/c/Users/dd/AppData/Local/Temp/call-e2e';
const TEAMS_EXE = process.env.TEAMS_EXE ?? '/mnt/c/Users/dd/AppData/Local/Programs/ms-teams-linux/teams.exe';
const POWERSHELL = '/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe';
const TASKLIST = '/mnt/c/Windows/System32/tasklist.exe';
const SCRIPT_DIR = new URL('.', import.meta.url).pathname;
const REPO_DIR = new URL('..', import.meta.url).pathname;
const APP_START_WAIT_MS = 40_000;
const WEB_JOIN_TIMEOUT_MS = 90_000;
const APP_JOIN_WAIT_MS = 25_000;
const MEASURE_SECONDS = 30;
const WINDOW_MS = 250;
const STEP_REPEAT_MS = 15_000;
const ADMIT_INTERVAL_MS = 5_000;
const WEB_JOIN_STEPS = ['Continue on this browser', 'Not now', '=Join now', '=Join'];
const GUEST_NAME = 'Call e2e guest';
const LOBBY_TEXTS = ['let you in shortly', 'should let you in soon'];
const WEB_THRESHOLD = { speech: 0.005, floor: 0.0005 };
const APP_THRESHOLD = { speech: 200, floor: 20 };
const SPEECH_TO_PAUSE = 4;
const SCENARIO_SETTLE_MS = 8_000;
const VIDEO_ONLY = Boolean(process.env.VIDEO_ONLY);
const SCENARIO_MEASURE_MS = VIDEO_ONLY ? 30_000 : 8_000;
const STATS_WAIT_MS = 1_500;
const MIN_FRAMES = 30;
const MIN_CAMERA_FPS = 20;
const MAX_CAMERA_FREEZE_MS = 1_000;

const windowsPath = (path) => execFileSync('wslpath', ['-w', path]).toString().trim();
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const log = (message) => console.error(`[${new Date().toISOString().slice(11, 19)}] ${message}`);

function defaultAudio(...args) {
  const script = windowsPath(SCRIPT_DIR + 'default-audio.ps1');
  return execFileSync(POWERSHELL, ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', script, ...args]).toString().trim();
}

function createMeeting() {
  return execFileSync('cargo', ['run', '-q', '-p', 'chatsvc', '--example', 'create_test_meeting'], { cwd: REPO_DIR, stdio: ['ignore', 'pipe', 'inherit'] })
    .toString()
    .trim();
}

function teamsProcessId() {
  const rows = execFileSync(TASKLIST, ['/FI', 'IMAGENAME eq teams.exe', '/FO', 'CSV', '/NH']).toString().trim().split(/\r?\n/);
  const processes = rows
    .map((row) => row.split('","').map((cell) => cell.replace(/"/g, '')))
    .filter((cells) => cells[0]?.toLowerCase() === 'teams.exe')
    .map((cells) => ({ id: Number(cells[1]), memory: Number(cells[4].replace(/\D/g, '')) }));
  processes.sort((left, right) => right.memory - left.memory);
  return processes[0]?.id;
}

function runTeams(...args) {
  spawn(TEAMS_EXE, args, { detached: true, stdio: 'ignore' }).unref();
}

function runProbe(...args) {
  return new Promise((resolve, reject) => {
    const child = spawn(PROBE_DIR + '/audio_probe.exe', args, { stdio: ['ignore', 'pipe', 'pipe'] });
    let output = '';
    let errors = '';
    child.stdout.on('data', (chunk) => (output += chunk));
    child.stderr.on('data', (chunk) => (errors += chunk));
    child.on('error', reject);
    child.on('exit', (code) => (code === 0 ? resolve(output) : reject(new Error(`audio_probe ${args[0]}: ${errors.trim()}`))));
  });
}

const speechDataUrl = () => `data:audio/wav;base64,${readFileSync(PROBE_DIR + '/web.wav').toString('base64')}`;

// Taps every received audio track, so the level does not depend on headless Chrome playing it out.
const REMOTE_AUDIO_TAP = `(() => {
  window.__remoteAudio = { sum: 0, count: 0, packets: 0 };
  const tapped = new WeakSet();
  const tap = async (track) => {
    tapped.add(track);
    const reader = new MediaStreamTrackProcessor({ track }).readable.getReader();
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      const samples = new Float32Array(value.numberOfFrames);
      value.copyTo(samples, { planeIndex: 0, format: 'f32-planar' });
      value.close();
      for (const sample of samples) window.__remoteAudio.sum += sample * sample;
      window.__remoteAudio.count += samples.length;
    }
  };
  setInterval(() => {
    for (const peer of window.__pcs || []) {
      for (const receiver of peer.getReceivers()) {
        if (receiver.track && receiver.track.kind === 'audio' && !tapped.has(receiver.track)) tap(receiver.track).catch(() => {});
      }
    }
  }, 500);
})();`;

const INBOUND_AUDIO = `(async () => {
  let energy = 0, duration = 0;
  for (const peer of window.__pcs || []) {
    if (peer.connectionState === 'closed') continue;
    (await peer.getStats()).forEach((entry) => {
      if (entry.type === 'inbound-rtp' && entry.kind === 'audio') { energy += entry.totalAudioEnergy || 0; duration += entry.totalSamplesDuration || 0; }
    });
  }
  return { ...window.__remoteAudio, energy, duration };
})()`;

const GUEST_SENDING = `(async () => {
  let energy = 0, duration = 0, packets = 0;
  for (const peer of window.__pcs || []) {
    if (peer.connectionState === 'closed') continue;
    (await peer.getStats()).forEach((entry) => {
      if (entry.type === 'media-source' && entry.kind === 'audio') { energy += entry.totalAudioEnergy || 0; duration += entry.totalSamplesDuration || 0; }
      if (entry.type === 'outbound-rtp' && entry.kind === 'audio') packets += entry.packetsSent || 0;
    });
  }
  return { level: duration > 0 ? Math.sqrt(energy / duration) : 0, packets };
})()`;
const LOCATE = (step) => `(() => {
  const onlyExact = ${JSON.stringify(step.startsWith('='))};
  const wanted = ${JSON.stringify(step.replace(/^=/, ''))}.toLowerCase();
  const nodes = [...document.querySelectorAll('button, [role=button], [role=menuitem], a')];
  const label = (node) => ((node.getAttribute('aria-label') || '') + ' ' + (node.innerText || '') + ' ' + (node.getAttribute('title') || '')).trim().toLowerCase();
  const visible = nodes.filter((node) => node.getClientRects().length && !node.disabled && node.getAttribute('aria-disabled') !== 'true');
  const exact = visible.find((node) => (node.innerText || '').trim().toLowerCase() === wanted || (node.getAttribute('aria-label') || '').trim().toLowerCase() === wanted);
  const target = exact || (onlyExact ? null : visible.find((node) => label(node).includes(wanted)));
  if (!target) return null;
  target.scrollIntoView({ block: 'center' });
  target.click();
  return label(target).slice(0, 80);
})()`;

const AUDIO_DECODER = `(async () => {
    const out = [];
    for (const peer of window.__pcs || []) {
      const stats = await peer.getStats();
      stats.forEach((entry) => {
        if (entry.type !== 'inbound-rtp' || entry.kind !== 'audio') return;
        const codec = entry.codecId && stats.get(entry.codecId);
        out.push({ ssrc: entry.ssrc, mid: entry.mid, packets: entry.packetsReceived, discarded: entry.packetsDiscarded, lost: entry.packetsLost, samples: entry.totalSamplesReceived, concealed: entry.concealedSamples, emitted: entry.jitterBufferEmittedCount, decoder: entry.decoderImplementation, codec: codec ? codec.mimeType + '/' + codec.payloadType : null, bytes: entry.bytesReceived });
      });
      out.push({ transforms: peer.getReceivers().map((receiver) => receiver.track && receiver.track.kind + ':' + Boolean(receiver.transform)) });
    }
    return out;
  })()`;
const CONNECTED = `(window.__pcs || []).some((peer) => peer.connectionState === 'connected')`;
const TEAMS_ORIGINS = ['https://teams.cloud.microsoft', 'https://teams.microsoft.com'];

class GuestTab {
  constructor(browser) { this.browser = browser; }
  async open(link) {
    this.contextId = (await this.browser.send('Target.createBrowserContext', { disposeOnDetach: false })).browserContextId;
    const context = this.contextId ? { browserContextId: this.contextId } : {};
    const { targetId } = await this.browser.send('Target.createTarget', { url: 'about:blank', ...context });
    this.targetId = targetId;
    const { sessionId } = await this.browser.send('Target.attachToTarget', { targetId, flatten: true });
    this.sessionId = sessionId;
    await this.browser.send('Page.enable', {}, sessionId);
    await this.browser.send('Runtime.enable', {}, sessionId);
    await this.browser.send('Page.addScriptToEvaluateOnNewDocument', { source: PEER_HOOK }, sessionId);
    await this.browser.send('Page.addScriptToEvaluateOnNewDocument', { source: NO_L16 }, sessionId);
    await this.browser.send('Page.addScriptToEvaluateOnNewDocument', { source: REMOTE_AUDIO_TAP }, sessionId);
    await this.browser.send('Page.addScriptToEvaluateOnNewDocument', { source: VIDEO_RECORDER }, sessionId);
    await this.browser.send('Page.addScriptToEvaluateOnNewDocument', { source: FAKE_MEDIA(speechDataUrl()) }, sessionId);
    for (const origin of TEAMS_ORIGINS) {
      await this.browser.send('Browser.grantPermissions', { permissions: ['audioCapture', 'videoCapture'], origin, ...context }).catch(() => {});
    }
    await this.browser.send('Emulation.setFocusEmulationEnabled', { enabled: true }, sessionId).catch(() => {});
    await this.browser.send('Page.navigate', { url: link }, sessionId);
  }
  async evaluate(expression) {
    const result = await this.browser.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, this.sessionId);
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? 'evaluate failed');
    return result.result.value;
  }
  async join() {
    const deadline = Date.now() + WEB_JOIN_TIMEOUT_MS;
    const clickedAt = new Map();
    while (Date.now() < deadline) {
      const inLobby = await this.evaluate(`${JSON.stringify(LOBBY_TEXTS)}.some((text) => document.body.innerText.includes(text))`).catch(() => false);
      if (!inLobby && (await this.evaluate(CONNECTED).catch(() => false))) return true;
      await this.activate();
      await this.typeName();
      for (const step of WEB_JOIN_STEPS) {
        if (Date.now() - (clickedAt.get(step) ?? 0) < STEP_REPEAT_MS) continue;
        if (await this.click(step)) {
          clickedAt.set(step, Date.now());
          log(`web: clicked "${step}"`);
        }
      }
      await delay(2000);
    }
    return false;
  }
  async click(step) {
    return this.evaluate(LOCATE(step)).catch(() => null);
  }
  async activate() {
    for (const type of ['mousePressed', 'mouseReleased']) {
      await this.browser.send('Input.dispatchMouseEvent', { type, x: 5, y: 5, button: 'left', clickCount: 1 }, this.sessionId).catch(() => {});
    }
  }
  async playbackState() {
    return this.evaluate(`[...document.querySelectorAll('audio, video')].map((element) => ({ tag: element.tagName, paused: element.paused, muted: element.muted, volume: element.volume, tracks: element.srcObject ? element.srcObject.getTracks().map((track) => track.kind + ':' + track.readyState + ':' + (track.muted ? 'muted' : 'live')) : [] }))`).catch((error) => error.message);
  }
  async typeName() {
    const focused = await this.evaluate(`(() => {
      const input = document.querySelector('input[placeholder*="name" i]');
      if (!input || input.value) return false;
      input.focus(); return true;
    })()`).catch(() => false);
    if (focused) await this.browser.send('Input.insertText', { text: GUEST_NAME }, this.sessionId);
  }
  async shot(path) {
    const { data } = await this.browser.send('Page.captureScreenshot', { format: 'png' }, this.sessionId);
    writeFileSync(path, Buffer.from(data, 'base64'));
  }
  async close() {
    if (this.targetId) await this.browser.send('Target.closeTarget', { targetId: this.targetId }).catch(() => {});
    if (this.contextId) await this.browser.send('Target.disposeBrowserContext', { browserContextId: this.contextId }).catch(() => {});
  }
}

async function sampleWeb(tab, seconds) {
  const levels = [];
  let previous = await tab.evaluate(INBOUND_AUDIO);
  const end = Date.now() + seconds * 1000;
  while (Date.now() < end) {
    await delay(WINDOW_MS);
    const current = await tab.evaluate(INBOUND_AUDIO);
    const count = current.count - previous.count;
    const duration = current.duration - previous.duration;
    if (count > 0) levels.push(Math.sqrt((current.sum - previous.sum) / count));
    else levels.push(duration > 0 ? Math.sqrt((current.energy - previous.energy) / duration) : 0);
    previous = current;
  }
  return levels;
}

function judge(levels, threshold) {
  const sorted = [...levels].sort((left, right) => left - right);
  const percentile = (share) => sorted[Math.min(sorted.length - 1, Math.floor(share * sorted.length))] ?? 0;
  const [p10, p90] = [percentile(0.1), percentile(0.9)];
  const speech = p90 >= threshold.speech;
  const pauses = p90 >= SPEECH_TO_PAUSE * Math.max(p10, threshold.floor);
  return { pass: speech && pauses, p10, p90, windows: levels.length };
}


async function appStats(workDir) {
  const path = workDir + '/app-stats.json';
  writeFileSync(path, '');
  runTeams('--call', `stats ${windowsPath(path)}`);
  const deadline = Date.now() + 10_000;
  while (Date.now() < deadline) {
    await delay(STATS_WAIT_MS);
    const text = readFileSync(path, 'utf8');
    if (text) return JSON.parse(text);
  }
  throw new Error('the app wrote no stats');
}

const sum = (entries, key) => entries.reduce((total, entry) => total + (entry[key] || 0), 0);

async function guestVideo(tab) {
  const stats = await tab.evaluate(PEER_STATS);
  return {
    decoded: sum(stats.videoIn, 'decoded'),
    widest: Math.max(0, ...stats.videoIn.map((entry) => entry.width || 0)),
    sentFrames: sum(stats.videoOut, 'frames'),
  };
}

async function measure(tab, workDir) {
  const [appBefore, guestBefore] = [await appStats(workDir), await guestVideo(tab)];
  const measuredFrom = await guestNow(tab);
  await delay(SCENARIO_MEASURE_MS);
  const guestSees = await measureFrames(tab, measuredFrom, await guestNow(tab));
  const [appAfter, guestAfter] = [await appStats(workDir), await guestVideo(tab)];
  const grew = (after, before, key) => (after[key] || 0) - (before[key] || 0);
  return {
    app: appAfter,
    appVideoOut: grew(appAfter, appBefore, 'videoOutFramesEncoded'),
    appVideoIn: grew(appAfter, appBefore, 'videoInFramesDecoded'),
    appVideoShown: grew(appAfter, appBefore, 'videoFramesPublished'),
    appShareOut: grew(appAfter, appBefore, 'shareOutPackets'),
    appShareIn: grew(appAfter, appBefore, 'shareInPackets'),
    guestVideoIn: guestAfter.decoded - guestBefore.decoded,
    guestWidest: guestAfter.widest,
    guestSees,
    guestVideoOut: guestAfter.sentFrames - guestBefore.sentFrames,
  };
}

const ONLY = process.env.SCENARIOS?.split(',') ?? (VIDEO_ONLY ? ['app-camera-on'] : undefined);

async function scenario(name, report, tab, workDir, act, check) {
  if (ONLY && !ONLY.includes(name)) return;
  log(`scenario: ${name}`);
  try {
    await act();
    await delay(SCENARIO_SETTLE_MS);
    const measured = await measure(tab, workDir);
    const pass = Boolean(check(measured));
    report.scenarios[name] = { pass, ...measured, app: undefined, appState: measured.app };
    log(`scenario ${name}: ${pass ? 'PASS' : 'FAIL'}`);
    if (!pass) {
      await tab.shot(`${workDir}/${name}.png`).catch(() => {});
      report.scenarios[name].guestVideoStreams = (await tab.evaluate(PEER_STATS).catch(() => ({}))).videoIn;
    }
  } catch (error) {
    report.scenarios[name] = { pass: false, error: error.message };
    log(`scenario ${name}: ERROR ${error.message}`);
  }
}

async function guestClick(tab, labels) {
  for (const label of labels) {
    const clicked = await tab.click(label.startsWith('=') ? label : '=' + label);
    if (clicked) {
      log(`guest clicked "${clicked}"`);
      return clicked;
    }
  }
  throw new Error(`guest found none of ${labels.join(', ')}`);
}

async function guestCamera(tab, on) {
  const sending = (await guestVideo(tab)).sentFrames;
  await delay(2_000);
  const isOn = (await guestVideo(tab)).sentFrames > sending;
  if (isOn !== on) await guestClick(tab, [on ? '=Turn camera on' : '=Turn camera off', '=Camera']);
}

async function runScenarios(report, tab, workDir) {
  report.scenarios = {};
  await scenario('app-camera-on', report, tab, workDir, () => runTeams('--call', 'camera on'),
    (m) => m.app.cameraOn && m.appVideoOut >= MIN_FRAMES && m.guestSees.fpsP10 >= MIN_CAMERA_FPS && m.guestSees.longestFreezeMs <= MAX_CAMERA_FREEZE_MS && m.guestSees.changed >= m.guestSees.frames / 2);
  await scenario('guest-camera-on', report, tab, workDir, () => guestCamera(tab, true),
    (m) => m.guestVideoOut >= MIN_FRAMES && m.appVideoIn >= MIN_FRAMES && m.appVideoShown >= MIN_FRAMES);
  await scenario('app-camera-off', report, tab, workDir, () => runTeams('--call', 'camera off'),
    (m) => !m.app.cameraOn && m.appVideoOut < MIN_FRAMES && m.appVideoIn >= MIN_FRAMES);
  await scenario('guest-camera-off', report, tab, workDir, () => guestCamera(tab, false),
    (m) => m.appVideoIn < MIN_FRAMES);
  await scenario('app-share', report, tab, workDir, async () => {
    runTeams('--call', 'share-sources');
    await delay(3_000);
    runTeams('--call', 'share');
  }, (m) => m.app.localShare && m.appShareOut > 50 && m.guestVideoIn >= MIN_FRAMES);
  await scenario('app-stop-share', report, tab, workDir, () => runTeams('--call', 'stop-share'),
    (m) => !m.app.localShare && m.appShareOut < 20);
  await scenario('guest-share', report, tab, workDir, async () => {
    await guestClick(tab, ['Share', 'Share content']);
    await delay(2_000);
    await guestClick(tab, ['Screen', 'Share screen', 'Entire screen']).catch(() => null);
  }, (m) => m.app.screenSharer && m.appShareIn > 50);
  await scenario('guest-stop-share', report, tab, workDir, () => guestClick(tab, ['Stop sharing', 'Stop presenting']),
    (m) => !m.app.screenSharer && m.appShareIn < 20);
  await scenario('app-mute', report, tab, workDir, () => runTeams('--call', 'mute'), (m) => m.app.muted);
  const muteEntry = report.scenarios['app-mute'];
  if (muteEntry) {
    muteEntry.guestHeardWhileMuted = judge(await sampleWeb(tab, 6), WEB_THRESHOLD);
    if (muteEntry.guestHeardWhileMuted.p90 >= WEB_THRESHOLD.speech) muteEntry.pass = false;
  }
  await scenario('app-unmute', report, tab, workDir, () => runTeams('--call', 'unmute'), (m) => !m.app.muted);
  await audioCheck(report, 'app-unmute', tab, workDir, true);
  await scenario('mic-to-other-device', report, tab, workDir, () => runTeams('--call', 'input microphone array'),
    (m) => m.app.inCall && /Device/.test(m.app.input ?? ''));
  await scenario('mic-back-to-cable', report, tab, workDir, () => runTeams('--call', 'input cable output'), (m) => m.app.inCall);
  await audioCheck(report, 'mic-back-to-cable', tab, workDir, true);
  await scenario('leave-and-rejoin', report, tab, workDir, async () => {
    runTeams('--hang-up');
    await delay(8_000);
    runTeams('--join', report.link);
    await delay(APP_JOIN_WAIT_MS);
    runTeams('--unmute');
  }, (m) => m.app.inCall);
  await audioCheck(report, 'leave-and-rejoin', tab, workDir, true);
}

async function audioCheck(report, name, tab, workDir, expectSpeech) {
  const entry = report.scenarios[name];
  if (!entry) return;
  entry.guestHears = judge(await sampleWeb(tab, 8), WEB_THRESHOLD);
  if (entry.guestHears.pass === expectSpeech) return;
  entry.pass = false;
  await tab.shot(`${workDir}/${name}-audio.png`).catch(() => {});
  const before = await tab.evaluate(PEER_STATS).catch(() => ({}));
  await delay(2_000);
  const after = await tab.evaluate(PEER_STATS).catch(() => ({}));
  entry.guestAudio = { peers: after.peers, before: { in: before.audioIn, out: before.audioOut }, after: { in: after.audioIn, out: after.audioOut } };
}

async function checkAudio() {
  runTeams('--unmute');
  const processId = teamsProcessId();
  if (!processId) throw new Error('teams.exe is not running');
  log(`measuring ${MEASURE_SECONDS}s (teams.exe pid ${processId})`);
  const [recorded, webLevels] = await Promise.all([
    runProbe('record-process', String(processId), String(MEASURE_SECONDS), windowsPath(workDir + '/app-heard.wav')),
    sampleWeb(tab, MEASURE_SECONDS),
  ]);
  report.guestSending = await tab.evaluate(GUEST_SENDING).catch((error) => error.message);
  report.guestPlayback = await tab.playbackState();
  report.guestAudioDecoder = await tab.evaluate(AUDIO_DECODER).catch((error) => error.message);
  report.guestSourceLevels = [];
  for (let sample = 0; sample < 10; sample++) {
    report.guestSourceLevels.push(await tab.evaluate(`(window.__pcs || []).flatMap((peer) => peer.getReceivers().filter((receiver) => receiver.track && receiver.track.kind === 'audio').flatMap((receiver) => receiver.getSynchronizationSources().map((source) => Number((source.audioLevel || 0).toFixed(3)))))`).catch((error) => error.message));
    await delay(500);
  }
  report.guestReceiving = await tab.evaluate(PEER_STATS).then((stats) => ({ peers: stats.peers, audioIn: stats.audioIn })).catch((error) => error.message);
  report.appToWeb = judge(webLevels, WEB_THRESHOLD);
  report.webToApp = judge(JSON.parse(recorded).rms, APP_THRESHOLD);
  report.webLevels = webLevels.map((level) => Number(level.toFixed(4)));
  report.appLevels = JSON.parse(recorded).rms;
  await tab.shot(workDir + '/web-in-call.png');
}

const report = { started: new Date().toISOString() };
const missingProbeFiles = (VIDEO_ONLY ? ['web.wav'] : ['audio_probe.exe', 'app.wav', 'web.wav']).filter((name) => !existsSync(PROBE_DIR + '/' + name));
if (missingProbeFiles.length) {
  console.error(`missing in ${PROBE_DIR}: ${missingProbeFiles.join(', ')}`);
  process.exit(2);
}
const savedCapture = VIDEO_ONLY ? null : defaultAudio('get', 'capture');
let speakerWasMuted = null;
const restoreCapture = () => {
  if (savedCapture) defaultAudio('set', 'capture', savedCapture);
  if (speakerWasMuted === '0') defaultAudio('mute', 'render', '0');
};
for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => { restoreCapture(); process.exit(130); });
const browser = await new Browser(OWN_ENDPOINT).connect();
if (!process.env.AUDIBLE && !VIDEO_ONLY) speakerWasMuted = defaultAudio('mute', 'render', '1');
const tab = new GuestTab(browser);
const secondTab = process.env.SECOND_GUEST ? new GuestTab(browser) : null;
try {
  if (!teamsProcessId()) {
    log(`starting the app, waiting ${APP_START_WAIT_MS / 1000}s`);
    runTeams();
    await delay(APP_START_WAIT_MS);
  }
  const link = givenLink ?? createMeeting();
  report.link = link;
  log('meeting ready');
  if (!VIDEO_ONLY) {
    defaultAudio('set', 'capture', 'CABLE Output');
    log('default mic: CABLE Output');
  }
  const playSeconds = Math.ceil((APP_JOIN_WAIT_MS + WEB_JOIN_TIMEOUT_MS) / 1000) + MEASURE_SECONDS + 10 + (process.env.AUDIO_ONLY ? 0 : 360);
  const playing = VIDEO_ONLY ? Promise.resolve() : runProbe('play', 'CABLE Input', windowsPath(PROBE_DIR + '/app.wav'), String(playSeconds));
  playing.catch(() => {});
  runTeams('--join', link);
  log(`app joining, waiting ${APP_JOIN_WAIT_MS / 1000}s`);
  await delay(APP_JOIN_WAIT_MS);
  const joined = await appStats(workDir).catch(() => ({ inCall: false }));
  if (!joined.inCall) throw new Error('the app is not in the call after --join');
  if (VIDEO_ONLY) runTeams('--call', 'mute');
  await tab.open(link);
  const admitting = setInterval(() => runTeams('--admit-all'), ADMIT_INTERVAL_MS);
  report.webJoined = await tab.join().finally(() => clearInterval(admitting));
  if (secondTab) {
    await secondTab.open(link);
    const admittingSecond = setInterval(() => runTeams('--admit-all'), ADMIT_INTERVAL_MS);
    report.secondJoined = await secondTab.join().finally(() => clearInterval(admittingSecond));
    log(`second guest joined: ${report.secondJoined}`);
    runTeams('--call', 'mute');
    await delay(10_000);
    report.secondHearsFirstOnly = await secondTab.evaluate(AUDIO_DECODER).catch((error) => error.message);
    report.firstWhileAppMuted = await tab.evaluate(AUDIO_DECODER).catch((error) => error.message);
  }
  log(`web guest joined: ${report.webJoined}`);
  if (!report.webJoined) {
    await tab.shot(workDir + '/web-join.png');
    throw new Error('Teams web guest did not join, see web-join.png');
  }
  await tab.activate();
  if (!VIDEO_ONLY) await checkAudio();
  if (!process.env.AUDIO_ONLY) await runScenarios(report, tab, workDir);
  await playing.catch((error) => (report.playError = error.message));
} catch (error) {
  report.error = error.message;
} finally {
  if (teamsProcessId()) runTeams('--hang-up');
  if (report.webJoined) report.guestVideo = await saveRecordings(tab, workDir).catch((error) => error.message);
  await tab.close();
  if (secondTab) await secondTab.close();
  restoreCapture();
  log('default mic restored');
  browser.socket.close();
  try {
    log(execFileSync('cargo', ['run', '-q', '-p', 'chatsvc', '--example', 'cleanup_test_chats'], { cwd: REPO_DIR }).toString().trim());
  } catch (error) {
    log('test chat cleanup failed: ' + error.message);
  }
}
const scenariosPass = Object.values(report.scenarios ?? {}).every((entry) => entry.pass);
const audioPass = VIDEO_ONLY || Boolean(report.appToWeb?.pass && report.webToApp?.pass);
report.pass = Boolean(!report.error && (process.env.AUDIO_ONLY || report.scenarios) && audioPass && scenariosPass);
writeFileSync(workDir + '/report.json', JSON.stringify(report, null, 2));
const scenarioSummary = Object.fromEntries(Object.entries(report.scenarios ?? {}).map(([name, entry]) => [name, entry.pass ? 'pass' : `FAIL ${entry.error ?? ''}`.trim()]));
console.log(JSON.stringify({ pass: report.pass, secondHearsFirstOnly: report.secondHearsFirstOnly, firstWhileAppMuted: report.firstWhileAppMuted, guestAudioDecoder: report.guestAudioDecoder, guestPlayback: report.guestPlayback, guestReceiving: report.guestReceiving, appToWeb: report.appToWeb, webToApp: report.webToApp, scenarios: scenarioSummary, guestSending: report.guestSending, guestVideo: report.guestVideo, error: report.error }));
process.exit(report.pass ? 0 : 1);
