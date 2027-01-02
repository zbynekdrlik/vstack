//! Draws on the software card and looks at single points. The expected numbers are counted by hand.

mod coarse;
mod light;
mod masks;
mod mixing;
mod palette;
mod scatter;
mod shadows;
mod spill;
mod sweeps;
mod vignettes;
mod waves;
mod windows;

use layers::{
    Apart, Blend, Bloom, Clear, Coarse, Composer, Curve, Cut, Form, Ground, Layer, LayerError,
    Look, Picture, Place, Rim, Scatter, Shadow, Share, Sweep, Vignette, Wave, Window,
};
use std::sync::{Mutex, MutexGuard, PoisonError};
use wgpu::{TextureFormat, TextureUsages};

const CANVAS: [u32; 2] = [64, 32];
const OUT: TextureFormat = TextureFormat::Rgba8Unorm;
const WHITE: [u8; 4] = [255; 4];
const BLACK: [u8; 4] = [0, 0, 0, 255];
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];

struct Card {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// One for all pictures of a test: it takes much longer to make than a picture.
    composer: Mutex<Composer>,
}

/// One card for all tests, and one test at a time: software cards fall over when several are opened
/// at once.
fn card() -> MutexGuard<'static, Option<Card>> {
    static CARD: Mutex<Option<Card>> = Mutex::new(None);
    let mut card = CARD.lock().unwrap_or_else(PoisonError::into_inner);
    card.get_or_insert_with(|| {
        let mut asked = wgpu::InstanceDescriptor::new_without_display_handle();
        asked.backends = wgpu::Backends::VULKAN | wgpu::Backends::DX12;
        let options = wgpu::RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        };
        let adapter = wgpu::Instance::new(asked);
        let adapter = pollster::block_on(adapter.request_adapter(&options)).expect("a card");
        let asked = wgpu::DeviceDescriptor::default();
        let (device, queue) = pollster::block_on(adapter.request_device(&asked)).unwrap();
        device.set_device_lost_callback(|reason, why| eprintln!("lost the card: {reason:?} {why}"));
        let composer = Mutex::new(Composer::new(&device, CANVAS, OUT).unwrap());
        Card {
            device,
            queue,
            composer,
        }
    });
    card
}

impl Card {
    fn texture(
        &self,
        [width, height]: [u32; 2],
        format: TextureFormat,
        usage: TextureUsages,
    ) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
    }

    /// A texture of `stored` points, of which the first `size` are the picture.
    fn stored(
        &self,
        stored: [u32; 2],
        size: [u32; 2],
        form: Form,
        point: impl Fn(u32, u32) -> [u8; 4],
    ) -> Picture {
        let usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
        let texture = self.texture(stored, OUT, usage);
        let [width, height] = stored;
        let bytes: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| point(x, y))
            .collect();
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: None,
        };
        self.queue
            .write_texture(texture.as_image_copy(), &bytes, layout, texture.size());
        Picture::new(&texture, size, form).unwrap()
    }

    fn picture(&self, size: [u32; 2], form: Form, point: impl Fn(u32, u32) -> [u8; 4]) -> Picture {
        self.stored(size, size, form, point)
    }

    fn draw(&self, ground: Ground, layers: &[Layer]) -> Seen {
        self.drawn(|composer, encoder, to| composer.draw(encoder, to, ground, layers))
    }

    fn windows(&self, ground: Ground, windows: &[(Window, &[Layer])]) -> Seen {
        self.drawn(|composer, encoder, to| composer.draw_windows(encoder, to, ground, windows))
    }

    fn drawn(
        &self,
        draw: impl FnOnce(&mut Composer, &mut wgpu::CommandEncoder, &wgpu::TextureView),
    ) -> Seen {
        let mut composer = (self.composer.lock()).unwrap_or_else(PoisonError::into_inner);
        let usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
        let target = self.texture(CANVAS, OUT, usage);
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let view = target.create_view(&Default::default());
        draw(&mut composer, &mut encoder, &view);
        self.read(encoder, &target)
    }

    fn read(&self, mut encoder: wgpu::CommandEncoder, target: &wgpu::Texture) -> Seen {
        let row = CANVAS[0] * 4;
        let back = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(row * CANVAS[1]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let layout = wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(row),
            rows_per_image: None,
        };
        let to = wgpu::TexelCopyBufferInfo {
            buffer: &back,
            layout,
        };
        encoder.copy_texture_to_buffer(target.as_image_copy(), to, target.size());
        self.queue.submit([encoder.finish()]);
        back.map_async(wgpu::MapMode::Read, .., |done| done.unwrap());
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let bytes = back.get_mapped_range(..).unwrap();
        Seen(bytes.as_chunks().0.to_vec())
    }
}

/// What was drawn.
struct Seen(Vec<[u8; 4]>);

