/*
 * engine.h — Public C ABI for the media engine.
 *
 * This is the ONLY header consumers ever include. Every other language
 * (Python, Qt, .NET, your own UI framework) binds against this interface.
 * It is generated from Rust source via cbindgen; do not edit by hand.
 *
 * Run `cargo xtask gen-header` from engine/ to regenerate.
 *
 * ABI stability contract
 * ──────────────────────
 * - ENGINE_API_VERSION encodes (major << 16 | minor).
 * - The major version increments on any breaking ABI change.
 * - All structs passed by pointer/value use explicit padding so their layout
 *   never changes silently across compiler versions.
 * - All new fields are added at the END of structs; old consumers ignore them.
 * - New functions are additive (no existing signature changes).
 * - Opaque pointers (engine_ctx *, engine_frame *) never expose internals.
 *
 * Error convention
 * ─────────────────
 * All functions that can fail return `int`:
 *   0          success
 *  -1          backend unavailable
 *  -2          decode error
 *  -3          GPU error
 *  -4          interop error
 *  -5          invalid state
 *  -6          not found
 *  -7          timeout
 * -100          other / unexpected
 *
 * Call `engine_last_error(ctx)` for a human-readable description of the
 * most recent error on that context.
 */

#ifndef ENGINE_H
#define ENGINE_H

#include <stdint.h>
#include <stddef.h>
/* Convenience macros */
#define ENGINE_VERSION_MAJOR(v) (((v) >> 16) & 0xFFFF)
#define ENGINE_VERSION_MINOR(v) ((v) & 0xFFFF)


/**
 * Event type discriminants, exposed to C as `ENGINE_EVENT_*` `#define`s.
 */
#define ENGINE_EVENT_NONE 0

#define ENGINE_EVENT_END_OF_FILE 1

#define ENGINE_EVENT_SHUTDOWN 2

#define ENGINE_EVENT_FILE_LOADED 3

#define ENGINE_EVENT_SEEK_DONE 4

#define ENGINE_EVENT_WARNING 5

#define ENGINE_EVENT_ERROR 6

/**
 * Emitted after a queue overflow once the queue drains (mpv
 * `MPV_EVENT_QUEUE_OVERFLOW`); one or more events were dropped.
 */
#define ENGINE_EVENT_QUEUE_OVERFLOW 7

/**
 * An observed property changed value (mpv `MPV_EVENT_PROPERTY_CHANGE`).
 * `engine_event_data_t` carries the observer id, property kind, and new value.
 */
#define ENGINE_EVENT_PROPERTY_CHANGED 8

/**
 * A new file started loading (mpv `MPV_EVENT_START_FILE`). Pushed before the
 * demux open; carries no payload (the queue position is `playlist-pos`).
 */
#define ENGINE_EVENT_START_FILE 9

/**
 * Playback (re)started after a discontinuity (mpv `MPV_EVENT_PLAYBACK_RESTART`).
 * Pushed on the first post-seek frame (before `SEEK_DONE`) and on every
 * successful `play` transition. Bare, no payload.
 */
#define ENGINE_EVENT_PLAYBACK_RESTART 10

/**
 * The video pipeline (re)configured (mpv `MPV_EVENT_VIDEO_RECONFIG`).
 * `engine_event_data_t` carries the new frame dimensions.
 */
#define ENGINE_EVENT_VIDEO_RECONFIG 11

/**
 * The audio pipeline (re)configured (mpv `MPV_EVENT_AUDIO_RECONFIG`).
 * Defined + mapped, never pushed while the backend is `Null` (ships with
 * the backend). Bare, no payload.
 */
#define ENGINE_EVENT_AUDIO_RECONFIG 12

/**
 * A seek was issued (mpv `MPV_EVENT_SEEK` start edge). Completion keeps
 * `SEEK_DONE` (+ `PLAYBACK_RESTART`). Bare, no payload.
 */
#define ENGINE_EVENT_SEEK_START 13

/**
 * A registered hook point paused the load path (mpv `MPV_EVENT_HOOK`).
 * `engine_event_data_t` carries the hook name, continuation id, and the
 * `engine_hook_add` userdata. Born S7-mask-gated, default ON.
 */
#define ENGINE_EVENT_HOOK 14

/**
 * A subscribed log message (mpv `MPV_EVENT_LOG_MESSAGE`).
 * `engine_event_data_t` carries prefix, level string, text, and the numeric
 * level. Only delivered while a subscription is active (default off — see
 * `engine_request_log_messages`). Born S7-mask-gated, default ON.
 */
#define ENGINE_EVENT_LOG_MESSAGE 15

/**
 * An async command completed (mpv `MPV_EVENT_COMMAND_REPLY`).
 * `engine_event_data_t` carries the issue-time `reply_userdata` + the
 * operation status. Born S7-mask-gated, default ON.
 */
#define ENGINE_EVENT_COMMAND_REPLY 16

/**
 * An async property write completed (mpv `MPV_EVENT_SET_PROPERTY_REPLY`).
 * `engine_event_data_t` carries the `reply_userdata` + status (no property
 * payload, like mpv). Born S7-mask-gated, default ON.
 */
#define ENGINE_EVENT_SET_PROPERTY_REPLY 17

/**
 * An async property read completed (mpv `MPV_EVENT_GET_PROPERTY_REPLY`).
 * `engine_event_data_t` carries the `reply_userdata`, property kind, value,
 * and read status. Born S7-mask-gated, default ON.
 */
#define ENGINE_EVENT_GET_PROPERTY_REPLY 18

/**
 * Property kind discriminants, exposed to C as `ENGINE_PROPERTY_*` `#define`s.
 * Match `PropertyKind` discriminant order; used by `engine_observe_property`
 * events to select the meaning of `engine_event_data_t.property_value`.
 */
#define ENGINE_PROPERTY_POSITION 1

#define ENGINE_PROPERTY_DURATION 2

#define ENGINE_PROPERTY_STATE 3

#define ENGINE_PROPERTY_VOLUME 4

#define ENGINE_PROPERTY_SPEED 5

#define ENGINE_PROPERTY_MUTE 6

#define ENGINE_PROPERTY_FILENAME 7

#define ENGINE_PROPERTY_PATH 8

#define ENGINE_PROPERTY_MEDIA_TITLE 9

#define ENGINE_PROPERTY_FORMAT 10

#define ENGINE_PROPERTY_VIDEO_CODEC 11

#define ENGINE_PROPERTY_AUDIO_CODEC 12

#define ENGINE_PROPERTY_PLAYLIST_POS 13

#define ENGINE_PROPERTY_PLAYLIST_COUNT 14

#define ENGINE_PROPERTY_CHAPTER_LIST 15

#define ENGINE_PROPERTY_TRACK_LIST 16

#define ENGINE_PROPERTY_TRACK_COUNT 17

/**
 * Playback state discriminants, exposed to C as `ENGINE_STATE_*` `#define`s.
 * Returned by `engine_state`; order matches `PlaybackState::to_c_code`.
 */
#define ENGINE_STATE_IDLE 0

#define ENGINE_STATE_LOADING 1

#define ENGINE_STATE_PAUSED 2

#define ENGINE_STATE_PLAYING 3

#define ENGINE_STATE_SEEKING 4

#define ENGINE_STATE_ENDED 5

#define ENGINE_STATE_ERROR 6

/**
 * No value (`MPV_FORMAT_NONE`). The 0-init state, like mpv (`:633-634`).
 */
#define ENGINE_NODE_NONE 0

/**
 * Owned UTF-8 text (`MPV_FORMAT_STRING`).
 */
#define ENGINE_NODE_STRING 1

/**
 * Boolean (`MPV_FORMAT_FLAG`; mpv uses `int` 0/1).
 */
#define ENGINE_NODE_FLAG 3

/**
 * 64-bit integer (`MPV_FORMAT_INT64`).
 */
#define ENGINE_NODE_INT64 4

/**
 * Double (`MPV_FORMAT_DOUBLE`).
 */
#define ENGINE_NODE_DOUBLE 5

/**
 * Ordered values (`MPV_FORMAT_NODE_ARRAY`).
 */
#define ENGINE_NODE_ARRAY 7

/**
 * Ordered key/value pairs (`MPV_FORMAT_NODE_MAP`).
 */
#define ENGINE_NODE_MAP 8

/**
 * GPU backend selector. Passed to `engine_create`.
 */
typedef enum EngineBackend {
  ENGINE_BACKEND_VULKAN = 0,
  ENGINE_BACKEND_D3D11 = 1,
  ENGINE_BACKEND_D3D12 = 2,
  ENGINE_BACKEND_METAL = 3,
} EngineBackend;

/**
 * Declared value type of a property (mpv `mpv_format` analog, scoped to
 * ABI 0.7 plus the 0.8-candidate chapter/track lists).
 *
 * `INT64` is still reserved (no producers yet); `NODE` is produced by the
 * chapter/track lists and read via `engine_get_property_node`;
 * `OSD_STRING` is reserved for display-prettified strings (parity verified
 * on a real file later).
 */
typedef enum EngineFormat {
  ENGINE_FORMAT_STRING = 1,
  ENGINE_FORMAT_OSD_STRING = 2,
  ENGINE_FORMAT_FLAG = 3,
  ENGINE_FORMAT_INT64 = 4,
  ENGINE_FORMAT_DOUBLE = 5,
  ENGINE_FORMAT_NODE = 6,
} EngineFormat;

/**
 * Opaque engine context. Created by `engine_create`, destroyed by `engine_destroy`.
 */
typedef struct engine_ctx engine_ctx;

/**
 * Opaque handle to a presentable GPU texture returned by `engine_acquire_frame`.
 *
 * The frame owns a reference on the render pipeline's output texture. When it
 * is dropped — via `engine_release_frame`, or at session shutdown — the frame
 * is returned over the recycle channel so the render thread can free the GPU
 * resources on the thread that owns them.
 */
typedef struct engine_frame engine_frame;

/**
 * Stable C ABI name for the backend selector.
 *
 * cbindgen emits this as `typedef EngineBackend engine_backend_t;` while the
 * variant names render as `ENGINE_BACKEND_VULKAN`, etc.
 */
typedef enum EngineBackend engine_backend_t;

/**
 * An array or map payload (mpv `mpv_node_list` analog).
 */
typedef struct EngineNodeList {
  /**
   * Number of entries. Negative values are never valid.
   */
  int num;
  /**
   * Explicit padding so the layout is stable across compilers.
   */
  uint32_t _pad;
  /**
   * Array: `values[0..num]` are the items (`keys` unused, typically NULL).
   * Map: `values[N]` belongs to key `keys[N]`; no NULL keys.
   * `num == 0` ⇒ may be NULL.
   */
  struct EngineNodeC *values;
  /**
   * Array: unused. Map: `keys[0..num]` (no NULL entries). May be NULL iff
   * `num == 0`.
   */
  char **keys;
} EngineNodeList;

/**
 * Value payload of an [`EngineNodeC`] node (mpv `mpv_node::u`).
 */
typedef union EngineNodeData {
  /**
   * Valid if `format == ENGINE_NODE_STRING`.
   */
  char *string;
  /**
   * Valid if `format == ENGINE_NODE_FLAG` (0/1).
   */
  int flag;
  /**
   * Valid if `format == ENGINE_NODE_INT64`.
   */
  int64_t int64;
  /**
   * Valid if `format == ENGINE_NODE_DOUBLE`.
   */
  double double_;
  /**
   * Valid if `format == ENGINE_NODE_ARRAY` or `ENGINE_NODE_MAP`.
   */
  struct EngineNodeList *list;
} EngineNodeData;

