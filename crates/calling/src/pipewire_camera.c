#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <pipewire/pipewire.h>
#include <spa/param/video/format-utils.h>
#include <spa/pod/builder.h>
#include <spa/utils/dict.h>

/* Keep in sync with PipeWirePixelFormat in camera_pipewire.rs. */
enum rt_pw_pixel_format {
    RT_PW_FMT_NV12 = 1,
    RT_PW_FMT_I420 = 2,
    RT_PW_FMT_YUY2 = 3,
    RT_PW_FMT_BGRA = 4,
    RT_PW_FMT_RGBA = 5,
    RT_PW_FMT_MJPEG = 6,
};

typedef void (*rt_pw_device_cb)(
    uint32_t node_id,
    const char *node_name,
    const char *friendly_name,
    const char *device_api,
    const char *v4l2_path,
    void *user_data);

typedef void (*rt_pw_frame_cb)(
    uint32_t format_code,
    uint32_t width,
    uint32_t height,
    uint32_t stride,
    uint32_t fps,
    const uint8_t *data,
    size_t len,
    void *user_data);

typedef void (*rt_pw_error_cb)(const char *message, void *user_data);

struct rt_pw_api {
    void *handle;
    void (*pw_init)(int *argc, char **argv[]);
    struct pw_main_loop *(*pw_main_loop_new)(const struct spa_dict *props);
    struct pw_loop *(*pw_main_loop_get_loop)(struct pw_main_loop *loop);
    int (*pw_main_loop_run)(struct pw_main_loop *loop);
    int (*pw_main_loop_quit)(struct pw_main_loop *loop);
    void (*pw_main_loop_destroy)(struct pw_main_loop *loop);

    struct pw_thread_loop *(*pw_thread_loop_new)(const char *name, const struct spa_dict *props);
    struct pw_loop *(*pw_thread_loop_get_loop)(struct pw_thread_loop *loop);
    int (*pw_thread_loop_start)(struct pw_thread_loop *loop);
    void (*pw_thread_loop_stop)(struct pw_thread_loop *loop);
    void (*pw_thread_loop_destroy)(struct pw_thread_loop *loop);
    void (*pw_thread_loop_lock)(struct pw_thread_loop *loop);
    void (*pw_thread_loop_unlock)(struct pw_thread_loop *loop);

    struct pw_context *(*pw_context_new)(struct pw_loop *main_loop, struct pw_properties *props, size_t user_data_size);
    struct pw_core *(*pw_context_connect)(struct pw_context *context, struct pw_properties *properties, size_t user_data_size);
    struct pw_core *(*pw_context_connect_fd)(struct pw_context *context, int fd, struct pw_properties *properties, size_t user_data_size);
    void (*pw_context_destroy)(struct pw_context *context);
    int (*pw_core_disconnect)(struct pw_core *core);
    void (*pw_proxy_destroy)(struct pw_proxy *proxy);

    struct pw_properties *(*pw_properties_new)(const char *key, ...);
    struct pw_stream *(*pw_stream_new)(struct pw_core *core, const char *name, struct pw_properties *props);
    void (*pw_stream_add_listener)(struct pw_stream *stream, struct spa_hook *listener, const struct pw_stream_events *events, void *data);
    int (*pw_stream_connect)(struct pw_stream *stream, enum pw_direction direction, uint32_t target_id, enum pw_stream_flags flags, const struct spa_pod **params, uint32_t n_params);
    int (*pw_stream_disconnect)(struct pw_stream *stream);
    void (*pw_stream_destroy)(struct pw_stream *stream);
    struct pw_buffer *(*pw_stream_dequeue_buffer)(struct pw_stream *stream);
    int (*pw_stream_queue_buffer)(struct pw_stream *stream, struct pw_buffer *buffer);
};

static pthread_once_t g_api_once = PTHREAD_ONCE_INIT;
static struct rt_pw_api g_api;
static int g_api_ok = 0;

static int load_sym(void *handle, const char *name, void **out) {
    *out = dlsym(handle, name);
    return *out != NULL;
}

