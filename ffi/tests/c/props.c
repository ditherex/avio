/* props.c — 37 checks over the pollable-property + observe API.
 *
 * Covers: pre-load sentinels (position/duration -1, state IDLE, play/seek
 * rejected, unknown property -6); post-load polls (PAUSED, pos 0, duration);
 * play + position advance; observe initial events for position/duration/state
 * + duplicate-id rejection (-5); seek-target-while-seeking (frozen clock
 * reports the target, play-while-seeking accepted, second seek coalesces and
 * the completion settles at the LAST target); unobserve incl. mpv semantics
 * that events queued before unobserve are KEPT (drain in-flight first, then
 * assert quiet); unobserve-unknown (0) and unobserve-all; del_property
 * set -> del -> get round-trip to defaults + read-only/unknown rejection;
 * position reset on reload.
 *
 * Usage: props <fixture.mp4>
 */
#include "common.h"

#define ID_POS 101u
#define ID_DUR 102u
#define ID_STATE 103u

/* Wait up to timeout_s for a PROPERTY_CHANGED event with the given id+kind,
 * ignoring everything else. Returns 1 with *val_out set, 0 on timeout,
 * <0 on engine error. */
static int wait_prop(struct engine_ctx *ctx, uint64_t id, int kind,
                     double *val_out, double timeout_s)
{
    double deadline = mono_now() + timeout_s;
    while (mono_now() < deadline) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.25);
        if (r < 0)
            return r;
        if (r == 0)
            continue;
        if (ev.event_type == ENGINE_EVENT_PROPERTY_CHANGED &&
            ev.data.property.property_id == id &&
            ev.data.property.property_kind == kind) {
            if (val_out)
                *val_out = ev.data.property.property_value;
            return 1;
        }
    }
    return 0;
}

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "smoke.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    if (ctx == NULL) {
        printf("FAIL - engine_create returned NULL\n");
        return 1;
    }

    /* ── pre-load sentinels (1-6) ── */
    CHECK(engine_position(ctx) == -1.0, "01 pre-load position sentinel -1 (got %.3f)",
          engine_position(ctx));
    CHECK(engine_duration(ctx) == -1.0, "02 pre-load duration sentinel -1 (got %.3f)",
          engine_duration(ctx));
    CHECK(engine_state(ctx) == ENGINE_STATE_IDLE, "03 pre-load state IDLE (got %d)",
          engine_state(ctx));
    int play_no_file_rc = engine_play(ctx);
    CHECK(play_no_file_rc != 0, "04 play with no file rejected (rc=%d)", play_no_file_rc);
    CHECK(engine_seek(ctx, 1.0) != 0, "05 seek with no file rejected");
    CHECK(engine_observe_property(ctx, 900u, "no-such-property") == -6,
          "06 observe unknown property -> -6");

    /* ── post-load polls (7-11) ── */
    CHECK(engine_load_file(ctx, path) == 0, "07 load %s rc=0", path);
    double dur = -1.0;
    int got = wait_file_loaded(ctx, &dur, 15.0);
    CHECK(got == 1 && dur > 1.5 && dur < 2.5, "08 FILE_LOADED duration %.3f", dur);
    CHECK(engine_state(ctx) == ENGINE_STATE_PAUSED, "09 state PAUSED after load (got %d)",
          engine_state(ctx));
    CHECK(engine_position(ctx) == 0.0, "10 position 0.0 after load (got %.3f)",
          engine_position(ctx));
    CHECK(engine_duration(ctx) > 1.5 && engine_duration(ctx) < 2.5,
          "11 duration poll %.3f ~= loaded %.3f", engine_duration(ctx), dur);

    /* ── play + advance (12-15) ── */
    CHECK(engine_play(ctx) == 0, "12 play rc=0");
    CHECK(engine_state(ctx) == ENGINE_STATE_PLAYING, "13 state PLAYING (got %d)",
          engine_state(ctx));
    double p0 = engine_position(ctx);
    sleep_ms(300);
    double p1 = engine_position(ctx);
    CHECK(p1 > p0, "14 position advances %.3f -> %.3f", p0, p1);
    CHECK(engine_duration(ctx) > 1.5 && engine_duration(ctx) < 2.5,
          "15 duration poll stable while playing (%.3f)", engine_duration(ctx));

    /* ── observe (16-22) ── */
    CHECK(engine_observe_property(ctx, ID_POS, "position") == 0, "16 observe position rc=0");
    double v = -99.0;
    got = wait_prop(ctx, ID_POS, ENGINE_PROPERTY_POSITION, &v, 5.0);
    CHECK(got == 1 && v >= 0.0 && v <= dur + 0.01, "17 initial position event value=%.3f", v);
    CHECK(engine_observe_property(ctx, ID_DUR, "duration") == 0, "18 observe duration rc=0");
    v = -99.0;
    got = wait_prop(ctx, ID_DUR, ENGINE_PROPERTY_DURATION, &v, 5.0);
    CHECK(got == 1 && v > 1.5 && v < 2.5, "19 initial duration event value=%.3f", v);
    CHECK(engine_observe_property(ctx, ID_STATE, "state") == 0, "20 observe state rc=0");
    v = -99.0;
    got = wait_prop(ctx, ID_STATE, ENGINE_PROPERTY_STATE, &v, 5.0);
    CHECK(got == 1 && (int)v == ENGINE_STATE_PLAYING,
          "21 initial state event value=%.0f (PLAYING)", v);
    CHECK(engine_observe_property(ctx, ID_POS, "state") == -5,
          "22 duplicate observer id rejected (-> -5)");

    /* ── seek-target-while-seeking (23-28) ── */
    CHECK(engine_seek(ctx, 0.5) == 0, "23 seek(0.5) rc=0");
    double frozen = engine_position(ctx);
    CHECK(frozen > 0.49 && frozen < 0.51, "24 position frozen at target %.3f", frozen);
    CHECK(engine_play(ctx) == 0, "25 play-while-seeking accepted (rc=0)");
    CHECK(engine_seek(ctx, 1.0) == 0, "26 second seek(1.0) coalesces (rc=0)");

    /* First completion carries either target (coalescing may merge them);
     * keep draining briefly so a trailing completion can land, then require
     * the LAST one at the final target. */
    double first_pos = -1.0, last_pos = -1.0;
    got = wait_seek_done(ctx, &first_pos, 15.0);
    int first_sane = got == 1 &&
        ((first_pos > 0.45 && first_pos < 0.55) || (first_pos > 0.95 && first_pos < 1.05));
    /* Sample the position NOW (milliseconds after SEEK_DONE): the clock has
     * just re-anchored (or is frozen at the target), so this reads the anchor
     * with ~zero wall drift. Sampling after the settle loop below races
     * playback (observed 1.36–1.72 even paused — the settle window itself
     * burns ~0.4 s of play time). */
    double pnow_at_done = engine_position(ctx);
    int pnow_ok = pnow_at_done > 0.4 && pnow_at_done < 1.15;
    if (got == 1) {
        last_pos = first_pos;
        double settle = mono_now() + 0.4;
        while (mono_now() < settle) {
            struct engine_event_t ev;
            int r = engine_wait_event(ctx, &ev, 0.1);
            if (r == 1 && ev.event_type == ENGINE_EVENT_SEEK_DONE) {
                last_pos = ev.data.seek_position_seconds;
                settle = mono_now() + 0.4;
            }
        }
    }
    int settled = last_pos > 0.95 && last_pos < 1.05;
    CHECK(first_sane && settled, "27 SEEK_DONE first=%.3f sane, settles at last=%.3f (~=1.0)",
          first_pos, last_pos);
    CHECK(pnow_ok, "28 position at SEEK_DONE %.3f (anchor, sampled pre-drift)", pnow_at_done);

    /* ── unobserve (29-31) ──
     * mpv does NOT withdraw events queued before unobserve, so drain the
     * in-flight id-101 events first, then require silence for that id. */
    int n_removed = engine_unobserve_property(ctx, ID_POS);
    int quiet_ok = (n_removed == 1);
    int inflight = 0;
    double t = mono_now() + 0.5;
    while (mono_now() < t) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.1);
        if (r == 1 && ev.event_type == ENGINE_EVENT_PROPERTY_CHANGED &&
            ev.data.property.property_id == ID_POS)
            ++inflight;
    }
    printf("info - drained %d in-flight id-%u events after unobserve\n", inflight, ID_POS);
    t = mono_now() + 1.5;
    while (mono_now() < t) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.1);
        if (r == 1 && ev.event_type == ENGINE_EVENT_PROPERTY_CHANGED &&
            ev.data.property.property_id == ID_POS)
            quiet_ok = 0;
    }
    CHECK(quiet_ok, "29 unobserve(101)->%d, %d in-flight kept, then quiet for id-101",
          n_removed, inflight);
    CHECK(engine_unobserve_property(ctx, 999u) == 0, "30 unobserve unknown id -> 0");
    CHECK(engine_unobserve_property(ctx, 0u) == 2, "31 unobserve-all removed 2 (102,103)");

    /* ── del_property (32-36, libmpv parity S2): set -> del -> get
     * round-trip back to defaults; read-only + unknown rejection. */
    CHECK(engine_set_property(ctx, "volume", 25.0) == 0, "32 set volume=25 rc=0");
    CHECK(engine_del_property(ctx, "volume") == 0, "33 del volume rc=0");
    CHECK(engine_get_property(ctx, "volume") == 100.0,
          "34 volume back to default 100 (got %.3f)", engine_get_property(ctx, "volume"));
    CHECK(engine_del_property(ctx, "duration") == -6,
          "35 del read-only duration -> -6");
    CHECK(engine_del_property(ctx, "no-such-property") == -6,
          "36 del unknown property -> -6");

    /* ── reload resets position (37) ── */
    int rc = engine_load_file(ctx, path);
    double dur2 = -1.0;
    int got2 = (rc == 0) ? wait_file_loaded(ctx, &dur2, 15.0) : 0;
    CHECK(rc == 0 && got2 == 1 && engine_state(ctx) == ENGINE_STATE_PAUSED &&
          engine_position(ctx) == 0.0,
          "37 reload: rc=%d loaded=%d state=%d pos=%.3f (reset to 0)",
          rc, got2, engine_state(ctx), engine_position(ctx));

    return finish(ctx, "props");
}