impl Seen {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.0[(y * CANVAS[0] + x) as usize]
    }

    #[track_caller]
    fn is(&self, x: u32, y: u32, wanted: [u8; 4]) {
        let seen = self.at(x, y);
        let near = seen.iter().zip(wanted).all(|(a, b)| a.abs_diff(b) <= 1);
        assert!(near, "({x}, {y}) is {seen:?} and not {wanted:?}");
    }

    /// Everything in the rectangle is `inside`, everything else is black.
    #[track_caller]
    fn is_only(&self, [left, top, right, bottom]: [u32; 4], inside: [u8; 4]) {
        for y in 0..CANVAS[1] {
            for x in 0..CANVAS[0] {
                let within = (left..right).contains(&x) && (top..bottom).contains(&y);
                self.is(x, y, if within { inside } else { BLACK });
            }
        }
    }
}

fn colour([r, g, b, _]: [u8; 4]) -> Picture {
    Picture::colour([r, g, b].map(|part| f32::from(part) / 255.0))
}

fn place(left: f32, top: f32, width: f32, height: f32) -> Place {
    Place {
        left,
        top,
        width,
        height,
        turn: 0.0,
    }
}

const ALL: Place = Place {
    left: 0.0,
    top: 0.0,
    width: 64.0,
    height: 32.0,
    turn: 0.0,
};

fn layer(picture: Picture, place: Place) -> Layer {
    Layer {
        picture,
        place,
        ..Default::default()
    }
}

/// A single colour over the whole canvas.
fn flat(of: [u8; 4]) -> Layer {
    layer(colour(of), ALL)
}

fn looks(of: [u8; 4], look: Look) -> Layer {
    Layer { look, ..flat(of) }
}

#[test]
fn a_layer_covers_its_place_and_nothing_else() {
    let card = card();
    let card = card.as_ref().unwrap();
    let red = card.picture([5, 3], Form::Opaque, |_, _| RED);
    let seen = card.draw(Ground::Black, &[layer(red, place(8.0, 4.0, 16.0, 8.0))]);
    seen.is_only([8, 4, 24, 12], RED);
    card.draw(Ground::Black, &[]).is_only([0; 4], RED);
}

#[test]
fn an_edge_between_two_points_covers_a_part_of_them() {
    let card = card();
    let card = card.as_ref().unwrap();
    let seen = card.draw(
        Ground::Black,
        &[layer(colour(WHITE), place(8.25, 4.0, 16.0, 7.5))],
    );
    seen.is(8, 5, [191, 191, 191, 255]);
    seen.is(24, 5, [64, 64, 64, 255]);
    seen.is(12, 11, [128, 128, 128, 255]);
    // Thinner than a point, in the middle of one.
    let seen = card.draw(
        Ground::Black,
        &[layer(colour(WHITE), place(8.25, 4.0, 0.5, 8.0))],
    );
    seen.is(8, 5, [128, 128, 128, 255]);
    seen.is(7, 5, BLACK);
    seen.is(9, 5, BLACK);
}

#[test]
fn the_last_layer_lies_on_top() {
    let card = card();
    let card = card.as_ref().unwrap();
    let over = layer(colour(BLUE), place(0.0, 0.0, 32.0, 32.0));
    let seen = card.draw(Ground::Black, &[flat(RED), over]);
    seen.is(31, 9, BLUE);
    seen.is(32, 9, RED);
}

#[test]
fn a_share_is_a_part_of_the_picture() {
    let card = card();
    let card = card.as_ref().unwrap();
    let half = Layer {
        share: Share::of(1, 2),
        ..flat(WHITE)
    };
    card.draw(Ground::Black, std::slice::from_ref(&half))
        .is(5, 5, [128, 128, 128, 255]);
    card.draw(Ground::Black, &[flat(RED), half])
        .is(5, 5, [255, 128, 128, 255]);
}

#[test]
fn pictures_are_added_and_screened() {
    let card = card();
    let card = card.as_ref().unwrap();
    let grey = |of: u8| [of, of, of, 255];
    for (blend, under, over, sum) in [
        (Blend::Add, 100, 100, 200),
        (Blend::Add, 200, 200, 255),
        (Blend::Screen, 128, 128, 192),
        (Blend::Screen, 255, 90, 255),
        (Blend::Over, 200, 90, 90),
    ] {
        let over = Layer {
            blend,
            ..flat(grey(over))
        };
        card.draw(Ground::Black, &[flat(grey(under)), over])
            .is(5, 5, grey(sum));
    }
}

#[test]
fn a_straight_picture_looks_like_a_multiplied_one() {
    let card = card();
    let card = card.as_ref().unwrap();
    let straight = card.picture([4, 4], Form::Straight, |_, _| [200, 100, 50, 128]);
    let multiplied = card.picture([4, 4], Form::Multiplied, |_, _| [100, 50, 25, 128]);
    for picture in [straight, multiplied] {
        let seen = card.draw(Ground::Black, &[flat(BLUE), layer(picture, ALL)]);
        seen.is(20, 20, [100, 50, 152, 255]);
    }
    // What it covers has no meaning in an opaque one.
    let opaque = card.picture([4, 4], Form::Opaque, |_, _| [200, 100, 50, 0]);
    card.draw(Ground::Black, &[layer(opaque, ALL)])
        .is(20, 20, [200, 100, 50, 255]);
}

