// The picture of a share out of a decoded one of another size. Each new sample is the mean of the
// area it covers, so nothing falls between two samples, and thin lines do not flicker. One that
// covers less than a sample goes evenly from one to the next.

struct Settings {
    // How many samples of the decoded picture lie on one new sample, across and down.
    ratio: vec2<f32>,
}
var<immediate> settings: Settings;

@group(0) @binding(0) var decoded_brightness: texture_storage_2d<r8unorm, read>;
@group(0) @binding(1) var decoded_colour: texture_storage_2d<rg8unorm, read>;
@group(0) @binding(2) var new_brightness: texture_storage_2d<r8unorm, write>;
@group(0) @binding(3) var new_colour: texture_storage_2d<rg8unorm, write>;

// What a new sample covers, in samples of the decoded picture.
struct Area {
    first: vec2<f32>,
    end: vec2<f32>,
}

// The colour of H.264 in 4:2:0 lies on the left one of its two columns, a quarter of its own sample
// left of the middle, in both pictures.
fn area(at: vec2<u32>, left_by: f32) -> Area {
    let side = settings.ratio;
    let middle = (vec2<f32>(at) + 0.5) * side - vec2(left_by * (side.x - 1.0), 0.0);
    let half = max(side, vec2(1.0)) / 2.0;
    return Area(middle - half, middle + half);
}

// Which part of the area the sample `at` is.
fn part(area: Area, at: vec2<i32>) -> f32 {
    let sides = min(vec2<f32>(at) + 1.0, area.end) - max(vec2<f32>(at), area.first);
    let whole = area.end - area.first;
    return max(sides.x, 0.0) * max(sides.y, 0.0) / (whole.x * whole.y);
}

fn brightness(at: vec2<u32>) -> f32 {
    let area = area(at, 0.0);
    let last = vec2<i32>(textureDimensions(decoded_brightness)) - 1;
    var sum = 0.0;
    for (var y = i32(floor(area.first.y)); f32(y) < area.end.y; y++) {
        for (var x = i32(floor(area.first.x)); f32(x) < area.end.x; x++) {
            let there = clamp(vec2(x, y), vec2(0), last);
            sum += part(area, vec2(x, y)) * textureLoad(decoded_brightness, there).x;
        }
    }
    return sum;
}

fn colour(at: vec2<u32>) -> vec2<f32> {
    let area = area(at, 0.25);
    let last = vec2<i32>(textureDimensions(decoded_colour)) - 1;
    var sum = vec2(0.0);
    for (var y = i32(floor(area.first.y)); f32(y) < area.end.y; y++) {
        for (var x = i32(floor(area.first.x)); f32(x) < area.end.x; x++) {
            let there = clamp(vec2(x, y), vec2(0), last);
            sum += part(area, vec2(x, y)) * textureLoad(decoded_colour, there).xy;
        }
    }
    return sum;
}

// Each item draws one sample of the colour and the four of the brightness that go with it.
@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= textureDimensions(new_colour)) { return; }
    for (var n = 0u; n < 4u; n++) {
        let at = id.xy * 2u + vec2(n % 2u, n / 2u);
        textureStore(new_brightness, at, vec4(brightness(at)));
    }
    textureStore(new_colour, id.xy, vec4(colour(id.xy), 0.0, 0.0));
}
