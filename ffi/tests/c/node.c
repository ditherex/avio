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
 * S9 hooks: add/continue validation, synthetic HOOK event_to_node, an
 *   unknown-name hook that never fires across a real load (argv[1] fixture),
 *   an on_load round trip (loader thread blocks, main thread continues),
 *   and a timeout soak pinning the 5 s auto-continue bound.
 *
 * S10 async: reply codes 16/17/18 + names, synthetic reply event_to_node,
 *   issue validation edges, set/get/command round trips with
 *   reply_userdata echo (via wait_async_requests AND via wait_event
 *   pumping), command-only abort (property abort still replies, command
 *   abort suppresses), userdata-0 echo, an order-insensitive 3-reply soak,
 *   and a STRING property read (filename) over a real load (argv[1]).
 *
 * Inbound arg trees live on the stack (string pointers aim at literals):
 * the library copies-then-uses and never frees caller memory. Out-nodes
 * from event_to_node/command_ret are malloc'd: freed exactly once with
 * engine_free_node_contents.
 *
 * Usage: node [ignored]
 */
#include "common.h"

/* On Windows the pthread_create/join pair used below comes from
 * common.h's shim (pthread_win32.h) -- MSVC/clang have no <pthread.h>.
 * Keep this include Unix-only. */
#ifndef _WIN32
#include <pthread.h>
#endif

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

/* Loader thread for the S9 round trip: the load blocks in `on_load` until
 * the main thread drains the HOOK event and continues it. */
struct load_args {
    struct engine_ctx *ctx;
    const char *path;
    int rc;
};

static void *hook_loader(void *p)
{
    struct load_args *a = (struct load_args *)p;
    a->rc = engine_load_file(a->ctx, a->path);
    return NULL;
}

/* S12b in-memory provider: serves a fixture file's bytes through the custom
 * protocol callbacks (open/read/seek/size/close). One malloc'd cursor per
 * stream; the backing bytes are read once from disk. */
static unsigned char *g_prov_data = NULL;
static size_t g_prov_len = 0;
static int g_prov_closed = 0;

struct prov_stream {
    size_t pos;
};

static int64_t prov_read(void *cookie, char *buf, uint64_t n)
{
    struct prov_stream *s = (struct prov_stream *)cookie;
    size_t rest = (s->pos < g_prov_len) ? g_prov_len - s->pos : 0;
    size_t want = (n < rest) ? (size_t)n : rest;
    if (want > 0)
        memcpy(buf, g_prov_data + s->pos, want);
    s->pos += want;
    return (int64_t)want;
}

static int64_t prov_seek(void *cookie, int64_t off)
{
    if (off < 0 || (uint64_t)off > g_prov_len)
        return -1;
    ((struct prov_stream *)cookie)->pos = (size_t)off;
    return off;
}

static int64_t prov_size(void *cookie)
{
    (void)cookie;
    return (int64_t)g_prov_len;
}

static void prov_close(void *cookie)
{
    free(cookie);
    g_prov_closed = 1;
}

static int prov_open(void *user_data, const char *uri,
                     engine_stream_info_t *info)
{
    (void)user_data;
    (void)uri;
    struct prov_stream *s = malloc(sizeof(*s));
    if (s == NULL)
        return -1;
    s->pos = 0;
    info->cookie = s;
    info->read_fn = prov_read;
    info->seek_fn = prov_seek;
    info->size_fn = prov_size;
    info->close_fn = prov_close;
    info->cancel_fn = NULL;
    return 0;
}