/// The colour of a point that covers nothing is anything, often a wild one.
#[test]
fn the_colour_of_what_covers_nothing_is_never_seen() {
    let card = card();
    let card = card.as_ref().unwrap();
    let edge = |x, _| if x == 0 { WHITE } else { [0, 255, 0, 0] };
    let picture = card.picture([2, 1], Form::Straight, edge);
    let seen = card.draw(Ground::Black, &[layer(picture, ALL)]);
    let mut between = 0;
    for x in 0..64 {
        let [r, g, b, _] = seen.at(x, 9);
        assert!(r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1, "{x}: {r} {g} {b}");
        between += u32::from((20..235).contains(&r));
    }
    assert!(between > 10, "it goes over slowly");
}

/// What was drawn here can have more light than it covers. Others have a colour there that means nothing.
#[test]
fn light_beyond_the_cover_is_added() {
    let card = card();
    let card = card.as_ref().unwrap();
    let green = Look {
        hue: 120.0,
        ..Default::default()
    };
    let below = || layer(colour([100, 100, 100, 255]), ALL);
    for (point, form, look, wanted) in [
        (
            [100, 50, 0, 50],
            Form::Drawn,
            Look::default(),
            [180, 130, 80],
        ),
        (
            [100, 0, 0, 1],
            Form::Drawn,
            Look::default(),
            [200, 100, 100],
        ),
        (
            [200, 0, 0, 1],
            Form::Drawn,
            Look::default(),
            [255, 100, 100],
        ),
        ([100, 0, 0, 1], Form::Drawn, green, [100, 200, 100]),
        ([100, 0, 0, 0], Form::Drawn, green, [100, 100, 100]),
        (
            [100, 50, 0, 50],
            Form::Multiplied,
            Look::default(),
            [130, 130, 80],
        ),
        ([100, 0, 0, 1], Form::Multiplied, green, [100, 100, 100]),
    ] {
        let picture = card.picture([2, 2], form, |_, _| point);
        let own = Layer {
            look,
            ..layer(picture, ALL)
        };
        let wanted = [wanted[0], wanted[1], wanted[2], 255];
        card.draw(Ground::Black, &[below(), own.clone()])
            .is(20, 10, wanted);
        // In two steps it is the same.
        let alone = card.draw(Ground::Nothing, &[own]);
        let alone = card.picture(CANVAS, Form::Drawn, |x, y| alone.at(x, y));
        card.draw(Ground::Black, &[below(), layer(alone, ALL)])
            .is(20, 10, wanted);
    }
}

#[test]
fn what_is_outside_the_canvas_is_cut_off() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (at, seen) in [
        (place(-8.0, 4.0, 16.0, 8.0), [0, 4, 8, 12]),
        (place(56.0, 4.0, 16.0, 8.0), [56, 4, 64, 12]),
        (place(8.0, -4.0, 16.0, 8.0), [8, 0, 24, 4]),
        (place(8.0, 28.0, 16.0, 8.0), [8, 28, 24, 32]),
        (place(-900.0, -900.0, 4000.0, 4000.0), [0, 0, 64, 32]),
    ] {
        card.draw(Ground::Black, &[layer(colour(RED), at)])
            .is_only(seen, RED);
    }
}

#[test]
fn what_cannot_be_seen_is_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    for at in [
        place(8.0, 4.0, 0.0, 8.0),
        place(8.0, 4.0, 8.0, -8.0),
        place(70.0, 4.0, 8.0, 8.0),
        place(-20.0, 4.0, 8.0, 8.0),
        place(f32::NAN, 4.0, 8.0, 8.0),
        place(8.0, 4.0, f32::INFINITY, 8.0),
    ] {
        card.draw(Ground::Black, &[layer(colour(RED), at)])
            .is_only([0; 4], RED);
    }
    let none = Layer {
        share: Share::of(0, 9),
        ..flat(RED)
    };
    card.draw(Ground::Black, &[none]).is_only([0; 4], RED);
}

/// Four fields: red, green, blue, white.
fn fields(x: u32, y: u32) -> [u8; 4] {
    match (x < 16, y < 16) {
        (true, true) => RED,
        (false, true) => GREEN,
        (true, false) => BLUE,
        (false, false) => WHITE,
    }
}

