/* node.c — S6 NODE core over FFI.
 *
 * Covers (no fixture needed; argv[1] ignored):
 *   event_to_node for synthetic FILE_LOADED (duration + stream counts via
 *     the S6 file_loaded member) + PROPERTY_CHANGED (reply-userdata/name/
 *     value), null/unknown edges;
 *   command_node positional-ARRAY dispatch parity with the string form
 *     (set/add/cycle-mute) + MAP rules (_name runs zero-arg commands,
 *     named args -> -6, missing _name -> -100);
 *   command_ret argv + empty-MAP result;
 *   free_node_contents lifecycle (nested free resets to NONE, NULL-safe).
 *
 * Inbound arg trees live on the stack (string pointers aim at literals):
 * the library copies-then-uses and never frees caller memory. Out-nodes
 * from event_to_node/command_ret are malloc'd: freed exactly once with
 * engine_free_node_contents.
 *
 * Usage: node [ignored]
 */
#include "common.h"

/* Find key in a MAP node; NULL when absent or not a map. */
static engine_node_t *map_find(engine_node_t *n, const char *key)
{
    if (n == NULL || n->format != ENGINE_NODE_MAP || n->data.list == NULL)
        return NULL;
    engine_node_list_t *l = n->data.list;
    if (l->num <= 0 || l->values == NULL || l->keys == NULL)
        return NULL;
    for (int i = 0; i < l->num; i++) {
        if (l->keys[i] != NULL && strcmp(l->keys[i], key) == 0)
            return &l->values[i];
    }
    return NULL;
}

static int check_str_node(engine_node_t *n, const char *want)
{
    return n != NULL && n->format == ENGINE_NODE_STRING &&
        n->data.string != NULL && strcmp(n->data.string, want) == 0;
}

static int check_i64_node(engine_node_t *n, int64_t want)
{
    return n != NULL && n->format == ENGINE_NODE_INT64 && n->data.int64 == want;
}

static int check_f64_node(engine_node_t *n, double want)
{
    return n != NULL && n->format == ENGINE_NODE_DOUBLE && n->data.double_ == want;
}