/**
 * A generic value node (mpv `mpv_node` analog, covered subset).
 */
typedef struct EngineNodeC {
  /**
   * Type discriminant (see `ENGINE_NODE_*` constants).
   */
  uint32_t format;
  /**
   * Explicit padding so the layout is stable across compilers.
   */
  uint32_t _pad;
  /**
   * Value payload (interpretation depends on `format`).
   */
  union EngineNodeData data;
} EngineNodeC;

/**
 * D3D11 device requirements for an embedder-created device.
 *
 * All values are static facts, probed nowhere: the same device the engine
 * would create carries `VIDEO_SUPPORT|BGRA_SUPPORT`, the feature-level floor
 * is 11_0, and `CheckFormatSupport` must pass for every listed format.
 */
typedef struct EngineD3d11Requirements {
  /**
   * Creation flags (`D3D11_CREATE_DEVICE_VIDEO_SUPPORT |
   * D3D11_CREATE_DEVICE_BGRA_SUPPORT`).
   */
  uint32_t create_flags;
  /**
   * Feature-level floor as the packed `D3D_FEATURE_LEVEL` integer
   * (`0xB000` = 11_0).
   */
  uint32_t min_feature_level;
  /**
   * Entries used in `formats`.
   */
  uint32_t format_count;
  /**
   * `DXGI_FORMAT` values the engine gates (NV12, BGRA8). Extra slots stay
   * 0; read only the first `format_count`.
   */
  uint32_t formats[4];
} EngineD3d11Requirements;

/**
 * Vulkan device requirements for an embedder-created device.
 *
 * Extension pointers reference static storage. Keep them, never free them.
 * Counts tell how many entries of each array are valid.
 */
typedef struct EngineVulkanRequirements {
  /**
   * Vulkan API version the engine requests (spec packing; 1.1).
   */
  uint32_t api_version;
  /**
   * Entries used in `instance_exts`.
   */
  uint32_t instance_ext_count;
  /**
   * Instance extensions the engine always enables (decode/import path).
   */
  const char *instance_exts[1];
  /**
   * Entries used in `wsi_instance_exts`.
   */
  uint32_t wsi_instance_ext_count;
  /**
   * Instance extensions for the present path only (`VK_KHR_surface` plus
   * one per Linux display protocol). Unused for pure decode/import.
   */
  const char *wsi_instance_exts[4];
  /**
   * Entries used in `device_exts`.
   */
  uint32_t device_ext_count;
  /**
   * Device extensions the engine always enables (decode/import path).
   */
  const char *device_exts[8];
  /**
   * Entries used in `swapchain_device_exts`.
   */
  uint32_t swapchain_device_ext_count;
  /**
   * Device extensions for the present path only. Unused for pure
   * decode/import.
   */
  const char *swapchain_device_exts[1];
} EngineVulkanRequirements;

/**
 * Payload for `ENGINE_EVENT_FILE_LOADED` (S6 addition, additive).
 *
 * First field `duration_seconds` sits at offset 0, so C consumers that read
 * the legacy `data.duration_seconds` member keep working unchanged — the new
 * `file_loaded` member only appends the stream counts the S5 core payload
 * already carries (lossless `engine_event_to_node`). Union size stays 64 B.
 */
typedef struct FileLoadedData {
  /**
   * Loaded file duration in seconds (or -1.0 if unknown).
   */
  double duration_seconds;
  /**
   * Number of video streams.
   */
  uint32_t video_streams;
  /**
   * Number of audio streams.
   */
  uint32_t audio_streams;
} FileLoadedData;

/**
 * Payload for `ENGINE_EVENT_VIDEO_RECONFIG` (S8 addition, additive).
 *
 * Union size stays 64 B; older consumers ignore the new member.
 */
typedef struct VideoReconfigData {
  /**
   * Frame width in pixels.
   */
  uint32_t width;
  /**
   * Frame height in pixels.
   */
  uint32_t height;
} VideoReconfigData;

/**
 * Payload for `ENGINE_EVENT_HOOK` (S9 addition, additive).
 *
 * Union size stays 64 B; older consumers ignore the new member.
 */
typedef struct HookData {
  /**
   * Hook point name (`"on_load"`, `"on_preloaded"`, `"on_loaded"`).
   * Points at context-owned storage (see `EngineCtx::event_hook_name`):
   * valid until the next `engine_wait_event` call (mpv `mpv_event::data`
   * lifetime); copy before then, never free it. NULL only for synthetic
   * caller-built events (read as `""` by `engine_event_to_node`).
   */
  const char *name;
  /**
   * Continuation id (pass to `engine_hook_continue`, exactly once).
   */
  uint64_t id;
  /**
   * Echo of the `engine_hook_add` `reply_userdata` (mpv
   * `mpv_event::reply_userdata` for `MPV_EVENT_HOOK`).
   */
  uint64_t reply_userdata;
} HookData;

/**
 * Payload for `ENGINE_EVENT_LOG_MESSAGE` (S12a addition, additive).
 *
 * Mirrors mpv's `mpv_event_log_message` (`client.h:1438-1463`): prefix /
 * level string / text (one line + trailing newline) / numeric level. Union
 * size stays 64 B; older consumers ignore the new member.
 */
typedef struct LogMessageData {
  /**
   * Module prefix identifying the sender (e.g. `"demux"`, `"hook"`).
   * Context-owned storage (see `EngineCtx::event_log`): valid until the
   * next `engine_wait_event` call; copy before then, never free it. As a
   * special case, a log-queue overflow synthesizes prefix `"overflow"`
   * (mpv `client.h:1440-1445` parity).
   */
  const char *prefix;
  /**
   * Log level as string (`"fatal"` … `"trace"`; never `"no"`).
   * Same lifetime as `prefix`.
   */
  const char *level;
  /**
   * One line of text with a trailing newline. Same lifetime as `prefix`.
   */
  const char *text;
  /**
   * Numeric level (`mpv_log_level` values 10/20/…/70).
   */
  int log_level;
} LogMessageData;

/**
 * Payload for `ENGINE_EVENT_PROPERTY_CHANGED` (our analogue of mpv's
 * `mpv_event_property`, which `mpv_event::data` points to).
 */
typedef struct PropertyChangedData {
  /**
   * Observer id passed to `engine_observe_property` (mpv `reply_userdata`).
   */
  uint64_t property_id;
  /**
   * Which property changed; one of the `ENGINE_PROPERTY_*` constants.
   */
  int32_t property_kind;
  /**
   * New property value; seconds for position/duration, an `ENGINE_STATE_*`
   * code for state.
   */
  double property_value;
} PropertyChangedData;

/**
 * Payload for `ENGINE_EVENT_COMMAND_REPLY` and
 * `ENGINE_EVENT_SET_PROPERTY_REPLY` (S10 addition, additive).
 *
 * One shared shape: commands return status only (the S6 empty-map
 * precedent — no result-bearing command exists, so there is no result
 * member to mirror mpv's `mpv_event_command.result` yet), and mpv puts no
 * property payload behind `SET_PROPERTY_REPLY` either (`client.h:1595-1617`
 * data table). Union size stays 64 B; older consumers ignore the new member.
 */
typedef struct AsyncReplyData {
  /**
   * Echo of the issue-time `reply_userdata` (mpv
   * `mpv_event::reply_userdata`). 0 is legal but non-replies carry 0 too —
   * check the event id first (mpv `client.h:117-125`).
   */
  uint64_t reply_userdata;
  /**
   * Operation status: 0 on success, a negative error code otherwise
   * (mpv `mpv_event::error`, `client.h:1589-1594`). The *only* case with
   * no reply event is an issue-time failure (the issue call itself
   * returns non-zero — mpv `mpv_command_async` parity).
   */
  int32_t error;
  /**
   * Explicit padding so the layout is stable across compilers.
   */
  int32_t _pad;
} AsyncReplyData;

/**
 * Payload for `ENGINE_EVENT_GET_PROPERTY_REPLY` (S10 addition, additive).
 *
 * The mpv `mpv_event_property` shape (`client.h:1595-1617`): property
 * identity + value in its natural format + status. Union size stays 64 B;
 * older consumers ignore the new member.
 */
typedef struct GetPropertyReplyData {
  /**
   * Echo of the issue-time `reply_userdata` (same 0-caveat as
   * [`AsyncReplyData::reply_userdata`]).
   */
  uint64_t reply_userdata;
  /**
   * Which property was read; one of the `ENGINE_PROPERTY_*` constants.
   */
  int32_t property_kind;
  /**
   * Read status: 0 on success, a negative error code otherwise (mpv
   * `mpv_event::error`). On error the value fields hold the
   * format-based placeholder (DOUBLE `-1.0`, FLAG `0.0`, STRING NULL —
   * the sync unavailable sentinels).
   */
  int32_t error;
  /**
   * Value for DOUBLE/FLAG kinds (FLAG as `0.0`/`1.0`, the observe-channel
   * convention); `-1.0` for STRING kinds (the `engine_get_property`
   * not-double-readable sentinel — read `value_string` instead).
   */
  double value_double;
  /**
   * Value for STRING kinds. Points at context-owned storage (see
   * `EngineCtx::event_get_string`): valid until the next
   * `engine_wait_event` call (mpv `mpv_event::data` lifetime); copy before
   * then, never free it. NULL for DOUBLE/FLAG kinds (read `value_double`
   * instead) and for synthetic caller-built events.
   */
  const char *value_string;
} GetPropertyReplyData;

/**
 * Union of event payloads. Consumers switch on `event_type` to pick the
 * correct field.
 */
typedef union engine_event_data_t {
  uint8_t none;
  int32_t error_code;
  /**
   * Loaded file duration in seconds (or -1.0 if unknown).
   */
  double duration_seconds;
  /**
   * Full file-loaded payload (duration + stream counts). Shares offset 0
   * with `duration_seconds`, so legacy readers are unaffected.
   */
  struct FileLoadedData file_loaded;
  /**
   * Message text for `ENGINE_EVENT_WARNING` / `ENGINE_EVENT_ERROR`.
   * Points at context-owned storage (see `EngineCtx::event_message`):
   * valid until the next `engine_wait_event` call (mpv `mpv_event::data`
   * lifetime); copy before then, never free it. NULL when the event carries
   * no message (including synthetic events built by the caller).
   */
  const char *message;
  /**
   * Post-seek position in seconds (valid for `ENGINE_EVENT_SEEK_DONE`).
   */
  double seek_position_seconds;
  /**
   * New frame dimensions (valid for `ENGINE_EVENT_VIDEO_RECONFIG`).
   */
  struct VideoReconfigData video_reconfig;
  /**
   * Hook point name + continuation id + userdata (valid for
   * `ENGINE_EVENT_HOOK`).
   */
  struct HookData hook;
  /**
   * Log prefix + level + text + numeric level (valid for
   * `ENGINE_EVENT_LOG_MESSAGE`).
   */
  struct LogMessageData log_message;
  /**
   * Observer id, property kind, and new value (valid for
   * `ENGINE_EVENT_PROPERTY_CHANGED`). Packed in one member because union
   * fields all share offset 0 and would otherwise overwrite each other.
   */
  struct PropertyChangedData property;
  /**
   * Issue-time `reply_userdata` + operation status (valid for
   * `ENGINE_EVENT_COMMAND_REPLY` and `ENGINE_EVENT_SET_PROPERTY_REPLY` —
   * one shared shape: commands return status only, and mpv puts no
   * property payload behind `SET_PROPERTY_REPLY` either).
   */
  struct AsyncReplyData async_reply;
  /**
   * Issue-time `reply_userdata` + property kind + value + read status
   * (valid for `ENGINE_EVENT_GET_PROPERTY_REPLY` — the mpv
   * `mpv_event_property` shape).
   */
  struct GetPropertyReplyData get_property_reply;
  /**
   * Reserved space for future fields; keeps the union size stable.
   */
  uint8_t _pad[64];
} engine_event_data_t;

