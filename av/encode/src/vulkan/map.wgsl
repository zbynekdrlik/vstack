// The map of a broadcast's picture: how much coarser each square of 16x16 samples may be than the
// rate alone would have it. Where the picture is dark and flat nothing, so what the others save goes
// there: that is where an eye sees the squares of the encoder stand still and jump.
//
// Everything is in whole numbers, so every card gives the same map.

struct Settings {
    // The picture, in samples.
    picture: vec2<u32>,
    // A row of `samples`, and one of `map`, in words.
    row: u32,
    map_row: u32,
    // So many squares are in a word of `map`: 4, 2 or 1.
    in_word: u32,
}
var<immediate> settings: Settings;

// The brightness, four samples in a word.
@group(0) @binding(0) var<storage, read> samples: array<u32>;
// `in_word` squares in a word, the first in its lowest bits.
@group(0) @binding(1) var<storage, read_write> map: array<u32>;

const SQUARE = 16u;
// `COARSER` in map.rs.
const COARSER = 4u;
// A square is dark when the mean of its samples is at most the first. At the second it is not dark
// at all, and between them it goes evenly from one to the other.
const DARK = 40u;
const BRIGHT = 60u;
// The same for flat, with the variance of the samples.
const FLAT = 8u;
const ROUGH = 24u;

// How dark or flat, from 0 to 256: `value` against the two borders, all three times `scale`.
fn part(value: u32, whole: u32, none: u32, scale: u32) -> u32 {
    let side = (none - whole) * scale;
    let below = none * scale - min(value, none * scale);
    return min(below, side) * 256u / side;
}

fn coarser(square: vec2<u32>) -> u32 {
    let first = square * SQUARE;
    if any(first >= settings.picture) { return COARSER; }
    let end = min(first + SQUARE, settings.picture);
    var sum = 0u;
    var of_squares = 0u;
    for (var y = first.y; y < end.y; y++) {
        for (var x = first.x; x < end.x; x += 4u) {
            let four = unpack4xU8(samples[y * settings.row + x / 4u]);
            let there = vec4(x) + vec4(0u, 1u, 2u, 3u) < vec4(end.x);
            let inside = select(vec4(0u), four, there);
            sum += dot(inside, vec4(1u));
            of_squares += dot(inside, inside);
        }
    }
    let sides = end - first;
    let count = sides.x * sides.y;
    // The variance times `count * count`: at most 255 * 255 * 65536, which still fits.
    let spread = of_squares * count - sum * sum;
    let calm = part(sum, DARK, BRIGHT, count) * part(spread, FLAT, ROUGH, count * count);
    return (COARSER * 65536u - COARSER * calm + 32768u) / 65536u;
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let down = arrayLength(&map) / settings.map_row;
    if id.x >= settings.map_row || id.y >= down { return; }
    var word = 0u;
    for (var n = 0u; n < settings.in_word; n++) {
        word |= coarser(vec2(id.x * settings.in_word + n, id.y)) << (32u / settings.in_word * n);
    }
    map[id.y * settings.map_row + id.x] = word;
}