static void init_pw_api(void) {
    void *handle = dlopen("libpipewire-0.3.so.0", RTLD_LAZY | RTLD_LOCAL);
    if (!handle) {
        return;
    }
    struct rt_pw_api api = {0};
    api.handle = handle;
    int ok =
        load_sym(handle, "pw_init", (void **)&api.pw_init) &&
        load_sym(handle, "pw_main_loop_new", (void **)&api.pw_main_loop_new) &&
        load_sym(handle, "pw_main_loop_get_loop", (void **)&api.pw_main_loop_get_loop) &&
        load_sym(handle, "pw_main_loop_run", (void **)&api.pw_main_loop_run) &&
        load_sym(handle, "pw_main_loop_quit", (void **)&api.pw_main_loop_quit) &&
        load_sym(handle, "pw_main_loop_destroy", (void **)&api.pw_main_loop_destroy) &&
        load_sym(handle, "pw_thread_loop_new", (void **)&api.pw_thread_loop_new) &&
        load_sym(handle, "pw_thread_loop_get_loop", (void **)&api.pw_thread_loop_get_loop) &&
        load_sym(handle, "pw_thread_loop_start", (void **)&api.pw_thread_loop_start) &&
        load_sym(handle, "pw_thread_loop_stop", (void **)&api.pw_thread_loop_stop) &&
        load_sym(handle, "pw_thread_loop_destroy", (void **)&api.pw_thread_loop_destroy) &&
        load_sym(handle, "pw_thread_loop_lock", (void **)&api.pw_thread_loop_lock) &&
        load_sym(handle, "pw_thread_loop_unlock", (void **)&api.pw_thread_loop_unlock) &&
        load_sym(handle, "pw_context_new", (void **)&api.pw_context_new) &&
        load_sym(handle, "pw_context_connect", (void **)&api.pw_context_connect) &&
        load_sym(handle, "pw_context_connect_fd", (void **)&api.pw_context_connect_fd) &&
        load_sym(handle, "pw_context_destroy", (void **)&api.pw_context_destroy) &&
        load_sym(handle, "pw_core_disconnect", (void **)&api.pw_core_disconnect) &&
        load_sym(handle, "pw_proxy_destroy", (void **)&api.pw_proxy_destroy) &&
        load_sym(handle, "pw_properties_new", (void **)&api.pw_properties_new) &&
        load_sym(handle, "pw_stream_new", (void **)&api.pw_stream_new) &&
        load_sym(handle, "pw_stream_add_listener", (void **)&api.pw_stream_add_listener) &&
        load_sym(handle, "pw_stream_connect", (void **)&api.pw_stream_connect) &&
        load_sym(handle, "pw_stream_disconnect", (void **)&api.pw_stream_disconnect) &&
        load_sym(handle, "pw_stream_destroy", (void **)&api.pw_stream_destroy) &&
        load_sym(handle, "pw_stream_dequeue_buffer", (void **)&api.pw_stream_dequeue_buffer) &&
        load_sym(handle, "pw_stream_queue_buffer", (void **)&api.pw_stream_queue_buffer);
    if (!ok) {
        dlclose(handle);
        return;
    }
    api.pw_init(NULL, NULL);
    g_api = api;
    g_api_ok = 1;
}

static const struct rt_pw_api *get_pw_api(void) {
    pthread_once(&g_api_once, init_pw_api);
    return g_api_ok ? &g_api : NULL;
}

int rt_pw_is_available(void) {
    return get_pw_api() != NULL ? 1 : 0;
}

static struct pw_core *connect_core(const struct rt_pw_api *api, struct pw_context *ctx, int pw_fd) {
    if (pw_fd >= 0) {
        int dup_fd = fcntl(pw_fd, F_DUPFD_CLOEXEC, 0);
        if (dup_fd < 0) {
            return NULL;
        }
        // Per pipewire/core.h, pw_context_connect_fd closes dup_fd on both disconnect and error.
        return api->pw_context_connect_fd(ctx, dup_fd, NULL, 0);
    }
    return api->pw_context_connect(ctx, NULL, 0);
}

struct list_state {
    const struct rt_pw_api *api;
    struct pw_main_loop *loop;
    int sync_seq;
    int sync_done;
    rt_pw_device_cb cb;
    void *user_data;
};

