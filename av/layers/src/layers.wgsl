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
    invert: vec3f,
    hue: f32,
    dimmed: Dimmed,
    mask: Mask,
    glow: Glow,
    // How much is seen of what is black, and how much more of what is white.
    clear: vec2f,
    // How far its points are scattered, and between which numbers their light lies.
    scatter: vec4f,
    // Between which numbers the part of its colour lies that a point loses by that.
    greyer: vec2f,
    // What it does with what is under it.
    blend: u32,
    // Another number, another chance.
    seed: u32,
    vivid: f32,
    is_scattered: u32,
    // So many colours are in its palette; 0 is without one.
    colours: u32,
    // So far it is drawn beyond its own edges, to each side.
    beyond: f32,
    // So far inside of that its picture ends.
    within: f32,
    // What it is made of.
    kind: u32,
    swept: Swept,
    waved: Waved,
    aside: Aside,
    // Between which points of its picture it can be read.
    least: vec2f,
    most: vec2f,
    // How much more vivid its dull colours become, or how much less its full ones.
    vibrance: f32,
    // There is nothing beside it, in place of its edge.
    spills: u32,
    palette: array<vec4f, 9>,
}

// Its vignette. Everything from the middle of the layer, before it is turned.
struct Dimmed {
    // Where an oval begins and ends; or the power, what is taken from that, and how steep it is.
    numbers: vec3f,
    has_corners: u32,
    // Its own middle, and half its size.
    middle: vec2f,
    half_: vec2f,
    // How much of the colours it takes, and how much of all four numbers.
    darker: f32,
    clearer: f32,
}

// The light that goes round on it.
struct Swept {
    // What it goes around, from the middle of the layer, before it is turned.
    middle: vec2f,
    // Where its front edge is, in parts of the circle.
    angle: f32,
    // 0 when there is no trail.
    power: f32,
    least: f32,
}

// The wave in it. Everything from the middle of the layer, before it is turned.
struct Waved {
    // The middle of its picture, and half the size of that; less than 0 when it is mirrored.
    middle: vec2f,
    half_: vec2f,
    // How far its points go.
    far: vec2f,
    // By how much the phase grows from point to point, and what it is in the middle.
    steep: vec2f,
    start: f32,
    curve: u32,
    // Beside the picture its edge goes on.
    goes_on: u32,
}

// How far red, green and blue are moved to the right.
struct Aside {
    right: vec3f,
    // The left side of the picture, and how wide it is; 0 is without this.
    left: f32,
    wide: f32,
}

// Where the layer is seen. Everything from the middle of the layer, before it is turned.
struct Mask {
    edges: vec4f,
    // The point of its picture in the middle of the layer, and how many of them lie on one point.
    middle: vec2f,
    scale: vec2f,
    size: vec2f,
    stored: vec2f,
    // How much is seen beside it, and how much more where it is white.
    beside: f32,
    more: f32,
    kind: u32,
    // Which of its numbers count.
    reads: u32,
}

// The light of a layer: a picture of it that lies over all of the layer.
struct Glow {
    first: vec2f,
    last: vec2f,
    stored: vec2f,
    share: f32,
    // What shines while this picture is made.
    from_: f32,
    knee: f32,
}

// A part of a picture.
struct Part {
    first: vec2f,
    last: vec2f,
    stored: vec2f,
    kind: u32,
}

const MULTIPLIED = 0u;
const STRAIGHT = 1u;
const OPAQUE = 2u;
const COLOUR = 3u;
// The colour, where the picture covers something.
const SHADOW = 4u;
// Without a mask.
const NONE = 5u;
// As MULTIPLIED, but its light can be more than what it covers. That is only added to what is under it.
const DRAWN = 6u;

// How light a point of a mask is, its first number, or how much it covers.
const BRIGHT = 0u;
const FIRST = 1u;
const COVER = 2u;

