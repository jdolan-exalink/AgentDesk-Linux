#include <libavcodec/avcodec.h>
#include <libavutil/avutil.h>
#include <libavutil/opt.h>
#include <libavutil/imgutils.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    AVCodecContext *ctx;
    AVFrame *frame;
    AVPacket *pkt;
} AdH264Dec;

typedef struct {
    AVCodecContext *ctx;
    AVFrame *frame;
    AVPacket *pkt;
    int width;
    int height;
    int is_nv12;
    int64_t pts;
} AdH264Enc;

AdH264Dec *ad_h264_dec_new(void) {
    av_log_set_level(AV_LOG_FATAL);
    const AVCodec *codec = avcodec_find_decoder(AV_CODEC_ID_H264);
    if (!codec) return NULL;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) return NULL;

    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
    ctx->flags2 |= AV_CODEC_FLAG2_FAST;
    ctx->thread_count = 4;
    ctx->thread_type = FF_THREAD_SLICE;

    if (avcodec_open2(ctx, codec, NULL) < 0) {
        avcodec_free_context(&ctx);
        return NULL;
    }

    AdH264Dec *d = (AdH264Dec *)calloc(1, sizeof(AdH264Dec));
    if (!d) {
        avcodec_free_context(&ctx);
        return NULL;
    }
    d->ctx = ctx;
    d->frame = av_frame_alloc();
    d->pkt = av_packet_alloc();
    if (!d->frame || !d->pkt) {
        if (d->frame) av_frame_free(&d->frame);
        if (d->pkt) av_packet_free(&d->pkt);
        avcodec_free_context(&d->ctx);
        free(d);
        return NULL;
    }
    return d;
}

/*
 * Returns:
 *   1 if a frame was decoded (out_fmt: 0 = YUV420P, 1 = NV12)
 *   0 if decoder needs more data (EAGAIN)
 *  -1 on error
 */
int ad_h264_dec_decode(
    AdH264Dec *d,
    const uint8_t *data,
    int len,
    const uint8_t **out_y,
    const uint8_t **out_u,
    const uint8_t **out_v,
    int *out_w,
    int *out_h,
    int *out_sy,
    int *out_su,
    int *out_sv,
    int *out_fmt
) {
    if (!d || !data || len <= 0) return -1;
    av_packet_unref(d->pkt);
    d->pkt->data = (uint8_t *)data;
    d->pkt->size = len;

    int ret = avcodec_send_packet(d->ctx, d->pkt);
    if (ret < 0 && ret != AVERROR(EAGAIN)) {
        return -1;
    }

    av_frame_unref(d->frame);
    ret = avcodec_receive_frame(d->ctx, d->frame);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
        return 0;
    }
    if (ret < 0) {
        return -1;
    }

    if (d->frame->format == AV_PIX_FMT_NV12) {
        *out_fmt = 1;
        *out_y = d->frame->data[0];
        *out_u = d->frame->data[1];
        *out_v = NULL;
        *out_sy = d->frame->linesize[0];
        *out_su = d->frame->linesize[1];
        *out_sv = 0;
    } else if (d->frame->format == AV_PIX_FMT_YUV420P || d->frame->format == AV_PIX_FMT_YUVJ420P) {
        *out_fmt = 0;
        *out_y = d->frame->data[0];
        *out_u = d->frame->data[1];
        *out_v = d->frame->data[2];
        *out_sy = d->frame->linesize[0];
        *out_su = d->frame->linesize[1];
        *out_sv = d->frame->linesize[2];
    } else {
        return -1;
    }

    *out_w = d->frame->width;
    *out_h = d->frame->height;
    return 1;
}

void ad_h264_dec_free(AdH264Dec *d) {
    if (!d) return;
    if (d->frame) av_frame_free(&d->frame);
    if (d->pkt) av_packet_free(&d->pkt);
    if (d->ctx) avcodec_free_context(&d->ctx);
    free(d);
}

