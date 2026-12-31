//! CPU + IRQ affinity for the realtime capture path (#289).
//!
//! `isolcpus=<N>` on the kernel cmdline RESERVES a core (the scheduler stops
//! balancing general tasks onto it) but pins NOTHING to it. On the cam boxes the
//! reserved core sat idle while the SCHED_FIFO capture/emit thread ran on the
//! loaded general cores (0-2) alongside USB kworkers, rsyslogd, ssh, and (on the
//! painter box) the QR painter — so the grab still wobbled under box load
//! (#289: CAM2 55-60fps wobble + underruns + 28ms head_skew).
//!
//! This module derives the isolated core ROBUSTLY (from `/sys`, not a hardcoded
//! `3`) and pins:
//! - the CAPTURE + EMIT hot thread ONTO the isolated core (alone, immune to box load),
//! - the USB capture-controller IRQ, on a stock (non-PREEMPT_RT) kernel, onto its OWN
//!   dedicated general core — the highest non-capture core (`smp_affinity`) — so the
//!   non-preemptible xhci hardirq that delivers URBs never shares a core with the
//!   painter/display load (issue 1198). On a PREEMPT_RT kernel the handler is threaded
//!   and sub-grab priority, so it is co-located on the isolated capture core instead
//!   (#289 intent, issue 899 defect 3),
//! - the painter / `--display` render / intercom threads OFF BOTH the capture core AND
//!   the dedicated capture-IRQ core, onto the remaining general cores, so neither the
//!   grab nor URB delivery can be stolen by generation.
//!
//! Why the dedicated IRQ core (issue 1198): before it, the non-RT capture IRQ set and
//! the painter set were the SAME general cores (e.g. both `[0,1,2]` on the 4-core cam
//! boxes). Isolating the capture CONSUMER thread on core 3 did nothing for URB
//! DELIVERY — the cam1 #528 HDMI-preview 1080p scale on `[0,1,2]` delayed the xhci
//! hardirq/softirq, the URB completed late, and the frame was dropped (58 fps captured
//! vs 60 emitted, gone entirely with the preview off). Giving the IRQ its own quiet
//! core the painter never touches removes that contention.
//!
//! The pure SELECTION + PARSING logic ([`parse_cpulist`], [`select_capture_core`],
//! [`select_painter_cores`], [`select_irq_reserved_core`], [`select_irq_target_cores`],
//! [`parse_capture_irqs`], [`smp_affinity_mask_hex`]) is unit-tested; the
//! syscall/`/proc`/`/sys` IO around it is thin glue.

/// Ops escape-hatch env var: force the capture core to an explicit index. UNSET
/// (the default) ⇒ auto-derive from `/sys` (the `isolcpus`-reserved core). Only
/// honoured when it names an online core; otherwise ignored and derivation wins.
const CAPTURE_CORE_ENV: &str = "CAMERA_BOX_CAPTURE_CORE";

/// Keywords for generic capture-IRQ discovery in `/proc/interrupts`. The
/// ShadowCast / NZXT capture cards are UVC-over-USB, so their data delivery is
/// the USB HOST-CONTROLLER IRQ (xHCI/EHCI/OHCI) plus, where present, a uvcvideo
/// line — never a hardcoded IRQ number. Deliberately NOT the bare `"usb"`: that
/// also matches unrelated `usbN` device lines (usbhid, usb-storage, a USB NIC),
/// which would drag non-capture interrupts onto the isolated core. The host
/// controller keywords already catch the `xhci_hcd:usbN` line the capture card sits on.
const CAPTURE_IRQ_KEYWORDS: &[&str] = &["xhci", "ehci", "ohci", "uvcvideo"];