#[test]
fn a_cut_shows_its_part_and_nothing_beside_it() {
    let card = card();
    let card = card.as_ref().unwrap();
    let picture = card.picture([32, 32], Form::Opaque, fields);
    for (left, top, colour) in [
        (0.0, 0.0, RED),
        (0.5, 0.0, GREEN),
        (0.0, 0.5, BLUE),
        (0.5, 0.5, WHITE),
    ] {
        let cut = Cut {
            left,
            top,
            right: left + 0.5,
            bottom: top + 0.5,
        };
        let one = Layer {
            cut,
            ..layer(picture.clone(), place(8.0, 0.0, 48.0, 30.0))
        };
        card.draw(Ground::Black, &[one])
            .is_only([8, 0, 56, 30], colour);
    }
    let none = Layer {
        cut: Cut {
            left: 0.5,
            top: 0.0,
            right: 0.5,
            bottom: 1.0,
        },
        ..layer(picture, ALL)
    };
    card.draw(Ground::Black, &[none]).is_only([0; 4], RED);
}

/// A film of 24 x 20 points is stored as 32 x 32.
#[test]
fn what_is_stored_beside_the_picture_is_never_seen() {
    let card = card();
    let card = card.as_ref().unwrap();
    let point = |x, y| if x < 24 && y < 20 { RED } else { GREEN };
    let picture = card.stored([32, 32], [24, 20], Form::Opaque, point);
    for at in [ALL, place(3.0, 2.0, 12.0, 10.0), place(3.0, 2.0, 5.0, 3.0)] {
        for blur in [0.0, 3.0] {
            let look = Look {
                blur,
                ..Default::default()
            };
            let seen = card.draw(
                Ground::Black,
                &[Layer {
                    look,
                    ..layer(picture.clone(), at)
                }],
            );
            assert!(
                seen.0.iter().all(|[_, green, ..]| *green <= 1),
                "{at:?} {blur}"
            );
        }
    }
}

#[test]
fn a_turn_goes_with_the_clock_around_the_middle() {
    let card = card();
    let card = card.as_ref().unwrap();
    let halves = card.picture(
        [16, 16],
        Form::Opaque,
        |x, _| if x < 8 { RED } else { BLUE },
    );
    let at = |turn| Place {
        turn,
        ..place(24.0, 8.0, 16.0, 16.0)
    };
    let seen = card.draw(Ground::Black, &[layer(halves.clone(), at(90.0))]);
    seen.is(32, 9, RED);
    seen.is(32, 22, BLUE);
    seen.is(23, 9, BLACK);
    // By an eighth it stands on a corner: the middle is the same, the corners of its place are free.
    let seen = card.draw(Ground::Black, &[layer(halves, at(45.0))]);
    seen.is(25, 9, BLACK);
    seen.is(38, 22, BLACK);
    assert_ne!(seen.at(32, 6), BLACK);
    // The edge is smooth.
    let smooth = seen
        .0
        .iter()
        .filter(|[r, _, b, _]| (20..235).contains(&(*r).max(*b)));
    assert!(smooth.count() > 10);
}

#[test]
fn a_look_changes_the_colours() {
    let card = card();
    let card = card.as_ref().unwrap();
    let grey = [153, 153, 153, 255];
    for (of, look, wanted) in [
        (
            [200, 100, 50, 255],
            Look {
                brightness: 0.5,
                ..Default::default()
            },
            [100, 50, 25, 255],
        ),
        // 0.6 is 0.1 above the middle, and then 0.2.
        (
            grey,
            Look {
                contrast: 2.0,
                ..Default::default()
            },
            [179, 179, 179, 255],
        ),
        (
            grey,
            Look {
                contrast: 0.0,
                ..Default::default()
            },
            [128, 128, 128, 255],
        ),
        // Red is 0.3 of the light.
        (
            RED,
            Look {
                saturation: 0.0,
                ..Default::default()
            },
            [76, 76, 76, 255],
        ),
        (
            RED,
            Look {
                saturation: 0.5,
                ..Default::default()
            },
            [166, 38, 38, 255],
        ),
        (
            grey,
            Look {
                tint: Some([1.0, 0.5, 0.0]),
                ..Default::default()
            },
            [153, 77, 0, 255],
        ),
        // Of its own light: 0.36 of red, 0.4 of green and 0.24 of blue. More than white is white.
        (
            [255, 0, 0, 255],
            Look {
                tint: Some([2.0, 1.0, 4.0]),
                ..Default::default()
            },
            [184, 92, 255, 255],
        ),
        (
            [0, 255, 0, 255],
            Look {
                tint: Some([1.0, 0.0, 0.0]),
                ..Default::default()
            },
            [102, 0, 0, 255],
        ),
        (
            BLUE,
            Look {
                tint: Some([1.0, 0.0, 0.0]),
                ..Default::default()
            },
            [61, 0, 0, 255],
        ),
    ] {
        card.draw(Ground::Black, &[looks(of, look)])
            .is(5, 5, wanted);
    }
    // Of a picture that covers a half the colour is changed, not what it covers.
    let half = card.picture([4, 4], Form::Multiplied, |_, _| [100, 50, 25, 128]);
    let look = Look {
        brightness: 0.5,
        ..Default::default()
    };
    let seen = card.draw(
        Ground::Black,
        &[
            flat(BLUE),
            Layer {
                look,
                ..layer(half, ALL)
            },
        ],
    );
    seen.is(5, 5, [50, 25, 127 + 13, 255]);
}

