// Shows how the real Teams desktop client receives the app's camera, without a second person.
// Teams desktop joins as an anonymous guest ("Join without signing in"), its window is recorded and the
// picture changes around the person are counted: a web guest decodes streams that Teams desktop does not.
// Someone has to sit in front of the camera and move, a still room has no changes to count.
// Needs: the app running on Windows, Teams desktop in English with an account signed in, ffmpeg on Windows and in WSL.
// The Teams window takes the focus while it joins. The default mic and speaker stay as they are.
// Usage: node scripts/desktop-guest.mjs <work dir on a Windows drive> <meeting link> [seconds, default 40]
import { execFileSync, spawn } from 'node:child_process';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';

const [workDir, link, seconds = '40'] = process.argv.slice(2);
if (!workDir || !link) {
  console.error('usage: node scripts/desktop-guest.mjs <work dir> <meeting link> [seconds]');
  process.exit(2);
}
const TEAMS_EXE = process.env.TEAMS_EXE ?? '/mnt/c/Users/dd/AppData/Local/Programs/ms-teams-linux/teams.exe';
const POWERSHELL = '/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe';
const GUEST_NAME = 'Desktop guest';
const PERSON_AREA = process.env.PERSON_AREA ?? 'iw*0.16:ih*0.42:iw*0.36:ih*0.53';
const MIN_CHANGE = 0.1;
const MIN_FPS = 15;
const MAX_STILL_MS = 1_000;
const WAIT_MS = 45_000;

const windowsPath = (path) => execFileSync('wslpath', ['-w', path]).toString().trim();
const delay = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const log = (message) => console.error(`[${new Date().toISOString().slice(11, 19)}] ${message}`);
const app = (...args) => spawn(TEAMS_EXE, args, { detached: true, stdio: 'ignore' }).unref();
const powershell = (...args) => execFileSync(POWERSHELL, ['-NoProfile', '-ExecutionPolicy', 'Bypass', ...args], { timeout: 60_000 }).toString().replace(/\r/g, '').trim();
const desktopScript = windowsPath(new URL('./teams-desktop.ps1', import.meta.url).pathname);
const desktop = (...args) => powershell('-File', desktopScript, ...args.map(String));

async function appStats() {
  const path = `${workDir}/app-stats.json`;
  writeFileSync(path, '');
  app('--call', `stats ${windowsPath(path)}`);
  for (let attempt = 0; attempt < 10; attempt++) {
    await delay(700);
    const text = readFileSync(path, 'utf8');
    if (text) return JSON.parse(text);
  }
  throw new Error('the app wrote no stats');
}

async function waitFor(what, probe) {
  const deadline = Date.now() + WAIT_MS;
  while (Date.now() < deadline) {
    let found = null;
    try { found = await probe(); } catch { /* the window is still loading */ }
    if (found) return found;
    await delay(1_000);
  }
  throw new Error(`waited ${WAIT_MS / 1000} s for ${what}`);
}

const meetingWindow = (title) => desktop('windows').split('\n').map((line) => line.split('|')).find(([, ...name]) => title.test(name.join('|')))?.[0];

async function joinDesktop() {
  if (meetingWindow(/^Meeting join/)) throw new Error('a Teams join page is already open, close it first');
  desktop('open', link.replace(/^https:\/\/[^/]+/, 'msteams:'));
  const signedIn = await waitFor('the join page', () => meetingWindow(/^Meeting join/));
  guest = signedIn;
  await waitFor('"Change to another account"', () => desktop('click', signedIn, '^Change to another account'));
  await waitFor('"Join without signing in"', () => desktop('click', signedIn, '^Join without signing in'));
  guest = await waitFor('the guest join page', () => {
    const handle = meetingWindow(/^Meeting join/);
    return handle && desktop('names', handle, '^Not signed in') && handle;
  });
  const typed = desktop('name-field', guest, GUEST_NAME);
  if (typed !== GUEST_NAME) throw new Error(`the guest name field holds "${typed}"`);
  for (const name of ['^Turn camera off', '^Mute mic']) {
    try { desktop('click', guest, name); } catch { log(`"${name}" not found, already off`); }
  }
  // Its preview holds the camera the app needs, and lets go of it a few seconds after the click.
  await delay(8_000);
}

