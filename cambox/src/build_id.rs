//! issue 1593: the build identity of this binary.
//!
//! `CAMERA_BOX_BUILD` is stamped by `build.rs` (`g<10 hex>` = the commit, or `nogit`). The version
//! carries it as semver build metadata, so `camera-box --version` reads `camera-box X.Y.Z+g<commit>`:
//! two different builds never read the same, and a reader that wants the release stops at `+`.

/// The commit this binary was built from (`g<10 hex>`), or `nogit`.
pub const BUILD: &str = env!("CAMERA_BOX_BUILD");

/// `X.Y.Z+<build>`, the `--version` value.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("CAMERA_BOX_BUILD"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_release_plus_the_build_1593() {
        assert_eq!(VERSION, format!("{}+{}", env!("CARGO_PKG_VERSION"), BUILD));
        assert!(BUILD == "nogit" || (BUILD.len() == 11 && BUILD.starts_with('g')));
    }
}