#[test]
fn soft_edges_go_to_nothing() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        soft: [8.0, 0.0, 16.0, 4.0],
        ..Default::default()
    };
    let seen = card.draw(Ground::Black, &[looks(WHITE, look)]);
    // The middle of the first point is a half of an eighth inside.
    seen.is(0, 5, [16, 16, 16, 255]);
    seen.is(4, 5, [143, 143, 143, 255]);
    seen.is(8, 0, WHITE);
    seen.is(63, 5, [8, 8, 8, 255]);
    seen.is(30, 31, [32, 32, 32, 255]);
    seen.is(30, 27, WHITE);
}

#[test]
fn a_vignette_darkens_from_the_middle_to_the_sides() {
    let card = card();
    let card = card.as_ref().unwrap();
    let vignette = Some(Vignette {
        rim: Rim::Oval { from: 0.5, to: 1.0 },
        at: Cut::default(),
        share: 0.5,
        clears: false,
    });
    let look = Look {
        vignette,
        ..Default::default()
    };
    let seen = card.draw(Ground::Black, &[looks(WHITE, look)]);
    seen.is(32, 16, WHITE);
    // A quarter of the width from the middle is a half of the way to the side.
    seen.is(47, 16, WHITE);
    seen.is(0, 0, [128, 128, 128, 255]);
    let [side, ..] = seen.at(56, 16);
    assert!((150..245).contains(&side), "{side} lies between");
}

/// More than all of it cannot be taken away: what is darker than black would become light.
#[test]
fn a_vignette_of_more_than_all_is_black() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        contrast: 2.0,
        vignette: Some(Vignette {
            rim: Rim::Oval {
                from: -2.0,
                to: -1.0,
            },
            at: Cut::default(),
            share: 2.0,
            clears: false,
        }),
        ..Default::default()
    };
    for of in [[26, 26, 26, 255], WHITE] {
        (card.draw(Ground::Black, &[looks(of, look)])).is(20, 10, BLACK);
    }
}

#[test]
fn a_blur_goes_as_far_as_it_says() {
    let card = card();
    let card = card.as_ref().unwrap();
    let halves = card.picture(
        [64, 32],
        Form::Opaque,
        |x, _| if x < 32 { BLACK } else { WHITE },
    );
    for blur in [4.0, 8.0, 20.0] {
        let look = Look {
            blur,
            ..Default::default()
        };
        let seen = card.draw(
            Ground::Black,
            &[Layer {
                look,
                ..layer(halves.clone(), ALL)
            }],
        );
        let row: Vec<u8> = (0..64).map(|x| seen.at(x, 16)[0]).collect();
        assert!(row.is_sorted(), "{blur}: {row:?}");
        let [before, after] = [row[31], row[32]].map(i32::from);
        assert!(
            (before + after - 255).abs() <= 3,
            "{blur}: {before} {after}"
        );
        assert!(row[32 - blur as usize / 2] > 8, "{blur}: {row:?}");
        // At most a point of the smaller picture further than it says.
        let far = (blur * 1.25) as usize + 1;
        assert!(
            row[32 - far] <= 1 && row[31 + far] >= 254,
            "{blur}: {row:?}"
        );
        // The edges of the layer stay where they are, and as bright.
        seen.is(63, 0, WHITE);
        seen.is(63, 31, WHITE);
    }
}

/// A texture of its own size would be larger than any card takes.
#[test]
fn a_layer_much_larger_than_the_canvas_is_blurred_too() {
    let card = card();
    let card = card.as_ref().unwrap();
    let halves = card.picture(
        [64, 32],
        Form::Opaque,
        |x, _| if x < 32 { BLACK } else { WHITE },
    );
    let look = Look {
        blur: 16.0,
        ..Default::default()
    };
    let at = place(-39968.0, -4984.0, 80000.0, 10000.0);
    let seen = card.draw(
        Ground::Black,
        &[Layer {
            look,
            ..layer(halves, at)
        }],
    );
    let [before, after] = [0, 63].map(|x| seen.at(x, 16)[0]);
    assert!(before < 128 && after > 128, "{before} {after}");
}

