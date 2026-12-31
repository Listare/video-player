// Decoder-owned subtitle state. Pixels are premultiplied RGBA in display space.
#ifdef VP_ASS
#include <ass/ass.h>
#endif

typedef struct {
    AVSubtitle sub;
    int64_t start, end;
} Picture;

typedef struct {
    AVCodecContext *codec;
    Picture pictures[16];
    int count;
    Picture *shown;
    int width, height;
#ifdef VP_ASS
    ASS_Library *library;
    ASS_Renderer *renderer;
    ASS_Track *embedded, *external, *last;
#endif
} Captions;

static int bitmap_codec(enum AVCodecID id) {
    return (id == AV_CODEC_ID_HDMV_PGS_SUBTITLE || id == AV_CODEC_ID_DVD_SUBTITLE ||
            id == AV_CODEC_ID_DVB_SUBTITLE) && avcodec_find_decoder(id);
}

static void clear_embedded(Captions *c) {
    avcodec_free_context(&c->codec);
    for (int i=0; i<c->count; i++) avsubtitle_free(&c->pictures[i].sub);
    c->count = 0;
    c->shown = NULL;
#ifdef VP_ASS
    if (c->embedded) ass_free_track(c->embedded);
    c->embedded = c->last = NULL;
#endif
}

static void free_captions(Captions *c) {
    clear_embedded(c);
#ifdef VP_ASS
    if (c->external) ass_free_track(c->external);
    if (c->renderer) ass_renderer_done(c->renderer);
    if (c->library) ass_library_done(c->library);
#endif
}

#ifdef VP_ASS
static int ass_ready(Captions *c, AVFormatContext *input) {
    if (c->renderer) return 1;
    if (!c->library) c->library = ass_library_init();
    if (!c->library) return 0;
    for (unsigned i=0; i<input->nb_streams; i++) {
        AVStream *s = input->streams[i];
        AVCodecParameters *p = s->codecpar;
        if (p->codec_type == AVMEDIA_TYPE_ATTACHMENT && p->extradata_size > 0 &&
            (p->codec_id == AV_CODEC_ID_TTF || p->codec_id == AV_CODEC_ID_OTF)) {
            AVDictionaryEntry *name = av_dict_get(s->metadata,"filename",NULL,0);
            ass_add_font(c->library,name ? name->value : "embedded.ttf",
                         (char *)p->extradata,p->extradata_size);
        }
    }
    c->renderer = ass_renderer_init(c->library);
    if (!c->renderer) return 0;
    ass_set_fonts(c->renderer,NULL,"sans-serif",ASS_FONTPROVIDER_AUTODETECT,NULL,1);
    return 1;
}
#endif

static int caption_packet(Captions *c, AVFormatContext *input, AVPacket *packet,
                          int64_t pts, int64_t duration) {
    AVStream *s = input->streams[packet->stream_index];
    AVCodecParameters *p = s->codecpar;
#ifdef VP_ASS
    if (p->codec_id == AV_CODEC_ID_ASS && ass_ready(c,input)) {
        if (!c->embedded) {
            c->embedded = ass_new_track(c->library);
            if (!c->embedded) return AVERROR(ENOMEM);
#if LIBASS_VERSION >= 0x01704000
            ass_configure_prune(c->embedded,60000);
#endif
            if (p->extradata_size)
                ass_process_codec_private(c->embedded,(char *)p->extradata,p->extradata_size);
        }
        ass_process_chunk(c->embedded,(char *)packet->data,packet->size,pts/1000,duration/1000);
    }
#endif
    if (!bitmap_codec(p->codec_id)) return 3;
    if (!c->codec) {
        const AVCodec *codec = avcodec_find_decoder(p->codec_id);
        c->codec = avcodec_alloc_context3(codec);
        if (!c->codec) return AVERROR(ENOMEM);
        int ret = avcodec_parameters_to_context(c->codec,p);
        c->codec->pkt_timebase = s->time_base;
        if (ret >= 0) ret = avcodec_open2(c->codec,codec,NULL);
        if (ret < 0) {
            avcodec_free_context(&c->codec);
            return ret;
        }
    }
    AVSubtitle sub = {0};
    int got = 0;
    int ret = avcodec_decode_subtitle2(c->codec,&sub,&got,packet);
    if (ret < 0 || !got) {
        avsubtitle_free(&sub);
        return 0;
    }
    if (c->count == 16) {
        avsubtitle_free(&c->pictures[0].sub);
        memmove(c->pictures,c->pictures+1,15*sizeof(Picture));
        c->shown = NULL;
        c->count--;
    }
    int64_t start = av_sat_add64(pts,sub.start_display_time*1000LL);
    int64_t end = INT64_MAX;
    if (sub.end_display_time && sub.end_display_time != UINT32_MAX)
        end = av_sat_add64(pts,sub.end_display_time*1000LL);
    else if (duration > 0)
        end = av_sat_add64(pts,duration);
    if (c->count) {
        Picture *previous = &c->pictures[c->count-1];
        previous->end = FFMIN(previous->end,start);
    }
    c->pictures[c->count++] = (Picture){sub,start,end};
    return 0;
}