// Whether points of a layer come from elsewhere in its picture, by a wave or because its colours lie beside each
// other. A card pays also for what is asked and not done, so the layers without that have a program without it.
override MOVES: bool = false;

// How a wave goes on, as it is counted in `Curve`. The last one is by chance, and so many numbers of it are known.
const SINE = 1u;
const STEPS = 2u;
const SAW = 3u;
const TRIANGLE = 4u;
const CHANCES = 4096u;

// The modes that read what is under them, as they are counted in `Blend`.
const LIGHTEN = 3u;
const MULTIPLY = 4u;
const OVERLAY = 5u;
const SOFT_LIGHT = 6u;
const DODGE = 7u;
const BURN = 8u;
const DIFFERENCE = 9u;
const SUM = 10u;

// How light a colour is. The same as in Resolume Arena.
const LIGHT = vec3f(0.3, 0.59, 0.11);

// The same for a colour that is laid over a picture, as Colorize of Resolume Arena has it.
const TINTED = vec3f(0.36, 0.4, 0.24);

@group(0) @binding(0) var<storage, read> layers: array<Layer>;
@group(0) @binding(1) var smooth_: sampler;
@group(1) @binding(0) var picture: texture_2d<f32>;
@group(1) @binding(1) var masking: texture_2d<f32>;
@group(1) @binding(2) var glowing: texture_2d<f32>;
// What was drawn until now.
@group(2) @binding(0) var under: texture_2d<f32>;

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
fn straight(of_: texture_2d<f32>, at: vec2f) -> vec4f {
    let from_ = at - 0.5;
    let corner = floor(from_);
    let part = from_ - corner;
    let end = vec2i(textureDimensions(of_)) - 1;
    var sum = vec4f();
    for (var i = 0; i < 4; i++) {
        let step_ = vec2i(i & 1, i >> 1u);
        let point = textureLoad(of_, clamp(vec2i(corner) + step_, vec2i(), end), 0);
        let near = mix(1.0 - part, part, vec2f(step_));
        sum += covering(point, STRAIGHT) * near.x * near.y;
    }
    return sum;
}

// A point as it is stored, multiplied by what it covers.
fn covering(point: vec4f, kind: u32) -> vec4f {
    if kind == STRAIGHT {
        return vec4f(point.rgb * point.a, point.a);
    }
    return select(point, vec4f(point.rgb, 1.0), kind == OPAQUE);
}

fn one(of_: texture_2d<f32>, part: Part, at: vec2f) -> vec4f {
    // Half a point inside of what is shown, so that nothing beside it is mixed in.
    let middle = (part.first + part.last) * 0.5;
    let first = min(min(part.first, part.last) + 0.5, middle);
    let last = max(max(part.first, part.last) - 0.5, middle);
    let inside = clamp(at, first, last);
    if part.kind == STRAIGHT {
        return straight(of_, inside);
    }
    return covering(textureSampleLevel(of_, smooth_, inside / part.stored, 0.0), part.kind);
}

// A point of the target is as large as several points of a picture that is shown small. All of them
// count, or fine lines flicker.
fn count_of(wide: vec2f) -> vec2f {
    return clamp(ceil(abs(wide) - 0.01), vec2f(1.0), vec2f(16.0));
}

// `wide` points of the picture lie on a point of the target, around `middle`.
fn taken(of_: texture_2d<f32>, part: Part, middle: vec2f, wide: vec2f) -> vec4f {
    let count = count_of(wide);
    var sum = vec4f();
    for (var y = 0.0; y < count.y; y += 1.0) {
        for (var x = 0.0; x < count.x; x += 1.0) {
            sum += one(of_, part, middle + ((vec2f(x, y) + 0.5) / count - 0.5) * wide);
        }
    }
    return sum / (count.x * count.y);
}

fn shown(layer: Layer, at: vec2f) -> vec4f {
    if layer.kind == COLOUR {
        return layer.colour;
    }
    let own = layer.half_ - layer.within;
    let scale = (layer.last - layer.first) / (own * 2.0);
    let part = Part(layer.least, layer.most, layer.stored, layer.kind);
    return taken(picture, part, layer.first + (at + own) * scale, scale * layer.grain);
}

