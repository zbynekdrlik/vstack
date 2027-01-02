//! A vignette that takes away from what its layer covers.

use super::*;

fn clears(from: f32, to: f32, share: f32) -> Option<Vignette> {
    Some(Vignette {
        from,
        to,
        share,
        clears: true,
    })
}

#[test]
fn what_is_under_a_clear_vignette_is_seen() {
    let card = card();
    let card = card.as_ref().unwrap();
    let look = Look {
        vignette: clears(0.5, 1.0, 0.5),
        ..Default::default()
    };
    let one = looks([200, 100, 0, 255], look);
    let seen = card.draw(Ground::Black, &[flat(BLUE), one.clone()]);
    seen.is(32, 16, [200, 100, 0, 255]);
    seen.is(47, 16, [200, 100, 0, 255]);
    seen.is(0, 0, [100, 50, 128, 255]);
    // All four numbers are less.
    let seen = card.draw(Ground::Nothing, &[one]);
    seen.is(0, 0, [100, 50, 0, 128]);
    // Three quarters of the way to the side it is a half of the way from one number to the other.
    let [red, _, _, covers] = seen.at(56, 16);
    assert!((185..195).contains(&covers), "{covers}");
    assert!(red.abs_diff((u32::from(covers) * 200 / 255) as u8) <= 1);
    // More than all of it cannot be taken away.
    let look = Look {
        vignette: clears(-2.0, -1.0, 2.0),
        ..Default::default()
    };
    (card.draw(Ground::Black, &[flat(BLUE), looks(WHITE, look)])).is(20, 10, BLUE);
}

/// The light that a layer has of its own is taken away with it.
#[test]
fn a_clear_vignette_comes_after_the_light_and_before_the_scatter() {
    let card = card();
    let card = card.as_ref().unwrap();
    let bloom = Some(Bloom {
        from: 0.1,
        knee: 0.0,
        blur: 0.0,
        share: 1.0,
    });
    let scatter = Some(Scatter {
        across: 0.0,
        down: 0.0,
        grey: [0.0; 2],
        light: [1.0; 2],
        seed: 0,
    });
    let with = |bloom, scatter, vignette| {
        let look = Look {
            bloom,
            scatter,
            vignette,
            ..Default::default()
        };
        card.draw(Ground::Nothing, &[looks([102, 102, 102, 255], look)])
            .at(9, 9)
    };
    // It is the same everywhere: a half.
    let half = clears(-2.0, -1.0, 0.5);
    let [lit, _, _, all] = with(bloom, None, None);
    assert!(lit > 150 && all == 255, "{lit} {all}");
    let [left, _, _, covers] = with(bloom, None, half);
    assert!(left.abs_diff(lit / 2) <= 1 && covers.abs_diff(128) <= 1);
    // What covers a half covers a quarter after the scatter.
    let [left, _, _, covers] = with(None, scatter, half);
    assert!(
        left.abs_diff(26) <= 1 && covers.abs_diff(64) <= 1,
        "{left} {covers}"
    );
}

#[test]
fn a_shadow_has_the_shape_that_a_clear_vignette_leaves() {
    let card = card();
    let card = card.as_ref().unwrap();
    for (vignette, share) in [
        (clears(-2.0, -1.0, 0.75), 64),
        (
            clears(-2.0, -1.0, 0.75).map(|one| Vignette {
                clears: false,
                ..one
            }),
            255,
        ),
    ] {
        let look = Look {
            vignette,
            shadow: shadow(0.0, [1.0; 3]).map(|one| Shadow { right: 32.0, ..one }),
            ..Default::default()
        };
        let one = Layer {
            look,
            ..layer(colour(RED), place(8.0, 8.0, 16.0, 16.0))
        };
        (card.draw(Ground::Nothing, &[one])).is(48, 16, [share; 4]);
    }
}
