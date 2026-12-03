// SPDX-License-Identifier: GPL-3.0-only
// Veyra macOS: thin adapter over chiaki-ng's session and registration API.
// chiaki-ng: https://github.com/streetpea/chiaki-ng (AGPL-3.0-only with an
// OpenSSL linking exception), pinned in scripts/build-chiaki.sh.
#include "veyra_remoteplay.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if VEYRA_HAS_CHIAKI
// scripts/build-chiaki.sh builds chiaki-lib with Mbed TLS, which changes the
// layout of ChiakiSession. Compiling this file without the same definition
// silently corrupts every field written through the headers.
#ifndef CHIAKI_LIB_ENABLE_MBEDTLS
#error "chiaki compile definitions missing: re-run scripts/build-chiaki.sh (writes ThirdParty/chiaki/DEFINES)"
#endif
#include <pthread.h>
#include <unistd.h>
#include <chiaki/common.h>
#include <chiaki/log.h>
#include <chiaki/regist.h>
#include <chiaki/session.h>
#include <chiaki/streamconnection.h>
#include <chiaki/videoreceiver.h>
#include <mbedtls/version.h>
// Must match the Mbed TLS chiaki-lib was compiled with (scripts/build-chiaki.sh pins 2.28).
_Static_assert(MBEDTLS_VERSION_MAJOR == 2, "wrong Mbed TLS headers: expected the 2.x copy in ThirdParty/chiaki/include");
#include <chiaki/packetstats.h>
#include <chiaki/controller.h>
#include <chiaki/discovery.h>

static pthread_once_t g_init_once = PTHREAD_ONCE_INIT;
static ChiakiErrorCode g_init_err = CHIAKI_ERR_UNKNOWN;
static void lib_init(void) { g_init_err = chiaki_lib_init(); }

static void set_err(char *err, size_t len, const char *msg) {
    if (err && len) snprintf(err, len, "%s", msg);
}

static void log_cb(ChiakiLogLevel level, const char *msg, void *user) {
    (void)user;
    // Never forward verbose/debug: they may contain session material.
    const char *tag = (level & CHIAKI_LOG_ERROR) ? "E" : (level & CHIAKI_LOG_WARNING) ? "W" : "I";
    if (level & (CHIAKI_LOG_ERROR | CHIAKI_LOG_WARNING | CHIAKI_LOG_INFO)) fprintf(stderr, "[chiaki %s] %s\n", tag, msg);
}

bool vrp_available(void) { return true; }
const char *vrp_backend_version(void) { return "chiaki-ng @ 0e169501 (AGPL-3.0-only + OpenSSL exception)"; }

// ---------------------------------------------------------------- regist
typedef struct {
    pthread_mutex_t mutex;
    pthread_cond_t cond;
    bool done;
    ChiakiRegistEventType type;
    ChiakiRegisteredHost host;
} RegistWait;

static void regist_cb(ChiakiRegistEvent *event, void *user) {
    RegistWait *w = user;
    pthread_mutex_lock(&w->mutex);
    w->type = event->type;
    if (event->type == CHIAKI_REGIST_EVENT_TYPE_FINISHED_SUCCESS && event->registered_host)
        w->host = *event->registered_host;
    w->done = true;
    pthread_cond_signal(&w->cond);
    pthread_mutex_unlock(&w->mutex);
}

