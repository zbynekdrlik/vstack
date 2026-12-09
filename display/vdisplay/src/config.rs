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

/// The default config file and API address of the one-screen form.
pub const DEFAULT_CONFIG: &str = "/etc/vstack/vdisplay.json";
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8790";

/// One screen of the process (vstack#67): a whole vdisplay service with its own config file and
/// API address, its picture on its own HDMI output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenArg {
    pub config: std::path::PathBuf,
    pub listen: String,
}

/// The screens to run: each `--screen <config>=<listen>`, else the one of `--config`/`--listen`
/// (or their defaults). Both forms at once, a malformed `--screen`, or two screens on one config
/// file or one address are refused (two screens saving one file would overwrite each other).
pub fn screens(
    config: Option<std::path::PathBuf>,
    listen: Option<String>,
    screen: &[String],
) -> Result<Vec<ScreenArg>, String> {
    if screen.is_empty() {
        return Ok(vec![ScreenArg {
            config: config.unwrap_or_else(|| DEFAULT_CONFIG.into()),
            listen: listen.unwrap_or_else(|| DEFAULT_LISTEN.into()),
        }]);
    }
    if config.is_some() || listen.is_some() {
        return Err(
            "--screen names each screen's config and address: drop --config/--listen".into(),
        );
    }
    let mut out: Vec<ScreenArg> = Vec::new();
    for s in screen {
        // an address never holds '=', a path may
        let (c, l) = s
            .rsplit_once('=')
            .filter(|(c, l)| !c.is_empty() && !l.is_empty())
            .ok_or_else(|| format!("--screen {s:?}: want <config file>=<listen address>"))?;
        let next = ScreenArg {
            config: c.into(),
            listen: l.into(),
        };
        if let Some(o) = out.iter().find(|o| o.config == next.config) {
            return Err(format!(
                "two screens on one config file {}",
                o.config.display()
            ));
        }
        if let Some(o) = out.iter().find(|o| o.listen == next.listen) {
            return Err(format!("two screens on one address {}", o.listen));
        }
        out.push(next);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arg(c: &str, l: &str) -> ScreenArg {
        ScreenArg {
            config: c.into(),
            listen: l.into(),
        }
    }

    #[test]
    fn one_screen_by_default_and_one_per_screen_flag() {
        assert_eq!(
            screens(None, None, &[]),
            Ok(vec![arg(DEFAULT_CONFIG, DEFAULT_LISTEN)])
        );
        assert_eq!(
            screens(Some("/a.json".into()), Some("127.0.0.1:1".into()), &[]),
            Ok(vec![arg("/a.json", "127.0.0.1:1")])
        );
        assert_eq!(
            screens(Some("/a.json".into()), None, &[]),
            Ok(vec![arg("/a.json", DEFAULT_LISTEN)])
        );
        let three: Vec<String> = (1..=3)
            .map(|i| format!("/etc/vstack/vdisplay-{i}.json=0.0.0.0:879{i}"))
            .collect();
        assert_eq!(
            screens(None, None, &three),
            Ok((1..=3)
                .map(|i| arg(
                    &format!("/etc/vstack/vdisplay-{i}.json"),
                    &format!("0.0.0.0:879{i}")
                ))
                .collect())
        );
        // a path may hold '=', an address never does
        assert_eq!(
            screens(None, None, &["/x=y.json=[::]:8790".into()]),
            Ok(vec![arg("/x=y.json", "[::]:8790")])
        );
    }

    #[test]
    fn a_bad_or_clashing_screen_is_refused() {
        for bad in ["/a.json", "=0.0.0.0:1", "/a.json=", ""] {
            let e = screens(None, None, &[bad.into()]).unwrap_err();
            assert!(
                e.contains("want <config file>=<listen address>"),
                "{bad}: {e}"
            );
        }
        let e = screens(None, None, &["/a.json=:1".into(), "/a.json=:2".into()]).unwrap_err();
        assert_eq!(e, "two screens on one config file /a.json");
        let e = screens(None, None, &["/a.json=:1".into(), "/b.json=:1".into()]).unwrap_err();
        assert_eq!(e, "two screens on one address :1");
        for (c, l) in [
            (Some("/a.json".into()), None),
            (None, Some(":1".to_string())),
        ] {
            let e = screens(c, l, &["/b.json=:2".into()]).unwrap_err();
            assert!(e.contains("drop --config/--listen"), "{e}");
        }
    }

    #[test]
    fn a_missing_file_is_the_defaults_and_a_bad_one_names_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("vdisplay.json");
        assert_eq!(load(&missing), Ok(Config::default()));
        std::fs::write(&missing, r#"{"version": 1, "audio": {"gain_db": 12}}"#).unwrap();
        assert_eq!(load(&missing).unwrap().audio.gain_db, 12.0);
        std::fs::write(&missing, r#"{"version": 2}"#).unwrap();
        let err = load(&missing).unwrap_err();
        assert!(err.starts_with(&missing.display().to_string()), "{err}");
        assert!(err.contains("version 2"), "{err}");
        let err = load(dir.path()).unwrap_err();
        assert!(err.starts_with("reading "), "{err}");
    }
}
