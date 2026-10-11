/* mpv_lifetime.c — port of mpv's test/libmpv_lifetime.c (133 lines).
 *
 * mpv original: dlopen(libmpv) x2 { create x2 { set_option_string(msg-level,
 * terminal) + initialize + loadfile(av://lavfi:yuvtestsrc) x2 [wait
 * START_FILE, then IDLE] } + LSAN leak checks } + dlclose.
 *
 * engine_* mapping (every mpv call resolved):
 * - dlopen/dlsym/dlclose cycle .......... SKIPPED: we link the fresh cdylib
 *   at build time (run.sh); loadability is proven by the link itself. There
 *   is no dlopen analog to exercise.
 * - set_option_string("msg-level"/"terminal") + mpv_initialize ..
 *   SKIPPED/diverged: the engine has no two-phase create/initialize split
 *   and no pre-init option stage — engine_create returns a ready context.
 *   No engine_* symbol exists for these; asserting them is impossible.
 * - create -> engine_create (NULL = failure, same contract).
 * - loadfile(av://lavfi:...) -> engine_load_file(fixture file). lavfi: URLs
 *   have no analog (custom schemes need engine_stream_cb_add_ro providers);
 *   the run.sh-regenerated mpeg4 fixture stands in for the generated source.
 * - START_FILE-then-loaded wait -> START_FILE must precede FILE_LOADED
 *   (order asserted on every load). DIVERGENCE: mpv waits START_FILE then
 *   IDLE (the ended-and-idle edge); the engine parks a fresh load PAUSED
 *   and reports FILE_LOADED, so IDLE is never the post-load state here —
 *   the wait targets FILE_LOADED and asserts PAUSED instead.
 * - terminate_destroy -> engine_destroy (NULL-safe, asserted as OUR
 *   hardening, not upstream parity — see below).
 * - LSAN checks ......................... SKIPPED: no sanitizer runtime is
 *   wired into this harness build; leak-hunting stays with ASAN CI if any.
 *
 * Nesting mirrors REPEAT=2: 2 contexts x 2 loads each (4 loads total).
 * Precision note: mpv runs 8 loads across 4 contexts (REPEAT=2 dlopen x 2
 * create x 2 load); the dlopen/create loops are folded here since we link
 * the fresh cdylib at build time and create returns a ready context.
 *
 * Usage: mpv_lifetime <fixture.mp4>
 */
#include "common.h"

/* Wait for FILE_LOADED, recording whether START_FILE arrived first. Returns
 * 1 with *order_out=1 when START_FILE preceded FILE_LOADED, 0 on timeout,
 * <0 on engine error. */
static int wait_loaded_ordered(struct engine_ctx *ctx, int *order_out,
                               double timeout_s)
{
    double deadline = mono_now() + timeout_s;
    int saw_start = 0;
    while (mono_now() < deadline) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.25);
        if (r < 0)
            return r;
        if (r == 0)
            continue;
        if (ev.event_type == ENGINE_EVENT_START_FILE)
            saw_start = 1;
        if (ev.event_type == ENGINE_EVENT_FILE_LOADED) {
            if (order_out)
                *order_out = saw_start;
            return 1;
        }
    }
    return 0;
}

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "smoke.mp4";

    /* engine_destroy(NULL) is a safe no-op in this implementation (NULL
     * guard in ffi/src/lib.rs; engine.h makes no promise — mpv would
     * fault). Pinned here as OUR divergence, not upstream parity. */
    engine_destroy(NULL);
    printf("ok   - engine_destroy(NULL) safe no-op\n");
    ++g_pass;

    for (int i = 0; i < 2; i++) {
        struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(ctx != NULL, "iter%d: engine_create returned non-NULL", i);
        if (ctx == NULL)
            return 1;

        for (int j = 0; j < 2; j++) {
            CHECK(engine_load_file(ctx, path) == 0,
                  "iter%d.%d: load %s rc=0", i, j, path);
            int ordered = 0;
            int got = wait_loaded_ordered(ctx, &ordered, 15.0);
            CHECK(got == 1, "iter%d.%d: FILE_LOADED arrived (got=%d)",
                  i, j, got);
            CHECK(ordered == 1,
                  "iter%d.%d: START_FILE preceded FILE_LOADED", i, j);
            CHECK(engine_state(ctx) == ENGINE_STATE_PAUSED,
                  "iter%d.%d: state PAUSED after load (got %d)",
                  i, j, engine_state(ctx));
            CHECK(engine_position(ctx) == 0.0,
                  "iter%d.%d: position 0.0 after load (got %.3f)",
                  i, j, engine_position(ctx));
        }

        engine_destroy(ctx);
        printf("ok   - iter%d: engine_destroy clean\n", i);
        ++g_pass;
    }

    return finish(NULL, "mpv_lifetime");
}