int main(int argc, char **argv)
{
    (void)argc;
    (void)argv;

    /* ── discriminant values reuse mpv_format verbatim ── */
    CHECK(ENGINE_NODE_NONE == 0 && ENGINE_NODE_STRING == 1 &&
          ENGINE_NODE_FLAG == 3 && ENGINE_NODE_INT64 == 4 &&
          ENGINE_NODE_DOUBLE == 5 && ENGINE_NODE_ARRAY == 7 &&
          ENGINE_NODE_MAP == 8,
          "node discriminants match mpv_format (0/1/3/4/5/7/8)");

    struct engine_ctx *ctx = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(ctx != NULL, "engine_create returned non-NULL");
    if (ctx == NULL)
        return 1;

    /* ── event_to_node: synthetic FILE_LOADED ── */
    {
        engine_node_t node = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        struct engine_event_t ev;
        ev.event_type = ENGINE_EVENT_FILE_LOADED;
        ev._pad = 0;
        ev.data.file_loaded.duration_seconds = 5.5;
        ev.data.file_loaded.video_streams = 1;
        ev.data.file_loaded.audio_streams = 2;
        CHECK(engine_event_to_node(&node, &ev) == 0, "event_to_node(FILE_LOADED) rc=0");
        CHECK(node.format == ENGINE_NODE_MAP, "FILE_LOADED node is a MAP");
        CHECK(check_str_node(map_find(&node, "event"), "file-loaded"),
              "FILE_LOADED node event=\"file-loaded\"");
        CHECK(check_i64_node(map_find(&node, "id"), 3), "FILE_LOADED node id=3");
        CHECK(check_f64_node(map_find(&node, "duration"), 5.5),
              "FILE_LOADED node duration=5.5");
        CHECK(check_i64_node(map_find(&node, "video-streams"), 1),
              "FILE_LOADED node video-streams=1");
        CHECK(check_i64_node(map_find(&node, "audio-streams"), 2),
              "FILE_LOADED node audio-streams=2");
        engine_free_node_contents(&node);
        CHECK(node.format == ENGINE_NODE_NONE,
              "free resets FILE_LOADED node to NONE");
    }

    /* ── event_to_node: synthetic PROPERTY_CHANGED ── */
    {
        engine_node_t node = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        struct engine_event_t ev;
        ev.event_type = ENGINE_EVENT_PROPERTY_CHANGED;
        ev._pad = 0;
        ev.data.property.property_id = 7;
        ev.data.property.property_kind = ENGINE_PROPERTY_VOLUME;
        ev.data.property.property_value = 75.0;
        CHECK(engine_event_to_node(&node, &ev) == 0, "event_to_node(PROPERTY_CHANGED) rc=0");
        CHECK(check_str_node(map_find(&node, "event"), "property-change"),
              "prop node event=\"property-change\"");
        CHECK(check_i64_node(map_find(&node, "reply-userdata"), 7),
              "prop node reply-userdata=7");
        CHECK(check_str_node(map_find(&node, "name"), "volume"),
              "prop node name=\"volume\"");
        CHECK(check_f64_node(map_find(&node, "value"), 75.0),
              "prop node value=75.0");
        engine_free_node_contents(&node);
        CHECK(node.format == ENGINE_NODE_NONE, "free resets prop node to NONE");
    }

    /* ── event_to_node edges ── */
    {
        engine_node_t node = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        struct engine_event_t ev;
        ev.event_type = 999;
        ev._pad = 0;
        ev.data.none = 0;
        CHECK(engine_event_to_node(&node, &ev) == -6,
              "event_to_node(unknown type) -> -6");
        CHECK(node.format == ENGINE_NODE_NONE, "error resets dst to NONE");
        CHECK(engine_event_to_node(NULL, &ev) == -100,
              "event_to_node(null dst) -> -100");
        CHECK(engine_event_to_node(&node, NULL) == -100,
              "event_to_node(null src) -> -100");
        engine_free_node_contents(NULL); /* no crash */
        CHECK(1, "free_node_contents(NULL) is a no-op");
    }

    /* ── command_node: positional ARRAY parity ── */
    {
        engine_node_t items[3] = {
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"set" } },
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"volume" } },
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"50" } },
        };
        engine_node_list_t list = { .num = 3, ._pad = 0, .values = items, .keys = NULL };
        engine_node_t args = { .format = ENGINE_NODE_ARRAY, ._pad = 0, .data = { .list = &list } };
        engine_node_t res = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        CHECK(engine_command_node(ctx, &args, &res) == 0,
              "command_node [set volume 50] rc=0");
        CHECK(engine_get_property(ctx, "volume") == 50.0,
              "volume==50.0 after node command (got %.1f)",
              engine_get_property(ctx, "volume"));
        CHECK(res.format == ENGINE_NODE_MAP && res.data.list != NULL &&
              res.data.list->num == 0,
              "command_node result is an empty MAP");
        engine_free_node_contents(&res);

        engine_node_t m[2] = {
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"cycle" } },
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"mute" } },
        };
        engine_node_list_t ml = { .num = 2, ._pad = 0, .values = m, .keys = NULL };
        engine_node_t margs = { .format = ENGINE_NODE_ARRAY, ._pad = 0, .data = { .list = &ml } };
        CHECK(engine_command_node(ctx, &margs, NULL) == 0,
              "command_node [cycle mute] rc=0 (NULL result ok)");
        CHECK(engine_get_property(ctx, "mute") == 1.0, "mute toggled on via node");

        engine_node_t b[1] = {
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"frobnicate" } },
        };
        engine_node_list_t bl = { .num = 1, ._pad = 0, .values = b, .keys = NULL };
        engine_node_t bargs = { .format = ENGINE_NODE_ARRAY, ._pad = 0, .data = { .list = &bl } };
        engine_node_t bres = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        CHECK(engine_command_node(ctx, &bargs, &bres) == -6,
              "command_node [frobnicate] -> -6");
        CHECK(bres.format == 999, "error leaves result untouched");
    }

    /* ── command_node: MAP rules ── */
    {
        /* Bare {_name} runs zero-arg commands (clear is idempotent). */
        char *k1[1] = { (char *)"_name" };
        engine_node_t v1[1] = {
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"playlist-clear" } },
        };
        engine_node_list_t l1 = { .num = 1, ._pad = 0, .values = v1, .keys = k1 };
        engine_node_t a1 = { .format = ENGINE_NODE_MAP, ._pad = 0, .data = { .list = &l1 } };
        CHECK(engine_command_node(ctx, &a1, NULL) == 0,
              "command_node {_name: playlist-clear} rc=0");

        /* Named args -> -6 (mpv caveat: table takes positional arrays). */
        char *k2[2] = { (char *)"_name", (char *)"volume" };
        engine_node_t v2[2] = {
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"set" } },
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"50" } },
        };
        engine_node_list_t l2 = { .num = 2, ._pad = 0, .values = v2, .keys = k2 };
        engine_node_t a2 = { .format = ENGINE_NODE_MAP, ._pad = 0, .data = { .list = &l2 } };
        CHECK(engine_command_node(ctx, &a2, NULL) == -6,
              "command_node MAP with named args -> -6");

        /* Missing _name -> -100. */
        char *k3[1] = { (char *)"volume" };
        engine_node_t v3[1] = {
            { .format = ENGINE_NODE_STRING, ._pad = 0, .data = { .string = (char *)"50" } },
        };
        engine_node_list_t l3 = { .num = 1, ._pad = 0, .values = v3, .keys = k3 };
        engine_node_t a3 = { .format = ENGINE_NODE_MAP, ._pad = 0, .data = { .list = &l3 } };
        CHECK(engine_command_node(ctx, &a3, NULL) == -100,
              "command_node MAP without _name -> -100");

        /* Reserved format 2 (OSD_STRING) inbound -> -100. */
        engine_node_t bad = { .format = 2, ._pad = 0, .data = { .int64 = 0 } };
        CHECK(engine_command_node(ctx, &bad, NULL) == -100,
              "command_node reserved format 2 -> -100");
        CHECK(engine_command_node(NULL, &a1, NULL) == -100,
              "command_node null ctx -> -100");
    }

    /* ── command_ret: argv + empty-MAP result ── */
    {
        const char *argv[] = { "set", "volume", "60" };
        engine_node_t res = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        CHECK(engine_command_ret(ctx, argv, 3, &res) == 0,
              "command_ret [set volume 60] rc=0");
        CHECK(engine_get_property(ctx, "volume") == 60.0,
              "volume==60.0 after command_ret");
        CHECK(res.format == ENGINE_NODE_MAP && res.data.list != NULL &&
              res.data.list->num == 0,
              "command_ret result is an empty MAP");
        engine_free_node_contents(&res);
        CHECK(engine_command_ret(ctx, NULL, 3, NULL) == -100,
              "command_ret null argv -> -100");
        CHECK(engine_command_ret(ctx, argv, 0, NULL) == -100,
              "command_ret argc 0 -> -100");
    }

    return finish(ctx, "node");
}
