use anyhow::Result;
use serde::Deserialize;
use std::fs;
use std::path::Path;

#[derive(Debug, Deserialize)]
pub struct Config {
    /// Device hostname
    #[serde(default = "default_hostname")]
    pub hostname: String,

    /// NDI source name (appears as "NAME (hostname)" in NDI)
    #[serde(default = "default_ndi_name")]
    pub ndi_name: String,

    /// Video capture device path ("auto" for auto-detection)
    #[serde(default = "default_device")]
    pub device: String,

    /// NDI display configuration (optional)
    #[serde(default)]
    pub display: Option<DisplayConfig>,
    // camera-box issue 1566: the `[intercom]` section the cameras' config.toml still carry is
    // ignored (the in-program intercom left this crate; intercom-cambox.service reads its own).
}

#[derive(Debug, Deserialize, Clone)]
pub struct DisplayConfig {
    /// NDI source name to display (partial match)
    pub source: String,

    /// Framebuffer device (default: /dev/fb0)
    #[serde(default = "default_fb_device")]
    pub fb_device: String,
}

fn default_fb_device() -> String {
    "/dev/fb0".to_string()
}

impl Default for Config {
    fn default() -> Self {
        Self {
            hostname: default_hostname(),
            ndi_name: default_ndi_name(),
            device: default_device(),
            display: None,
        }
    }
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct NetworkConfig {
    /// "dhcp" or "static"
    pub mode: String,
    /// Static IP address with CIDR (e.g., "192.168.1.100/24")
    pub address: Option<String>,
    /// Gateway IP
    pub gateway: Option<String>,
    /// DNS server
    pub dns: Option<String>,
}

fn default_hostname() -> String {
    "camera-box".to_string()
}

fn default_ndi_name() -> String {
    "usb".to_string()
}

fn default_device() -> String {
    "auto".to_string()
}

impl Config {
    /// Load configuration from file, or return defaults if file doesn't exist
    pub fn load<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        if path.exists() {
            let content = fs::read_to_string(path)?;
            let config: Config = toml::from_str(&content)?;
            Ok(config)
        } else {
            Ok(Config::default())
        }
    }

    /// Get the video device path, resolving "auto" to first available device.
    ///
    /// #828: the "auto" arm here does a ONE-SHOT probe (bails when none present). `src/main.rs`'s
    /// startup no longer routes the auto case through this method — it calls
    /// `crate::no_device::wait_for_capture_device(find_capture_device_opt, ...)` so a device-less
    /// box slow-retries instead of bailing. This method is retained for the explicit-device path
    /// and for callers/tests that want the one-shot Result form; keep the "auto" branch in sync
    /// with `find_capture_device_opt` if that probe ever changes.
    pub fn device_path(&self) -> Result<String> {
        if self.device == "auto" {
            find_capture_device()
        } else {
            Ok(self.device.clone())
        }
    }
}

/// Find first available V4L2 capture device
fn find_capture_device() -> Result<String> {
    find_capture_device_opt().ok_or_else(|| anyhow::anyhow!("No video capture device found"))
}

/// Probe for the first available V4L2 capture device, returning `None` when none is present.
///
/// The `Option`-returning sibling of [`find_capture_device`] — used by the #828 no-device
/// slow-retry loop (`crate::no_device::wait_for_capture_device`), which must distinguish
/// "no device (yet) — retry" from an error to propagate. A device node that exists but whose
/// caps cannot be read is skipped (treated as "not a usable capture device"), not fatal.
pub fn find_capture_device_opt() -> Option<String> {
    use v4l::device::Device;

    for i in 0..10 {
        let path = format!("/dev/video{}", i);
        if let Ok(device) = Device::with_path(&path) {
            // Check if this device supports video capture
            if let Ok(caps) = device.query_caps() {
                if caps
                    .capabilities
                    .contains(v4l::capability::Flags::VIDEO_CAPTURE)
                {
                    tracing::info!("Auto-detected capture device: {}", path);
                    return Some(path);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_config_default_values() {
        let config = Config::default();
        assert_eq!(config.hostname, "camera-box");
        assert_eq!(config.ndi_name, "usb");
        assert_eq!(config.device, "auto");
        assert!(config.display.is_none());
    }

    #[test]
    fn test_config_load_nonexistent_returns_default() {
        let result = Config::load("/nonexistent/path/to/config.toml");
        assert!(result.is_ok());
        let config = result.unwrap();
        assert_eq!(config.hostname, "camera-box");
        assert_eq!(config.ndi_name, "usb");
    }

    #[test]
    fn test_config_load_valid_toml() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
hostname = "CAM1"
ndi_name = "camera"
device = "/dev/video0"

[display]
source = "STRIH-SNV"
fb_device = "/dev/fb1"

[intercom]
stream = "cam1"
target = "192.168.1.100"
sample_rate = 44100
channels = 1
sidetone_gain = 15.0
"#
        )
        .unwrap();

        let config = Config::load(file.path()).unwrap();
        assert_eq!(config.hostname, "CAM1");
        assert_eq!(config.ndi_name, "camera");
        assert_eq!(config.device, "/dev/video0");

        let display = config.display.unwrap();
        assert_eq!(display.source, "STRIH-SNV");
        assert_eq!(display.fb_device, "/dev/fb1");

        // the cameras' config.toml still carry an `[intercom]` section (cam2, 18.12.2026): it
        // loads, ignored, so the capture starts as before (camera-box issue 1566)
    }

    #[test]
    fn test_config_load_partial_toml_uses_defaults() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
hostname = "CAM2"
"#
        )
        .unwrap();

        let config = Config::load(file.path()).unwrap();
        assert_eq!(config.hostname, "CAM2");
        // These should be defaults
        assert_eq!(config.ndi_name, "usb");
        assert_eq!(config.device, "auto");
        assert!(config.display.is_none());
    }

    #[test]
    fn test_config_load_invalid_toml_error() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "this is not valid toml {{{{").unwrap();

        let result = Config::load(file.path());
        assert!(result.is_err());
    }

    #[test]
    fn test_device_path_explicit() {
        let config = Config {
            device: "/dev/video2".to_string(),
            ..Default::default()
        };
        let path = config.device_path().unwrap();
        assert_eq!(path, "/dev/video2");
    }

    #[test]
    fn test_display_config_defaults() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(
            file,
            r#"
[display]
source = "NDI Source"
"#
        )
        .unwrap();

        let config = Config::load(file.path()).unwrap();
        let display = config.display.unwrap();
        assert_eq!(display.source, "NDI Source");
        assert_eq!(display.fb_device, "/dev/fb0"); // Default
    }

    #[test]
    fn test_default_function_values() {
        assert_eq!(default_hostname(), "camera-box");
        assert_eq!(default_ndi_name(), "usb");
        assert_eq!(default_device(), "auto");
        assert_eq!(default_fb_device(), "/dev/fb0");
    }

    #[test]
    fn test_config_empty_file_uses_defaults() {
        let file = NamedTempFile::new().unwrap();
        // Empty file - should parse as empty TOML and use all defaults
        let config = Config::load(file.path()).unwrap();
        assert_eq!(config.hostname, "camera-box");
        assert_eq!(config.ndi_name, "usb");
        assert_eq!(config.device, "auto");
    }

    #[test]
    fn test_display_config_clone() {
        let display = DisplayConfig {
            source: "test".to_string(),
            fb_device: "/dev/fb0".to_string(),
        };
        let cloned = display.clone();
        assert_eq!(display.source, cloned.source);
        assert_eq!(display.fb_device, cloned.fb_device);
    }
}