static void on_registry_global(
    void *data,
    uint32_t id,
    uint32_t permissions,
    const char *type,
    uint32_t version,
    const struct spa_dict *props) {
    (void)permissions;
    (void)version;
    struct list_state *state = (struct list_state *)data;
    if (!props || !type || strcmp(type, PW_TYPE_INTERFACE_Node) != 0) {
        return;
    }
    const char *media_class = spa_dict_lookup(props, PW_KEY_MEDIA_CLASS);
    if (!media_class || strcmp(media_class, "Video/Source") != 0) {
        return;
    }
    const char *node_name = spa_dict_lookup(props, PW_KEY_NODE_NAME);
    const char *node_desc = spa_dict_lookup(props, PW_KEY_NODE_DESCRIPTION);
    const char *node_nick = spa_dict_lookup(props, PW_KEY_NODE_NICK);
    const char *friendly = node_desc ? node_desc : (node_nick ? node_nick : (node_name ? node_name : ""));
    const char *device_api = spa_dict_lookup(props, PW_KEY_DEVICE_API);
    const char *v4l2_path = spa_dict_lookup(props, "api.v4l2.path");
    const char *object_path = spa_dict_lookup(props, "object.path");
    if ((!v4l2_path || !v4l2_path[0]) && object_path && strncmp(object_path, "v4l2:", 5) == 0 && object_path[5] != '\0') {
        v4l2_path = object_path + 5;
        if (!device_api || !device_api[0]) {
            device_api = "v4l2";
        }
    }

    state->cb(
        id,
        node_name ? node_name : "",
        friendly,
        device_api ? device_api : "",
        v4l2_path ? v4l2_path : "",
        state->user_data);
}

static void on_core_done(void *data, uint32_t id, int seq) {
    struct list_state *state = (struct list_state *)data;
    if (id == PW_ID_CORE && seq == state->sync_seq) {
        state->sync_done = 1;
        state->api->pw_main_loop_quit(state->loop);
    }
}

static void on_list_timeout(void *data, uint64_t expirations) {
    (void)expirations;
    struct list_state *state = (struct list_state *)data;
    state->api->pw_main_loop_quit(state->loop);
}

int rt_pw_list_cameras(int pw_fd, rt_pw_device_cb cb, void *user_data) {
    const struct rt_pw_api *api = get_pw_api();
    if (!api || !cb) {
        return -1;
    }
    struct pw_main_loop *loop = api->pw_main_loop_new(NULL);
    if (!loop) {
        return -1;
    }
    struct pw_loop *pw_loop = api->pw_main_loop_get_loop(loop);
    struct pw_context *ctx = api->pw_context_new(pw_loop, NULL, 0);
    if (!ctx) {
        api->pw_main_loop_destroy(loop);
        return -1;
    }
    struct pw_core *core = connect_core(api, ctx, pw_fd);
    if (!core) {
        api->pw_context_destroy(ctx);
        api->pw_main_loop_destroy(loop);
        return -1;
    }

    struct list_state state = {
        .api = api,
        .loop = loop,
        .sync_seq = 0,
        .cb = cb,
        .user_data = user_data,
    };

    struct spa_hook core_listener = {0};
    struct pw_core_events core_events = {
        .version = PW_VERSION_CORE_EVENTS,
        .done = on_core_done,
    };
    pw_core_add_listener(core, &core_listener, &core_events, &state);

    struct pw_registry *registry = pw_core_get_registry(core, PW_VERSION_REGISTRY, 0);
    if (!registry) {
        spa_hook_remove(&core_listener);
        api->pw_core_disconnect(core);
        api->pw_context_destroy(ctx);
        api->pw_main_loop_destroy(loop);
        return -1;
    }
    struct spa_hook reg_listener = {0};
    struct pw_registry_events reg_events = {
        .version = PW_VERSION_REGISTRY_EVENTS,
        .global = on_registry_global,
    };
    pw_registry_add_listener(registry, &reg_listener, &reg_events, &state);

    state.sync_seq = pw_core_sync(core, PW_ID_CORE, 0);

    struct spa_source *timer = pw_loop_add_timer(pw_loop, on_list_timeout, &state);
    if (timer) {
        struct timespec timeout = { .tv_sec = 2, .tv_nsec = 0 };
        pw_loop_update_timer(pw_loop, timer, &timeout, NULL, false);
    }

    api->pw_main_loop_run(loop);

    if (timer) {
        pw_loop_destroy_source(pw_loop, timer);
    }
    spa_hook_remove(&reg_listener);
    api->pw_proxy_destroy((struct pw_proxy *)registry);
    spa_hook_remove(&core_listener);
    api->pw_core_disconnect(core);
    api->pw_context_destroy(ctx);
    api->pw_main_loop_destroy(loop);
    return state.sync_done ? 0 : -1;
}

