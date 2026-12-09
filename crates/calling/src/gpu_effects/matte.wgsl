// The full-resolution matte: `matte::Upsampler` (guided) or `matte::upscaled` (a matting
// model's alpha). One invocation writes four horizontally adjacent pixels into one u32.

struct MatteParams {
    width: u32,
    height: u32,
    luma_pitch: u32,
    chroma_pitch: u32,
    small_width: u32,
    small_height: u32,
    // 0: guided filter from `coefficients`, 1: bilinear upscale of `prior`.
    mode: u32,
    _pad: u32,
    edge_low: f32,
    edge_high: f32,
    sure_person: f32,
    sure_background: f32,
    certainty_ramp: f32,
    chroma_weight: f32,
    _pad1: f32,
    _pad2: f32,
}

@group(0) @binding(0) var<uniform> params: MatteParams;
@group(0) @binding(1) var<storage, read> luma: array<u32>;
@group(0) @binding(2) var<storage, read> blue: array<u32>;
@group(0) @binding(3) var<storage, read> red: array<u32>;
// slope luma, slope blue, slope red, offset
@group(0) @binding(4) var<storage, read> coefficients: array<vec4<f32>>;
@group(0) @binding(5) var<storage, read> prior: array<f32>;
@group(0) @binding(6) var<storage, read_write> matte: array<u32>;

fn luma_at(column: u32, row: u32) -> u32 {
    let index = row * params.luma_pitch + column;
    return byte_of(luma[index >> 2u], index);
}

fn chroma_at(column: u32, row: u32, red_plane: bool) -> u32 {
    let index = (row / 2u) * params.chroma_pitch + column / 2u;
    if (red_plane) {
        return byte_of(red[index >> 2u], index);
    }
    return byte_of(blue[index >> 2u], index);
}

fn ramp(value: f32, start: f32) -> f32 {
    return clamp((value - start) / params.certainty_ramp, 0.0, 1.0);
}

fn edge_curve(value: f32) -> f32 {
    let t = clamp((value - params.edge_low) / (params.edge_high - params.edge_low), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

fn guided(column: u32, row: u32, down: AxisPoint) -> u32 {
    let width = params.small_width;
    let across = axis(column, params.width, width);
    let top = down.first * width;
    let bottom = down.second * width;
    // Vertical blend first, then horizontal: the order of `Upsampler::rows`.
    let left_prior = prior[top + across.first] * (1.0 - down.weight)
        + prior[bottom + across.first] * down.weight;
    let right_prior = prior[top + across.second] * (1.0 - down.weight)
        + prior[bottom + across.second] * down.weight;
    let person_prior = left_prior * (1.0 - across.weight) + right_prior * across.weight;
    let floor_value = ramp(person_prior, params.sure_person);
    let ceiling = ramp(person_prior, params.sure_background - params.certainty_ramp);
    if (floor_value >= 1.0) {
        return 255u;
    }
    if (ceiling <= 0.0) {
        return 0u;
    }
    let left = coefficients[top + across.first] * (1.0 - down.weight)
        + coefficients[bottom + across.first] * down.weight;
    let right = coefficients[top + across.second] * (1.0 - down.weight)
        + coefficients[bottom + across.second] * down.weight;
    let at = left * (1.0 - across.weight) + right * across.weight;
    let guide = vec3<f32>(
        f32(luma_at(column, row)) / 255.0,
        (f32(chroma_at(column, row, false)) - 128.0) * params.chroma_weight / 255.0,
        (f32(chroma_at(column, row, true)) - 128.0) * params.chroma_weight / 255.0,
    );
    let person = at.x * guide.x + at.y * guide.y + at.z * guide.z + at.w;
    return to_byte(min(max(edge_curve(person), floor_value), ceiling) * 255.0);
}

fn upscaled(column: u32, row: u32, down: AxisPoint) -> u32 {
    let width = params.small_width;
    let across = axis(column, params.width, width);
    let top = down.first * width;
    let bottom = down.second * width;
    // Horizontal blend first: the order of `matte::upscaled`.
    let upper = prior[top + across.first] * (1.0 - across.weight)
        + prior[top + across.second] * across.weight;
    let lower = prior[bottom + across.first] * (1.0 - across.weight)
        + prior[bottom + across.second] * across.weight;
    return to_byte((upper * (1.0 - down.weight) + lower * down.weight) * 255.0);
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let row = id.y;
    let first_column = id.x * 4u;
    if (row >= params.height || first_column >= params.luma_pitch) {
        return;
    }
    let down = axis(row, params.height, params.small_height);
    var word = 0u;
    for (var offset = 0u; offset < 4u; offset++) {
        let column = first_column + offset;
        if (column >= params.width) {
            break;
        }
        var alpha: u32;
        if (params.mode == 0u) {
            alpha = guided(column, row, down);
        } else {
            alpha = upscaled(column, row, down);
        }
        word |= alpha << (offset * 8u);
    }
    matte[(row * params.luma_pitch + first_column) >> 2u] = word;
}