int vrp_register(const char *host, const uint8_t account_id[8], uint32_t pin, bool broadcast,
                 VRPCredentials *out, char *err, size_t err_len, volatile int *cancel) {
    pthread_once(&g_init_once, lib_init);
    if (g_init_err != CHIAKI_ERR_SUCCESS) { set_err(err, err_len, "chiaki_lib_init failed"); return -1; }
    static ChiakiLog log;
    chiaki_log_init(&log, CHIAKI_LOG_ERROR | CHIAKI_LOG_WARNING, log_cb, NULL);

    ChiakiRegistInfo info;
    memset(&info, 0, sizeof(info));
    info.target = CHIAKI_TARGET_PS5_1;
    info.host = host;
    info.broadcast = broadcast;
    info.psn_online_id = NULL;
    memcpy(info.psn_account_id, account_id, CHIAKI_PSN_ACCOUNT_ID_SIZE);
    info.pin = pin;
    info.console_pin = 0;
    info.holepunch_info = NULL;
    info.rudp = NULL;

    RegistWait w;
    memset(&w, 0, sizeof(w));
    pthread_mutex_init(&w.mutex, NULL);
    pthread_cond_init(&w.cond, NULL);
    ChiakiRegist regist;
    ChiakiErrorCode e = chiaki_regist_start(&regist, &log, &info, regist_cb, &w);
    if (e != CHIAKI_ERR_SUCCESS) {
        set_err(err, err_len, chiaki_error_string(e));
        pthread_mutex_destroy(&w.mutex); pthread_cond_destroy(&w.cond);
        return -1;
    }
    bool canceled = false;
    pthread_mutex_lock(&w.mutex);
    while (!w.done) {
        if (cancel && *cancel && !canceled) {
            canceled = true;
            pthread_mutex_unlock(&w.mutex);
            chiaki_regist_stop(&regist);
            pthread_mutex_lock(&w.mutex);
            continue;
        }
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        ts.tv_nsec += 100 * 1000 * 1000;
        if (ts.tv_nsec >= 1000000000) { ts.tv_sec += 1; ts.tv_nsec -= 1000000000; }
        pthread_cond_timedwait(&w.cond, &w.mutex, &ts);
    }
    pthread_mutex_unlock(&w.mutex);
    chiaki_regist_fini(&regist);
    pthread_mutex_destroy(&w.mutex);
    pthread_cond_destroy(&w.cond);

    if (w.type != CHIAKI_REGIST_EVENT_TYPE_FINISHED_SUCCESS) {
        set_err(err, err_len, w.type == CHIAKI_REGIST_EVENT_TYPE_FINISHED_CANCELED ? "registration canceled"
                                                                                : "registration failed (check PIN, account id and that the console is awake)");
        memset(&w.host, 0, sizeof(w.host));
        return w.type == CHIAKI_REGIST_EVENT_TYPE_FINISHED_CANCELED ? 1 : -1;
    }
    memset(out, 0, sizeof(*out));
    memcpy(out->regist_key, w.host.rp_regist_key, sizeof(out->regist_key));
    memcpy(out->morning, w.host.rp_key, sizeof(out->morning));
    memcpy(out->server_mac, w.host.server_mac, sizeof(out->server_mac));
    snprintf(out->nickname, sizeof(out->nickname), "%s", w.host.server_nickname);
    memset(&w.host, 0, sizeof(w.host));
    return 0;
}

// ---------------------------------------------------------------- session
struct VRPSession {
    ChiakiSession session;
    ChiakiLog log;
    char *host;
    vrp_video_cb video;
    vrp_event_cb event;
    vrp_audio_header_cb audio_header;
    vrp_audio_frame_cb audio_frame;
    vrp_feedback_cb feedback;
    void *user;
    volatile uint64_t video_samples;
    volatile uint64_t frames_lost;
};

static bool video_sample_cb(uint8_t *buf, size_t buf_size, int32_t frames_lost, bool recovered, void *user) {
    VRPSession *s = user;
    uint64_t n = __atomic_add_fetch(&s->video_samples, 1, __ATOMIC_RELAXED);
    if (n <= 3) fprintf(stderr, "[veyra-rp] video sample %llu: %zu bytes, first bytes %02x %02x %02x %02x %02x\n",
                        (unsigned long long)n, buf_size, buf_size > 0 ? buf[0] : 0, buf_size > 1 ? buf[1] : 0,
                        buf_size > 2 ? buf[2] : 0, buf_size > 3 ? buf[3] : 0, buf_size > 4 ? buf[4] : 0);
    if (frames_lost > 0) __atomic_add_fetch(&s->frames_lost, (uint64_t)frames_lost, __ATOMIC_RELAXED);
    ChiakiVideoReceiver *vr = s->session.stream_connection.video_receiver;
    uint16_t index = vr ? (uint16_t)vr->frame_index_cur : 0;   // valid: we are inside its flush
    return s->video ? s->video(buf, buf_size, frames_lost, recovered, index, s->user) : true;
}