#[test]
fn a_picture_can_be_sharp_and_blurred_at_once() {
    let card = card();
    let card = card.as_ref().unwrap();
    let stripes = card.picture([32, 32], Form::Opaque, |x, _| {
        if x % 8 < 4 { BLACK } else { WHITE }
    });
    let look = Look {
        blur: 8.0,
        ..Default::default()
    };
    let blurred = |left| Layer {
        look,
        ..layer(stripes.clone(), place(left, 0.0, 16.0, 32.0))
    };
    let sharp = layer(stripes.clone(), place(16.0, 0.0, 32.0, 32.0));
    let seen = card.draw(Ground::Black, &[blurred(0.0), sharp, blurred(48.0)]);
    for x in 16..48 {
        seen.is(x, 9, if (x - 16) % 8 < 4 { BLACK } else { WHITE });
    }
    for x in (4..12).chain(52..60) {
        let [grey, ..] = seen.at(x, 9);
        assert!((100..156).contains(&grey), "{x}: {grey}");
    }
}

#[test]
fn a_shadow_lies_under_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let ground = flat([200, 200, 200, 255]);
    let with = |blur, share| {
        let shadow = Shadow {
            right: 4.0,
            down: 4.0,
            blur,
            colour: [0.0; 3],
            share,
        };
        let look = Look {
            shadow: Some(shadow),
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour(RED), place(16.0, 8.0, 16.0, 8.0))
        };
        card.draw(Ground::Black, &[ground.clone(), one])
    };
    let seen = with(0.0, Share::WHOLE);
    seen.is(16, 8, RED);
    seen.is(31, 15, RED);
    seen.is(35, 19, BLACK);
    seen.is(20, 19, BLACK);
    seen.is(19, 19, [200, 200, 200, 255]);
    seen.is(36, 19, [200, 200, 200, 255]);
    seen.is(15, 9, [200, 200, 200, 255]);
    with(0.0, Share::of(1, 2)).is(35, 19, [100, 100, 100, 255]);
    // Blurred, it goes over the edge: half of it is there where the edge was.
    let seen = with(4.0, Share::WHOLE);
    seen.is(20, 10, RED);
    let [inside, outside] = [35, 36].map(|x| i32::from(seen.at(x, 15)[0]));
    assert!(
        inside < outside && (inside + outside - 200).abs() < 30,
        "{inside} {outside}"
    );
    seen.is(43, 15, [200, 200, 200, 255]);
}

#[test]
fn a_blurred_layer_gets_its_colours_and_its_share_once() {
    let card = card();
    let card = card.as_ref().unwrap();
    let grey = card.picture([4, 4], Form::Opaque, |_, _| [200, 200, 200, 255]);
    let look = Look {
        blur: 4.0,
        brightness: 0.5,
        ..Default::default()
    };
    let one = Layer {
        look,
        share: Share::of(1, 2),
        ..layer(grey, ALL)
    };
    (card.draw(Ground::Black, &[one])).is(32, 16, [50, 50, 50, 255]);
}

#[test]
fn a_blurred_layer_is_turned_once() {
    let card = card();
    let card = card.as_ref().unwrap();
    let red = card.picture([4, 4], Form::Opaque, |_, _| RED);
    let look = Look {
        blur: 2.0,
        ..Default::default()
    };
    // From 20 to 44 across and 12 to 20 down, and then upright.
    let upright = Place {
        turn: 90.0,
        ..place(20.0, 12.0, 24.0, 8.0)
    };
    let one = Layer {
        look,
        ..layer(red, upright)
    };
    let seen = card.draw(Ground::Black, &[one]);
    for (x, y) in [(32, 6), (32, 25), (29, 16), (34, 16)] {
        seen.is(x, y, RED);
    }
    for (x, y) in [(24, 16), (40, 16), (32, 1), (32, 30)] {
        seen.is(x, y, BLACK);
    }
}

fn shadow(blur: f32, colour: [f32; 3]) -> Option<Shadow> {
    Some(Shadow {
        right: 0.0,
        down: 0.0,
        blur,
        colour,
        share: Share::WHOLE,
    })
}

#[test]
fn a_shadow_goes_as_far_on_every_side() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        shadow: shadow(6.0, [1.0; 3]),
        ..Default::default()
    };
    let one = Layer {
        look,
        ..layer(colour(RED), place(24.0, 8.0, 16.0, 16.0))
    };
    let seen = card.draw(Ground::Black, &[one]);
    for far in 1..=6 {
        let sides = [
            (24 - far, 16),
            (39 + far, 16),
            (32, 8 - far),
            (32, 23 + far),
        ];
        let [left, right, top, bottom] = sides.map(|(x, y)| seen.at(x, y)[1]);
        let said = format!("{far}: {left} {right} {top} {bottom}");
        assert!(left.abs_diff(right) <= 2, "{said}");
        assert!(top.abs_diff(bottom) <= 2, "{said}");
        assert!(left.abs_diff(top) <= 2, "{said}");
        assert!(far > 1 || left > 60, "{said}");
    }
}