int main(int argc, char **argv)
{
    const char *fixture = (argc > 1) ? argv[1] : NULL;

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

    /* ── S9 hooks: validation edges (no fixture) ── */
    {
        CHECK(engine_hook_add(NULL, 1, "on_load", 0) == -100,
              "hook_add null ctx -> -100");
        CHECK(engine_hook_add(ctx, 1, NULL, 0) == -100,
              "hook_add null name -> -100");
        CHECK(engine_hook_continue(NULL, 41) == -100,
              "hook_continue null ctx -> -100");
        CHECK(engine_hook_continue(ctx, 999999) == -6,
              "hook_continue unknown id -> -6");
        CHECK(engine_hook_add(ctx, 3, "on_frobnicator", 0) == 0,
              "hook_add unknown name registers (never fires)");
        CHECK(engine_event_name(ENGINE_EVENT_HOOK) != NULL &&
              strcmp(engine_event_name(ENGINE_EVENT_HOOK), "hook") == 0,
              "event_name(HOOK) is \"hook\"");
    }

    /* ── S9: synthetic HOOK event_to_node ── */
    {
        engine_node_t node = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        struct engine_event_t ev;
        ev.event_type = ENGINE_EVENT_HOOK;
        ev._pad = 0;
        ev.data.hook.name = "on_load";
        ev.data.hook.id = 41;
        ev.data.hook.reply_userdata = 7;
        CHECK(engine_event_to_node(&node, &ev) == 0, "event_to_node(HOOK) rc=0");
        CHECK(check_str_node(map_find(&node, "event"), "hook"),
              "HOOK node event=\"hook\"");
        CHECK(check_i64_node(map_find(&node, "id"), 14), "HOOK node id=14");
        CHECK(check_str_node(map_find(&node, "name"), "on_load"),
              "HOOK node name=\"on_load\"");
        CHECK(check_i64_node(map_find(&node, "hook-id"), 41),
              "HOOK node hook-id=41");
        CHECK(check_i64_node(map_find(&node, "reply-userdata"), 7),
              "HOOK node reply-userdata=7");
        engine_free_node_contents(&node);
    }

    /* ── S12a log subscription: validation edges (no fixture) ── */
    {
        CHECK(engine_request_log_messages(NULL, "warn") == -100,
              "request_log_messages null ctx -> -100");
        CHECK(engine_request_log_messages(ctx, NULL) == -100,
              "request_log_messages null level -> -100");
        CHECK(engine_request_log_messages(ctx, "bogus") == -100,
              "request_log_messages unknown level -> -100");
        CHECK(engine_request_log_messages(ctx, "terminal-default") == -100,
              "request_log_messages terminal-default -> -100 (no options layer)");
        CHECK(engine_request_log_messages(ctx, "") == -100,
              "request_log_messages empty level -> -100");
        CHECK(engine_event_name(ENGINE_EVENT_LOG_MESSAGE) != NULL &&
              strcmp(engine_event_name(ENGINE_EVENT_LOG_MESSAGE), "log-message") == 0,
              "event_name(LOG_MESSAGE) is \"log-message\"");
    }

    /* ── S12a: synthetic LOG_MESSAGE event_to_node ── */
    {
        engine_node_t node = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        struct engine_event_t ev;
        ev.event_type = ENGINE_EVENT_LOG_MESSAGE;
        ev._pad = 0;
        ev.data.log_message.prefix = "demux";
        ev.data.log_message.level = "error";
        ev.data.log_message.text = "boom\n";
        ev.data.log_message.log_level = 20;
        CHECK(engine_event_to_node(&node, &ev) == 0, "event_to_node(LOG_MESSAGE) rc=0");
        CHECK(check_str_node(map_find(&node, "event"), "log-message"),
              "LOG_MESSAGE node event=\"log-message\"");
        CHECK(check_i64_node(map_find(&node, "id"), 15), "LOG_MESSAGE node id=15");
        CHECK(check_str_node(map_find(&node, "prefix"), "demux"),
              "LOG_MESSAGE node prefix=\"demux\"");
        CHECK(check_str_node(map_find(&node, "level"), "error"),
              "LOG_MESSAGE node level=\"error\"");
        CHECK(check_str_node(map_find(&node, "text"), "boom\n"),
              "LOG_MESSAGE node text carries the newline");
        CHECK(check_i64_node(map_find(&node, "log-level"), 20),
              "LOG_MESSAGE node log-level=20");
        engine_free_node_contents(&node);
    }

    /* ── S12a: failed load surfaces a LOG_MESSAGE; disable clears ── */
    {
        CHECK(engine_request_log_messages(ctx, "warn") == 0,
              "request_log_messages(warn) rc=0");
        CHECK(engine_load_file(ctx, "/nonexistent-avio-fixture.mp4") != 0,
              "load of a missing file fails");
        int saw_log = 0, saw_loaded = 0;
        const char *got_prefix = NULL, *got_level = NULL;
        int got_numeric = 0;
        double deadline = mono_now() + 5.0;
        while (mono_now() < deadline && !saw_log) {
            struct engine_event_t ev;
            int r = engine_wait_event(ctx, &ev, 0.25);
            if (r < 0)
                break;
            if (r == 0)
                continue;
            if (ev.event_type == ENGINE_EVENT_LOG_MESSAGE) {
                saw_log = ev.data.log_message.prefix != NULL &&
                    strcmp(ev.data.log_message.prefix, "demux") == 0 &&
                    ev.data.log_message.level != NULL &&
                    strcmp(ev.data.log_message.level, "error") == 0 &&
                    ev.data.log_message.text != NULL &&
                    strstr(ev.data.log_message.text, "open failed") != NULL;
                got_prefix = ev.data.log_message.prefix;
                got_level = ev.data.log_message.level;
                got_numeric = ev.data.log_message.log_level;
            }
            if (ev.event_type == ENGINE_EVENT_FILE_LOADED)
                saw_loaded = 1;
        }
        CHECK(saw_log, "failed load emits LOG_MESSAGE (demux/error/open failed)");
        CHECK(got_numeric == 20, "LOG_MESSAGE numeric level is 20 (error)");
        (void)got_prefix;
        (void)got_level;
        CHECK(!saw_loaded, "no FILE_LOADED for a failed load");
        /* Disable clears: another failure must surface no LOG_MESSAGE. */
        CHECK(engine_request_log_messages(ctx, "no") == 0,
              "request_log_messages(no) rc=0");
        CHECK(engine_load_file(ctx, "/nonexistent-avio-fixture.mp4") != 0,
              "second missing-file load fails");
        int saw_log_after_disable = 0;
        deadline = mono_now() + 1.0;
        while (mono_now() < deadline) {
            struct engine_event_t ev;
            int r = engine_wait_event(ctx, &ev, 0.25);
            if (r < 0)
                break;
            if (r == 0)
                continue;
            if (ev.event_type == ENGINE_EVENT_LOG_MESSAGE)
                saw_log_after_disable = 1;
        }
        CHECK(!saw_log_after_disable, "disable clears: no LOG_MESSAGE after off");
    }

    /* ── S10 async family: codes + names ── */
    {
        CHECK(ENGINE_EVENT_COMMAND_REPLY == 16 &&
              ENGINE_EVENT_SET_PROPERTY_REPLY == 17 &&
              ENGINE_EVENT_GET_PROPERTY_REPLY == 18,
              "reply event codes are 16/17/18");
        CHECK(engine_event_name(ENGINE_EVENT_COMMAND_REPLY) != NULL &&
              strcmp(engine_event_name(ENGINE_EVENT_COMMAND_REPLY),
                     "command-reply") == 0,
              "event_name(COMMAND_REPLY) is \"command-reply\"");
        CHECK(engine_event_name(ENGINE_EVENT_SET_PROPERTY_REPLY) != NULL &&
              strcmp(engine_event_name(ENGINE_EVENT_SET_PROPERTY_REPLY),
                     "set-property-reply") == 0,
              "event_name(SET_PROPERTY_REPLY) is \"set-property-reply\"");
        CHECK(engine_event_name(ENGINE_EVENT_GET_PROPERTY_REPLY) != NULL &&
              strcmp(engine_event_name(ENGINE_EVENT_GET_PROPERTY_REPLY),
                     "get-property-reply") == 0,
              "event_name(GET_PROPERTY_REPLY) is \"get-property-reply\"");
    }

    /* ── S10: synthetic reply event_to_node ── */
    {
        engine_node_t node = { .format = 999, ._pad = 0, .data = { .int64 = 0 } };
        struct engine_event_t ev;
        ev.event_type = ENGINE_EVENT_COMMAND_REPLY;
        ev._pad = 0;
        ev.data.async_reply.reply_userdata = 77;
        ev.data.async_reply.error = -6;
        CHECK(engine_event_to_node(&node, &ev) == 0,
              "event_to_node(COMMAND_REPLY) rc=0");
        CHECK(check_str_node(map_find(&node, "event"), "command-reply"),
              "COMMAND_REPLY node event=\"command-reply\"");
        CHECK(check_i64_node(map_find(&node, "id"), 16),
              "COMMAND_REPLY node id=16");
        CHECK(check_i64_node(map_find(&node, "reply-userdata"), 77),
              "COMMAND_REPLY node reply-userdata=77");
        CHECK(check_i64_node(map_find(&node, "error"), -6),
              "COMMAND_REPLY node error=-6");
        engine_free_node_contents(&node);

        ev.event_type = ENGINE_EVENT_SET_PROPERTY_REPLY;
        ev.data.async_reply.reply_userdata = 78;
        ev.data.async_reply.error = 0;
        CHECK(engine_event_to_node(&node, &ev) == 0,
              "event_to_node(SET_PROPERTY_REPLY) rc=0");
        CHECK(check_str_node(map_find(&node, "event"), "set-property-reply"),
              "SET_PROPERTY_REPLY node event=\"set-property-reply\"");
        CHECK(check_i64_node(map_find(&node, "id"), 17),
              "SET_PROPERTY_REPLY node id=17");
        CHECK(check_i64_node(map_find(&node, "reply-userdata"), 78),
              "SET_PROPERTY_REPLY node reply-userdata=78");
        CHECK(check_i64_node(map_find(&node, "error"), 0),
              "SET_PROPERTY_REPLY node error=0");
        engine_free_node_contents(&node);

        ev.event_type = ENGINE_EVENT_GET_PROPERTY_REPLY;
        ev.data.get_property_reply.reply_userdata = 79;
        ev.data.get_property_reply.property_kind = ENGINE_PROPERTY_MUTE;
        ev.data.get_property_reply.error = 0;
        ev.data.get_property_reply.value_double = 1.0;
        ev.data.get_property_reply.value_string = NULL;
        CHECK(engine_event_to_node(&node, &ev) == 0,
              "event_to_node(GET_PROPERTY_REPLY) rc=0");
        CHECK(check_str_node(map_find(&node, "event"), "get-property-reply"),
              "GET_PROPERTY_REPLY node event=\"get-property-reply\"");
        CHECK(check_i64_node(map_find(&node, "id"), 18),
              "GET_PROPERTY_REPLY node id=18");
        CHECK(check_i64_node(map_find(&node, "reply-userdata"), 79),
              "GET_PROPERTY_REPLY node reply-userdata=79");
        CHECK(check_str_node(map_find(&node, "name"), "mute"),
              "GET_PROPERTY_REPLY node name=\"mute\"");
        CHECK(check_f64_node(map_find(&node, "value"), 1.0),
              "GET_PROPERTY_REPLY node value=1.0 (flag as double)");
        CHECK(check_i64_node(map_find(&node, "error"), 0),
              "GET_PROPERTY_REPLY node error=0");
        engine_free_node_contents(&node);

        ev.data.get_property_reply.reply_userdata = 80;
        ev.data.get_property_reply.property_kind = ENGINE_PROPERTY_FILENAME;
        ev.data.get_property_reply.value_double = -1.0;
        ev.data.get_property_reply.value_string = "smoke.mp4";
        CHECK(engine_event_to_node(&node, &ev) == 0,
              "event_to_node(GET string) rc=0");
        CHECK(check_str_node(map_find(&node, "value"), "smoke.mp4"),
              "GET_PROPERTY_REPLY node value reads the string");
        engine_free_node_contents(&node);

        ev.data.get_property_reply.property_kind = 999;
        CHECK(engine_event_to_node(&node, &ev) == -6,
              "event_to_node(GET unknown kind) -> -6");
        CHECK(node.format == ENGINE_NODE_NONE,
              "failed event_to_node resets dst to NONE");
    }

    /* ── S10: live async round trips (own ctx, no fixture) ── */
    struct engine_ctx *a = engine_create(ENGINE_BACKEND_VULKAN, NULL);
    CHECK(a != NULL, "engine_create for async ctx");
    if (a != NULL) {
        /* Validation edges: every failure enqueues nothing (no reply). */
        const char *argv_ok[] = { "set", "volume", "80" };
        const char *argv_cycle[] = { "cycle", "mute" };
        const char *argv_set55[] = { "set", "volume", "55" };
        const char *argv_set77[] = { "set", "volume", "77" };
        CHECK(engine_command_async(NULL, 1, argv_ok, 3) == -100,
              "command_async null ctx -> -100");
        CHECK(engine_command_node_async(NULL, 1, NULL) == -100,
              "command_node_async null ctx -> -100");
        CHECK(engine_set_property_async(NULL, 1, "volume", 1.0) == -100,
              "set_property_async null ctx -> -100");
        CHECK(engine_get_property_async(NULL, 1, "volume") == -100,
              "get_property_async null ctx -> -100");
        CHECK(engine_abort_async_command(NULL, 1) == -100,
              "abort_async_command null ctx -> -100");
        CHECK(engine_wait_async_requests(NULL) == -100,
              "wait_async_requests null ctx -> -100");
        CHECK(engine_command_async(a, 1, NULL, 3) == -100,
              "command_async null argv -> -100");
        CHECK(engine_command_async(a, 1, argv_ok, 0) == -100,
              "command_async argc 0 -> -100");
        CHECK(engine_command_node_async(a, 1, NULL) == -100,
              "command_node_async null args -> -100");
        CHECK(engine_set_property_async(a, 1, NULL, 1.0) == -100,
              "set_property_async null name -> -100");
        CHECK(engine_set_property_async(a, 1, "frobnicate", 1.0) == -6,
              "set_property_async unknown name -> -6");
        CHECK(engine_get_property_async(a, 1, NULL) == -100,
              "get_property_async null name -> -100");
        CHECK(engine_get_property_async(a, 1, "frobnicate") == -6,
              "get_property_async unknown name -> -6");
        /* Empty ARRAY node -> -100; named-arg MAP -> -6. */
        {
            engine_node_list_t empty_list = { .num = 0, ._pad = 0,
                                              .values = NULL, .keys = NULL };
            engine_node_t empty = { .format = ENGINE_NODE_ARRAY, ._pad = 0,
                                    .data = { .list = &empty_list } };
            CHECK(engine_command_node_async(a, 1, &empty) == -100,
                  "command_node_async empty array -> -100");
            engine_node_t mvals[2];
            mvals[0].format = ENGINE_NODE_STRING; mvals[0]._pad = 0;
            mvals[0].data.string = (char *)"set";
            mvals[1].format = ENGINE_NODE_STRING; mvals[1]._pad = 0;
            mvals[1].data.string = (char *)"50";
            char *mkeys[2] = { "_name", "volume" };
            engine_node_list_t mmap = { .num = 2, ._pad = 0,
                                        .values = mvals, .keys = mkeys };
            engine_node_t mnode = { .format = ENGINE_NODE_MAP, ._pad = 0,
                                    .data = { .list = &mmap } };
            CHECK(engine_command_node_async(a, 1, &mnode) == -6,
                  "command_node_async named args -> -6");
        }

        /* set/get round trip with reply_userdata echo. */
        CHECK(engine_set_property_async(a, 701, "volume", 80.0) == 0,
              "set_property_async(volume 80) rc=0");
        CHECK(engine_wait_async_requests(a) == 0,
              "wait_async_requests rc=0");
        {
            int got = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !got) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_SET_PROPERTY_REPLY &&
                    ev.data.async_reply.reply_userdata == 701 &&
                    ev.data.async_reply.error == 0)
                    got = 1;
            }
            CHECK(got, "SET_PROPERTY_REPLY echoes userdata 701, error 0");
        }
        CHECK(engine_get_property(a, "volume") == 80.0,
              "volume==80.0 after async set");
        CHECK(engine_get_property_async(a, 702, "mute") == 0,
              "get_property_async(mute) rc=0");
        CHECK(engine_wait_async_requests(a) == 0,
              "wait_async_requests rc=0 (get)");
        {
            int got = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !got) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_GET_PROPERTY_REPLY &&
                    ev.data.get_property_reply.reply_userdata == 702 &&
                    ev.data.get_property_reply.property_kind ==
                        ENGINE_PROPERTY_MUTE &&
                    ev.data.get_property_reply.value_double == 0.0 &&
                    ev.data.get_property_reply.value_string == NULL &&
                    ev.data.get_property_reply.error == 0)
                    got = 1;
            }
            CHECK(got, "GET_PROPERTY_REPLY mute: kind + 0.0 + NULL string");
        }

        /* command_async + command_node_async reply COMMAND_REPLY. */
        CHECK(engine_command_async(a, 703, argv_cycle, 2) == 0,
              "command_async [cycle mute] rc=0");
        {
            engine_node_t items[3];
            const char *words[3] = { "set", "volume", "90" };
            for (int i = 0; i < 3; i++) {
                items[i].format = ENGINE_NODE_STRING;
                items[i]._pad = 0;
                items[i].data.string = (char *)words[i];
            }
            engine_node_list_t list = { .num = 3, ._pad = 0,
                                        .values = items, .keys = NULL };
            engine_node_t args = { .format = ENGINE_NODE_ARRAY, ._pad = 0,
                                   .data = { .list = &list } };
            CHECK(engine_command_node_async(a, 704, &args) == 0,
                  "command_node_async [set volume 90] rc=0");
        }
        CHECK(engine_wait_async_requests(a) == 0,
              "wait_async_requests rc=0 (commands)");
        {
            int got703 = 0, got704 = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !(got703 && got704)) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_COMMAND_REPLY &&
                    ev.data.async_reply.error == 0) {
                    if (ev.data.async_reply.reply_userdata == 703)
                        got703 = 1;
                    if (ev.data.async_reply.reply_userdata == 704)
                        got704 = 1;
                }
            }
            CHECK(got703 && got704,
                  "COMMAND_REPLY arrives for 703 + 704 (error 0)");
        }
        CHECK(engine_get_property(a, "mute") == 1.0,
              "mute==1.0 after async cycle");
        CHECK(engine_get_property(a, "volume") == 90.0,
              "volume==90.0 after async node set");

        /* Abort: property asyncs have no abort entries (reply anyway);
         * commands are suppressed (no reply, no side effect). */
        CHECK(engine_get_property_async(a, 801, "volume") == 0,
              "get_property_async(801) rc=0");
        CHECK(engine_abort_async_command(a, 801) == 0,
              "abort property id is a silent no-op (rc=0)");
        CHECK(engine_command_async(a, 802, argv_set55, 3) == 0,
              "command_async(802) rc=0");
        CHECK(engine_abort_async_command(a, 802) == 0,
              "abort command 802 rc=0");
        CHECK(engine_abort_async_command(a, 802) == 0,
              "double abort rc=0");
        CHECK(engine_abort_async_command(a, 999999) == 0,
              "abort unknown id rc=0");
        CHECK(engine_wait_async_requests(a) == 0,
              "wait_async_requests rc=0 (abort)");
        {
            int got801 = 0, got802 = 0;
            double deadline = mono_now() + 2.0;
            while (mono_now() < deadline) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_GET_PROPERTY_REPLY &&
                    ev.data.get_property_reply.reply_userdata == 801)
                    got801 = 1;
                if (ev.event_type == ENGINE_EVENT_COMMAND_REPLY &&
                    ev.data.async_reply.reply_userdata == 802)
                    got802 = 1;
            }
            CHECK(got801, "aborted property async still replies (no-op)");
            CHECK(!got802, "aborted command is suppressed (no reply)");
        }
        CHECK(engine_get_property(a, "volume") == 90.0,
              "volume still 90.0 (aborted set never ran)");

        /* wait_event itself pumps: no wait_async_requests call here. */
        CHECK(engine_command_async(a, 803, argv_set77, 3) == 0,
              "command_async(803) rc=0");
        {
            int got = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !got) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_COMMAND_REPLY &&
                    ev.data.async_reply.reply_userdata == 803 &&
                    ev.data.async_reply.error == 0)
                    got = 1;
            }
            CHECK(got, "wait_event pumps async dispatch (803, no helper)");
        }
        CHECK(engine_get_property(a, "volume") == 77.0,
              "volume==77.0 after wait_event-pumped command");

        /* userdata 0 echoes (matched by event id, not by the 0). */
        CHECK(engine_set_property_async(a, 0, "volume", 66.0) == 0,
              "set_property_async userdata 0 rc=0");
        CHECK(engine_wait_async_requests(a) == 0,
              "wait_async_requests rc=0 (userdata 0)");
        {
            int got = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !got) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_SET_PROPERTY_REPLY &&
                    ev.data.async_reply.reply_userdata == 0)
                    got = 1;
            }
            CHECK(got, "SET_PROPERTY_REPLY echoes userdata 0");
        }

        /* Order-insensitive soak: all three arrive (no order asserted). */
        CHECK(engine_get_property_async(a, 911, "volume") == 0,
              "soak get 911 rc=0");
        CHECK(engine_get_property_async(a, 912, "volume") == 0,
              "soak get 912 rc=0");
        CHECK(engine_get_property_async(a, 913, "volume") == 0,
              "soak get 913 rc=0");
        CHECK(engine_wait_async_requests(a) == 0,
              "wait_async_requests rc=0 (soak)");
        {
            int got911 = 0, got912 = 0, got913 = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !(got911 && got912 && got913)) {
                struct engine_event_t ev;
                int r = engine_wait_event(a, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_GET_PROPERTY_REPLY) {
                    uint64_t ud = ev.data.get_property_reply.reply_userdata;
                    if (ud == 911)
                        got911 = 1;
                    if (ud == 912)
                        got912 = 1;
                    if (ud == 913)
                        got913 = 1;
                }
            }
            CHECK(got911 && got912 && got913,
                  "soak: all three GET replies arrive (order unasserted)");
        }
        engine_destroy(a);
    }

    /* ── S10: async STRING property read over a real load ── */
    if (fixture != NULL) {
        struct engine_ctx *s = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(s != NULL, "engine_create for async-string ctx");
        if (s != NULL) {
            CHECK(engine_load_file(s, fixture) == 0, "async-string load rc=0");
            double dur = -1.0;
            CHECK(wait_file_loaded(s, &dur, 10.0) == 1,
                  "FILE_LOADED arrives for async-string ctx");
            CHECK(engine_get_property_async(s, 704, "filename") == 0,
                  "get_property_async(filename) rc=0");
            CHECK(engine_wait_async_requests(s) == 0,
                  "wait_async_requests rc=0 (string)");
            int got = 0;
            double deadline = mono_now() + 5.0;
            while (mono_now() < deadline && !got) {
                struct engine_event_t ev;
                int r = engine_wait_event(s, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_GET_PROPERTY_REPLY &&
                    ev.data.get_property_reply.reply_userdata == 704 &&
                    ev.data.get_property_reply.property_kind ==
                        ENGINE_PROPERTY_FILENAME &&
                    ev.data.get_property_reply.value_double == -1.0 &&
                    ev.data.get_property_reply.value_string != NULL &&
                    strcmp(ev.data.get_property_reply.value_string,
                           "smoke.mp4") == 0 &&
                    ev.data.get_property_reply.error == 0)
                    got = 1;
            }
            CHECK(got, "GET_PROPERTY_REPLY filename carries \"smoke.mp4\"");
            engine_destroy(s);
        }
    }

    if (fixture == NULL) {
        printf("node: no fixture arg — skipping S9 live-hook sections\n");
    } else {
        /* ── S9: unknown-name hook never fires across a real load ── */
        struct engine_ctx *u = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(u != NULL, "engine_create for unknown-hook ctx");
        if (u != NULL) {
            CHECK(engine_hook_add(u, 5, "on_frobnicator", 0) == 0,
                  "unknown hook registers on live ctx");
            CHECK(engine_load_file(u, fixture) == 0, "load with unknown hook rc=0");
            int saw_hook = 0, saw_loaded = 0;
            double deadline = mono_now() + 10.0;
            while (mono_now() < deadline && !saw_loaded) {
                struct engine_event_t ev;
                int r = engine_wait_event(u, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_HOOK)
                    saw_hook = 1;
                if (ev.event_type == ENGINE_EVENT_FILE_LOADED)
                    saw_loaded = 1;
            }
            CHECK(saw_loaded, "FILE_LOADED arrives with unknown hook");
            CHECK(!saw_hook, "unknown hook name never fires");
            engine_destroy(u);
        }

        /* ── S9: on_load round trip (loader thread + continue) ── */
        struct engine_ctx *h = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(h != NULL, "engine_create for hook ctx");
        if (h != NULL) {
            CHECK(engine_hook_add(h, 4242, "on_load", 0) == 0,
                  "hook_add(on_load) rc=0");
            struct load_args la = { h, fixture, -999 };
            pthread_t lt;
            CHECK(pthread_create(&lt, NULL, hook_loader, &la) == 0,
                  "loader thread starts");
            uint64_t hid = 0;
            int hook_ok = 0, loaded_ok = 0;
            double deadline = mono_now() + 15.0;
            while (mono_now() < deadline && !(hook_ok && loaded_ok)) {
                struct engine_event_t ev;
                int r = engine_wait_event(h, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_HOOK && !hook_ok) {
                    hook_ok = ev.data.hook.name != NULL &&
                        strcmp(ev.data.hook.name, "on_load") == 0 &&
                        ev.data.hook.reply_userdata == 4242 &&
                        ev.data.hook.id != 0;
                    hid = ev.data.hook.id;
                    if (hook_ok)
                        CHECK(engine_hook_continue(h, hid) == 0,
                              "hook_continue(id) rc=0");
                }
                if (ev.event_type == ENGINE_EVENT_FILE_LOADED)
                    loaded_ok = 1;
            }
            CHECK(hook_ok, "HOOK fires with name/userdata/continuation id");
            pthread_join(lt, NULL);
            CHECK(la.rc == 0, "blocked load completes after continue");
            CHECK(loaded_ok, "FILE_LOADED follows the continued hook");
            CHECK(engine_hook_continue(h, hid) == -6,
                  "double continue -> -6");
            engine_destroy(h);
        }

        /* ── S9: timeout soak pins the 5 s bound ── */
        struct engine_ctx *t = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(t != NULL, "engine_create for soak ctx");
        if (t != NULL) {
            CHECK(engine_hook_add(t, 7, "on_preloaded", 0) == 0,
                  "hook_add(on_preloaded) rc=0");
            double t0 = mono_now();
            /* Main-thread load: nobody continues — the 5 s auto-continue
             * must bound the stall (no deadlock). */
            CHECK(engine_load_file(t, fixture) == 0, "soak load rc=0");
            double dt = mono_now() - t0;
            CHECK(dt >= 4.5 && dt < 25.0,
                  "un-continued hook stalls ~5 s, not forever (%.1fs)", dt);
            int saw_warn = 0, saw_loaded = 0;
            double deadline = mono_now() + 10.0;
            while (mono_now() < deadline && !(saw_warn && saw_loaded)) {
                struct engine_event_t ev;
                int r = engine_wait_event(t, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_WARNING &&
                    ev.data.message != NULL &&
                    strstr(ev.data.message, "auto-continued") != NULL)
                    saw_warn = 1;
                if (ev.event_type == ENGINE_EVENT_FILE_LOADED)
                    saw_loaded = 1;
            }
            CHECK(saw_warn, "timeout WARNING names the auto-continue");
            CHECK(saw_loaded, "FILE_LOADED follows the auto-continue");
            engine_destroy(t);
        }

        /* ── S12a: hook-timeout also logs for tap subscribers ── */
        struct engine_ctx *g = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(g != NULL, "engine_create for log-soak ctx");
        if (g != NULL) {
            CHECK(engine_request_log_messages(g, "trace") == 0,
                  "log-soak subscribes at trace");
            CHECK(engine_hook_add(g, 7, "on_preloaded", 0) == 0,
                  "log-soak hook_add(on_preloaded) rc=0");
            /* Main-thread load stalls 5 s at the un-continued hook. */
            CHECK(engine_load_file(g, fixture) == 0, "log-soak load rc=0");
            int saw_hook_log = 0;
            double deadline = mono_now() + 10.0;
            while (mono_now() < deadline && !saw_hook_log) {
                struct engine_event_t ev;
                int r = engine_wait_event(g, &ev, 0.25);
                if (r < 0)
                    break;
                if (r == 0)
                    continue;
                if (ev.event_type == ENGINE_EVENT_LOG_MESSAGE &&
                    ev.data.log_message.prefix != NULL &&
                    strcmp(ev.data.log_message.prefix, "hook") == 0 &&
                    ev.data.log_message.level != NULL &&
                    strcmp(ev.data.log_message.level, "warn") == 0 &&
                    ev.data.log_message.text != NULL &&
                    strstr(ev.data.log_message.text, "auto-continued") != NULL)
                    saw_hook_log = 1;
            }
            CHECK(saw_hook_log, "hook timeout surfaces LOG_MESSAGE (hook/warn)");
            engine_destroy(g);
        }

        /* ── S12b: custom protocol end-to-end (fixture via callbacks) ── */
        {
            FILE *f = fopen(fixture, "rb");
            CHECK(f != NULL, "fixture opens for provider read");
            if (f != NULL) {
                fseek(f, 0, SEEK_END);
                long len = ftell(f);
                fseek(f, 0, SEEK_SET);
                CHECK(len > 1024, "fixture is a real container (%ld bytes)", len);
                g_prov_data = malloc((size_t)len > 0 ? (size_t)len : 1);
                CHECK(g_prov_data != NULL, "provider buffer allocates");
                if (g_prov_data != NULL &&
                    fread(g_prov_data, 1, (size_t)len, f) == (size_t)len)
                    g_prov_len = (size_t)len;
                fclose(f);
            }
            CHECK(g_prov_len > 1024, "provider holds the fixture bytes");
        }
        struct engine_ctx *c = engine_create(ENGINE_BACKEND_VULKAN, NULL);
        CHECK(c != NULL, "engine_create for custom-protocol ctx");
        if (c != NULL && g_prov_len > 0) {
            CHECK(engine_stream_cb_add_ro(NULL, "aviotest", NULL, prov_open) == -100,
                  "stream add null ctx -> -100");
            CHECK(engine_stream_cb_add_ro(c, NULL, NULL, prov_open) == -100,
                  "stream add null protocol -> -100");
            CHECK(engine_stream_cb_add_ro(c, "aviotest", NULL, NULL) == -100,
                  "stream add null open_fn -> -100");
            CHECK(engine_stream_cb_add_ro(c, "1bad", NULL, prov_open) == -100,
                  "stream add ill-formed scheme -> -100");
            CHECK(engine_stream_cb_add_ro(c, "FILE", NULL, prov_open) == -100,
                  "stream add uppercase scheme -> -100 (no folding)");
            CHECK(engine_stream_cb_add_ro(c, "file", NULL, prov_open) == -100,
                  "stream add collides with built-in file -> -100");
            CHECK(engine_stream_cb_add_ro(c, "http", NULL, prov_open) == -100,
                  "stream add collides with built-in http -> -100");
            CHECK(engine_stream_cb_add_ro(c, "aviotest", NULL, prov_open) == 0,
                  "stream add aviotest rc=0");
            CHECK(engine_stream_cb_add_ro(c, "aviotest", NULL, prov_open) == -100,
                  "stream add duplicate -> -100");
            /* Unknown scheme: no handler, FFmpeg cannot open it either. */
            CHECK(engine_load_file(c, "nosuchproto://x") != 0,
                  "load of an unregistered scheme fails");
            /* Registered scheme decodes end to end through the callbacks. */
            g_prov_closed = 0;
            CHECK(engine_load_file(c, "aviotest://smoke.mp4") == 0,
                  "load through the custom protocol rc=0");
            double dur = -1.0;
            CHECK(wait_file_loaded(c, &dur, 10.0) == 1,
                  "FILE_LOADED arrives via custom protocol");
            CHECK(dur > 1.0, "custom-protocol duration sane (%.2fs)", dur);
            CHECK(engine_play(c) == 0, "play rc=0 on custom stream");
            struct engine_frame *fr = poll_frame(c, 10.0);
            CHECK(fr != NULL, "frame decodes through custom IO");
            if (fr != NULL) {
                CHECK(engine_frame_width(fr) == 64 && engine_frame_height(fr) == 48,
                      "custom-IO frame is 64x48 (got %ux%u)",
                      engine_frame_width(fr), engine_frame_height(fr));
                engine_release_frame(c, fr);
            }
            engine_destroy(c);
            CHECK(g_prov_closed, "provider close ran at demux teardown");
            free(g_prov_data);
            g_prov_data = NULL;
            g_prov_len = 0;
        }
    }

    return finish(ctx, "node");
}
