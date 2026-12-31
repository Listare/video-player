#include <math.h>
#include <libavutil/time.h>
#include <libavutil/display.h>
#include <errno.h>
#include <limits.h>
#include <stdint.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/dict.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_vulkan.h>
#include <libavutil/imgutils.h>
#include <libavutil/log.h>
#include <libavutil/pixdesc.h>
#include <libswresample/swresample.h>
#include <libswscale/swscale.h>

#ifdef __linux__
#include <libavutil/hwcontext_drm.h>
#endif
#ifdef _WIN32
#ifndef COBJMACROS
#define COBJMACROS
#endif
#include <d3d11.h>
#include <dxgi1_2.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/hwcontext_d3d12va.h>
#endif

#if LIBAVUTIL_VERSION_MAJOR != 61
#error FFmpeg 9 development headers are required
#endif

/* Shim-specific statuses shared with src/ffi.rs. */
enum {
    VP_HARDWARE_UNAVAILABLE = FFERRTAG('V', 'P', 'H', 'W'),
    VP_VAAPI_AV1_UNAVAILABLE = FFERRTAG('V', 'P', 'A', '1'),
    VP_FIRST_FRAME_LIMIT = FFERRTAG('V', 'P', 'F', 'L'),
};

typedef struct ProbePacket {
    AVPacket *packet;
    struct ProbePacket *next;
} ProbePacket;

#include "subtitles.h"

typedef struct {
    Captions captions;
    AVFormatContext *input;
    AVCodecContext *codec[2];
    const AVCodec *video_codec;
    AVPacket *packet;
    ProbePacket *probe_head, *probe_tail, *replay;
    size_t probe_bytes, probe_count;
    int probing;
    uint64_t demux_us, decode_us, cached_bytes;
    unsigned cached_count;
    int cache_error;
    ProbePacket *cache_head, *cache_tail;
    AVFrame *frame;
    AVFrame *readback;
    AVBufferRef *hardware;
    int shared_vulkan;
    struct SwsContext *scaler;
    SwrContext *resampler;
    AVChannelLayout previous_layout;
    int previous_rate, output_rate, output_channels;
    int previous_format;
    int subtitle, requested_audio, stream[2], active, eof, flush;
    int vaapi_requested, hardware_format_unavailable;
    int64_t origin;
    uint64_t video_packet_bytes, audio_packet_bytes;
#ifdef _WIN32
    ID3D11Texture2D *d3d11_shared;
    ID3D11Query *d3d11_event;
    HANDLE d3d11_handle;
    ID3D11Device *d3d11_device;
    UINT d3d11_width, d3d11_height;
    DXGI_FORMAT d3d11_format;
#endif
} Decoder;

typedef struct {
    size_t instance, physical, device, get_proc_addr;
    const char *const *instance_extensions, *const *device_extensions;
    int instance_count, device_count;
    uint32_t graphics, video, graphics_flags, video_flags, video_codecs;
} VulkanConfig;

typedef struct {
    uint64_t image, semaphore, value;
    uint32_t layout, family, width, height;
    uint32_t format;
} VulkanFrame;

typedef struct {
    int width, height, crop_left, crop_top, crop_right, crop_bottom;
    int full_range, matrix;
    int64_t pts, duration;
    int sar_num, sar_den, rotation, primaries, transfer, mirrored;
    struct {
        uint32_t primaries[3][2], white[2], min_luma, max_luma, max_cll, max_fall;
    } hdr;
    int field;
} FrameInfo;

static int codec_supports(const AVCodec *codec, enum AVHWDeviceType type) {
    for (int i = 0;; ++i) {
        const AVCodecHWConfig *config = avcodec_get_hw_config(codec, i);
        if (!config)
            return 0;
        if (config->device_type == type &&
            (config->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX))
            return 1;
    }
}

static const AVCodec *find_hardware_decoder(const AVCodec *codec, enum AVHWDeviceType type) {
    if (type == AV_HWDEVICE_TYPE_NONE)
        return NULL;
    if (codec_supports(codec, type))
        return codec;
    void *state = NULL;
    for (const AVCodec *candidate; (candidate = av_codec_iterate(&state));) {
        if (candidate->id == codec->id && av_codec_is_decoder(candidate) && codec_supports(candidate, type))
            return candidate;
    }
    return NULL;
}

static int supports_software(const AVCodec *codec) {
    // FFmpeg's native AV1 decoder requires hardware acceleration.
    return !(codec->capabilities & AV_CODEC_CAP_HARDWARE) &&
        !(codec->id == AV_CODEC_ID_AV1 && strcmp(codec->name, "av1") == 0);
}

static const AVCodec *find_software_decoder(const AVCodec *codec) {
    if (supports_software(codec))
        return codec;
    void *state = NULL;
    for (const AVCodec *candidate; (candidate = av_codec_iterate(&state));) {
        if (candidate->id == codec->id && av_codec_is_decoder(candidate) && supports_software(candidate))
            return candidate;
    }
    return NULL;
}

static enum AVHWDeviceType device_type(const Decoder *decoder) {
    return decoder->hardware ? ((AVHWDeviceContext *)decoder->hardware->data)->type
                             : AV_HWDEVICE_TYPE_NONE;
}

static int hardware_unavailable(const Decoder *decoder) {
    if (decoder->vaapi_requested && decoder->codec[0]->codec_id == AV_CODEC_ID_AV1)
        return VP_VAAPI_AV1_UNAVAILABLE;
    return VP_HARDWARE_UNAVAILABLE;
}

static int video_decode_error(const Decoder *decoder, int slot, int result) {
    if (slot != 0)
        return result;
    const AVCodecContext *ctx = decoder->codec[0];
    // FFmpeg's native AV1 decoder returns ENOSYS if no hwaccel was initialized.
    if (decoder->hardware_format_unavailable ||
        (decoder->vaapi_requested && result == AVERROR(ENOSYS) &&
            !ctx->hwaccel && ctx->codec_id == AV_CODEC_ID_AV1 &&
            strcmp(ctx->codec->name, "av1") == 0))
        return hardware_unavailable(decoder);
    return result;
}

static enum AVPixelFormat choose_format(AVCodecContext *ctx, const enum AVPixelFormat *formats) {
    Decoder *decoder = ctx->opaque;
    decoder->hardware_format_unavailable = 0;
    for (const enum AVPixelFormat *format = formats; *format != AV_PIX_FMT_NONE; ++format) {
        if (!decoder->shared_vulkan) {
            for (int i = 0;; i++) {
                const AVCodecHWConfig *config = avcodec_get_hw_config(ctx->codec, i);
                if (!config)
                    break;
                if (config->device_type == device_type(decoder) &&
                    (config->methods & AV_CODEC_HW_CONFIG_METHOD_HW_DEVICE_CTX) &&
                    config->pix_fmt == *format)
                    return *format;
            }
        } else if (*format == AV_PIX_FMT_VULKAN) {
            AVBufferRef *ref = NULL;
            if (avcodec_get_hw_frames_parameters(ctx, decoder->hardware, *format, &ref) < 0)
                continue;
            AVHWFramesContext *frames = (void *)ref->data;
            AVVulkanFramesContext *vk = frames->hwctx;
            if (frames->sw_format != AV_PIX_FMT_NV12 && frames->sw_format != AV_PIX_FMT_P010) {
                av_buffer_unref(&ref);
                continue;
            }
            vk->img_flags |= VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT | VK_IMAGE_CREATE_EXTENDED_USAGE_BIT;
            vk->usage |= VK_IMAGE_USAGE_SAMPLED_BIT;
            if (av_hwframe_ctx_init(ref) >= 0 && vk->nb_layers == 1 &&
                (vk->format[0] == VK_FORMAT_G8_B8R8_2PLANE_420_UNORM ||
                 vk->format[0] == VK_FORMAT_G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16)) {
                av_buffer_unref(&ctx->hw_frames_ctx);
                ctx->hw_frames_ctx = ref;
                return *format;
            }
            av_buffer_unref(&ref);
        }
    }
    decoder->hardware_format_unavailable = 1;
    return AV_PIX_FMT_NONE;
}