// How much of a point of the target lies inside of edges that are so far away: left, top, right and
// bottom.
fn inside_of(far: vec4f, grain: vec2f) -> f32 {
    let near = clamp(far / grain.xyxy + 0.5, vec4f(), vec4f(1.0));
    let covers = max(near.xy + near.zw - 1.0, vec2f());
    return covers.x * covers.y;
}

fn left_by(mask: Mask, at: vec2f, grain: vec2f) -> f32 {
    if mask.kind == NONE {
        return 1.0;
    }
    let covers = inside_of(vec4f(at - mask.edges.xy, mask.edges.zw - at), grain);
    var light = 1.0;
    // Only where it lies: a large picture on a small place is read at up to 256 points.
    if covers > 0.0 && mask.kind != COLOUR {
        let part = Part(vec2f(), mask.size, mask.stored, mask.kind);
        let point = taken(masking, part, mask.middle + at * mask.scale, grain * mask.scale);
        light = dot(point.rgb, LIGHT);
        if mask.reads == FIRST {
            light = point.r;
        } else if mask.reads == COVER {
            light = point.a;
        }
        // Some formats have numbers beyond white and black.
        light = clamp(light, 0.0, 1.0);
    }
    return mask.beside + mask.more * light * covers;
}

// Goes round the circle of the hues by a part of it. The largest and the smallest number stay.
fn turned_hue(colour: vec3f, by: f32) -> vec3f {
    let most = most_of(colour);
    let range = most - min(colour.r, min(colour.g, colour.b));
    if range <= 0.0 {
        return colour;
    }
    // From 0 to 6: red, yellow, green, cyan, blue, magenta.
    var hue = 0.0;
    if most == colour.r {
        hue = (colour.g - colour.b) / range;
    } else if most == colour.g {
        hue = (colour.b - colour.r) / range + 2.0;
    } else {
        hue = (colour.r - colour.g) / range + 4.0;
    }
    let from_ = fract((hue / 6.0 + by) + vec3f(0.0, 2.0, 1.0) / 3.0) * 6.0;
    return most - range * (1.0 - clamp(abs(from_ - 3.0) - 1.0, vec3f(), vec3f(1.0)));
}

// Takes a colour so many times as far away from the grey that is as light, but not beyond white and black.
fn vivider(colour: vec3f, times: f32) -> vec3f {
    let most = most_of(colour);
    let least = min(colour.r, min(colour.g, colour.b));
    let middle = (most + least) * 0.5;
    let can = (1.0 - abs(2.0 * middle - 1.0)) / max(most - least, 1e-6);
    return middle + (colour - middle) * clamp(times, 0.0, max(can, 1.0));
}

// Takes a colour further away from its grey the duller it is, or nearer the fuller it is. It is done with light, and
// not with the numbers of the picture.
fn more_vibrant(colour: vec3f, amount: f32) -> vec3f {
    let light = pow(max(colour, vec3f()), vec3f(2.2));
    let grey = (light.r + light.g + light.b) / 3.0;
    if grey <= 0.0 {
        return colour;
    }
    let least = min(light.r, min(light.g, light.b));
    let wide = most_of(light) - least;
    // 1 for a grey, and 0 for a full colour.
    let dull = least / grey;
    let more = select(0.25 + 0.5 * wide, dull * (1.234 + 0.435 * dull - wide), amount > 0.0);
    return pow(clamp(grey + (light - grey) * (1.0 + amount * more), vec3f(), vec3f(1.0)), vec3f(1.0 / 2.2));
}