struct rt_pw_stream_handle {
    const struct rt_pw_api *api;
    struct pw_thread_loop *loop;
    struct pw_context *ctx;
    struct pw_core *core;
    struct pw_stream *stream;
    struct spa_hook stream_listener;
    rt_pw_frame_cb frame_cb;
    rt_pw_error_cb error_cb;
    void *user_data;
    uint32_t format_code;
    uint32_t width;
    uint32_t height;
    uint32_t fps;
    int stopped;
    uint8_t *planes;
    size_t planes_len;
};

static uint32_t map_spa_video_format(uint32_t spa_fmt) {
    switch (spa_fmt) {
    case SPA_VIDEO_FORMAT_NV12:
        return RT_PW_FMT_NV12;
    case SPA_VIDEO_FORMAT_I420:
        return RT_PW_FMT_I420;
    case SPA_VIDEO_FORMAT_YUY2:
        return RT_PW_FMT_YUY2;
    case SPA_VIDEO_FORMAT_BGRx:
    case SPA_VIDEO_FORMAT_BGRA:
        return RT_PW_FMT_BGRA;
    case SPA_VIDEO_FORMAT_RGBx:
    case SPA_VIDEO_FORMAT_RGBA:
        return RT_PW_FMT_RGBA;
    default:
        return 0;
    }
}

static void on_stream_param_changed(void *userdata, uint32_t id, const struct spa_pod *param) {
    struct rt_pw_stream_handle *h = (struct rt_pw_stream_handle *)userdata;
    if (!param || id != SPA_PARAM_Format) {
        return;
    }
    uint32_t media_type = 0;
    uint32_t media_subtype = 0;
    if (spa_format_parse(param, &media_type, &media_subtype) < 0) {
        return;
    }
    if (media_type != SPA_MEDIA_TYPE_video) {
        return;
    }
    if (media_subtype == SPA_MEDIA_SUBTYPE_raw) {
        struct spa_video_info_raw raw = {0};
        if (spa_format_video_raw_parse(param, &raw) < 0) {
            return;
        }
        uint32_t code = map_spa_video_format(raw.format);
        if (code == 0) {
            return;
        }
        h->format_code = code;
        h->width = raw.size.width;
        h->height = raw.size.height;
        h->fps = raw.framerate.denom ? (raw.framerate.num / raw.framerate.denom) : 30;
    } else if (media_subtype == SPA_MEDIA_SUBTYPE_mjpg) {
        struct spa_rectangle size = {0};
        struct spa_fraction rate = {0};
        if (spa_pod_parse_object(
                param,
                SPA_TYPE_OBJECT_Format,
                NULL,
                SPA_FORMAT_VIDEO_size,
                SPA_POD_Rectangle(&size),
                SPA_FORMAT_VIDEO_framerate,
                SPA_POD_OPT_Fraction(&rate)) < 0) {
            return;
        }
        h->format_code = RT_PW_FMT_MJPEG;
        h->width = size.width;
        h->height = size.height;
        h->fps = rate.denom ? (rate.num / rate.denom) : 30;
    }
}

static void on_stream_state_changed(
    void *userdata,
    enum pw_stream_state old_state,
    enum pw_stream_state state,
    const char *error) {
    (void)old_state;
    struct rt_pw_stream_handle *h = (struct rt_pw_stream_handle *)userdata;
    if (h->stopped) {
        return;
    }
    if (state == PW_STREAM_STATE_ERROR && h->error_cb) {
        h->error_cb(error ? error : "PipeWire stream error", h->user_data);
    }
}

static const uint8_t *plane_data(const struct spa_buffer *buf, uint32_t index, size_t needed) {
    const struct spa_data *plane = &buf->datas[index];
    if (!plane->data || !plane->chunk || plane->chunk->size < needed ||
        (uint64_t)plane->chunk->offset + needed > plane->maxsize) {
        return NULL;
    }
    return (const uint8_t *)plane->data + plane->chunk->offset;
}