/// Parse a Linux cpulist string (`/sys/devices/system/cpu/{online,isolated}`,
/// the kernel "0-3" / "3" / "0,2-3" comma+range format) into a sorted, deduped
/// vec of core indices. Whitespace and a trailing newline are tolerated; an
/// empty / unparseable field yields an empty vec.
pub fn parse_cpulist(s: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in s.trim().split(',') {
        // An empty / whitespace-only field falls through both arms (the `parse`
        // below returns Err) and contributes nothing — no explicit guard needed.
        let part = part.trim();
        if let Some((a, b)) = part.split_once('-') {
            if let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                for c in a..=b {
                    out.push(c);
                }
            }
        } else if let Ok(c) = part.parse::<usize>() {
            out.push(c);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Pick the core the CAPTURE + EMIT hot thread should run on (and the core the
/// USB capture IRQ is routed to).
///
/// Order: an explicit `override_core` that is actually online wins; else the
/// highest ONLINE isolated core (the `isolcpus`-reserved one — isolated cores
/// stay online); else, when there is no isolated core, the highest online core
/// (the "last online core" fallback) PROVIDED there is more than one online
/// core (never strand a single-core box). `None` ⇒ leave the thread unpinned.
pub fn select_capture_core(
    override_core: Option<usize>,
    isolated: &[usize],
    online: &[usize],
) -> Option<usize> {
    if let Some(c) = override_core {
        if online.contains(&c) {
            return Some(c);
        }
    }
    if let Some(&c) = isolated.iter().filter(|c| online.contains(c)).max() {
        return Some(c);
    }
    if online.len() > 1 {
        return online.iter().copied().max();
    }
    None
}

/// Pick the cores the painter / `--display` / intercom threads should run on:
/// every online core EXCEPT the capture core AND the dedicated capture-IRQ core
/// (`reserved_irq_core`, issue 1198), so generation/render/audio can never steal
/// from either the isolated grab or URB delivery. `reserved_irq_core` is `None`
/// on a PREEMPT_RT kernel (the IRQ is co-located on the capture core, so no
/// general core is reserved) and on any box too small to reserve one — in those
/// cases only the capture core is excluded. If excluding leaves nothing (a
/// single-core box), fall back to all online cores; the painter is never stranded
/// on an empty set.
pub fn select_painter_cores(
    capture_core: Option<usize>,
    reserved_irq_core: Option<usize>,
    online: &[usize],
) -> Vec<usize> {
    let cores: Vec<usize> = online
        .iter()
        .copied()
        .filter(|&c| Some(c) != capture_core && Some(c) != reserved_irq_core)
        .collect();
    if cores.is_empty() {
        online.to_vec()
    } else {
        cores
    }
}

/// Pick the ONE general core to DEDICATE to the USB capture IRQ on a non-RT
/// kernel (issue 1198), so URB delivery never shares a core with the painter /
/// display / intercom threads.
///
/// Returns the highest online NON-capture core, but ONLY when doing so still
/// leaves the painter at least one core to run on — i.e. there are at least TWO
/// general (non-capture) cores. With fewer than that (a 2-core box where
/// reserving one would strand the painter, or a 1-core box) it returns `None`,
/// and the caller keeps today's shared-general-core behaviour rather than ever
/// stranding the painter on an empty mask.
pub fn select_irq_reserved_core(capture_core: usize, online: &[usize]) -> Option<usize> {
    let general: Vec<usize> = online
        .iter()
        .copied()
        .filter(|&c| c != capture_core)
        .collect();
    if general.len() < 2 {
        return None;
    }
    general.into_iter().max()
}

/// Parse `/proc/interrupts` and return the IRQ numbers whose description matches
/// any of `keywords` (case-insensitive) — generically discovering the USB /
/// uvcvideo capture-controller IRQ(s) rather than hardcoding a number. Lines
/// with a non-numeric label (`NMI:`, `LOC:`, `ERR:`, the `CPUn` header) are
/// skipped. The result is sorted + deduped.
pub fn parse_capture_irqs(contents: &str, keywords: &[&str]) -> Vec<u32> {
    let lc: Vec<String> = keywords.iter().map(|k| k.to_ascii_lowercase()).collect();
    let mut out = Vec::new();
    for line in contents.lines() {
        let Some((label, rest)) = line.split_once(':') else {
            continue;
        };
        let Ok(irq) = label.trim().parse::<u32>() else {
            continue;
        };
        let desc = rest.to_ascii_lowercase();
        if lc.iter().any(|k| desc.contains(k.as_str())) {
            out.push(irq);
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// Build the `/proc/irq/<n>/smp_affinity` hex bitmask (lowercase, no `0x`) for a
/// set of cores: bit `c` set for each core `c`. `[3]` ⇒ `"8"`, `[0,1,2]` ⇒
/// `"7"`, `[]` ⇒ `"0"`.
pub fn smp_affinity_mask_hex(cores: &[usize]) -> String {
    let mut mask: u64 = 0;
    for &c in cores {
        if c < 64 {
            mask |= 1u64 << c;
        }
    }
    // issue 1367: the kernel takes at most 8 hex digits per comma group (EOVERFLOW otherwise), so a
    // core >= 32 goes in its own group: [40] => "100,00000000".
    let high = mask >> 32;
    if high == 0 {
        format!("{mask:x}")
    } else {
        format!("{high:x},{:08x}", mask & 0xffff_ffff)
    }
}

/// The cores of a kernel CPU mask (`4`, `ff`, `100,00000000`: hex, a comma between groups of 32,
/// the highest first). `None`: no mask, or one that names no core.
pub fn parse_cpu_mask(mask: &str) -> Option<Vec<usize>> {
    let mut cores = Vec::new();
    for (group, bits) in mask.trim().rsplit(',').enumerate() {
        let bits = u32::from_str_radix(bits, 16).ok()?;
        cores.extend(
            (0..32)
                .filter(|b| bits >> b & 1 == 1)
                .map(|b| group * 32 + b),
        );
    }
    (!cores.is_empty()).then_some(cores)
}

/// Where the kernel's unbound workers may run, those that copy a USB capture card's pictures too
/// (vstack#119).
const UNBOUND_WORKERS: &str = "/sys/devices/virtual/workqueue/cpumask";

/// The cores of the kernel's unbound workers, `None` when the kernel does not say.
pub fn unbound_worker_cores() -> Option<Vec<usize>> {
    parse_cpu_mask(&std::fs::read_to_string(UNBOUND_WORKERS).ok()?)
}

/// Normalise a `/proc/irq/<n>/smp_affinity` mask string for comparison: drop the
/// comma CPU-group separators, lowercase, and strip leading zeros — so the
/// kernel's zero-padded / comma-grouped rendering (`"00000008"` or
/// `"00000000,00000008"`) compares equal to our compact `"8"`. An all-zero /
/// empty mask normalises to `"0"`.
fn normalize_affinity_mask(s: &str) -> String {
    let compact = s.trim().replace(',', "").to_ascii_lowercase();
    let trimmed = compact.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Detect a PREEMPT_RT kernel from `/proc/version` text plus the optional
/// `/sys/kernel/realtime` flag (issue 899). True iff the kernel is fully
/// realtime-preemptible: `proc_version` contains the marker string `PREEMPT_RT`,
/// OR `/sys/kernel/realtime` (present only on RT builds) trims to `"1"`.
///
/// The marker is `PREEMPT_RT` specifically — a plain substring test is sufficient
/// because the only preemption strings the kernel emits are `PREEMPT_RT` /
/// `PREEMPT_RT_FULL` (genuinely realtime, both contain it) vs `PREEMPT_DYNAMIC` /
/// `PREEMPT_VOLUNTARY` / `PREEMPT_LAZY` (NOT realtime, none contain `PREEMPT_RT`).
/// So the stock cam-box kernel (`PREEMPT_DYNAMIC`) correctly reads as NON-RT; a
/// bare `PREEMPT` substring would have wrongly classified it. On an RT kernel
/// hardirq/softirq handlers are threaded and schedulable, so routing the capture
/// IRQ onto the isolated core is defensible; on a non-RT kernel it is not (issue
/// 899 defect 3).
pub fn kernel_is_preempt_rt(proc_version: &str, sys_realtime: Option<&str>) -> bool {
    if proc_version.contains("PREEMPT_RT") {
        return true;
    }
    matches!(sys_realtime, Some(v) if v.trim() == "1")
}

/// Decide which cores the USB capture IRQ should be routed to, given the kernel
/// realtime status (issue 899 defect 3).
///
/// - **PREEMPT_RT kernel** → route ONTO the isolated capture core (`[capture_core]`):
///   the handler is a schedulable thread whose priority sits below the grab, so
///   co-locating URB delivery next to its consumer is the design intent (#289).
/// - **non-RT kernel** → route onto ONE dedicated general core
///   ([`select_irq_reserved_core`], the highest non-capture core), so the
///   non-preemptible hardirq neither steals from the prio-90 FIFO grab NOR shares
///   a core with the painter/display load that would delay URB delivery (issue
///   1198). On a box too small to reserve one without stranding the painter, it
///   falls back to today's behaviour — all general cores (`online` minus
///   `capture_core`), or `[capture_core]` when there is no OTHER online core (a
///   single-core box) — so the IRQ is never stranded on an empty mask.
pub fn select_irq_target_cores(
    is_preempt_rt: bool,
    capture_core: usize,
    online: &[usize],
) -> Vec<usize> {
    if is_preempt_rt {
        // RT: threaded handler below the grab's priority → co-locate on the core.
        return vec![capture_core];
    }
    // non-RT (issue 1198): dedicate ONE general core to the capture IRQ so the
    // non-preemptible xhci handler never shares a core with the painter/display
    // threads (which starved URB delivery on cam1's #528 preview box).
    if let Some(reserved) = select_irq_reserved_core(capture_core, online) {
        return vec![reserved];
    }
    // Too small to reserve one without stranding the painter → keep today's
    // behaviour: every general core, or the capture core if there is no other.
    let general: Vec<usize> = online
        .iter()
        .copied()
        .filter(|&c| c != capture_core)
        .collect();
    if general.is_empty() {
        vec![capture_core]
    } else {
        general
    }
}

// ---------------------------------------------------------------------------
// Per-thread realtime scheduling policy (issue 899 defect 2).
//
// Before this ticket the systemd unit carried a process-wide `CPUSchedulingPolicy=fifo`,
// so EVERY thread inherited SCHED_FIFO prio 50 on the isolated core (measured: 27 of them
// on cam1) — NOT the SCHED_OTHER the #289 design intended. That policy is now dropped from
// the unit; the binary instead raises SCHED_FIFO PER THREAD only on the capture + NDI-emit
// hot path, and every auxiliary worker keeps the process default SCHED_OTHER. The pure
// role→priority decision below is unit-tested; the syscall glue that applies it lives with
// the other IO glue further down.
// ---------------------------------------------------------------------------

/// SCHED_FIFO priority for the capture + NDI-emit hot path (issue 899 defect 2). 90
/// matches the priority the process already raised the grab to before this ticket
/// (`main.rs::apply_realtime_scheduling`); it sits ABOVE the auxiliary threads, which
/// now stay SCHED_OTHER once the unit's process-wide `CPUSchedulingPolicy=fifo` is gone.
pub const CAPTURE_FIFO_PRIORITY: i32 = 90;

/// The realtime scheduling roles a camera-box thread can take (issue 899 defect 2).
/// The role is implicit in which affinity entry point a thread calls — the capture+emit
/// hot threads (the ones [`pin_capture_thread`] places on the isolated core) are
/// `CaptureEmit`; every thread that pins OFF the capture core ([`pin_off_capture_core`])
/// is `Auxiliary`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RtThreadRole {
    /// The capture + NDI-emit hot path — the production capture loop thread and the
    /// cam1-burn EMIT thread (probe/E2E). Raised to SCHED_FIFO so box load on the
    /// general cores never preempts the grab.
    CaptureEmit,
    /// Every other worker — painter / `--display` render / intercom / QPSK-marker,
    /// plus the NDI SDK and tokio internals. Stays SCHED_OTHER (idle slack on the
    /// general cores), never FIFO.
    Auxiliary,
}

/// The SCHED_FIFO priority a thread ROLE should run at, or `None` to stay SCHED_OTHER
/// (issue 899 defect 2). Only [`RtThreadRole::CaptureEmit`] is raised to FIFO
/// ([`CAPTURE_FIFO_PRIORITY`]); every [`RtThreadRole::Auxiliary`] thread returns `None`
/// and keeps the process default SCHED_OTHER — which is exactly what the unit's own
/// comment always CLAIMED and, once the process-wide policy is dropped, is finally TRUE.
/// This pure decision is what the runtime glue [`set_current_thread_realtime`] applies.
pub fn realtime_fifo_priority(role: RtThreadRole) -> Option<i32> {
    match role {
        RtThreadRole::CaptureEmit => Some(CAPTURE_FIFO_PRIORITY),
        RtThreadRole::Auxiliary => None,
    }
}

/// SCHED_FIFO scheduling-policy id (Linux `sched.h`; equal to `libc::SCHED_FIFO`,
/// which is 1). Kept as a plain numeric literal — with no `libc` dependency — so
/// the pure policy-word decision below compiles standalone and a std-only replica
/// can mirror it under Tier-0 (a `#[cfg(test)]` parity check ties it to libc).
const SCHED_FIFO_POLICY: i32 = 1;

/// `SCHED_RESET_ON_FORK` policy flag (Linux >= 2.6.32; equal to
/// `libc::SCHED_RESET_ON_FORK`, which is `0x4000_0000`). ORed into the policy word
/// so children the raised thread later spawns (clone) fall back to SCHED_OTHER /
/// normal priority instead of INHERITING SCHED_FIFO. Same plain-literal, no-`libc`
/// treatment as [`SCHED_FIFO_POLICY`] for Tier-0 replicability.
const SCHED_RESET_ON_FORK_FLAG: i32 = 0x4000_0000;

/// The `sched_setscheduler` POLICY WORD the capture + NDI-emit hot path is raised
/// with (issue 899 defect 2): `SCHED_FIFO | SCHED_RESET_ON_FORK`.
///
/// The raise runs on a tokio runtime WORKER thread. On Linux a thread's scheduling
/// policy is INHERITED across `clone()`, so without `SCHED_RESET_ON_FORK` every
/// thread that worker later spawns — the NDI SDK threads (`ndis:recv`/`ndis:send`/
/// `ndir:reconn`) and the tokio blocking pool — comes up SCHED_FIFO prio 90 too.
/// That re-creates, through inheritance, exactly the process-wide-FIFO regression
/// defect 2 removed (measured on cam2: 19 FIFO threads at boot vs 1 after a
/// restart, nondeterministic — it depends on which worker spawns the NDI threads).
/// The reset-on-fork flag makes those children fall back to SCHED_OTHER / normal
/// while THIS thread keeps FIFO 90.
///
/// Composed from plain numeric constants (no `libc`) so it is pure and
/// Tier-0-replicable; [`set_current_thread_realtime`] passes the result as the
/// `policy` argument of `sched_setscheduler`.
pub fn capture_emit_sched_policy_word() -> i32 {
    SCHED_FIFO_POLICY | SCHED_RESET_ON_FORK_FLAG
}

// ---------------------------------------------------------------------------
// IO / syscall glue around the pure logic above (not unit-tested — reads /sys,
// /proc, calls sched_setaffinity).
// ---------------------------------------------------------------------------

/// The optional ops override from [`CAPTURE_CORE_ENV`].
fn env_capture_core() -> Option<usize> {
    std::env::var(CAPTURE_CORE_ENV)
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
}

/// Online cores from `/sys/devices/system/cpu/online`; falls back to
/// `sysconf(_SC_NPROCESSORS_ONLN)` if the file can't be read.
/// Every online core (issue 1387 slice 3: the strih OBS JPEG XS output's default encoder set).
pub fn online_cores() -> Vec<usize> {
    read_online_cores()
}

fn read_online_cores() -> Vec<usize> {
    match std::fs::read_to_string("/sys/devices/system/cpu/online") {
        Ok(s) => parse_cpulist(&s),
        Err(e) => {
            tracing::debug!("affinity: could not read cpu/online ({e}); using sysconf nproc");
            // SAFETY: sysconf is a pure query with no pointer arguments.
            let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
            if n > 0 {
                (0..n as usize).collect()
            } else {
                Vec::new()
            }
        }
    }
}

/// Isolated (`isolcpus`) cores from `/sys/devices/system/cpu/isolated`; empty if
/// the file is absent or no core is isolated.
fn read_isolated_cores() -> Vec<usize> {
    std::fs::read_to_string("/sys/devices/system/cpu/isolated")
        .map(|s| parse_cpulist(&s))
        .unwrap_or_default()
}

/// Whether the running kernel is PREEMPT_RT (issue 899), read from `/proc/version`
/// plus the RT-only `/sys/kernel/realtime` flag. Both reads are best-effort — an
/// absent/unreadable file just contributes nothing, so a stock kernel reads as
/// non-RT (the conservative default: route the capture IRQ off the grab core).
pub fn read_kernel_is_preempt_rt() -> bool {
    let proc_version = std::fs::read_to_string("/proc/version").unwrap_or_default();
    let sys_realtime = std::fs::read_to_string("/sys/kernel/realtime").ok();
    kernel_is_preempt_rt(&proc_version, sys_realtime.as_deref())
}

/// Pin the CURRENT thread to `cores` via `sched_setaffinity`. Returns whether the
/// syscall succeeded. Pinning the calling thread to a subset of cores needs no
/// privileges.
fn pin_current_thread(cores: &[usize]) -> bool {
    if cores.is_empty() {
        return false;
    }
    // SAFETY: `set` is zero-initialised then populated only via the libc CPU_SET
    // macro for in-range indices; sched_setaffinity(0, ...) targets the current
    // thread (always permitted) and reads `set` for the passed size only.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for &c in cores {
            libc::CPU_SET(c, &mut set);
        }
        libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) == 0
    }
}

/// Pin the calling thread (the capture + NDI-emit hot path) onto the isolated
/// core. Call this ONCE from the capture thread before the grab loop.
pub fn pin_capture_thread() {
    let online = read_online_cores();
    let isolated = read_isolated_cores();
    match select_capture_core(env_capture_core(), &isolated, &online) {
        Some(core) => {
            if pin_current_thread(&[core]) {
                tracing::info!(
                    "#289 capture+emit thread pinned to isolated core {core} (isolated={isolated:?}, online={online:?})"
                );
            } else {
                tracing::warn!(
                    "#289 could not pin capture+emit thread to core {core} (sched_setaffinity failed)"
                );
            }
        }
        None => tracing::warn!(
            "#289 no isolated core derived (online={online:?}); capture+emit thread left unpinned"
        ),
    }
}

/// The off-capture core split of this box (issue 1198): the general cores an
/// auxiliary thread may run on, the capture core and the reserved capture-IRQ core.
pub fn off_capture_split() -> (Vec<usize>, Option<usize>, Option<usize>) {
    let online = read_online_cores();
    let isolated = read_isolated_cores();
    let capture = select_capture_core(env_capture_core(), &isolated, &online);
    // issue 1198: on a non-RT kernel the capture IRQ gets its own dedicated general
    // core; keep the painter OFF that core too. On a PREEMPT_RT kernel the IRQ is
    // co-located on the capture core (no general core reserved), so pass None and
    // the painter keeps all general cores.
    let reserved = match capture {
        Some(cc) if !read_kernel_is_preempt_rt() => select_irq_reserved_core(cc, &online),
        _ => None,
    };
    (
        select_painter_cores(capture, reserved, &online),
        capture,
        reserved,
    )
}

/// Pin the calling thread to exactly `cores` (a subset of [`off_capture_split`]'s
/// general cores chosen by the caller); `false` when the syscall failed.
pub fn pin_current_thread_to(cores: &[usize]) -> bool {
    pin_current_thread(cores)
}

/// The cores the calling thread may run on (`None` when the kernel refuses the read).
pub fn current_thread_cores() -> Option<Vec<usize>> {
    // SAFETY: `set` is zero-initialised and filled by sched_getaffinity(0, ...) for the calling
    // thread, for the size passed; CPU_ISSET reads it only for in-range indices.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) != 0 {
            return None;
        }
        Some(
            (0..libc::CPU_SETSIZE as usize)
                .filter(|&c| libc::CPU_ISSET(c, &set))
                .collect(),
        )
    }
}

/// Run `f` with the calling thread pinned to `cores`, then give the thread its own cores back
/// (vstack#30): a thread `f` starts inherits `cores`, the caller keeps its mask, also when `f`
/// panics. Empty `cores` or a mask that cannot be read run `f` as it is; cores the kernel refuses
/// (outside the process's cpuset, past `CPU_SETSIZE`) run it as it is with a WARN.
pub fn run_on_cores<T>(cores: &[usize], f: impl FnOnce() -> T) -> T {
    /// Gives the thread its own cores back when dropped: on return and on unwind alike.
    struct Restore(Vec<usize>);
    impl Drop for Restore {
        fn drop(&mut self) {
            // the thread ran on these cores a moment ago: the kernel takes them back
            pin_current_thread(&self.0);
        }
    }
    let Some(own) = current_thread_cores().filter(|_| !cores.is_empty()) else {
        return f();
    };
    let in_range = cores.iter().all(|&c| c < libc::CPU_SETSIZE as usize);
    if !in_range || !pin_current_thread(cores) {
        tracing::warn!("vstack#30: cores {cores:?} refused; running on the thread's own {own:?}");
        return f();
    }
    let _restore = Restore(own);
    f()
}

/// Pin the calling thread (a painter / `--display` render / intercom auxiliary
/// thread, `label` for the log) OFF the capture core, onto the general cores.
pub fn pin_off_capture_core(label: &str) {
    let (cores, capture, reserved) = off_capture_split();
    if pin_current_thread(&cores) {
        tracing::info!(
            "#289/1198 {label} thread pinned OFF the capture core to {cores:?} (capture core={capture:?}, reserved capture-IRQ core={reserved:?})"
        );
    } else {
        tracing::warn!("#289 {label} thread: could not pin to non-capture cores {cores:?}");
    }
}

/// Apply the realtime scheduling policy for `role` to the CURRENT thread (issue 899
/// defect 2). For [`RtThreadRole::CaptureEmit`] this raises the thread to SCHED_FIFO at
/// [`CAPTURE_FIFO_PRIORITY`] via `sched_setscheduler`, using the
/// [`capture_emit_sched_policy_word`] — `SCHED_FIFO | SCHED_RESET_ON_FORK` — so that the
/// threads this tokio worker later spawns (NDI SDK, tokio blocking pool) do NOT inherit
/// FIFO 90 across `clone()` and instead fall back to SCHED_OTHER; for
/// [`RtThreadRole::Auxiliary`] it is a no-op (the thread keeps the process default
/// SCHED_OTHER, now that the unit no longer sets a process-wide `CPUSchedulingPolicy`).
///
/// Best-effort, exactly like the affinity pins above: raising FIFO needs `CAP_SYS_NICE`
/// (granted by the unit's `setcap cap_sys_nice,cap_ipc_lock`), and on failure this logs a
/// warning and CONTINUES — it never panics and never stops the thread from running. Call
/// ONCE at the start of a capture/emit thread, before its hot loop.
pub fn set_current_thread_realtime(role: RtThreadRole) {
    let Some(prio) = realtime_fifo_priority(role) else {
        // Auxiliary thread (issue 899): stays SCHED_OTHER. No syscall, nothing to log.
        return;
    };
    // SAFETY: sched_setscheduler(0, ...) targets the CURRENT thread (always permitted for
    // the caller's own thread when it holds CAP_SYS_NICE) and reads `param` for the passed
    // struct only; `param` is a plain initialised value with no pointers. The policy word is
    // SCHED_FIFO | SCHED_RESET_ON_FORK (issue 899): the flag stops threads spawned by this
    // tokio worker from inheriting FIFO 90 across clone().
    let ok = unsafe {
        let param = libc::sched_param {
            sched_priority: prio,
        };
        libc::sched_setscheduler(0, capture_emit_sched_policy_word(), &param) == 0
    };
    if ok {
        tracing::info!(
            "#899 capture+emit thread set SCHED_FIFO prio {prio} per-thread (auxiliary threads stay SCHED_OTHER)"
        );
    } else {
        tracing::warn!(
            "#899 could not set capture+emit thread SCHED_FIFO prio {prio} (need CAP_SYS_NICE) — thread stays SCHED_OTHER"
        );
    }
}

/// The SCHED_FIFO priority a camera's JPEG XS encoder and packet thread take (vstack#182). An
/// encode is about 13 ms long, so everything else that is realtime on a camera runs ahead of it:
/// the capture + emit hot path ([`CAPTURE_FIFO_PRIORITY`]), dsync (50), the painter (40), the
/// intercom's sound (10) and the flips of vdisplay (6, for microseconds; vstack#213). Behind it
/// are the kernel's copy workers (1, on another core) and all ordinary tasks: the operator monitor
/// and the box's own jobs.
pub const JXS_ENCODER_FIFO_PRIORITY: i32 = 5;
const _: () = assert!(JXS_ENCODER_FIFO_PRIORITY < CAPTURE_FIFO_PRIORITY);

/// Raise the CURRENT thread to SCHED_FIFO `prio` WITHOUT `SCHED_RESET_ON_FORK`, so the threads it
/// spawns next INHERIT it (issue 1387). The ONE deliberate exception to the reset-on-fork rule of
/// [`capture_emit_sched_policy_word`]: the JPEG XS feeder thread raises itself right before it
/// opens the SVT-JPEG-XS session, whose worker threads (created inside `svt_jpeg_xs_encoder_init`,
/// no hook to reach them otherwise) are exactly the threads that must run FIFO. The feeder spawns
/// nothing else. `false` when refused (no CAP_SYS_NICE) or `prio` is out of 1..=99.
pub fn set_current_thread_fifo_inherited(prio: i32) -> bool {
    set_current_thread_fifo(prio, SCHED_FIFO_POLICY)
}

/// SCHED_FIFO `prio` for the CURRENT thread under the policy word `policy` (with or without
/// reset-on-fork); `false` when refused or `prio` is out of 1..=99.
fn set_current_thread_fifo(prio: i32, policy: i32) -> bool {
    if !(1..=99).contains(&prio) {
        return false;
    }
    // SAFETY: sched_setscheduler(0, ...) targets the current thread; `param` is a plain value.
    unsafe {
        let param = libc::sched_param {
            sched_priority: prio,
        };
        libc::sched_setscheduler(0, policy, &param) == 0
    }
}

/// Raise the CURRENT thread to SCHED_FIFO `prio` WITH `SCHED_RESET_ON_FORK` (the
/// [`capture_emit_sched_policy_word`] rule: nothing it spawns inherits it). For a JPEG XS
/// sender thread that spawns no library threads (issue 1387 `jxs-send`). `false` when refused
/// or `prio` is out of 1..=99.
pub fn set_current_thread_fifo_reset_on_fork(prio: i32) -> bool {
    set_current_thread_fifo(prio, capture_emit_sched_policy_word())
}

/// SCHED_FIFO for the CURRENT thread as long as this value lives (vstack#213): for a thread that
/// has a deadline in one part of its work only. After it the thread is an ordinary one at the nice
/// it had, and so are the threads it starts then (from a nice below 0 they start at 0, as
/// reset-on-fork stays). A thread started meanwhile does not inherit the priority.
pub struct FifoWhile {
    /// Bound to its thread: dropped on another one it would lower that one.
    _thread: std::marker::PhantomData<*const ()>,
}

impl FifoWhile {
    /// `None` when refused (no CAP_SYS_NICE or RLIMIT_RTPRIO) or `prio` is out of 1..=99.
    pub fn new(prio: i32) -> Option<Self> {
        set_current_thread_fifo_reset_on_fork(prio).then_some(Self {
            _thread: std::marker::PhantomData,
        })
    }
}

impl Drop for FifoWhile {
    fn drop(&mut self) {
        if let Err(e) = leave_realtime() {
            tracing::warn!("a thread keeps its realtime priority: {e}");
        }
    }
}

/// The calling thread is an ordinary one again, its nice kept. Reset-on-fork stays: taking it off
/// needs a privilege, and it leaves a nice above 0 alone.
fn leave_realtime() -> std::io::Result<()> {
    let param = libc::sched_param { sched_priority: 0 };
    let policy = libc::SCHED_OTHER | SCHED_RESET_ON_FORK_FLAG;
    // SAFETY: sched_setscheduler(0, ...) targets the current thread; `param` is a plain value.
    match unsafe { libc::sched_setscheduler(0, policy, &param) } {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// The shortest and longest EEVDF slice the kernel takes for a SCHED_OTHER thread
/// (`sched_attr::sched_runtime`, Linux >= 6.12: 0.1 ms ..= 100 ms).
pub const MIN_SLICE_NS: u64 = 100_000;
pub const MAX_SLICE_NS: u64 = 100_000_000;

/// Set the CURRENT thread's nice to `nice` (-20..=19; on Linux a nice is per thread). Lowering it
/// needs RLIMIT_NICE or CAP_SYS_NICE (vstack#45: the boxes grant it). `Err` names the refusal.
pub fn set_current_thread_nice(nice: i32) -> Result<(), String> {
    if !(-20..=19).contains(&nice) {
        return Err(format!("nice {nice} is outside -20..=19"));
    }
    // SAFETY: setpriority(PRIO_PROCESS, 0, ..) targets the calling thread.
    if unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, nice) } != 0 {
        return Err(format!(
            "setpriority({nice}) refused: {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

/// Thread `tid`'s policy and priority (0 = the calling thread; `None` when unreadable).
pub fn thread_policy(tid: i32) -> Option<(u32, u32)> {
    sched_attr_of(tid).map(|a| (a.policy, a.priority))
}

/// Thread `tid`'s nice (0 = the calling thread; `None` when the kernel refuses the read).
pub fn thread_nice(tid: i32) -> Option<i32> {
    sched_attr_of(tid).map(|a| a.nice)
}

/// `sched_attr::sched_flags`' reset-on-fork bit (uapi `SCHED_FLAG_RESET_ON_FORK`).
const SCHED_FLAG_RESET_ON_FORK: u64 = 0x01;

/// The kernel's `struct sched_attr` (the 0.3.x libc crate has no binding for it).
#[repr(C)]
#[derive(Default)]
struct SchedAttr {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    runtime: u64,
    deadline: u64,
    period: u64,
    util_min: u32,
    util_max: u32,
}

/// The CURRENT thread's `sched_attr` (`None` when the kernel refuses the read).
fn current_sched_attr() -> Option<SchedAttr> {
    sched_attr_of(0)
}

/// Thread `tid`'s `sched_attr` (0 = the calling thread; `None` when the kernel refuses the read).
fn sched_attr_of(tid: i32) -> Option<SchedAttr> {
    let mut a = SchedAttr::default();
    // SAFETY: sched_getattr(tid, ...) fills `a` for that thread, up to the size passed.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_sched_getattr,
            tid,
            &mut a as *mut SchedAttr,
            std::mem::size_of::<SchedAttr>() as u32,
            0u32,
        )
    };
    (rc == 0).then_some(a)
}

/// The CURRENT thread's EEVDF slice in ns (`None` when unreadable or not SCHED_OTHER).
pub fn current_thread_slice_ns() -> Option<u64> {
    thread_slice_ns(0)
}

/// Thread `tid`'s EEVDF slice in ns (0 = the calling thread; `None` when unreadable or not
/// SCHED_OTHER).
pub fn thread_slice_ns(tid: i32) -> Option<u64> {
    sched_attr_of(tid)
        .filter(|a| a.policy == libc::SCHED_OTHER as u32)
        .map(|a| a.runtime)
}

/// Give the CURRENT SCHED_OTHER thread an EEVDF slice of `ns` (vstack#45): a shorter slice gives
/// it an earlier deadline, so on waking it preempts a thread that has run longer and waits less
/// on the run queue. Needs no privilege (it gives no more CPU, only earlier turns); the thread's
/// nice stays as it is. `Err` names why not: out of [`MIN_SLICE_NS`]..=[`MAX_SLICE_NS`], not
/// SCHED_OTHER (a FIFO thread keeps its policy), or refused by the kernel (before 6.12).
pub fn set_current_thread_slice_ns(ns: u64) -> Result<(), String> {
    if !(MIN_SLICE_NS..=MAX_SLICE_NS).contains(&ns) {
        return Err(format!(
            "slice {ns} ns is outside {MIN_SLICE_NS}..={MAX_SLICE_NS} ns"
        ));
    }
    let now = current_sched_attr().ok_or("sched_getattr refused")?;
    if now.policy != libc::SCHED_OTHER as u32 {
        return Err(format!(
            "the thread runs policy {}, not SCHED_OTHER",
            now.policy
        ));
    }
    let mut a = SchedAttr {
        nice: now.nice,
        runtime: ns,
        ..SchedAttr::default()
    };
    // Set as statements: a size of 0 reads as the kernel's first layout and SCHED_OTHER is 0,
    // so deleting either from a struct expression is an equivalent mutant no test can see.
    a.size = std::mem::size_of::<SchedAttr>() as u32;
    a.policy = libc::SCHED_OTHER as u32;
    // keep the thread's reset-on-fork: this call changes only the slice
    a.flags = now.flags & SCHED_FLAG_RESET_ON_FORK;
    // SAFETY: sched_setattr(0, ...) targets the calling thread; `a` is a valid sched_attr.
    let rc = unsafe { libc::syscall(libc::SYS_sched_setattr, 0, &a as *const SchedAttr, 0u32) };
    if rc != 0 {
        return Err(format!(
            "sched_setattr refused: {}",
            std::io::Error::last_os_error()
        ));
    }
    slice_read_back(current_thread_slice_ns(), ns)
}

/// `Ok` when the slice read back is the one set: a kernel before 6.12 takes the call and ignores
/// the slice of a SCHED_OTHER thread.
fn slice_read_back(got: Option<u64>, ns: u64) -> Result<(), String> {
    match got {
        Some(got) if got == ns => Ok(()),
        got => Err(format!(
            "the kernel kept slice {got:?} ns, not {ns} (before Linux 6.12?)"
        )),
    }
}

/// Route the USB / uvcvideo capture-controller IRQ(s) onto the isolated capture
/// core via `/proc/irq/<n>/smp_affinity`, so URB delivery runs on the quiet core
/// next to the consumer instead of contending on the loaded general cores.
///
/// Invoked once as `camera-box --setup-irq-affinity` from the unit's
/// `ExecStartPre` (needs root to write `/proc/irq`). Idempotent and entirely
/// best-effort: every failure is logged and swallowed so it can NEVER block the
/// service from starting (managed MSI IRQs reject `smp_affinity` writes — the
/// cmdline `irqaffinity=0-2` path for those now ships via `setup-device.sh` STEP 10,
/// #303, riding the #295 safe-grub mechanism; it still needs a box reboot onto the
/// new cmdline to take effect).
pub fn setup_irq_affinity() {
    let online = read_online_cores();
    let isolated = read_isolated_cores();
    let Some(core) = select_capture_core(env_capture_core(), &isolated, &online) else {
        tracing::warn!(
            "#289 IRQ affinity: no isolated/capture core derived (online={online:?}); leaving IRQ routing untouched"
        );
        return;
    };
    let interrupts = match std::fs::read_to_string("/proc/interrupts") {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "#289 IRQ affinity: could not read /proc/interrupts ({e}); leaving IRQ routing untouched"
            );
            return;
        }
    };
    let irqs = parse_capture_irqs(&interrupts, CAPTURE_IRQ_KEYWORDS);
    if irqs.is_empty() {
        tracing::warn!(
            "#289 IRQ affinity: no USB/uvcvideo capture IRQs found in /proc/interrupts; nothing to route"
        );
        return;
    }
    // issue 899 defect 3: on a stock (non-PREEMPT_RT) kernel the xhci hardirq
    // handler is NOT threaded, so routing it onto the isolated grab core steals
    // cycles from even the prio-90 FIFO grab. Route it onto the general cores
    // instead; only on a real PREEMPT_RT kernel (threaded, sub-grab priority) do
    // we co-locate it on the capture core, as #289 intended.
    let is_rt = read_kernel_is_preempt_rt();
    let target = select_irq_target_cores(is_rt, core, &online);
    let mask = smp_affinity_mask_hex(&target);
    // issue 1198: state the INTENDED core split at startup so a live box shows which
    // core we are about to give the capture IRQ and which cores the painter/display
    // got. This is INTENT, not proof — a managed MSI IRQ rejects the smp_affinity
    // write below and stays on the cmdline irqaffinity=0-2 default (shared with the
    // painter — the exact 1198 failure mode), so the actual outcome is reported AFTER
    // the write loop, and the real confirmation is the supervisor's live
    // smp_affinity_list read.
    let reserved = if is_rt {
        None
    } else {
        select_irq_reserved_core(core, &online)
    };
    // The logged split matches the routed target by construction (both derive from
    // the same pure selectors on the same inputs); guard against a future edit to
    // select_irq_target_cores' non-RT branch silently desynchronising the two.
    debug_assert!(
        reserved.is_none_or(|r| target == [r]),
        "#1198 logged reserved core {reserved:?} must match routed IRQ target {target:?}"
    );
    let painter = select_painter_cores(Some(core), reserved, &online);
    tracing::info!(
        "#1198 INTENDED core split: capture={core}, capture-IRQ={target:?}, painter/display={painter:?} (online={online:?}, preempt_rt={is_rt})"
    );
    tracing::info!(
        "#289/899 IRQ affinity: kernel preempt_rt={is_rt}; routing capture IRQs {irqs:?} to cores {target:?} (capture core={core}, smp_affinity={mask})"
    );
    let total = irqs.len();
    // issue 1367: the capture IRQ list, kept for the offload of every OTHER device IRQ below.
    let capture_irqs = irqs.clone();
    let mut applied = 0usize;
    let mut unchanged = 0usize;
    let mut failed = 0usize;
    for irq in irqs {
        let path = format!("/proc/irq/{irq}/smp_affinity");
        let prev = std::fs::read_to_string(&path).unwrap_or_default();
        let prev = prev.trim().to_string();
        // The kernel renders smp_affinity zero-padded / comma-grouped (e.g.
        // "00000008" or "00000000,00000008"), so compare NORMALISED bitmasks —
        // not the raw strings — to keep the idempotency fast-path + log honest.
        if normalize_affinity_mask(&prev) == normalize_affinity_mask(&mask) {
            tracing::info!("#289 IRQ {irq}: smp_affinity already {mask} — unchanged");
            unchanged += 1;
            continue;
        }
        match std::fs::write(&path, format!("{mask}\n")) {
            Ok(()) => {
                applied += 1;
                tracing::info!("#289/899 IRQ {irq}: smp_affinity {prev} -> {mask} (target cores {target:?}, rt={is_rt}, capture core {core})")
            }
            // Managed (kernel-affinity) MSI IRQs reject smp_affinity writes (EIO) — non-fatal:
            // the cmdline irqaffinity=0-2 path that covers those ships via setup-device.sh STEP 10
            // (#303, on the #295 safe-grub path); it takes effect after the box reboots onto it.
            Err(e) => {
                failed += 1;
                tracing::warn!(
                    "#289 IRQ {irq}: could not set smp_affinity to {mask} ({e}) — likely a managed IRQ (needs cmdline irqaffinity=0-2, #303)"
                )
            }
        }
    }
    // issue 1198: report whether the intended split was ACTUALLY programmed. A
    // managed-MSI rejection leaves the IRQ on the cmdline default, SHARED with the
    // painter — so a green "applied" line, not the intent line above, is the honest
    // in-journal signal; the supervisor's live smp_affinity_list read is the ground truth.
    if failed == 0 {
        tracing::info!(
            "#1198 core split APPLIED: capture-IRQ on cores {target:?} ({applied} written, {unchanged} already correct of {total}); painter/display on {painter:?}, capture on {core}"
        );
    } else {
        tracing::warn!(
            "#1198 core split NOT fully applied: {failed}/{total} capture IRQ(s) rejected the smp_affinity write (managed MSI → still on the cmdline irqaffinity default, SHARED with the painter — the 1198 failure mode); {applied} written, {unchanged} already correct. Needs the cmdline irqaffinity path (#303)."
        );
    }
    offload_other_irqs(
        &interrupts,
        &capture_irqs,
        core,
        reserved,
        &isolated,
        &online,
    );
}

/// issue 1367: move every non-capture device IRQ that may run on the reserved capture-IRQ core
/// (the NIC IRQ sat there on cam3/cam5 and its softirq delayed the capture URBs) onto the
/// housekeeping cores, and set `/proc/irq/default_smp_affinity` to them so an IRQ allocated later (a
/// NIC re-open, a hot-plugged device) does not land there either. The decision is the pure
/// [`crate::irq_offload::plan_offload`]. Best-effort like the rest of `setup_irq_affinity`: a
/// rejected write is logged and skipped, never fatal.
fn offload_other_irqs(
    interrupts: &str,
    capture_irqs: &[u32],
    core: usize,
    reserved: Option<usize>,
    isolated: &[usize],
    online: &[usize],
) {
    let Some(reserved) = reserved else {
        return;
    };
    let Some(cores) =
        crate::irq_offload::select_offload_cores(core, Some(reserved), isolated, online)
    else {
        return;
    };
    let mask = smp_affinity_mask_hex(&cores);
    let default_path = "/proc/irq/default_smp_affinity";
    let default_prev = std::fs::read_to_string(default_path).unwrap_or_default();
    match crate::irq_offload::mask_hex_to_cores(&default_prev) {
        Some(current) if !crate::irq_offload::needs_offload(&current, reserved) => {}
        _ => match std::fs::write(default_path, format!("{mask}\n")) {
            Ok(()) => tracing::info!(
                "issue 1367 default_smp_affinity {} -> {mask} (IRQs allocated from now on stay off core {reserved})",
                default_prev.trim()
            ),
            Err(e) => tracing::warn!(
                "issue 1367 could not set default_smp_affinity to {mask} ({e}) -- an IRQ allocated later may land on the reserved core {reserved}"
            ),
        },
    }
    let plan = crate::irq_offload::plan_offload(interrupts, capture_irqs, reserved, |irq| {
        std::fs::read_to_string(format!("/proc/irq/{irq}/smp_affinity")).ok()
    });
    let (mut moved, mut refused, mut failed) = (0usize, 0usize, 0usize);
    for (irq, prev) in &plan.moves {
        match std::fs::write(format!("/proc/irq/{irq}/smp_affinity"), format!("{mask}\n")) {
            Ok(()) => {
                moved += 1;
                tracing::info!(
                    "issue 1367 IRQ {irq}: smp_affinity {prev} -> {mask} (off the reserved capture-IRQ core {reserved})"
                );
            }
            // EIO: the kernel never lets this IRQ move (the timer, a managed or per-cpu IRQ). It is
            // refused at every start, so it is not a warning.
            Err(e) if e.raw_os_error() == Some(5) => {
                refused += 1;
                tracing::info!(
                    "issue 1367 IRQ {irq}: the kernel keeps its affinity ({e}) -- a fixed or managed IRQ"
                );
            }
            Err(e) => {
                failed += 1;
                tracing::warn!(
                    "issue 1367 IRQ {irq}: could not move it off the reserved capture-IRQ core {reserved} ({e})"
                );
            }
        }
    }
    tracing::info!(
        "issue 1367 other device IRQs: {moved} moved onto cores {cores:?}, {} already off core {reserved}, {refused} fixed by the kernel, {failed} failed",
        plan.kept
    );
}

#[cfg(test)]
mod slice_tests {
    use super::*;

    /// vstack#45: an unprivileged SCHED_OTHER thread takes a shorter EEVDF slice, and reads it back.
    #[test]
    fn a_thread_takes_an_eevdf_slice_and_reads_it_back() {
        std::thread::spawn(|| {
            set_current_thread_slice_ns(300_000).expect("a 0.3 ms slice");
            assert_eq!(current_thread_slice_ns(), Some(300_000));
            set_current_thread_slice_ns(MIN_SLICE_NS).expect("the shortest slice");
            assert_eq!(current_thread_slice_ns(), Some(MIN_SLICE_NS));
            set_current_thread_slice_ns(MAX_SLICE_NS).expect("the longest slice");
            assert_eq!(current_thread_slice_ns(), Some(MAX_SLICE_NS));
        })
        .join()
        .unwrap();
    }

    /// The slice keeps the thread's own nice: an unprivileged thread could not lower it back.
    #[test]
    fn a_slice_keeps_the_threads_nice() {
        std::thread::spawn(|| {
            // SAFETY: setpriority/getpriority on the calling thread (who 0 = itself).
            let nice = |n: Option<i32>| unsafe {
                if let Some(n) = n {
                    assert_eq!(libc::setpriority(libc::PRIO_PROCESS, 0, n), 0, "raise nice");
                }
                libc::getpriority(libc::PRIO_PROCESS, 0)
            };
            let raised = (nice(None) + 3).min(19);
            assert_eq!(nice(Some(raised)), raised);
            set_current_thread_slice_ns(300_000).expect("a slice at a raised nice");
            assert_eq!(nice(None), raised, "the nice is kept");
            assert_eq!(current_thread_slice_ns(), Some(300_000));
        })
        .join()
        .unwrap();
    }

    /// vstack#45: a thread raises its own nice (allowed unprivileged) and reads it back; a nice
    /// out of range is refused.
    #[test]
    fn a_thread_sets_its_own_nice() {
        std::thread::spawn(|| {
            let start = thread_nice(0).expect("nice");
            let up = (start + 2).min(19);
            set_current_thread_nice(up).expect("raise nice");
            assert_eq!(thread_nice(0), Some(up));
            for bad in [-21, 20] {
                let e = set_current_thread_nice(bad).unwrap_err();
                assert!(e.contains(&bad.to_string()), "{e}");
            }
            assert_eq!(thread_nice(0), Some(up), "a refused nice changes nothing");
        })
        .join()
        .unwrap();
    }

    /// The slice keeps the thread's reset-on-fork (an unprivileged thread may not clear it).
    #[test]
    fn a_slice_keeps_the_threads_reset_on_fork() {
        std::thread::spawn(|| {
            let param = libc::sched_param { sched_priority: 0 };
            // SAFETY: sched_setscheduler(0, ...) targets the calling thread; `param` is a value.
            let rc = unsafe {
                libc::sched_setscheduler(0, libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK, &param)
            };
            assert_eq!(rc, 0, "set reset-on-fork");
            set_current_thread_slice_ns(300_000).expect("a slice with reset-on-fork");
            let a = current_sched_attr().expect("sched_getattr");
            assert_eq!(a.flags & SCHED_FLAG_RESET_ON_FORK, SCHED_FLAG_RESET_ON_FORK);
            assert_eq!(a.runtime, 300_000);
        })
        .join()
        .unwrap();
    }

    /// A thread reads its own policy: SCHED_BATCH needs no privilege.
    #[test]
    fn a_thread_reads_its_policy() {
        std::thread::spawn(|| {
            assert_eq!(thread_policy(0), Some((libc::SCHED_OTHER as u32, 0)));
            let param = libc::sched_param { sched_priority: 0 };
            // SAFETY: sched_setscheduler(0, ...) targets the calling thread; `param` is a value.
            assert_eq!(
                unsafe { libc::sched_setscheduler(0, libc::SCHED_BATCH, &param) },
                0
            );
            assert_eq!(thread_policy(0), Some((libc::SCHED_BATCH as u32, 0)));
        })
        .join()
        .unwrap();
    }

    /// vstack#213: a thread is a realtime one only while it holds the value, and nothing it starts
    /// inherits the priority or loses the nice.
    #[test]
    fn a_realtime_priority_ends_with_the_value_that_holds_it() {
        let started = || {
            let child = || (thread_policy(0).unwrap(), thread_nice(0).unwrap());
            std::thread::spawn(child).join().unwrap()
        };
        let (fifo, other) = (libc::SCHED_FIFO as u32, libc::SCHED_OTHER as u32);
        std::thread::spawn(move || {
            // may this process run a thread at that priority? Tried on a thread of its own
            let may = std::thread::spawn(|| set_current_thread_fifo_reset_on_fork(6))
                .join()
                .unwrap();
            assert!(
                may || std::env::var_os("CI").is_none(),
                "the CI's jobs give it"
            );
            set_current_thread_nice(19).unwrap();
            let held = FifoWhile::new(6);
            assert_eq!(held.is_some(), may);
            let at = if may { (fifo, 6) } else { (other, 0) };
            assert_eq!(thread_policy(0), Some(at));
            assert_eq!(started().0, (other, 0), "one started meanwhile");
            drop(held);
            assert_eq!(thread_policy(0), Some((other, 0)));
            assert_eq!(thread_nice(0), Some(19));
            assert_eq!(started(), ((other, 0), 19), "one started after it");
            assert!(FifoWhile::new(0).is_none(), "no realtime priority");
            leave_realtime().expect("an ordinary thread may stay one");
        })
        .join()
        .unwrap();
    }

    /// The slice adds no reset-on-fork a thread did not have.
    #[test]
    fn a_slice_adds_no_reset_on_fork() {
        std::thread::spawn(|| {
            set_current_thread_slice_ns(300_000).expect("a slice");
            let a = current_sched_attr().expect("sched_getattr");
            assert_eq!(a.flags & SCHED_FLAG_RESET_ON_FORK, 0);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_slice_the_kernel_did_not_keep_is_an_error() {
        assert_eq!(slice_read_back(Some(300_000), 300_000), Ok(()));
        let e = slice_read_back(Some(2_800_000), 300_000).unwrap_err();
        assert!(e.contains("2800000") && e.contains("300000"), "{e}");
        assert!(slice_read_back(None, 300_000).is_err(), "unreadable");
    }

    #[test]
    fn a_slice_outside_the_kernels_range_is_refused_and_changes_nothing() {
        std::thread::spawn(|| {
            let before = current_thread_slice_ns();
            for bad in [0, MIN_SLICE_NS - 1, MAX_SLICE_NS + 1] {
                let e = set_current_thread_slice_ns(bad).unwrap_err();
                assert!(e.contains(&bad.to_string()), "{e}");
            }
            assert_eq!(current_thread_slice_ns(), before);
        })
        .join()
        .unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cpulist_range() {
        assert_eq!(parse_cpulist("0-3"), vec![0, 1, 2, 3]);
    }

    #[test]
    fn parse_cpulist_single() {
        assert_eq!(parse_cpulist("3"), vec![3]);
    }

    #[test]
    fn parse_cpulist_mixed_list_and_range() {
        assert_eq!(parse_cpulist("0,2-3"), vec![0, 2, 3]);
    }

    #[test]
    fn parse_cpulist_empty() {
        assert_eq!(parse_cpulist(""), Vec::<usize>::new());
    }

    #[test]
    fn parse_cpulist_trailing_newline_and_spaces() {
        // /sys files end with a newline; tolerate spaces too.
        assert_eq!(parse_cpulist("0-2\n"), vec![0, 1, 2]);
        assert_eq!(parse_cpulist(" 1 , 3 "), vec![1, 3]);
    }

    #[test]
    fn parse_cpulist_dedupes_and_sorts() {
        assert_eq!(parse_cpulist("3,0,3,1"), vec![0, 1, 3]);
    }

    #[test]
    fn capture_core_prefers_isolated() {
        // The cam-box case: isolcpus=3, 4 cores online → capture goes on core 3.
        assert_eq!(select_capture_core(None, &[3], &[0, 1, 2, 3]), Some(3));
    }

    #[test]
    fn capture_core_highest_isolated_when_several() {
        assert_eq!(select_capture_core(None, &[2, 3], &[0, 1, 2, 3]), Some(3));
    }

    #[test]
    fn capture_core_falls_back_to_last_online_when_no_isolated() {
        assert_eq!(select_capture_core(None, &[], &[0, 1, 2, 3]), Some(3));
    }

    #[test]
    fn capture_core_none_on_single_core_without_isolation() {
        // Single online core, nothing isolated → don't strand the box.
        assert_eq!(select_capture_core(None, &[], &[0]), None);
    }

    #[test]
    fn capture_core_honours_valid_override() {
        assert_eq!(select_capture_core(Some(2), &[3], &[0, 1, 2, 3]), Some(2));
    }

    #[test]
    fn capture_core_ignores_offline_override() {
        // An override naming a core that isn't online is ignored → derive instead.
        assert_eq!(select_capture_core(Some(9), &[3], &[0, 1, 2, 3]), Some(3));
    }

    #[test]
    fn capture_core_skips_isolated_core_that_is_not_online() {
        // An isolated entry that is not online is ignored → highest ONLINE
        // isolated core wins (core 5 is isolated but offline → use 3).
        assert_eq!(select_capture_core(None, &[3, 5], &[0, 1, 2, 3]), Some(3));
    }

    #[test]
    fn painter_cores_exclude_capture_core() {
        // issue 1198: signature gained `reserved_irq_core`. With None reserved (the
        // PREEMPT_RT path, where the IRQ sits on the capture core) the painter still
        // gets every general core, exactly as before this ticket.
        assert_eq!(
            select_painter_cores(Some(3), None, &[0, 1, 2, 3]),
            vec![0, 1, 2]
        );
    }

    #[test]
    fn painter_cores_exclude_capture_and_reserved_irq_core() {
        // issue 1198: the non-RT fleet case — painter excludes BOTH the capture core
        // (3) and the dedicated capture-IRQ core (2), leaving [0,1].
        assert_eq!(
            select_painter_cores(Some(3), Some(2), &[0, 1, 2, 3]),
            vec![0, 1]
        );
    }

    #[test]
    fn painter_cores_all_online_when_no_capture_core() {
        assert_eq!(
            select_painter_cores(None, None, &[0, 1, 2, 3]),
            vec![0, 1, 2, 3]
        );
    }

    #[test]
    fn painter_cores_fall_back_when_only_capture_core() {
        // Single-core box: can't separate, so the painter shares it.
        assert_eq!(select_painter_cores(Some(0), None, &[0]), vec![0]);
    }

    #[test]
    fn painter_cores_keep_higher_cores() {
        // issue 1198: with reserved=5 excluded too (capture=3), painter keeps the rest.
        assert_eq!(
            select_painter_cores(Some(3), Some(5), &[0, 1, 2, 3, 4, 5]),
            vec![0, 1, 2, 4]
        );
    }

    #[test]
    fn capture_irqs_finds_usb_controllers_skips_non_numeric() {
        let interrupts = "\
            CPU0       CPU1       CPU2       CPU3
  0:         15          0          0          0   IO-APIC    2-edge      timer
 16:          0          0          0          0   IO-APIC   16-fasteoi   ehci_hcd:usb1
130:       4011          0          0          0   PCI-MSI 327680-edge    xhci_hcd
131:          0          0          0          0   PCI-MSI 327681-edge    xhci_hcd:usb3
NMI:          0          0          0          0   Non-maskable interrupts
LOC:    1000000    1000000    1000000    1000000   Local timer interrupts
";
        assert_eq!(
            parse_capture_irqs(interrupts, &["xhci", "ehci", "ohci", "uvcvideo", "usb"]),
            vec![16, 130, 131]
        );
    }

    #[test]
    fn capture_irqs_matches_uvcvideo() {
        let interrupts = " 42:   10  0  0  0  PCI-MSI 1-edge  uvcvideo\n";
        assert_eq!(parse_capture_irqs(interrupts, &["uvcvideo"]), vec![42]);
    }

    #[test]
    fn capture_irqs_match_is_case_insensitive() {
        // Mixed-case keyword AND mixed-case description both fold to lowercase.
        let interrupts = " 50:  1 0 0 0  PCI-MSI 2-edge  xHCI_HCD:usb4\n";
        assert_eq!(parse_capture_irqs(interrupts, &["XhCi"]), vec![50]);
    }

    #[test]
    fn capture_irqs_empty_when_no_match() {
        let interrupts = " 0: 15 0 0 0 IO-APIC 2-edge timer\n";
        assert_eq!(
            parse_capture_irqs(interrupts, &["xhci", "usb"]),
            Vec::<u32>::new()
        );
    }

    #[test]
    fn smp_mask_isolated_core_three() {
        assert_eq!(smp_affinity_mask_hex(&[3]), "8");
    }

    #[test]
    fn smp_mask_general_cores() {
        assert_eq!(smp_affinity_mask_hex(&[0, 1, 2]), "7");
    }

    #[test]
    fn smp_mask_single_and_empty() {
        assert_eq!(smp_affinity_mask_hex(&[0]), "1");
        assert_eq!(smp_affinity_mask_hex(&[]), "0");
    }

    #[test]
    fn smp_mask_disjoint_cores() {
        assert_eq!(smp_affinity_mask_hex(&[0, 3]), "9");
    }

    #[test]
    fn smp_mask_duplicate_cores_are_idempotent() {
        // OR semantics: a repeated core sets the bit once (not XOR/ADD).
        assert_eq!(smp_affinity_mask_hex(&[3, 3]), "8");
    }

    #[test]
    fn smp_mask_ignores_out_of_range_cores() {
        // Cores >= 64 don't fit a u64 mask and are skipped (no shift overflow).
        assert_eq!(smp_affinity_mask_hex(&[0, 64, 65]), "1");
    }

    #[test]
    fn smp_affinity_mask_hex_puts_a_core_above_31_in_its_own_group() {
        assert_eq!(smp_affinity_mask_hex(&[40]), "100,00000000");
        assert_eq!(smp_affinity_mask_hex(&[0, 33]), "2,00000001");
    }

    #[test]
    fn a_cpu_mask_names_its_cores() {
        assert_eq!(parse_cpu_mask("4\n"), Some(vec![2]));
        assert_eq!(parse_cpu_mask("7"), Some(vec![0, 1, 2]));
        assert_eq!(parse_cpu_mask("80000001"), Some(vec![0, 31]));
        assert_eq!(parse_cpu_mask("100,00000000"), Some(vec![40]));
        assert_eq!(parse_cpu_mask("1,00000000,00000002"), Some(vec![1, 64]));
        for none in ["", "0", "00000000,00000000", "x", "4,", "100000000"] {
            assert_eq!(parse_cpu_mask(none), None, "{none:?}");
        }
    }

    #[test]
    fn the_unbound_workers_cores_are_the_kernels() {
        let mask = std::fs::read_to_string("/sys/devices/virtual/workqueue/cpumask").unwrap();
        let named: u32 = mask
            .chars()
            .filter_map(|c| c.to_digit(16))
            .map(u32::count_ones)
            .sum();
        assert!(named > 1, "needs a box with more than one core: {mask}");
        assert_eq!(unbound_worker_cores().unwrap().len(), named as usize);
    }

    #[test]
    fn normalize_mask_strips_zero_padding() {
        assert_eq!(normalize_affinity_mask("8"), "8");
        assert_eq!(normalize_affinity_mask("00000008"), "8");
    }

    #[test]
    fn normalize_mask_strips_comma_groups() {
        // The kernel comma-groups masks for >32 CPUs (high group first).
        assert_eq!(normalize_affinity_mask("00000000,00000008"), "8");
    }

    #[test]
    fn normalize_mask_lowercases() {
        assert_eq!(normalize_affinity_mask("FF"), "ff");
    }

    #[test]
    fn normalize_mask_zero_and_empty() {
        assert_eq!(normalize_affinity_mask("0"), "0");
        assert_eq!(normalize_affinity_mask("00000000"), "0");
        assert_eq!(normalize_affinity_mask(""), "0");
    }

    #[test]
    fn normalize_mask_round_trips_smp_hex() {
        // What we WRITE (smp_affinity_mask_hex) normalises to itself, so the
        // idempotency fast-path matches on the next ExecStartPre.
        let mask = smp_affinity_mask_hex(&[3]);
        assert_eq!(
            normalize_affinity_mask(&mask),
            normalize_affinity_mask("00000008")
        );
    }

    // --- issue 899: PREEMPT_RT detection + RT-conditional IRQ target -------------

    #[test]
    fn preempt_rt_detected_from_proc_version_token() {
        assert!(kernel_is_preempt_rt(
            "Linux version 6.8.0-rt #1 SMP PREEMPT_RT Thu ...",
            None
        ));
    }

    #[test]
    fn preempt_dynamic_is_not_preempt_rt() {
        // The stock cam-box kernel: PREEMPT_DYNAMIC must read as NON-RT (a bare
        // `PREEMPT` substring would misclassify it).
        assert!(!kernel_is_preempt_rt(
            "Linux version 6.8.0-134-generic #134-Ubuntu SMP PREEMPT_DYNAMIC ...",
            None
        ));
    }

    #[test]
    fn preempt_rt_detected_from_sys_realtime_flag() {
        assert!(kernel_is_preempt_rt("no preempt token here", Some("1\n")));
        assert!(!kernel_is_preempt_rt("no preempt token here", Some("0\n")));
        assert!(!kernel_is_preempt_rt("no preempt token here", None));
    }

    #[test]
    fn irq_target_on_rt_kernel_is_the_capture_core() {
        // RT: handler is threaded and sub-grab priority, so co-locate it on the
        // isolated core (#289 intent).
        assert_eq!(select_irq_target_cores(true, 3, &[0, 1, 2, 3]), vec![3]);
    }

    #[test]
    fn irq_target_on_non_rt_kernel_moves_off_the_grab_core() {
        // issue 899 defect 3: on a stock kernel the non-preemptible xhci handler must
        // run OFF the grab core. issue 1198 TIGHTENS this: it now goes onto ONE
        // dedicated general core (the highest non-capture core, 2) instead of all of
        // [0,1,2], so it no longer shares a core with the painter/display load.
        assert_eq!(select_irq_target_cores(false, 3, &[0, 1, 2, 3]), vec![2]);
    }

    #[test]
    fn irq_target_non_rt_single_core_falls_back_to_capture_core() {
        // A single online core (which is also the capture core) can't move the
        // IRQ off itself — never strand it on an empty mask.
        assert_eq!(select_irq_target_cores(false, 0, &[0]), vec![0]);
    }

    #[test]
    fn irq_target_non_rt_three_core_reserves_one() {
        // issue 1198: the 3-core rung — capture=2, general=[0,1]; reserve the highest
        // general core (1) for the IRQ, leaving [0] for the painter. Before 1198 this
        // returned [0,1] (all general).
        assert_eq!(select_irq_target_cores(false, 2, &[0, 1, 2]), vec![1]);
    }

    #[test]
    fn irq_target_non_rt_two_core_keeps_todays_general() {
        // issue 1198: the 2-core rung — capture=1, general=[0]; reserving the only
        // general core would strand the painter, so keep today's behaviour ([0]).
        assert_eq!(select_irq_target_cores(false, 1, &[0, 1]), vec![0]);
    }

    // --- issue 1198: dedicated capture-IRQ core (reserved-core selector) ----------

    #[test]
    fn reserved_core_is_highest_general_on_four_core_box() {
        // capture=3, general=[0,1,2] → reserve the highest general core, 2.
        assert_eq!(select_irq_reserved_core(3, &[0, 1, 2, 3]), Some(2));
    }

    #[test]
    fn reserved_core_on_three_core_box_still_reserves_one() {
        // capture=2, general=[0,1] → reserve 1, painter left with [0].
        assert_eq!(select_irq_reserved_core(2, &[0, 1, 2]), Some(1));
    }

    #[test]
    fn reserved_core_none_on_two_core_box() {
        // capture=1, general=[0] → reserving would strand the painter → None.
        assert_eq!(select_irq_reserved_core(1, &[0, 1]), None);
    }

    #[test]
    fn reserved_core_none_on_single_core_box() {
        // capture=0, general=[] → nothing to reserve → None.
        assert_eq!(select_irq_reserved_core(0, &[0]), None);
    }

    // --- issue 1198: the capture IRQ must not share a core with the painter -------

    #[test]
    fn irq_and_painter_cores_are_disjoint_on_the_fleet_1198() {
        // issue 1198 [green]: on the stock non-RT cam-box (capture=3, online=[0,1,2,3])
        // the capture-IRQ set and the painter set must NOT share a core, or the 1080p
        // #528 HDMI preview scaling on the painter cores delays the non-preemptible
        // xhci hardirq and starves URB delivery (58 fps captured vs 60 emitted).
        // Migrated from the RED commit to the new `reserved_irq_core` painter
        // signature; the disjointness assertion is unchanged.
        let online = [0usize, 1, 2, 3];
        let capture = 3usize;
        let reserved = select_irq_reserved_core(capture, &online);
        let irq = select_irq_target_cores(false, capture, &online);
        let painter = select_painter_cores(Some(capture), reserved, &online);
        assert!(
            irq.iter().all(|c| !painter.contains(c)),
            "capture IRQ {irq:?} and painter {painter:?} must be disjoint (issue 1198)"
        );
    }

    #[test]
    fn irq_and_painter_disjoint_across_rungs_and_never_empty() {
        // issue 1198: across the degradation rungs the painter and IRQ are never empty,
        // and whenever a core is reserved the two sets are disjoint.
        for online in [
            vec![0usize, 1, 2, 3],
            vec![0, 1, 2],
            vec![0, 1], // 2-core rung: reserved=None, IRQ+painter share [0], both non-empty
            vec![0, 1, 2, 3, 4, 5],
        ] {
            let capture = *online.iter().max().unwrap();
            let reserved = select_irq_reserved_core(capture, &online);
            let irq = select_irq_target_cores(false, capture, &online);
            let painter = select_painter_cores(Some(capture), reserved, &online);
            assert!(!irq.is_empty(), "irq never empty for {online:?}");
            assert!(!painter.is_empty(), "painter never empty for {online:?}");
            if reserved.is_some() {
                assert!(
                    irq.iter().all(|c| !painter.contains(c)),
                    "irq {irq:?} / painter {painter:?} overlap for {online:?}"
                );
            }
        }
    }

    // --- issue 899 defect 2: per-thread realtime policy decision -----------------

    #[test]
    fn capture_emit_role_is_raised_to_fifo_90() {
        // The capture + NDI-emit hot path runs SCHED_FIFO at prio 90 (matching the
        // pre-899 grab priority) — per-thread, not via the retired process-wide policy.
        assert_eq!(realtime_fifo_priority(RtThreadRole::CaptureEmit), Some(90));
        assert_eq!(
            realtime_fifo_priority(RtThreadRole::CaptureEmit),
            Some(CAPTURE_FIFO_PRIORITY)
        );
    }

    #[test]
    fn auxiliary_role_stays_sched_other() {
        // The whole point of issue 899 defect 2: painter/display/intercom/NDI/tokio
        // workers must NOT be FIFO. None = keep the process default SCHED_OTHER. This is
        // exactly the process-wide FIFO-50-on-every-thread regression the ticket removes.
        assert_eq!(realtime_fifo_priority(RtThreadRole::Auxiliary), None);
    }

    #[test]
    fn only_the_capture_emit_role_gets_realtime_fifo() {
        // A strict split: exactly the CaptureEmit role is raised, nothing else.
        for role in [RtThreadRole::CaptureEmit, RtThreadRole::Auxiliary] {
            let is_fifo = realtime_fifo_priority(role).is_some();
            assert_eq!(is_fifo, matches!(role, RtThreadRole::CaptureEmit));
        }
    }

    #[test]
    fn capture_emit_policy_word_carries_reset_on_fork_and_is_fifo() {
        // issue 899: the capture+emit raise runs on a tokio WORKER thread; a bare
        // SCHED_FIFO policy is INHERITED across clone(), so the NDI SDK / blocking
        // threads that worker later spawns come up FIFO 90 too (measured: 19 vs 1
        // FIFO threads on cam2, nondeterministic). SCHED_RESET_ON_FORK (0x40000000)
        // makes those children fall back to SCHED_OTHER while this thread keeps FIFO.
        let w = capture_emit_sched_policy_word();
        assert!(
            w & 0x4000_0000 != 0,
            "policy word must carry SCHED_RESET_ON_FORK so spawned threads stay SCHED_OTHER (got {w:#x})"
        );
        assert_eq!(
            w & 0xff,
            1,
            "policy word low byte must be SCHED_FIFO (1), got {w:#x}"
        );
    }

    #[test]
    fn capture_emit_policy_word_matches_libc_constants() {
        // The pure decision uses plain numeric literals (no libc) so a std-only replica
        // can mirror it under Tier-0; this ties those literals to the real libc values,
        // so a platform where they ever differed would fail loudly here on CI rather than
        // silently raising the wrong policy.
        assert_eq!(
            capture_emit_sched_policy_word(),
            libc::SCHED_FIFO | libc::SCHED_RESET_ON_FORK,
            "pure policy word must equal libc SCHED_FIFO | SCHED_RESET_ON_FORK"
        );
    }

    /// vstack#30: a thread started inside `run_on_cores` runs on those cores, the caller gets its
    /// own cores back, and empty cores leave everything as it is.
    #[test]
    fn a_thread_started_on_named_cores_keeps_them_and_the_caller_gets_its_own_back() {
        let own = current_thread_cores().expect("own cores");
        // the same mask as the kernel reports for this thread
        let status = std::fs::read_to_string("/proc/thread-self/status").unwrap();
        let listed = status
            .lines()
            .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
            .unwrap();
        assert_eq!(own, parse_cpulist(listed.trim()));
        assert!(!own.is_empty());
        let one = vec![*own.last().unwrap()];
        let (inside, child) = run_on_cores(&one, || {
            let inside = current_thread_cores();
            let child = std::thread::spawn(current_thread_cores).join().unwrap();
            (inside, child)
        });
        assert_eq!(
            inside.as_deref(),
            Some(&one[..]),
            "the caller runs on them meanwhile"
        );
        assert_eq!(
            child.as_deref(),
            Some(&one[..]),
            "a thread it starts inherits them"
        );
        assert_eq!(
            current_thread_cores(),
            Some(own.clone()),
            "the caller's own come back"
        );
        let same = run_on_cores(&[], current_thread_cores);
        assert_eq!(same, Some(own.clone()), "no cores: nothing changes");
        assert_eq!(
            run_on_cores(&one, || 7),
            7,
            "the closure's value comes back"
        );
        let unwound = std::panic::catch_unwind(|| run_on_cores(&one, || panic!("inside")));
        assert!(unwound.is_err());
        assert_eq!(
            current_thread_cores(),
            Some(own.clone()),
            "restored on a panic too"
        );
        // a core past the kernel's set size is refused, never a panic
        let past = libc::CPU_SETSIZE as usize;
        assert_eq!(
            run_on_cores(&[past], current_thread_cores),
            Some(own.clone())
        );
        assert_eq!(run_on_cores(&[100_000], current_thread_cores), Some(own));
    }
}
