/* eof.c — seek-clamp to duration, EndOfFile after last frame, ENDED state.
 *
 * Flow: load -> seek(99.0) while paused (clamps to duration: the frozen
 * clock reports it synchronously) -> seek(0.0) back (coalesced; a single
 * SEEK_DONE at the final target) -> play -> pop EVERY frame until
 * EndOfFile -> state ENDED, position/duration at end -> post-EOF seek(0.5)
 * resumes with SEEK_DONE + frames.
 *
 * A seek straight to EOF produces no post-seek frames, hence no SEEK_DONE
 * for the clamp seek itself — the clamp is proven by the position poll, and
 * EOF is proven after a full paced play-through so "after the last frame"
 * is literal: the final frame PTS sits just under the duration.
 *
 * Usage: eof <fixture.mp4>
 */
#include "common.h"

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "smoke.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    CHECK(engine_load_file(ctx, path) == 0, "load %s rc=0", path);

    double dur = -1.0;
    int got = wait_file_loaded(ctx, &dur, 15.0);
    CHECK(got == 1, "FILE_LOADED arrived (got=%d)", got);
    CHECK(dur > 1.5 && dur < 2.5, "duration %.3f in [1.5, 2.5]", dur);

    /* Seek-clamp: 99 s on a ~2 s file clamps to duration. The clock freeze
     * inside engine_seek makes the clamp visible synchronously. */
    CHECK(engine_seek(ctx, 99.0) == 0, "seek(99.0) rc=0");
    double clamped = engine_position(ctx);
    CHECK(clamped > dur - 0.02 && clamped <= dur + 0.001,
          "seek clamped: position %.3f ~= duration %.3f", clamped, dur);

    /* Rewind while the clamp seek is in flight (coalesce: one SEEK_DONE at 0). */
    CHECK(engine_seek(ctx, 0.0) == 0, "seek(0.0) back rc=0");
    CHECK(engine_play(ctx) == 0, "play rc=0");

    double seek_pos = -1.0;
    got = wait_seek_done(ctx, &seek_pos, 15.0);
    CHECK(got == 1, "SEEK_DONE arrived (got=%d)", got);
    CHECK(seek_pos > -0.02 && seek_pos < 0.02, "seek_done pos=%.3f ~= 0.0", seek_pos);

    /* First frame of the rewound segment. */
    struct engine_frame *f = poll_frame(ctx, 10.0);
    CHECK(f != NULL, "first frame after rewind arrived");
    if (f != NULL) {
        printf("info - first frame pts=%.3f\n", engine_frame_pts(f));
        engine_release_frame(ctx, f);
    }

    /* Pop every frame until EndOfFile. Presentation is clock-paced at 25 fps
     * while this loop pops within milliseconds, so evict-oldest never drops:
     * expect ~all 50 frames, the last at pts ~= dur - 0.04. */
    int frames = 0;
    double max_pts = -1.0;
    int eof = 0;
    double deadline = mono_now() + 30.0;
    while (mono_now() < deadline && !eof) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.05);
        if (r == 1 && ev.event_type == ENGINE_EVENT_END_OF_FILE)
            eof = 1;
        struct engine_frame *fr;
        while ((fr = engine_acquire_frame(ctx)) != NULL) {
            double p = engine_frame_pts(fr);
            if (p > max_pts)
                max_pts = p;
            ++frames;
            engine_release_frame(ctx, fr);
        }
    }
    /* One last drain: frames presented just ahead of the EOF marker. */
    struct engine_frame *fr;
    while ((fr = engine_acquire_frame(ctx)) != NULL) {
        double p = engine_frame_pts(fr);
        if (p > max_pts)
            max_pts = p;
        ++frames;
        engine_release_frame(ctx, fr);
    }
    printf("info - drained %d frames, max_pts=%.3f, dur=%.3f\n", frames, max_pts, dur);
    CHECK(eof == 1, "EndOfFile arrived after the last frame");
    CHECK(frames >= 40 && max_pts > dur - 0.15,
          "frame tally %d >= 40 and max_pts %.3f within 0.15 of dur %.3f",
          frames, max_pts, dur);

    CHECK(engine_state(ctx) == ENGINE_STATE_ENDED, "state ENDED (got %d)",
          engine_state(ctx));
    double pend = engine_position(ctx);
    double dend = engine_duration(ctx);
    CHECK(pend > dur - 0.05 && pend <= dur + 0.001 && dend > dur - 0.01 && dend < dur + 0.01,
          "at end: position %.3f ~= duration %.3f (polled %.3f)", pend, dur, dend);

    /* Post-EOF seek resumes decoding (decode thread parks for seek/shutdown). */
    CHECK(engine_seek(ctx, 0.5) == 0, "post-EOF seek(0.5) rc=0");
    seek_pos = -1.0;
    got = wait_seek_done(ctx, &seek_pos, 15.0);
    CHECK(got == 1 && seek_pos > 0.48 && seek_pos < 0.52,
          "post-EOF SEEK_DONE pos=%.3f ~= 0.5", seek_pos);
    f = poll_frame(ctx, 10.0);
    CHECK(f != NULL, "post-EOF-resume frame arrived");
    if (f != NULL) {
        double p = engine_frame_pts(f);
        CHECK(p >= 0.4, "resumed frame pts=%.3f >= 0.4", p);
        engine_release_frame(ctx, f);
    }

    return finish(ctx, "eof");
}
