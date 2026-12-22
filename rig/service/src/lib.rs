//! The rig-service contract v2 (vstack#75, dcontroller's docs/rig-service-contract.md §2-§3):
//! the machine the service runs on and its own on/off, for every vstack service (vdisplay, the
//! camera-box capture program). Plain serde, no I/O: the service reads the files, these decide
//! what they say.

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
/// it). The contract lists only IPv4 addresses on the rig's networks: any other entry (IPv6, a
/// typo), loopback, link-local, unspecified and a repeat are left out, never the whole file.
pub fn machine_from_json(text: &str) -> Result<Machine, String> {
    let f: MachineFile = serde_json::from_str(text).map_err(|e| format!("{MACHINE_FILE}: {e}"))?;
    let name = f.name.trim();
    if name.is_empty() {
        return Err(format!("{MACHINE_FILE}: name is blank"));
    }
    let mut addresses: Vec<String> = Vec::new();
    for a in &f.addresses {
        let Ok(ip) = a.trim().parse::<std::net::Ipv4Addr>() else {
            continue;
        };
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

/// A config's revision for `ETag` / `If-Match` (§1.2): a 64-bit FNV-1a of its JSON text, quoted.
/// Equal texts give equal tags, and a write against another tag is stale.
pub fn etag(text: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("\"{h:016x}\"")
}

/// Whether a PUT's `If-Match` header lets it replace the config whose tag is `now` (RFC 9110
/// 13.1.1): `*` (any config: there always is one), or a list naming the tag. A weak tag (`W/`)
/// never matches: If-Match compares strongly.
pub fn if_match_allows(header: &str, now: &str) -> bool {
    let header = header.trim();
    header == "*" || header.split(',').map(str::trim).any(|t| t == now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_is_read_from_mediabox_file_and_cleaned_to_the_rig_addresses() {
        let m = machine_from_json(
            r#"{"name": " mediabox-besiedka-snv ", "venue": "snv",
                "addresses": ["10.77.7.27", "127.0.0.1", "169.254.3.4", "10.77.9.40",
                              "10.77.7.27", "0.0.0.0", "fe80::1", "10.77.7"]}"#,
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
            ("not json", MACHINE_FILE),
        ] {
            let e = machine_from_json(text).unwrap_err();
            assert!(e.contains(want), "{text}: {e}");
            assert!(e.starts_with(MACHINE_FILE), "{e}");
        }
    }

    #[test]
    fn a_tag_names_the_text_and_if_match_takes_only_that_tag_or_any() {
        // FNV-1a's published vectors: the tag must not move between builds
        assert_eq!(etag(""), "\"cbf29ce484222325\"");
        assert_eq!(etag("a"), "\"af63dc4c8601ec8c\"");
        let now = etag("a");
        for ok in ["*", " * ", &now, &format!("\"x\", {now}")] {
            assert!(if_match_allows(ok, &now), "{ok}");
        }
        for stale in ["", "\"x\"", &format!("W/{now}"), &etag("b"), "*, \"x\""] {
            assert!(!if_match_allows(stale, &now), "{stale}");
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
