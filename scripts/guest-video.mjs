// Records what the guest receives as video: one WebM per remote track plus the arrival time of every frame,
// so a run shows freezes and low frame rates that a decoded frame count hides.
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const FREEZE_MS = 500;
const SHEET_COLUMNS = 6;
const SHEET_ROWS = 5;
const PULL_BYTES = 4_000_000;
const PROBE_WIDTH = 160;
const PROBE_HEIGHT = 90;

export const VIDEO_RECORDER = `(() => {
  window.__guestVideo = [];
  const canvas = new OffscreenCanvas(${PROBE_WIDTH}, ${PROBE_HEIGHT});
  const context = canvas.getContext('2d', { willReadFrequently: true });
  const changeFrom = (entry, frame) => {
    context.drawImage(frame, 0, 0, ${PROBE_WIDTH}, ${PROBE_HEIGHT});
    const pixels = context.getImageData(0, 0, ${PROBE_WIDTH}, ${PROBE_HEIGHT}).data;
    let sum = 0;
    if (entry.pixels) for (let at = 1; at < pixels.length; at += 4) sum += Math.abs(pixels[at] - entry.pixels[at]);
    entry.pixels = pixels;
    return Number((sum / (pixels.length / 4)).toFixed(3));
  };
  const seen = new WeakSet();
  const follow = async (entry, track) => {
    const reader = new MediaStreamTrackProcessor({ track }).readable.getReader();
    for (;;) {
      const { value, done } = await reader.read();
      if (done) return;
      entry.frames.push([Math.round(performance.timeOrigin + performance.now()), value.displayWidth, value.displayHeight, changeFrom(entry, value)]);
      value.close();
      if (!entry.recorder) {
        entry.recorder = new MediaRecorder(new MediaStream([track.clone()]), { mimeType: 'video/webm;codecs=vp8', videoBitsPerSecond: 6000000 });
        entry.recorder.ondataavailable = (event) => { if (event.data.size) entry.chunks.push(event.data); };
        entry.recorder.onerror = (event) => { entry.error = String(event.error || event.type); };
        entry.recorder.onstart = () => { entry.recordingStarted = Math.round(performance.timeOrigin + performance.now()); };
        entry.recorder.start(1000);
      }
    }
  };
  setInterval(() => {
    for (const peer of window.__pcs || []) {
      for (const transceiver of peer.getTransceivers()) {
        const track = transceiver.receiver.track;
        if (!track || track.kind !== 'video' || seen.has(track)) continue;
        seen.add(track);
        const entry = { mid: transceiver.mid, frames: [], chunks: [], recorder: null, recordingStarted: null, error: null };
        window.__guestVideo.push(entry);
        follow(entry, track.clone()).catch((error) => { entry.error = error.message; });
      }
    }
  }, 500);
})();`;

const STOP_RECORDERS = `(async () => {
  for (const entry of window.__guestVideo || []) {
    if (entry.recorder && entry.recorder.state !== 'inactive') {
      await new Promise((resolve) => { entry.recorder.onstop = resolve; entry.recorder.stop(); });
    }
    entry.bytes = new Uint8Array(await new Blob(entry.chunks).arrayBuffer());
  }
  return (window.__guestVideo || []).map((entry) => ({ mid: entry.mid, frames: entry.frames, size: entry.bytes.length, recordingStarted: entry.recordingStarted, error: entry.error }));
})()`;

const PULL = (index, offset) => `(() => {
  const part = window.__guestVideo[${index}].bytes.subarray(${offset}, ${offset + PULL_BYTES});
  let text = '';
  for (let start = 0; start < part.length; start += 32768) text += String.fromCharCode(...part.subarray(start, start + 32768));
  return btoa(text);
})()`;

const FRAMES_BETWEEN = (from, to) => `(window.__guestVideo || []).map((entry) => ({ mid: entry.mid, frames: entry.frames.filter((frame) => frame[0] >= ${from} && frame[0] < ${to}) }))`;

