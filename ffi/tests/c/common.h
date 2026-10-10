/* common.h — shared helpers for the ffi/tests/c harnesses.
 *
 * Every harness is self-contained C11 against the public ABI
 * (ffi/include/engine.h) plus this header. Software-decode path only:
 * no engine_init_renderer, no GPU, no display — the engine falls back to
 * software decode (mpv `--hwdec=auto` behaviour) and emits
 * ENGINE_EVENT_WARNING, which the wait helpers below skip.
 *
 * engine_wait_event drain loops MUST test `== 1` (1 = event available,
 * 0 = timeout). Testing `== 0` inverts the loop and spins forever; that
 * exact bug cost a session (see docs/archive/07-session-summary-2026-08.md).
 */

#ifndef AVIO_C_HARNESS_COMMON_H
#define AVIO_C_HARNESS_COMMON_H

/* Expose clock_gettime/nanosleep under strict -std=c11 (they hide without a
 * POSIX feature-test macro). Must precede every system #include. */
#define _POSIX_C_SOURCE 200809L

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <stdint.h>
#include <inttypes.h>

#include "engine.h"

/* Pass/fail counters shared by every harness main(). */
static int g_pass = 0;
static int g_fail = 0;

#define CHECK(cond, fmt, ...)                                                  \
    do {                                                                       \
        if (cond) {                                                            \
            ++g_pass;                                                          \
            printf("ok   - " fmt "\n", ##__VA_ARGS__);                          \
        } else {                                                               \
            ++g_fail;                                                          \
            printf("FAIL - " fmt "\n", ##__VA_ARGS__);                          \
            fflush(stdout);                                                    \
        }                                                                      \
    } while (0)

__attribute__((unused)) static double mono_now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (double)ts.tv_sec + (double)ts.tv_nsec * 1e-9;
}

__attribute__((unused)) static void sleep_ms(long ms)
{
    struct timespec ts;
    ts.tv_sec = ms / 1000;
    ts.tv_nsec = (ms % 1000) * 1000000L;
    nanosleep(&ts, NULL);
}

/* Wait up to timeout_s for ENGINE_EVENT_FILE_LOADED, skipping any other
 * event (notably the software-fallback ENGINE_EVENT_WARNING). Returns 1
 * with *dur_out set, 0 on timeout, <0 on engine error. */
__attribute__((unused)) static int wait_file_loaded(struct engine_ctx *ctx,
                                                    double *dur_out,
                                                    double timeout_s)
{
    double deadline = mono_now() + timeout_s;
    while (mono_now() < deadline) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.25);
        if (r < 0)
            return r;
        if (r == 0)
            continue;
        if (ev.event_type == ENGINE_EVENT_FILE_LOADED) {
            if (dur_out)
                *dur_out = ev.data.duration_seconds;
            return 1;
        }
    }
    return 0;
}

/* Wait up to timeout_s for ENGINE_EVENT_SEEK_DONE, skipping any other
 * event. Returns 1 with *pos_out set to the reported target position,
 * 0 on timeout, <0 on engine error. */
__attribute__((unused)) static int wait_seek_done(struct engine_ctx *ctx,
                                                  double *pos_out,
                                                  double timeout_s)
{
    double deadline = mono_now() + timeout_s;
    while (mono_now() < deadline) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.25);
        if (r < 0)
            return r;
        if (r == 0)
            continue;
        if (ev.event_type == ENGINE_EVENT_SEEK_DONE) {
            if (pos_out)
                *pos_out = ev.data.seek_position_seconds;
            return 1;
        }
    }
    return 0;
}

/* Wait up to timeout_s for ENGINE_EVENT_END_OF_FILE. A SEEK_DONE seen along
 * the way is informational (recorded in *seek_pos_out when non-NULL,
 * *saw_seek set to 1) and does NOT stop the wait. Returns 1 on EOF,
 * 0 on timeout, <0 on engine error. */
__attribute__((unused)) static int wait_eof(struct engine_ctx *ctx,
                                            double *seek_pos_out,
                                            int *saw_seek,
                                            double timeout_s)
{
    double deadline = mono_now() + timeout_s;
    while (mono_now() < deadline) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.25);
        if (r < 0)
            return r;
        if (r == 0)
            continue;
        if (ev.event_type == ENGINE_EVENT_END_OF_FILE)
            return 1;
        if (ev.event_type == ENGINE_EVENT_SEEK_DONE) {
            if (seek_pos_out)
                *seek_pos_out = ev.data.seek_position_seconds;
            if (saw_seek)
                *saw_seek = 1;
        }
    }
    return 0;
}

/* Poll non-blocking engine_acquire_frame until a frame arrives or timeout_s
 * elapses. Returns the frame (caller must engine_release_frame it) or NULL. */
__attribute__((unused))
static struct engine_frame *poll_frame(struct engine_ctx *ctx,
                                                               double timeout_s)
{
    double deadline = mono_now() + timeout_s;
    while (mono_now() < deadline) {
        struct engine_frame *f = engine_acquire_frame(ctx);
        if (f != NULL)
            return f;
        sleep_ms(5);
    }
    return NULL;
}

/* Destroy the context, print the tally, return EXIT status (0 = all green). */
__attribute__((unused)) static int finish(struct engine_ctx *ctx, const char *name)
{
    if (ctx != NULL)
        engine_destroy(ctx);
    printf("%s: %d passed, %d failed\n", name, g_pass, g_fail);
    fflush(stdout);
    return g_fail != 0;
}

#endif /* AVIO_C_HARNESS_COMMON_H */
