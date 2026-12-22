use super::*;

fn why(name: &str) -> &'static str {
    match ShareName::new(name) {
        Err(ShareError::BadName { name: n, why }) => {
            assert_eq!(n, name);
            why
        }
        other => panic!("{name:?}: {other:?}"),
    }
}

#[test]
fn a_name_is_a_socket_under_the_base() {
    let n = ShareName::new("vswitcher/crew").expect("the ticket's name");
    assert_eq!(n.as_str(), "vswitcher/crew");
    assert_eq!(
        n.socket(),
        Path::new("/run/vstack/share/vswitcher/crew.sock")
    );
    let n = ShareName::under("/tmp/x", "a-z_09").expect("one part");
    assert_eq!(n.socket(), Path::new("/tmp/x/a-z_09.sock"));
}

#[test]
fn a_name_that_leaves_the_base_or_has_other_characters_is_refused() {
    for name in ["", "a/", "a//b"] {
        assert_eq!(why(name), "has an empty part", "{name:?}");
    }
    assert!(why("/vswitcher/crew").starts_with("is absolute"));
    for name in ["..", "../crew", "a/../b", "a/.."] {
        assert_eq!(why(name), "has a part \"..\"", "{name:?}");
    }
    for name in [
        ".",
        "a.b",
        "Crew",
        "a b",
        "a\0",
        "a\\b",
        "kamera\u{e1}",
        "a:b",
    ] {
        assert!(why(name).starts_with("has a character"), "{name:?}");
    }
}

/// The limit is the kernel's: the longest name allowed can be listened on.
#[test]
fn a_path_too_long_for_a_socket_is_refused() {
    let dir = tempfile::tempdir().expect("test directory");
    let room = 107 - dir.path().as_os_str().len() - "/.sock".len();
    let longest = ShareName::under(dir.path(), &"a".repeat(room)).expect("107 bytes");
    assert_eq!(longest.socket().as_os_str().len(), 107);
    crate::server::listen_on(longest.socket(), None).expect("the kernel takes it");
    match ShareName::under(dir.path(), &"a".repeat(room + 1)) {
        Err(ShareError::BadName { why, .. }) => assert!(why.contains("too long"), "{why}"),
        other => panic!("{other:?}"),
    }
}