static int wrap_vulkan(AVBufferRef **out, const VulkanConfig *config) {
    if (!config)
        return AVERROR(ENOSYS);
    AVBufferRef *ref = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_VULKAN);
    if (!ref)
        return AVERROR(ENOMEM);
    AVHWDeviceContext *hw = (void *)ref->data;
    AVVulkanDeviceContext *vk = hw->hwctx;
    vk->inst = (VkInstance)config->instance;
    vk->phys_dev = (VkPhysicalDevice)config->physical;
    vk->act_dev = (VkDevice)config->device;
    vk->get_proc_addr = (PFN_vkGetInstanceProcAddr)config->get_proc_addr;
    vk->enabled_inst_extensions = config->instance_extensions;
    vk->nb_enabled_inst_extensions = config->instance_count;
    vk->enabled_dev_extensions = config->device_extensions;
    vk->nb_enabled_dev_extensions = config->device_count;
    vk->device_features.sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2;
    vk->qf[0] = (AVVulkanDeviceQueueFamily){config->graphics, 1, config->graphics_flags, 0};
    vk->nb_qf = 1;
    if (config->graphics == config->video) {
        vk->qf[0].video_caps = config->video_codecs;
    } else {
        vk->qf[1] = (AVVulkanDeviceQueueFamily){
            config->video, 1, config->video_flags, config->video_codecs
        };
        vk->nb_qf++;
    }
    int result = av_hwdevice_ctx_init(ref);
    if (result < 0) {
        av_buffer_unref(&ref);
        return result;
    }
    *out = ref;
    return 0;
}

static void discard_probe_packet(Decoder *decoder) {
    ProbePacket *node = decoder->probe_head;
    decoder->probe_head = node->next;
    if (!decoder->probe_head)
        decoder->probe_tail = NULL;
    av_packet_free(&node->packet);
    free(node);
}

static void clear_probe_packets(Decoder *decoder) {
    while (decoder->cache_head) {
        ProbePacket *node = decoder->cache_head;
        decoder->cache_head = node->next;
        av_packet_free(&node->packet);
        free(node);
    }
    decoder->cache_tail = NULL;
    decoder->cached_count = decoder->cached_bytes = decoder->cache_error = 0;
    while (decoder->probe_head)
        discard_probe_packet(decoder);
    decoder->replay = NULL;
    decoder->probing = 0;
    decoder->probe_bytes = decoder->probe_count = 0;
}

#ifdef _WIN32
static void release_d3d11_shared(Decoder *decoder) {
    if (decoder->d3d11_handle) {
        CloseHandle(decoder->d3d11_handle);
        decoder->d3d11_handle = NULL;
    }
    if (decoder->d3d11_event) {
        ID3D11Query_Release(decoder->d3d11_event);
        decoder->d3d11_event = NULL;
    }
    if (decoder->d3d11_shared) {
        ID3D11Texture2D_Release(decoder->d3d11_shared);
        decoder->d3d11_shared = NULL;
    }
    decoder->d3d11_device = NULL;
    decoder->d3d11_width = decoder->d3d11_height = 0;
    decoder->d3d11_format = DXGI_FORMAT_UNKNOWN;
}
#endif

void vp_reset(Decoder *decoder) {
    clear_embedded(&decoder->captions);
#ifdef _WIN32
    release_d3d11_shared(decoder);
#endif
    av_frame_free(&decoder->frame);
    av_frame_free(&decoder->readback);
    av_packet_free(&decoder->packet);
    avcodec_free_context(&decoder->codec[0]);
    avcodec_free_context(&decoder->codec[1]);
    av_buffer_unref(&decoder->hardware);
    sws_freeContext(decoder->scaler);
    decoder->scaler = NULL;
    swr_free(&decoder->resampler);
    av_channel_layout_uninit(&decoder->previous_layout);
    decoder->active = decoder->stream[1] = -1;
    decoder->eof = decoder->flush = decoder->hardware_format_unavailable = 0;
    decoder->probing = 0;
    decoder->replay = decoder->probe_head;
}

void vp_close(Decoder *decoder) {
    if (!decoder)
        return;
    vp_reset(decoder);
    free_captions(&decoder->captions);
    clear_probe_packets(decoder);
    avformat_close_input(&decoder->input);
    free(decoder);
}

void vp_begin_first_frame(Decoder *decoder) {
    decoder->probing = 1;
    decoder->replay = decoder->probe_head;
}

void vp_commit_first_frame(Decoder *decoder) {
    // A previous attempt may have read farther than this one.
    while (decoder->probe_head != decoder->replay)
        discard_probe_packet(decoder);
    decoder->probing = 0;
    decoder->probe_bytes = decoder->probe_count = 0;
}

static int receive_packet(Decoder *decoder, AVPacket *packet) {
    int64_t start = av_gettime_relative();
    int result = av_read_frame(decoder->input, packet);
    decoder->demux_us += av_gettime_relative() - start;
    /* Some demuxers translate a broken HTTP read into an ordinary EOF. */
    const AVIOContext *io = decoder->input->pb;
    if (result == AVERROR_EOF && io && io->error < 0 && io->error != AVERROR_EOF)
        return io->error;
    if (result >= 0 && packet->size > 0) {
        if (packet->stream_index == decoder->stream[0])
            decoder->video_packet_bytes += (uint64_t)packet->size;
        else if (packet->stream_index == decoder->stream[1])
            decoder->audio_packet_bytes += (uint64_t)packet->size;
    }
    return result;
}

typedef struct {
    uint64_t video_packet_bytes, audio_packet_bytes;
    int64_t io_bytes_read;
    uint64_t demux_us, decode_us, cached_bytes;
} InputCounters;

void vp_input_counters(const Decoder *decoder, InputCounters *out) {
    const AVIOContext *io = decoder->input->pb;
    *out = (InputCounters){
        decoder->video_packet_bytes,
        decoder->audio_packet_bytes,
        io ? io->bytes_read : -1, decoder->demux_us, decoder->decode_us, decoder->cached_bytes,
    };
}

// One compressed packet per pump, only after first-frame selection. A smaller
// runtime limit drains existing packets in order. Never discard a partial GOP.
void vp_prefetch(Decoder *d, uint64_t target) {
    if (!target || d->eof || d->probing || d->replay || d->cache_error ||
        d->cached_bytes >= target || d->cached_count >= 4096) return;
    ProbePacket *node = calloc(1,sizeof(*node));
    if (!node) return;
    node->packet = av_packet_alloc();
    if (!node->packet) { free(node); return; }
    int ret = receive_packet(d,node->packet);
    if (ret < 0) {
        d->cache_error = ret;
        av_packet_free(&node->packet);
        free(node);
        return;
    }
    if (d->cache_tail) d->cache_tail->next = node;
    else d->cache_head = node;
    d->cache_tail = node;
    d->cached_count++;
    d->cached_bytes += node->packet->size;
}

