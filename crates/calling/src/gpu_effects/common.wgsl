// Shared by every compute pass. Planes are 8-bit samples packed four to a u32, rows `pitch`
// bytes apart (a multiple of 4), the same layout the CPU path reads through its strides.

fn byte_of(word: u32, index: u32) -> u32 {
    return (word >> ((index & 3u) * 8u)) & 0xffu;
}

struct AxisPoint {
    first: u32,
    second: u32,
    weight: f32,
}

// Same sample positions as `mask::axis`: pixel centres of `output` mapped onto `input` cells.
fn axis(index: u32, output: u32, input: u32) -> AxisPoint {
    let position = clamp(
        (f32(index) + 0.5) * f32(input) / f32(output) - 0.5,
        0.0,
        f32(input - 1u),
    );
    let first = u32(floor(position));
    return AxisPoint(first, min(first + 1u, input - 1u), position - f32(first));
}

// `(value + 0.5) as u8` of the CPU path: round half up, saturate.
fn to_byte(value: f32) -> u32 {
    return min(u32(max(value + 0.5, 0.0)), 255u);
}