/// A plain square that stands on its head looks the same, and so does its shadow. Of a turned one all is
/// made, of a straight one what the canvas shows.
#[test]
fn the_shadow_of_a_turned_layer_lies_where_that_of_a_straight_one_does() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |turn| {
        let fall = |one| Shadow {
            right: 5.0,
            down: -3.0,
            ..one
        };
        let look = Look {
            shadow: shadow(6.0, [1.0; 3]).map(fall),
            ..Default::default()
        };
        let place = Place {
            turn,
            ..place(20.0, 10.0, 16.0, 14.0)
        };
        let one = Layer {
            look,
            ..layer(colour(RED), place)
        };
        card.draw(Ground::Black, &[one])
    };
    let (straight, turned) = (with(0.0), with(180.0));
    for y in 0..CANVAS[1] {
        for x in 0..CANVAS[0] {
            turned.is(x, y, straight.at(x, y));
        }
    }
    // To the right of it, where only the shadow is.
    assert!(straight.at(38, 14)[1] > 100);
}

/// Of a shadow that is much larger than the canvas only a part is made. What is seen of it is the same.
#[test]
fn a_shadow_that_goes_over_the_canvas_is_as_soft_as_a_small_one() {
    let card = card();
    let card = card.as_ref().unwrap();
    let with = |place| {
        let look = Look {
            shadow: shadow(6.0, [1.0; 3]).map(|one| Shadow { right: 3.0, ..one }),
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour(RED), place)
        };
        card.draw(Ground::Black, &[one])
    };
    // Both end at the same point, and begin where nothing of their beginning reaches the canvas.
    let small = with(place(-20.0, -20.0, 50.0, 36.0));
    let large = with(place(-900.5, -700.5, 930.5, 716.5));
    for y in 0..CANVAS[1] {
        for x in 0..CANVAS[0] {
            large.is(x, y, small.at(x, y));
        }
    }
    let edge = large.at(33, 8)[1];
    assert!((90..165).contains(&edge), "{edge}");
}

/// What is done to the colours of a layer is not done to its shadow.
#[test]
fn a_shadow_has_its_own_colour() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        brightness: 0.0,
        shadow: shadow(0.0, [1.0, 0.0, 0.0]).map(|one| Shadow { right: 8.0, ..one }),
        ..Default::default()
    };
    let one = Layer {
        look,
        ..layer(colour(GREEN), place(16.0, 8.0, 16.0, 16.0))
    };
    let seen = card.draw(Ground::Black, &[flat(BLUE), one]);
    seen.is(24, 16, BLACK);
    seen.is(36, 16, RED);
    seen.is(44, 16, BLUE);
}

/// The soft edge of a layer is in its shadow once: it lies as if it were a print of the layer.
#[test]
fn a_shadow_is_as_soft_as_its_layer() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        soft: [8.0, 0.0, 0.0, 0.0],
        vignette: Some(Vignette {
            rim: Rim::Oval { from: 0.0, to: 0.5 },
            at: Cut::default(),
            share: 1.0,
            clears: false,
        }),
        shadow: shadow(0.0, [1.0; 3]).map(|one| Shadow { right: 24.0, ..one }),
        ..Default::default()
    };
    // Of one that is turned, all the way round, the shadow is made in a picture that ends where it ends.
    for turn in [0.0, 360.0] {
        let place = Place {
            turn,
            ..place(8.0, 8.0, 16.0, 16.0)
        };
        let one = Layer {
            look,
            ..layer(colour(WHITE), place)
        };
        let seen = card.draw(Ground::Black, &[one]);
        // The middle of a point, of the 8 that the edge is wide.
        for (x, share) in [
            (32, 0.0625),
            (34, 0.3125),
            (36, 0.5625),
            (39, 0.9375),
            (47, 1.0),
        ] {
            let [red, ..] = seen.at(x, 16);
            let wanted = (share * 255.0_f32).round() as u8;
            assert!(red.abs_diff(wanted) <= 2, "{x}: {red} and not {wanted}");
        }
    }
}

#[test]
fn what_has_no_size_has_no_shadow() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        shadow: shadow(6.0, [1.0; 3]),
        ..Default::default()
    };
    for at in [
        place(32.0, 8.0, 0.0, 16.0),
        place(f32::NAN, 8.0, 16.0, 16.0),
        place(0.0, 8.0, f32::INFINITY, 16.0),
    ] {
        let one = Layer {
            look,
            ..layer(colour(RED), at)
        };
        (card.draw(Ground::Black, &[one])).is(32, 16, BLACK);
    }
}

#[test]
fn with_nothing_under_it_the_result_has_its_transparency() {
    let card = card();
    let card = card.as_ref().unwrap();
    let half = Layer {
        share: Share::of(1, 2),
        ..layer(colour(RED), place(0.0, 0.0, 32.0, 32.0))
    };
    let seen = card.draw(Ground::Nothing, &[half]);
    seen.is(5, 5, [128, 0, 0, 128]);
    seen.is(40, 5, [0; 4]);
}