function record(handle, path) {
  const ffmpeg = powershell('-Command', '(Get-Command ffmpeg).Source');
  const source = `gfxcapture=hwnd=${handle}:max_framerate=60:capture_cursor=0,hwdownload,format=bgra,scale=1280:-2`;
  execFileSync(execFileSync('wslpath', ['-u', ffmpeg]).toString().trim(), ['-v', 'error', '-y', '-filter_complex', source, '-t', seconds, '-fps_mode', 'vfr', '-c:v', 'libx264', '-preset', 'ultrafast', '-crf', '18', windowsPath(path)], { timeout: (Number(seconds) + 60) * 1000 });
}

function judgeMotion(path) {
  const filter = `crop=${PERSON_AREA},format=gray,tblend=all_mode=difference,signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-`;
  const lines = execFileSync('ffmpeg', ['-v', 'error', '-i', path, '-vf', filter, '-fps_mode', 'vfr', '-f', 'null', '-'], { maxBuffer: 1 << 28 }).toString().split('\n');
  const samples = [];
  lines.forEach((line, index) => {
    if (line.startsWith('frame:')) samples.push([Number(line.split('pts_time:')[1]), Number(lines[index + 1].split('=')[1])]);
  });
  const end = samples.at(-1)?.[0] ?? 0;
  const changes = samples.filter((sample) => sample[1] > MIN_CHANGE).map((sample) => sample[0]);
  const edges = [0, ...changes, end];
  const longestStillMs = Math.round(Math.max(...edges.slice(1).map((time, index) => time - edges[index])) * 1000);
  const perSecond = Array.from({ length: Math.floor(end) }, (_, second) => changes.filter((time) => time >= second && time < second + 1).length);
  const fps = Number((changes.length / Math.max(1, end)).toFixed(1));
  return { pass: fps >= MIN_FPS && longestStillMs <= MAX_STILL_MS, fps, longestStillMs, perSecond };
}

mkdirSync(workDir, { recursive: true });
let guest = null;
const report = { started: new Date().toISOString() };
if ((await appStats()).inCall) {
  console.error('the app is in a call, not starting');
  process.exit(3);
}
try {
  // The link must open before the app joins: with the same account in the call Teams offers no other account.
  await joinDesktop();
  log('guest page ready');
  app('--join', link);
  await waitFor('the app to join', async () => (await appStats()).inCall);
  app('--call', 'mute');
  app('--call', 'camera on');
  desktop('click', guest, '^Join now');
  await waitFor('the camera in Teams desktop', () => {
    app('--admit-all');
    return desktop('names', guest, 'video is on');
  });
  await delay(8_000);
  log(`recording ${seconds} s`);
  const video = `${workDir}/desktop-guest.mp4`;
  const before = await appStats();
  record(guest, video);
  const after = await appStats();
  report.appFps = Number(((after.videoOutFramesEncoded - before.videoOutFramesEncoded) / Number(seconds)).toFixed(1));
  if (!after.cameraOn || report.appFps < MIN_FPS) throw new Error(`the app sent ${report.appFps} fps, camera on: ${after.cameraOn}, so this run says nothing about the receiver`);
  Object.assign(report, { video, ...judgeMotion(video) });
} catch (error) {
  report.error = error.message;
} finally {
  if (guest) {
    try { desktop('click', guest, '^(Leave|Cancel)$'); } catch { log('Teams desktop had no Leave button'); }
  }
  app('--hang-up');
}
report.pass = Boolean(report.pass && !report.error);
writeFileSync(`${workDir}/desktop-guest.json`, JSON.stringify(report, null, 2));
console.log(JSON.stringify(report));
process.exit(report.pass ? 0 : 1);