static int read_packet(Decoder *decoder) {
    if (decoder->cache_head) {
        ProbePacket *node = decoder->cache_head;
        decoder->cache_head = node->next;
        if (!decoder->cache_head) decoder->cache_tail = NULL;
        decoder->cached_count--;
        decoder->cached_bytes -= node->packet->size;
        av_packet_move_ref(decoder->packet,node->packet);
        av_packet_free(&node->packet);
        free(node);
        return 0;
    }
    if (decoder->cache_error) {
        int error = decoder->cache_error;
        decoder->cache_error = 0;
        return error;
    }
    if (decoder->replay) {
        ProbePacket *node = decoder->replay;
        if (decoder->probing) {
            int result = av_packet_ref(decoder->packet, node->packet);
            if (result < 0)
                return result;
        } else {
            av_packet_move_ref(decoder->packet, node->packet);
        }
        decoder->replay = node->next;
        if (!decoder->probing)
            discard_probe_packet(decoder);
        return 0;
    }
    if (!decoder->probing)
        return receive_packet(decoder, decoder->packet);

    // Bound the retained prefix. Allocate its journal entry before consuming
    // input so an allocation failure cannot lose a packet on a live stream.
    if (decoder->probe_count >= 4096 || decoder->probe_bytes >= 64u * 1024u * 1024u)
        return VP_FIRST_FRAME_LIMIT;
    ProbePacket *node = calloc(1, sizeof(*node));
    if (!node)
        return AVERROR(ENOMEM);
    node->packet = av_packet_alloc();
    if (!node->packet) {
        free(node);
        return AVERROR(ENOMEM);
    }
    int result = receive_packet(decoder, node->packet);
    if (result < 0) {
        av_packet_free(&node->packet);
        free(node);
        return result;
    }
    if (decoder->probe_tail)
        decoder->probe_tail->next = node;
    else
        decoder->probe_head = node;
    decoder->probe_tail = node;
    decoder->probe_count++;
    if (node->packet->size > 0)
        decoder->probe_bytes += (size_t)node->packet->size;
    return av_packet_ref(decoder->packet, node->packet);
}

static int open_codec(Decoder *decoder, int slot, enum AVMediaType type) {
    const AVCodec *codec = decoder->video_codec;
    int result = decoder->stream[0];
    if (slot == 0) {
        if (!codec)
            return AVERROR_DECODER_NOT_FOUND;
        codec = decoder->hardware ? find_hardware_decoder(codec, device_type(decoder))
                                  : find_software_decoder(codec);
    } else {
        result = av_find_best_stream(decoder->input, type, decoder->requested_audio, -1, &codec, 0);
        if (result < 0)
            return result;
        decoder->stream[slot] = result;
    }
    if (!codec)
        return AVERROR_DECODER_NOT_FOUND;
    AVCodecContext *ctx = avcodec_alloc_context3(codec);
    if (!ctx)
        return AVERROR(ENOMEM);
    decoder->codec[slot] = ctx;
    result = avcodec_parameters_to_context(ctx, decoder->input->streams[result]->codecpar);
    if (result < 0)
        return result;
    ctx->pkt_timebase = decoder->input->streams[decoder->stream[slot]]->time_base;
    if (slot == 0 && decoder->hardware) {
        ctx->hw_device_ctx = av_buffer_ref(decoder->hardware);
        if (!ctx->hw_device_ctx)
            return AVERROR(ENOMEM);
        ctx->opaque = decoder;
        ctx->get_format = choose_format;
        ctx->apply_cropping = 0;
        ctx->thread_count = 1;
    }
    result = avcodec_open2(ctx, codec, NULL);
    return result < 0 ? video_decode_error(decoder, slot, result) : result;
}

static void (*log_sink)(int level, const char *message);

static void log_callback(void *context, int level, const char *format, va_list args) {
    if (level >= 0)
        level &= 0xff;
    if (!log_sink || level < AV_LOG_PANIC || level > av_log_get_level())
        return;

    char buffer[1024];
    int prefix = 1;
    va_list copy;
    va_copy(copy, args);
    int length = av_log_format_line2(context, level, format, copy, buffer, sizeof(buffer), &prefix);
    va_end(copy);
    if (length < 0)
        return;
    if ((size_t)length < sizeof(buffer)) {
        log_sink(level, buffer);
        return;
    }

    char *message = length < INT_MAX ? malloc((size_t)length + 1) : NULL;
    if (!message) {
        log_sink(level, buffer);
        return;
    }
    prefix = 1;
    if (av_log_format_line2(context, level, format, args, message, (size_t)length + 1, &prefix) >= 0)
        log_sink(level, message);
    free(message);
}

int vp_init(void (*sink)(int, const char *)) {
    log_sink = sink;
    av_log_set_callback(log_callback);
    if (sink)
        av_log_set_level(AV_LOG_TRACE);
    return avformat_network_init();
}

int vp_external_ass(Decoder *d, char *data, int size) {
#ifdef VP_ASS
    if (ass_ready(&d->captions,d->input)) {
        d->captions.external = ass_read_memory(d->captions.library,data,size,NULL);
        return d->captions.external != NULL;
    }
#else
    (void)d; (void)data; (void)size;
#endif
    return 0;
}

int vp_has_overlay(Decoder *d, int external) {
#ifdef VP_ASS
    if (external) return d->captions.external != NULL;
    if (d->captions.embedded) return 1;
#endif
    return !external && d->captions.codec != NULL;
}

int vp_overlay(Decoder *d, int external, int64_t pts, int w, int h, uint8_t *pixels) {
    return draw_caption(&d->captions,external,pts,w,h,pixels);
}

static int supported_subtitle(enum AVCodecID id) {
    return bitmap_codec(id) || id == AV_CODEC_ID_ASS || id == AV_CODEC_ID_SUBRIP || id == AV_CODEC_ID_WEBVTT ||
           id == AV_CODEC_ID_MOV_TEXT || id == AV_CODEC_ID_TEXT;
}

int vp_manifest(const char *source, const char *const *names, const char *const *values,
                size_t count, int (*cancelled)(void *), void *opaque, uint8_t *dst, int capacity) {
    AVIOContext *io = NULL;
    AVIOInterruptCB interrupt = {cancelled, opaque};
    AVDictionary *options = NULL;
    int result = av_dict_set(&options, "rw_timeout", "3000000", 0);
    for (size_t i = 0; i < count && result >= 0; ++i)
        result = av_dict_set(&options, names[i], values[i], 0);
    if (result >= 0)
        result = avio_open2(&io, source, AVIO_FLAG_READ, &interrupt, &options);
    av_dict_free(&options);
    if (result < 0)
        return result;
    int size = 0;
    while (size < capacity) {
        result = avio_read(io, dst + size, capacity - size);
        if (result <= 0)
            break;
        size += result;
    }
    avio_closep(&io);
    if (size == capacity)
        return AVERROR(EFBIG);
    return result < 0 && result != AVERROR_EOF ? result : size;
}