static void event_cb(ChiakiEvent *ev, void *user) {
    VRPSession *s = user;
    // Feedback events arrive many times a second: handled before the trace line.
    switch (ev->type) {
    case CHIAKI_EVENT_RUMBLE:
        if (s->feedback) { uint8_t d[2] = { ev->rumble.left, ev->rumble.right }; s->feedback(VRP_FEEDBACK_RUMBLE, d, 2, s->user); }
        return;
    case CHIAKI_EVENT_TRIGGER_EFFECTS:
        if (s->feedback) {
            uint8_t d[22];
            d[0] = ev->trigger_effects.type_left;
            d[1] = ev->trigger_effects.type_right;
            memcpy(d + 2, ev->trigger_effects.left, 10);
            memcpy(d + 12, ev->trigger_effects.right, 10);
            s->feedback(VRP_FEEDBACK_TRIGGERS, d, sizeof(d), s->user);
        }
        return;
    case CHIAKI_EVENT_HAPTIC_INTENSITY:
    case CHIAKI_EVENT_TRIGGER_INTENSITY:
        if (s->feedback) {
            uint8_t d = (uint8_t)ev->intensity;
            s->feedback(ev->type == CHIAKI_EVENT_HAPTIC_INTENSITY ? VRP_FEEDBACK_HAPTIC_INTENSITY : VRP_FEEDBACK_TRIGGER_INTENSITY,
                        &d, 1, s->user);
        }
        return;
    default: break;
    }
    fprintf(stderr, "[veyra-rp] event %d\n", (int)ev->type);
    if (!s->event) return;
    switch (ev->type) {
    case CHIAKI_EVENT_CONNECTED: s->event(VRP_EVENT_CONNECTED, 0, "connected", s->user); break;
    case CHIAKI_EVENT_QUIT:
        s->event(VRP_EVENT_QUIT, (int)ev->quit.reason,
                 ev->quit.reason_str ? ev->quit.reason_str : chiaki_quit_reason_string(ev->quit.reason), s->user);
        break;
    case CHIAKI_EVENT_LOGIN_PIN_REQUEST: s->event(VRP_EVENT_LOGIN_PIN_REQUEST, ev->login_pin_request.pin_incorrect, "login pin", s->user); break;
    case CHIAKI_EVENT_VIDEO_FEC_FAILURE: s->event(VRP_EVENT_FEC_FAILURE, 0, "fec failure", s->user); break;
    default: break;
    }
}

static void audio_header_cb(ChiakiAudioHeader *h, void *user) {
    VRPSession *s = user;
    if (s->audio_header) s->audio_header(h->channels, h->rate, h->frame_size, s->user);
}

static void audio_frame_cb(uint8_t *buf, size_t size, void *user) {
    VRPSession *s = user;
    if (s->audio_frame) s->audio_frame(buf, size, s->user);
}

static void haptics_header_cb(ChiakiAudioHeader *h, void *user) { (void)h; (void)user; }

static void haptics_frame_cb(uint8_t *buf, size_t size, void *user) {
    VRPSession *s = user;
    if (s->feedback) s->feedback(VRP_FEEDBACK_HAPTICS, buf, size, s->user);
}

