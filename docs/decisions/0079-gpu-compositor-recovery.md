---
status: accepted
date: 2026-12-23
superseded-by:
---

# ADR 0079: GPU camera compositor recovery, overlap serialization and observability

## Context

On Linux, camera background blur and replacement run matte refinement and compositing on the GPU (`wgpu` compute shaders) over a process-wide shared `wgpu::Device`, queue, and compiled compute pipelines. Under transient iGPU contention—such as screen sharing with VA-API H.264 encode, VPP, external display output, or rapid camera restarts—the 500 ms frame wait can time out while the GPU work is still running.

Previously, a timed-out submission stayed in flight while the next camera frame immediately queued another compute pass behind it. Five consecutive timeouts (~2.5–3 s) permanently retired the GPU compositor for the rest of the camera session and poisoned the shared device. The call silently fell back to the CPU blur pool for the remainder of the meeting, raising CPU load and causing thermal throttling and low frame rates. Transient adapter-open failures (`NoAdapter`) were also cached permanently for the process lifetime. Finally, `compose=gpu/cpu` was only emitted inside a macOS-only host-load sampler, GPU-composed frames skipped per-second effects timing stats, and compositor messages went only to raw `stderr`.

Three options were considered:
1. Raise the wait timeout and consecutive-timeout limit, keeping one-way retirement. This still snowballs stalled submissions and leaves calls stuck on CPU after any multi-second spike.
2. Destroy and rebuild the shared `wgpu::Device` on every timeout. Recompiling seven compute pipelines during transient contention adds latency and stalls instead of relieving pressure.
3. Guard in-flight submissions, recover in two stages (temporary CPU cooldown with single-frame probing before rebuilding the device), serialize overlapping camera workers non-blockingly, and extract the lifecycle controller behind a platform-neutral seam with cross-platform observability.

## Decision

We adopt option 3 and standardize the following terminology across the calling crate, logs, and call reports:

- **Compositor Backend** (`gpu` vs. `cpu`): the matte-refinement and background blur/picture stage, distinct from the segmentation model rung.
- **Shared GPU Context**: the process-wide GPU device, queue, and compiled compute pipelines reused across camera sessions.
- **Contention Timeout** vs. **Device Fault**: transient slowness under shared GPU load (submission still in flight) versus device loss or an uncaptured GPU error requiring a fresh Shared GPU Context.
- **In-Flight Submission**: a GPU compose submission whose 500 ms wait expired while still executing on the GPU.
- **Compositor Cooldown** and **Probe Frame**: a temporary CPU-fallback period with exponential backoff, followed by a single GPU compose attempt to test recovery.

Specifically:

- **Platform-neutral seam (`gpu_compositor.rs`):** `GpuCompositorController` owns the lifecycle, in-flight guard, backoff/cooldown, recovery, rebuild triggers, and structured event emission behind narrow `GpuCompositor`, `GpuCompositorFactory`, and `CompositorClock` traits. Platform backends (Linux `wgpu` today; Windows in a follow-up) plug into this seam without duplicating recovery logic.
- **In-flight guard:** Keep the 500 ms per-frame wait. After a timeout, retain the in-flight submission handle and discard only the timed-out readback staging buffer. Subsequent frames poll non-blocking before submitting new GPU work:
  - If the in-flight submission finishes within 2 s, resume GPU compositing immediately (resetting the timeout streak only on a successful GPU frame).
  - If it stays pending beyond 2 s, or after 3 consecutive separate timeouts, enter Compositor Cooldown without destroying the Shared GPU Context.
- **Two-stage recovery:**
  - Cooldown durations back off exponentially: `15 s → 30 s → 60 s` (capped at `60 s`). Frames compose on CPU without touching the GPU queue during cooldown.
  - On cooldown expiry, a single Probe Frame tests the GPU. Success returns immediately to steady-state GPU compositing and resets backoff counters.
  - Only an actual Device Fault (immediately) or 3 consecutive failed cooldown probes mark the Shared GPU Context failed so the next probe opens a fresh device.
  - Transient `NoAdapter` open failures enter cooldown and retry rather than poisoning the process cache. Explicit `CALLING_GPU_EFFECTS=0` remains permanently disabled.
  - Turning background effects off and back on (or starting a new camera capture) cancels an active cooldown immediately, except when permanently disabled.
  - `Layout` mismatches fall back to CPU for that single frame without counting toward timeout demotion.
- **Overlap-safe camera restarts:** Keep `EffectsThread::drop`'s detached join so call hangup never blocks on a stuck worker, and guard GPU execution on the Shared GPU Context with a non-blocking `try_lock`. An overlapping new worker falls back to CPU (`Busy`) for the 1–2 overlapping frames without double-submitting or counting a timeout.
- **Cross-platform observability:** `GpuCompositorController` emits structured transitions (active with adapter name and opened-vs-reused status, timeout fallback, cooldown with duration and reason, recovered, device rebuild triggered, disabled). `EffectsStage` forwards them to a bounded queue on `BlurSettings`, logs them via `log::info!`/`log::warn!` (for `diagnostics.log` and support bundles), and keeps concise `stderr` lines. The 1 Hz media tick drains the queue into the call `Timeline` under `"camera compositor"` on all platforms, and records GPU compose timing into `EffectSteps` so the 1 Hz `"stats"` summary emits `compose=gpu` (with `gpu=<ms>`) or `compose=cpu` whenever background effects are active.

## Consequences

- Transient iGPU spikes (screen sharing, VA-API encode, rapid camera toggles) fall back to CPU briefly and return to GPU automatically once contention subsides, avoiding sustained CPU spikes and thermal throttling.
- Rebuilding the Shared GPU Context is avoided during ordinary contention and reserved for device faults or repeated probe failures, keeping recovery fast.
- Rapid camera restarts never block hangup and never stack concurrent submissions onto the shared queue; at most a frame or two during the overlap composes on CPU.
- Call reports, 1 Hz stats, `diagnostics.log`, and session journals all show the active compose backend, GPU compose timing, and every fallback or recovery transition on every platform.
- Future platform ports (such as Windows GPU compositing) inherit the controller, tests, and observability contract by implementing `GpuCompositor` and `GpuCompositorFactory`.
- We explicitly do not couple OpenVINO segmentation rung demotion with GPU compositor cooldown, and we do not enable macOS-only `host_load` sampling on Linux in this change.