// What a vignette leaves that takes away so much.
fn left_at(dimmed: Dimmed, at: vec2f, share: f32) -> f32 {
    // From its middle, and its sides are at 1.
    let far = (at - dimmed.middle) / dimmed.half_;
    if dimmed.has_corners == 0u {
        return max(1.0 - smoothstep(dimmed.numbers.x, dimmed.numbers.y, length(far)) * share, 0.0);
    }
    // Beyond two of its sides both would be less than nothing, and together more.
    let inside = max(1.0 - far * far, vec2f());
    var left = 1.0;
    if dimmed.numbers.x > 0.0 {
        left = pow(inside.x * inside.y, dimmed.numbers.x);
    }
    left = clamp((left - dimmed.numbers.y) * dimmed.numbers.z, 0.0, 1.0);
    return max(1.0 - (1.0 - left) * share, 0.0);
}

// How much is seen of a point in a light that goes round.
fn seen_in(swept: Swept, at: vec2f) -> f32 {
    var left = 1.0;
    if swept.power > 0.0 {
        let far = at - swept.middle;
        // The middle itself has no angle, so it is as to the right of it.
        let right = select(far.x, 1.0, all(far == vec2f()));
        // From 0 just before the front edge to 1 just behind it, with the clock.
        let way = fract(atan2(far.y, right) / 6.2831853 - swept.angle);
        left = pow(way, swept.power);
    }
    return clamp(left + swept.least, 0.0, 1.0);
}

// How much of a point has its colour: what it covers, or how light it is when that is more.
fn full(point: vec4f) -> f32 {
    return max(point.a, min(most_of(point.rgb), 1.0));
}

// The same for a point of a picture. Only one that was drawn here can have more light than it covers: in others
// that is a colour that some program left where they cover nothing, and it comes in between the points.
fn full_of(layer: Layer, point: vec4f) -> f32 {
    return select(point.a, full(point), layer.kind == DRAWN);
}

// A point of the picture without what is dark in it, multiplied by what it covers. Its colours are still
// those of the picture. Where it covers nothing it has none: some programs leave a colour there.
fn cleared(layer: Layer, point: vec4f) -> vec4f {
    if point.a <= 0.0 {
        return vec4f();
    }
    if layer.clear.y == 0.0 {
        return point;
    }
    let left = clamp(layer.clear.x + layer.clear.y * dot(point.rgb / full_of(layer, point), LIGHT), 0.0, 1.0);
    return point * min(left / point.a, 1.0);
}

fn looked(number: u32, own: vec3f, at: vec2f) -> vec3f {
    let layer = layers[number];
    var colour = own;
    if layer.hue != 0.0 {
        colour = turned_hue(own, layer.hue);
    }
    if layer.vivid != 1.0 {
        colour = vivider(colour, layer.vivid);
    }
    if layer.vibrance != 0.0 {
        colour = more_vibrant(colour, layer.vibrance);
    }
    var changed = colour;
    if layer.tint.a > 0.0 {
        changed = min(dot(colour, TINTED) * layer.tint.rgb, vec3f(1.0));
    }
    if layer.colours > 1u {
        // Out of the buffer: to choose from the copy, the card would have to keep all of it at hand.
        let way = clamp(dot(changed, TINTED), 0.0, 1.0) * f32(layer.colours - 1u);
        let first = min(u32(way), layer.colours - 2u);
        changed = mix(layers[number].palette[first].rgb, layers[number].palette[first + 1u].rgb, way - f32(first));
    }
    changed = mix(vec3f(dot(changed, LIGHT)), changed, layer.saturation);
    changed = ((changed - 0.5) * layer.contrast + 0.5) * layer.brightness;
    if any(layer.invert != vec3f()) {
        changed = clamp(changed, vec3f(), vec3f(1.0));
        changed = mix(changed, 1.0 - changed, layer.invert);
    }
    return clamp(changed * left_at(layer.dimmed, at, layer.dimmed.darker), vec3f(), vec3f(1.0));
}

