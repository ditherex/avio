/* mpv_file_loading.c — port of mpv's test/libmpv_test_file_loading.c
 * (65 lines).
 *
 * mpv original: create + initialize(vo=null, ao=null, log debug), then
 * loadfile(file) and wait FILE_LOADED followed by END_FILE; quit + wait
 * SHUTDOWN.
 *
 * engine_* mapping (every mpv call resolved):
 * - create -> engine_create. initialize(vo/ao/log-level) -> SKIPPED: no
 *   two-phase init, no vo/ao options, no log tap at init (log subscription
 *   is engine_request_log_messages, covered by sibling work, not here).
 * - loadfile -> engine_load_file; FILE_LOADED -> ENGINE_EVENT_FILE_LOADED;
 *   END_FILE -> ENGINE_EVENT_END_OF_FILE after a full paced play-through
 *   ("make sure it loads before exiting" becomes: every frame popped,
 *   tally >= 40 on a 2 s / 25 fps fixture, state ENDED).
 * - quit + SHUTDOWN wait -> engine_destroy (no quit command / SHUTDOWN edge
 *   is asserted here; teardown is teardown).
 * - Negative edge added: loading a nonexistent path must fail loudly
 *   (rc != 0), leave state IDLE, and arm engine_last_error — mpv would log
 *   through the debug tap instead.
 *
 * Usage: mpv_file_loading <fixture.mp4>
 */
#include "common.h"

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "smoke.mp4";

    /* ── negative: missing file on an isolated context ── */
    {
        struct engine_ctx *bad = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(bad != NULL, "neg: engine_create returned non-NULL");
        if (bad == NULL)
            return 1;
        int rc = engine_load_file(bad, "/nonexistent/path/xyz-nope.mp4");
        CHECK(rc == -2, "neg: load of missing file rejected with -2 (DecodeError) (rc=%d)", rc);
        CHECK(engine_state(bad) == ENGINE_STATE_IDLE,
              "neg: state stays IDLE after failed load (got %d)",
              engine_state(bad));
        CHECK(engine_last_error(bad) != NULL,
              "neg: engine_last_error armed after failed load");
        engine_destroy(bad);
    }

    /* ── positive: load -> FILE_LOADED -> play -> every frame -> EOF ── */
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    CHECK(engine_load_file(ctx, path) == 0, "load %s rc=0", path);
    double dur = -1.0;
    int got = wait_file_loaded(ctx, &dur, 15.0);
    CHECK(got == 1, "FILE_LOADED arrived (got=%d)", got);
    CHECK(dur > 1.5 && dur < 2.5, "loaded duration %.3f in [1.5, 2.5]", dur);
    CHECK(engine_state(ctx) == ENGINE_STATE_PAUSED,
          "state PAUSED after load (got %d)", engine_state(ctx));
    CHECK(engine_position(ctx) == 0.0, "position 0.0 after load (got %.3f)",
          engine_position(ctx));

    /* mpv "loads before exiting": play the whole file, popping EVERY frame
     * until END_OF_FILE (single-entry queue, so no playlist auto-advance).
     * Drain shape mirrors eof.c: short event polls interleaved with
     * drain-all inner loops (a long blocking wait would let evict-oldest
     * drop clock-paced frames between pops), plus a post-EOF final drain. */
    CHECK(engine_play(ctx) == 0, "play rc=0");
    int frames = 0;
    int eof = 0;
    double deadline = mono_now() + 30.0;
    while (mono_now() < deadline && !eof) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.05);
        if (r == 1 && ev.event_type == ENGINE_EVENT_END_OF_FILE)
            eof = 1;
        struct engine_frame *fr;
        while ((fr = engine_acquire_frame(ctx)) != NULL) {
            ++frames;
            engine_release_frame(ctx, fr);
        }
    }
    {
        struct engine_frame *fr;
        while ((fr = engine_acquire_frame(ctx)) != NULL) {
            ++frames;
            engine_release_frame(ctx, fr);
        }
    }
    CHECK(eof == 1, "END_OF_FILE arrived after full play-through");
    CHECK(frames >= 40, "frame tally %d >= 40 (2 s @ 25 fps)", frames);
    CHECK(engine_state(ctx) == ENGINE_STATE_ENDED,
          "state ENDED after EOF (got %d)", engine_state(ctx));

    return finish(ctx, "mpv_file_loading");
}
