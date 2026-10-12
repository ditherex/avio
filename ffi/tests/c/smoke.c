/* smoke.c — load -> play -> N paced frames -> seek(0.5) -> SEEK_DONE ~= 0.5
 * -> post-seek frame PTS lower-bound assert.
 *
 * Fixture: 2 s, 25 fps mpeg4, keyframes every 12 frames (0.48 s). A seek to
 * 0.5 snaps back to the 0.48 keyframe (mpv demux_lavf BACKWARD semantics),
 * while SEEK_DONE reports the REQUESTED target (0.5).
 *
 * The post-seek PTS check is deliberately a LOWER BOUND (pts >= 0.4), not an
 * equality: the seek flush clears the output queue, so any frame popped after
 * SEEK_DONE is genuinely post-seek, but with evict-oldest + un-paced decode
 * the freshest post-seek frame by pop time could be near EOF rather than at
 * the seek target.
 *
 * Usage: smoke <fixture.mp4>
 */
#include "common.h"

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "smoke.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    /* S1 introspection names (libmpv parity rows 4/5/35): statics, no file
     * needed. client_name/id are single-ctx constants; event_name covers the
     * 9 ENGINE_EVENT_* codes and is NULL for anything else. */
    const char *cname = engine_client_name(ctx);
    CHECK(cname != NULL && strcmp(cname, "avio-engine") == 0,
          "client_name=\"%s\" (want \"avio-engine\")", cname ? cname : "(null)");
    CHECK(engine_client_id(ctx) == 1, "client_id==1 (got %" PRId64 ")",
          engine_client_id(ctx));
    const char *ename = engine_event_name(ENGINE_EVENT_FILE_LOADED);
    CHECK(ename != NULL && strcmp(ename, "file-loaded") == 0,
          "event_name(FILE_LOADED)=\"%s\"", ename ? ename : "(null)");
    CHECK(engine_event_name(ENGINE_EVENT_PROPERTY_CHANGED) != NULL &&
          strcmp(engine_event_name(ENGINE_EVENT_PROPERTY_CHANGED),
                 "property-change") == 0,
          "event_name(PROPERTY_CHANGED)=\"property-change\"");
    CHECK(engine_event_name(9999) == NULL, "event_name(9999)==NULL");

    CHECK(engine_load_file(ctx, path) == 0, "load %s rc=0", path);

    double dur = -1.0;
    int got = wait_file_loaded(ctx, &dur, 15.0);
    CHECK(got == 1, "FILE_LOADED arrived (got=%d)", got);
    CHECK(dur > 1.5 && dur < 2.5, "loaded duration %.3f in [1.5, 2.5]", dur);
    CHECK(engine_state(ctx) == ENGINE_STATE_PAUSED, "state PAUSED after load (got %d)",
          engine_state(ctx));
    CHECK(engine_position(ctx) == 0.0, "position 0.0 after load (got %.3f)",
          engine_position(ctx));
    /* Facade audio-delay surface: the smoke fixture is video-only (testsrc2 +
     * mpeg4, no audio track), so no pump is wired and delay is unavailable. */
    CHECK(engine_audio_delay(ctx) == -1.0, "audio_delay -1.0 on video-only file (got %.3f)",
          engine_audio_delay(ctx));

    CHECK(engine_play(ctx) == 0, "play rc=0");

    /* N paced frames straight from segment start: pts 0.000/0.040/0.080. */
    double pts[3] = { -1.0, -1.0, -1.0 };
    uint32_t w = 0, h = 0;
    int frame_ok = 1;
    for (int i = 0; i < 3; i++) {
        struct engine_frame *f = poll_frame(ctx, 10.0);
        if (f == NULL) {
            frame_ok = 0;
            break;
        }
        pts[i] = engine_frame_pts(f);
        if (i == 0) {
            w = engine_frame_width(f);
            h = engine_frame_height(f);
        }
        printf("info - pre-seek frame %d pts=%.3f\n", i, pts[i]);
        engine_release_frame(ctx, f);
    }
    CHECK(frame_ok, "acquired 3 pre-seek frames");
    if (frame_ok) {
        CHECK(pts[0] >= -0.001 && pts[0] <= 0.08, "first frame pts=%.3f near 0", pts[0]);
        CHECK(pts[1] - pts[0] > 0.03 && pts[1] - pts[0] < 0.05,
              "paced step1 %.3f (~0.04)", pts[1] - pts[0]);
        CHECK(pts[2] - pts[1] > 0.03 && pts[2] - pts[1] < 0.05,
              "paced step2 %.3f (~0.04)", pts[2] - pts[1]);
        CHECK(w == 64 && h == 48, "frame dims %" PRIu32 "x%" PRIu32 " (want 64x48)", w, h);
    }

    CHECK(engine_seek(ctx, 0.5) == 0, "seek(0.5) rc=0");

    double seek_pos = -1.0;
    got = wait_seek_done(ctx, &seek_pos, 15.0);
    CHECK(got == 1, "SEEK_DONE arrived (got=%d)", got);
    CHECK(seek_pos > 0.48 && seek_pos < 0.52, "seek_done pos=%.3f ~= 0.5", seek_pos);

    /* Clock was frozen at the target by engine_seek; the first post-seek
     * frame re-anchors it to the 0.48 keyframe and resumes. Either way the
     * poll must land near the target, not run away. */
    double p = engine_position(ctx);
    CHECK(p > 0.4 && p < 0.7, "pos_after_seek=%.3f near target", p);

    struct engine_frame *f = poll_frame(ctx, 10.0);
    CHECK(f != NULL, "post-seek frame arrived");
    if (f != NULL) {
        double post_pts = engine_frame_pts(f);
        printf("info - post-seek frame pts=%.3f\n", post_pts);
        CHECK(post_pts >= 0.4, "post-seek frame pts=%.3f >= 0.4 (lower bound)", post_pts);
        engine_release_frame(ctx, f);
    }

    /* S3 command_argv (libmpv parity row 18): argv joined with single
     * spaces, delegated to the engine_command internals. Toggle pause
     * twice (state must flip and restore); unknown command -> -6;
     * null/empty edges -> -100. */
    {
        int st_before = engine_state(ctx);
        const char *toggle[] = { "cycle", "pause" };
        CHECK(engine_command_argv(ctx, toggle, 2) == 0, "command_argv cycle pause rc=0");
        int st_after = engine_state(ctx);
        CHECK(st_after != st_before, "argv toggle flipped state %d -> %d",
              st_before, st_after);
        CHECK(engine_command_argv(ctx, toggle, 2) == 0, "command_argv cycle pause (back) rc=0");
        CHECK(engine_state(ctx) == st_before, "argv toggle restored state %d",
              engine_state(ctx));
        const char *bogus[] = { "frobnicate" };
        CHECK(engine_command_argv(ctx, bogus, 1) == -6, "command_argv unknown -> -6");
        CHECK(engine_command_argv(ctx, NULL, 2) == -100, "command_argv null argv -> -100");
        CHECK(engine_command_argv(ctx, toggle, 0) == -100, "command_argv argc 0 -> -100");
        CHECK(engine_command_argv(NULL, toggle, 2) == -100, "command_argv null ctx -> -100");
    }

    /* S4 wall clock (libmpv parity rows 13-14): global monotonic clock, not
     * playback position. Warm up the process epoch first (the first read
     * anchors it, so it can legitimately be 0), sleep past microsecond
     * granularity, then assert ordered positive reads with ns ~= us*1000;
     * null ctx -> -1 (documented divergence: mpv answers regardless). */
    {
        engine_get_time_us(ctx);
        sleep_ms(2);
        int64_t t_us = engine_get_time_us(ctx);
        int64_t t_ns = engine_get_time_ns(ctx);
        CHECK(t_us > 0 && t_ns > 0, "wall clock positive (us=%" PRId64 " ns=%" PRId64 ")",
              t_us, t_ns);
        int64_t drift = t_ns - t_us * 1000;
        if (drift < 0)
            drift = -drift;
        CHECK(drift < 1000000, "ns ~= us*1000 (drift %" PRId64 " ns < 1ms)", drift);
        CHECK(engine_get_time_us(ctx) >= t_us, "us non-decreasing");
        CHECK(engine_get_time_ns(ctx) >= t_ns, "ns non-decreasing");
        CHECK(engine_get_time_us(NULL) == -1, "null ctx us -> -1");
        CHECK(engine_get_time_ns(NULL) == -1, "null ctx ns -> -1");
        CHECK(engine_audio_delay(NULL) == -1.0, "null ctx audio_delay -> -1.0");
    }

    return finish(ctx, "smoke");
}
