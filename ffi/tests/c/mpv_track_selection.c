/* mpv_track_selection.c — port of mpv's test/libmpv_test_track_selection.c
 * (21 KB, 539 lines).
 *
 * mpv original: for each of ~13 fixture files (eng_default.mkv,
 * eng_default_forced.mkv, eng_forced_*.mkv, eng_no_default.mkv, locale*.mkv,
 * multilang*.mkv, multiprograms.ts) set alang, slang, sid, vid, edition,
 * subs-fallback and friends (subs-match-os-language,
 * subs-with-matching-audio), flatten-editions, reload, and assert track-list/N/selected +
 * current-tracks/{audio,sub,video}/{lang,id,program-id} +
 * current-edition/edition-list/track-list/count.
 *
 * engine_* mapping: most of the selection surface does not exist in our
 * ABI — PropertyKind::from_name knows no current-tracks/*, alang, slang,
 * sid, vid, edition*, subs-*, or flatten-editions (every probe below must
 * resolve to the not-found sentinel; that IS the port of those rows — a
 * documented SKIP, not silent acceptance). track-list/track-count ARE known
 * (kinds 16-17, NODE/DOUBLE): rows 18/23 assert the real behaviour. The
 * fixtures (forced/default sub flags, multi-program TS) cannot be
 * lavfi-generated either.
 *
 * What ports is the TrackEntry selection SEMANTICS our engine does own
 * (decode/src/demux.rs TrackEntry -> FILE_LOADED video/audio stream counts
 * + MediaInfo video-codec/audio-codec):
 * - video-only fixture: video_streams==1, audio_streams==0; video-codec set;
 *   audio-codec unavailable; the default (only) video track presents frames
 *   at the fixture dims.
 * - video+audio fixture (run.sh lavfi recipe): video_streams==1,
 *   audio_streams==1; both codec strings set; the video track still presents
 *   frames at its own dims (audio presence disturbs nothing).
 * - reload of the other fixture re-reports (selection follows the load).
 *
 * Usage: mpv_track_selection <video-only.mp4> <video+audio.mp4>
 */
#include "common.h"

/* Load path and capture the FILE_LOADED stream counts. Returns 1 on success
 * with v_out/a_out/dur_out set, 0 on timeout, <0 on engine error. */
static int load_counts(struct engine_ctx *ctx, const char *path,
                       uint32_t *v_out, uint32_t *a_out, double *dur_out)
{
    if (engine_load_file(ctx, path) != 0)
        return -100;
    double deadline = mono_now() + 15.0;
    while (mono_now() < deadline) {
        struct engine_event_t ev;
        int r = engine_wait_event(ctx, &ev, 0.25);
        if (r < 0)
            return r;
        if (r == 0)
            continue;
        if (ev.event_type == ENGINE_EVENT_FILE_LOADED) {
            if (v_out)
                *v_out = ev.data.file_loaded.video_streams;
            if (a_out)
                *a_out = ev.data.file_loaded.audio_streams;
            if (dur_out)
                *dur_out = ev.data.duration_seconds;
            return 1;
        }
    }
    return 0;
}