VRPSession *vrp_session_start(const char *host, const VRPCredentials *creds,
                              unsigned width, unsigned height, unsigned fps, unsigned bitrate_kbps, int codec,
                              vrp_video_cb video, vrp_event_cb event,
                              vrp_audio_header_cb audio_header, vrp_audio_frame_cb audio_frame,
                              bool dualsense, bool controls_only, vrp_feedback_cb feedback,
                              void *user, char *err, size_t err_len) {
    pthread_once(&g_init_once, lib_init);
    if (g_init_err != CHIAKI_ERR_SUCCESS) { set_err(err, err_len, "chiaki_lib_init failed"); return NULL; }
    VRPSession *s = calloc(1, sizeof(*s));
    if (!s) { set_err(err, err_len, "out of memory"); return NULL; }
    s->host = strdup(host);
    s->video = video; s->event = event; s->audio_header = audio_header; s->audio_frame = audio_frame; s->user = user;
    s->feedback = feedback;
    // INFO is off: chiaki hex-dumps session messages at INFO level.
    chiaki_log_init(&s->log, CHIAKI_LOG_ERROR | CHIAKI_LOG_WARNING, log_cb, NULL);

    ChiakiConnectInfo info;
    memset(&info, 0, sizeof(info));
    info.ps5 = true;
    info.host = s->host;
    memcpy(info.regist_key, creds->regist_key, sizeof(info.regist_key));
    memcpy(info.morning, creds->morning, sizeof(info.morning));
    info.video_profile.width = width;
    info.video_profile.height = height;
    info.video_profile.max_fps = fps;
    info.video_profile.bitrate = bitrate_kbps;
    info.video_profile.codec = codec == VRP_CODEC_H265 ? CHIAKI_CODEC_H265 : CHIAKI_CODEC_H264;
    info.video_profile_auto_downgrade = true;
    info.enable_keyboard = false;
    info.enable_dualsense = dualsense;   // console then sends trigger effects and haptics PCM
    // Controls only (capture card supplies picture and sound): the console
    // falls back to a 360p stream that chiaki drops on arrival; haptics stay.
    info.audio_video_disabled = controls_only ? CHIAKI_AUDIO_VIDEO_DISABLED : CHIAKI_NONE_DISABLED;
    info.auto_regist = false;
    info.holepunch_session = NULL;
    info.rudp_sock = NULL;
    info.packet_loss_max = 0.05;
    info.enable_idr_on_fec_failure = true;

    ChiakiErrorCode e = chiaki_session_init(&s->session, &info, &s->log);
    if (e != CHIAKI_ERR_SUCCESS) {
        set_err(err, err_len, chiaki_error_string(e));
        free(s->host); free(s);
        return NULL;
    }
    chiaki_session_set_event_cb(&s->session, event_cb, s);
    chiaki_session_set_video_sample_cb(&s->session, video_sample_cb, s);
    ChiakiAudioSink sink = { .user = s, .header_cb = audio_header_cb, .frame_cb = audio_frame_cb };
    chiaki_session_set_audio_sink(&s->session, &sink);
    if (dualsense) {
        ChiakiAudioSink haptics = { .user = s, .header_cb = haptics_header_cb, .frame_cb = haptics_frame_cb };
        chiaki_session_set_haptics_sink(&s->session, &haptics);
    }
    fprintf(stderr, "[veyra-rp] session init ok (%ux%u@%u %u kbps codec %d), starting thread\n", width, height, fps, bitrate_kbps, codec);
    e = chiaki_session_start(&s->session);
    fprintf(stderr, "[veyra-rp] chiaki_session_start -> %d\n", (int)e);
    if (e != CHIAKI_ERR_SUCCESS) {
        set_err(err, err_len, chiaki_error_string(e));
        chiaki_session_fini(&s->session);
        free(s->host); free(s);
        return NULL;
    }
    return s;
}

int vrp_session_request_idr(VRPSession *s) { return s ? (int)chiaki_session_request_idr(&s->session) : -1; }

int vrp_session_set_login_pin(VRPSession *s, const char *pin) {
    if (!s || !pin) return -1;
    return (int)chiaki_session_set_login_pin(&s->session, (const uint8_t *)pin, strlen(pin));
}