// From where a point comes in a wave.
fn moved(wave: Waved, at: vec2f) -> vec2f {
    let phase = wave.start + dot(at - wave.middle, wave.steep);
    let way = fract(phase);
    var form = 0.0;
    switch wave.curve {
        case SINE: {
            form = sin(phase);
        }
        case STEPS: {
            form = select(0.0, 1.0, way > 0.5);
        }
        case SAW: {
            form = way;
        }
        case TRIANGLE: {
            form = abs(2.0 * way - 1.0);
        }
        default: {
            form = 0.4 + 0.2 * dice(vec3u(bitcast<u32>(i32(floor(phase))) % CHANCES, 0u, 0u)).x;
        }
    }
    return at + wave.far * (form * 0.5 - 0.25);
}

// From where a colour of a point comes when they lie beside each other.
fn beside(layer: Layer, at: vec2f, right: f32) -> vec2f {
    let left = layer.aside.left;
    let wide = layer.aside.wide;
    if layer.spills != 0u {
        return vec2f(at.x - right, at.y);
    }
    return vec2f(left + fract((at.x - left - right) / wide) * wide, at.y);
}

// Three numbers from 0 to 1 by chance, for a point of the layer (PCG3D of Jarzynski and Olano).
fn chance(layer: Layer, at: vec2f) -> vec3f {
    let point = vec2i(floor((at + layer.half_ - layer.beyond) / layer.grain));
    return dice(vec3u(bitcast<vec2u>(point), layer.seed));
}

fn dice(of_: vec3u) -> vec3f {
    var v = of_ * 1664525u + 1013904223u;
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    v ^= v >> vec3u(16u);
    v.x += v.y * v.z;
    v.y += v.z * v.x;
    v.z += v.x * v.y;
    return vec3f(v) / 4294967296.0;
}

// What a layer has at a point of it. What lies on the layer and not in its picture is that of another point.
fn painted(number: u32, place: vec2f, at: vec2f) -> vec4f {
    let layer = layers[number];
    var from_ = place;
    var covers = 1.0;
    if MOVES {
        let is_waved = layer.waved.curve != 0u;
        if is_waved {
            from_ = moved(layer.waved, place);
        }
        if layer.spills != 0u {
            covers = inside_of(vec4f(layer.half_ + from_, layer.half_ - from_), layer.grain);
        } else if is_waved && layer.waved.goes_on == 0u {
            let far = from_ - layer.waved.middle;
            let half = abs(layer.waved.half_);
            covers = inside_of(vec4f(half + far, half - far), layer.grain);
        }
    }
    var point = cleared(layer, shown(layer, from_));
    if layer.within > 0.0 {
        let own = layer.half_ - layer.within;
        point *= inside_of(vec4f(own + from_, own - from_), layer.grain);
    }
    let whole = full_of(layer, point);
    if whole > 0.0 {
        point = vec4f(looked(number, point.rgb / whole, at) * whole, point.a);
    }
    // Only of its light. What is not seen is black and not clear.
    let left = seen_in(layer.swept, at);
    if layer.glow.share > 0.0 {
        let glow = layer.glow;
        let scale = (glow.last - glow.first) / (layer.half_ * 2.0);
        let part = Part(glow.first, glow.last, glow.stored, MULTIPLIED);
        let light = taken(glowing, part, glow.first + (from_ + layer.half_) * scale, scale * layer.grain);
        let colour = min(point.rgb + light.rgb * glow.share * left_at(layer.dimmed, at, layer.dimmed.darker), vec3f(1.0)) * left;
        // What was only added before the light came is still only added. The light covers as much as is seen of it.
        let added = max(most_of(point.rgb) * left - point.a, 0.0);
        point = vec4f(colour, max(point.a, most_of(colour) - added));
    } else {
        point = vec4f(point.rgb * left, point.a);
    }
    return point * covers;
}

