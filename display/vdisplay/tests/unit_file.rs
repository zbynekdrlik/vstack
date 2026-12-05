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