void vrp_session_stats(VRPSession *s, VRPStats *out) {
    memset(out, 0, sizeof(*out));
    if (!s) return;
    uint64_t rx = 0, lost = 0;
    chiaki_packet_stats_get(&s->session.stream_connection.packet_stats, false, &rx, &lost);
    out->packets_received = rx;
    out->packets_lost = lost;
    out->measured_bitrate_mbps = s->session.stream_connection.measured_bitrate;
    out->video_samples = __atomic_load_n(&s->video_samples, __ATOMIC_RELAXED);
    out->frames_lost = __atomic_load_n(&s->frames_lost, __ATOMIC_RELAXED);
}

int vrp_session_set_controller(VRPSession *s, const VRPController *in) {
    if (!s || !in) return -1;
    ChiakiControllerState st;
    chiaki_controller_state_set_idle(&st);
    st.buttons = in->buttons;
    st.l2_state = in->l2;
    st.r2_state = in->r2;
    st.left_x = in->left_x; st.left_y = in->left_y;
    st.right_x = in->right_x; st.right_y = in->right_y;
    return (int)chiaki_session_set_controller_state(&s->session, &st);
}

int vrp_wakeup(const char *host, const VRPCredentials *creds) {
    pthread_once(&g_init_once, lib_init);
    if (g_init_err != CHIAKI_ERR_SUCCESS || !host || !creds) return -1;
    // chiaki-ng derives the wake-up credential from the registration key as hex.
    char key[17];
    memcpy(key, creds->regist_key, 16);
    key[16] = 0;
    uint64_t credential = strtoull(key, NULL, 16);
    ChiakiLog log;
    chiaki_log_init(&log, CHIAKI_LOG_ERROR, log_cb, NULL);
    return (int)chiaki_discovery_wakeup(&log, NULL, host, credential, true);
}

void vrp_session_stop(VRPSession *s) {
    if (!s) return;
    chiaki_session_stop(&s->session);
    chiaki_session_join(&s->session);
    chiaki_session_fini(&s->session);
    free(s->host);
    memset(s, 0, sizeof(*s));
    free(s);
}

#else  // !VEYRA_HAS_CHIAKI -------------------------------------------------

static void set_err(char *err, size_t len, const char *msg) {
    if (err && len) snprintf(err, len, "%s", msg);
}
#define UNAVAILABLE "Remote Play backend not built: run scripts/build-chiaki.sh, then rebuild"

bool vrp_available(void) { return false; }
const char *vrp_backend_version(void) { return "unavailable"; }

int vrp_register(const char *host, const uint8_t account_id[8], uint32_t pin, bool broadcast,
                 VRPCredentials *out, char *err, size_t err_len, volatile int *cancel) {
    (void)host; (void)account_id; (void)pin; (void)broadcast; (void)out; (void)cancel;
    set_err(err, err_len, UNAVAILABLE);
    return -1;
}

VRPSession *vrp_session_start(const char *host, const VRPCredentials *creds,
                              unsigned width, unsigned height, unsigned fps, unsigned bitrate_kbps, int codec,
                              vrp_video_cb video, vrp_event_cb event,
                              vrp_audio_header_cb audio_header, vrp_audio_frame_cb audio_frame,
                              bool dualsense, bool controls_only, vrp_feedback_cb feedback,
                              void *user, char *err, size_t err_len) {
    (void)dualsense; (void)controls_only; (void)feedback;
    (void)host; (void)creds; (void)width; (void)height; (void)fps; (void)bitrate_kbps; (void)codec;
    (void)video; (void)event; (void)audio_header; (void)audio_frame; (void)user;
    set_err(err, err_len, UNAVAILABLE);
    return NULL;
}
int vrp_session_request_idr(VRPSession *s) { (void)s; return -1; }
int vrp_session_set_login_pin(VRPSession *s, const char *pin) { (void)s; (void)pin; return -1; }
void vrp_session_stats(VRPSession *s, VRPStats *out) { (void)s; memset(out, 0, sizeof(*out)); }
int vrp_session_set_controller(VRPSession *s, const VRPController *st) { (void)s; (void)st; return -1; }
int vrp_wakeup(const char *host, const VRPCredentials *creds) { (void)host; (void)creds; return -1; }
void vrp_session_stop(VRPSession *s) { (void)s; }
#endif