// What is seen of a layer at a point of the target.
fn seen(number: u32, at: vec2f) -> vec4f {
    let layer = layers[number];
    // How far the edges left, top, right and bottom are, inside of the layer.
    let far = vec4f(layer.half_ + at, layer.half_ - at);
    let covers = inside_of(far, layer.grain) * left_by(layer.mask, at, layer.grain);
    let inner = far - layer.beyond;
    let soft = select(vec4f(1.0), clamp(inner / layer.soft, vec4f(), vec4f(1.0)), layer.soft > vec4f());
    let strength = covers * soft.x * soft.y * soft.z * soft.w * layer.share;
    if strength <= 0.0 {
        return vec4f();
    }

    // From where the picture and its light are taken.
    var from_ = at;
    var by = vec3f();
    if layer.is_scattered != 0u {
        by = chance(layer, at);
        // A place in all of the layer, from 0 to 1, but not beyond half of it from here. A part of the way to there.
        let here = at / (layer.half_ * 2.0) + 0.5;
        from_ += (clamp(here + by.xy - 0.5, vec2f(), vec2f(1.0)) - here) * 2.0 * layer.scatter.xy;
    }
    if layer.kind == SHADOW {
        return layer.colour * shown(layer, from_).a * strength;
    }
    var point: vec4f;
    if MOVES {
        // The middle of a point of which an edge leaves a part can lie beside the layer, and what is there is not its own.
        let inside = max(layer.half_ - layer.grain * 0.5, vec2f());
        from_ = clamp(from_, -inside, inside);
        // Once, or for each colour from another place. The compiler of Direct3D writes a loop out whole that puts a
        // number into one place of a vector by its counter, and takes very long for that.
        let is_apart = layer.aside.wide != 0.0;
        for (var i = 0; i < select(1, 3, is_apart); i++) {
            var place = from_;
            var mine = vec3f(1.0);
            if is_apart {
                mine = vec3f(vec3i(i) == vec3i(0, 1, 2));
                place = beside(layer, from_, dot(layer.aside.right, mine));
            }
            let one = painted(number, place, at);
            point = vec4f(point.rgb + one.rgb * mine, max(point.a, one.a));
        }
    } else {
        point = painted(number, from_, at);
    }
    if layer.dimmed.clearer > 0.0 {
        point *= left_at(layer.dimmed, at, layer.dimmed.clearer);
    }
    if layer.is_scattered != 0u {
        let grey = mix(layer.greyer.x, layer.greyer.y, by.z);
        let light = mix(layer.scatter.z, layer.scatter.w, by.z);
        let colour = mix(point.rgb, vec3f(dot(point.rgb, LIGHT)), grey) * light;
        point = vec4f(min(colour, vec3f(full(point))), point.a) * point.a;
    }
    return point * strength;
}

fn most_of(colour: vec3f) -> f32 {
    return max(colour.r, max(colour.g, colour.b));
}

// The light of a point of the picture, multiplied by what it covers.
fn light_of(number: u32, own: vec4f, at: vec2f) -> vec3f {
    let layer = layers[number];
    let point = cleared(layer, own);
    let whole = full_of(layer, point);
    if whole <= 0.0 {
        return vec3f();
    }
    let colour = looked(number, point.rgb / whole, at);
    let bright = dot(colour, LIGHT);
    let over = bright - layer.glow.from_;
    // Nothing below the knee, a parabola in it, and a straight line above it.
    let knee = clamp(over + layer.glow.knee, 0.0, 2.0 * layer.glow.knee);
    let light = max(knee * knee / (4.0 * layer.glow.knee + 1e-6), over);
    return colour * max(light, 0.0) / max(bright, 1e-6) * whole;
}