/**
 * C-compatible event delivered by `engine_wait_event`.
 */
typedef struct engine_event_t {
  /**
   * Event type discriminant (see `ENGINE_EVENT_*` constants in engine.h).
   */
  uint32_t event_type;
  /**
   * Explicit padding so the layout is stable across compilers.
   */
  uint32_t _pad;
  /**
   * Event-specific data (interpretation depends on `event_type`).
   */
  union engine_event_data_t data;
} engine_event_t;

/**
 * Read callback for a custom-protocol stream instance (mpv
 * `mpv_stream_cb_read_fn`, `stream_cb.h:106`).
 *
 * Semantics match `read(2)` in blocking mode: short reads allowed (fewer
 * bytes than requested — the demuxer retries for the rest); return 0 for
 * final EOF (the demuxer may retry or seek); negative for an error.
 * Runs on the decode thread. Must not call any `engine_*` function (flat
 * prohibition — with our single-ctx model mpv's cross-instance exception
 * cannot occur), must not unwind, must not block indefinitely.
 */
typedef int64_t (*engine_stream_read_fn)(void *cookie, char *buf, uint64_t nbytes);

/**
 * Seek callback (mpv `mpv_stream_cb_seek_fn`, `stream_cb.h:121-126`).
 * Absolute byte offset in, resulting offset out, negative on failure.
 * NULL ⇒ unseekable (the demuxer probes seek-to-0 right after open to
 * test seekability). Same thread/ABI rules as `read_fn`.
 */
typedef int64_t (*engine_stream_seek_fn)(void *cookie, int64_t offset);

/**
 * Size callback (mpv `mpv_stream_cb_size_fn`, `stream_cb.h:131-140`).
 * Total size in bytes, negative when unknown (a normal case, not an
 * error). NULL ⇒ unknown. Same thread/ABI rules as `read_fn`.
 */
typedef int64_t (*engine_stream_size_fn)(void *cookie);

/**
 * Close callback (mpv `mpv_stream_cb_close_fn`, `stream_cb.h:146-148`).
 * Mandatory — *"the close callback will terminate the stream instance"*.
 * Runs when the demuxer drops the stream (never call it yourself); the
 * cookie is dead afterwards. Same thread/ABI rules as `read_fn`.
 */
typedef void (*engine_stream_close_fn)(void *cookie);

/**
 * Cancel callback (mpv `mpv_stream_cb_cancel_fn`, `stream_cb.h:153-155`,
 * since API 1.106). Invoked when shutdown is observed before a read;
 * may run on any thread; must not block. NULL ⇒ nothing to cancel
 * (in-memory sources need nothing). Same ABI rules as `read_fn`.
 */
typedef void (*engine_stream_cancel_fn)(void *cookie);

/**
 * Per-stream callback table (mpv `mpv_stream_cb_info`, `stream_cb.h:169-190`
 * analog). Filled by `open_fn` during the open call; `read_fn` + `close_fn`
 * are mandatory (missing either refuses the URL).
 */
typedef struct EngineStreamInfo {
  /**
   * Opaque cookie passed to every other callback (mpv: *"doesn't even
   * need to be a valid pointer"* — never interpreted by us). Valid until
   * *we* call `close_fn` (`stream_cb.h:56-57`).
   */
  void *cookie;
  /**
   * Mandatory read callback (see [`engine_stream_read_fn`]).
   */
  engine_stream_read_fn read_fn;
  /**
   * Optional seek callback (NULL ⇒ unseekable).
   */
  engine_stream_seek_fn seek_fn;
  /**
   * Optional size callback (NULL ⇒ unknown size).
   */
  engine_stream_size_fn size_fn;
  /**
   * Mandatory close callback (see [`engine_stream_close_fn`]).
   */
  engine_stream_close_fn close_fn;
  /**
   * Optional cancel callback (NULL ⇒ nothing to cancel).
   */
  engine_stream_cancel_fn cancel_fn;
} EngineStreamInfo;

/**
 * Open callback for a read-only custom protocol (mpv
 * `mpv_stream_cb_open_ro_fn`, `stream_cb.h:208-215`).
 *
 * Receives the full URI *with* protocol prefix and fills `info` (cookie +
 * callback table) during the call only. Return 0 on success, negative
 * (`MPV_ERROR_LOADING_FAILED` analog) to refuse the URL. Each stream
 * instance may carry different callbacks. Same ABI rules as `read_fn`.
 */
typedef int (*engine_stream_open_fn)(void *user_data, const char *uri, struct EngineStreamInfo *info);

/**
 * Stable C ABI name for the format selector.
 *
 * cbindgen emits this as `typedef EngineFormat engine_format_t;` while the
 * variant names render as `ENGINE_FORMAT_STRING`, etc.
 */
typedef enum EngineFormat engine_format_t;

/**
 * Stable C ABI name for the node struct.
 */
typedef struct EngineNodeC engine_node_t;

/**
 * Stable C ABI name for the node list struct.
 */
typedef struct EngineNodeList engine_node_list_t;

/**
 * Stable C ABI name for the node payload union.
 */
typedef union EngineNodeData engine_node_data_t;

/**
 * Stable C ABI name for the stream callback table.
 */
typedef struct EngineStreamInfo engine_stream_info_t;

