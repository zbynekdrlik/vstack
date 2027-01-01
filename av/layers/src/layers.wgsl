// One layer: a rectangle on the canvas with a part of a picture in it. Everything is in the numbers of
// the pictures, not in linear light. What comes out is multiplied by what it covers.

struct Layer {
    // Of the canvas, in its points.
    canvas: vec2f,
    // The middle of the layer on the canvas, and half its size.
    middle: vec2f,
    half_: vec2f,
    // The cosine and the sine of its turn.
    turn: vec2f,
    // The part that is shown, in points of the picture, and how large the texture is.
    first: vec2f,
    last: vec2f,
    stored: vec2f,
    // How many points of the canvas one point of the target is along the sides of the layer: more than 1
    // in a smaller picture, less in a larger one.
    grain: vec2f,
    share: f32,
    brightness: f32,
    contrast: f32,
    saturation: f32,
    colour: vec4f,
    tint: vec4f,
    soft: vec4f,
    vignette: vec3f,
    // What it is made of.
    kind: u32,
}

const MULTIPLIED = 0u;
const STRAIGHT = 1u;
const OPAQUE = 2u;
const COLOUR = 3u;
// The colour, where the picture covers something.
const SHADOW = 4u;

@group(0) @binding(0) var<storage, read> layers: array<Layer>;
@group(0) @binding(1) var smooth_: sampler;
@group(1) @binding(0) var picture: texture_2d<f32>;

struct Corner {
    @builtin(position) position: vec4f,
    // From the middle of the layer, in points of the canvas, before it is turned.
    @location(0) at: vec2f,
    @location(1) @interpolate(flat) number: u32,
}

@vertex
fn corner(@builtin(vertex_index) index: u32, @builtin(instance_index) number: u32) -> Corner {
    let layer = layers[number];
    let side = vec2f(f32(index & 1u), f32(index >> 1u)) * 2.0 - 1.0;
    // A point more on every side, for what an edge covers of it.
    let at = side * (layer.half_ + layer.grain);
    let turned = vec2f(at.x * layer.turn.x - at.y * layer.turn.y, at.x * layer.turn.y + at.y * layer.turn.x);
    let place = (layer.middle + turned) / layer.canvas * 2.0 - 1.0;
    return Corner(vec4f(place.x, -place.y, 0.0, 1.0), at, number);
}

// The four points around a place, each multiplied before they are mixed: what covers nothing has no
// colour then.
fn straight(at: vec2f) -> vec4f {
    let from_ = at - 0.5;
    let corner = floor(from_);
    let part = from_ - corner;
    let end = vec2i(textureDimensions(picture)) - 1;
    var sum = vec4f();
    for (var i = 0; i < 4; i++) {
        let step_ = vec2i(i & 1, i >> 1u);
        let point = textureLoad(picture, clamp(vec2i(corner) + step_, vec2i(), end), 0);
        let near = mix(1.0 - part, part, vec2f(step_));
        sum += vec4f(point.rgb * point.a, point.a) * near.x * near.y;
    }
    return sum;
}

fn one(layer: Layer, at: vec2f) -> vec4f {
    // Half a point inside of what is shown, so that nothing beside it is mixed in.
    let first = min(layer.first + 0.5, (layer.first + layer.last) * 0.5);
    let last = max(layer.last - 0.5, (layer.first + layer.last) * 0.5);
    let inside = clamp(at, first, last);
    if layer.kind == STRAIGHT {
        return straight(inside);
    }
    let point = textureSampleLevel(picture, smooth_, inside / layer.stored, 0.0);
    return select(point, vec4f(point.rgb, 1.0), layer.kind == OPAQUE);
}

// A point of the target is as large as several points of a picture that is shown small. All of them
// count, or fine lines flicker.
fn taken(layer: Layer, at: vec2f) -> vec4f {
    if layer.kind == COLOUR {
        return layer.colour;
    }
    let scale = (layer.last - layer.first) / (layer.half_ * 2.0);
    let middle = layer.first + (at + layer.half_) * scale;
    let wide = scale * layer.grain;
    let count = clamp(ceil(wide - 0.01), vec2f(1.0), vec2f(16.0));
    var sum = vec4f();
    for (var y = 0.0; y < count.y; y += 1.0) {
        for (var x = 0.0; x < count.x; x += 1.0) {
            sum += one(layer, middle + ((vec2f(x, y) + 0.5) / count - 0.5) * wide);
        }
    }
    return sum / (count.x * count.y);
}

fn looked(layer: Layer, colour: vec3f, at: vec2f) -> vec3f {
    let light = dot(colour, vec3f(0.2126, 0.7152, 0.0722));
    var changed = mix(colour, light * layer.tint.rgb, layer.tint.a);
    changed = mix(vec3f(dot(changed, vec3f(0.2126, 0.7152, 0.0722))), changed, layer.saturation);
    changed = ((changed - 0.5) * layer.contrast + 0.5) * layer.brightness;
    let far = smoothstep(layer.vignette.x, layer.vignette.y, length(at / layer.half_));
    return clamp(changed * (1.0 - far * layer.vignette.z), vec3f(), vec3f(1.0));
}

@fragment
fn drawn(in: Corner) -> @location(0) vec4f {
    let layer = layers[in.number];
    // How far the edges left, top, right and bottom are, inside of the layer.
    let far = vec4f(layer.half_ + in.at, layer.half_ - in.at);
    // How much of this point of the target the layer covers.
    let near = clamp(far / layer.grain.xyxy + 0.5, vec4f(), vec4f(1.0));
    let covers = max(near.xy + near.zw - 1.0, vec2f());
    let soft = select(vec4f(1.0), clamp(far / layer.soft, vec4f(), vec4f(1.0)), layer.soft > vec4f());
    let strength = covers.x * covers.y * soft.x * soft.y * soft.z * soft.w * layer.share;

    let point = taken(layer, in.at);
    if layer.kind == SHADOW {
        return layer.colour * point.a * strength;
    }
    if point.a <= 0.0 {
        return vec4f();
    }
    let colour = looked(layer, point.rgb / point.a, in.at);
    return vec4f(colour, 1.0) * point.a * strength;
}