int vp_probe(Decoder **out, const char *source, const char *const *names,
             const char *const *values, size_t count, int video_index, int audio_index, int subtitle_index,
             int (*cancelled)(void *), void *opaque) {
    Decoder *decoder = calloc(1, sizeof(*decoder));
    if (!decoder)
        return AVERROR(ENOMEM);
    decoder->requested_audio = audio_index;
    decoder->subtitle = subtitle_index;
    decoder->stream[0] = decoder->stream[1] = decoder->active = -1;
    AVDictionary *options = NULL;
    int result = 0;
    for (size_t index = 0; index < count && result >= 0; index++)
        result = av_dict_set(&options, names[index], values[index], 0);
    if (result >= 0 && cancelled) {
        decoder->input = avformat_alloc_context();
        if (!decoder->input)
            result = AVERROR(ENOMEM);
        else
            decoder->input->interrupt_callback = (AVIOInterruptCB){cancelled, opaque};
    }
    if (result >= 0)
        result = avformat_open_input(&decoder->input, source, NULL, &options);
    av_dict_free(&options);
    if (result >= 0)
        result = avformat_find_stream_info(decoder->input, NULL);
    if (result >= 0 && subtitle_index >= 0) {
        if ((unsigned)subtitle_index >= decoder->input->nb_streams)
            result = AVERROR_STREAM_NOT_FOUND;
        else {
            enum AVCodecID id = decoder->input->streams[subtitle_index]->codecpar->codec_id;
            if (!supported_subtitle(id))
                result = AVERROR(ENOSYS);
        }
        if (result < 0) {
            vp_close(decoder);
            return result;
        }
    }
    if (result >= 0 && audio_index >= 0 &&
        ((unsigned)audio_index >= decoder->input->nb_streams ||
         decoder->input->streams[audio_index]->codecpar->codec_type != AVMEDIA_TYPE_AUDIO))
        result = AVERROR_STREAM_NOT_FOUND;
    if (result >= 0) {
        result = av_find_best_stream(decoder->input, AVMEDIA_TYPE_VIDEO, video_index, -1, &decoder->video_codec, 0);
        if (result == AVERROR_DECODER_NOT_FOUND)
            result = av_find_best_stream(decoder->input, AVMEDIA_TYPE_VIDEO, video_index, -1, NULL, 0);
    }
    int audio_only = result == AVERROR_STREAM_NOT_FOUND && video_index < 0 && decoder->input &&
        av_find_best_stream(decoder->input, AVMEDIA_TYPE_AUDIO, audio_index, -1, NULL, 0) >= 0;
    if (result < 0 && !audio_only) {
        vp_close(decoder);
        return result;
    }
    decoder->stream[0] = audio_only ? -1 : result;
    if (decoder->input->start_time != AV_NOPTS_VALUE)
        decoder->origin = decoder->input->start_time;
    *out = decoder;
    return 0;
}

typedef struct {
    const char *codec, *profile;
    int width, height;
    unsigned int methods;
    int index, sar_num, sar_den, rotation, mirrored, fps_num, fps_den;
    int64_t bit_rate;
    const char *title, *primaries, *transfer, *matrix, *range;
    unsigned int tracks, chapters;
} MediaInfo;

static const char *tag(const AVDictionary *dict, const char *key) {
    const AVDictionaryEntry *entry = av_dict_get(dict, key, NULL, 0);
    return entry ? entry->value : NULL;
}

#include <libavutil/mastering_display_metadata.h>
static const void *color_data(const AVStream *stream, const AVFrame *frame,
    enum AVFrameSideDataType ft, enum AVPacketSideDataType pt, size_t size) {
    const AVFrameSideData *f = av_frame_get_side_data(frame, ft);
    if (f && f->size >= size) return f->data;
    const AVCodecParameters *par = stream->codecpar;
    const AVPacketSideData *p = av_packet_side_data_get(par->coded_side_data, par->nb_coded_side_data, pt);
    return p && p->size >= size ? p->data : NULL;
}

static uint32_t scaled(AVRational q, int scale) {
    return q.den > 0 ? av_clip64(av_rescale(q.num, scale, q.den), 0, UINT32_MAX) : 0;
}

static void mastering(const AVStream *s, const AVFrame *f, FrameInfo *info) {
    const AVMasteringDisplayMetadata *m = color_data(s,f,AV_FRAME_DATA_MASTERING_DISPLAY_METADATA,
        AV_PKT_DATA_MASTERING_DISPLAY_METADATA,sizeof(*m));
    if (m && m->has_primaries) {
        for (int j=0; j<2; j++) {
            for (int i=0; i<3; i++)
                info->hdr.primaries[i][j] = scaled(m->display_primaries[i][j],50000);
            info->hdr.white[j] = scaled(m->white_point[j],50000);
        }
    }
    if (m && m->has_luminance) {
        info->hdr.min_luma = scaled(m->min_luminance,10000);
        info->hdr.max_luma = scaled(m->max_luminance,10000);
    }
    const AVContentLightMetadata *l = color_data(s,f,AV_FRAME_DATA_CONTENT_LIGHT_LEVEL,
        AV_PKT_DATA_CONTENT_LIGHT_LEVEL,sizeof(*l));
    if (l) {
        info->hdr.max_cll = l->MaxCLL;
        info->hdr.max_fall = l->MaxFALL;
    }
}

static int rotation(const AVStream *stream, const AVFrame *frame, int *mirrored) {
    const AVFrameSideData *side = frame ? av_frame_get_side_data(frame, AV_FRAME_DATA_DISPLAYMATRIX) : NULL;
    const AVCodecParameters *par = stream->codecpar;
    const AVPacketSideData *packet = av_packet_side_data_get(par->coded_side_data,
        par->nb_coded_side_data, AV_PKT_DATA_DISPLAYMATRIX);
    const uint8_t *data = NULL;
    if (side && side->size >= 9 * sizeof(int32_t))
        data = side->data;
    else if (packet && packet->size >= 9 * sizeof(int32_t))
        data = packet->data;
    if (!data)
        return 0;
    int32_t m[9];
    memcpy(m, data, sizeof(m));
    *mirrored = (double)m[0]*m[4] < (double)m[1]*m[3];
    if (*mirrored) {
        if (m[0] == INT32_MIN || m[3] == INT32_MIN || m[6] == INT32_MIN) return 0;
        av_display_matrix_flip(m, 1, 0);
    }
    double degrees = -av_display_rotation_get(m);
    if (!isfinite(degrees))
        return 0;
    int turns = (int)round(degrees / 90);
    return fabs(degrees - turns * 90) < 1 ? (turns + 4) % 4 * 90 : 0;
}

typedef struct {
    const char *kind, *codec, *title, *language;
    int channels, sample_rate, preferred, selectable;
} TrackInfo;

void vp_track(const Decoder *decoder, unsigned int index, TrackInfo *out) {
    if (index >= decoder->input->nb_streams)
        return;
    const AVStream *stream = decoder->input->streams[index];
    const AVCodecParameters *p = stream->codecpar;
    *out = (TrackInfo){av_get_media_type_string(p->codec_type), avcodec_get_name(p->codec_id),
        tag(stream->metadata, "title"), tag(stream->metadata, "language"),
        p->ch_layout.nb_channels, p->sample_rate, !!(stream->disposition & AV_DISPOSITION_DEFAULT),
        p->codec_type == AVMEDIA_TYPE_AUDIO ||
        (p->codec_type == AVMEDIA_TYPE_VIDEO && !(stream->disposition & AV_DISPOSITION_ATTACHED_PIC)) ||
        (p->codec_type == AVMEDIA_TYPE_SUBTITLE && supported_subtitle(p->codec_id))};
}

const char *vp_chapter(const Decoder *decoder, unsigned int index, int64_t *start, int64_t *end) {
    if (index >= decoder->input->nb_chapters)
        return NULL;
    const AVChapter *chapter = decoder->input->chapters[index];
    *start = av_sat_sub64(av_rescale_q(chapter->start, chapter->time_base, AV_TIME_BASE_Q), decoder->origin);
    *end = av_sat_sub64(av_rescale_q(chapter->end, chapter->time_base, AV_TIME_BASE_Q), decoder->origin);
    return tag(chapter->metadata, "title");
}

