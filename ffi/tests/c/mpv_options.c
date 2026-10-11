/* mpv_options.c — port of mpv's test/libmpv_test_options.c (139 lines).
 *
 * mpv original: set_option + set_property for screen-name (string),
 * save-position-on-quit (flag), cursor-autohide (int), speed (double) and
 * fs-screen-name/shuffle/sub-pos/window-scale; read each back; then a NODE
 * read of idle-active asserting MPV_FORMAT_FLAG with value 1.
 *
 * engine_* mapping — ONLY engine-supported keys port; everything else is a
 * SKIP recorded in-code (each probe must resolve to the not-found sentinel,
 * proving the name is outside our property table rather than silently
 * accepted):
 * - speed (double) ............ engine_set_property/get_property (+ string +
 *   format rows). PORTED.
 * - volume (double, extra) ..... set/get/string/del-default round-trip.
 *   PORTED (mpv-adjacent numeric knob; exercises the same DOUBLE path).
 * - mute (flag) ................ set/get/string("yes"/"no")/format==FLAG.
 *   PORTED as extra FLAG-format coverage: mpv pins the declared-type row by
 *   asserting idle-active's NODE format is FLAG with value 1; idle-active
 *   itself has no engine_* symbol (SKIP-probed below), so mute carries the
 *   same row every flag property must satisfy.
 * - pause (flag alias) ......... set -> state flips (needs a loaded file).
 *   PORTED.
 * - screen-name / save-position-on-quit / cursor-autohide / fs-screen-name /
 *   shuffle / sub-pos / window-scale / idle-active ... SKIPPED: no engine_*
 *   symbol backs them (display/config/subtitle/clipboard surface our ABI
 *   does not define). Probed via observe/get/set/format below.
 *
 * Usage: mpv_options <fixture.mp4>
 */
#include "common.h"