const DECODERS = `(async () => {
  const decoders = {};
  for (const peer of window.__pcs || []) {
    if (peer.connectionState === 'closed') continue;
    (await peer.getStats()).forEach((entry) => {
      if (entry.type === 'inbound-rtp' && entry.kind === 'video' && entry.framesReceived) {
        decoders[entry.mid] = { decoder: entry.decoderImplementation, hardware: entry.powerEfficientDecoder, received: entry.framesReceived, decoded: entry.framesDecoded, dropped: entry.framesDropped, keyFrames: entry.keyFramesDecoded, pli: entry.pliCount, fir: entry.firCount };
      }
    });
  }
  return decoders;
})()`;

// `changed` counts the frames whose picture differs from the one before: a frozen picture sent at 30 fps has
// many frames and no changes. An empty room is almost still too, so judge motion only with someone in the picture.
// Frames per second and freezes of one track between two times. The time before the first and after
// the last frame counts as a freeze too, a stream that stops must not look smooth.
export function judgeFrames(frames, from, to) {
  const times = frames.map((frame) => frame[0]);
  const edges = [from, ...times, to];
  const gaps = edges.slice(1).map((time, index) => time - edges[index]);
  const perSecond = [];
  for (let start = from; start + 1000 <= to; start += 1000) perSecond.push(times.filter((time) => time >= start && time < start + 1000).length);
  const sorted = [...perSecond].sort((left, right) => left - right);
  return {
    frames: times.length,
    fps: Number(((times.length * 1000) / Math.max(1, to - from)).toFixed(1)),
    fpsP10: sorted[Math.floor(sorted.length * 0.1)] ?? 0,
    changed: frames.filter((frame) => frame[3] > 0).length,
    meanChange: Number((frames.reduce((total, frame) => total + frame[3], 0) / Math.max(1, frames.length)).toFixed(3)),
    perSecond,
    longestFreezeMs: Math.max(...gaps),
    freezes: gaps.filter((gap) => gap >= FREEZE_MS).length,
    sizes: [...new Set(frames.map((frame) => `${frame[1]}x${frame[2]}`))],
  };
}

// Frame times come from the guest page, whose clock can differ from the one of this script (Windows and WSL).
export const guestNow = (tab) => tab.evaluate('Math.round(performance.timeOrigin + performance.now())');

// The busiest remote track in the window: the app's camera or its shared screen.
export async function measureFrames(tab, from, to) {
  const tracks = await tab.evaluate(FRAMES_BETWEEN(from, to));
  const busiest = tracks.sort((left, right) => right.frames.length - left.frames.length)[0];
  const decoders = await tab.evaluate(DECODERS).catch(() => ({}));
  return { mid: busiest?.mid ?? null, decoder: decoders[busiest?.mid] ?? null, ...judgeFrames(busiest?.frames ?? [], from, to) };
}

export async function saveRecordings(tab, workDir) {
  const entries = await tab.evaluate(STOP_RECORDERS);
  const saved = [];
  for (const [index, entry] of entries.entries()) {
    if (!entry.frames.length) continue;
    const parts = [];
    for (let offset = 0; offset < entry.size; offset += PULL_BYTES) parts.push(Buffer.from(await tab.evaluate(PULL(index, offset)), 'base64'));
    const base = `${workDir}/guest-video-${index}-mid${entry.mid}`;
    writeFileSync(`${base}.webm`, Buffer.concat(parts));
    const [first, last] = [entry.frames[0][0], entry.frames.at(-1)[0]];
    writeFileSync(`${base}.frames.json`, JSON.stringify(entry.frames));
    const seconds = Math.max(1, (last - first) / 1000);
    const result = { file: `${base}.webm`, mid: entry.mid, error: entry.error, recordingStarted: entry.recordingStarted, ...judgeFrames(entry.frames, first, last) };
    try {
      const sheetFps = (SHEET_COLUMNS * SHEET_ROWS) / seconds;
      execFileSync('ffmpeg', ['-v', 'error', '-y', '-i', `${base}.webm`, '-vf', `fps=${sheetFps},scale=320:180:force_original_aspect_ratio=decrease,pad=320:180,tile=${SHEET_COLUMNS}x${SHEET_ROWS}`, '-frames:v', '1', `${base}.png`]);
      result.sheet = `${base}.png`;
    } catch (error) {
      result.sheetError = error.message.split('\n')[0];
    }
    saved.push(result);
  }
  return saved;
}
