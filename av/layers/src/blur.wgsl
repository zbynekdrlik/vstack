// Spreads a picture along one line: first across, then down.

struct Spread {
    // One point of the picture along the line, as a part of it.
    step_: vec2f,
    // How far a point is spread, in points of the picture.
    far: f32,
    _rest: f32,
}

@group(0) @binding(0) var<uniform> spread: Spread;
@group(0) @binding(1) var smooth_: sampler;
@group(0) @binding(2) var picture: texture_2d<f32>;

struct Corner {
    @builtin(position) position: vec4f,
    @location(0) at: vec2f,
}

@vertex
fn whole(@builtin(vertex_index) index: u32) -> Corner {
    let at = vec2f(f32(index & 1u) * 2.0, f32(index >> 1u) * 2.0);
    return Corner(vec4f(at.x * 2.0 - 1.0, 1.0 - at.y * 2.0, 0.0, 1.0), at);
}

@fragment
fn spread_(in: Corner) -> @location(0) vec4f {
    var sum = vec4f();
    var all = 0.0;
    // A bell that has come down to almost nothing where it ends.
    // The caller never asks for so many: it is here because a loop without an end stops the card.
    let count = min(ceil(spread.far), 16.0);
    for (var i = -count; i <= count; i += 1.0) {
        let part = i * 2.5 / spread.far;
        let weight = exp(-0.5 * part * part) * f32(abs(i) <= spread.far);
        sum += textureSampleLevel(picture, smooth_, in.at + spread.step_ * i, 0.0) * weight;
        all += weight;
    }
    return sum / all;
}
