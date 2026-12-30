---
status: accepted
date: 2026-12-28
superseded-by:
---

# ADR 0113: The camera background is composed on the GPU on Windows too

## Context

With the person mask from Windows Studio Effects, composing the background is almost all of the work the camera effects do ([#1521](https://github.com/danieldaeschle/rusty-teams/issues/1521)). It ran on the processor. Linux already does it with `wgpu` ([ADR 0079](0079-gpu-compositor-recovery.md)).

Measured with `blur_bench --gpu <busy threads>` on a Ryzen AI laptop with 14 threads and a Radeon 860M, 1280x720, one frame every 33 ms, including the copy to the GPU and back. Median time per frame:

| Processor | Effect | CPU | GPU |
|---|---|---|---|
| idle | blur | 9.5 ms | 3.4 ms |
| idle | picture | 6.4 ms | 3.9 ms |
| 14 busy threads | blur | 13.3 ms | 6.2 ms |
| 14 busy threads | picture | 11.3 ms | 5.3 ms |
| 28 busy threads | blur | 27.4 ms | 28.2 ms |
| 28 busy threads | picture | 11.1 ms | 26.5 ms |

Processor time per frame falls from 13 to 20 ms to about 2.5 ms.

## Decision

- Windows uses the shaders and the recovery of ADR 0079 unchanged. No adapter, a software adapter or a lost device means the processor does the work, as before.
- Direct3D 12 is the only backend. Vulkan was as fast in the measurement, but not every Windows has a driver for it.
- `CALLING_GPU_EFFECTS=0` turns it off.

## Consequences

- With twice as many busy threads as the processor has, the GPU is no faster, because the thread that hands over the work waits for its turn. We accept that: it is short, and up to full load the GPU wins.
- Only one graphics card was measured. The call report names the adapter and says `compose=gpu` or `compose=cpu`, so a slow one can be found.