/* libcamera hands over one block per plane when the planes have memory of their own. */
static int join_planes(struct rt_pw_stream_handle *h, const struct spa_buffer *buf) {
    uint32_t count = h->format_code == RT_PW_FMT_NV12 ? 2 : h->format_code == RT_PW_FMT_I420 ? 3 : 0;
    if (count == 0 || buf->n_datas < count || !buf->datas[0].chunk || buf->datas[0].chunk->stride < 0) {
        return 0;
    }
    uint32_t stride = (uint32_t)buf->datas[0].chunk->stride;
    if (stride < h->width) {
        stride = h->width;
    }
    size_t luma = (size_t)stride * h->height;
    size_t chroma = (size_t)(count == 2 ? stride : stride / 2) * (h->height / 2);
    size_t total = luma + chroma * (count - 1);
    if (h->planes_len < total) {
        uint8_t *grown = realloc(h->planes, total);
        if (!grown) {
            return 0;
        }
        h->planes = grown;
        h->planes_len = total;
    }
    size_t at = 0;
    for (uint32_t i = 0; i < count; i++) {
        size_t needed = i == 0 ? luma : chroma;
        const uint8_t *plane = plane_data(buf, i, needed);
        if (!plane) {
            return 0;
        }
        memcpy(h->planes + at, plane, needed);
        at += needed;
    }
    h->frame_cb(h->format_code, h->width, h->height, stride, h->fps, h->planes, total, h->user_data);
    return 1;
}

static void on_stream_process(void *userdata) {
    struct rt_pw_stream_handle *h = (struct rt_pw_stream_handle *)userdata;
    if (h->stopped || h->format_code == 0 || h->width == 0 || h->height == 0) {
        struct pw_buffer *drop = h->api->pw_stream_dequeue_buffer(h->stream);
        if (drop) {
            h->api->pw_stream_queue_buffer(h->stream, drop);
        }
        return;
    }

    struct pw_buffer *latest = NULL;
    struct pw_buffer *next = NULL;
    while ((next = h->api->pw_stream_dequeue_buffer(h->stream)) != NULL) {
        if (latest) {
            h->api->pw_stream_queue_buffer(h->stream, latest);
        }
        latest = next;
    }
    if (!latest) {
        return;
    }

    struct spa_buffer *buf = latest->buffer;
    if (buf && buf->n_datas > 1 && join_planes(h, buf)) {
        h->api->pw_stream_queue_buffer(h->stream, latest);
        return;
    }
    if (buf && buf->n_datas > 0 && buf->datas[0].data && buf->datas[0].chunk) {
        const uint8_t *base = (const uint8_t *)buf->datas[0].data;
        uint32_t offset = buf->datas[0].chunk->offset;
        uint32_t size = buf->datas[0].chunk->size;
        int32_t raw_stride = buf->datas[0].chunk->stride;
        if (raw_stride >= 0 && size > 0 && (uint64_t)offset + (uint64_t)size <= buf->datas[0].maxsize) {
            h->frame_cb(
                h->format_code,
                h->width,
                h->height,
                (uint32_t)raw_stride,
                h->fps,
                base + offset,
                size,
                h->user_data);
        }
    }

    h->api->pw_stream_queue_buffer(h->stream, latest);
}

static const struct spa_pod *raw_format(
    struct spa_pod_builder *b,
    struct spa_rectangle min_size,
    struct spa_rectangle max_size,
    uint32_t min_fps_num,
    uint32_t fps) {
    struct spa_fraction def_fps = SPA_FRACTION(fps, 1);
    struct spa_fraction min_fps = SPA_FRACTION(min_fps_num, 1);
    struct spa_fraction max_fps = SPA_FRACTION(fps > 60 ? fps : 60, 1);
    return (const struct spa_pod *)spa_pod_builder_add_object(
        b,
        SPA_TYPE_OBJECT_Format,
        SPA_PARAM_EnumFormat,
        SPA_FORMAT_mediaType,
        SPA_POD_Id(SPA_MEDIA_TYPE_video),
        SPA_FORMAT_mediaSubtype,
        SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
        SPA_FORMAT_VIDEO_format,
        SPA_POD_CHOICE_ENUM_Id(
            8,
            SPA_VIDEO_FORMAT_NV12,
            SPA_VIDEO_FORMAT_NV12,
            SPA_VIDEO_FORMAT_I420,
            SPA_VIDEO_FORMAT_YUY2,
            SPA_VIDEO_FORMAT_BGRx,
            SPA_VIDEO_FORMAT_BGRA,
            SPA_VIDEO_FORMAT_RGBx,
            SPA_VIDEO_FORMAT_RGBA),
        SPA_FORMAT_VIDEO_size,
        SPA_POD_CHOICE_RANGE_Rectangle(&max_size, &min_size, &max_size),
        SPA_FORMAT_VIDEO_framerate,
        SPA_POD_CHOICE_RANGE_Fraction(&def_fps, &min_fps, &max_fps));
}