// What shines of a layer, alone. Every point of the picture shines or does not, before several of them
// become one: a thin bright line would be too dark after that. And each counts by how much of it lies
// here, or such a line would blink while its layer grows slowly.
@fragment
fn shining(in: Corner) -> @location(0) vec4f {
    let layer = layers[in.number];
    let covers = inside_of(vec4f(layer.half_ + in.at, layer.half_ - in.at), layer.grain);
    if layer.kind == COLOUR {
        return vec4f(light_of(in.number, layer.colour, in.at), 1.0) * covers;
    }
    let scale = (layer.last - layer.first) / (layer.half_ * 2.0);
    // Never less than one point wide, so that the light goes over from point to point.
    let wide = clamp(abs(scale * layer.grain), vec2f(1.0), vec2f(16.0));
    let middle = layer.first + (in.at + layer.half_) * scale;
    let least = min(layer.first, layer.last);
    let most = max(layer.first, layer.last);
    let last = clamp(middle + wide * 0.5, least, most);
    let first = min(clamp(middle - wide * 0.5, least, most), last - 0.01);
    let end = vec2i(textureDimensions(picture)) - 1;
    var sum = vec3f();
    for (var y = floor(first.y); y < last.y; y += 1.0) {
        for (var x = floor(first.x); x < last.x; x += 1.0) {
            let corner = vec2f(x, y);
            let here = min(last, corner + 1.0) - max(first, corner);
            let point = textureLoad(picture, clamp(vec2i(corner), vec2i(), end), 0);
            sum += light_of(in.number, covering(point, layer.kind), in.at) * here.x * here.y;
        }
    }
    let all = last - first;
    return vec4f(sum / (all.x * all.y), 1.0) * covers;
}

@fragment
fn drawn(in: Corner) -> @location(0) vec4f {
    return seen(in.number, in.at);
}

fn dodge(below: f32, above: f32) -> f32 {
    if below <= 0.0 {
        return 0.0;
    }
    return select(min(below / (1.0 - above), 1.0), 1.0, above >= 1.0);
}

// Both are opaque here.
fn mixed(blend: u32, below: vec3f, above: vec3f) -> vec3f {
    switch blend {
        case LIGHTEN: {
            return max(below, above);
        }
        case MULTIPLY: {
            return below * above;
        }
        case OVERLAY: {
            let light = 1.0 - 2.0 * (1.0 - below) * (1.0 - above);
            return select(light, 2.0 * below * above, below <= vec3f(0.5));
        }
        case SOFT_LIGHT: {
            let light = 1.0 - (1.0 - below) * (1.5 - above);
            return select(light, below * (above + 0.5), above < vec3f(0.5));
        }
        case DODGE: {
            return vec3f(dodge(below.r, above.r), dodge(below.g, above.g), dodge(below.b, above.b));
        }
        case BURN: {
            let dark = 1.0 - below;
            let light = 1.0 - above;
            return 1.0 - vec3f(dodge(dark.r, light.r), dodge(dark.g, light.g), dodge(dark.b, light.b));
        }
        case DIFFERENCE: {
            return abs(below - above);
        }
        case SUM: {
            return min(below + above, vec3f(1.0));
        }
        default: {
            return above;
        }
    }
}

// Is laid over what is under it, as `drawn` is. Only the part that lies over something is mixed with it.
@fragment
fn reading(in: Corner) -> @location(0) vec4f {
    let layer = layers[in.number];
    let own = seen(in.number, in.at);
    if own.a <= 0.0 {
        return vec4f();
    }
    let below = textureLoad(under, vec2i(in.position.xy), 0);
    // Light that is only added has nothing to be mixed with, so it covers here.
    let covers = full(own);
    let above = own.rgb / covers;
    let colour = clamp(below.rgb / max(below.a, 1e-6), vec3f(), vec3f(1.0));
    return vec4f(mix(above, mixed(layer.blend, colour, above), below.a) * covers, covers);
}

@vertex
fn whole(@builtin(vertex_index) index: u32) -> @builtin(position) vec4f {
    return vec4f(f32(index & 1u) * 4.0 - 1.0, 1.0 - f32(index >> 1u) * 4.0, 0.0, 1.0);
}

@fragment
fn through(@builtin(position) position: vec4f) -> @location(0) vec4f {
    return textureLoad(under, vec2i(position.xy), 0);
}
