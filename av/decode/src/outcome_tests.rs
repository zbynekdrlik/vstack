use super::*;

const KEY: Decoded = Decoded {
    key: true,
    missing: false,
    broken: false,
};
const NEXT: Decoded = Decoded { key: false, ..KEY };
const AFTER_A_LOST_ONE: Decoded = Decoded {
    missing: true,
    ..NEXT
};
const BROKEN: Decoded = Decoded {
    broken: true,
    ..NEXT
};

/// One that has seen a key picture.
fn started() -> Watch {
    let mut watch = Watch::default();
    assert_eq!(watch.judge(Fed::Taken, &[KEY]), Outcome::Whole);
    watch
}

fn unreadable() -> Fed {
    Fed::Unreadable("why".into())
}

#[test]
fn a_whole_stream_is_whole() {
    let mut watch = started();
    for picture in [NEXT, NEXT, KEY, NEXT] {
        assert_eq!(watch.judge(Fed::Taken, &[picture]), Outcome::Whole);
        assert!(!watch.damaged);
    }
}

#[test]
fn damage_goes_on_until_the_next_key_picture() {
    for (fault, damage) in [
        (AFTER_A_LOST_ONE, Damage::Missing),
        (BROKEN, Damage::Broken),
        (
            Decoded {
                key: true,
                ..BROKEN
            },
            Damage::Broken,
        ),
    ] {
        let mut watch = started();
        let seen = watch.judge(Fed::Taken, &[fault]);
        assert_eq!(seen, Outcome::Damaged(damage));
        for _ in 0..3 {
            assert!(watch.damaged);
            let seen = watch.judge(Fed::Taken, &[NEXT]);
            assert_eq!(seen, Outcome::Damaged(Damage::Inherited));
        }
        // A unit without a picture changes nothing.
        assert_eq!(watch.judge(Fed::Taken, &[]), Outcome::NoPicture);
        assert!(watch.damaged);
        assert_eq!(watch.judge(Fed::Taken, &[KEY]), Outcome::Whole);
        assert_eq!(watch.judge(Fed::Taken, &[NEXT]), Outcome::Whole);
    }
}

#[test]
fn a_fault_of_its_own_is_said_before_an_inherited_one() {
    let mut watch = started();
    watch.judge(Fed::Taken, &[AFTER_A_LOST_ONE]);
    let seen = watch.judge(Fed::Taken, &[BROKEN]);
    assert_eq!(seen, Outcome::Damaged(Damage::Broken));
    let both = Decoded {
        missing: true,
        ..BROKEN
    };
    let seen = watch.judge(Fed::Taken, &[both]);
    assert_eq!(seen, Outcome::Damaged(Damage::Missing));
}

#[test]
fn nothing_is_damaged_before_the_first_key_picture() {
    let mut watch = Watch::default();
    for _ in 0..2 {
        assert_eq!(watch.judge(Fed::NeedsKey, &[]), Outcome::WaitsForKey);
        assert!(!watch.damaged);
    }
    assert_eq!(watch.judge(Fed::Taken, &[]), Outcome::NoPicture);
    assert_eq!(watch.judge(Fed::Taken, &[KEY]), Outcome::Whole);
}

#[test]
fn a_unit_that_cannot_be_read_damages_what_comes_after_it() {
    let mut watch = started();
    let seen = watch.judge(unreadable(), &[]);
    assert_eq!(seen, Outcome::Damaged(Damage::Unreadable("why".into())));
    let seen = watch.judge(Fed::Taken, &[NEXT]);
    assert_eq!(seen, Outcome::Damaged(Damage::Inherited));
    assert_eq!(watch.judge(Fed::Taken, &[KEY]), Outcome::Whole);

    // Once it runs, parameter sets that never came are a fault of the stream.
    let seen = watch.judge(Fed::NeedsKey, &[]);
    assert!(matches!(seen, Outcome::Damaged(Damage::Unreadable(_))));
    assert!(watch.damaged);
}

#[test]
fn the_first_fault_of_several_pictures_is_said() {
    let mut watch = started();
    let seen = watch.judge(Fed::Taken, &[NEXT, AFTER_A_LOST_ONE, NEXT]);
    assert_eq!(seen, Outcome::Damaged(Damage::Missing));
    assert!(watch.damaged);
    // The key picture at the end heals it, and still something was wrong.
    let seen = watch.judge(unreadable(), &[NEXT, KEY]);
    assert!(matches!(seen, Outcome::Damaged(Damage::Unreadable(_))));
    assert!(watch.damaged);
    // What the library still waits for does not count when pictures came.
    assert_eq!(watch.judge(Fed::NeedsKey, &[KEY]), Outcome::Whole);
}
