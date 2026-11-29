#define _GNU_SOURCE
#include <pipewire/pipewire.h>
#include <spa/buffer/meta.h>
#include <spa/param/video/format-utils.h>
#include <spa/pod/builder.h>
#include <errno.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#include <unistd.h>

typedef struct {
    pthread_mutex_t mu;
    pthread_cond_t cv;
    struct pw_thread_loop *loop;
    struct pw_context *ctx;
    struct pw_core *core;
    struct pw_stream *stream;
    struct spa_hook stream_listener;
    struct spa_video_info_raw fmt;
    int has_fmt;

    uint8_t *bgra;
    size_t bgra_cap;
    uint32_t width;
    uint32_t height;
    uint64_t frame_seq;
    int closed;

    int32_t cursor_x;
    int32_t cursor_y;
    int cursor_valid;
} AdPwStream;

static pthread_once_t pw_init_once = PTHREAD_ONCE_INIT;
static void do_pw_init(void) {
    pw_init(NULL, NULL);
}

static void on_state_changed(
    void *userdata,
    enum pw_stream_state old,
    enum pw_stream_state state,
    const char *error
) {
    (void)old;
    (void)error;
    AdPwStream *s = (AdPwStream *)userdata;
    if (state == PW_STREAM_STATE_ERROR || state == PW_STREAM_STATE_UNCONNECTED) {
        pthread_mutex_lock(&s->mu);
        if (state == PW_STREAM_STATE_ERROR) {
            s->closed = 1;
        }
        pthread_cond_broadcast(&s->cv);
        pthread_mutex_unlock(&s->mu);
    }
}

static void on_param_changed(void *userdata, uint32_t id, const struct spa_pod *param) {
    AdPwStream *s = (AdPwStream *)userdata;
    if (!param || id != SPA_PARAM_Format) return;

    struct spa_video_info_raw fmt;
    memset(&fmt, 0, sizeof(fmt));
    if (spa_format_video_raw_parse(param, &fmt) < 0) return;
    if (fmt.size.width == 0 || fmt.size.height == 0) return;

    pthread_mutex_lock(&s->mu);
    s->fmt = fmt;
    s->has_fmt = 1;
    pthread_mutex_unlock(&s->mu);

    uint8_t buf[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buf, sizeof(buf));
    const struct spa_pod *params[2];
    int n_params = 0;

    uint32_t data_types = (1u << SPA_DATA_MemFd) | (1u << SPA_DATA_MemPtr) | (1u << SPA_DATA_DmaBuf);
    params[n_params++] = (const struct spa_pod *)spa_pod_builder_add_object(
        &b,
        SPA_TYPE_OBJECT_ParamBuffers, SPA_PARAM_Buffers,
        SPA_PARAM_BUFFERS_dataType, SPA_POD_CHOICE_FLAGS_Int(data_types)
    );
    params[n_params++] = (const struct spa_pod *)spa_pod_builder_add_object(
        &b,
        SPA_TYPE_OBJECT_ParamMeta, SPA_PARAM_Meta,
        SPA_PARAM_META_type, SPA_POD_Id(SPA_META_Cursor),
        SPA_PARAM_META_size, SPA_POD_Int((int32_t)(sizeof(struct spa_meta_cursor) + 64 * 64 * 4))
    );
    pw_stream_update_params(s->stream, params, (uint32_t)n_params);
}

