#include <libavfilter/avfilter.h>
#include <libavfilter/buffersink.h>
#include <libavfilter/buffersrc.h>
#include <libavutil/opt.h>
#include <math.h>
#include <stdio.h>

typedef struct {
    AVFilterGraph *graph;
    AVFilterContext *source, *sink;
    AVFrame *frame;
    int rate, channels;
    int64_t cursor;
} Tempo;

void vp_tempo_free(Tempo *tempo) {
    if (!tempo)
        return;
    av_frame_free(&tempo->frame);
    avfilter_graph_free(&tempo->graph);
    av_free(tempo);
}

int vp_tempo_open(Tempo **out, int rate, double speed, int channels) {
    if (channels != 2 && channels != 6 && channels != 8) return AVERROR(EINVAL);
    Tempo *t = av_mallocz(sizeof(*t));
    if (!t)
        return AVERROR(ENOMEM);
    t->rate = rate;
    t->channels = channels;
    t->frame = av_frame_alloc();
    t->graph = avfilter_graph_alloc();
    int ret = AVERROR(ENOMEM);
    if (!t->graph || !t->frame)
        goto fail;
    t->graph->nb_threads = 1;
    const AVFilter *src = avfilter_get_by_name("abuffer");
    const AVFilter *dst = avfilter_get_by_name("abuffersink");
    const AVFilter *filter = avfilter_get_by_name("atempo");
    ret = AVERROR_FILTER_NOT_FOUND;
    if (!src || !dst || !filter)
        goto fail;
    char args[128];
    snprintf(args, sizeof(args), "time_base=1/%d:sample_rate=%d:sample_fmt=flt:channel_layout=%dc", rate, rate, channels);
    ret = avfilter_graph_create_filter(&t->source, src, "input", args, NULL, t->graph);
    if (ret < 0)
        goto fail;
    AVFilterContext *prev = t->source;
    // Keep each stage within the overlap-add range, avoiding sample skipping.
    int stages = speed < 0.5 || speed > 2.0 ? 2 : 1;
    for (int i = 0; i < stages; i++) {
        AVFilterContext *next = avfilter_graph_alloc_filter(t->graph, filter, i ? "second" : "first");
        ret = AVERROR(ENOMEM);
        if (!next)
            goto fail;
        ret = av_opt_set_double(next, "tempo", stages == 1 ? speed : sqrt(speed), AV_OPT_SEARCH_CHILDREN);
        if (ret < 0 || (ret = avfilter_init_str(next, NULL)) < 0 ||
            (ret = avfilter_link(prev, 0, next, 0)) < 0)
            goto fail;
        prev = next;
    }
    ret = avfilter_graph_create_filter(&t->sink, dst, "output", NULL, NULL, t->graph);
    if (ret < 0 || (ret = avfilter_link(prev, 0, t->sink, 0)) < 0 ||
        (ret = avfilter_graph_config(t->graph, NULL)) < 0)
        goto fail;
    *out = t;
    return 0;
fail:
    vp_tempo_free(t);
    return ret;
}

int vp_tempo_push(Tempo *t, const float *samples, int frames) {
    if (!frames)
        return av_buffersrc_add_frame(t->source, NULL);
    AVFrame *f = t->frame;
    av_frame_unref(f);
    f->format = AV_SAMPLE_FMT_FLT;
    f->sample_rate = t->rate;
    av_channel_layout_default(&f->ch_layout, t->channels);
    f->nb_samples = frames;
    f->pts = t->cursor;
    int ret = av_frame_get_buffer(f, 0);
    if (ret < 0)
        return ret;
    memcpy(f->data[0], samples, (size_t)frames * t->channels * sizeof(float));
    t->cursor += frames;
    return av_buffersrc_add_frame(t->source, f);
}

int vp_tempo_pull(Tempo *t, const float **samples) {
    AVFrame *f = t->frame;
    av_frame_unref(f);
    int ret = av_buffersink_get_frame(t->sink, f);
    if (ret == AVERROR(EAGAIN) || ret == AVERROR_EOF)
        return 0;
    if (ret < 0)
        return ret;
    if (f->format != AV_SAMPLE_FMT_FLT || f->ch_layout.nb_channels != t->channels)
        return AVERROR(EINVAL);
    *samples = (const float *)f->data[0];
    return f->nb_samples;
}

#ifdef __linux__
typedef void (*vp_alsa_error_handler_t)(
    const char *file, int line, const char *function, int err, const char *fmt, ...);
extern int snd_lib_error_set_handler(vp_alsa_error_handler_t handler);

static void vp_alsa_quiet_handler(
    const char *file, int line, const char *function, int err, const char *fmt, ...) {
    (void)file;
    (void)line;
    (void)function;
    (void)err;
    (void)fmt;
}

void vp_silence_alsa_errors(void) {
    snd_lib_error_set_handler(vp_alsa_quiet_handler);
}
#endif