int main(int argc, char **argv)
{
    const char *vonly = argc > 1 ? argv[1] : "smoke.mp4";
    const char *av = argc > 2 ? argv[2] : "trackAV.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    /* ── video-only input: 1 video track, no audio track ── */
    {
        uint32_t v = 0, a = 0;
        double dur = -1.0;
        int got = load_counts(ctx, vonly, &v, &a, &dur);
        CHECK(got == 1, "01 video-only: FILE_LOADED with counts (got=%d)", got);
        CHECK(v == 1, "02 video-only: video_streams==1 (got %" PRIu32 ")", v);
        CHECK(a == 0, "03 video-only: audio_streams==0 (got %" PRIu32 ")", a);
        char *vc = NULL;
        CHECK(engine_get_property_string(ctx, "video-codec", &vc) == 0 &&
              vc != NULL && strcmp(vc, "mpeg4") == 0,
              "04 video-only: video-codec=\"%s\"", vc ? vc : "(null)");
        if (vc != NULL)
            engine_free(vc);
        char *ac = NULL;
        CHECK(engine_get_property_string(ctx, "audio-codec", &ac) == -5,
              "05 video-only: audio-codec unavailable -> -5 (no audio track)");
        if (ac != NULL)
            engine_free(ac);
        CHECK(engine_play(ctx) == 0, "06 video-only: play rc=0");
        struct engine_frame *f = poll_frame(ctx, 10.0);
        CHECK(f != NULL, "07 video-only: default video track presents frames");
        if (f != NULL) {
            CHECK(engine_frame_width(f) == 64 && engine_frame_height(f) == 48,
                  "08 video-only: frame dims %" PRIu32 "x%" PRIu32,
                  engine_frame_width(f), engine_frame_height(f));
            engine_release_frame(ctx, f);
        }
        CHECK(engine_pause(ctx) == 0, "09 video-only: pause rc=0");
    }

    /* ── video+audio input: both tracks reported, video undisturbed ── */
    {
        uint32_t v = 0, a = 0;
        double dur = -1.0;
        int got = load_counts(ctx, av, &v, &a, &dur);
        CHECK(got == 1, "10 av: FILE_LOADED with counts (got=%d)", got);
        CHECK(v == 1, "11 av: video_streams==1 (got %" PRIu32 ")", v);
        CHECK(a == 1, "12 av: audio_streams==1 (got %" PRIu32 ")", a);
        char *vc = NULL;
        CHECK(engine_get_property_string(ctx, "video-codec", &vc) == 0 &&
              vc != NULL && strcmp(vc, "mpeg4") == 0,
              "13 av: video-codec=\"%s\"", vc ? vc : "(null)");
        if (vc != NULL)
            engine_free(vc);
        char *ac = NULL;
        CHECK(engine_get_property_string(ctx, "audio-codec", &ac) == 0 &&
              ac != NULL && strcmp(ac, "aac") == 0,
              "14 av: audio-codec=\"%s\"", ac ? ac : "(null)");
        if (ac != NULL)
            engine_free(ac);
        CHECK(engine_play(ctx) == 0, "15 av: play rc=0");
        struct engine_frame *f = poll_frame(ctx, 10.0);
        CHECK(f != NULL, "16 av: video track presents frames with audio present");
        if (f != NULL) {
            CHECK(engine_frame_width(f) == 64 && engine_frame_height(f) == 48,
                  "17 av: frame dims %" PRIu32 "x%" PRIu32 " (own track)",
                  engine_frame_width(f), engine_frame_height(f));
            engine_release_frame(ctx, f);
        }
    }

    /* ── SKIP record: the mpv selection surface has no analog ──
     * (track-list/track-count promoted to real NODE properties by the
     * chapter/track-list slice — kinds 15-17 — so rows 18/23 assert the
     * new behaviour, not unknown-property rejection) */
    CHECK(engine_observe_property(ctx, 901u, "track-list") == 0,
          "18 track-list: observe known NODE property -> 0");
    CHECK(engine_get_property(ctx, "current-tracks/sub/selected") == -1.0,
          "19 SKIP current-tracks: get unavailable sentinel -1");
    CHECK(engine_set_property(ctx, "alang", 0.0) == -6,
          "20 SKIP alang: set unknown -> -6");
    CHECK(engine_set_property(ctx, "slang", 0.0) == -6,
          "21 SKIP slang: set unknown -> -6");
    CHECK(engine_set_property(ctx, "subs-fallback", 0.0) == -6,
          "22 SKIP subs-fallback: set unknown -> -6");
    CHECK(engine_get_property_format(ctx, "track-list") == ENGINE_FORMAT_NODE,
          "23 track-list: format NODE (%d)", ENGINE_FORMAT_NODE);

    return finish(ctx, "mpv_track_selection");
}
