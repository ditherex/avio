/* playlist.c — ABI 0.7 queue: append/get/pos/count, EOF auto-advance,
 * manual prev, clear.
 *
 * Flow (two 1 s fixtures, different frame sizes so entries are
 * distinguishable via acquire width, not just PTS):
 *   append A -> 0, append B -> 1; count == 2.0, pos == 0.0
 *   playlist_get(0) contains "playA.mp4"; get(7) -> -6
 *   prev at first -> -5
 *   load(A) (replace-current keeps pos 0) -> play -> drain to EOF (entry 0)
 *   FILE_LOADED (entry 1, already PLAYING), pos == 1.0, path has "playB.mp4",
 *   first acquired frame is 80 wide (entry B's session)
 *   drain entry 1 to EOF -> stays ENDED, pos still 1.0, no further FILE_LOADED
 *   prev -> 0 (entry 0 reloads, auto-plays), pos == 0.0
 *   clear -> 0, IDLE, count 0.0, pos -1.0
 *
 * Event delivery drives the advance: the wait_event call that returns
 * END_OF_FILE performs the synchronous load of the next entry, so the drain
 * loop below MUST stop at the first EOF (a continued loop would consume
 * entry 1's FILE_LOADED as noise). No observers are registered, so the only
 * bus traffic is WARNING / FILE_LOADED / END_OF_FILE.
 *
 * Usage: playlist <playA.mp4> <playB.mp4>
 */
#include "common.h"

#define ENTRY_TIMEOUT 30.0

/* Drain frames + events until the first END_OF_FILE. Returns 1 on EOF,
 * 0 on timeout, <0 on engine error. *frames_out counts released frames.
 * Stops at the first EOF so a following FILE_LOADED (auto-advance) stays
 * on the bus for the caller. Holds no frame across the advancing wait. */
static int drain_to_eof(struct engine_ctx *ctx, int *frames_out)
{
    int frames = 0;
    int eof = 0;
    double deadline = mono_now() + ENTRY_TIMEOUT;
    while (mono_now() < deadline && !eof) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.05);
        if (r < 0)
            return r;
        if (r == 1 && ev.event_type == ENGINE_EVENT_END_OF_FILE)
            eof = 1;
        struct engine_frame *fr;
        while ((fr = engine_acquire_frame(ctx)) != NULL) {
            ++frames;
            engine_release_frame(ctx, fr);
        }
    }
    if (frames_out)
        *frames_out = frames;
    return eof;
}

