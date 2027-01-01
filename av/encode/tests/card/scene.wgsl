// What `scene.rs` draws on the CPU.

struct Settings { size: vec2<u32>, left: u32 }
var<immediate> s: Settings;
@group(0) @binding(0) var brightness: texture_storage_2d<r8unorm, write>;
@group(0) @binding(1) var colour: texture_storage_2d<rg8unorm, write>;

fn pixel(at: vec2<u32>) -> vec3<f32> {
    let p = vec2<f32>(at) / vec2<f32>(s.size);
    var c = vec3(0.2 + 0.5 * p.x, 0.25 + 0.4 * p.y, 0.7 - 0.4 * p.x * p.y);
    let across = at.x >= s.left && at.x < s.left + s.size.x / 4u;
    if across && at.y >= s.size.y / 3u && at.y < s.size.y * 2u / 3u {
        c = vec3(0.9 - 0.3 * p.y, 0.35 + 0.3 * p.x, 0.2);
    }
    let y = dot(c, vec3(0.2126, 0.7152, 0.0722));
    let ycbcr = vec3(219.0 * y, 224.0 * (c.b - y) / 1.8556, 224.0 * (c.r - y) / 1.5748);
    return (ycbcr + vec3(16.0, 128.0, 128.0)) / 255.0;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    if any(id.xy >= s.size / 2u) { return; }
    let first = id.xy * 2u;
    var sum = vec2(0.0);
    for (var n = 0u; n < 4u; n++) {
        let at = first + vec2(n % 2u, n / 2u);
        let c = pixel(at);
        textureStore(brightness, at, vec4(c.x));
        sum += c.yz;
    }
    textureStore(colour, id.xy, vec4(sum / 4.0, 0.0, 0.0));
}
