/* camera-box issue 1387 slice 3: the C ABI of the JPEG XS SENDER (jxs/send-ffi).
 *
 * A thin C face over camera_box::jxs_send (the SAME sender the cambox runs): the picture is copied
 * into one of three reusable planar pictures, coded by SVT-JPEG-XS (latency profile, 16-line slices)
 * on two sender threads, each slice put on the wire the moment it is coded (UDP GSO, the 16-byte
 * camera-box header), and the bpp follows the receiver's once-a-second report (auto bpp). Linux
 * only. Written by hand; tests/abi.rs in this crate compiles it with the system C compiler and
 * pins every size, offset and function name against the Rust side.
 *
 * The library is carried inside the jxs-recv-ffi static library (libjxs_recv_ffi.a): DistroAV
 * links ONE Rust archive (two would each carry std, camera-box and a second SVT-JPEG-XS).
 *
 * Threading: one sender is used from one thread at a time (open, send_frame, get_stats and close
 * may run on different threads, never at once). send_frame never blocks: it copies the picture
 * and returns.
 */
#ifndef CAMERA_BOX_JXS_SEND_H
#define CAMERA_BOX_JXS_SEND_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Bumped on any change of a struct or a signature below. */
#define CBJXS_SEND_ABI_VERSION 6u /* 2: cbjxs_send_config.pace_mbps, the stats' pace + wire time;
                                   * 3: pace_mbps 0 = AUTOMATIC from the receiver's link, the stats'
                                   * pace_source + both links;
                                   * 4: cbjxs_send_config.resend_hold_ms + resend_cap (vstack#38,
                                   * were reserved2; 0 = off, the size is unchanged);
                                   * 5: cbjxs_send_config.send_slice_100us (vstack#45, was
                                   * reserved; 0 = the kernel's own), send_fifo_prio, send_nice
                                   * and reserved[6] at the end (0 = as before): 32 -> 40 bytes;
                                   * 6: cbjxs_send_config.datagram_len (vstack#58, was
                                   * reserved[0..2]; 0 = 1472 as before), the config's size
                                   * unchanged; cbjxs_send_stats' jumbo fields at the end */

/* cbjxs_send_stats.jumbo_state (vstack#58): jumbo not permitted, permitted but at 1472, at 8972. */
#define CBJXS_SEND_JUMBO_OFF 0u
#define CBJXS_SEND_JUMBO_TRY 1u
#define CBJXS_SEND_JUMBO_ON 2u
/* cbjxs_send_stats.jumbo_down_reason (vstack#58): why the link last went back to 1472. */
#define CBJXS_SEND_JUMBO_DOWN_NONE 0u
#define CBJXS_SEND_JUMBO_DOWN_PROBE_LOST 1u    /* a probe got no answer within 1 s */
#define CBJXS_SEND_JUMBO_DOWN_SEND_REFUSED 2u  /* the kernel refused a jumbo send (EMSGSIZE/EINVAL) */
#define CBJXS_SEND_JUMBO_DOWN_LOSS 3u          /* more lost slices than at 1472 */

/* cbjxs_send_stats.pace_source: where the window's pace came from (issue 1387). */
#define CBJXS_SEND_PACE_LINE_RATE 0u     /* the receiver's link is as fast as the sender's */
#define CBJXS_SEND_PACE_FIXED 1u         /* cbjxs_send_config.pace_mbps above 0 */
#define CBJXS_SEND_PACE_RECEIVER_LINK 2u /* 90 % of the receiver's slower link (its report): the
                                         * frame spread is not under it */
#define CBJXS_SEND_PACE_START_SPREAD 3u  /* no receiver link known yet: the frame spread */
#define CBJXS_SEND_PACE_CONGESTION 4u    /* the automatic pace lowered by the path's congestion */
#define CBJXS_SEND_PACE_FRAME_SPREAD 5u  /* a slower receiver: each frame spread over half its
                                         * interval (vstack #18) */

/* cbjxs_send_stats.path_state: the path as the delay-based congestion control judged it last. */
#define CBJXS_SEND_PATH_UNKNOWN 0u
#define CBJXS_SEND_PATH_CLEAN 1u
#define CBJXS_SEND_PATH_HOLD 2u
#define CBJXS_SEND_PATH_OVERUSE 3u

/* cbjxs_send_picture.format: the picture's memory layout. JPEG XS codes 4:2:0, 4:2:2 and 4:4:4 as
 * they are; NV12 is 4:2:0 with U and V interleaved in plane 1 (split on the copy). */
#define CBJXS_SEND_I420 1u
#define CBJXS_SEND_I422 2u
#define CBJXS_SEND_I444 3u
#define CBJXS_SEND_NV12 4u

/* cbjxs_send_set_log levels. */
#define CBJXS_SEND_LOG_ERROR 1
#define CBJXS_SEND_LOG_WARN 2
#define CBJXS_SEND_LOG_INFO 3

typedef struct cbjxs_sender cbjxs_sender;

typedef struct cbjxs_send_config {
	const char *target; /* "host:port", IPv4 */
	const char *cores;  /* the encoder's cores as a cpulist ("4-7"); NULL or "" = the cores
	                     * the thread calling cbjxs_send_open may run on (its taskset, vstack#43;
	                     * open from a thread with the intended mask), every online core only
	                     * when that mask cannot be read */
	uint32_t emit_fps;  /* the caller's frame rate: at 30 or below every frame goes, above it only
	                     * the frames on the 30 fps grid of the genlock timecode */
	uint8_t stream_id;  /* the wire's camera id (a stream outside the CAM range, e.g. 100) */
	uint8_t bpp_min;    /* the automatic bpp's floor, 0 = 4 */
	uint8_t bpp_max;    /* its ceiling, 0 = 8, at most 12; min == max = that bpp, fixed (auto off) */
	/* ABI 5 (vstack#45, was reserved): the packet thread's (jxs-send) EEVDF slice in 0.1 ms,
	 * 0 = the kernel's own, 1..255 = 0.1..25.5 ms. A short slice lets the thread preempt on
	 * waking, so a paced burst waits less on a loaded run queue; it gives no more CPU and needs no
	 * privilege (Linux >= 6.12; an older kernel or a refusal is a WARN, the link still opens).
	 * Start at 3 (0.3 ms). Applies only while jxs-send is not SCHED_FIFO (send_fifo_prio). */
	uint8_t send_slice_100us;
	/* The send pacing in Mb/s of Ethernet wire (payload + 66 bytes per datagram). 0 = AUTOMATIC
	 * (ABI 3): when the receiver's link (its report) is slower than the sender's own link, each
	 * frame spread over 80 % of its interval, never over 90 % of that link (vstack #18, #23), else line
	 * rate; half the interval until the first report names a link. 100..100000 =
	 * that rate, fixed (an override). Paced slices go at most 16 datagrams per send. */
	uint32_t pace_mbps;
	/* ABI 4 (vstack#38): resend lost datagrams to a receiver that holds its frames for a reserve.
	 * resend_hold_ms = that receiver's reserve (cbjxs_set_hold_ms on the receiver, the same
	 * value), 0 = OFF (the default: no history is kept and every request is ignored), at most
	 * 1000 (more fails the open). The sender then keeps the last frames that reserve needs and
	 * answers the receiver's requests: the original datagrams, at most 4 per send, on the same pace
	 * as the live sends, ahead of the live sends still queued. resend_cap = the most datagrams
	 * resent for one frame, 0 = 64, at most 4096 (more fails the open); resends also take at most 10 % of the pace per second (of
	 * 1 Gb/s while unpaced). The status line counts resend_requests, resent, resend_missed,
	 * resend_capped and resend_fails. vstack#117: the sender also holds as many pictures as whole
	 * frame intervals fit in the reserve, 3 to 8 (800 ms = 8, ~6 MB each at 1080p), so a stall of
	 * the calling process up to that many intervals costs latency inside the receiver's pin instead
	 * of dropped_busy frames. */
	uint16_t resend_hold_ms;
	uint16_t resend_cap;
	/* ABI 5 (vstack#45): SCHED_FIFO for the sender threads (jxs-feed, jxs-open and the encoder's
	 * library threads inherit it, jxs-send takes it with reset-on-fork), 0 = SCHED_OTHER, 1..89 (below
	 * the capture's 90; more fails the open). Needs CAP_SYS_NICE or an RLIMIT_RTPRIO of at least
	 * that priority on the process (the box's unit grants it); refused = a WARN, the threads stay
	 * SCHED_OTHER and jxs-send takes send_slice_100us as its fallback. */
	uint8_t send_fifo_prio;
	/* ABI 5 (vstack#45): jxs-send's nice (setpriority on the thread), 0 = unchanged, -20..19
	 * (outside fails the open). Lowering it needs RLIMIT_NICE or CAP_SYS_NICE on the process (the
	 * box grants it); refused = one WARN, the link still opens. Set before the slice. */
	int8_t send_nice;
	/* ABI 6 (vstack#58, was reserved[0..2]): the PERMISSION to try jumbo datagrams. 0 or 1472 =
	 * 1472 only (a 1500-byte MTU, as before; no probe is ever sent). 8972 = the link may run
	 * 8972-byte datagrams (a 9000-byte MTU) but only while a probe of that size, sent with the
	 * don't-fragment bit, reaches the receiver and is answered: at the start, every 10 s on
	 * jumbo; it drops back to 1472 on its own on an unanswered probe, a refused send (EMSGSIZE)
	 * or more loss than at 1472 (cbjxs_send_stats.jumbo_*). Anything else fails the open. The
	 * receiver needs no setting: it takes both sizes at any time. One back-to-back send never
	 * carries more wire bytes than at 1472 (Dante shares the link). Fewer, bigger datagrams cut
	 * the packet rate a receiver NIC takes (camera-box#1543). */
	uint16_t datagram_len;
	uint8_t reserved[4];
} cbjxs_send_config;

typedef struct cbjxs_send_picture {
	uint32_t format; /* CBJXS_SEND_* */
	uint32_t width;
	uint32_t height;
	uint32_t reserved;
	/* Y, U, V (NV12: Y, UV, plane 2 unused). Read during the call only. */
	const uint8_t *planes[3];
	uint32_t strides[3]; /* bytes per row of each plane */
	uint32_t reserved2;
	/* The genlock wall-clock timecode: 100 ns since the Unix epoch (the stamp an NDI sender puts
	 * on the same frame). */
	int64_t timecode_100ns;
} cbjxs_send_picture;

/* One 5 s status window of the sender (the same counters the cambox logs as its
 * `jxs send: fps= ...` line). */
typedef struct cbjxs_send_stats {
	uint64_t seq; /* 1, 2, 3 ... one per window */
	double window_s;
	uint64_t frames; /* sent whole */
	uint64_t bytes;  /* codestream bytes */
	uint64_t dropped_busy; /* every picture in use */
	uint64_t send_errors;
	uint64_t encode_errors; /* not coded or not sent whole, a refused picture included */
	uint64_t reports;       /* receiver reports read */
	double encode_ms_avg;   /* picture handed over -> its last packet sent */
	double encode_ms_max;
	double first_slice_ms_avg; /* picture copied -> its first packet sent */
	double copy_ms_avg;        /* the copy inside cbjxs_send_frame */
	double copy_ms_max;
	double report_age_s; /* since the last receiver report, -1 = never one */
	uint32_t bpp;        /* the bpp of the frames that went out last */
	uint8_t auto_bpp;    /* 1 = automatic */
	uint8_t reserved[3];
	uint32_t pace_mbps;   /* the pacing the window ended at, 0 = line rate */
	uint32_t pace_source; /* CBJXS_SEND_PACE_* (ABI 3; was reserved) */
	double wire_ms_avg; /* a whole frame's first send -> its last send returned */
	double wire_ms_max;
	uint32_t rx_link_mbps;  /* ABI 3: the receiver's link from its last report, 0 = unknown */
	uint32_t own_link_mbps; /* ABI 3: the sender's own link, 0 = unknown */
	uint32_t path_state;     /* ABI 3: CBJXS_SEND_PATH_* */
	uint32_t congestion_pct; /* ABI 3: the congestion control's pace factor, percent (0 = none yet) */
	uint32_t queue_delay_us; /* ABI 3: the receiver's newest queuing delay, UINT32_MAX = none */
	uint32_t reserved3;
	uint64_t fec_sent;     /* ABI 3: FEC parity datagrams sent (one per 12 of a slice) */
	uint64_t fec_repaired; /* ABI 3: datagrams the receiver's reports say its FEC rebuilt */
	/* ABI 6 (vstack#58): the datagram size in force at the window's end (1472 or 8972), the
	 * jumbo state (CBJXS_SEND_JUMBO_*), and since the link opened: switches to 8972 and back,
	 * probes sent and answered, the newest down's reason (CBJXS_SEND_JUMBO_DOWN_*). */
	uint32_t datagram_len;
	uint32_t jumbo_state;
	uint64_t jumbo_ups;
	uint64_t jumbo_downs;
	uint64_t probes_sent;
	uint64_t probes_answered;
	uint32_t jumbo_down_reason;
	uint32_t reserved4;
	uint64_t jumbo_down_probe_lost;   /* ABI 6: downs per reason since the link opened */
	uint64_t jumbo_down_send_refused; /* (jumbo_downs is their sum) */
	uint64_t jumbo_down_loss;
} cbjxs_send_stats;

typedef void (*cbjxs_send_log_fn)(int level, const char *message);

/* CBJXS_SEND_ABI_VERSION of the linked library. */
uint32_t cbjxs_send_abi_version(void);

/* Route the sender's own log lines (link ON, encoder open, every bpp step, the encoder-wedge
 * alarm, its 5 s status line) to fn, INFO and above, one NUL-terminated line per call, from any
 * of the sender's threads. NULL stops the forwarding. Returns 1 when the forwarding is in place,
 * 0 when the process already has another Rust log subscriber (then nothing is forwarded). */
int cbjxs_send_set_log(cbjxs_send_log_fn fn);

/* Start a sender (its socket and its two threads). NULL on failure, with the reason in err
 * (always NUL-terminated when err_len > 0). */
cbjxs_sender *cbjxs_send_open(const cbjxs_send_config *cfg, char *err, size_t err_len);

/* Hand one picture over. 1 = copied and queued; 0 = not taken (every picture in use, counted as
 * dropped_busy; or a frame off the 30 fps grid, never counted); -1 = refused (an unknown format,
 * a geometry the format cannot take, a NULL plane or a stride shorter than its row; counted as an
 * encode error, cbjxs_send_take_error names it); -2 = a NULL argument or an internal failure (a
 * panic inside the library: the sender is unusable from then on; close it). */
int cbjxs_send_frame(cbjxs_sender *tx, const cbjxs_send_picture *pic);

/* 1 = *out holds a status window not handed out before, 0 = none new (out untouched), -1 = NULL. */
int cbjxs_send_get_stats(cbjxs_sender *tx, cbjxs_send_stats *out);

/* The newest error since the last call, NUL-terminated into buf. Returns the bytes written
 * without the NUL, 0 = none. */
size_t cbjxs_send_take_error(cbjxs_sender *tx, char *buf, size_t len);

/* Stop the threads (bounded: at most ~2 s for a wedged codec call) and free everything (NULL is a
 * no-op). */
void cbjxs_send_close(cbjxs_sender *tx);

#ifdef __cplusplus
}
#endif

#endif /* CAMERA_BOX_JXS_SEND_H */