static void on_process(void *userdata) {
    AdPwStream *s = (AdPwStream *)userdata;
    struct pw_buffer *b = NULL;
    struct pw_buffer *latest = NULL;

    while ((b = pw_stream_dequeue_buffer(s->stream)) != NULL) {
        if (latest) {
            pw_stream_queue_buffer(s->stream, latest);
        }
        latest = b;
    }
    if (!latest) return;

    struct spa_buffer *sb = latest->buffer;
    if (!sb || sb->n_datas == 0) {
        pw_stream_queue_buffer(s->stream, latest);
        return;
    }

    struct spa_meta_cursor *mc = (struct spa_meta_cursor *)spa_buffer_find_meta_data(
        sb, SPA_META_Cursor, sizeof(*mc)
    );
    int c_valid = 0;
    int32_t c_x = 0, c_y = 0;
    if (mc && spa_meta_cursor_is_valid(mc)) {
        c_valid = 1;
        c_x = mc->position.x;
        c_y = mc->position.y;
    }

    struct spa_data *d = &sb->datas[0];
    uint8_t *mapped = NULL;
    size_t mapped_len = 0;
    const uint8_t *src = NULL;

    if (d->data) {
        src = (const uint8_t *)d->data;
    } else if ((d->type == SPA_DATA_MemFd || d->type == SPA_DATA_DmaBuf) && d->fd >= 0 && d->maxsize > 0) {
        mapped_len = (size_t)d->maxsize;
        mapped = (uint8_t *)mmap(NULL, mapped_len, PROT_READ, MAP_SHARED, d->fd, (off_t)d->mapoffset);
        if (mapped != MAP_FAILED) {
            src = mapped;
        } else {
            mapped = NULL;
        }
    }

    if (src && d->chunk && d->chunk->size > 0) {
        pthread_mutex_lock(&s->mu);
        if (s->has_fmt && s->fmt.size.width > 0 && s->fmt.size.height > 0) {
            uint32_t w = s->fmt.size.width;
            uint32_t h = s->fmt.size.height;
            uint32_t src_stride = d->chunk->stride > 0 ? (uint32_t)d->chunk->stride : (w * 4);
            uint32_t off = d->chunk->offset;
            size_t need = (size_t)w * (size_t)h * 4;
            int swap_rb = (s->fmt.format == SPA_VIDEO_FORMAT_RGBA || s->fmt.format == SPA_VIDEO_FORMAT_RGBx);

            if ((size_t)off + (size_t)src_stride * (size_t)h <= (size_t)d->maxsize || d->data != NULL) {
                if (s->bgra_cap < need) {
                    uint8_t *nb = (uint8_t *)realloc(s->bgra, need);
                    if (nb) {
                        s->bgra = nb;
                        s->bgra_cap = need;
                    }
                }
                if (s->bgra && s->bgra_cap >= need) {
                    const uint8_t *base = src + off;
                    uint32_t dst_stride = w * 4;
                    for (uint32_t row = 0; row < h; row++) {
                        const uint8_t *sr = base + (size_t)row * src_stride;
                        uint8_t *dr = s->bgra + (size_t)row * dst_stride;
                        if (!swap_rb) {
                            memcpy(dr, sr, dst_stride);
                            for (uint32_t col = 0; col < w; col++) {
                                dr[col * 4 + 3] = 255;
                            }
                        } else {
                            for (uint32_t col = 0; col < w; col++) {
                                dr[col * 4 + 0] = sr[col * 4 + 2];
                                dr[col * 4 + 1] = sr[col * 4 + 1];
                                dr[col * 4 + 2] = sr[col * 4 + 0];
                                dr[col * 4 + 3] = 255;
                            }
                        }
                    }
                    s->width = w;
                    s->height = h;
                    s->frame_seq++;
                    s->cursor_valid = c_valid;
                    s->cursor_x = c_x;
                    s->cursor_y = c_y;
                    pthread_cond_broadcast(&s->cv);
                }
            }
        }
        pthread_mutex_unlock(&s->mu);
    }

    if (mapped) {
        munmap(mapped, mapped_len);
    }
    pw_stream_queue_buffer(s->stream, latest);
}

static const struct pw_stream_events stream_events = {
    PW_VERSION_STREAM_EVENTS,
    .state_changed = on_state_changed,
    .param_changed = on_param_changed,
    .process = on_process,
};

