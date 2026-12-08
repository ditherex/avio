/* SPDX-License-Identifier: MIT */
#ifndef _WIN32
#define _POSIX_C_SOURCE 200809L
#endif

#include "media.h"

#include <stdio.h>
#include <string.h>

#ifdef _WIN32
#include <windows.h>

static void wait_to_poll(void) { Sleep(5); }
static uint64_t milliseconds(void) { return GetTickCount64(); }
#else
#include <time.h>

static void wait_to_poll(void) {
    const struct timespec interval = {0, 5000000L};
    nanosleep(&interval, NULL);
}

static uint64_t milliseconds(void) {
    struct timespec now;
    clock_gettime(CLOCK_MONOTONIC, &now);
    return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}
#endif

static int succeeded(media_player *player, const char *operation, int32_t status) {
    if (status == MEDIA_OK) {
        return 1;
    }
    char message[256];
    media_last_error(player, message, sizeof(message));
    fprintf(stderr, "%s failed (%ld) %s\n", operation, (long)status, message);
    return 0;
}

static int play(media_player *player, const char *path, int32_t mode, int expect_video) {
    media_poll_result first, next;

    /* Check that an argument error can be queried and that the handle can recover. */
    if (media_open(player, NULL) != MEDIA_ERROR_ARGUMENT ||
        media_last_error(player, NULL, 0) <= 1) {
        fputs("Expected a path error with a diagnostic\n", stderr);
        return 0;
    }

    if (!succeeded(player, "open", media_open(player, path)) ||
        !succeeded(player, "pause", media_pause(player)) ||
        !succeeded(player, "poll", media_poll(player, &first))) {
        return 0;
    }

    wait_to_poll();
    if (!succeeded(player, "poll", media_poll(player, &next)) ||
        first.state != MEDIA_STATE_PAUSED ||
        next.state != MEDIA_STATE_PAUSED ||
        first.position_us != next.position_us) {
        fputs("Presentation time advanced while paused\n", stderr);
        return 0;
    }

    if (!succeeded(player, "seek", media_seek(player, 0)) ||
        !succeeded(player, "resume", media_resume(player))) {
        return 0;
    }
    if (mode != MEDIA_OUTPUT_HEADLESS &&
        !succeeded(player, "resize", media_resize(player, 480, 270))) {
        return 0;
    }

    int received_media = 0;
    const uint64_t started_at = milliseconds();
    while (milliseconds() - started_at < 10000) {
        if (!succeeded(player, "poll", media_poll(player, &next))) {
            return 0;
        }
        received_media |= expect_video ? next.video_ready : next.audio_ready;
        if (next.state == MEDIA_STATE_ENDED) {
            if (!received_media || next.position_us == 0) {
                fputs("Playback ended without presenting the expected media\n", stderr);
                return 0;
            }
            return succeeded(player, "close", media_close(player));
        }
        if (next.state != MEDIA_STATE_PLAYING) {
            fprintf(stderr, "Unexpected playback state %ld\n", (long)next.state);
            return 0;
        }
        wait_to_poll();
    }

    fputs("Playback did not reach EOF within ten seconds\n", stderr);
    return 0;
}

int main(int argc, char **argv) {
    if (argc != 4) {
        fprintf(stderr, "Usage: %s headless|window|platform audio|video file\n", argv[0]);
        return 2;
    }
    int32_t mode = MEDIA_OUTPUT_HEADLESS;
    if (strcmp(argv[1], "window") == 0) {
        mode = MEDIA_OUTPUT_WINDOW;
    } else if (strcmp(argv[1], "platform") == 0) {
        mode = MEDIA_OUTPUT_PLATFORM;
    } else if (strcmp(argv[1], "headless") != 0) {
        fputs("Unknown output mode\n", stderr);
        return 2;
    }

    const int expect_video = strcmp(argv[2], "video") == 0;
    if (!expect_video && (strcmp(argv[2], "audio") != 0 || mode == MEDIA_OUTPUT_PLATFORM)) {
        fputs("Choose video, or choose audio with headless or window output\n", stderr);
        return 2;
    }

    media_player *player = NULL;
    if (!succeeded(NULL, "create", media_create(mode, &player))) {
        return 1;
    }
    const int played = play(player, argv[3], mode, expect_video);
    media_destroy(player);
    if (!played) {
        return 1;
    }
    puts("Reached EOF and released the player");
    return 0;
}
