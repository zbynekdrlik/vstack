//! The rig-service contract v2 (vstack#75, dcontroller's docs/rig-service-contract.md §2-§3):
//! the machine the service runs on and its own on/off. Plain serde, no I/O: the service reads
//! the files, these decide what they say.

use serde::{Deserialize, Serialize};

/// The contract version the status declares.
pub const CONTRACT: u32 = 2;

/// Where mediabox writes the box's identity (camera-box#1602): `{name, venue, addresses}`.
pub const MACHINE_FILE: &str = "/etc/mediabox/machine.json";

/// The machine the service runs on (§2): its rig name (never derived here) and its IPv4
/// addresses on the rig's networks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    pub addresses: Vec<String>,
}

/// The identity file as mediabox writes it; `venue` and any other key are mediabox's.
#[derive(Deserialize)]
struct MachineFile {
    name: String,
    #[serde(default)]
    addresses: Vec<String>,
}

/// The machine from the identity file's text. A blank name is refused (dcontroller groups by
/// it). Each address must be IPv4; loopback, link-local and unspecified ones are left out (the
/// contract lists only the rig's networks), so is a repeat.
pub fn machine_from_json(text: &str) -> Result<Machine, String> {
    let f: MachineFile = serde_json::from_str(text).map_err(|e| format!("{MACHINE_FILE}: {e}"))?;
    let name = f.name.trim();
    if name.is_empty() {
        return Err(format!("{MACHINE_FILE}: name is blank"));
    }
    let mut addresses: Vec<String> = Vec::new();
    for a in &f.addresses {
        let ip: std::net::Ipv4Addr = a
            .trim()
            .parse()
            .map_err(|_| format!("{MACHINE_FILE}: address {a:?} is not IPv4"))?;
        let s = ip.to_string();
        if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || addresses.contains(&s) {
            continue;
        }
        addresses.push(s);
    }
    Ok(Machine {
        name: name.to_string(),
        addresses,
    })
}

/// The service's own function on or off (§3): off holds no output, no sound device and no NDI
/// receiver, and sends nothing; the API stays up.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PowerState {
    #[default]
    On,
    Off,
}

impl PowerState {
    pub fn name(self) -> &'static str {
        match self {
            PowerState::On => "on",
            PowerState::Off => "off",
        }
    }
}

/// The body of `PUT /api/state` and the saved state file: `{"state": "on"|"off"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateBody {
    pub state: PowerState,
}

/// A `PUT /api/state` body or the state file's text; the error names what is wrong.
pub fn state_from_json(text: &str) -> Result<PowerState, String> {
    serde_json::from_str::<StateBody>(text)
        .map(|b| b.state)
        .map_err(|e| format!("state: {e} (want {{\"state\": \"on\"|\"off\"}})"))
}

/// The state file's text for `state`.
pub fn state_json(state: PowerState) -> String {
    serde_json::to_string(&StateBody { state }).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_is_read_from_mediabox_file_and_cleaned_to_the_rig_addresses() {
        let m = machine_from_json(
            r#"{"name": " mediabox-besiedka-snv ", "venue": "snv",
                "addresses": ["10.77.7.27", "127.0.0.1", "169.254.3.4", "10.77.9.40",
                              "10.77.7.27", "0.0.0.0"]}"#,
        )
        .unwrap();
        assert_eq!(
            m,
            Machine {
                name: "mediabox-besiedka-snv".into(),
                addresses: vec!["10.77.7.27".into(), "10.77.9.40".into()],
            }
        );
        // no addresses key: none
        assert_eq!(
            machine_from_json(r#"{"name": "cam2"}"#).unwrap().addresses,
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_machine_file_without_a_name_or_with_a_bad_address_is_refused() {
        for (text, want) in [
            (r#"{"name": "  ", "addresses": []}"#, "name is blank"),
            (r#"{"addresses": []}"#, "missing field `name`"),
            (
                r#"{"name": "cam2", "addresses": ["fe80::1"]}"#,
                "\"fe80::1\" is not IPv4",
            ),
            ("not json", MACHINE_FILE),
        ] {
            let e = machine_from_json(text).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
            assert!(e.starts_with(MACHINE_FILE), "{e}");
        }
    }

    #[test]
    fn the_state_reads_on_or_off_only_and_round_trips() {
        assert_eq!(state_from_json(r#"{"state": "on"}"#), Ok(PowerState::On));
        assert_eq!(state_from_json(r#"{"state":"off"}"#), Ok(PowerState::Off));
        for bad in [
            r#"{"state": "standby"}"#,
            r#"{"state": "OFF"}"#,
            r#"{}"#,
            r#"{"state": "on", "why": "x"}"#,
            "",
        ] {
            let e = state_from_json(bad).unwrap_err();
            assert!(e.starts_with("state: "), "{bad}: {e}");
        }
        for s in [PowerState::On, PowerState::Off] {
            assert_eq!(state_from_json(&state_json(s)), Ok(s));
            assert!(state_json(s).contains(s.name()));
        }
        assert_eq!(state_json(PowerState::Off), r#"{"state":"off"}"#);
        assert_eq!(
            (PowerState::On.name(), PowerState::Off.name()),
            ("on", "off")
        );
        assert_eq!(PowerState::default(), PowerState::On);
    }
}
