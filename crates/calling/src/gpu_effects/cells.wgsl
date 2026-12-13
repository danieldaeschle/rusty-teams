// Cell means on the background grid, as `composite::cell_means`: the person alpha and the luma
// over 4x4 luma cells (`BACKGROUND_SCALE`), both chroma planes over 2x2 chroma cells. One
// invocation per cell; luma rows are pitched in whole words, so a cell row is one u32.

struct CellParams {
    width: u32,
    height: u32,
    luma_pitch: u32,
    chroma_width: u32,
    chroma_height: u32,
    chroma_pitch: u32,
    cells_width: u32,
    cells_height: u32,
}

@group(0) @binding(0) var<uniform> params: CellParams;
@group(0) @binding(1) var<storage, read> luma: array<u32>;
@group(0) @binding(2) var<storage, read> blue: array<u32>;
@group(0) @binding(3) var<storage, read> red: array<u32>;
@group(0) @binding(4) var<storage, read> matte: array<u32>;
// person alpha, luma, blue, red
@group(0) @binding(5) var<storage, read_write> cells: array<vec4<f32>>;

// The low `count` bytes of a word (1..4).
fn low_bytes(word: u32, count: u32) -> u32 {
    if (count >= 4u) {
        return word;
    }
    return word & ((1u << (count * 8u)) - 1u);
}

fn byte_sum(word: u32) -> u32 {
    let pairs = (word & 0x00ff00ffu) + ((word >> 8u) & 0x00ff00ffu);
    return (pairs & 0xffffu) + (pairs >> 16u);
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let column = id.x;
    let row = id.y;
    if (column >= params.cells_width || row >= params.cells_height) {
        return;
    }
    let luma_columns = min(4u, params.width - column * 4u);
    let luma_end = min(row * 4u + 4u, params.height);
    var person = 0u;
    var value = 0u;
    for (var y = row * 4u; y < luma_end; y++) {
        let word = (y * params.luma_pitch + column * 4u) >> 2u;
        person += byte_sum(low_bytes(matte[word], luma_columns));
        value += byte_sum(low_bytes(luma[word], luma_columns));
    }
    let chroma_columns = min(2u, params.chroma_width - column * 2u);
    let chroma_end = min(row * 2u + 2u, params.chroma_height);
    var blue_sum = 0u;
    var red_sum = 0u;
    for (var y = row * 2u; y < chroma_end; y++) {
        let index = y * params.chroma_pitch + column * 2u;
        let shift = (index & 3u) * 8u;
        blue_sum += byte_sum(low_bytes(blue[index >> 2u] >> shift, chroma_columns));
        red_sum += byte_sum(low_bytes(red[index >> 2u] >> shift, chroma_columns));
    }
    let luma_count = f32((luma_end - row * 4u) * luma_columns);
    let chroma_count = f32((chroma_end - row * 2u) * chroma_columns);
    cells[row * params.cells_width + column] = vec4<f32>(
        f32(person) / luma_count,
        f32(value) / luma_count,
        f32(blue_sum) / chroma_count,
        f32(red_sum) / chroma_count,
    );
}
