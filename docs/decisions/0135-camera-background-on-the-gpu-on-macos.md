---
status: proposed
date: 2026-12-30
superseded-by:
---

# ADR 0135: The camera background is composed on the GPU on macOS too

## Context

Linux and Windows refine the person mask and compose the camera background with `wgpu` ([ADR 0079](0079-gpu-compositor-recovery.md), [ADR 0113](0113-camera-background-on-the-gpu-on-windows.md)). On macOS the processor did it.

Measured with `blur_bench --gpu <busy threads>` on an Apple M5 (10 cores), macOS 26.7, 1280x720, one frame every 33 ms, including the copy to the GPU and back. Without other work, the middle of three runs that agree within 0.6 ms (processor time within 1 ms):

| Effect | | Median | p95 | Processor time |
|---|---|---|---|---|
| blur | CPU | 13.9 ms | 16.4 ms | 28.1 ms |
| blur | GPU | 11.5 ms | 14.3 ms | 9.5 ms |
| picture | CPU | 14.0 ms | 16.6 ms | 26.6 ms |
| picture | GPU | 11.5 ms | 14.5 ms | 9.7 ms |

Three more runs after the frame number below was added, on a less quiet machine, median and processor time from the lowest to the highest run:

| Effect | CPU | GPU |
|---|---|---|
| blur | 5.0 to 12.0 ms, 11.1 to 22.3 ms | 8.8 to 10.1 ms, 6.4 to 7.9 ms |
| picture | 8.1 to 11.1 ms, 14.0 to 19.5 ms | 8.9 to 10.0 ms, 6.6 to 8.3 ms |

The time per frame on the processor depends on what else the Mac does and can be shorter than on the GPU. The processor time was lower on the GPU in every run.

Beside busy threads, one run each before that, median and p95 per frame:

| Busy threads | Effect | CPU | GPU |
|---|---|---|---|
| 10 | blur | 9.6 / 22.5 ms | 6.1 / 24.8 ms |
| 10 | picture | 7.9 / 24.6 ms | 6.6 / 27.8 ms |
| 20 | blur | 9.6 / 12.1 ms | 6.2 / 7.5 ms |
| 20 | picture | 8.2 / 10.0 ms | 6.0 / 7.2 ms |

CPU and GPU pictures differ by at most 1 of 255.

## Decision

- macOS uses the shaders and the recovery of ADR 0079 unchanged. Without an adapter or with a lost device the processor does the work, as before.
- Metal is the only backend.
- `CALLING_GPU_EFFECTS=0` turns it off.
- Every frame carries its number, copied last, on all systems. `wgpu` 29 reports a failed Metal submission as done, and the old picture would go out as a new one. With a wrong number the processor does the frame, and the device is opened again after the pause of ADR 0079. Such a frame can take the full 500 ms timeout, because `wgpu` does not stop waiting at a failure.

## Consequences

- The gain is processor time: between a third and three quarters of what it was, by run. The time per frame is no reliable gain.
- With 10 busy threads p95 was about 2 to 3 ms longer on the GPU. We accept that.
- `wgpu` waits for Metal in steps of about 1 ms, more on a busy machine, so a frame can wait that much longer than the GPU needs.
- A GPU that works but is slower than the processor is not left. Only timeouts and faults are.
- Only an Apple M5 was measured: no older Apple Silicon, no Intel Mac, and no energy use. The call report names the adapter and says `compose=gpu` or `compose=cpu`.