void vp_media_info(const Decoder *decoder, MediaInfo *out) {
    if (decoder->stream[0] < 0) {
        *out = (MediaInfo){0};
        out->index = -1;
        out->methods = 1;
        out->title = tag(decoder->input->metadata, "title");
        out->tracks = decoder->input->nb_streams;
        out->chapters = decoder->input->nb_chapters;
        return;
    }
    const AVCodecParameters *video = decoder->input->streams[decoder->stream[0]]->codecpar;
    const AVCodec *codec = decoder->video_codec;
    AVStream *stream = decoder->input->streams[decoder->stream[0]];
    AVRational sar = av_guess_sample_aspect_ratio(decoder->input, stream, NULL);
    AVRational fps = av_guess_frame_rate(decoder->input, stream, NULL);
    int mirror = 0;
    int angle = rotation(stream, NULL, &mirror);
    *out = (MediaInfo){
        avcodec_get_name(video->codec_id),
        avcodec_profile_name(video->codec_id, video->profile),
        video->width, video->height,
        codec && find_software_decoder(codec),
        stream->index, sar.num, sar.den, angle, mirror, fps.num, fps.den,
        video->bit_rate, tag(decoder->input->metadata, "title"),
        av_color_primaries_name(video->color_primaries), av_color_transfer_name(video->color_trc),
        av_color_space_name(video->color_space), av_color_range_name(video->color_range),
        decoder->input->nb_streams, decoder->input->nb_chapters,
    };
    if (!codec)
        return;
    enum AVHWDeviceType type = AV_HWDEVICE_TYPE_NONE;
    while ((type = av_hwdevice_iterate_types(type)) != AV_HWDEVICE_TYPE_NONE) {
        if (type < 32 && find_hardware_decoder(codec, type))
            out->methods |= 1u << type;
    }
}

int vp_device_create(AVBufferRef **out, int type, const char *name,
                     const VulkanConfig *vk, uintptr_t d3d12) {
    (void)d3d12;
    if (vk)
        return wrap_vulkan(out, vk);
#ifdef _WIN32
    if (d3d12) {
        AVBufferRef *ref = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D12VA);
        if (!ref)
            return VP_HARDWARE_UNAVAILABLE;
        AVHWDeviceContext *hw = (void *)ref->data;
        AVD3D12VADeviceContext *dx = hw->hwctx;
        dx->device = (ID3D12Device *)d3d12;
        ID3D12Device_AddRef(dx->device);
        int result = av_hwdevice_ctx_init(ref);
        if (result < 0)
            av_buffer_unref(&ref);
        *out = ref;
        return result;
    }
#endif
    return av_hwdevice_ctx_create(out, type, name, NULL, 0);
}

int vp_device_type(const AVBufferRef *device) {
    return ((const AVHWDeviceContext *)device->data)->type;
}

AVBufferRef *vp_device_ref(const AVBufferRef *device) {
    return av_buffer_ref(device);
}

void vp_device_free(AVBufferRef **device) {
    av_buffer_unref(device);
}

int vp_start(Decoder *decoder, int audio, AVBufferRef *device, int shared_vulkan) {
    if (decoder->codec[0] || decoder->codec[1] || decoder->hardware ||
        (decoder->stream[0] < 0 && (!audio || device)))
        return AVERROR(EINVAL);
    if (device && !(decoder->hardware = av_buffer_ref(device)))
        return AVERROR(ENOMEM);
    decoder->shared_vulkan = shared_vulkan;
    decoder->vaapi_requested = device_type(decoder) == AV_HWDEVICE_TYPE_VAAPI;
    int result = decoder->stream[0] < 0 ? 0 : open_codec(decoder, 0, AVMEDIA_TYPE_VIDEO);
    if (result < 0)
        return result;
    if (audio) {
        result = open_codec(decoder, 1, AVMEDIA_TYPE_AUDIO);
        if (result < 0 && (result != AVERROR_STREAM_NOT_FOUND || decoder->stream[0] < 0 || decoder->requested_audio >= 0))
            return result;
    }
    decoder->packet = av_packet_alloc();
    decoder->frame = av_frame_alloc();
    decoder->readback = av_frame_alloc();
    if (!decoder->packet || !decoder->frame || !decoder->readback)
        return AVERROR(ENOMEM);
    return 0;
}

int vp_has_audio(const Decoder *decoder) {
    return decoder->codec[1] != NULL;
}

/* Duration and seek positions are in microseconds relative to the playback origin. */
int64_t vp_duration(const Decoder *decoder) {
    return decoder->input->duration;
}

int vp_seek(Decoder *decoder, int64_t position) {
    if (!decoder->packet)
        return AVERROR(EINVAL);
    int stream = decoder->stream[0] < 0 ? decoder->stream[1] : decoder->stream[0];
    // Reconstruct captions spanning the target, including bitmap composition state.
    if (decoder->subtitle >= 0)
        position = position > 10000000 ? position - 10000000 : 0;
    int64_t timestamp = av_rescale_q(av_sat_add64(decoder->origin, position),
        AV_TIME_BASE_Q, decoder->input->streams[stream]->time_base);
    int result = av_seek_frame(decoder->input, stream, timestamp, AVSEEK_FLAG_BACKWARD);
    if (result < 0)
        return result;
    clear_embedded(&decoder->captions);
    clear_probe_packets(decoder);
    av_packet_unref(decoder->packet);
    av_frame_unref(decoder->frame);
    av_frame_unref(decoder->readback);
    for (int slot = 0; slot < 2; slot++) {
        if (decoder->codec[slot])
            avcodec_flush_buffers(decoder->codec[slot]);
    }
    swr_free(&decoder->resampler);
    decoder->active = -1;
    decoder->eof = decoder->flush = 0;
    decoder->hardware_format_unavailable = 0;
    return 0;
}

int vp_audio_index(const Decoder *decoder) {
    return decoder->codec[1] ? decoder->stream[1] : -1;
}

int vp_input_error(const Decoder *decoder) {
    const AVIOContext *io = decoder->input->pb;
    return io ? io->error : 0;
}

int vp_can_seek(const Decoder *decoder) {
    return decoder->input->pb && (decoder->input->pb->seekable & AVIO_SEEKABLE_NORMAL);
}

/* Slot 0 is video, 1 audio and 2 subtitles. Keep the old codec until the
 * replacement has opened and the demuxer has accepted the seek. */
int vp_select_track(Decoder *d, int slot, int index, int64_t position) {
    if (!d->packet || slot < 0 || slot > 2)
        return AVERROR(EINVAL);
    if (slot == 2 && index == -1) {
        clear_embedded(&d->captions);
        d->subtitle = -1;
        return 0;
    }
    if ((unsigned)index >= d->input->nb_streams)
        return AVERROR_STREAM_NOT_FOUND;
    if (slot != 2 && !vp_can_seek(d))
        return AVERROR(ESPIPE);
    AVStream *stream = d->input->streams[index];
    enum AVMediaType kind = stream->codecpar->codec_type;
    if (slot == 2) {
        if (kind != AVMEDIA_TYPE_SUBTITLE || !supported_subtitle(stream->codecpar->codec_id))
            return AVERROR(ENOSYS);
        /* On live inputs only future caption packets are available. */
        int old = d->subtitle;
        d->subtitle = index;
        int result = vp_can_seek(d) ? vp_seek(d, position) : 0;
        if (result < 0) d->subtitle = old;
        else clear_embedded(&d->captions);
        return result;
    }
    if (!d->codec[slot] || kind != (slot ? AVMEDIA_TYPE_AUDIO : AVMEDIA_TYPE_VIDEO) ||
        (stream->disposition & AV_DISPOSITION_ATTACHED_PIC))
        return AVERROR_STREAM_NOT_FOUND;
    const AVCodec *old_video = d->video_codec;
    int old_audio = d->requested_audio;
    int old_index = d->stream[slot];
    int old_format_error = d->hardware_format_unavailable;
    AVCodecContext *old = d->codec[slot];
    if (slot)
        d->requested_audio = index;
    else
        d->video_codec = avcodec_find_decoder(stream->codecpar->codec_id);
    d->stream[slot] = index;
    d->codec[slot] = NULL;
    int result = open_codec(d, slot, kind);
    if (result >= 0)
        result = vp_seek(d, position);
    if (result < 0) {
        avcodec_free_context(&d->codec[slot]);
        d->codec[slot] = old;
        d->stream[slot] = old_index;
        d->video_codec = old_video;
        d->requested_audio = old_audio;
        d->hardware_format_unavailable = old_format_error;
        return result;
    }
    avcodec_free_context(&old);
    return 0;
}

