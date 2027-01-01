//! What the reader finds in a shared texture. They need no entry and no lock.

use super::help::{device, fill, finish, texture, texture_of};
use crate::win::reader::{Probe, Reader};
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIResource;
use windows::core::Interface;

/// A part of a picture, from its top left corner.
#[derive(Clone, Copy)]
struct Part {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

/// A shared texture of this size, a reader that has it open, and where the reader writes.
struct Shared {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    texture: ID3D11Texture2D,
    reader: Reader,
    to: ID3D11Texture2D,
}

impl Shared {
    fn new(width: u32, height: u32) -> Shared {
        Shared::of(width, height, DXGI_FORMAT_B8G8R8A8_UNORM)
    }

    fn of(width: u32, height: u32, format: DXGI_FORMAT) -> Shared {
        let (device, context) = device();
        let texture_ = texture_of(&device, width, height, true, format);
        let resource: IDXGIResource = texture_.cast().unwrap();
        let handle = unsafe { resource.GetSharedHandle().unwrap() }.0 as usize as u32;
        // The lock goes by the name, so tests that run at the same time may not have the same one.
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let (process, number) = (std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
        let name = format!("nobody sends as {process} {number}");
        let mut reader = Reader::new(&device, &name).unwrap();
        reader.open(handle).unwrap();
        assert_eq!(reader.handle(), Some(handle));
        let to = texture(&device, width, height, false);
        Shared {
            device,
            context,
            texture: texture_,
            reader,
            to,
        }
    }

    /// Asks until the card has finished its look.
    fn poll(&mut self) -> Probe {
        self.poll_then(|| ())
    }

    /// `copied`: what happens as soon as the reader has its copy. Until the card has made it, nobody may
    /// write: it knows the texture of the sender and the one that the reader has opened as two.
    fn poll_then(&mut self, copied: impl Fn()) -> Probe {
        for _ in 0..10_000 {
            let done = || {
                finish(&self.device, &self.context);
                copied();
                Ok(true)
            };
            match self.reader.poll(&self.context, 2, &self.to, done).unwrap() {
                Probe::Busy => std::thread::sleep(std::time::Duration::from_micros(100)),
                probe => return probe,
            }
        }
        panic!("the card does not finish its look");
    }

    /// Writes one value into a part of the shared texture.
    fn fill(&self, part: Part, value: u8) {
        self.write(part, [value; 4]);
    }

    fn write(&self, part: Part, point: [u8; 4]) {
        let points = point.repeat((part.width * part.height) as usize);
        let to = D3D11_BOX {
            left: part.x,
            top: part.y,
            front: 0,
            right: part.x + part.width,
            bottom: part.y + part.height,
            back: 1,
        };
        let (from, row) = (points.as_ptr().cast(), part.width * 4);
        unsafe {
            self.context
                .UpdateSubresource(&self.texture, 0, Some(&to), from, row, 0);
            self.context.Flush();
        }
    }
}

/// The blue value of every point.
fn pixels(
    dev: &ID3D11Device,
    ctx: &ID3D11DeviceContext,
    t: &ID3D11Texture2D,
    w: u32,
    h: u32,
) -> Vec<u8> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: w,
        Height: h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut stage = None;
    let mut m = D3D11_MAPPED_SUBRESOURCE::default();
    let mut out = vec![];
    unsafe {
        dev.CreateTexture2D(&desc, None, Some(&mut stage)).unwrap();
        let stage = stage.unwrap();
        ctx.CopyResource(&stage, t);
        ctx.Map(&stage, 0, D3D11_MAP_READ, 0, Some(&mut m)).unwrap();
        for y in 0..h {
            let row = (m.pData as *const u8).add((y * m.RowPitch) as usize);
            out.extend((0..w).map(|x| *row.add(x as usize * 4)));
        }
        ctx.Unmap(&stage, 0);
    }
    out
}

#[test]
fn a_picture_is_new_once() {
    let mut s = Shared::new(640, 360);
    for value in [10, 200] {
        fill(&s.context, &s.texture, 640, 360, value);
        assert_eq!(s.poll(), Probe::New, "{value}");
        assert_eq!(s.poll(), Probe::Same, "{value}");
    }
    let desc = s.reader.desc().unwrap();
    assert_eq!((desc.Width, desc.Height), (640, 360));
    assert_eq!(desc.Format, DXGI_FORMAT_B8G8R8A8_UNORM);
    s.reader.close();
    assert!(s.reader.handle().is_none() && s.reader.desc().is_none());
    assert_eq!(s.poll(), Probe::Same);
}

/// The next picture can be there while the card still looks at the last one (wall-bridge#63).
#[test]
fn a_picture_that_comes_during_a_look_is_neither_lost_nor_doubled() {
    let (w, h) = (640, 360);
    let mut s = Shared::new(w, h);
    fill(&s.context, &s.texture, w, h, 10);
    let (context, texture) = (s.context.clone(), s.texture.clone());
    let first = s.poll_then(|| fill(&context, &texture, w, h, 200));
    assert_eq!(first, Probe::New);
    let shown = |s: &Shared| pixels(&s.device, &s.context, &s.to, w, h);
    assert!(shown(&s).iter().all(|&v| v == 10));
    assert_eq!(s.poll(), Probe::New);
    assert!(shown(&s).iter().all(|&v| v == 200));
    assert_eq!(s.poll(), Probe::Same);
}

#[test]
fn a_copy_that_is_given_up_is_made_again() {
    let mut s = Shared::new(64, 64);
    fill(&s.context, &s.texture, 64, 64, 10);
    for _ in 0..3 {
        let probe = s.reader.poll(&s.context, 2, &s.to, || Ok(false)).unwrap();
        assert_eq!(probe, Probe::Busy);
    }
    assert_eq!(s.poll(), Probe::New);
}

#[test]
fn one_changed_point_anywhere_is_a_new_picture() {
    // No multiple of a shader group, and the size of the wall.
    one_changed_point(642, 361, 60);
    one_changed_point(7680, 1080, 12);
}

fn one_changed_point(w: u32, h: u32, all_over: u32) {
    let mut s = Shared::new(w, h);
    fill(&s.context, &s.texture, w, h, 100);
    assert_eq!(s.poll(), Probe::New);
    // In every corner, side by side, and all over the picture.
    let mut spots = vec![(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)];
    spots.extend((0..16).map(|i| (100 + i % 4, 60 + i / 4)));
    spots.extend((0..all_over).map(|i| (i * 997 % w, i * 61 % h)));
    for (x, y) in spots {
        // One step of brightness is enough, there and back.
        for value in [101, 100] {
            s.fill(point(x, y), value);
            assert_eq!(s.poll(), Probe::New, "({x},{y}) to {value}");
            assert_eq!(s.poll(), Probe::Same, "({x},{y}) at {value}");
        }
    }
}

fn point(x: u32, y: u32) -> Part {
    Part {
        x,
        y,
        width: 1,
        height: 1,
    }
}

/// A text whose transparency alone changes, and dark colours of a picture that is marked as sRGB.
#[test]
fn a_change_of_one_step_counts_in_every_number_and_format() {
    for format in [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB] {
        let mut s = Shared::of(64, 64, format);
        fill(&s.context, &s.texture, 64, 64, 0);
        assert_eq!(s.poll(), Probe::New);
        for number in 0..4 {
            for value in [1, 2, 0] {
                let mut changed = [0; 4];
                changed[number] = value;
                s.write(point(5, 7), changed);
                assert_eq!(s.poll(), Probe::New, "{format:?}: {changed:?}");
                assert_eq!(s.poll(), Probe::Same, "{format:?}: {changed:?}");
            }
        }
    }
}

/// The same points, two of them in each other's place.
#[test]
fn two_swapped_points_are_a_new_picture() {
    let mut s = Shared::new(640, 360);
    fill(&s.context, &s.texture, 640, 360, 100);
    // Neighbours, one thread and one group apart, and across the picture.
    for (a, b) in [
        ((0, 0), (1, 0)),
        ((3, 5), (11, 5)),
        ((20, 20), (84, 20)),
        ((20, 20), (20, 84)),
        ((0, 0), (639, 359)),
    ] {
        for (first, second) in [(10, 250), (250, 10)] {
            s.fill(point(a.0, a.1), first);
            s.fill(point(b.0, b.1), second);
            assert_eq!(s.poll(), Probe::New, "{a:?} {b:?} {first}");
            assert_eq!(s.poll(), Probe::Same, "{a:?} {b:?} {first}");
        }
    }
}

/// The same colours in the same amount at every step: only the place tells.
#[test]
fn a_shape_that_only_moves_is_a_new_picture() {
    let mut s = Shared::new(640, 360);
    for x in 0..40 {
        fill(&s.context, &s.texture, 640, 360, 0);
        let shape = Part {
            x: 300 + x,
            y: 200,
            width: 16,
            height: 16,
        };
        s.fill(shape, 255);
        assert_eq!(s.poll(), Probe::New, "step {x}");
    }
}
