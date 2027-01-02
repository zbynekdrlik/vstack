// Spreads a picture along one line: first across, then down.

struct Spread {
    // From one point that is read to the next one along the line, as a part of the picture.
    step_: vec2f,
    // How far a point is spread, in steps.
    far: f32,
    // Of a coarse picture: how many steps away a point counts about half as much.
    wide: f32,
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

// The numbers of a picture as light, and back.
fn lit(stored: vec3f) -> vec3f {
    let high = pow((max(stored, vec3f()) + 0.055) / 1.055, vec3f(2.4));
    return select(high, stored / 12.92, stored <= vec3f(0.04045));
}

fn stored(light: vec3f) -> vec3f {
    let high = 1.055 * pow(max(light, vec3f()), vec3f(1.0 / 2.4)) - 0.055;
    return select(high, light * 12.92, light <= vec3f(0.0031308));
}

// How much a point counts that is so many steps away. Read out of pictures of Resolume Arena: a bell that is
// cut off below, with which each of them is met within 2 of 255.
fn counts(away: f32) -> f32 {
    let part = away / max(spread.wide, 1e-6);
    return max(exp(-part * part / 2.08) - 0.0375, 0.0);
}

// The mean of the points around one. Beside the picture there are none.
fn mean_around(at: vec2f, are_lit: bool) -> vec4f {
    var sum = vec4f();
    var all = 0.0;
    let count = min(spread.far, 128.0);
    for (var i = -count; i <= count; i += 1.0) {
        let there = at + spread.step_ * i;
        if any(there != clamp(there, vec2f(), vec2f(1.0))) {
            continue;
        }
        let point = textureSampleLevel(picture, smooth_, there, 0.0);
        sum += vec4f(select(lit(point.rgb), point.rgb, are_lit), point.a) * counts(i);
        all += counts(i);
    }
    return sum / all;
}

// The first half of a coarse picture. What comes out is light.
@fragment
fn coarse_across(in: Corner) -> @location(0) vec4f {
    return mean_around(in.at, false);
}

// The second half. What covers is a plain mean, so around a bright thing there is more light than that.
@fragment
fn coarse_down(in: Corner) -> @location(0) vec4f {
    let mean = mean_around(in.at, true);
    return vec4f(stored(mean.rgb), mean.a);
}
