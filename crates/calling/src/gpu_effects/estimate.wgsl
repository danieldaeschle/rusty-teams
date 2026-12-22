// Background estimate on the small grid, replacing the CPU `PersonGrid` + `estimate_from_means`
// roundtrip. Every buffer holds `vec4<f32>`:
// - `cells`: (person_alpha, luma, blue, red) from `cells.wgsl`
// - `weighted`: (weight, luma * weight, blue * weight, red * weight)
// - `estimates`: (luma_est, blue_est, red_est, wide_person)

struct EstimateParams {
    width: u32,
    height: u32,
    radius: u32,
    picture: u32,
    regulariser: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

@group(0) @binding(0) var<uniform> params: EstimateParams;
@group(0) @binding(1) var<storage, read> src: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> dst: array<vec4<f32>>;
@group(0) @binding(3) var<storage, read> plain: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> wrap: array<vec4<f32>>;

// `composite::dilated` + quadratic background weight `(1 - max_alpha / 255)^2`,
// packed with the weighted plane cell means.
@compute @workgroup_size(8, 8)
fn prep(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    let y = id.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let min_x = select(0u, x - 1u, x > 0u);
    let max_x = min(params.width - 1u, x + 1u);
    let min_y = select(0u, y - 1u, y > 0u);
    let max_y = min(params.height - 1u, y + 1u);
    var max_person = 0.0;
    for (var ny = min_y; ny <= max_y; ny++) {
        let row_offset = ny * params.width;
        for (var nx = min_x; nx <= max_x; nx++) {
            max_person = max(max_person, src[row_offset + nx].x);
        }
    }
    let w_val = 1.0 - max_person / 255.0;
    let weight = w_val * w_val;
    let idx = y * params.width + x;
    let c = src[idx];
    dst[idx] = vec4<f32>(weight, c.y * weight, c.z * weight, c.w * weight);
}

// Horizontal pass of `matte::box_filter` over all four components.
@compute @workgroup_size(8, 8)
fn box_h(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    let y = id.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let low = select(0u, x - params.radius, x > params.radius);
    let high = min(params.width - 1u, x + params.radius);
    let row_offset = y * params.width;
    var sum = vec4<f32>(0.0);
    for (var k = low; k <= high; k++) {
        sum += src[row_offset + k];
    }
    dst[row_offset + x] = sum / f32(high - low + 1u);
}

// Vertical pass of `matte::box_filter` over all four components.
@compute @workgroup_size(8, 8)
fn box_v(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    let y = id.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let low = select(0u, y - params.radius, y > params.radius);
    let high = min(params.height - 1u, y + params.radius);
    var sum = vec4<f32>(0.0);
    for (var k = low; k <= high; k++) {
        sum += src[k * params.width + x];
    }
    dst[y * params.width + x] = sum / f32(high - low + 1u);
}

// Normalised convolution `(weighted + reg * plain) / (weight + reg)` per plane,
// plus `wide` person alpha in `.w` when compositing a picture backdrop.
@compute @workgroup_size(8, 8)
fn finalize(@builtin(global_invocation_id) id: vec3<u32>) {
    let x = id.x;
    let y = id.y;
    if (x >= params.width || y >= params.height) {
        return;
    }
    let idx = y * params.width + x;
    let bw = src[idx];
    let bp = plain[idx];
    let denom = bw.x + params.regulariser;
    let est_rgb = (bw.yzw + params.regulariser * bp.yzw) / denom;
    let wide = select(0.0, wrap[idx].x / 255.0, params.picture != 0u);
    dst[idx] = vec4<f32>(est_rgb, wide);
}