static const struct spa_pod *mjpeg_format(
    struct spa_pod_builder *b,
    struct spa_rectangle min_size,
    struct spa_rectangle max_size,
    uint32_t min_fps_num,
    uint32_t fps) {
    struct spa_fraction def_fps = SPA_FRACTION(fps, 1);
    struct spa_fraction min_fps = SPA_FRACTION(min_fps_num, 1);
    struct spa_fraction max_fps = SPA_FRACTION(fps > 60 ? fps : 60, 1);
    return (const struct spa_pod *)spa_pod_builder_add_object(
        b,
        SPA_TYPE_OBJECT_Format,
        SPA_PARAM_EnumFormat,
        SPA_FORMAT_mediaType,
        SPA_POD_Id(SPA_MEDIA_TYPE_video),
        SPA_FORMAT_mediaSubtype,
        SPA_POD_Id(SPA_MEDIA_SUBTYPE_mjpg),
        SPA_FORMAT_VIDEO_size,
        SPA_POD_CHOICE_RANGE_Rectangle(&max_size, &min_size, &max_size),
        SPA_FORMAT_VIDEO_framerate,
        SPA_POD_CHOICE_RANGE_Fraction(&def_fps, &min_fps, &max_fps));
}

struct rt_pw_stream_handle *rt_pw_stream_start(
    int pw_fd,
    const char *target_object,
    uint32_t max_width,
    uint32_t max_height,
    uint32_t sensor_width,
    uint32_t sensor_height,
    uint32_t fps,
    rt_pw_frame_cb frame_cb,
    rt_pw_error_cb error_cb,
    void *user_data) {
    const struct rt_pw_api *api = get_pw_api();
    if (!api || !frame_cb) {
        return NULL;
    }

    struct rt_pw_stream_handle *h = calloc(1, sizeof(*h));
    if (!h) {
        return NULL;
    }
    h->api = api;
    h->frame_cb = frame_cb;
    h->error_cb = error_cb;
    h->user_data = user_data;

    h->loop = api->pw_thread_loop_new("rt-pw-cam", NULL);
    if (!h->loop) {
        free(h);
        return NULL;
    }
    h->ctx = api->pw_context_new(api->pw_thread_loop_get_loop(h->loop), NULL, 0);
    if (!h->ctx) {
        api->pw_thread_loop_destroy(h->loop);
        free(h);
        return NULL;
    }
    h->core = connect_core(api, h->ctx, pw_fd);
    if (!h->core) {
        api->pw_context_destroy(h->ctx);
        api->pw_thread_loop_destroy(h->loop);
        free(h);
        return NULL;
    }

    struct pw_properties *props = (target_object && target_object[0] != '\0')
        ? api->pw_properties_new(
            PW_KEY_MEDIA_TYPE, "Video",
            PW_KEY_MEDIA_CATEGORY, "Capture",
            PW_KEY_MEDIA_ROLE, "Camera",
            PW_KEY_TARGET_OBJECT, target_object,
            // Without these the session manager connects another camera when this one is gone.
            "node.dont-fallback", "true",
            "node.dont-reconnect", "true",
            NULL)
        : api->pw_properties_new(
            PW_KEY_MEDIA_TYPE, "Video",
            PW_KEY_MEDIA_CATEGORY, "Capture",
            PW_KEY_MEDIA_ROLE, "Camera",
            "node.dont-reconnect", "true",
            NULL);
    h->stream = api->pw_stream_new(h->core, "rusty-teams-camera", props);
    if (!h->stream) {
        api->pw_core_disconnect(h->core);
        api->pw_context_destroy(h->ctx);
        api->pw_thread_loop_destroy(h->loop);
        free(h);
        return NULL;
    }

    static const struct pw_stream_events stream_events = {
        .version = PW_VERSION_STREAM_EVENTS,
        .state_changed = on_stream_state_changed,
        .param_changed = on_stream_param_changed,
        .process = on_stream_process,
    };
    api->pw_stream_add_listener(h->stream, &h->stream_listener, &stream_events, h);

    uint8_t pod_buf[4096];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod_buf, sizeof(pod_buf));
    // Prefer exact target size (e.g. 1920x1080 for 1080p, 1280x720 for Auto/720p) at smooth
    // framerate (~fps, allowing 29.97/30) in raw then MJPEG, then 720p+ HD at smooth fps if
    // target was >720p (so a 720p-only USB camera under 1080p still picks 720p MJPEG over
    // 640x480 YUY2), then any <=wanted resolution, and finally oversized sensor modes.
    const struct spa_pod *params[8];
    size_t n_params = 0;
    struct spa_rectangle wanted = SPA_RECTANGLE(max_width, max_height);
    struct spa_rectangle largest = SPA_RECTANGLE(sensor_width, sensor_height);
    struct spa_rectangle hd_min = SPA_RECTANGLE(
        max_width < 1280 ? max_width : 1280,
        max_height < 720 ? max_height : 720);
    struct spa_rectangle floor_min = SPA_RECTANGLE(
        max_width < 320 ? max_width : 320,
        max_height < 180 ? max_height : 180);
    struct spa_rectangle largest_min = SPA_RECTANGLE(
        sensor_width < 320 ? sensor_width : 320,
        sensor_height < 180 ? sensor_height : 180);
    uint32_t target_fps = fps > 0 ? fps : 1;
    uint32_t smooth_min_fps = target_fps > 1 ? target_fps - 1 : 1;
    params[n_params++] = raw_format(&b, wanted, wanted, smooth_min_fps, target_fps);
    params[n_params++] = mjpeg_format(&b, wanted, wanted, smooth_min_fps, target_fps);
    if (wanted.width > hd_min.width || wanted.height > hd_min.height) {
        params[n_params++] = raw_format(&b, hd_min, wanted, smooth_min_fps, target_fps);
        params[n_params++] = mjpeg_format(&b, hd_min, wanted, smooth_min_fps, target_fps);
    }
    params[n_params++] = raw_format(&b, floor_min, wanted, 1, target_fps);
    params[n_params++] = mjpeg_format(&b, floor_min, wanted, 1, target_fps);
    params[n_params++] = raw_format(&b, largest_min, largest, 1, target_fps);
    params[n_params++] = mjpeg_format(&b, largest_min, largest, 1, target_fps);

    if (api->pw_stream_connect(
            h->stream,
            PW_DIRECTION_INPUT,
            PW_ID_ANY,
            (enum pw_stream_flags)(PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS),
            params,
            (uint32_t)n_params) < 0) {
        spa_hook_remove(&h->stream_listener);
        api->pw_stream_destroy(h->stream);
        api->pw_core_disconnect(h->core);
        api->pw_context_destroy(h->ctx);
        api->pw_thread_loop_destroy(h->loop);
        free(h);
        return NULL;
    }

    if (api->pw_thread_loop_start(h->loop) < 0) {
        api->pw_stream_disconnect(h->stream);
        spa_hook_remove(&h->stream_listener);
        api->pw_stream_destroy(h->stream);
        api->pw_core_disconnect(h->core);
        api->pw_context_destroy(h->ctx);
        api->pw_thread_loop_destroy(h->loop);
        free(h);
        return NULL;
    }

    return h;
}

void rt_pw_stream_stop(struct rt_pw_stream_handle *h) {
    if (!h) {
        return;
    }
    const struct rt_pw_api *api = h->api;
    api->pw_thread_loop_lock(h->loop);
    h->stopped = 1;
    api->pw_stream_disconnect(h->stream);
    api->pw_thread_loop_unlock(h->loop);

    api->pw_thread_loop_stop(h->loop);
    spa_hook_remove(&h->stream_listener);
    api->pw_stream_destroy(h->stream);
    api->pw_core_disconnect(h->core);
    api->pw_context_destroy(h->ctx);
    api->pw_thread_loop_destroy(h->loop);
    free(h->planes);
    free(h);
}