AdPwStream *ad_pw_stream_new(int pw_fd, uint32_t node_id) {
    if (pw_fd < 0 || node_id == 0) return NULL;
    pthread_once(&pw_init_once, do_pw_init);

    int dup_fd = dup(pw_fd);
    if (dup_fd < 0) return NULL;

    AdPwStream *s = (AdPwStream *)calloc(1, sizeof(AdPwStream));
    if (!s) {
        close(dup_fd);
        return NULL;
    }
    pthread_mutex_init(&s->mu, NULL);
    pthread_cond_init(&s->cv, NULL);

    s->loop = pw_thread_loop_new("agentdesk-pw", NULL);
    if (!s->loop) goto fail;

    s->ctx = pw_context_new(pw_thread_loop_get_loop(s->loop), NULL, 0);
    if (!s->ctx) goto fail;

    s->core = pw_context_connect_fd(s->ctx, dup_fd, NULL, 0);
    if (!s->core) goto fail;
    dup_fd = -1; /* pw_context_connect_fd tomó ownership */

    struct pw_properties *props = pw_properties_new(
        PW_KEY_MEDIA_TYPE, "Video",
        PW_KEY_MEDIA_CATEGORY, "Capture",
        PW_KEY_MEDIA_ROLE, "Screen",
        NULL
    );
    s->stream = pw_stream_new(s->core, "agentdesk-screencast", props);
    if (!s->stream) goto fail;

    pw_stream_add_listener(s->stream, &s->stream_listener, &stream_events, s);

    uint8_t pod_buf[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(pod_buf, sizeof(pod_buf));
    const struct spa_pod *params[1];
    struct spa_rectangle def_size = SPA_RECTANGLE(1920, 1080);
    struct spa_rectangle min_size = SPA_RECTANGLE(1, 1);
    struct spa_rectangle max_size = SPA_RECTANGLE(8192, 8192);
    struct spa_fraction def_fps = SPA_FRACTION(60, 1);
    struct spa_fraction min_fps = SPA_FRACTION(0, 1);
    struct spa_fraction max_fps = SPA_FRACTION(120, 1);

    params[0] = (const struct spa_pod *)spa_pod_builder_add_object(
        &b,
        SPA_TYPE_OBJECT_Format, SPA_PARAM_EnumFormat,
        SPA_FORMAT_mediaType, SPA_POD_Id(SPA_MEDIA_TYPE_video),
        SPA_FORMAT_mediaSubtype, SPA_POD_Id(SPA_MEDIA_SUBTYPE_raw),
        SPA_FORMAT_VIDEO_format, SPA_POD_CHOICE_ENUM_Id(
            5,
            SPA_VIDEO_FORMAT_BGRx,
            SPA_VIDEO_FORMAT_BGRx,
            SPA_VIDEO_FORMAT_BGRA,
            SPA_VIDEO_FORMAT_RGBx,
            SPA_VIDEO_FORMAT_RGBA
        ),
        SPA_FORMAT_VIDEO_size, SPA_POD_CHOICE_RANGE_Rectangle(&def_size, &min_size, &max_size),
        SPA_FORMAT_VIDEO_framerate, SPA_POD_CHOICE_RANGE_Fraction(&def_fps, &min_fps, &max_fps)
    );

    if (pw_stream_connect(
            s->stream,
            PW_DIRECTION_INPUT,
            node_id,
            (enum pw_stream_flags)(PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS),
            params,
            1) < 0) {
        goto fail;
    }

    if (pw_thread_loop_start(s->loop) < 0) {
        goto fail;
    }
    return s;

fail:
    if (dup_fd >= 0) close(dup_fd);
    if (s->stream) pw_stream_destroy(s->stream);
    if (s->core) pw_core_disconnect(s->core);
    if (s->ctx) pw_context_destroy(s->ctx);
    if (s->loop) pw_thread_loop_destroy(s->loop);
    pthread_cond_destroy(&s->cv);
    pthread_mutex_destroy(&s->mu);
    free(s->bgra);
    free(s);
    return NULL;
}

/*
 * Returns:
 *   1 = frame copied into out_buf
 *   2 = out_cap too small (*out_w, *out_h set)
 *   0 = timeout without new frame
 *  -1 = stream closed / error
 */
int ad_pw_stream_wait_frame(
    AdPwStream *s,
    uint32_t timeout_ms,
    uint64_t last_seq,
    uint8_t *out_buf,
    size_t out_cap,
    uint32_t *out_w,
    uint32_t *out_h,
    uint64_t *out_seq
) {
    if (!s) return -1;
    pthread_mutex_lock(&s->mu);

    if (!s->closed && s->frame_seq == last_seq && timeout_ms > 0) {
        struct timespec ts;
        clock_gettime(CLOCK_REALTIME, &ts);
        uint64_t nsec = (uint64_t)ts.tv_nsec + (uint64_t)timeout_ms * 1000000ULL;
        ts.tv_sec += (time_t)(nsec / 1000000000ULL);
        ts.tv_nsec = (long)(nsec % 1000000000ULL);
        while (!s->closed && s->frame_seq == last_seq) {
            int rc = pthread_cond_timedwait(&s->cv, &s->mu, &ts);
            if (rc == ETIMEDOUT) break;
        }
    }

    if (s->closed && s->frame_seq == last_seq) {
        pthread_mutex_unlock(&s->mu);
        return -1;
    }
    if (s->frame_seq == last_seq || !s->bgra || s->width == 0 || s->height == 0) {
        pthread_mutex_unlock(&s->mu);
        return 0;
    }

    size_t need = (size_t)s->width * (size_t)s->height * 4;
    *out_w = s->width;
    *out_h = s->height;
    if (out_cap < need || !out_buf) {
        pthread_mutex_unlock(&s->mu);
        return 2;
    }

    memcpy(out_buf, s->bgra, need);
    *out_seq = s->frame_seq;
    pthread_mutex_unlock(&s->mu);
    return 1;
}

int ad_pw_stream_cursor(AdPwStream *s, int32_t *out_x, int32_t *out_y) {
    if (!s) return 0;
    pthread_mutex_lock(&s->mu);
    int v = s->cursor_valid;
    if (v) {
        *out_x = s->cursor_x;
        *out_y = s->cursor_y;
    }
    pthread_mutex_unlock(&s->mu);
    return v;
}

void ad_pw_stream_dims(AdPwStream *s, uint32_t *out_w, uint32_t *out_h) {
    if (!s) {
        *out_w = 0;
        *out_h = 0;
        return;
    }
    pthread_mutex_lock(&s->mu);
    *out_w = s->width;
    *out_h = s->height;
    pthread_mutex_unlock(&s->mu);
}

void ad_pw_stream_free(AdPwStream *s) {
    if (!s) return;
    if (s->loop) {
        pw_thread_loop_stop(s->loop);
        pw_thread_loop_lock(s->loop);
        if (s->stream) {
            pw_stream_destroy(s->stream);
            s->stream = NULL;
        }
        if (s->core) {
            pw_core_disconnect(s->core);
            s->core = NULL;
        }
        if (s->ctx) {
            pw_context_destroy(s->ctx);
            s->ctx = NULL;
        }
        pw_thread_loop_unlock(s->loop);
        pw_thread_loop_destroy(s->loop);
        s->loop = NULL;
    }
    pthread_cond_destroy(&s->cv);
    pthread_mutex_destroy(&s->mu);
    free(s->bgra);
    free(s);
}