/* Copy the text in Rust before the next vp_next call releases this packet. */
const uint8_t *vp_subtitle(const Decoder *decoder, int *size, int *ass) {
    AVPacket *packet = decoder->packet;
    enum AVCodecID id = decoder->input->streams[decoder->subtitle]->codecpar->codec_id;
    *ass = id == AV_CODEC_ID_ASS;
    *size = packet->size;
    if (id == AV_CODEC_ID_MOV_TEXT) {
        if (*size < 2)
            return NULL;
        int n = packet->data[0] * 256 + packet->data[1];
        if (n > *size - 2)
            return NULL;
        *size = n;
        return packet->data + 2;
    }
    return packet->data;
}

/* 0 EOF, 1 video, 2 audio, 3 subtitle. The frame remains valid through the next call. */
int vp_next(Decoder *decoder, FrameInfo *info) {
    av_packet_unref(decoder->packet);
    av_frame_unref(decoder->readback);
    av_frame_unref(decoder->frame);
    for (;;) {
        if (decoder->active >= 0) {
            int slot = decoder->active;
            int64_t start = av_gettime_relative();
            int result = avcodec_receive_frame(decoder->codec[slot], decoder->frame);
            decoder->decode_us += av_gettime_relative() - start;
            if (result >= 0) {
                AVFrame *frame = decoder->frame;
                if (!slot && !!decoder->hardware != !!frame->hw_frames_ctx)
                    return hardware_unavailable(decoder);
                AVRational time_base = decoder->codec[slot]->pkt_timebase;
                *info = (FrameInfo){
                    frame->width, frame->height, frame->crop_left, frame->crop_top,
                    frame->crop_right, frame->crop_bottom,
                    frame->color_range == AVCOL_RANGE_JPEG, frame->colorspace,
                    frame->best_effort_timestamp == AV_NOPTS_VALUE ? INT64_MIN :
                        av_sat_sub64(av_rescale_q(frame->best_effort_timestamp, time_base, AV_TIME_BASE_Q),
                            decoder->origin),
                    av_rescale_q(frame->duration, time_base, AV_TIME_BASE_Q), 0, 0, 0, 0, 0, 0, .hdr = { .min_luma = 0 }
                };
                if (!slot) {
                    AVStream *stream = decoder->input->streams[decoder->stream[0]];
                    AVRational sar = av_guess_sample_aspect_ratio(decoder->input, stream, frame);
                    info->sar_num = sar.num;
                    info->sar_den = sar.den;
                    info->rotation = rotation(stream, frame, &info->mirrored);
                    mastering(stream,frame,info);
                    if (frame->flags & AV_FRAME_FLAG_INTERLACED)
                        info->field = (frame->flags & AV_FRAME_FLAG_TOP_FIELD_FIRST) ? 1 : 2;
                    if (frame->colorspace == AVCOL_SPC_UNSPECIFIED)
                        info->matrix = stream->codecpar->color_space;
                    if (frame->color_range == AVCOL_RANGE_UNSPECIFIED)
                        info->full_range = stream->codecpar->color_range == AVCOL_RANGE_JPEG;
                    info->primaries = frame->color_primaries == AVCOL_PRI_UNSPECIFIED ?
                        stream->codecpar->color_primaries : frame->color_primaries;
                    info->transfer = frame->color_trc == AVCOL_TRC_UNSPECIFIED ?
                        stream->codecpar->color_trc : frame->color_trc;
                }
                return slot + 1;
            }
            if (result != AVERROR(EAGAIN) && result != AVERROR_EOF)
                return video_decode_error(decoder, slot, result);
            decoder->active = -1;
        }
        if (decoder->eof) {
            if (decoder->flush >= 2)
                return 0;
            int slot = decoder->flush++;
            if (!decoder->codec[slot])
                continue;
            int64_t start = av_gettime_relative();
            int result = avcodec_send_packet(decoder->codec[slot], NULL);
            decoder->decode_us += av_gettime_relative() - start;
            if (result < 0 && result != AVERROR_EOF)
                return video_decode_error(decoder, slot, result);
            decoder->active = slot;
            continue;
        }
        int result = read_packet(decoder);
        if (result == AVERROR_EOF) {
            decoder->eof = 1;
            continue;
        }
        if (result < 0)
            return result;
        int index = decoder->packet->stream_index;
        if (decoder->subtitle >= 0 && index == decoder->subtitle && decoder->packet->pts != AV_NOPTS_VALUE &&
            decoder->packet->size > 0 && decoder->packet->size <= 16777216) {
            AVRational tb = decoder->input->streams[index]->time_base;
            info->pts = av_sat_sub64(av_rescale_q(decoder->packet->pts, tb, AV_TIME_BASE_Q),decoder->origin);
            info->duration = av_rescale_q(decoder->packet->duration, tb, AV_TIME_BASE_Q);
            result = caption_packet(&decoder->captions,decoder->input,decoder->packet,info->pts,info->duration);
            if (result) return result;
            av_packet_unref(decoder->packet);
            continue;
        }
        int slot = index == decoder->stream[0] ? 0 : index == decoder->stream[1] ? 1 : -1;
        if (slot >= 0) {
            int64_t start = av_gettime_relative();
            result = avcodec_send_packet(decoder->codec[slot], decoder->packet);
            decoder->decode_us += av_gettime_relative() - start;
        }
        av_packet_unref(decoder->packet);
        if (result < 0)
            return video_decode_error(decoder, slot, result);
        decoder->active = slot;
    }
}

int vp_vulkan_frame(const Decoder *decoder, VulkanFrame *out) {
    const AVFrame *frame = decoder->frame;
    if (!frame || frame->format != AV_PIX_FMT_VULKAN || !frame->hw_frames_ctx)
        return 0;
    const AVHWFramesContext *frames = (void *)frame->hw_frames_ctx->data;
    const AVVulkanFramesContext *context = frames->hwctx;
    const AVVkFrame *vk = (void *)frame->data[0];
    if (vk->img[1] || context->nb_layers != 1 ||
        !(context->usage & VK_IMAGE_USAGE_SAMPLED_BIT) ||
        !(context->img_flags & VK_IMAGE_CREATE_MUTABLE_FORMAT_BIT))
        return AVERROR(ENOSYS);
    *out = (VulkanFrame){
        (uint64_t)(uintptr_t)vk->img[0], (uint64_t)(uintptr_t)vk->sem[0], vk->sem_value[0],
        vk->layout[0], vk->queue_family[0], frames->width, frames->height, context->format[0]
    };
    return 1;
}

const AVFrame *vp_native_frame(const Decoder *decoder) {
    return decoder->active == 0 && decoder->frame && decoder->frame->width > 0
        ? decoder->frame : NULL;
}

AVFrame *vp_retain_frame(const Decoder *decoder) {
    return vp_native_frame(decoder) ? av_frame_clone(decoder->frame) : NULL;
}

void vp_free_frame(AVFrame *frame) {
    av_frame_free(&frame);
}

void vp_vulkan_release(Decoder *decoder, uint64_t value) {
    if (!vp_native_frame(decoder) || decoder->frame->format != AV_PIX_FMT_VULKAN)
        return;
    AVVkFrame *frame = (void *)decoder->frame->data[0];
    frame->sem_value[0] = value;
}

#ifdef __linux__
typedef struct {
    uint32_t width, height, ten_bit, plane_count;
    int fds[4];
    uint64_t sizes[4], modifier, offsets[4], pitches[4];
    uint32_t objects[4], object_count;
    uintptr_t surface;
} DmaBufFrame;

#define VP_FOURCC(a, b, c, d) ((uint32_t)MKTAG(a, b, c, d))