static int dbl_eq(double a, double b)
{
    double d = a - b;
    if (d < 0.0)
        d = -d;
    return d < 1e-9;
}

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "smoke.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    /* ── speed (DOUBLE): set/get/string/format ── */
    CHECK(engine_set_property(ctx, "speed", 1.5) == 0, "01 set speed=1.5 rc=0");
    CHECK(dbl_eq(engine_get_property(ctx, "speed"), 1.5),
          "02 speed reads back 1.5 (got %.3f)", engine_get_property(ctx, "speed"));
    CHECK(engine_set_property_string(ctx, "speed", "2.0") == 0,
          "03 set speed via string \"2.0\" rc=0");
    CHECK(dbl_eq(engine_get_property(ctx, "speed"), 2.0),
          "04 speed reads back 2.0 (got %.3f)", engine_get_property(ctx, "speed"));
    CHECK(engine_get_property_format(ctx, "speed") == ENGINE_FORMAT_DOUBLE,
          "05 speed format==DOUBLE (got %d)",
          engine_get_property_format(ctx, "speed"));

    /* ── volume (DOUBLE): set/get/string/edges/del-default ── */
    CHECK(engine_set_property(ctx, "volume", 75.0) == 0, "06 set volume=75 rc=0");
    CHECK(dbl_eq(engine_get_property(ctx, "volume"), 75.0),
          "07 volume reads back 75 (got %.3f)", engine_get_property(ctx, "volume"));
    CHECK(engine_set_property(ctx, "volume", 999.0) == -100,
          "08 set volume=999 out-of-range -> -100");
    CHECK(dbl_eq(engine_get_property(ctx, "volume"), 75.0),
          "09 volume unchanged after rejected set (got %.3f)",
          engine_get_property(ctx, "volume"));
    CHECK(engine_del_property(ctx, "volume") == 0, "10 del volume rc=0");
    CHECK(dbl_eq(engine_get_property(ctx, "volume"), 100.0),
          "11 volume back to default 100 (got %.3f)",
          engine_get_property(ctx, "volume"));

    /* ── mute (FLAG): extra coverage for the FLAG-format row mpv pins via
     * idle-active (which itself is SKIP-probed below) ── */
    CHECK(engine_get_property_format(ctx, "mute") == ENGINE_FORMAT_FLAG,
          "12 mute format==FLAG (got %d)", engine_get_property_format(ctx, "mute"));
    CHECK(engine_set_property(ctx, "mute", 1.0) == 0, "13 set mute=1 rc=0");
    CHECK(dbl_eq(engine_get_property(ctx, "mute"), 1.0),
          "14 mute reads back 1 (got %.1f)", engine_get_property(ctx, "mute"));
    {
        char *s = NULL;
        int rc = engine_get_property_string(ctx, "mute", &s);
        CHECK(rc == 0 && s != NULL && strcmp(s, "yes") == 0,
              "15 mute string=\"%s\" (want \"yes\")", s ? s : "(null)");
        if (s != NULL)
            engine_free(s);
    }
    CHECK(engine_set_property_string(ctx, "mute", "no") == 0,
          "16 set mute via string \"no\" rc=0");
    CHECK(dbl_eq(engine_get_property(ctx, "mute"), 0.0),
          "17 mute reads back 0 (got %.1f)", engine_get_property(ctx, "mute"));

    /* ── pause alias (needs a loaded file: play/pause act on a session) ── */
    CHECK(engine_load_file(ctx, path) == 0, "18 load %s rc=0", path);
    {
        double d = -1.0;
        CHECK(wait_file_loaded(ctx, &d, 15.0) == 1, "19 FILE_LOADED arrived");
    }
    /* pause/play are idempotent success on the current state (no-op paths
     * return 0): the alias is exercised in both directions from valid
     * states, and the no-op paths are pinned again in rows 35-38 below. */
    CHECK(engine_play(ctx) == 0, "20 play rc=0 (enter PLAYING)");
    CHECK(engine_state(ctx) == ENGINE_STATE_PLAYING,
          "21 state PLAYING after play (got %d)", engine_state(ctx));
    CHECK(engine_set_property(ctx, "pause", 1.0) == 0, "22 set pause=1 rc=0");
    CHECK(engine_state(ctx) == ENGINE_STATE_PAUSED,
          "23 pause=1 parks state PAUSED (got %d)", engine_state(ctx));
    CHECK(engine_set_property(ctx, "pause", 0.0) == 0, "24 set pause=0 rc=0");
    CHECK(engine_state(ctx) == ENGINE_STATE_PLAYING,
          "25 pause=0 resumes PLAYING (got %d)", engine_state(ctx));
    CHECK(engine_pause(ctx) == 0, "26 pause() rc=0 (leave PAUSED)");

    /* ── SKIP record: unsupported mpv option/property names ── */
    CHECK(engine_observe_property(ctx, 801u, "shuffle") == -6,
          "27 SKIP shuffle: observe unknown -> -6");
    CHECK(engine_observe_property(ctx, 802u, "sub-pos") == -6,
          "28 SKIP sub-pos: observe unknown -> -6");
    CHECK(engine_get_property(ctx, "window-scale") == -1.0,
          "29 SKIP window-scale: get unavailable sentinel -1");
    CHECK(engine_set_property(ctx, "screen-name", 1.0) == -6,
          "30 SKIP screen-name: set unknown -> -6");
    CHECK(engine_get_property_format(ctx, "save-position-on-quit") == -1,
          "31 SKIP save-position-on-quit: format unknown -> -1");
    {
        char *s = NULL;
        CHECK(engine_get_property_string(ctx, "cursor-autohide", &s) == -6,
              "32 SKIP cursor-autohide: string unknown -> -6");
    }
    CHECK(engine_del_property(ctx, "fs-screen-name") == -6,
          "33 SKIP fs-screen-name: del unknown -> -6");
    CHECK(engine_get_property_format(ctx, "idle-active") == -1,
          "34 SKIP idle-active: format unknown -> -1");

    /* ── idempotent no-op paths (pause-on-Paused / play-on-Playing == 0) ── */
    CHECK(engine_pause(ctx) == 0, "35 pause() again while PAUSED rc=0");
    CHECK(engine_state(ctx) == ENGINE_STATE_PAUSED,
          "36 state still PAUSED (got %d)", engine_state(ctx));
    CHECK(engine_play(ctx) == 0, "37 play() rc=0 (resume PLAYING)");
    CHECK(engine_play(ctx) == 0, "38 play() again while PLAYING rc=0");
    CHECK(engine_state(ctx) == ENGINE_STATE_PLAYING,
          "39 state still PLAYING (got %d)", engine_state(ctx));

    return finish(ctx, "mpv_options");
}
