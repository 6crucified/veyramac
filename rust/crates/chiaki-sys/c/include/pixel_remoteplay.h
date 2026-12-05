// SPDX-License-Identifier: GPL-3.0-only
// Narrow C API over chiaki-ng (AGPL-3.0-only with OpenSSL exception) used by
// Pixel's RemotePlayProvider. No chiaki type crosses this boundary, so Swift
// never depends on chiaki's struct layout. Built without chiaki (see
// scripts/build-chiaki.sh), every entry point reports "unavailable".
#ifndef PIXEL_REMOTEPLAY_H
#define PIXEL_REMOTEPLAY_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct VRPSession VRPSession;

/// Pairing result. Treat as a secret: store in the Keychain only.
typedef struct {
    char regist_key[16];
    uint8_t morning[16];
    uint8_t server_mac[6];
    char nickname[32];
} VRPCredentials;

typedef struct {
    uint64_t packets_received;
    uint64_t packets_lost;
    double measured_bitrate_mbps;
    uint64_t video_samples;
    uint64_t frames_lost;
} VRPStats;

enum {
    VRP_EVENT_CONNECTED = 0,
    VRP_EVENT_QUIT = 1,            // code = chiaki quit reason
    VRP_EVENT_LOGIN_PIN_REQUEST = 2,
    VRP_EVENT_FEC_FAILURE = 3,
    VRP_EVENT_LOG = 4,             // code = level
};

enum { VRP_CODEC_H264 = 0, VRP_CODEC_H265 = 1 };

/// One complete Annex-B access unit. Return false to report a decode failure.
// frame_index: the console's own 16-bit video frame number (wraps). Frames
// chiaki drops while waiting for a keyframe are not in frames_lost, so this is
// the only reliable measure of how much stream time passed between samples.
typedef bool (*vrp_video_cb)(const uint8_t *buf, size_t size, int32_t frames_lost, bool recovered, uint16_t frame_index, void *user);
typedef void (*vrp_event_cb)(int type, int code, const char *message, void *user);
typedef void (*vrp_audio_header_cb)(unsigned channels, unsigned rate, unsigned frame_size, void *user);
/// One Opus packet.
typedef void (*vrp_audio_frame_cb)(const uint8_t *buf, size_t size, void *user);

/// `controls_only`: no video or game audio (input, rumble, triggers and haptics only).
/// Controller feedback from the console (only with `dualsense` set, except rumble).
enum {
    VRP_FEEDBACK_RUMBLE = 0,            // data[0] = left (low freq), data[1] = right (high freq), 0-255
    VRP_FEEDBACK_TRIGGERS = 1,          // 22 bytes: type_left, type_right, left[10], right[10] (DualSense effect bytes)
    VRP_FEEDBACK_HAPTICS = 2,           // haptic actuator PCM: int16 stereo interleaved, 3 kHz
    VRP_FEEDBACK_HAPTIC_INTENSITY = 3,  // data[0]: 0 off, 1 strong, 2 medium, 3 weak (console setting)
    VRP_FEEDBACK_TRIGGER_INTENSITY = 4, // data[0]: same values
};
typedef void (*vrp_feedback_cb)(int kind, const uint8_t *data, size_t size, void *user);

bool vrp_available(void);
const char *vrp_backend_version(void);

/// Synchronous PS5 registration (pairing) with the 8-digit PIN shown under
/// Settings > System > Remote Play > Link Device. `account_id` is the 8-byte
/// PSN account id. Polls `*cancel` every 100 ms. Returns 0 on success.
int vrp_register(const char *host, const uint8_t account_id[8], uint32_t pin, bool broadcast,
                 VRPCredentials *out, char *err, size_t err_len, volatile int *cancel);

VRPSession *vrp_session_start(const char *host, const VRPCredentials *creds,
                              unsigned width, unsigned height, unsigned fps, unsigned bitrate_kbps, int codec,
                              vrp_video_cb video, vrp_event_cb event,
                              vrp_audio_header_cb audio_header, vrp_audio_frame_cb audio_frame,
                              bool dualsense, bool controls_only, vrp_feedback_cb feedback,
                              void *user, char *err, size_t err_len);
int vrp_session_request_idr(VRPSession *s);
int vrp_session_set_login_pin(VRPSession *s, const char *pin);
void vrp_session_stats(VRPSession *s, VRPStats *out);

/// DualSense-layout controller state. `buttons` uses the VRP_BTN_* bits.
typedef struct {
    uint32_t buttons;
    uint8_t l2, r2;
    int16_t left_x, left_y, right_x, right_y;
} VRPController;

enum {
    VRP_BTN_CROSS = 1 << 0, VRP_BTN_CIRCLE = 1 << 1, VRP_BTN_SQUARE = 1 << 2, VRP_BTN_TRIANGLE = 1 << 3,
    VRP_BTN_DPAD_LEFT = 1 << 4, VRP_BTN_DPAD_RIGHT = 1 << 5, VRP_BTN_DPAD_UP = 1 << 6, VRP_BTN_DPAD_DOWN = 1 << 7,
    VRP_BTN_L1 = 1 << 8, VRP_BTN_R1 = 1 << 9, VRP_BTN_L3 = 1 << 10, VRP_BTN_R3 = 1 << 11,
    VRP_BTN_OPTIONS = 1 << 12, VRP_BTN_CREATE = 1 << 13, VRP_BTN_TOUCHPAD = 1 << 14, VRP_BTN_PS = 1 << 15,
};
int vrp_session_set_controller(VRPSession *s, const VRPController *state);

/// Sends the standby wake-up packet using the pairing's registration key.
int vrp_wakeup(const char *host, const VRPCredentials *creds);
/// Stops, joins and frees. The callbacks are not invoked after this returns.
void vrp_session_stop(VRPSession *s);

#ifdef __cplusplus
}
#endif
#endif