static int try_open_encoder(
    const char *codec_name,
    int w,
    int h,
    int fps,
    int bitrate_bps,
    int is_nv12,
    int is_hw,
    AVCodecContext **out_ctx
) {
    const AVCodec *codec = avcodec_find_encoder_by_name(codec_name);
    if (!codec) return -1;

    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx) return -1;

    ctx->width = w;
    ctx->height = h;
    ctx->time_base = (AVRational){1, fps > 0 ? fps : 30};
    ctx->framerate = (AVRational){fps > 0 ? fps : 30, 1};
    ctx->pix_fmt = is_nv12 ? AV_PIX_FMT_NV12 : AV_PIX_FMT_YUV420P;
    ctx->bit_rate = bitrate_bps;
    ctx->rc_max_rate = bitrate_bps + bitrate_bps / 4;
    ctx->rc_buffer_size = bitrate_bps;
    ctx->gop_size = (fps > 0 ? fps : 30) * 2;
    ctx->max_b_frames = 0;
    ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;

    if (strcmp(codec_name, "h264_nvenc") == 0) {
        av_opt_set(ctx->priv_data, "preset", "p1", 0);
        av_opt_set(ctx->priv_data, "tune", "ull", 0);
        av_opt_set(ctx->priv_data, "zerolatency", "1", 0);
        av_opt_set(ctx->priv_data, "bf", "0", 0);
        av_opt_set(ctx->priv_data, "forced-idr", "1", 0);
    } else if (strcmp(codec_name, "libx264") == 0) {
        ctx->thread_count = 4;
        ctx->thread_type = FF_THREAD_SLICE;
        av_opt_set(ctx->priv_data, "preset", "ultrafast", 0);
        av_opt_set(ctx->priv_data, "tune", "zerolatency", 0);
        av_opt_set(ctx->priv_data, "profile", "main", 0);
        av_opt_set(ctx->priv_data, "x264-params", "repeat-headers=1:annexb=1:bframes=0", 0);
    } else if (strcmp(codec_name, "libopenh264") == 0) {
        av_opt_set(ctx->priv_data, "profile", "constrained_baseline", 0);
    }
    (void)is_hw;

    if (avcodec_open2(ctx, codec, NULL) < 0) {
        avcodec_free_context(&ctx);
        return -1;
    }
    *out_ctx = ctx;
    return 0;
}

AdH264Enc *ad_h264_enc_new(
    int w,
    int h,
    int fps,
    int bitrate_bps,
    int allow_hw,
    int allow_sw,
    char *name_out,
    int name_cap,
    int *is_hw_out
) {
    av_log_set_level(AV_LOG_FATAL);
    if (w < 2 || h < 2) return NULL;
    w &= ~1;
    h &= ~1;
    if (fps < 1) fps = 30;
    if (bitrate_bps < 100000) bitrate_bps = 100000;

    AVCodecContext *ctx = NULL;
    const char *chosen = NULL;
    int is_nv12 = 0;
    int is_hw = 0;

    if (allow_hw && try_open_encoder("h264_nvenc", w, h, fps, bitrate_bps, 1, 1, &ctx) == 0) {
        chosen = "h264_nvenc";
        is_nv12 = 1;
        is_hw = 1;
    }
    if (!ctx && allow_sw && try_open_encoder("libx264", w, h, fps, bitrate_bps, 0, 0, &ctx) == 0) {
        chosen = "libx264";
        is_nv12 = 0;
        is_hw = 0;
    }
    if (!ctx && allow_sw && try_open_encoder("libopenh264", w, h, fps, bitrate_bps, 0, 0, &ctx) == 0) {
        chosen = "libopenh264";
        is_nv12 = 0;
        is_hw = 0;
    }
    if (!ctx) return NULL;

    AdH264Enc *e = (AdH264Enc *)calloc(1, sizeof(AdH264Enc));
    if (!e) {
        avcodec_free_context(&ctx);
        return NULL;
    }
    e->ctx = ctx;
    e->width = w;
    e->height = h;
    e->is_nv12 = is_nv12;
    e->pts = 0;
    e->frame = av_frame_alloc();
    e->pkt = av_packet_alloc();
    if (!e->frame || !e->pkt) {
        if (e->frame) av_frame_free(&e->frame);
        if (e->pkt) av_packet_free(&e->pkt);
        avcodec_free_context(&e->ctx);
        free(e);
        return NULL;
    }
    e->frame->format = ctx->pix_fmt;
    e->frame->width = w;
    e->frame->height = h;
    if (av_frame_get_buffer(e->frame, 32) < 0) {
        av_frame_free(&e->frame);
        av_packet_free(&e->pkt);
        avcodec_free_context(&e->ctx);
        free(e);
        return NULL;
    }

    if (name_out && name_cap > 0 && chosen) {
        strncpy(name_out, chosen, (size_t)(name_cap - 1));
        name_out[name_cap - 1] = '\0';
    }
    if (is_hw_out) {
        *is_hw_out = is_hw;
    }
    return e;
}