int main(int argc, char **argv)
{
    const char *pathA = argc > 1 ? argv[1] : "playA.mp4";
    const char *pathB = argc > 2 ? argv[2] : "playB.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    /* Build the queue. */
    CHECK(engine_playlist_append(ctx, pathA) == 0, "append A -> 0");
    CHECK(engine_playlist_append(ctx, pathB) == 1, "append B -> 1");
    CHECK(engine_get_property(ctx, "playlist-count") == 2.0,
          "playlist-count == 2.0 (got %.1f)",
          engine_get_property(ctx, "playlist-count"));
    CHECK(engine_get_property(ctx, "playlist-pos") == 0.0,
          "playlist-pos == 0.0 (got %.1f)",
          engine_get_property(ctx, "playlist-pos"));

    /* String access. */
    char *p0 = NULL;
    int grc = engine_playlist_get(ctx, 0, &p0);
    CHECK(grc == 0 && p0 != NULL && strstr(p0, "playA.mp4") != NULL,
          "get(0) rc=0 with playA.mp4 (rc=%d %s)", grc, p0 ? p0 : "(null)");
    if (p0 != NULL)
        engine_free(p0);
    char *pbad = (char *)0x1;
    CHECK(engine_playlist_get(ctx, 7, &pbad) == -6, "get(7) -> -6 (oob)");
    CHECK(engine_playlist_get(ctx, -1, &pbad) == -6, "get(-1) -> -6 (oob)");

    /* At the first entry: prev refuses without I/O. */
    CHECK(engine_playlist_prev(ctx) == -5, "prev at first -> -5");

    /* Start entry 0: direct load replaces in place (pos stays 0). */
    CHECK(engine_load_file(ctx, pathA) == 0, "load A rc=0");
    CHECK(engine_get_property(ctx, "playlist-pos") == 0.0,
          "pos still 0.0 after replace-load");
    double dur = -1.0;
    int got = wait_file_loaded(ctx, &dur, 15.0);
    CHECK(got == 1, "FILE_LOADED(A) arrived (got=%d)", got);
    CHECK(dur > 0.8 && dur < 1.3, "A duration %.3f in [0.8, 1.3]", dur);
    CHECK(engine_play(ctx) == 0, "play rc=0");

    /* Play entry 0 to EOF; the dequeuing wait auto-advances to entry 1. */
    int frames0 = 0;
    int eofrc = drain_to_eof(ctx, &frames0);
    CHECK(eofrc == 1, "END_OF_FILE(entry 0) arrived (rc=%d)", eofrc);
    printf("info - entry 0 drained %d frames\n", frames0);
    CHECK(frames0 >= 15, "entry 0 frame tally %d >= 15", frames0);

    /* Boundary composition: FILE_LOADED(entry 1), already Playing. */
    got = wait_file_loaded(ctx, &dur, 15.0);
    CHECK(got == 1, "FILE_LOADED(entry 1) arrived after EOF (got=%d)", got);
    CHECK(engine_state(ctx) == ENGINE_STATE_PLAYING,
          "state PLAYING after auto-advance (got %d)", engine_state(ctx));
    CHECK(engine_get_property(ctx, "playlist-pos") == 1.0,
          "playlist-pos == 1.0 after advance (got %.1f)",
          engine_get_property(ctx, "playlist-pos"));

    /* 0.6 interplay: media refilled for the new entry. */
    char *ppath = NULL;
    int prc = engine_get_property_string(ctx, "path", &ppath);
    CHECK(prc == 0 && ppath != NULL && strstr(ppath, "playB.mp4") != NULL,
          "path is entry B (rc=%d %s)", prc, ppath ? ppath : "(null)");
    if (ppath != NULL)
        engine_free(ppath);

    /* Entry 1 is 80 wide — first acquired frame proves the new session. */
    struct engine_frame *f = poll_frame(ctx, 10.0);
    CHECK(f != NULL, "frame of entry 1 arrived");
    if (f != NULL) {
        uint32_t w = engine_frame_width(f);
        uint32_t h = engine_frame_height(f);
        CHECK(w == 80 && h == 60,
              "entry 1 dims %" PRIu32 "x%" PRIu32 " (want 80x60)", w, h);
        engine_release_frame(ctx, f);
    }

    /* Drain entry 1 to EOF: last entry -> stays ENDED, no further advance. */
    int frames1 = 0;
    eofrc = drain_to_eof(ctx, &frames1);
    CHECK(eofrc == 1, "END_OF_FILE(entry 1) arrived (rc=%d)", eofrc);
    printf("info - entry 1 drained %d frames\n", frames1);
    CHECK(engine_state(ctx) == ENGINE_STATE_ENDED,
          "state ENDED after last entry (got %d)", engine_state(ctx));
    CHECK(engine_get_property(ctx, "playlist-pos") == 1.0,
          "pos still 1.0 at end of queue");
    got = wait_file_loaded(ctx, NULL, 2.0);
    CHECK(got == 0, "no FILE_LOADED follows the last EOF (got=%d)", got);

    /* Manual prev reloads entry 0 and auto-plays. */
    CHECK(engine_playlist_prev(ctx) == 0, "prev -> 0");
    CHECK(engine_state(ctx) == ENGINE_STATE_PLAYING,
          "state PLAYING after prev (got %d)", engine_state(ctx));
    CHECK(engine_get_property(ctx, "playlist-pos") == 0.0,
          "pos back to 0.0 after prev");

    /* Clear stops everything. */
    CHECK(engine_playlist_clear(ctx) == 0, "clear -> 0");
    CHECK(engine_state(ctx) == ENGINE_STATE_IDLE,
          "state IDLE after clear (got %d)", engine_state(ctx));
    CHECK(engine_get_property(ctx, "playlist-count") == 0.0,
          "count 0.0 after clear");
    CHECK(engine_get_property(ctx, "playlist-pos") == -1.0,
          "pos -1.0 after clear");

    return finish(ctx, "playlist");
}
