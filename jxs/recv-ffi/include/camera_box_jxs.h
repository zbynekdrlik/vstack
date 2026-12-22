/* camera-box issue 1387 slice 2: the C ABI of the JPEG XS receiver (jxs/recv-ffi).
 *
 * A thin C face over camera_box::jxs_recv::JxsReceiver, the SAME receive loop jxs-recv-probe runs:
 * UDP reassembly, slice-wise SVT-JPEG-XS decode, concealment of a lost slice from the previous
 * frame, and the 32-byte receiver report back to the sender once a second (the cambox's automatic
 * bpp climbs only on it). Linux only. Written by hand; tests/it/abi.rs in this crate compiles it with
 * the system C compiler and pins every size, offset and function name against the Rust side.
 *
 * Threading: one receiver is used from one thread at a time (open, next_frame, stats and close may
 * run on different threads, never at once). Every call is bounded: next_frame never waits longer
 * than its timeout plus one frame's decode.
 */
#ifndef CAMERA_BOX_JXS_H
#define CAMERA_BOX_JXS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Bumped on any change of a struct or a signature below. */
#define CBJXS_ABI_VERSION 10u /* 3: cbjxs_stats.link_mbps + fec_repaired; 4: cbjxs_set_late_ms (issue 1387);
                              * 5: cbjxs_stats.decoder_opens (was reserved2, vstack #20);
                              * 6: cbjxs_set_decoder_cores (vstack#30);
                              * 7: cbjxs_set_hold_ms, cbjxs_take_hold_stats (vstack#38);
                              * 8: cbjxs_set_sender, cbjxs_stats.foreign_sender (vstack#47);
                              * 9: cbjxs_stats.jumbo_dgrams + probes (vstack#58);
                              * 10: cbjxs_take_window_line (vstack#124) */

/* cbjxs_frame.chroma (ABI 2, issue 1387 slice 3: the strih program reaches the stream as 4:2:0).
 * The same numbers as the sender's CBJXS_SEND_I420 / _I422 / _I444. */
#define CBJXS_CHROMA_420 1u /* U and V: (width / 2) x (height / 2) */
#define CBJXS_CHROMA_422 2u /* U and V: (width / 2) x height (a cambox) */
#define CBJXS_CHROMA_444 3u /* U and V: width x height */

typedef struct cbjxs_receiver cbjxs_receiver;

/* One decoded frame: planar 8 bit of `chroma`, BT.709 limited range.
 * The plane pointers stay valid until the next cbjxs_next_frame or cbjxs_close on the receiver. */
typedef struct cbjxs_frame {
	uint32_t width;
	uint32_t height;
	const uint8_t *y;
	const uint8_t *u;
	const uint8_t *v;
	uint32_t y_stride;  /* bytes per luma row (= width) */
	uint32_t uv_stride; /* bytes per chroma row (width / 2, or width at 4:4:4) */
	/* The sender's genlock timecode: 100 ns since the Unix epoch (the same stamp its NDI frame
	 * carries). x 100 = the wall-clock epoch nanoseconds libobs' genlock FIFO expects. */
	int64_t timecode_100ns;
	/* Kernel receive time of the first / last datagram and the decode time (100 ns, epoch). */
	int64_t first_arrival_100ns;
	int64_t last_arrival_100ns;
	int64_t decoded_at_100ns;
	uint32_t lost_slices; /* slices concealed from the previous frame */
	uint8_t camera_id;
	uint8_t chroma; /* CBJXS_CHROMA_* */
	uint8_t reserved[2];
} cbjxs_frame;

/* Counters since the receiver opened. */
typedef struct cbjxs_stats {
	uint64_t frames; /* decoded (concealed ones included) */
	uint64_t concealed_frames;
	uint64_t lost_slices;
	uint64_t undecodable_frames;
	uint64_t datagrams;
	uint64_t bytes; /* payload bytes of the taken camera */
	uint64_t duplicate;
	uint64_t stale;
	uint64_t malformed;
	uint64_t resyncs;
	uint64_t foreign; /* datagrams of another camera id */
	uint64_t reports_sent;
	uint64_t report_errors;
	uint64_t header_changes; /* picture header changes (sender bpp changes; a header seen before
	                          * reuses its decoder, vstack #20) */
	uint64_t dropped_unread; /* decoded frames the caller did not take in time */
	uint8_t camera_id;       /* the camera being taken, 0 = none heard yet */
	uint8_t reserved[7];
	/* ABI 3: the speed of the link the slices arrive on (Mb/s, 0 = unknown), sent to the sender
	 * in every report so it paces to it (issue 1387). */
	uint32_t link_mbps;
	uint32_t decoder_opens; /* decoders opened from a whole frame (was reserved, 0 before vstack #20):
	                         * a swap back to a recently seen bpp opens none */
	uint64_t fec_repaired; /* ABI 3: datagrams the FEC parity rebuilt (issue 1387) */
	uint64_t foreign_sender; /* ABI 8 (vstack#47): datagrams from another address than the one
	                          * cbjxs_set_sender declared, dropped before anything else reads them */
	/* ABI 9 (vstack#58): the receiver takes 1472- and 8972-byte datagrams at any time with no
	 * setting (it reads each datagram's size from its offsets); the sender runs 8972 only after a
	 * jumbo probe this receiver answered (cbjxs_send_config.datagram_len of the sender). */
	uint64_t jumbo_dgrams; /* datagrams longer than 1472: the sender runs jumbo */
	uint64_t probes;       /* the sender's jumbo probes answered */
} cbjxs_stats;

/* ABI 7 (vstack#38): what the receiver's hold did. */
typedef struct cbjxs_hold_stats {
	uint32_t hold_ms;            /* the reserve in ms, 0 = no hold */
	uint32_t max_missing_dgrams; /* the most datagrams one frame missed from its own sending (after
	                              * FEC; a slice of which nothing came counts the frame's mean per
	                              * slice) since the last cbjxs_take_hold_stats, held or not; the
	                              * first frame after the open or a resync is left out (it may be
	                              * joined mid-way), and a frame of which nothing came is in
	                              * frames_skipped instead */
	/* since the receiver opened: */
	uint64_t asked_datagrams; /* datagrams asked for the first time (the raw loss FEC left) */
	uint64_t asked_slices;    /* whole slices asked for the first time (their size unknown) */
	uint64_t asked_again;     /* slices asked for again (round 2) */
	uint64_t recovered;       /* datagrams that came after they were asked for, while their frame
	                           * was still held */
	uint64_t too_late;        /* slices still missing at the deadline: concealed */
	uint64_t requests_sent;   /* request datagrams sent to the sender */
	uint64_t frames_skipped;  /* frames of which no datagram came (lost whole, or never sent:
	                           * the sender's dropped_busy looks the same here) */
} cbjxs_hold_stats;

/* CBJXS_ABI_VERSION of the linked library. */
uint32_t cbjxs_abi_version(void);

/* Listen on UDP 0.0.0.0:port (0 = any free port). camera = the CAM<N> id to take (0 = the first
 * heard); max_bpp = the highest bpp this receiver takes, sent in every report (0 = no limit).
 * NULL on failure, with the reason in err (always NUL-terminated when err_len > 0). */
cbjxs_receiver *cbjxs_open(uint16_t port, uint8_t camera, uint8_t max_bpp, char *err, size_t err_len);

/* The bound UDP port (0 for NULL). */
uint16_t cbjxs_local_port(const cbjxs_receiver *rx);

/* Wait up to timeout_ms for the next decoded frame.
 * 1 = *out filled, 0 = none in time, -1 = a socket error (cbjxs_take_error names it; close and
 * reopen), -2 = a NULL argument or an internal failure (a panic inside the library: the receiver
 * is unusable from then on; close it).
 * A lost slice is concealed with the same slice of the last good picture, so every frame returned
 * is whole: no region is ever left black or zero. A frame that cannot be concealed (a lost slice
 * with no earlier picture, a corrupt slice) is never returned; the caller keeps showing its last
 * picture. lost_slices counts the concealed slices. */
int cbjxs_next_frame(cbjxs_receiver *rx, uint32_t timeout_ms, cbjxs_frame *out);

/* Change the highest bpp this receiver takes (0 = no limit). The next report carries it; the
 * socket, the decoder and the report sequence stay, so the sender steps at once (a receiver cap).
 * 0 = done, -1 = NULL. */
int cbjxs_set_max_bpp(cbjxs_receiver *rx, uint8_t max_bpp);

/* Change the bound past which a decoded frame counts as late in the report (ms after its
 * timecode). Like the bpp cap: the socket, the decoder and the report sequence stay.
 * 0 = done, -1 = NULL. */
int cbjxs_set_late_ms(cbjxs_receiver *rx, uint32_t late_ms);

/* The cores the decoder's library threads run on, as a cpulist ("8-11", "8,9"); NULL or "" = the
 * thread that calls cbjxs_next_frame keeps them on its own cores. It takes effect at the next
 * decoder open (call it right after cbjxs_open): a decoder already open, or kept for a bpp level
 * seen before, keeps its threads where they are. That thread's own cores never change. Cores the
 * kernel refuses (outside the process's cpuset) leave the decoder on the thread's own cores.
 * 0 = done, -1 = NULL rx, -2 = not a cpulist of cores below 1024, the setting unchanged
 * (cbjxs_take_error names it). (ABI 6, vstack#30) */
int cbjxs_set_decoder_cores(cbjxs_receiver *rx, const char *cores);

/* ABI 7 (vstack#38): hold each frame up to hold_ms past its own arrival span for the sender to
 * resend what is missing, instead of concealing it at once. 0 = OFF (the default: today's
 * receiver exactly), at most 1000. Only before the first datagram arrives (call it right after
 * cbjxs_open): the reserve never changes while frames flow. A frame with nothing missing is
 * returned at once unless an older frame is still held (frames come out in order); one with a gap at the latest at its first datagram's arrival + one frame
 * interval (33.3 ms) + hold_ms + its decode, so the caller's hold after decoding (the genlock
 * pin) must cover that for the output time to stay constant. The sender must run the same
 * reserve (cbjxs_send_config.resend_hold_ms); an old sender ignores the requests and every gap is
 * concealed at the deadline. Requests go to the address the slices come from.
 * 0 = done, -1 = NULL rx, -2 = over 1000 or a datagram already came, the setting unchanged
 * (cbjxs_take_error names it). */
int cbjxs_set_hold_ms(cbjxs_receiver *rx, uint32_t hold_ms);

/* ABI 8 (vstack#47): take datagrams only from this sender, a dotted IPv4 address ("10.0.0.5",
 * any source port; blanks around it are ignored); NULL, "" or only blanks = from anyone (the
 * default: today's receiver). A datagram from
 * another address is dropped before the camera id, the FEC, the hold or any other counter reads
 * it, counted in cbjxs_stats.foreign_sender (and foreign_sender= on the window line), and that
 * host never gets a report or a resend request. Callable at any time: it applies from the next
 * datagram; what a refused address set is forgotten (the report target, and the camera id it
 * locked when cbjxs_open took camera 0, and its open frames, which go through the decoder), so
 * the declared sender's camera is taken next.
 * 0 = done, -1 = NULL rx, -2 = not an IPv4 address (0.0.0.0 included), the setting unchanged
 * (cbjxs_take_error names it), or a receiver a panic made unusable (as cbjxs_next_frame: close
 * it). */
int cbjxs_set_sender(cbjxs_receiver *rx, const char *ipv4);

/* ABI 7: the hold's counters into *out; max_missing_dgrams restarts with every call.
 * 0 = done, -1 = a NULL argument. */
int cbjxs_take_hold_stats(cbjxs_receiver *rx, cbjxs_hold_stats *out);

/* The kernel's effective receive buffer of the socket in bytes (SO_RCVBUF as the kernel reports
 * it, capped by net.core.rmem_max); -1 for NULL or an unreadable value. */
int64_t cbjxs_recv_buffer_bytes(const cbjxs_receiver *rx);

/* 0 = *out filled, -1 = a NULL argument. */
int cbjxs_get_stats(const cbjxs_receiver *rx, cbjxs_stats *out);

/* The newest error (socket or decoder) since the last call, NUL-terminated into buf. Returns the
 * bytes written without the NUL, 0 = none. */
size_t cbjxs_take_error(cbjxs_receiver *rx, char *buf, size_t len);

/* ABI 10 (vstack#124): the receiver's status line of its last finished 5 s window, once, the
 * same "jxs recv: ..." line jxs-recv-probe prints: per window the frames' stamp to decoded
 * (latency_ms_p50/p99/max), stamp to first datagram (first_arrival_ms_p50/max) and first to last
 * datagram (spread_ms_p50/max), with the window's counters.
 * - Stamp to first datagram: the sender's capture to its send (encode, pacing), the network, and
 *   the offset between the two hosts' clocks.
 * - Stamp to decoded: all of that, the frame's spread, a held frame's resend wait, this
 *   receiver's own thread picking the packets up, the time they waited until this receiver's
 *   caller came back into cbjxs_next_frame (decoding runs inside that call, on the caller's
 *   thread), and the decode.
 * NUL-terminated into buf, cut at a character boundary when it does not fit (2048 bytes hold the
 * whole line; a shorter buffer still takes the line, and len 1 writes only the NUL and returns 0).
 * Returns the bytes written without the NUL, 0 = no new window, a NULL rx or buf, len 0 or a
 * receiver a panic made unusable (none of these take the line). The window rolls on the
 * receiver's own thread, which the first cbjxs_next_frame starts. One line is kept: a window not
 * taken before the next one ends is lost, so call it after each cbjxs_next_frame on the polling
 * thread (a timer must run well under 5 s), and log what it returns. */
size_t cbjxs_take_window_line(cbjxs_receiver *rx, char *buf, size_t len);

/* Close the socket and free everything (NULL is a no-op). */
void cbjxs_close(cbjxs_receiver *rx);

#ifdef __cplusplus
}
#endif

#endif /* CAMERA_BOX_JXS_H */
