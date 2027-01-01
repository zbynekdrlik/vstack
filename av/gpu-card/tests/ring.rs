//! Pictures on their way back, as another program sees them: only what is public.

use gpu_card::{Card, Drawn, GpuError, RING, Ring, Still};

/// Draws the whole picture in one colour and sends it; `None` when the ring is full.
fn draw(card: &Card, ring: &Ring, colour: [u8; 4]) -> Option<Drawn> {
    let room = ring.room().unwrap()?;
    let [r, g, b, a] = colour.map(|channel| f64::from(channel) / 255.0);
    let mut encoder = card.device.create_command_encoder(&Default::default());
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &ring.view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a }),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    Some(ring.send(encoder, room).unwrap())
}

#[test]
fn a_picture_of_any_size_comes_back_as_it_was_drawn() {
    let colour = [255, 102, 0, 51];
    for [width, height] in [[1, 1], [64, 36], [2580, 360]] {
        let card = Card::open().unwrap();
        let ring = Ring::new(&card, width, height);
        let picture = draw(&card, &ring, colour).unwrap().wait().unwrap();
        assert_eq!((picture.width, picture.height), (width, height));
        assert!(picture.stride() >= width as usize * 4);
        assert_eq!(picture.rgba().len(), picture.stride() * height as usize);
        assert!(!picture.solid);
        drop(picture);
        let still = Still::try_from(draw(&card, &ring, colour).unwrap()).unwrap();
        assert_eq!((still.width, still.height), (width, height));
        let points = colour.repeat((width * height) as usize);
        assert!(still.rgba == points, "{width} x {height}");
    }
}

#[test]
fn a_full_ring_refuses_instead_of_waiting_and_gets_its_buffers_back() {
    let card = Card::open().unwrap();
    let ring = Ring::new(&card, 16, 9).solid();
    let colour = |n: usize| [n as u8, 0, 0, 255];
    let drawn: Vec<Drawn> = (0..RING)
        .map(|n| draw(&card, &ring, colour(n)).expect("a free buffer"))
        .collect();
    assert!(draw(&card, &ring, colour(9)).is_none(), "it is full");
    // Each picture is its own, also late and on another thread.
    std::thread::spawn(move || {
        for (n, drawn) in drawn.into_iter().enumerate().rev() {
            let picture = drawn.wait().unwrap();
            assert_eq!(picture.rgba()[..4], colour(n));
            assert!(picture.solid);
        }
    })
    .join()
    .unwrap();
    assert!(draw(&card, &ring, colour(0)).is_some());
}

#[test]
fn a_picture_of_a_card_that_was_lost_says_so() {
    let card = Card::open().unwrap();
    let ring = Ring::new(&card, 64, 36);
    let drawn = draw(&card, &ring, [255; 4]).unwrap();
    card.device.destroy();
    let Err(GpuError::Failed(why)) = drawn.wait() else {
        panic!("a picture came back, or nobody knows why it did not");
    };
    assert!(why.contains("lost"), "{why}");
}

#[test]
fn a_picture_the_card_cannot_make_is_an_error() {
    let card = Card::open().unwrap();
    let ring = Ring::new(&card, 100_000, 9);
    assert!(matches!(ring.check(), Err(GpuError::Failed(_))));
    assert!(matches!(ring.room(), Err(GpuError::Failed(_))));
}
