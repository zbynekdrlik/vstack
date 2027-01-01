// Makes the colours of a picture as NDI sends it, multiplied by how much each point covers.
// `colours.rs` does the same on the processor.

struct Picture {
    width: u32,
    height: u32,
    // `Form` of `line.rs`, by its order there.
    form: u32,
    // From the start of one row to the next, in words.
    row: u32,
    // Where the rows of `alpha` begin, and how long they are.
    alpha: u32,
    alpha_row: u32,
    points: array<u32>,
}

@group(0) @binding(0) var<storage, read> picture: Picture;

const UYVY = 0u;
const UYVA = 1u;
const BGRA = 2u;
const BGRX = 3u;
const RGBA = 4u;

@vertex
fn whole(@builtin(vertex_index) corner: u32) -> @builtin(position) vec4f {
    // One triangle over everything.
    let at = vec2f(f32(corner & 1u), f32(corner >> 1u));
    return vec4f(at * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn colours(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let at = vec2u(position.xy);
    if picture.form > UYVA {
        let four = unpack4x8unorm(picture.points[at.y * picture.row + at.x]);
        let in_order = select(four, four.bgra, picture.form <= BGRX);
        let has_alpha = picture.form == BGRA || picture.form == RGBA;
        let covers = select(1.0, four.a, has_alpha);
        return vec4f(in_order.rgb * covers, covers);
    }
    let pair = unpack4x8unorm(picture.points[at.y * picture.row + at.x / 2u]) * 255.0;
    let light = (select(pair.y, pair.w, at.x % 2u == 1u) - 16.0) / 219.0;
    let blue = (pair.x - 128.0) / 224.0;
    let red = (pair.z - 128.0) / 224.0;
    let colour = vec3f(
        light + 1.5748 * red,
        light - 0.187324 * blue - 0.468124 * red,
        light + 1.8556 * blue,
    );
    var covers = 1.0;
    if picture.form == UYVA {
        let four = picture.points[picture.alpha + at.y * picture.alpha_row + at.x / 4u];
        covers = unpack4x8unorm(four)[at.x % 4u];
    }
    return vec4f(clamp(colour, vec3f(0.0), vec3f(1.0)) * covers, covers);
}