#ifdef __cplusplus
extern "C" {
#endif // __cplusplus

/**
 * Current API version. Bump the major number whenever a breaking ABI change
 * is made to `engine.h`.
 *
 * Format: `(major << 16) | minor`
 */
extern const uint32_t ENGINE_API_VERSION;

/**
 * Create a new engine context using `backend`.
 *
 * `native_device` is an optional pre-created GPU device handle:
 * * Vulkan  → `VkDevice`
 * * D3D11   → `ID3D11Device *`
 * * D3D12   → `ID3D12Device *`
 * * Metal   → `id<MTLDevice>`
 *
 * Pass `NULL` to let the engine create its own device.
 *
 * D3D11 (Windows + `d3d11` feature, docs/19 §1e): `NULL` creates a device
 * with `VIDEO_SUPPORT|BGRA_SUPPORT` (shared by decode and present —
 * single-device, no fences); non-`NULL` wraps the caller's `ID3D11Device *`
 * (`AddRef`d exactly once, never over-released). A borrowed device created
 * with `D3D11_CREATE_DEVICE_SINGLETHREADED` is rejected (two engine threads
 * share the immediate context — silent corruption otherwise), formats the
 * engine requires (NV12, BGRA8) are gated via `CheckFormatSupport`, and the
 * video device/context QI probe fails closed pre-Win8. Enabling multithread
 * protection mutates a borrowed device — disclosed here, not silent
 * (docs/19 §1a device-mutation rule).
 *
 * Audit (TODO NEXT-1 — the Phase-0 "args ignored" note is closed): only the
 * Windows + `d3d11` path consumes these args today. Every other backend
 * stores `backend` on the ctx and ignores `native_device` here; Vulkan
 * device setup (including a caller-supplied `VkDevice`) lives in
 * `engine_init_renderer`, and D3D12/Metal have no device path yet. Unknown
 * backend discriminants are stored, not rejected.
 * Returns a pointer to the newly created context, or NULL on failure.
 * Call `engine_last_error(NULL)` to retrieve a diagnostic string on NULL return.
 */
struct engine_ctx *engine_create(engine_backend_t backend, void *native_device);

/**
 * Destroy an engine context and release all GPU resources.
 *
 * After this call, `ctx` is invalid and must not be used. All frames acquired
 * from `engine_acquire_frame` must have been returned via `engine_release_frame`
 * beforehand.
 *
 * The decode + render threads are stopped and joined, and the libplacebo
 * pipeline is torn down on the render thread, before the context is freed.
 */
void engine_destroy(struct engine_ctx *ctx);

/**
 * Initialise the render pipeline for this context.
 *
 * For the Vulkan backend this creates a `VulkanDevice` (or wraps the
 * caller-supplied `native_vk_device` when non-NULL) and attaches the
 * libplacebo render pipeline (colour management, scaling, debanding, HDR
 * tone-mapping).
 *
 * Requires the engine to be built with the `libplacebo` feature; otherwise
 * returns a negative error code with a diagnostic via `engine_last_error`.
 *
 * Returns 0 on success, negative error code on failure.
 */
int engine_init_renderer(struct engine_ctx *ctx, void *native_vk_device);

/**
 * Query whether the render pipeline is initialised and ready.
 *
 * @return 1 if ready, 0 otherwise.
 */
int engine_renderer_ready(const struct engine_ctx *ctx);

/**
 * Open a media file at `path` (UTF-8, null-terminated).
 *
 * On success the engine is in the `Paused` state at position 0 and a
 * `ENGINE_EVENT_FILE_LOADED` event has been emitted. Hardware (VA-API) decode
 * is attempted first and falls back to software if unavailable (mpv
 * `--hwdec=auto` behaviour), emitting a `ENGINE_EVENT_WARNING` on fallback.
 *
 * Playlist bookkeeping (ABI 0.7, mpv `loadfile` default `replace`): an empty
 * queue gains the path at index 0; otherwise the current entry is replaced
 * in place (the queue never grows across repeated direct loads, and
 * `playlist-pos` keeps pointing at what is playing).
 *
 * Returns 0 on success, a negative error code on failure.
 */
int engine_load_file(struct engine_ctx *ctx, const char *path);

/**
 * Append `path` to the play queue (mpv `loadfile … append`).
 *
 * Never interrupts playback. Returns the new entry's index (>= 0), or a
 * negative error code: `-100` on null ctx / null path, `-5` on non-UTF-8 or
 * empty path (an entry that can never open is queue poison — rejected here).
 */
int engine_playlist_append(struct engine_ctx *ctx, const char *path);

/**
 * Load + auto-play the next entry relative to the current position
 * (mpv `playlist-next`).
 *
 * From an empty queue: `-6` (`NotFound`, "playlist is empty"). Already at
 * the last entry: `-5` (`InvalidState`, "already at last playlist entry") —
 * the two cases need different consumer recovery, so they get different
 * codes. On success returns 0; when the target fails to open, returns the
 * `load_path` code and the queue position has still moved (recovery is
 * `prev`, not retry).
 */
int engine_playlist_next(struct engine_ctx *ctx);

/**
 * Load + auto-play the previous entry relative to the current position
 * (mpv `playlist-prev`). Error codes mirror [`engine_playlist_next`].
 */
int engine_playlist_prev(struct engine_ctx *ctx);

/**
 * Stop playback, drop the session, empty the queue (mpv `playlist-clear`).
 *
 * Always returns 0 — even with no session and an empty queue (idempotent).
 * Observed `playlist-pos`/`playlist-count` flush to `-1`/`0`.
 */
int engine_playlist_clear(struct engine_ctx *ctx);

/**
 * Path of entry `index` as a malloc'd NUL-terminated string (the 0.6 getter
 * contract: caller frees with `engine_free`).
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx,
 * `-5` (`InvalidState`) on null `out`, `-6` (`NotFound`) when `index` is
 * `< 0` or `>=` the queue length.
 */
int engine_playlist_get(const struct engine_ctx *ctx, int index, char **out);

/**
 * Start or resume playback.
 *
 * The decode + render threads are spawned on the first call and kept alive
 * across pause/resume. Playing from `Ended` restarts from the beginning.
 */
int engine_play(struct engine_ctx *ctx);

/**
 * Pause playback. A no-op if already paused.
 */
int engine_pause(struct engine_ctx *ctx);

/**
 * Seek to `seconds` from the beginning of the file.
 *
 * Returns immediately; the engine enters the `Seeking` state and emits
 * `ENGINE_EVENT_SEEK_DONE` with the target position once the first post-seek
 * frame is rendered. Pre-seek frames still in the pipeline are discarded.
 * Non-finite targets (NaN or infinite) report `-5` without touching state;
 * negative targets clamp to 0.
 */
int engine_seek(struct engine_ctx *ctx, double seconds);

/**
 * Current playback position in seconds, or -1.0 if no file is loaded.
 *
 * Mirrors mpv's `time-pos` property (`get_playback_time`, `playloop.c:555-569`):
 * while a seek is in flight the position reports the seek target (the clock was
 * re-based by `engine_seek`), and the value is clamped to `[0, duration]`.
 * A loaded-but-never-played file reports 0.0.
 */
double engine_position(const struct engine_ctx *ctx);

/**
 * Duration of the loaded file in seconds, or -1.0 if no file is loaded or the
 * duration is unknown (mpv's `duration` property / `get_time_length`).
 */
double engine_duration(const struct engine_ctx *ctx);

/**
 * Buffered audio in the sink in seconds, or -1.0 if no file is loaded or the
 * file carries no audio.
 *
 * This is the `ao_get_delay` value (mpv `audio/out/buffer.c:295`): device
 * delay from backend state (`:305`) plus queued samples over the sample rate
 * (`:317`), clamped at zero (`:309`). It feeds the playing-PTS computation
 * (`player/audio.c:624-629`: written PTS minus delay). It is NOT mpv's
 * `audio-delay` user option (an A/V offset at `player/command.c:1952`) —
 * this reports sink buffering only.
 *
 * The decode thread refreshes the shared cell on every `AudioPump::poll_delay`;
 * a loaded-but-never-played file reports the last polled value (0.0 fresh at
 * load). Null-safe (returns -1.0), same contract as [`engine_position`].
 */
double engine_audio_delay(const struct engine_ctx *ctx);

/**
 * Current [`PlaybackState`] as a stable C code (`ENGINE_STATE_*`), or -1 if
 * `ctx` is NULL. Pollable counterpart to `engine_wait_event`, mirroring mpv's
 * `pause`/`core-idle` properties.
 */
int engine_state(const struct engine_ctx *ctx);

/**
 * Read a property by name.
 *
 * Supported names: `"position"` / `"time-pos"`, `"duration"`, `"state"`,
 * `"volume"`, `"speed"` / `"playback-speed"`, `"mute"`,
 * `"playlist-pos"`, `"playlist-count"`, `"chapter-list"`, `"track-list"`,
 * `"track-count"`.
 *
 * String-typed properties (`"filename"`, `"path"`, `"media-title"`,
 * `"format"`, `"video-codec"`, `"audio-codec"`) are NOT double-readable:
 * they report -1.0 here — read them with `engine_get_property_string`.
 * NODE-typed properties (`"chapter-list"`, `"track-list"`) read here as
 * their entry count (mpv's `…/count` sub-paths); `"track-count"` is the same
 * scalar as a directly observable DOUBLE kind. Full trees come from
 * `engine_get_property_node`.
 *
 * Returns the value on success, or -1.0 when the property is unavailable
 * (null ctx, null/unparseable name, no file loaded for position/duration,
 * unknown name).
 *
 * The per-property helpers (`engine_position`, `engine_duration`,
 * `engine_state`) remain available for existing consumers.
 *
 * **Null-safe from the start** (mpv `mpv_get_property` returns
 * `MPV_ERROR_INVALID_PARAMETER` for a null ctx); do not use `.expect()` here.
 */
double engine_get_property(const struct engine_ctx *ctx, const char *property_name);

/**
 * Register an observer for a property (mpv `mpv_observe_property` analog).
 *
 * `id` is an opaque caller-chosen value that is echoed back on every
 * `ENGINE_EVENT_PROPERTY_CHANGED` event (mpv `reply_userdata`). `property_name`
 * is one of: `"position"` / `"time-pos"`, `"duration"`, `"state"`,
 * `"volume"`, `"speed"` / `"playback-speed"`, `"mute"`, `"filename"`,
 * `"path"`, `"media-title"`, `"format"`, `"video-codec"`, `"audio-codec"`,
 * `"playlist-pos"`, `"playlist-count"`, `"chapter-list"`, `"track-list"`,
 * `"track-count"`.
 * String-typed properties observe as a constant 0.0 placeholder (events stay
 * `f64`); read their text with `engine_get_property_string`. NODE-typed
 * properties (`chapter-list`/`track-list`) observe as their entry count —
 * the scalar mpv exposes as the `…/count` sub-paths — so a length change
 * fires; same-length content swaps do not (compare the NODE for identity).
 * `track-count` is the directly observable DOUBLE form of that scalar.
 * The observer receives an
 * initial event with the current value, then an event on every subsequent
 * change. Events are delivered over the same bounded bus as `engine_wait_event`.
 *
 * Returns 0 on success, or a negative error code (unknown property = -6
 * `ENGINE_ERR_NOT_FOUND`; id already in use = -5 `ENGINE_ERR_INVALID_STATE`).
 */
int engine_observe_property(struct engine_ctx *ctx, uint64_t id, const char *property_name);

/**
 * Remove every observer registered with `id` (mpv `mpv_unobserve_property`
 * analog). Pass `id = 0` to remove all observers.
 *
 * Returns the number of observers removed (>= 0), or a negative error code if
 * `ctx` is NULL.
 */
int engine_unobserve_property(struct engine_ctx *ctx, uint64_t id);

/**
 * Set a property by name.
 *
 * Supported writable properties:
 * - `"volume"` — soft volume 0.0–200.0, default 100.0 (mpv `volume`)
 * - `"speed"` / `"playback-speed"` — playback rate 0.01–100.0 (mpv `speed`)
 * - `"mute"` — 0.0 = unmuted, non-zero = muted (mpv `mute`)
 * - `"pause"` — 0.0 = play, non-zero = pause (alias; calls `do_play`/`do_pause`)
 *
 * Returns 0 on success, or a negative error code:
 *   -5  ENGINE_ERR_INVALID_STATE  (e.g. set pause with no file loaded)
 *   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
 * -100  out-of-range value, or null ctx
 *
 * mpv reference: `mpv_set_property`, `player/client.c:1311`;
 * property table `player/command.c:4609–4693`.
 */
int engine_set_property(struct engine_ctx *ctx, const char *property_name, double value);

/**
 * Reset a writable property to its default (mpv `mpv_del_property`,
 * `client.h:1096` analog).
 *
 * Writable DOUBLE/FLAG properties reset to defaults (`volume → 100`,
 * `speed → 1`, `mute → false`); read-only kinds (position/duration/state,
 * all STRING properties), the `"pause"` alias, and unknown names ⇒ `-6`
 * `ENGINE_ERR_NOT_FOUND`; null ctx ⇒ `-100`.
 *
 * mpv reference: `mpv_del_property`, `client.h:1096` ("equivalent to running
 * the command `del [name]`").
 */
int engine_del_property(struct engine_ctx *ctx, const char *property_name);

/**
 * Execute a command from a string (mpv `mpv_command_string` analog).
 *
 * Supported commands (same spelling as mpv):
 *
 * | Command                        | Effect                                         |
 * |-------------------------------|------------------------------------------------|
 * | `cycle pause`                 | Toggle play ↔ pause                            |
 * | `cycle mute`                  | Toggle mute on/off                             |
 * | `set <property> <value>`      | Set a property (via `set_property`)            |
 * | `add <property> <delta>`      | Add delta to a numeric property                |
 * | `seek <seconds>`              | Seek to absolute position                      |
 * | `seek <seconds> relative`     | Seek relative to current position              |
 * | `stop`                        | Pause and seek to 0                            |
 * | `playlist-next`               | Load + auto-play the next queue entry          |
 * | `playlist-prev`               | Load + auto-play the previous queue entry      |
 * | `playlist-clear`              | Stop playback and empty the queue              |
 * | `loadfile <path> [append]`    | Load `path` (replace current) or queue it      |
 *
 * `cycle` is deliberately scoped to the two *flag* properties (pause, mute).
 * mpv's range-cycle semantics for numeric properties (e.g. `cycle volume`
 * stepping through [min,max]) need per-property cycle ranges our ABI does not
 * define yet — return `NotFound` rather than fake a 0↔1 toggle.
 *
 * Returns 0 on success, negative error code on failure.
 *
 * mpv reference: `mpv_command_string` → `mp_input_parse_cmd` →
 * `run_command`; command table at `command.c:7485`.
 */
int engine_command(struct engine_ctx *ctx, const char *command);

/**
 * Execute a command from an argv array (mpv `mpv_command`, `client.h:908`
 * analog).
 *
 * Joins `argv[0..argc]` with single spaces and delegates to the same
 * internals as `engine_command` (never re-enters the extern — Step 6½ rule).
 * Documented join caveat: arguments containing spaces (e.g. paths) do not
 * round-trip through the join — C callers must use `engine_load_file` /
 * `engine_playlist_append` for those.
 *
 * Returns 0 on success, or a negative error code:
 *  -5  ENGINE_ERR_INVALID_STATE  (non-UTF-8 element)
 *  -6  ENGINE_ERR_NOT_FOUND      (unknown command, via `engine_command`)
 * -100  null ctx, null argv, `argc <= 0`, null element, or out-of-range
 *       numeric (via `engine_command`)
 *
 * mpv reference: `mpv_command`, `client.h:908` (NULL-terminated `args`);
 * ours takes an explicit `argc` instead of the NULL terminator. Q1 edge
 * semantics (empty args / NULL `argv[0]` ⇒ `MPV_ERROR_INVALID_PARAMETER`
 * in mpv) map to `-100` here — pinned by test, not accidental.
 */
int engine_command_argv(struct engine_ctx *ctx, const char *const *argv, int argc);

/**
 * Declared value type of a property (mpv's `mpv_get_property` format
 * negotiation / `M_PROPERTY_GET_TYPE` analog).
 *
 * Returns an `ENGINE_FORMAT_*` discriminant (non-negative), or a negative
 * error code: `-1` when `name` is null, non-UTF-8, or unknown; `-100` on
 * null ctx. Never panics across FFI.
 *
 * The return type is `int`, not `engine_format_t`, so the `-1`/`-100`
 * sentinels stay sound (constructing an out-of-range C enum on the Rust
 * side would be UB — the same reason `engine_state` returns `int`).
 * C consumers compare non-negative results against `ENGINE_FORMAT_*`.
 */
int engine_get_property_format(const struct engine_ctx *ctx, const char *property_name);

/**
 * String value of any property (mpv `mpv_get_property_string`,
 * `player/client.c:1493` analog).
 *
 * DOUBLE → decimal, FLAG → `"yes"`/`"no"`, STRING → passthrough. NODE-typed
 * properties (`chapter-list`/`track-list`) have no string image — like mpv's
 * per-format read rules, each channel reads its own family: they report
 * `-5` here, directing to `engine_get_property_node` (their entry count is
 * available on the double channel as `track-count` / the list counts).
 * On success writes a `libc::malloc`'d NUL-terminated string to `*out`; the
 * caller must free it with `engine_free()`.
 *
 * Returns 0 on success, or a negative error code:
 *   -5  ENGINE_ERR_INVALID_STATE  (null/unparseable name, null out, no file
 *                                  loaded for file-backed properties, or a
 *                                  NODE-typed property read as string)
 *   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
 * -100  null ctx, or OOM
 */
int engine_get_property_string(const struct engine_ctx *ctx, const char *property_name, char **out);

/**
 * Display-prettified string value of any property (mpv
 * `mpv_get_property_osd_string`, `client.h:1159` analog — the S8
 * `ENGINE_FORMAT_OSD_STRING` producer).
 *
 * Same `libc::malloc` out-contract as `engine_get_property_string` (caller
 * frees with `engine_free`). Display rules (the §4 Q2 ground truth, read off
 * mpv behaviour + source, not headers):
 *
 * * OSD strings go through `M_PROPERTY_PRINT`, which falls back to the
 *   option type's `pretty_print` when the property has no PRINT override
 *   (`options/m_property.c:146-154`). Time properties therefore render via
 *   `pretty_print_time` = `mp_format_time(t, false)` = `%H:%M:%S` with no
 *   fractions (`common/common.c:92`, `options/m_option.c:2905`) — e.g. 5.5 s
 *   → `"00:00:05"`, 65.5 s → `"00:01:05"`. (Raw `GET_STRING` would give
 *   `%f`, e.g. `"5.500000"` — that is *not* what this returns.)
 * * `volume` honours its PRINT override: `"%.f"` (`player/command.c:1760`,
 *   e.g. 75.5 → `"76"`). The `%` glyph in mpv's OSD comes from the display
 *   *template* (`"Volume: ${?volume:${volume}% …}"`, `command.c:5099`), not
 *   the property string — so neither does ours.
 * * `speed` (no override) renders via `pretty_print_double`: `%.4f` trimmed
 *   (`"2"`, `"1.5"`, `"1.2346"`).
 * * Flags render `"yes"`/`"no"`; `state` renders its lowercase name
 *   (`"playing"`, …); strings pass through; `playlist-pos`/`count` render as
 *   integers.
 * * Unavailable values (no file for position/duration, unknown duration,
 *   absent string backing, NODE-typed properties — read those with
 *   `engine_get_property_node`) are errors (`-5`), like mpv's
 *   `M_PROPERTY_UNAVAILABLE` — never fabricated stamps.
 *
 * Returns 0 on success, or a negative error code:
 *   -5  ENGINE_ERR_INVALID_STATE  (null/unparseable name, null out,
 *                                  unavailable value, or a NODE-typed
 *                                  property read as OSD string)
 *   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
 * -100  null ctx, or OOM
 */
int engine_get_property_osd_string(const struct engine_ctx *ctx,
                                   const char *property_name,
                                   char **out);

/**
 * NODE value of any property (mpv `mpv_get_property` with `MPV_FORMAT_NODE`,
 * `client.h:1134` analog — the read side of the S5/S6 NODE contract).
 *
 * Every property is node-readable: scalars map through their natural image
 * (`Double`→`DOUBLE`, `Flag`→`FLAG`, `String`→`STRING`) and
 * `chapter-list`/`track-list` produce their array-of-maps
 * (`chapters_to_node` / `tracks_to_node` key layouts); no file loaded ⇒
 * empty arrays (mpv returns empty lists when idle). `track-count` reads as
 * its `DOUBLE` scalar.
 *
 * `*out` is fully overwritten (never read — safe on caller stack garbage)
 * with `libc::malloc`'d allocations; release with
 * `engine_free_node_contents` (the S6 uniform rule — the 0.6
 * `engine_get_property_string` precedent, `ffi/src/lib.rs:malloc_cstring`).
 * On error `*out` is reset to `NONE` (mpv: "may be left as an empty node").
 * Do not call from inside the S7 wakeup C callback (no ABI calls there).
 *
 * Returns 0 on success, or a negative error code:
 *   -5  ENGINE_ERR_INVALID_STATE  (null/unparseable name, null out, or no
 *                                  file loaded for file-backed scalars)
 *   -6  ENGINE_ERR_NOT_FOUND      (unknown property name)
 * -100  null ctx, or OOM
 */
int engine_get_property_node(const struct engine_ctx *ctx,
                             const char *property_name,
                             struct EngineNodeC *out);

/**
 * Parse `value` per the property's format and set it (mpv
 * `mpv_set_property_string`, `client.c:1345` analog).
 *
 * DOUBLE props parse `f64` (ranges enforced as in `engine_set_property`);
 * FLAG props accept `yes/no/true/false/1/0`; STRING and NODE props pass
 * through (all string properties and both list properties are read-only →
 * `-6`). `"pause"` accepts flag strings as an alias for play/pause.
 *
 * Returns 0 on success, or a negative error code:
 *   -5  ENGINE_ERR_INVALID_STATE  (unparseable value, or null name/value)
 *   -6  ENGINE_ERR_NOT_FOUND      (unknown or read-only property)
 * -100  null ctx (or out-of-range numeric, via `engine_set_property`)
 */
int engine_set_property_string(struct engine_ctx *ctx,
                               const char *property_name,
                               const char *value);

/**
 * Free memory returned by the ABI — the strings from
 * `engine_get_property_string` (mpv `mpv_free`, `client.c:2128` analog).
 * A null pointer is a no-op. Must pair exactly once with each returned
 * string; anything else is a caller bug (double-free / foreign pointer).
 */
void engine_free(void *ptr);

/**
 * Acquire the next presentable frame.
 *
 * The caller receives a native GPU texture handle via `engine_frame_native_handle`.
 * The frame **must** be returned via `engine_release_frame` before the engine
 * can recycle the backing memory (the texture is freed on the render thread).
 *
 * Returns NULL if no frame is ready (non-blocking).
 */
struct engine_frame *engine_acquire_frame(struct engine_ctx *ctx);

/**
 * Return the native GPU texture handle for `frame`.
 *
 * The type of the returned pointer matches the backend passed to `engine_create`:
 * * Vulkan  → `VkImage` (u64 non-dispatchable handle cast to pointer)
 * * D3D11   → `ID3D11Texture2D *`
 * * D3D12   → `ID3D12Resource *`
 * * Metal   → `id<MTLTexture>`
 *
 * Software-decoded frames (the headless fallback) return a pointer to an
 * engine-owned CPU payload rather than a GPU texture until the CPU→GPU upload
 * path lands.
 */
void *engine_frame_native_handle(const struct engine_frame *frame);

/**
 * Return the presentation timestamp (PTS) of a frame in seconds.
 */
double engine_frame_pts(const struct engine_frame *frame);

/**
 * Return the width of a frame in pixels.
 */
uint32_t engine_frame_width(const struct engine_frame *frame);

/**
 * Return the height of a frame in pixels.
 */
uint32_t engine_frame_height(const struct engine_frame *frame);

/**
 * Return the D3D11VA array slice (texture-array index) of a frame.
 *
 * Non-D3D11 frames report 0. Null-safe (returns 0), like the other frame
 * getters.
 */
uint32_t engine_frame_subresource(const struct engine_frame *frame);

/**
 * Return the `DXGI_FORMAT` of a frame (read from `GetDesc` at import).
 *
 * Non-D3D11 frames report 0. Null-safe (returns 0), same contract as
 * [`engine_frame_subresource`].
 */
uint32_t engine_frame_dxgi_format(const struct engine_frame *frame);

/**
 * Return the colour primaries of a frame (`AVCOL_PRI_*` from the bitstream).
 *
 * Rendered Vulkan output carries its source's colour. `AVCOL_PRI_UNSPECIFIED`
 * (2) when the bitstream named no value. Null-safe (returns 0), same
 * contract as [`engine_frame_subresource`].
 */
int engine_frame_color_primaries(const struct engine_frame *frame);

/**
 * Return the transfer characteristic of a frame (`AVCOL_TRC_*`).
 *
 * Same source and null contract as [`engine_frame_color_primaries`].
 */
int engine_frame_color_trc(const struct engine_frame *frame);

/**
 * Return the YCbCr matrix coefficients of a frame (`AVCOL_SPC_*`).
 *
 * Same source and null contract as [`engine_frame_color_primaries`].
 */
int engine_frame_color_space(const struct engine_frame *frame);

/**
 * Return the luma/chroma range of a frame (`AVCOL_RANGE_*`).
 *
 * Same source and null contract as [`engine_frame_color_primaries`].
 */
int engine_frame_color_range(const struct engine_frame *frame);

/**
 * Return the left crop inset of a frame in pixels (`AVFrame.crop_left`).
 *
 * Zero when the full frame is visible. Null-safe (returns 0), same
 * contract as [`engine_frame_color_primaries`].
 */
uint32_t engine_frame_crop_left(const struct engine_frame *frame);

/**
 * Return the top crop inset of a frame in pixels (`AVFrame.crop_top`).
 *
 * Same source and null contract as [`engine_frame_crop_left`].
 */
uint32_t engine_frame_crop_top(const struct engine_frame *frame);

/**
 * Return the right crop inset of a frame in pixels (`AVFrame.crop_right`).
 *
 * Same source and null contract as [`engine_frame_crop_left`].
 */
uint32_t engine_frame_crop_right(const struct engine_frame *frame);

/**
 * Return the bottom crop inset of a frame in pixels (`AVFrame.crop_bottom`).
 *
 * Same source and null contract as [`engine_frame_crop_left`].
 */
uint32_t engine_frame_crop_bottom(const struct engine_frame *frame);

/**
 * Return the clockwise display rotation of a frame in degrees (`0..360`,
 * from displaymatrix side data, 0 when absent).
 *
 * Null-safe (returns 0), same contract as [`engine_frame_crop_left`].
 */
int engine_frame_rotation_degrees(const struct engine_frame *frame);

/**
 * Return whether a frame flips vertically on display (negative
 * displaymatrix determinant: 1 flips, 0 presents as decoded).
 *
 * Null-safe (returns 0), same contract as [`engine_frame_crop_left`].
 */
int engine_frame_flip_vertical(const struct engine_frame *frame);

/**
 * Release a frame back to the engine's pool.
 *
 * Must be called exactly once for each frame acquired via `engine_acquire_frame`.
 * The frame's GPU resources are freed on the render thread, not on the caller's.
 */
void engine_release_frame(struct engine_ctx *ctx, struct engine_frame *frame);

/**
 * Attach a Win32 window to the D3D11 session (Pixel-2 present tail).
 *
 * Creates (or re-creates) the DXGI flip-model swapchain for `hwnd` at
 * `width` x `height` on the shared device and drops any cached converter
 * (geometry changed — it rebuilds lazily on first present). The swapchain
 * lives in the context until the next attach or destroy.
 *
 * Returns 0 on success, negative on error: `-100` on null ctx / null hwnd,
 * `-1` on failure with a diagnostic via `engine_last_error` (no device,
 * no `d3d11` stack, DXGI failure). Presenting is
 * [`engine_d3d11_present_frame`]; the window is never owned (no
 * `MakeWindowAssociation` side effects beyond mpv's documented set).
 *
 * # Safety
 *
 * `hwnd` must be null or a live `HWND` (`*mut c_void` so the FFI surface
 * never names a windowing type — docs/22 §3). Anything else is UB per the
 * usual COM contract.
 */
int engine_d3d11_attach_window(struct engine_ctx *ctx, void *hwnd, uint32_t width, uint32_t height);

/**
 * Present an acquired D3D11 frame to the attached window (Pixel-2 tail).
 *
 * Blits the frame's decoder texture (array slice from the frame) to the
 * attached swapchain backbuffer via the cached video converter, then
 * `Present(1)` (vsync). Single shared device, no fences (mpv ordering,
 * `video/out/d3d11/context.c:233-293`; docs/22 §2).
 *
 * The frame is **borrowed, not consumed**: it must still be returned via
 * `engine_release_frame` exactly once. Safe to call at most once per
 * acquire (a second present of the same frame re-presents the same
 * texture — harmless, not an error).
 *
 * Returns 0 on success, negative on error: `-100` on null ctx / null
 * frame, `-1` on failure with a diagnostic via `engine_last_error` (no
 * attached window, non-D3D11 frame, converter or `Present` failure).
 *
 * # Safety
 *
 * Follows the `engine_acquire_frame` / `engine_release_frame` contract:
 * `frame` must be live (acquired, not yet released).
 */
int engine_d3d11_present_frame(struct engine_ctx *ctx, const struct engine_frame *frame);

/**
 * Report the D3D11 device requirements (docs/24 §2.2).
 *
 * Runs before device creation on any config, including stub builds: the
 * facts are static, probed nowhere. Returns 0 on success, `-100` on null
 * `out`.
 */
int engine_d3d11_requirements(struct EngineD3d11Requirements *out);

/**
 * Report the Vulkan device requirements (docs/24 §2.2).
 *
 * Same pre-creation contract as [`engine_d3d11_requirements`]. Extension
 * pointers stay valid forever (static storage). Returns 0 on success,
 * `-100` on null `out`.
 */
int engine_vulkan_requirements(struct EngineVulkanRequirements *out);

/**
 * Adopt a caller-created `VkDevice` into this context (docs/24 §2.3).
 *
 * Reject-early shape: null ctx or null device reports `-100`; a context
 * created for another backend reports `-1` with a diagnostic. Wrap itself
 * is Phase 2 work (`VulkanDevice::create` ignores a caller device today),
 * so a well-formed call still reports `-1` with a `NotBuilt`-style
 * diagnostic through `engine_last_error`. Never a silent success.
 *
 * # Safety
 *
 * `vk_device`, when non-null, must be a live `VkDevice` (forwarded to the
 * wrap contract when wrap lands).
 */
int engine_vulkan_wrap_device(struct engine_ctx *ctx, void *vk_device);

/**
 * Adopt a caller-created `ID3D12Device` into this context (docs/24 §2.3).
 *
 * Reject-early shape, matching [`engine_vulkan_wrap_device`]: null ctx or
 * null device reports `-100`; a context created for another backend reports
 * `-1` with a diagnostic.
 *
 * D3D12 v1 is wrap-only (2026-10-12 decision): the pointer is adopted via
 * [`D3d12Device::wrap`](engine_gpu_d3d::D3d12Device::wrap) — exactly one
 * `AddRef`, released on context destroy — and there is no create path
 * (`D3D12CreateDevice`, adapter selection, and feature-level negotiation
 * are follow-ups, not this wave). Staging readback stays on the D3D11
 * path; no readback heap, no native decode interop (docs/14 §4b). A
 * well-formed call stores the device and reports 0; without the Windows +
 * `d3d12` stack it reports `-1` with a diagnostic. Never a silent success.
 *
 * # Safety
 *
 * `d3d12_device`, when non-null, must be a live `ID3D12Device *`.
 */
int engine_d3d12_wrap_device(struct engine_ctx *ctx, void *d3d12_device);

/**
 * Adopt a caller-created `MTLDevice` into this context (docs/24 §2.3).
 *
 * Same reject-early shape as [`engine_vulkan_wrap_device`]. The Metal
 * backend is a Phase 3 stub (`MetalDevice::create` reports `NotBuilt`), so
 * a well-formed call reports `-1` with a diagnostic. Never a silent
 * success.
 *
 * # Safety
 *
 * `mtl_device`, when non-null, must be a live `id<MTLDevice>`.
 */
int engine_metal_wrap_device(struct engine_ctx *ctx, void *mtl_device);

/**
 * Wait for an event, blocking for at most `timeout_seconds`.
 *
 * Writes the event into `*out`. Returns 1 if an event was available, 0 on
 * timeout, negative on error (-100 on null ctx/out).
 *
 * Timeout mapping: NaN and negative values poll (zero wait); infinite or
 * overflowing values wait without bound. No input panics.
 *
 * EOF auto-advance (ABI 0.7): the call that dequeues an `EndOfFile` also
 * performs the playlist advance — when the state is still `Ended` (the
 * stale-EOF guard, §4c) and a next entry exists, that entry is loaded and
 * auto-played *before* the `EndOfFile` is mapped into `*out`, so the
 * consumer-visible sequence is `END_OF_FILE` (entry N) → `FILE_LOADED`
 * (entry N+1, already `Playing`). This is a documented divergence from mpv
 * (whose core thread drives the advance; `loadfile.c:2281–2294`): the
 * one-threading-model rule forbids a background advance thread and the
 * render thread must never open a demuxer, so the advance executes on the
 * thread that dequeues the EOF. Consequences, stated plainly:
 * * **Event delivery drives the advance** — a consumer that only pops frames
 *   and never drains events sees no advance (the bounded bus already
 *   requires draining).
 * * The dequeuing call pays a synchronous demux open (same cost class as
 *   `engine_load_file`); `timeout == 0` polling callers pay it too.
 * * An advance target that fails to open leaves state `Error` with an `Error`
 *   event queued behind the in-hand `EndOfFile` (no skip-broken-entry).
 * * Frames acquired but not released across an advance hit the pre-existing
 *   cross-session release hazard (same as an `engine_load_file` reload):
 *   drain or release all frames before advancing; behaviour on violation is
 *   best-effort recycle, never memory-unsafety.
 */
int engine_wait_event(struct engine_ctx *ctx, struct engine_event_t *out, double timeout_seconds);

/**
 * Return a null-terminated UTF-8 string describing the last error on `ctx`.
 *
 * When `ctx` is NULL, returns the last `engine_create` failure message (or a
 * static fallback when no create has failed yet).
 * The returned pointer is valid until the next call on this context.
 */
const char *engine_last_error(const struct engine_ctx *ctx);

/**
 * Return the string name of a backend enum value (e.g. "vulkan", "d3d11").
 * Returns "unknown" for unrecognised values.
 */
const char *engine_backend_name(engine_backend_t backend);

/**
 * Static client name (mpv `mpv_client_name`, `client.h:408` analog).
 *
 * Single-ctx model: every context reports the same static `"avio-engine"`
 * (mpv gives each client a unique name; we have exactly one client per
 * context, so the name is a constant). `ctx` is accepted for mpv call-shape
 * parity and ignored — NULL-safe, still returns the static. The pointer is
 * valid forever; never free it.
 */
const char *engine_client_name(const struct engine_ctx *_ctx);

/**
 * Static client id (mpv `mpv_client_id`, `client.h:425` analog).
 *
 * Single-ctx model: the id is the constant 1 (mpv ids are never 0 or
 * negative, and never reused; with one client per context a constant
 * satisfies both). `ctx` is accepted for mpv call-shape parity and ignored —
 * NULL-safe, still returns 1.
 */
int64_t engine_client_id(const struct engine_ctx *_ctx);

/**
 * Static symbolic name for an `ENGINE_EVENT_*` code (mpv `mpv_event_name`,
 * `client.h:1392` analog).
 *
 * Kebab-case names (`"file-loaded"`, `"seek-done"`, `"property-change"`,
 * `"start-file"`, `"playback-restart"`, `"video-reconfig"`, `"hook"`, …); see
 * [`engine_core::event_name`] for the full table. Returns NULL for
 * unknown codes (mpv parity — never a placeholder). The pointer is valid
 * forever; never free it.
 */
const char *engine_event_name(uint32_t event_type);

/**
 * Monotonic microseconds (mpv `mpv_get_time_us`, `client.h:623` analog).
 *
 * The *global* clock, not the playback position (use `engine_position` for
 * that). Null ctx ⇒ `-1` — a documented divergence: mpv returns the time
 * regardless of handle validity, but without a context we report no clock
 * rather than fabricate instance-independent state.
 */
int64_t engine_get_time_us(const struct engine_ctx *ctx);

/**
 * Monotonic nanoseconds (mpv `mpv_get_time_ns`, `client.h:618` analog).
 *
 * Same epoch as [`engine_get_time_us`]; equals `us * 1000` ± scheduling
 * jitter. Null ctx ⇒ `-1` (same divergence as `engine_get_time_us`).
 */
int64_t engine_get_time_ns(const struct engine_ctx *ctx);

/**
 * Free the data referenced by a NODE the library handed out (mpv
 * `mpv_free_node_contents`, `client.h:857` analog).
 *
 * Recursively frees every string/list reachable from `node`, then resets
 * `node.format = ENGINE_NODE_NONE` — a shallow reset that keeps the struct
 * (mpv `:850-856` parity). NULL-safe and NONE-is-no-op. Pair exactly once
 * with each out-node from `engine_event_to_node` / `engine_command_node` /
 * `engine_command_ret`; anything else is a caller bug (double-free /
 * foreign pointer — same contract as `engine_free`).
 */
void engine_free_node_contents(struct EngineNodeC *node);

/**
 * Serialise one event into a NODE map (mpv `mpv_event_to_node`,
 * `client.h:1655` analog).
 *
 * `*dst` is fully overwritten (never read) with `libc::malloc`'d allocations
 * in the [`c_event_to_node`] key layout; release with
 * `engine_free_node_contents`. `src` is not modified (mpv's "not const due
 * to prejudice" is not repeated — ours is `*const`). Must handle all 18
 * current events (VM-doable test matrix: one NODE per event variant, plus
 * the S6 `file_loaded`/`message`, S8 `video_reconfig`, S9 `hook`, S12a
 * `log_message`, and S10 `async_reply`/`get_property_reply` members for
 * lossless payloads).
 *
 * Returns 0 on success, or a negative error code: `-100` on null `dst`/`src`
 * or OOM, `-6` on unknown `event_type` / unknown `property_kind`. On error
 * `*dst` is reset to an empty (`NONE`) node (mpv: "may be left as an empty
 * node").
 *
 * mpv reference: `mpv_event_to_node`, `client.h:1606-1638` (+ impl
 * `player/client.c:1951`).
 */
int engine_event_to_node(struct EngineNodeC *dst, const struct engine_event_t *src);

/**
 * Execute a command from a NODE (mpv `mpv_command_node`, `client.h:948`
 * analog).
 *
 * * `NODE_ARRAY` ⇒ positional argv: each element stringifies via
 *   [`node_scalar_to_arg`], then follows the S3 join path into the
 *   `engine_command` internals (never re-enters the extern). Empty array ⇒
 *   `-100` (mirrors `argc <= 0`).
 * * `NODE_MAP` ⇒ named args **only where the command table supports them**
 *   (mpv `:948` named-arg caveat verbatim — most commands take positional
 *   arrays, and ours currently take none): requires `"_name"` (else `"name"`
 *   fallback) holding the command string; the optional `"_flags"` array must
 *   be absent or empty (prefixes unsupported); any other key ⇒ `-6`. A
 *   bare `{_name}` map therefore runs zero-arg commands (`playlist-next`,
 *   `stop`, …).
 *
 * `result` is optional (NULL ⇒ ignored, like mpv); on success a non-NULL
 * `*result` receives an empty MAP (see [`fill_empty_map`]); on error it is
 * left untouched (mpv: "not set on error").
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx/args,
 * reserved formats 2/6/9, over-deep nesting, null members, `num < 0`,
 * missing/non-string `_name`, non-array `_flags`, non-scalar array elements
 * (plus whatever the command itself returns); `-5` on non-UTF-8 strings;
 * `-6` on unknown commands / named args / non-empty `_flags` / unknown event
 * payloads surfaced through commands.
 *
 * Inbound NODEs are copied-then-used with [`node_c_to_owned`] (depth-checked
 * at 64 first); caller memory is never freed.
 *
 * mpv reference: `mpv_command_node`, `client.h:920-948`.
 */
int engine_command_node(struct engine_ctx *ctx,
                        const struct EngineNodeC *args,
                        struct EngineNodeC *result);

/**
 * Execute a command from argv and return a result NODE (mpv `mpv_command_ret`,
 * `client.h:964` analog).
 *
 * `argv[0..argc]` follows the S3 join path into the `engine_command`
 * internals (same codes as `engine_command_argv`: null ctx/argv, `argc <= 0`,
 * null element ⇒ `-100`; non-UTF-8 ⇒ `-5`). `result` is optional (NULL ⇒
 * ignored); on success a non-NULL `*result` receives an empty MAP (see
 * [`fill_empty_map`] — no result-bearing commands exist yet); on error it is
 * left untouched.
 *
 * mpv reference: `mpv_command_ret`, `client.h:964` (NULL-terminated `args`;
 * ours takes explicit `argc` like `engine_command_argv`).
 */
int engine_command_ret(struct engine_ctx *ctx,
                       const char *const *argv,
                       int argc,
                       struct EngineNodeC *result);

/**
 * Register a hook handler (mpv `mpv_hook_add`, `client.h:1821` analog).
 *
 * The next load reaching the named point emits one `ENGINE_EVENT_HOOK` per
 * matching registration (lower `priority` first, ties in registration order
 * — mpv `client.h:1800-1808` parity; use 0 as a neutral default) and blocks
 * until `engine_hook_continue`. v1 points: `"on_load"` (before the demux
 * open), `"on_preloaded"` (after probing, before session spawn),
 * `"on_loaded"` (after the session is built, before first play).
 *
 * Unknown names register successfully but never fire (mpv `:1814-1818`
 * parity — a typo costs silence, not an error; `engine_event_name` will not
 * help you here). Registrations cannot be removed (mpv `:1792-1796`); they
 * die with the context. `reply_userdata` echoes in the `HOOK` event (0 is
 * legal but non-replies carry 0 too — check the event id first, mpv
 * `client.h:117-125`).
 *
 * Do not call from inside the S7 wakeup C callback (no ABI calls there, full
 * stop). Destroying the context mid-hook is a caller bug — serialize API
 * calls (mpv's destroyed-mid-hook auto-continue is a multi-client nicety our
 * single-ctx model does not mirror).
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx / null
 * name, `-5` on non-UTF-8 name.
 *
 * mpv reference: `mpv_hook_add`, `client.h:1790-1821` (+ hook list
 * `DOCS/man/input.rst:2040-2093`, call sites `player/loadfile.c`).
 */
int engine_hook_add(struct engine_ctx *ctx,
                    uint64_t reply_userdata,
                    const char *name,
                    int priority);

/**
 * Answer a blocked hook (mpv `mpv_hook_continue`, `client.h:1840` analog).
 *
 * Pass the `id` from the `HOOK` event's `hook` member. Resumes the blocked
 * `load_path` exactly once; there is no cancel or stop (mpv `:1826-1830`).
 * Calling twice for one `HOOK`, passing an unknown id (including one that
 * already timed out — the 5 s auto-continue preserves exactly-once), or
 * answering on the wrong context is an error (mpv: "explicitly undefined
 * behavior" — ours is a checked `-6`, never UB).
 *
 * A hook that is never continued blocks its load for 5 s, then auto-continues
 * with an `ENGINE_EVENT_WARNING` (documented divergence: mpv blocks
 * indefinitely; a dead embedder must not wedge a load forever).
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx, `-6`
 * on unknown / already-answered id.
 *
 * mpv reference: `mpv_hook_continue`, `client.h:1840-1848` (+
 * `player/command.c:273-298`).
 */
int engine_hook_continue(struct engine_ctx *ctx, uint64_t id);

/**
 * Run a command asynchronously (mpv `mpv_command_async`, `client.h:995`
 * analog).
 *
 * Validates `argv[0..argc]` (same codes as `engine_command_argv`),
 * reserves a reply slot, and enqueues. The command executes synchronously
 * inside the next `engine_wait_event` / `engine_wait_async_requests` pump
 * on the waiting thread (wake-slot dispatch — documented divergence from
 * mpv's core-thread-concurrent dispatch; **no new threads**), posting
 * `ENGINE_EVENT_COMMAND_REPLY` with the status in `async_reply.error`
 * (commands return status only — no result payload, the S6 empty-map
 * precedent). `reply_userdata` echoes in the reply (0 is legal but
 * non-replies carry 0 too — check the event id first, mpv
 * `client.h:117-125`).
 *
 * No completion order is promised across concurrent async calls (mpv
 * `client.h:127-129` — match replies by `reply_userdata`, never by arrival
 * order). Commands that load (`loadfile`, `playlist-next/prev`) run the
 * hook protocol inline, exactly like their sync form (a blocked hook stalls
 * the pumping thread until continued).
 *
 * Returns 0 with the reply pending, or a negative error code with no reply
 * following: `-100` on null ctx / null argv / `argc <= 0` / null element /
 * choked bus (reply slot unreservable — drain events and retry); `-5` on
 * non-UTF-8 element. Dispatch errors (unknown command, bad values) surface
 * in the reply's error field, not here.
 *
 * Do not call from inside the S7 wakeup C callback (no ABI calls there).
 *
 * mpv reference: `mpv_command_async`, `client.h:975-995` (+ `run_async`
 * `player/client.c:1074-1084`).
 */
int engine_command_async(struct engine_ctx *ctx,
                         uint64_t reply_userdata,
                         const char *const *argv,
                         int argc);

/**
 * Run a NODE command asynchronously (mpv `mpv_command_node_async`,
 * `client.h:1012` analog).
 *
 * Same as [`engine_command_async`], but the command arrives as a NODE:
 * `NODE_ARRAY` ⇒ positional argv, `NODE_MAP` ⇒ `_name`/`name` with
 * absent-or-empty `_flags` (the mpv `:948` named-arg caveat — anything else
 * ⇒ `-6`). The tree is validated + reduced to argv at issue (copy-then-use,
 * depth-64 gate); the pump runs the one command implementation. Replies
 * `ENGINE_EVENT_COMMAND_REPLY` (mpv parity — node-async replies are command
 * replies, never a second reply shape).
 *
 * Returns 0 with the reply pending, or a negative error code with no reply
 * following: `-100` on null ctx/args, reserved formats 2/6/9, over-deep
 * nesting, null members, `num < 0`, missing/non-string `_name`, non-array
 * `_flags`, non-scalar array elements, or a choked bus; `-5` on non-UTF-8
 * strings; `-6` on named args / non-empty `_flags`.
 *
 * Do not call from inside the S7 wakeup C callback (no ABI calls there).
 *
 * mpv reference: `mpv_command_node_async`, `client.h:998-1012`.
 */
int engine_command_node_async(struct engine_ctx *ctx,
                              uint64_t reply_userdata,
                              const struct EngineNodeC *args);

/**
 * Set a property asynchronously (mpv `mpv_set_property_async`,
 * `client.h:1357` analog).
 *
 * Validates the name is known (unknown ⇒ `-6`, no reply), reserves a reply
 * slot, and enqueues. The write executes through the `set_property`
 * internals in the next pump, posting `ENGINE_EVENT_SET_PROPERTY_REPLY`
 * with the status (no property payload, like mpv). Writable names are the
 * sync set (`volume`, `speed`/`playback-speed`, `mute`, the `pause` alias);
 * read-only names pass validation and fail at execution with `-6` in the
 * reply (mpv validates the value format at issue and the property at
 * execution — ours has no value format to check, so only known-ness gates
 * the issue).
 *
 * Divergence from mpv's signature (documented): no `format`/`data` pair —
 * the value is the `double` the sync `engine_set_property` takes (string
 * writes stay sync via `engine_set_property_string`); format negotiation
 * is `engine_get_property_format`'s job.
 *
 * Returns 0 with the reply pending, or a negative error code with no reply
 * following: `-100` on null ctx / null name / choked bus; `-5` on
 * non-UTF-8 name; `-6` on unknown name.
 *
 * Do not call from inside the S7 wakeup C callback (no ABI calls there).
 *
 * mpv reference: `mpv_set_property_async`, `client.h:1357-1380` (+ impl
 * `player/client.c:1382-1405`).
 */
int engine_set_property_async(struct engine_ctx *ctx,
                              uint64_t reply_userdata,
                              const char *property_name,
                              double value);

/**
 * Read a property asynchronously (mpv `mpv_get_property_async`,
 * `client.h:1507` analog).
 *
 * Validates the name is known (unknown ⇒ `-6`, no reply), reserves a reply
 * slot, and enqueues. The read executes through the typed property readers
 * in the next pump, posting `ENGINE_EVENT_GET_PROPERTY_REPLY` with the
 * value in its natural format (`value_double` for DOUBLE/FLAG kinds —
 * FLAG as `0.0`/`1.0`; `value_string` for STRING kinds, `value_double`
 * `-1.0` beside it) plus the read status in `error`. A value that became
 * unavailable between issue and pump (e.g. session-less `time-pos` after
 * `playlist-clear`) replies the format placeholder with the negative
 * status.
 *
 * Divergence from mpv's signature (documented): no `format` parameter —
 * the sync getters carry no format either (negotiation is
 * `engine_get_property_format`'s job); the reply always carries the
 * natural format.
 *
 * Returns 0 with the reply pending, or a negative error code with no reply
 * following: `-100` on null ctx / null name / choked bus; `-5` on
 * non-UTF-8 name; `-6` on unknown name.
 *
 * Do not call from inside the S7 wakeup C callback (no ABI calls there).
 *
 * mpv reference: `mpv_get_property_async`, `client.h:1507-1520` (+ impl
 * `player/client.c:1522-1545`, read path `getproperty_fn`).
 */
int engine_get_property_async(struct engine_ctx *ctx,
                              uint64_t reply_userdata,
                              const char *property_name);

/**
 * Abort pending async commands with a matching id (mpv
 * `mpv_abort_async_command`, `client.h:1045` analog).
 *
 * Marks every pending **command** (`command_async` / `command_node_async`)
 * entry with `reply_userdata` cancelled; the pump drops them without
 * execution or reply. Property asyncs register no abort entries (mpv
 * `client.c:1253-1255` parity), so aborting them — like aborting an unknown
 * id — is a silent no-op returning 0. There is no cancel/stop beyond this
 * (mpv `:1826-1830` hooks-analogous rule: abort is the only signal).
 *
 * In-flight semantics: ops execute synchronously inside the pump with no
 * preemption point, so an abort landing between issue-return and reply
 * suppresses before execution; an op already picked up by the pump always
 * runs to completion (mpv `client.h:1019-1045` parity — "in-flight work runs
 * to completion", here collapsed to the pump's atomic drain). The effective
 * window is _after_ the issue call returns and _before_ the reply is posted
 * (the mpv `client.h:1038-1042` race note, quoted: "You have to be careful
 * of race conditions" in exactly that window).
 *
 * Returns 0 always (silent no-ops included), or `-100` on null ctx.
 *
 * mpv reference: `mpv_abort_async_command`, `client.h:1019-1045` (+ filter
 * `player/client.c:1253-1255`, trigger `client.c:403-424`).
 */
int engine_abort_async_command(struct engine_ctx *ctx, uint64_t reply_userdata);

/**
 * Block until all async requests are done — synchronously (mpv
 * `mpv_wait_async_requests`, `client.h:1784` analog).
 *
 * The headless test seam: drains the log tap, then executes every pending
 * request via [`EngineCtx::pump_async`] (posting replies) — without
 * consuming the event queue (mpv `client.c:392-397` parity: "the event queue
 * is not emptied"). Returns 0, or `-100` on null ctx.
 *
 * Divergence from mpv's signature (documented): mpv returns void; ours
 * returns the uniform return code so a null ctx is distinguishable from
 * success.
 *
 * mpv reference: `mpv_wait_async_requests`, `client.h:1776-1784` (+ impl
 * `player/client.c:392-397`).
 */
int engine_wait_async_requests(struct engine_ctx *ctx);

/**
 * Enable or disable receiving log messages (mpv `mpv_request_log_messages`,
 * `client.h:1687` analog).
 *
 * `min_level` is one of `"no" fatal error warn info v debug trace`
 * (case-sensitive, like mpv). `"no"` (the default) disables and clears the
 * queue + overflow flag; a *different* level clears and re-subscribes with
 * that level's bound (1000 entries, 10000 at `"v"` or noisier);
 * re-requesting the current level keeps the queue. Subscribed messages
 * surface as `ENGINE_EVENT_LOG_MESSAGE` on the next `engine_wait_event`
 * (level-filtered at push — verbose messages arriving while unsubscribed or
 * below the level leave no trace, not even an overflow flag).
 *
 * `tracing` mapping (documented, mpv `msg.c` parity): `fatal`/`error` map
 * from `ERROR`-and-above internals, `warn` from warnings, `info` from
 * informational records, `v`/`debug` from debug records, `trace` from trace
 * records. Enabling the tap never re-routes internal logging — today the
 * producers are the demux-open failure (`"demux"`, error) and the hook
 * auto-continue (`"hook"`, warn); a global `tracing` subscriber is
 * deliberately NOT installed (core handoff: no global state, session-layer
 * work if ever needed).
 *
 * Performance note (binding): the bridge never blocks a producer — a full
 * queue drops + flags overflow (surfaced once as `prefix = "overflow"` after
 * the drain). Verbose levels can choke the queue; enable `debug`/`trace`
 * only while draining (`client.h:287-294`, `:1697` caveat).
 *
 * Security note (binding): log text never carries full URLs — producers
 * redact to scheme+host (see [`redact_url`]); custom schemes receive no
 * sandboxing (a malicious provider runs with host privileges — the embedder
 * vets providers).
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx / null
 * level / non-UTF-8 level / unknown level string (mpv
 * `MPV_ERROR_INVALID_PARAMETER` — including `"terminal-default"`,
 * `"status"`, `"stats"`, and `""`).
 *
 * mpv reference: `mpv_request_log_messages`, `client.h:1674-1692` (+ impl
 * `player/client.c:1871-1936`, levels `common/msg.c:1198-1221`).
 */
int engine_request_log_messages(struct engine_ctx *ctx, const char *min_level);

/**
 * Register a custom read-only stream protocol (mpv `mpv_stream_cb_add_ro`,
 * `stream_cb.h:233` analog).
 *
 * After this call, loads of `protocol://…` URLs open through `open_fn`
 * (which receives the full URI *with* prefix and fills the per-stream
 * callback table during the call) instead of the file path, and decode
 * through the normal demux path (custom `AVIOContext`) — EOF/seek semantics
 * stay mpv-faithful. The seek-to-0 probe runs right after open (mpv
 * `stream_cb.h:114-128`): unseekable is a normal outcome, never open
 * failure.
 *
 * Rules (mpv parity): `protocol` is a URI scheme (lowercase
 * `a–z` first, then `a–z 0–9 + - .` — uppercase is rejected, not folded,
 * because mpv matches with `strcmp`); duplicates keep the previous handler
 * and fail; any scheme FFmpeg already serves (`file`, `http(s)`, … —
 * asked of lavf itself, not a hardcoded list) is rejected; `open_fn` is
 * mandatory. There is no removal API (registrations die with the context —
 * `stream_cb.h:224-226`); there are no writable protocols (`ro` only —
 * `:216-218`).
 *
 * Thread-safety contract (binding): callbacks run on the decode thread;
 * they must not call any `engine_*` function (flat — no cross-instance
 * exception under our single-ctx model), must not unwind, and must not
 * block indefinitely. `cancel_fn` (when set) is non-blocking and may run on
 * any thread. The cookie lives until *we* call `close_fn` — never close it
 * yourself (`:56-57`).
 *
 * Security notes (binding): no network code lives in-tree — transports are
 * FFmpeg lavf or the consumer's callbacks; custom schemes receive no
 * sandboxing (a malicious `open_fn` runs with host privileges — vet
 * providers); loads and errors redact URLs to scheme+host (never userinfo,
 * query, or fragment).
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx /
 * null protocol / null `open_fn` / ill-formed scheme / duplicate protocol /
 * built-in collision (the reason is in `engine_last_error`); `-5` on
 * non-UTF-8 protocol.
 *
 * mpv reference: `mpv_stream_cb_add_ro`, `stream_cb.h:216-233` (+ registry
 * `player/client.c:2201-2260`, built-in check `stream/stream.c:953-965`).
 */
int engine_stream_cb_add_ro(struct engine_ctx *ctx,
                            const char *protocol,
                            void *user_data,
                            engine_stream_open_fn open_fn);

/**
 * Enable or disable delivery of one event (mpv `mpv_request_event`,
 * `client.h:1671` analog).
 *
 * The mask filters at push time: disabling drops the event silently (no
 * queue entry, no callback, no pipe byte); events queued while enabled stay
 * deliverable. The mask defaults all-ON for every `ENGINE_EVENT_*` code, so
 * behaviour is unchanged until a consumer opts out (S8's new events are born
 * gated the same way — default ON, maskable OFF).
 *
 * Returns 0 on success, or a negative error code: `-100` on null ctx or
 * `enable` not 0/1 (mpv `MPV_ERROR_INVALID_PARAMETER`); `-6` on unknown
 * `event_type` (no `engine_event_name`); `-5` when disabling `SHUTDOWN`
 * (mpv forbids it too — `MPV_ERROR_INVALID_PARAMETER` there; `-5` here so
 * the always-on policy is distinguishable from a generic parameter error).
 *
 * mpv reference: `mpv_request_event`, `client.h:1660-1671` (+ mask check
 * `client.c:737-739`, default mask `client.c:294`).
 */
int engine_request_event(struct engine_ctx *ctx, uint32_t event_type, int enable);

/**
 * Interrupt the blocking `engine_wait_event` (mpv `mpv_wakeup`,
 * `client.h:1735` analog).
 *
 * Wakes the thread currently waiting in `engine_wait_event`, which then
 * returns 0 (never a fake event — a queued event still wins the race). If no
 * thread is waiting, the token pends and the next `wait_event` returns
 * immediately (no lost wakeups). Fires the wakeup callback and appends one
 * pipe byte, like every other wake source.
 *
 * NULL-safe no-op (mpv would fault on a null handle; teardown races wake a
 * possibly-dead context, so hardening beats parity here — documented).
 *
 * One threading model: no new threads — the waiter is already blocked in
 * `wait_event`; this only posts a coalesced token.
 *
 * mpv reference: `mpv_wakeup`, `client.h:1735-1750` + `client.c:956-961`.
 */
void engine_wakeup(struct engine_ctx *ctx);

/**
 * Set the wakeup callback (mpv `mpv_set_wakeup_callback`, `client.h:1773`
 * analog).
 *
 * The callback fires on every queued event push and every wake. Only one
 * callback can be set (setting replaces). `cb == NULL` clears. Installing a
 * non-NULL callback invokes it once immediately (mpv parity,
 * `client.c:375-379`).
 *
 * Restrictions, mpv `:1773` verbatim as they apply to us: the callback is
 * invoked from the pushing/waking thread (including the render thread) —
 * make no assumptions about the environment and return as soon as possible
 * (no long blocking waits; no unwinding out of the callback; do not change
 * thread-local state such as the floating-point environment). **You are not
 * allowed to call any engine API function inside the callback** — in
 * particular, do no processing in it; wake another thread that drains
 * `engine_wait_event` with no timeout until it returns 0. The callback is
 * strictly for notification. Note at most one invocation may cover multiple
 * queued events.
 *
 * NULL ctx is a no-op (same hardening as [`engine_wakeup`]).
 *
 * mpv reference: `mpv_set_wakeup_callback`, `client.h:1753-1773` +
 * `client.c:369-380`.
 */
void engine_set_wakeup_callback(struct engine_ctx *ctx, void (*cb)(void*), void *userdata);

/**
 * Read end of the wakeup pipe (mpv `mpv_get_wakeup_pipe`, `client.h:1902`
 * analog).
 *
 * Unix `pipe` created lazily on first call (non-blocking + cloexec, mpv
 * `osdep/io.c:141` parity); the same fd on every later call; closed when the
 * context is destroyed. Every queued push/wake appends one byte (a full pipe
 * coalesces instead of blocking). Poll for `POLLIN`, then drain with `read`
 * and call `engine_wait_event(ctx, &ev, 0)` until it returns 0 — the pipe
 * contents are meaningless single bytes, and there is not necessarily one
 * byte per event (mpv example pattern, `:1902` docs).
 *
 * Returns the fd, or `-1` on null ctx, on creation failure, or on non-Unix
 * platforms (Windows named-pipe equivalent is a documented follow-up; mpv
 * marks this deprecated upstream in favour of the callback — we keep it for
 * foreign-loop interop and say so).
 *
 * Headless-test seam (no fd needed in unit tests): `engine_wakeup` then
 * `engine_wait_event(ctx, &ev, 0)` returns 0.
 *
 * mpv reference: `mpv_get_wakeup_pipe`, `client.h:1786-1902` (deprecated
 * upstream) + `client.c:1934-1942`.
 */
int engine_get_wakeup_pipe(const struct engine_ctx *ctx);

#ifdef __cplusplus
}  // extern "C"
#endif  // __cplusplus

#endif  /* ENGINE_H */
