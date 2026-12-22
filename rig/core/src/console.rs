//! The box's text console never shows on the HDMI output (vstack#51, camera-box#1574: the fbcon
//! cursor blinked over the picture). While vdisplay scans out, fbcon is not seen; but whenever it
//! does not (a restart, a stop, a crash, an output retrying), the kernel's fbdev emulation takes
//! the CRTC back and fbcon draws its text and cursor. Display servers (Xorg, weston, kmscon,
//! logind) hide it by putting the active VT in graphics mode (`KDSETMODE KD_GRAPHICS`): fbcon
//! then draws nothing, its cursor stops and printk no longer renders. The mode belongs to the
//! VT, not to the process, so it holds after vdisplay exits or crashes.
//!
//! On exit it is deliberately NOT restored: the box is a display appliance (no console text,
//! ever), and a crash runs no exit code anyway, so a restore on a clean stop only would bring the
//! cursor back on exactly the restart this is about. A technician gets text back with Alt+F2 or
//! `KDSETMODE KD_TEXT` on the VT (`.claude/rules/vdisplay.md`).
//!
//! The decisions are pure and tested; `hide` is the ioctl plumbing (excluded from mutants).

use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

/// The foreground VT (the kernel maps `/dev/tty0` to it at open).
pub const CONSOLE: &str = "/dev/tty0";
/// linux/kd.h
pub const KD_TEXT: i32 = 0x00;
pub const KD_GRAPHICS: i32 = 0x01;
const KDSETMODE: libc::c_ulong = 0x4B3A;
const KDGETMODE: libc::c_ulong = 0x4B3B;
/// linux/vt.h
const VT_GETSTATE: libc::c_ulong = 0x5603;
/// Home, clear the screen, hide the cursor: written while the VT is still in text mode, so the
/// fbdev buffer the kernel scans out when vdisplay is gone is black, never stale boot text.
pub const CLEAR: &[u8] = b"\x1b[H\x1b[2J\x1b[?25l";

/// What to do with the VT in mode `mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Plan {
    /// Already in graphics mode: nothing to do.
    Keep,
    /// Clear it and put it in graphics mode.
    Hide,
}

pub fn plan(mode: i32) -> Plan {
    if mode == KD_GRAPHICS {
        Plan::Keep
    } else {
        Plan::Hide
    }
}

/// A VT mode as the log names it.
pub fn mode_name(mode: i32) -> String {
    match mode {
        KD_TEXT => "text".to_string(),
        KD_GRAPHICS => "graphics".to_string(),
        m => format!("mode {m}"),
    }
}

/// What `hide` found and did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Switched the VT (`vt` its number when the kernel said) from `old` to graphics.
    Hidden { vt: Option<u16>, old: i32 },
    /// It was in graphics mode already.
    Already,
    /// No VT on this kernel: no fbcon to hide.
    NoConsole,
}

/// The console's state across output opens: what is logged, and the error the status shows.
#[derive(Debug, Default)]
pub struct Console {
    /// The last failure, logged once until it changes or clears.
    last_error: Option<String>,
}

/// One log line and its level (`true` = a warning).
pub type Line = (bool, String);

impl Console {
    /// Take one attempt's result: the line to log (if any) and the error the status shows
    /// (`None` = the console is hidden, or there is none).
    pub fn report(&mut self, r: Result<Outcome, String>) -> (Option<Line>, Option<String>) {
        match r {
            Ok(o) => {
                self.last_error = None;
                let line = match o {
                    Outcome::Hidden { vt, old } => Some((
                        false,
                        format!(
                            "console: {} {} -> graphics (fbcon hidden; kept after exit)",
                            vt.map(|n| format!("tty{n}"))
                                .unwrap_or_else(|| CONSOLE.into()),
                            mode_name(old)
                        ),
                    )),
                    Outcome::Already => None,
                    Outcome::NoConsole => {
                        Some((false, format!("console: no {CONSOLE}, no fbcon to hide")))
                    }
                };
                (line, None)
            }
            Err(e) => {
                let line = (self.last_error.as_deref() != Some(e.as_str())).then(|| {
                    (
                        true,
                        format!("console: {e}; fbcon text may show while no picture is out"),
                    )
                });
                self.last_error = Some(e.clone());
                (line, Some(e))
            }
        }
    }
}

