/* Issue 1387 -- see jxs_shim.h. */
#include "jxs_shim.h"

#include <SvtJpegxsDec.h>
#include <SvtJpegxsEnc.h>
#include <pthread.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

/* vstack#35, the vendored thread patch (SvtThreads.c, Linux only): the threads the calling
 * thread creates. Elsewhere nothing is recorded and the pool's CPU reads unavailable. */
#if defined(__linux__)
extern void svt_jxs_thread_record_begin(pthread_t* buf, size_t cap);
extern size_t svt_jxs_thread_record_end(void);
#else
static void svt_jxs_thread_record_begin(pthread_t* buf, size_t cap) {
    (void)buf;
    (void)cap;
}
static size_t svt_jxs_thread_record_end(void) { return 0; }
#endif

/* The library's per-process setup (its run-time CPU dispatch tables, filled by the first
 * encoder/decoder init through a plain static "first call" flag) is not thread-safe: two inits
 * at once race on it (seen as "Pointer ... is set before!" on stdout). Serialize every init. */
static pthread_mutex_t cbjxs_init_lock = PTHREAD_MUTEX_INITIALIZER;

struct cbjxs_enc {
    svt_jpeg_xs_encoder_api_t api;
    /* vstack#35: the CPU clock of every library thread this encoder's init created. Valid until
     * cbjxs_enc_close joins the threads; nclocks < 0 = unavailable (more threads than the array,
     * or a clock id the kernel refused). */
    clockid_t clocks[CBJXS_MAX_POOL_THREADS];
    int32_t nclocks;
};

struct cbjxs_dec {
    svt_jpeg_xs_decoder_api_t api;
};

/* The library logs to stderr by default; camera-box logs through tracing and owns the journal. */
static void cbjxs_quiet_log(void* context, SvtLogLevel level, const char* tag, const char* fmt, va_list args) {
    (void)context;
    (void)level;
    (void)tag;
    (void)fmt;
    (void)args;
}

static void cbjxs_install_quiet_log(void) {
    /* A no-op after the first call (documented in SvtJpegxs.h), so calling it per open is safe. */
    svt_jpeg_xs_set_log_callback(cbjxs_quiet_log, NULL);
}

int32_t cbjxs_chroma_of_format(uint32_t format) {
    switch (format) {
    case COLOUR_FORMAT_PLANAR_YUV420:
        return (int32_t)CBJXS_CHROMA_420;
    case COLOUR_FORMAT_PLANAR_YUV422:
        return (int32_t)CBJXS_CHROMA_422;
    case COLOUR_FORMAT_PLANAR_YUV444:
        return (int32_t)CBJXS_CHROMA_444;
    default:
        return -1;
    }
}

static int cbjxs_colour_format(uint32_t chroma, ColourFormat_t* out) {
    switch (chroma) {
    case CBJXS_CHROMA_420:
        *out = COLOUR_FORMAT_PLANAR_YUV420;
        return 1;
    case CBJXS_CHROMA_422:
        *out = COLOUR_FORMAT_PLANAR_YUV422;
        return 1;
    case CBJXS_CHROMA_444:
        *out = COLOUR_FORMAT_PLANAR_YUV444;
        return 1;
    default:
        return 0;
    }
}

