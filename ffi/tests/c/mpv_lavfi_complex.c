/* mpv_lavfi_complex.c — port of mpv's test/libmpv_test_lavfi_complex.c
 * (71 lines).
 *
 * mpv original: loadfile(file); on FILE_LOADED set property
 * "external-files", run "video-add <file> auto", set "lavfi-complex" to
 * "[vid1] [vid2] vstack [vo]"; wait END_FILE.
 *
 * engine_* mapping: the filter-graph half has NO analog — the engine
 * exposes no filter composition API ("external-files", "video-add",
 * "lavfi-complex" are all unknown names: observe/set/command each answer
 * -6, asserted below as the in-code SKIP record). Ledger
 * `docs/17-mpv-test-ports.md` row 21 records this as NO port
 * (lavfi-complex filter-graph compositing needs a full player loop + vo,
 * outside the product shape); what ports is the
 * input side: mpv's lavfi driving becomes our lavfi-GENERATED fixture
 * (run.sh renders testsrc2 video + sine audio into trackAV.mp4 with the
 * same ffmpeg lavfi recipe), and the test asserts what the engine DOES
 * surface for a composite A/V input — FILE_LOADED stream counts, codec
 * strings, and an acquirable video frame.
 *
 * Usage: mpv_lavfi_complex <av-fixture.mp4>
 */
#include "common.h"

int main(int argc, char **argv)
{
    const char *path = argc > 1 ? argv[1] : "trackAV.mp4";
    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    /* ── SKIP record: no filter-graph analog (each must resolve to -6) ── */
    CHECK(engine_set_property(ctx, "lavfi-complex", 0.0) == -6,
          "SKIP lavfi-complex: set unknown property -> -6");
    CHECK(engine_observe_property(ctx, 701u, "external-files") == -6,
          "SKIP external-files: observe unknown property -> -6");
    {
        const char *vadd[] = { "video-add", "x", "auto" };
        CHECK(engine_command_argv(ctx, vadd, 3) == -6,
              "SKIP video-add: unknown command -> -6");
    }

    /* ── composite A/V input surfaces stream counts + codecs ── */
    CHECK(engine_load_file(ctx, path) == 0, "load %s rc=0", path);
    uint32_t vstreams = 0, astreams = 0;
    double dur = -1.0;
    {
        double deadline = mono_now() + 15.0;
        int got = 0;
        while (mono_now() < deadline) {
            struct engine_event_t ev;
            int r = engine_wait_event(ctx, &ev, 0.25);
            if (r < 0)
                break;
            if (r == 0)
                continue;
            if (ev.event_type == ENGINE_EVENT_FILE_LOADED) {
                dur = ev.data.duration_seconds;
                vstreams = ev.data.file_loaded.video_streams;
                astreams = ev.data.file_loaded.audio_streams;
                got = 1;
                break;
            }
        }
        CHECK(got == 1, "FILE_LOADED arrived with stream counts");
    }
    CHECK(dur > 1.5 && dur < 2.5, "loaded duration %.3f in [1.5, 2.5]", dur);
    CHECK(vstreams == 1, "video_streams==1 (got %" PRIu32 ")", vstreams);
    CHECK(astreams == 1, "audio_streams==1 (got %" PRIu32 ")", astreams);

    char *vcodec = NULL;
    CHECK(engine_get_property_string(ctx, "video-codec", &vcodec) == 0 &&
          vcodec != NULL && strcmp(vcodec, "mpeg4") == 0,
          "video-codec=\"%s\" (want \"mpeg4\")", vcodec ? vcodec : "(null)");
    if (vcodec != NULL)
        engine_free(vcodec);
    char *acodec = NULL;
    CHECK(engine_get_property_string(ctx, "audio-codec", &acodec) == 0 &&
          acodec != NULL && strcmp(acodec, "aac") == 0,
          "audio-codec=\"%s\" (want \"aac\")", acodec ? acodec : "(null)");
    if (acodec != NULL)
        engine_free(acodec);

    /* The video leg of the composite input still presents frames. */
    CHECK(engine_play(ctx) == 0, "play rc=0");
    struct engine_frame *f = poll_frame(ctx, 10.0);
    CHECK(f != NULL, "post-load frame arrived from A/V input");
    if (f != NULL) {
        CHECK(engine_frame_width(f) == 64 && engine_frame_height(f) == 48,
              "frame dims %" PRIu32 "x%" PRIu32 " (want 64x48)",
              engine_frame_width(f), engine_frame_height(f));
        engine_release_frame(ctx, f);
    }

    return finish(ctx, "mpv_lavfi_complex");
}