/* The returned AVFrame retains both the PRIME descriptors and the source surface. */
AVFrame *vp_dma_buf_export(const Decoder *decoder, DmaBufFrame *out) {
    const AVFrame *source = decoder->frame;
    if (!source || !source->hw_frames_ctx)
        return NULL;
    const AVHWFramesContext *frames = (void *)source->hw_frames_ctx->data;
    int ten_bit = frames->sw_format == AV_PIX_FMT_P010;
    if ((!ten_bit && frames->sw_format != AV_PIX_FMT_NV12) ||
        frames->width <= 0 || frames->height <= 0)
        return NULL;
    AVFrame *mapped = av_frame_alloc();
    if (!mapped)
        return NULL;
    mapped->format = AV_PIX_FMT_DRM_PRIME;
    // READ synchronizes decode; DIRECT prevents a software staging copy.
    if ((source->format == AV_PIX_FMT_DRM_PRIME ? av_frame_ref(mapped, source) :
         av_hwframe_map(mapped, source, AV_HWFRAME_MAP_READ | AV_HWFRAME_MAP_DIRECT)) < 0)
        goto fail;
    const AVDRMFrameDescriptor *drm = (void *)mapped->data[0];
    if (!drm || drm->nb_objects < 1 || drm->nb_objects > 4)
        goto fail;
    if (drm->nb_layers == 1) {
        if (drm->layers[0].format != (ten_bit ? VP_FOURCC('P','0','1','0') : VP_FOURCC('N','V','1','2')))
            goto fail;
    } else if (drm->nb_layers == 2) {
        if (drm->layers[0].format != (ten_bit ? VP_FOURCC('R','1','6',' ') : VP_FOURCC('R','8',' ',' ')) ||
            drm->layers[1].format != (ten_bit ? VP_FOURCC('G','R','3','2') : VP_FOURCC('G','R','8','8')))
            goto fail;
    } else {
        goto fail;
    }
    *out = (DmaBufFrame){.width=frames->width, .height=frames->height, .ten_bit=ten_bit,
        .surface=(uintptr_t)source->data[3], .modifier=drm->objects[0].format_modifier, .object_count=drm->nb_objects};
    for (int i=0; i<drm->nb_objects; ++i) {
        if (drm->objects[i].fd < 0 || drm->objects[i].format_modifier != out->modifier)
            goto fail;
        out->fds[i] = drm->objects[i].fd;
        out->sizes[i] = drm->objects[i].size;
    }
    // Put the Y and UV planes first, followed by any modifier-specific planes.
    for (int plane = 0; plane < 4; plane++) {
        for (int layer = 0; layer < drm->nb_layers; layer++) {
            if (drm->layers[layer].nb_planes < 1 || drm->layers[layer].nb_planes > 4)
                goto fail;
            if (plane >= drm->layers[layer].nb_planes)
                continue;
            const AVDRMPlaneDescriptor *layout = &drm->layers[layer].planes[plane];
            if (out->plane_count == 4 || (unsigned)layout->object_index >= out->object_count || layout->offset < 0 ||
                layout->pitch <= 0 || (uint64_t)layout->offset >= out->sizes[layout->object_index])
                goto fail;
            out->objects[out->plane_count] = layout->object_index;
            out->offsets[out->plane_count] = layout->offset;
            out->pitches[out->plane_count++] = layout->pitch;
        }
    }
    if (out->plane_count < 2)
        goto fail;
    return mapped;
fail:
    av_frame_free(&mapped);
    return NULL;
}
#endif

#ifdef _WIN32
typedef struct {
    uintptr_t texture;
    uint32_t layer;
} D3d12Frame;

int vp_d3d12_frame(const Decoder *decoder, uintptr_t device, D3d12Frame *out) {
    const AVFrame *source = decoder->frame;
    if (!source || source->format != AV_PIX_FMT_D3D12 || !source->hw_frames_ctx)
        return 0;
    const AVHWFramesContext *frames = (void *)source->hw_frames_ctx->data;
    const AVD3D12VADeviceContext *dx = frames->device_ctx->hwctx;
    if ((uintptr_t)dx->device != device)
        return 0;
    const AVD3D12VAFrame *frame = (void *)source->data[0];
    if (!frame || !frame->texture || !frame->sync_ctx.fence)
        return 0;
    uint64_t done = ID3D12Fence_GetCompletedValue(frame->sync_ctx.fence);
    if (done == UINT64_MAX || (done < frame->sync_ctx.fence_value &&
        FAILED(ID3D12Fence_SetEventOnCompletion(frame->sync_ctx.fence, frame->sync_ctx.fence_value, NULL))))
        return 0;
    *out = (D3d12Frame){(uintptr_t)frame->texture, (uint32_t)frame->subresource_index};
    return 1;
}

typedef struct {
    uintptr_t handle;
    uint32_t width, height, ten_bit;
} D3d11SharedFrame;

static const GUID VP_IID_IDXGIResource1 = {
    0x30961379, 0x4609, 0x4a41, {0x99, 0x8e, 0x54, 0xfe, 0x56, 0x7e, 0xe0, 0xc1}
};

int vp_d3d11_shared_frame(Decoder *decoder, D3d11SharedFrame *out) {
    const AVFrame *source = decoder->frame;
    if (!source || source->format != AV_PIX_FMT_D3D11 || !source->hw_frames_ctx || !source->data[0])
        return 0;
    const AVHWFramesContext *frames = (void *)source->hw_frames_ctx->data;
    const AVD3D11VADeviceContext *dx = frames->device_ctx->hwctx;
    if (!dx || !dx->device || !dx->device_context)
        return 0;
    ID3D11Texture2D *src = (ID3D11Texture2D *)source->data[0];
    UINT slice = (UINT)(intptr_t)source->data[1];
    D3D11_TEXTURE2D_DESC desc;
    ID3D11Texture2D_GetDesc(src, &desc);
    int ten_bit = desc.Format == DXGI_FORMAT_P010;
    if (!ten_bit && desc.Format != DXGI_FORMAT_NV12)
        return 0;

    if (dx->lock)
        dx->lock(dx->lock_ctx);

    if (!decoder->d3d11_shared || decoder->d3d11_device != dx->device ||
        decoder->d3d11_width != desc.Width || decoder->d3d11_height != desc.Height ||
        decoder->d3d11_format != desc.Format) {
        release_d3d11_shared(decoder);
        D3D11_TEXTURE2D_DESC shared_desc = {
            .Width = desc.Width,
            .Height = desc.Height,
            .MipLevels = 1,
            .ArraySize = 1,
            .Format = desc.Format,
            .SampleDesc = {1, 0},
            .Usage = D3D11_USAGE_DEFAULT,
            .BindFlags = D3D11_BIND_SHADER_RESOURCE,
            .CPUAccessFlags = 0,
            .MiscFlags = D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED,
        };
        if (FAILED(ID3D11Device_CreateTexture2D(dx->device, &shared_desc, NULL, &decoder->d3d11_shared)))
            goto fail;
        IDXGIResource1 *res1 = NULL;
        if (FAILED(ID3D11Texture2D_QueryInterface(decoder->d3d11_shared, &VP_IID_IDXGIResource1, (void **)&res1)))
            goto fail;
        HRESULT hr = IDXGIResource1_CreateSharedHandle(
            res1, NULL, DXGI_SHARED_RESOURCE_READ, NULL, &decoder->d3d11_handle);
        IDXGIResource1_Release(res1);
        if (FAILED(hr) || !decoder->d3d11_handle)
            goto fail;
        D3D11_QUERY_DESC query_desc = {D3D11_QUERY_EVENT, 0};
        if (FAILED(ID3D11Device_CreateQuery(dx->device, &query_desc, &decoder->d3d11_event)))
            goto fail;
        decoder->d3d11_device = dx->device;
        decoder->d3d11_width = desc.Width;
        decoder->d3d11_height = desc.Height;
        decoder->d3d11_format = desc.Format;
    }

    ID3D11DeviceContext_CopySubresourceRegion(
        dx->device_context,
        (ID3D11Resource *)decoder->d3d11_shared, 0, 0, 0, 0,
        (ID3D11Resource *)src, slice, NULL);
    ID3D11DeviceContext_End(dx->device_context, (ID3D11Asynchronous *)decoder->d3d11_event);
    ID3D11DeviceContext_Flush(dx->device_context);
    for (int spins = 0; spins < 50000; ++spins) {
        HRESULT hr = ID3D11DeviceContext_GetData(
            dx->device_context, (ID3D11Asynchronous *)decoder->d3d11_event, NULL, 0, 0);
        if (hr == S_OK)
            break;
        if (hr != S_FALSE)
            goto fail;
        Sleep(0);
    }

    if (dx->unlock)
        dx->unlock(dx->lock_ctx);

    *out = (D3d11SharedFrame){
        (uintptr_t)decoder->d3d11_handle,
        desc.Width,
        desc.Height,
        (uint32_t)ten_bit,
    };
    return 1;
fail:
    release_d3d11_shared(decoder);
    if (dx->unlock)
        dx->unlock(dx->lock_ctx);
    return 0;
}
#endif

