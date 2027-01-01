//! The names of the sources.

/// The full name of the source `name` on the computer of the source `own`, which is a full name
/// as well: `COMPUTER (NAME)`.
pub fn beside(own: &str, name: &str) -> String {
    let computer = own.split_once(" (").map_or(own, |(computer, _)| computer);
    format!("{computer} ({name})")
}

/// The full name of the source `name` on this computer, as the others in the network see it.
pub fn in_the_network(name: &str) -> String {
    format!("{} ({name})", computer().to_uppercase())
}

/// The computer of the source with this full name, and what its program calls it.
fn parts(full: &str) -> Option<(&str, &str)> {
    let (computer, name) = full.split_once(" (")?;
    Some((computer, name.strip_suffix(')')?))
}

/// What the program calls the source with this full name, when it is on `computer`.
pub fn on<'a>(computer: &str, full: &'a str) -> Option<&'a str> {
    let (its, name) = parts(full)?;
    its.eq_ignore_ascii_case(computer).then_some(name)
}

/// Whether a source got the name that its program asked for.
pub fn is(full: &str, name: &str) -> bool {
    parts(full).is_some_and(|(_, got)| got == name)
}

/// This computer, as NDI calls it apart from capital letters.
pub fn computer() -> String {
    let name = match cfg!(windows) {
        true => std::env::var("COMPUTERNAME").ok(),
        false => std::fs::read_to_string("/proc/sys/kernel/hostname").ok(),
    };
    name.unwrap_or_default().trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_source_beside_another_one_is_on_the_same_computer() {
        let own = "SONGS (WALL TXT)";
        assert_eq!(beside(own, "Arena - TXT"), "SONGS (Arena - TXT)");
        assert_eq!(beside("SONGS (A (B))", "C (D)"), "SONGS (C (D))");
        assert_eq!(beside("SONGS", "TXT"), "SONGS (TXT)");
    }

    #[test]
    fn a_source_of_another_computer_is_not_ours() {
        assert_eq!(on("songs", "SONGS (Arena - TXT)"), Some("Arena - TXT"));
        assert_eq!(on("SONGS", "SONGS (A (B))"), Some("A (B)"));
        for other in ["BRIDGE (TXT)", "SONGS2 (TXT)", "SONGS", "SONGS (TXT"] {
            assert_eq!(on("SONGS", other), None, "{other}");
        }
        assert!(is("SONGS (A (B))", "A (B)"));
        for other in ["SONGS (A 2)", "SONGS (a)", "A"] {
            assert!(!is(other, "A"), "{other}");
        }
        let own = computer();
        // Windows has a short one and a whole one.
        let told = std::process::Command::new("hostname").output().unwrap();
        let told = String::from_utf8(told.stdout).unwrap().to_lowercase();
        assert!(
            !own.is_empty() && told.starts_with(&own.to_lowercase()),
            "{own:?}, {told:?}"
        );
        let full = in_the_network("TXT");
        assert_eq!(on(&own, &full), Some("TXT"));
        assert_eq!(full, beside(&own.to_uppercase(), "TXT"));
    }
}