static void blend_caption(uint8_t *dst, int red, int green, int blue, int a) {
    int inv = 255-a;
    dst[0] = (dst[0]*inv+red*a+127)/255;
    dst[1] = (dst[1]*inv+green*a+127)/255;
    dst[2] = (dst[2]*inv+blue*a+127)/255;
    dst[3] = a+(dst[3]*inv+127)/255;
}

// 0 hidden, 1 new image, 2 unchanged.
static int draw_caption(Captions *c, int external, int64_t pts, int w, int h, uint8_t *pixels) {
#ifdef VP_ASS
    ASS_Track *track = external ? c->external : c->embedded;
    if (track) {
        ass_set_frame_size(c->renderer,w,h);
        int changed = 0;
        ASS_Image *image = ass_render_frame(c->renderer,track,pts/1000,&changed);
        if (!image) { c->last = NULL; return 0; }
        if (!changed && c->last == track) return 2;
        c->last = track;
        memset(pixels,0,(size_t)w*h*4);
        for (; image; image=image->next) {
            uint32_t col = image->color;
            for (int y=0; y<image->h; y++) {
                int dy = image->dst_y+y;
                if ((unsigned)dy >= (unsigned)h) continue;
                for (int x=0; x<image->w; x++) {
                    int dx = image->dst_x+x;
                    if ((unsigned)dx >= (unsigned)w) continue;
                    int a = image->bitmap[(ptrdiff_t)y*image->stride+x]*(255-(col&255))/255;
                    blend_caption(pixels+4*(dy*w+dx),col>>24,(col>>16)&255,(col>>8)&255,a);
                }
            }
        }
        return 1;
    }
#endif
    if (external || !c->codec) return 0;
    Picture *current = NULL;
    for (int i=0; i<c->count; i++) {
        Picture *p = &c->pictures[i];
        if (p->start <= pts && pts < p->end) current = p;
    }
    if (!current || !current->sub.num_rects) { c->shown = NULL; return 0; }
    if (c->shown == current && w == c->width && h == c->height) return 2;
    c->width = w;
    c->height = h;
    c->shown = current;
    memset(pixels,0,(size_t)w*h*4);
    int cw = c->codec->width > 0 ? c->codec->width : w;
    int ch = c->codec->height > 0 ? c->codec->height : h;
    for (unsigned i=0; i<current->sub.num_rects; i++) {
        AVSubtitleRect *r = current->sub.rects[i];
        if (r->type != SUBTITLE_BITMAP || !r->data[0] || !r->data[1]) continue;
        for (int y=0; y<h; y++) {
            int64_t sy = (int64_t)y*ch/h-r->y;
            if (sy<0 || sy>=r->h) continue;
            for (int x=0; x<w; x++) {
                int64_t sx = (int64_t)x*cw/w-r->x;
                if (sx<0 || sx>=r->w) continue;
                int index = r->data[0][sy*r->linesize[0]+sx];
                if (index >= r->nb_colors) continue;
                uint32_t col;
                memcpy(&col,r->data[1]+4*index,4);
                blend_caption(pixels+4*(y*w+x),(col>>16)&255,(col>>8)&255,col&255,col>>24);
            }
        }
    }
    return 1;
}