int32_t cbjxs_enc_open(const cbjxs_enc_settings* s, cbjxs_enc** out, uint32_t* bytes_per_frame) {
    if (!s || !out || !bytes_per_frame) return (int32_t)SvtJxsErrorBadParameter;
    *out = NULL;
    ColourFormat_t colour;
    if (!cbjxs_colour_format(s->chroma, &colour)) return (int32_t)SvtJxsErrorBadParameter;
    cbjxs_install_quiet_log();
    cbjxs_enc* e = (cbjxs_enc*)calloc(1, sizeof(*e));
    if (!e) return (int32_t)SvtJxsErrorInsufficientResources;
    SvtJxsErrorType_t err =
        svt_jpeg_xs_encoder_load_default_parameters(SVT_JPEGXS_API_VER_MAJOR, SVT_JPEGXS_API_VER_MINOR, &e->api);
    if (err != SvtJxsErrorNone) {
        free(e);
        return (int32_t)err;
    }
    e->api.source_width = s->width;
    e->api.source_height = s->height;
    e->api.input_bit_depth = 8;
    e->api.colour_format = colour;
    e->api.bpp_numerator = s->bpp_numerator;
    e->api.bpp_denominator = s->bpp_denominator;
    e->api.ndecomp_v = s->ndecomp_v;
    e->api.threads_num = s->threads_num;
    e->api.slice_height = s->slice_height;
    e->api.cpu_profile = s->cpu_profile;
    e->api.slice_packetization_mode = s->slice_packets;
    e->api.verbose = VERBOSE_NONE;
    if (s->rate_control_mode != CBJXS_DEFAULT) e->api.rate_control_mode = s->rate_control_mode;
    if (s->coding_signs_handling != CBJXS_DEFAULT) e->api.coding_signs_handling = s->coding_signs_handling;
    if (s->coding_significance != CBJXS_DEFAULT) e->api.coding_significance = s->coding_significance;
    if (s->coding_vertical_prediction != CBJXS_DEFAULT)
        e->api.coding_vertical_prediction_mode = s->coding_vertical_prediction;
    if (s->quantization != CBJXS_DEFAULT) e->api.quantization = s->quantization;

    svt_jpeg_xs_image_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    uint32_t bpf = 0;
    err = svt_jpeg_xs_encoder_get_image_config(SVT_JPEGXS_API_VER_MAJOR, SVT_JPEGXS_API_VER_MINOR, &e->api, &cfg,
                                               &bpf);
    if (err != SvtJxsErrorNone) {
        free(e);
        return (int32_t)err;
    }
    pthread_t threads[CBJXS_MAX_POOL_THREADS];
    pthread_mutex_lock(&cbjxs_init_lock);
    svt_jxs_thread_record_begin(threads, CBJXS_MAX_POOL_THREADS);
    err = svt_jpeg_xs_encoder_init(SVT_JPEGXS_API_VER_MAJOR, SVT_JPEGXS_API_VER_MINOR, &e->api);
    const size_t created = svt_jxs_thread_record_end();
    pthread_mutex_unlock(&cbjxs_init_lock);
    if (err != SvtJxsErrorNone) {
        free(e);
        return (int32_t)err;
    }
    e->nclocks = created > 0 && created <= CBJXS_MAX_POOL_THREADS ? (int32_t)created : -1;
    for (int32_t i = 0; i < e->nclocks; i++) {
        if (pthread_getcpuclockid(threads[i], &e->clocks[i]) != 0) {
            e->nclocks = -1;
        }
    }
    *bytes_per_frame = bpf;
    *out = e;
    return (int32_t)SvtJxsErrorNone;
}

int32_t cbjxs_enc_send(cbjxs_enc* e, const uint8_t* y, const uint8_t* u, const uint8_t* v, uint32_t stride_y,
                       uint32_t stride_c, uint8_t* bitstream, uint32_t bitstream_size) {
    if (!e || !y || !u || !v || !bitstream) return (int32_t)SvtJxsErrorBadParameter;
    svt_jpeg_xs_frame_t in;
    memset(&in, 0, sizeof(in));
    uint32_t h = e->api.source_height;
    /* 4:2:0 halves the chroma rows (the Rust side checked the planes against this geometry). */
    uint32_t ch = e->api.colour_format == COLOUR_FORMAT_PLANAR_YUV420 ? h / 2 : h;
    in.image.data_yuv[0] = (void*)y;
    in.image.data_yuv[1] = (void*)u;
    in.image.data_yuv[2] = (void*)v;
    in.image.stride[0] = stride_y;
    in.image.stride[1] = stride_c;
    in.image.stride[2] = stride_c;
    in.image.alloc_size[0] = stride_y * h;
    in.image.alloc_size[1] = stride_c * ch;
    in.image.alloc_size[2] = stride_c * ch;
    in.bitstream.buffer = bitstream;
    in.bitstream.allocation_size = bitstream_size;
    return (int32_t)svt_jpeg_xs_encoder_send_picture(&e->api, &in, 1);
}

static int32_t cbjxs_enc_packet(cbjxs_enc* e, const uint8_t** data, uint32_t* len, uint8_t* last,
                                uint8_t blocking) {
    if (!e || !data || !len || !last) return (int32_t)SvtJxsErrorBadParameter;
    svt_jpeg_xs_frame_t o;
    memset(&o, 0, sizeof(o));
    SvtJxsErrorType_t err = svt_jpeg_xs_encoder_get_packet(&e->api, &o, blocking);
    *data = o.bitstream.buffer;
    *len = o.bitstream.used_size;
    *last = o.bitstream.last_packet_in_frame;
    return (int32_t)err;
}