/// Two pictures with transparency: laid over each other they would be seen through more than either.
#[test]
fn the_shares_of_a_fade_are_added() {
    let card = card();
    let card = card.as_ref().unwrap();
    let old = card.picture([4, 4], Form::Straight, |_, _| [255, 0, 0, 200]);
    let new = card.picture([4, 4], Form::Straight, |_, _| [0, 0, 255, 200]);
    let old = Layer {
        share: Share::of(3, 4),
        ..layer(old, ALL)
    };
    let new = Layer {
        share: Share::of(1, 4),
        blend: Blend::Add,
        ..layer(new, ALL)
    };
    card.draw(Ground::Nothing, &[old, new])
        .is(5, 5, [150, 0, 50, 200]);
}

/// A fade is drawn first and then laid over the rest, all in one work for the card.
#[test]
fn one_composer_draws_twice_in_one_work() {
    let card = card();
    let card = card.as_ref().unwrap();
    let mut composer = Composer::new(&card.device, CANVAS, OUT).unwrap();
    let usage = TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING;
    let between = card.texture(CANVAS, OUT, usage);
    let target = card.texture(
        CANVAS,
        OUT,
        TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
    );
    let [first, second] = [&between, &target].map(|t| t.create_view(&Default::default()));
    let mut encoder = card.device.create_command_encoder(&Default::default());
    let red = Layer {
        share: Share::of(1, 2),
        ..layer(colour(RED), place(0.0, 0.0, 32.0, 32.0))
    };
    composer.draw(&mut encoder, &first, Ground::Nothing, &[red]);
    let over = Picture::new(&between, CANVAS, Form::Multiplied).unwrap();
    composer.draw(
        &mut encoder,
        &second,
        Ground::Black,
        &[flat(BLUE), layer(over, ALL)],
    );
    let seen = card.read(encoder, &target);
    seen.is(5, 5, [128, 0, 127, 255]);
    seen.is(40, 5, BLUE);
}

/// Fine lines must not flicker when a large picture is shown small.
#[test]
fn stripes_of_one_point_become_an_even_grey() {
    let card = card();
    let card = card.as_ref().unwrap();
    for width in [128, 256, 512, 1024] {
        let stripes = card.picture([width, 32], Form::Opaque, |x, _| {
            if x.is_multiple_of(2) { BLACK } else { WHITE }
        });
        for moved in [0.0, 0.3, 0.5, 1.0] {
            let left = moved / width as f32;
            let cut = Cut {
                left,
                right: 1.0 - 4.0 / width as f32 + left,
                ..Default::default()
            };
            let seen = card.draw(
                Ground::Black,
                &[Layer {
                    cut,
                    ..layer(stripes.clone(), ALL)
                }],
            );
            for x in 1..63 {
                let [grey, ..] = seen.at(x, 9);
                assert!(
                    (108..148).contains(&grey),
                    "{width} points, {moved}: {grey} at {x}"
                );
            }
        }
    }
}

/// A format with "srgb" makes light of the numbers on the way.
#[test]
fn a_format_that_changes_the_numbers_is_refused() {
    let card = card();
    let card = card.as_ref().unwrap();
    let srgb = TextureFormat::Rgba8UnormSrgb;
    for format in [
        srgb,
        // Nobody can draw into these, or only with a feature that this card was not opened with.
        TextureFormat::R8Snorm,
        TextureFormat::Rgb9e5Ufloat,
        TextureFormat::Rg11b10Ufloat,
        TextureFormat::Bc1RgbaUnorm,
        TextureFormat::Rgba16Unorm,
        // And this cannot be mixed.
        TextureFormat::Rgba32Float,
    ] {
        let refused = Composer::new(&card.device, CANVAS, format).err();
        let as_wanted = matches!(refused, Some(LayerError::Format(f)) if f == format);
        assert!(as_wanted, "{format:?}: {refused:?}");
    }
    let new = |format, usage, size| {
        let texture = card.texture([8, 8], format, usage);
        Picture::new(&texture, size, Form::Opaque).err()
    };
    let bound = TextureUsages::TEXTURE_BINDING;
    assert!(matches!(
        new(srgb, bound, [8, 8]),
        Some(LayerError::Format(_))
    ));
    assert!(matches!(
        new(TextureFormat::R32Uint, bound, [8, 8]),
        Some(LayerError::Format(_))
    ));
    assert!(matches!(
        new(OUT, TextureUsages::COPY_DST, [8, 8]),
        Some(LayerError::Texture(_))
    ));
    for size in [[9, 8], [8, 9], [0, 8], [8, 0]] {
        assert!(
            matches!(new(OUT, bound, size), Some(LayerError::Texture(_))),
            "{size:?}"
        );
    }
    assert!(new(OUT, bound, [8, 8]).is_none());
}

#[test]
fn an_error_says_what_is_wrong() {
    let said = LayerError::Format(TextureFormat::Rgba8UnormSrgb).to_string();
    assert!(said.contains("Rgba8UnormSrgb"), "{said}");
    assert_eq!(LayerError::Texture("empty").to_string(), "empty");
}
