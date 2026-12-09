//! The config (vstack#51): its types and rules live in `vdisplay-config`, shared with the UI;
//! reading the file is the service's.

pub use vdisplay_config::*;

/// Read the config file at `path`; a missing file is the defaults (saved there on the first
/// `PUT /api/config`).
pub fn load(path: &std::path::Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Config::from_json(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("config {} missing: running on the defaults", path.display());
            Ok(Config::default())
        }
        Err(e) => Err(format!("reading {}: {e}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_the_defaults_and_a_bad_one_names_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("vdisplay.json");
        assert_eq!(load(&missing), Ok(Config::default()));
        std::fs::write(&missing, r#"{"version": 1, "audio": {"gain_db": 12}}"#).unwrap();
        // a v1 file is the screen of its connector (vstack#67)
        assert_eq!(load(&missing).unwrap().screens["auto"].audio.gain_db, 12.0);
        std::fs::write(&missing, r#"{"version": 3}"#).unwrap();
        let err = load(&missing).unwrap_err();
        assert!(err.starts_with(&missing.display().to_string()), "{err}");
        assert!(err.contains("version 3"), "{err}");
        let err = load(dir.path()).unwrap_err();
        assert!(err.starts_with("reading "), "{err}");
    }
}