static int cpu_frame(Decoder *decoder, AVFrame **out) {
    AVFrame *frame = decoder->frame;
    if (!vp_native_frame(decoder))
        return AVERROR(EINVAL);
    if (frame->hw_frames_ctx && !decoder->readback->data[0]) {
        av_frame_unref(decoder->readback);
        int result = av_hwframe_transfer_data(decoder->readback, frame, 0);
        if (result < 0)
            return result;
        if (decoder->readback->width != frame->width || decoder->readback->height != frame->height)
            return AVERROR(EINVAL);
        result = av_frame_copy_props(decoder->readback, frame);
        if (result < 0)
            return result;
    }
    *out = frame->hw_frames_ctx ? decoder->readback : frame;
    return 0;
}

/* Pack 4:2:0 planes for two GPU uploads. Return bytes per component, or
 * zero for formats handled by the generic RGBA conversion. */
int vp_planes(Decoder *decoder, uint8_t *dst, size_t capacity, int width, int height) {
    AVFrame *f;
    int ret = cpu_frame(decoder, &f);
    if (ret < 0)
        return ret;
    if (width <= 0 || height <= 0 || f->width != width || f->height != height)
        return AVERROR(EINVAL);
    int planar = f->format == AV_PIX_FMT_YUV420P || f->format == AV_PIX_FMT_YUVJ420P ||
                 f->format == AV_PIX_FMT_YUV420P10LE;
    if (!planar && f->format != AV_PIX_FMT_NV12 && f->format != AV_PIX_FMT_P010LE)
        return 0;
    int bytes = f->format == AV_PIX_FMT_P010LE || f->format == AV_PIX_FMT_YUV420P10LE ? 2 : 1;
    size_t cw = ((size_t)width + 1) / 2, ch = ((size_t)height + 1) / 2;
    if (!dst)
        return bytes;
    if ((uint64_t)width * height + 2 * (uint64_t)cw * ch > capacity / bytes)
        return AVERROR(EINVAL);
    for (int y = 0; y < height; y++) {
        memcpy(dst, f->data[0] + (ptrdiff_t)y * f->linesize[0], (size_t)width * bytes);
        dst += (size_t)width * bytes;
    }
    for (size_t y = 0; y < ch; y++) {
        const uint8_t *u = f->data[1] + (ptrdiff_t)y * f->linesize[1];
        if (planar) {
            const uint8_t *v = f->data[2] + (ptrdiff_t)y * f->linesize[2];
            if (bytes == 1) {
                for (size_t x = 0; x < cw; x++) {
                    dst[2*x] = u[x];
                    dst[2*x+1] = v[x];
                }
            } else {
                for (size_t x = 0; x < cw; x++) {
                    memcpy(dst + 4*x, u + x*2, 2);
                    memcpy(dst + 4*x+2, v + x*2, 2);
                }
            }
        } else {
            memcpy(dst, u, 2*cw*bytes);
        }
        dst += 2*cw*bytes;
    }
    return f->format == AV_PIX_FMT_P010LE ? 3 : bytes;
}

int vp_rgba(Decoder *decoder, uint8_t *destination, int stride, int width, int height) {
    AVFrame *frame;
    int status = cpu_frame(decoder, &frame);
    if (status < 0)
        return status;
    int result = av_frame_apply_cropping(frame, AV_FRAME_CROP_UNALIGNED);
    if (result < 0)
        return result;
    if (frame->width != width || frame->height != height)
        return AVERROR(EINVAL);
    decoder->scaler = sws_getCachedContext(decoder->scaler, frame->width, frame->height,
        frame->format, frame->width, frame->height, AV_PIX_FMT_RGBA, SWS_BILINEAR,
        NULL, NULL, NULL);
    if (!decoder->scaler)
        return AVERROR(ENOMEM);
    const int matrix = frame->colorspace == AVCOL_SPC_BT709 ? SWS_CS_ITU709 :
        frame->colorspace == AVCOL_SPC_BT2020_NCL ? SWS_CS_BT2020 : SWS_CS_ITU601;
    result = sws_setColorspaceDetails(decoder->scaler, sws_getCoefficients(matrix),
        frame->color_range == AVCOL_RANGE_JPEG, sws_getCoefficients(matrix),
        1, 0, 1 << 16, 1 << 16);
    if (result < 0)
        return result;
    uint8_t *planes[] = {destination, NULL, NULL, NULL};
    int strides[] = {stride, 0, 0, 0};
    result = sws_scale(decoder->scaler, (const uint8_t *const *)frame->data, frame->linesize,
        0, frame->height, planes, strides);
    return result < 0 ? result : result == frame->height ? 0 : AVERROR(EINVAL);
}

/* Call with a null output for an upper bound in output sample frames. */
int vp_audio(Decoder *decoder, float *output, int capacity, int flush, int output_rate, int channels) {
    if (flush && decoder->resampler && channels != decoder->output_channels)
        return AVERROR(EINVAL);
    const AVFrame *frame = decoder->frame;
    if (!flush && (!decoder->resampler || output_rate != decoder->output_rate || channels != decoder->output_channels ||
        frame->format != decoder->previous_format ||
        frame->sample_rate != decoder->previous_rate ||
        av_channel_layout_compare(&frame->ch_layout, &decoder->previous_layout))) {
        AVChannelLayout layout;
        av_channel_layout_default(&layout, channels);
        swr_free(&decoder->resampler);
        av_channel_layout_uninit(&decoder->previous_layout);
        int result = av_channel_layout_copy(&decoder->previous_layout, &frame->ch_layout);
        if (result < 0)
            return result;
        result = swr_alloc_set_opts2(&decoder->resampler, &layout, AV_SAMPLE_FMT_FLT, output_rate,
            &decoder->previous_layout, frame->format, frame->sample_rate, 0, NULL);
        if (result < 0)
            return result;
        result = swr_init(decoder->resampler);
        if (result < 0)
            return result;
        decoder->previous_format = frame->format;
        decoder->previous_rate = frame->sample_rate;
        decoder->output_rate = output_rate;
        decoder->output_channels = channels;
    }
    if (!decoder->resampler)
        return 0;
    int input_frames = flush ? 0 : frame->nb_samples;
    if (!output)
        return swr_get_out_samples(decoder->resampler, input_frames);
    uint8_t *planes[] = {(uint8_t *)output};
    return swr_convert(decoder->resampler, planes, capacity,
        flush ? NULL : (const uint8_t **)frame->extended_data, input_frames);
}

void vp_error(int code, char *output, size_t size) {
    av_strerror(code, output, size);
}