int32_t cbjxs_enc_get_packet(cbjxs_enc* e, const uint8_t** data, uint32_t* len, uint8_t* last) {
    return cbjxs_enc_packet(e, data, len, last, 1);
}

int32_t cbjxs_enc_try_packet(cbjxs_enc* e, const uint8_t** data, uint32_t* len, uint8_t* last) {
    return cbjxs_enc_packet(e, data, len, last, 0);
}

int32_t cbjxs_enc_pool_clocks(const cbjxs_enc* e, int32_t* out, uint32_t cap) {
    if (!e || !out || e->nclocks < 0 || (uint32_t)e->nclocks > cap) return -1;
    for (int32_t i = 0; i < e->nclocks; i++) out[i] = (int32_t)e->clocks[i];
    return e->nclocks;
}

void cbjxs_enc_close(cbjxs_enc* e) {
    if (!e) return;
    svt_jpeg_xs_encoder_close(&e->api);
    free(e);
}

int32_t cbjxs_dec_open(const uint8_t* codestream, size_t len, uint8_t half, cbjxs_dec** out, uint32_t* width,
                       uint32_t* height, uint32_t* format, uint32_t* bit_depth) {
    if (!codestream || !out || !width || !height || !format || !bit_depth) return (int32_t)SvtJxsErrorBadParameter;
    *out = NULL;
    cbjxs_install_quiet_log();
    cbjxs_dec* d = (cbjxs_dec*)calloc(1, sizeof(*d));
    if (!d) return (int32_t)SvtJxsErrorInsufficientResources;
    d->api.packetization_mode = 1;
    d->api.verbose = VERBOSE_NONE;
    d->api.use_cpu_flags = CPU_FLAGS_ALL;
    d->api.proxy_mode = half ? proxy_mode_half : proxy_mode_full;
    svt_jpeg_xs_image_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    pthread_mutex_lock(&cbjxs_init_lock);
    SvtJxsErrorType_t err =
        svt_jpeg_xs_decoder_init(SVT_JPEGXS_API_VER_MAJOR, SVT_JPEGXS_API_VER_MINOR, &d->api, codestream, len, &cfg);
    pthread_mutex_unlock(&cbjxs_init_lock);
    if (err != SvtJxsErrorNone) {
        free(d);
        return (int32_t)err;
    }
    *width = cfg.width;
    *height = cfg.height;
    *format = (uint32_t)cfg.format;
    *bit_depth = cfg.bit_depth;
    *out = d;
    return (int32_t)SvtJxsErrorNone;
}

int32_t cbjxs_dec_send_packet(cbjxs_dec* d, const uint8_t* packet, uint32_t len, uint8_t* y, uint8_t* u, uint8_t* v,
                              uint32_t stride_y, uint32_t stride_c, uint32_t size_y, uint32_t size_c) {
    if (!d || !packet || !y || !u || !v) return (int32_t)SvtJxsErrorBadParameter;
    svt_jpeg_xs_frame_t in;
    memset(&in, 0, sizeof(in));
    in.image.data_yuv[0] = y;
    in.image.data_yuv[1] = u;
    in.image.data_yuv[2] = v;
    in.image.stride[0] = stride_y;
    in.image.stride[1] = stride_c;
    in.image.stride[2] = stride_c;
    in.image.alloc_size[0] = size_y;
    in.image.alloc_size[1] = size_c;
    in.image.alloc_size[2] = size_c;
    in.bitstream.buffer = (uint8_t*)packet;
    in.bitstream.used_size = len;
    in.bitstream.allocation_size = len;
    uint32_t used = 0;
    /* SvtJxsErrorDecoderBitstreamTooShort is returned as is: the caller tells "the frame needs
     * its next packet" (normal before the last packet) from "the last packet left the frame
     * incomplete" (a corrupt frame that must never be waited for). */
    return (int32_t)svt_jpeg_xs_decoder_send_packet(&d->api, &in, &used);
}

int32_t cbjxs_dec_get_frame(cbjxs_dec* d, uint8_t blocking) {
    if (!d) return (int32_t)SvtJxsErrorBadParameter;
    svt_jpeg_xs_frame_t o;
    memset(&o, 0, sizeof(o));
    return (int32_t)svt_jpeg_xs_decoder_get_frame(&d->api, &o, blocking);
}

void cbjxs_dec_close(cbjxs_dec* d) {
    if (!d) return;
    svt_jpeg_xs_decoder_close(&d->api);
    free(d);
}
