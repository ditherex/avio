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

/* --- Windows portability shim ---------------------------------------------
 * The harnesses are written against POSIX C11. MSVC / clang-on-Windows
 * provide NEITHER clock_gettime()+CLOCK_MONOTONIC NOR nanosleep() under
 * strict `-std=c11` (they are POSIX, not ISO C11), so both are mapped onto
 * the Win32 equivalents: QueryPerformanceCounter (monotonic) and Sleep().
 *
 * Both are static inline functions rather than macros: they type-check their
 * arguments and cannot double-evaluate them.
 *
 * This is the first brick of the Windows harness runner -- see
 * scripts/windows/README.md.
 */
#if defined(_WIN32)
#include <windows.h>
#ifndef CLOCK_MONOTONIC
#define CLOCK_MONOTONIC 1
#endif
static inline int clock_gettime(int clk_id, struct timespec *ts) {
    LARGE_INTEGER freq, ctr;
    (void)clk_id;
    if (!QueryPerformanceFrequency(&freq) || freq.QuadPart == 0)
        return -1;
    if (!QueryPerformanceCounter(&ctr))
        return -1;
    long long ns = (long long)ctr.QuadPart * 1000000000LL / freq.QuadPart;
    ts->tv_sec = (time_t)(ns / 1000000000LL);
    ts->tv_nsec = (long)(ns % 1000000000LL);
    return 0;
}
static inline int nanosleep(const struct timespec *req, struct timespec *rem) {
    (void)rem;
    if (req->tv_sec < 0 || req->tv_nsec < 0 || req->tv_nsec >= 1000000000L)
        return -1;
    Sleep((DWORD)(req->tv_sec * 1000 + req->tv_nsec / 1000000));
    return 0;
}

/* node.c drives the hook test by parking a loader thread, so it needs
 * pthread_create/join. Only those two are shimmed (the sole pthread users in
 * the suite); a partial pthread.h is a hazard if more harnesses grow one, so
 * keep this list short and obvious.
 *
 * common.h is included BEFORE node.c's own `#include <pthread.h>` (node.c:32
 * then :34), so this provides a real header of that name rather than
 * including one -- which is also why -I ffi/tests/c must precede the system
 * include path. HANDLE is a void*, so it fits in pthread_t. */
#include "pthread_win32.h"
#endif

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
