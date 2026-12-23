# nokhwa-core 0.1.9 patches

Upstream: crates.io `nokhwa-core 0.1.9` (git `2ea0883136a9d28361a4a72c0afbeb08b6d130c9`, `nokhwa-core`). Wired in via `[patch.crates-io]` in the root `Cargo.toml`.

This vendored patch fixes upstream [nokhwa issue #256](https://github.com/l1npengfih/nokhwa/issues/256).

## Changed files

| File | Change | Why |
|---|---|---|
| `src/types.rs` | `RequestedFormat::fulfill`, `RequestedFormatType::Closest`: select frame rates advertised for the chosen supported resolution and requested pixel format | Upstream filters frame rates by the originally requested resolution after selecting the closest supported resolution. When the requested size is unavailable, the frame rate list is empty and the request returns `None` despite a compatible format being available |
