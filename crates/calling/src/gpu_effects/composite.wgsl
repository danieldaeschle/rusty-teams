// One plane of `composite::PlaneJob::row`. Chroma planes take the matte halved on the fly, as
// `Matte::halved`. One invocation writes four horizontally adjacent samples into one u32.
//
// The estimate, the wide person and the picture's soft plane share one grid size (the
// background grid), so one set of bilinear weights serves all three, the weights
// `composite::Grid` computes for each of them.

struct CompositeParams {
    width: u32,
    height: u32,
    pitch: u32,
    matte_width: u32,
    matte_height: u32,
    matte_pitch: u32,
    // 1 when this plane is chroma: the matte is halved first.
    chroma: u32,
    grid_width: u32,
    grid_height: u32,
    // Row length of the picture plane, which has no padding.
    backdrop_pitch: u32,
    // 1 with a picture backdrop, 0 for the blurred estimate alone.
    picture: u32,
    // 0 = luma, 1 = blue, 2 = red.
    channel: u32,
    wrap_strength: f32,
    min_foreground_alpha: f32,
    _pad1: f32,
    _pad2: f32,
}

@group(0) @binding(0) var<uniform> params: CompositeParams;
@group(0) @binding(1) var<storage, read> plane: array<u32>;
@group(0) @binding(2) var<storage, read> matte: array<u32>;
@group(0) @binding(3) var<storage, read> estimates: array<vec4<f32>>;
@group(0) @binding(4) var<storage, read> backdrop: array<u32>;
@group(0) @binding(5) var<storage, read> soft: array<f32>;
@group(0) @binding(6) var<storage, read_write> output: array<u32>;

fn matte_at(column: u32, row: u32) -> u32 {
    let index = row * params.matte_pitch + column;
    return byte_of(matte[index >> 2u], index);
}

fn alpha_at(column: u32, row: u32) -> u32 {
    if (params.chroma == 0u) {
        return matte_at(column, row);
    }
    let top = row * 2u;
    let bottom = min(row * 2u + 1u, params.matte_height - 1u);
    let left = column * 2u;
    let right = min(column * 2u + 1u, params.matte_width - 1u);
    let sum = matte_at(left, top) + matte_at(right, top) + matte_at(left, bottom)
        + matte_at(right, bottom);
    return (sum + 2u) / 4u;
}

// Corner indices (upper left, upper right, lower left, lower right) and weights of one sample
// on the background grid.
struct Bilinear {
    corners: vec4<u32>,
    across: f32,
    down: f32,
}

// `composite::Grid::at`: horizontal blend first, then vertical.
fn blend(values: vec4<f32>, at: Bilinear) -> f32 {
    let upper = values.x * (1.0 - at.across) + values.y * at.across;
    let lower = values.z * (1.0 - at.across) + values.w * at.across;
    return upper * (1.0 - at.down) + lower * at.down;
}

fn component(value: vec4<f32>, channel: u32) -> f32 {
    if (channel == 0u) {
        return value.x;
    }
    if (channel == 1u) {
        return value.y;
    }
    return value.z;
}

fn estimate_at(at: Bilinear) -> f32 {
    let c = at.corners;
    return blend(
        vec4<f32>(
            component(estimates[c.x], params.channel),
            component(estimates[c.y], params.channel),
            component(estimates[c.z], params.channel),
            component(estimates[c.w], params.channel),
        ),
        at,
    );
}

fn wide_at(at: Bilinear) -> f32 {
    let c = at.corners;
    return blend(
        vec4<f32>(estimates[c.x].w, estimates[c.y].w, estimates[c.z].w, estimates[c.w].w),
        at,
    );
}

fn soft_at(at: Bilinear) -> f32 {
    let c = at.corners;
    return blend(vec4<f32>(soft[c.x], soft[c.y], soft[c.z], soft[c.w]), at);
}

fn blended(value: u32, alpha: u32, column: u32, row: u32, down: AxisPoint) -> u32 {
    let wraps = params.picture != 0u;
    if (alpha == 255u && !wraps) {
        return value;
    }
    let across = axis(column, params.width, params.grid_width);
    let top = down.first * params.grid_width;
    let bottom = down.second * params.grid_width;
    let at = Bilinear(
        vec4<u32>(
            top + across.first,
            top + across.second,
            bottom + across.first,
            bottom + across.second,
        ),
        across.weight,
        down.weight,
    );
    let person = f32(alpha) / 255.0;
    if (!wraps) {
        return to_byte(f32(value) * person + estimate_at(at) * (1.0 - person));
    }
    let wrap = params.wrap_strength * (1.0 - wide_at(at));
    if (alpha == 255u && wrap < 1e-3) {
        return value;
    }
    let index = row * params.backdrop_pitch + column;
    let background = f32(byte_of(backdrop[index >> 2u], index));
    var foreground = f32(value);
    if (person < 1.0) {
        foreground = clamp(
            (f32(value) - (1.0 - person) * estimate_at(at))
                / max(person, params.min_foreground_alpha),
            0.0,
            255.0,
        );
    }
    let wrapped = foreground + wrap * (soft_at(at) - foreground);
    // `(.. + 0.5).clamp(0., 255.) as u8`: clamp after rounding, then truncate.
    return u32(clamp(wrapped * person + background * (1.0 - person) + 0.5, 0.0, 255.0));
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let row = id.y;
    let first_column = id.x * 4u;
    if (row >= params.height || first_column >= params.pitch) {
        return;
    }
    let word_index = (row * params.pitch + first_column) >> 2u;
    let source = plane[word_index];
    let down = axis(row, params.height, params.grid_height);
    var word = 0u;
    for (var offset = 0u; offset < 4u; offset++) {
        let column = first_column + offset;
        let value = byte_of(source, offset);
        if (column >= params.width) {
            word |= value << (offset * 8u);
            continue;
        }
        word |= blended(value, alpha_at(column, row), column, row, down) << (offset * 8u);
    }
    output[word_index] = word;
}