/// Put the foreground VT in graphics mode, clearing it first (device plumbing).
pub fn hide() -> Result<Outcome, String> {
    let f = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NOCTTY)
        .open(CONSOLE)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Outcome::NoConsole),
        Err(e) => return Err(format!("opening {CONSOLE}: {e}")),
    };
    let fd = f.as_raw_fd();
    let mut mode: libc::c_int = 0;
    if unsafe { libc::ioctl(fd, KDGETMODE, &mut mode) } < 0 {
        return Err(format!("KDGETMODE: {}", std::io::Error::last_os_error()));
    }
    if plan(mode) == Plan::Keep {
        return Ok(Outcome::Already);
    }
    #[repr(C)]
    struct VtStat {
        v_active: libc::c_ushort,
        v_signal: libc::c_ushort,
        v_state: libc::c_ushort,
    }
    let mut st = VtStat {
        v_active: 0,
        v_signal: 0,
        v_state: 0,
    };
    let vt = (unsafe { libc::ioctl(fd, VT_GETSTATE, &mut st) } == 0).then_some(st.v_active);
    (&f).write_all(CLEAR)
        .map_err(|e| format!("clearing {CONSOLE}: {e}"))?;
    if unsafe { libc::ioctl(fd, KDSETMODE, KD_GRAPHICS as libc::c_ulong) } < 0 {
        return Err(format!(
            "KDSETMODE KD_GRAPHICS: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(Outcome::Hidden { vt, old: mode })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_vt_not_yet_in_graphics_mode_is_switched() {
        assert_eq!(plan(KD_GRAPHICS), Plan::Keep);
        assert_eq!(plan(KD_TEXT), Plan::Hide);
        // KD_TEXT0 / KD_TEXT1 (obsolete text modes) are text too
        assert_eq!(plan(2), Plan::Hide);
        assert_eq!(plan(3), Plan::Hide);
        assert_eq!(mode_name(KD_TEXT), "text");
        assert_eq!(mode_name(KD_GRAPHICS), "graphics");
        assert_eq!(mode_name(3), "mode 3");
    }

    #[test]
    fn the_clear_homes_clears_and_hides_the_cursor() {
        assert_eq!(CLEAR, b"\x1b[H\x1b[2J\x1b[?25l");
    }

    #[test]
    fn a_switch_is_logged_with_the_old_and_new_mode() {
        let mut c = Console::default();
        assert_eq!(
            c.report(Ok(Outcome::Hidden {
                vt: Some(1),
                old: KD_TEXT
            })),
            (
                Some((
                    false,
                    "console: tty1 text -> graphics (fbcon hidden; kept after exit)".to_string()
                )),
                None
            )
        );
        assert_eq!(
            c.report(Ok(Outcome::Hidden { vt: None, old: 3 })).0,
            Some((
                false,
                "console: /dev/tty0 mode 3 -> graphics (fbcon hidden; kept after exit)".to_string()
            ))
        );
        assert_eq!(c.report(Ok(Outcome::Already)), (None, None));
        assert_eq!(
            c.report(Ok(Outcome::NoConsole)),
            (
                Some((false, "console: no /dev/tty0, no fbcon to hide".to_string())),
                None
            )
        );
    }

    #[test]
    fn a_failure_warns_once_and_stays_in_the_status_until_it_clears() {
        let mut c = Console::default();
        let denied = || Err("opening /dev/tty0: Permission denied (os error 13)".to_string());
        let (line, status) = c.report(denied());
        assert_eq!(
            line,
            Some((
                true,
                "console: opening /dev/tty0: Permission denied (os error 13); fbcon text may \
                 show while no picture is out"
                    .to_string()
            ))
        );
        assert_eq!(
            status.as_deref(),
            Some("opening /dev/tty0: Permission denied (os error 13)")
        );
        // the same failure on the next retry: still in the status, not logged again
        let (line, status) = c.report(denied());
        assert_eq!(line, None);
        assert!(status.is_some());
        // another one is logged
        assert!(c.report(Err("KDSETMODE KD_GRAPHICS: x".into())).0.is_some());
        // hidden: the status clears, and the old failure would be logged again
        assert_eq!(c.report(Ok(Outcome::Already)), (None, None));
        assert!(c.report(denied()).0.is_some());
    }
}
