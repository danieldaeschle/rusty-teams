---
status: proposed
date: 2026-11-30
superseded-by:
---

# ADR 0027: Mic gain and noise suppression are separate switches

## Context

ADR 0006 split the mic path by one noise suppression level: Auto and Low used the platform device track, Off and Music mode the software chain. Off also turned gain control off, so a quiet microphone reached the far end 18 to 23 dB below the other side.

Teams desktop (Settings > Devices, November 2026) has two independent switches: "Automatically adjust mic sensitivity" (on by default) and "Noise suppression" with the options "Background noise only" and "Voice isolation". "High-fidelity music mode" turns the processing off. Echo cancellation cannot be turned off.

Teams in the browser asks getUserMedia for `echoCancellation`, `autoGainControl` and `noiseSuppression`, so every combination runs on the browser's WebRTC audio processing on its device module. Options for the combinations without Rusty's noise suppression were: the software chain with its own AGC2, or the device track with WebRTC's options set per switch. A first build sent "noise suppression off, gain on" through the software chain; a test call through an echo bot peaked at about -20 dBFS, clearly below Teams. The device track with WebRTC gain control is what Teams uses, so every combination outside music mode now runs there.

## Decision

This record replaces ADR 0006 as a whole and restates the part of it that still holds.

The settings are `auto_gain` (on by default), `noise_suppression` (on by default) and a noise mode. The only mode is "Background noise only" (DeepFilterNet). "Voice isolation" is not offered: Rusty cannot isolate one speaker. The former Low level is gone as a user choice. When the CPU cannot keep DeepFilterNet in time, the capture hook and the software chain fall back to WebRTC noise suppression on their own.

Everything except music mode sends through the platform device track: Pulse on Linux, CoreAudio on macOS, WASAPI on Windows. Music mode and computer sound use the software chain on every desktop OS. Windows Voice Clarity (`AudioCategory_Communications`) applies only to the software WASAPI capture; the device track does not request that category.

| Noise suppression | Auto gain | Music mode | Path | Processing |
|---|---|---|---|---|
| on | on | off | device track | WebRTC AEC and AGC; WebRTC NS on Linux and macOS, not on Windows; DeepFilterNet hook (WebRTC NS inside the hook for 16 kHz input, warm-up and overload) |
| on | off | off | device track | as above, WebRTC AGC off |
| off | on | off | device track | WebRTC AEC and AGC, no noise suppression |
| off | off | off | device track | WebRTC AEC only |
| any | any | on | software chain | echo cancellation only |

There is one device track per distinct set of WebRTC options (four on Linux and macOS, two on Windows, where WebRTC noise suppression stays off), and the call swaps between them like it swapped the Low track before. The DeepFilterNet hook is armed only while noise suppression is on. Computer-sound sharing uses the software chain and takes the same gain and noise settings there. The software chain's output stage, which boosts quiet frames by up to 6 dB, runs only after DeepFilterNet: without it, that boost would lift room noise in speech pauses.

Stored settings keep the `noise` key. The migration is deliberate: `auto` and `low` read as noise suppression on with "Background noise only", `off` as noise suppression off, and every old value reads as gain on. Gain on is the Teams default, and Off never meant "no gain" to the user: it lost gain only as a side effect, which is the bug this record fixes. `low` maps to DeepFilterNet because "Background noise only" is the only mode, and WebRTC noise suppression still takes over on overload. The new `gain` key holds the gain switch.

The software chain picks the mic channels itself only when it captures through cpal with music mode off, that is while sharing computer sound on Linux and macOS, and on Windows only when the WASAPI communications capture fails and cpal takes over. The default path, the device track, does not pass through this downmix. The WASAPI communications capture opens the mic as mono with `AUTOCONVERTPCM`, so Windows downmixes there. Where the software chain does pick, it averages only the input channels within 12 dB of the loudest one, with hysteresis (a channel leaves the mix only below 15 dB). The selection changes only while the loudest channel is at speech level (-45 dBFS), and a channel joins only at that level itself, so room noise in speech pauses does not move channels in or out and the noise floor stays steady. A mic on input 1 or 2 of a two-input interface keeps its level, and the same signal on both channels stays as it is. Music mode and the computer sound itself average all channels, so stereo stays complete.

## Consequences

- Mic bugs are split by path. A device-track fix does not belong in the software chain, and the reverse is also true.
- Gain bugs show up in both paths: the device track uses WebRTC AGC, the software chain (music mode off only while sharing computer sound) its own AGC2.
- Teams lists noise suppression options under the switch. With one option, Rusty shows the switch alone; the stored `noise_mode` keeps room for a second one.
- Echo cancellation is on in every combination, as in Teams. Off had none before. The software chain feeds the decoded remote track to the echo canceller as its far-end reference.
- A new OS needs the same split against that OS's device module, not a new policy.
