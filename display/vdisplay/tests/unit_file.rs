//! The shipped systemd unit (vstack#51): checks a unit's sandbox needs, which no unit test of the
//! code can see.

const UNIT: &str = include_str!("../vdisplay.service");

fn values(key: &str) -> Vec<String> {
    UNIT.lines()
        .filter_map(|l| l.strip_prefix(&format!("{key}=")))
        .flat_map(|v| v.split_whitespace().map(str::to_string).collect::<Vec<_>>())
        .collect()
}

#[test]
fn the_unit_starts_after_getty_and_may_reach_the_console() {
    // getty's TTYReset=yes switches its VT back to text mode when it starts: vdisplay must come
    // after it, or the console it put in graphics mode shows text again (vstack#51).
    assert!(values("After").iter().any(|u| u == "getty@tty1.service"));
    assert!(values("Conflicts").is_empty(), "the tty1 login stays");
    // /dev/tty0 is opened read-write for KDSETMODE: no private /dev, /dev writable.
    assert!(values("PrivateDevices").is_empty());
    assert!(values("ReadWritePaths").iter().any(|p| p == "/dev"));
    // root (CAP_SYS_TTY_CONFIG for KDSETMODE on a VT it does not own): no User=, no TTYPath
    // (which would make the VT vdisplay's own and reset it on start)
    assert!(values("User").is_empty() && values("TTYPath").is_empty());
}

#[test]
fn the_unit_lets_the_service_save_its_config() {
    // ProtectSystem=strict makes /etc read-only: PUT /api/config saves to /etc/vstack, so that
    // directory must be listed writable.
    assert_eq!(values("ProtectSystem"), ["strict"]);
    assert!(
        values("ExecStart")
            .iter()
            .any(|a| a == "/etc/vstack/vdisplay.json"),
        "the unit's config lives in /etc/vstack"
    );
    assert!(
        values("ReadWritePaths").iter().any(|p| p == "/etc/vstack"),
        "{:?}",
        values("ReadWritePaths")
    );
}

#[test]
fn the_unit_gives_the_usage_log_its_state_directory() {
    // vstack#66: the log lives in /var/lib/vdisplay, which ProtectSystem=strict keeps writable
    // only as the unit's StateDirectory.
    assert_eq!(values("StateDirectory"), ["vdisplay"]);
    assert_eq!(
        std::path::Path::new(vdisplay::usage::DEFAULT_PATH).parent(),
        Some(std::path::Path::new("/var/lib/vdisplay"))
    );
}

#[test]
fn the_unit_reads_the_machines_ndi_config_from_etc_ndi() {
    // dstack#609 / dstack#155: one NDI config per machine (networks.discovery, so NDI never
    // uses the Dante network), written by the box's owner to /etc/ndi/ndi-config.v1.json.
    // ProtectHome=yes hides ~/.ndi, so the SDK must be pointed there.
    assert!(values("Environment")
        .iter()
        .any(|e| e == "NDI_CONFIG_DIR=/etc/ndi"));
}

#[test]
fn the_unit_names_the_one_library_and_where_it_lies() {
    // vstack#154: vdisplay has nothing but nstack for NDI. The folder is the service's own, which the
    // read-only root of a camera box leaves writable.
    let environment = values("Environment");
    let nstack = "NSTACK_DIR=/var/lib/vdisplay/nstack";
    assert!(environment.iter().any(|e| e == nstack), "{environment:?}");
    assert!(!UNIT.contains("NDI_RUNTIME_DIR"));
}
