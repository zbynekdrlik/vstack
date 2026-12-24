//! The config (vstack#51): its types and rules live in `vdisplay-config`, shared with the UI;
//! reading the file is the service's.

pub use vdisplay_config::*;

/// Read the config file at `path`; a missing file is the defaults (saved there on the first
/// `PUT /api/config`). With it comes what is wrong with the file although it is used.
pub fn load(path: &std::path::Path) -> Result<(Config, Option<String>), String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let read = Config::from_file(&text);
            let (config, left_out) = read.map_err(|e| format!("{}: {e}", path.display()))?;
            let wrong = (!left_out.is_empty()).then(|| {
                let (path, version) = (path.display(), env!("CARGO_PKG_VERSION"));
                let left_out = left_out.join(", ");
                format!("{path}: used without what vdisplay {version} does not know: {left_out}")
            });
            Ok((config, wrong))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            tracing::warn!("config {} missing: running on the defaults", path.display());
            Ok((Config::default(), None))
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
        assert_eq!(load(&missing), Ok((Config::default(), None)));
        std::fs::write(&missing, r#"{"version": 1, "audio": {"gain_db": 12}}"#).unwrap();
        // a v1 file is the screen of its connector (vstack#67)
        assert_eq!(
            load(&missing).unwrap().0.screens["auto"].audio.gain_db,
            12.0
        );
        std::fs::write(&missing, r#"{"version": 3}"#).unwrap();
        let err = load(&missing).unwrap_err();
        assert!(err.starts_with(&missing.display().to_string()), "{err}");
        assert!(err.contains("version 3"), "{err}");
        let err = load(dir.path()).unwrap_err();
        assert!(err.starts_with("reading "), "{err}");
    }

    /// vstack#159: after a step back to an older version the file still has the newer one's keys.
    #[test]
    fn a_file_from_a_newer_version_keeps_every_setting_that_is_known() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("vdisplay.json");
        let mut ours = Config::default();
        let mut screen = ScreenConfig::default();
        screen.video.ndi_source = Some("STRIH-SNV (program)".into());
        screen.audio.gain_db = 3.0;
        ours.screens.insert("HDMI-A-2".into(), screen);
        let mut newer: serde_json::Value = serde_json::from_str(&ours.to_json()).unwrap();
        newer["sleep"] = serde_json::json!({"at": "22:00"});
        newer["screens"]["HDMI-A-2"]["video"]["sharpness"] = 3.into();
        newer["screens"]["auto"]["zoom"] = 1.into();
        std::fs::write(&file, newer.to_string()).unwrap();
        let (config, wrong) = load(&file).unwrap();
        assert_eq!(config, ours);
        // the status says so until a config is saved
        let wrong = wrong.expect("it is told");
        assert!(wrong.starts_with(&file.display().to_string()), "{wrong}");
        let left_out = "screens.HDMI-A-2.video.sharpness, screens.auto.zoom, sleep";
        assert!(wrong.ends_with(left_out), "{wrong}");
    }
}