int ad_h264_enc_is_nv12(const AdH264Enc *e) {
    return e ? e->is_nv12 : 0;
}

void ad_h264_enc_set_bitrate(AdH264Enc *e, int bitrate_bps) {
    if (!e || !e->ctx) return;
    if (bitrate_bps < 100000) bitrate_bps = 100000;
    e->ctx->bit_rate = bitrate_bps;
    e->ctx->rc_max_rate = bitrate_bps + bitrate_bps / 4;
    e->ctx->rc_buffer_size = bitrate_bps;
}

int ad_h264_enc_encode(
    AdH264Enc *e,
    const uint8_t *y,
    const uint8_t *u,
    const uint8_t *v,
    int force_kf,
    const uint8_t **out_ptr,
    int *out_len
) {
    if (!e || !e->frame || !y || !u) return -1;
    if (av_frame_make_writable(e->frame) < 0) return -1;

    int w = e->width;
    int h = e->height;
    for (int row = 0; row < h; row++) {
        memcpy(
            e->frame->data[0] + row * e->frame->linesize[0],
            y + row * w,
            (size_t)w
        );
    }
    if (e->is_nv12) {
        for (int row = 0; row < h / 2; row++) {
            memcpy(
                e->frame->data[1] + row * e->frame->linesize[1],
                u + row * w,
                (size_t)w
            );
        }
    } else {
        if (!v) return -1;
        int cw = w / 2;
        for (int row = 0; row < h / 2; row++) {
            memcpy(
                e->frame->data[1] + row * e->frame->linesize[1],
                u + row * cw,
                (size_t)cw
            );
            memcpy(
                e->frame->data[2] + row * e->frame->linesize[2],
                v + row * cw,
                (size_t)cw
            );
        }
    }

    e->frame->pts = e->pts++;
    if (force_kf) {
        e->frame->pict_type = AV_PICTURE_TYPE_I;
#if LIBAVCODEC_VERSION_MAJOR >= 61
        e->frame->flags |= AV_FRAME_FLAG_KEY;
#else
        e->frame->key_frame = 1;
#endif
    } else {
        e->frame->pict_type = AV_PICTURE_TYPE_NONE;
#if LIBAVCODEC_VERSION_MAJOR >= 61
        e->frame->flags &= ~AV_FRAME_FLAG_KEY;
#else
        e->frame->key_frame = 0;
#endif
    }

    int ret = avcodec_send_frame(e->ctx, e->frame);
    if (ret < 0) return -1;

    av_packet_unref(e->pkt);
    ret = avcodec_receive_packet(e->ctx, e->pkt);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF) {
        *out_ptr = NULL;
        *out_len = 0;
        return 0;
    }
    if (ret < 0) return -1;

    *out_ptr = e->pkt->data;
    *out_len = e->pkt->size;
    return 1;
}

void ad_h264_enc_free(AdH264Enc *e) {
    if (!e) return;
    if (e->frame) av_frame_free(&e->frame);
    if (e->pkt) av_packet_free(&e->pkt);
    if (e->ctx) avcodec_free_context(&e->ctx);
    free(e);
}
