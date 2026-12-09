/* SPDX-License-Identifier: MIT */
/* Public C API coverage for events, properties and media information. */
#ifndef _WIN32
#define _POSIX_C_SOURCE 200809L
#endif

#include "media.h"

#include <stdio.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>
static void wait_to_poll(void) { Sleep(2); }
static uint64_t milliseconds(void) { return GetTickCount64(); }
#else
#include <time.h>
static void wait_to_poll(void) {
    const struct timespec interval = {0, 2000000L};
    nanosleep(&interval, NULL);
}
static uint64_t milliseconds(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}
#endif

#define CHECK(condition)                                                         \
    do {                                                                         \
        if (!(condition)) {                                                      \
            char check_error[256] = {0};                                         \
            media_last_error(player, check_error, sizeof(check_error));          \
            fprintf(stderr, "%s:%d: check failed: %s (last error: %s)\n",        \
                    __FILE__, __LINE__, #condition, check_error);                \
            return 1;                                                            \
        }                                                                        \
    } while (0)

static int expect_event(media_player *player, int32_t kind, int32_t state) {
    media_event event;
    if (media_next_event(player, &event) != MEDIA_OK) {
        fputs("media_next_event failed\n", stderr);
        return 0;
    }
    if (event.kind != kind || (state >= 0 && event.state != state)) {
        fprintf(stderr, "expected event %d/state %d, got %d/state %d\n", (int)kind,
                (int)state, (int)event.kind, (int)event.state);
        return 0;
    }
    return 1;
}

static int properties(media_player *player) {
    float volume = 0.0f;
    bool muted = true;
    double speed = 0.0;
    uint64_t duration = 0;
    media_info info;
    media_event event;

    CHECK(media_get_volume(NULL, &volume) == MEDIA_ERROR_ARGUMENT);
    CHECK(media_get_volume(player, NULL) == MEDIA_ERROR_ARGUMENT);
    CHECK(media_next_event(NULL, &event) == MEDIA_ERROR_ARGUMENT);
    CHECK(media_next_event(player, NULL) == MEDIA_ERROR_ARGUMENT);

    CHECK(media_get_volume(player, &volume) == MEDIA_OK && volume == 1.0f);
    CHECK(media_set_volume(player, 0.5f) == MEDIA_OK);
    CHECK(media_set_volume(player, 1.5f) == MEDIA_ERROR_DATA);
    CHECK(media_last_error(player, NULL, 0) > 1);
    CHECK(media_get_volume(player, &volume) == MEDIA_OK && volume == 0.5f);

    CHECK(media_get_muted(player, &muted) == MEDIA_OK && !muted);
    CHECK(media_set_muted(player, true) == MEDIA_OK);
    CHECK(media_get_muted(player, &muted) == MEDIA_OK && muted);
    CHECK(media_set_muted(player, false) == MEDIA_OK);

    CHECK(media_get_speed(player, &speed) == MEDIA_OK && speed == 1.0);
    CHECK(media_set_speed(player, 0.2) == MEDIA_ERROR_DATA);
    CHECK(media_set_speed(player, 4.5) == MEDIA_ERROR_DATA);
    CHECK(media_set_speed(player, 4.0) == MEDIA_OK);
    CHECK(media_get_speed(player, &speed) == MEDIA_OK && speed == 4.0);

    CHECK(media_get_duration(player, &duration) == MEDIA_ERROR_STATE);
    CHECK(media_get_media_info(player, &info) == MEDIA_ERROR_STATE);
    CHECK(media_next_event(player, &event) == MEDIA_OK && event.kind == MEDIA_EVENT_NONE);
    CHECK(event.state == MEDIA_STATE_CLOSED);
    return 0;
}

static int audio(media_player *player, const char *path) {
    media_info info;
    media_event event;
    media_poll_result poll;
    uint64_t duration = 0;
    int32_t state = -1;
    int ended = 0;

    CHECK(media_open(player, path) == MEDIA_OK);
    CHECK(expect_event(player, MEDIA_EVENT_FILE_LOADED, -1));
    CHECK(expect_event(player, MEDIA_EVENT_STATE_CHANGED, MEDIA_STATE_PLAYING));
    CHECK(media_get_media_info(player, &info) == MEDIA_OK);
    CHECK(info.has_audio == 1 && info.audio_sample_rate > 0 && info.audio_channels > 0);
    CHECK(info.has_video == 0 && info.video_pixel_format == MEDIA_PIXEL_FORMAT_NONE);
    CHECK(info.has_duration == 1 && info.duration_us > 0);
    CHECK(media_get_duration(player, &duration) == MEDIA_OK && duration == info.duration_us);

    CHECK(media_pause(player) == MEDIA_OK);
    CHECK(expect_event(player, MEDIA_EVENT_STATE_CHANGED, MEDIA_STATE_PAUSED));
    CHECK(media_seek(player, duration / 2) == MEDIA_OK);
    CHECK(media_next_event(player, &event) == MEDIA_OK);
    CHECK(event.kind == MEDIA_EVENT_SEEK_COMPLETED && event.position_us == duration / 2);
    CHECK(media_resume(player) == MEDIA_OK);
    CHECK(expect_event(player, MEDIA_EVENT_STATE_CHANGED, MEDIA_STATE_PLAYING));

    const uint64_t started_at = milliseconds();
    while (milliseconds() - started_at < 10000) {
        CHECK(media_poll(player, &poll) == MEDIA_OK);
        if (poll.state == MEDIA_STATE_ENDED) {
            ended = 1;
            break;
        }
        CHECK(poll.state == MEDIA_STATE_PLAYING);
        wait_to_poll();
    }
    CHECK(ended);
    CHECK(expect_event(player, MEDIA_EVENT_END_OF_FILE, -1));
    CHECK(expect_event(player, MEDIA_EVENT_STATE_CHANGED, MEDIA_STATE_ENDED));
    CHECK(media_get_state(player, &state) == MEDIA_OK && state == MEDIA_STATE_ENDED);
    CHECK(media_get_duration(player, &duration) == MEDIA_OK && duration == info.duration_us);

    CHECK(media_close(player) == MEDIA_OK);
    CHECK(expect_event(player, MEDIA_EVENT_STATE_CHANGED, MEDIA_STATE_CLOSED));
    CHECK(media_get_duration(player, &duration) == MEDIA_ERROR_STATE);
    return 0;
}

static int video(media_player *player, const char *path) {
    media_info info;
    uint64_t position = 1;

    CHECK(media_open(player, path) == MEDIA_OK);
    CHECK(media_get_media_info(player, &info) == MEDIA_OK);
    CHECK(info.has_video == 1 && info.video_width > 0 && info.video_height > 0);
    CHECK(info.video_pixel_format != MEDIA_PIXEL_FORMAT_NONE);
    CHECK(media_pause(player) == MEDIA_OK);
    CHECK(media_seek(player, 0) == MEDIA_OK);
    CHECK(media_get_position(player, &position) == MEDIA_OK && position == 0);
    CHECK(media_close(player) == MEDIA_OK);
    return 0;
}

static int failure(media_player *player, const char *path) {
    media_event event;
    char message[256] = {0};

    while (media_next_event(player, &event) == MEDIA_OK && event.kind != MEDIA_EVENT_NONE) {
    }
    CHECK(media_open(player, path) != MEDIA_OK);
    CHECK(media_next_event(player, &event) == MEDIA_OK);
    CHECK(event.kind == MEDIA_EVENT_ERROR && event.error != MEDIA_OK);
    CHECK(media_last_error(player, message, sizeof(message)) > 1 && message[0] != '\0');
    CHECK(expect_event(player, MEDIA_EVENT_STATE_CHANGED, MEDIA_STATE_FAILED));
    return 0;
}

int main(int argc, char **argv) {
    media_player *player = NULL;
    if (argc != 4) {
        fputs("usage: player_api <audio.wav> <video.y4m> <missing.wav>\n", stderr);
        return 2;
    }
    if (media_create(MEDIA_OUTPUT_HEADLESS, &player) != MEDIA_OK || player == NULL) {
        fputs("media_create failed\n", stderr);
        return 1;
    }
    int status = properties(player);
    if (status == 0) {
        status = audio(player, argv[1]);
    }
    if (status == 0) {
        status = video(player, argv[2]);
    }
    if (status == 0) {
        status = failure(player, argv[3]);
    }
    media_destroy(player);
    if (status == 0) {
        puts("C player API checks passed");
    }
    return status;
}
