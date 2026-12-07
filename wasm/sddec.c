// 网页端的软件解码器（WebAssembly）：FFmpeg 的 H.264 / H.265 解码器，外面包一层最薄的接口给 web/sddec-worker.js 用。
// 只在浏览器自己解不了的时候用（主要是真彩 4:4:4：手机、Mac 的 WKWebView 等硬件解码器只出 4:2:0）。
// 输入：一帧完整的 Annex-B 码流（被控端每帧一个 AU）；输出：8 位 YUV 平面（4:2:0 / 4:2:2 / 4:4:4），由页面用 WebGL 转成 RGB。
#include <libavcodec/avcodec.h>
#include <libavutil/pixdesc.h>
#include <string.h>

static AVCodecContext *ctx;
static AVPacket *pkt;
static AVFrame *frm;
static uint8_t *buf;
static int cap;
// 解出的一帧：[0]宽 [1]高 [2]色度格式(0=4:2:0 1=4:2:2 2=4:4:4 3=只有亮度) [3..5]Y/U/V 平面指针 [6..8]行跨度
// [9]色度宽 [10]色度高 [11]全范围(1) [12]矩阵(1=BT.709 5/6=BT.601 9=BT.2020 其他按 709)
static int info[16];

void dec_close(void) {
  if (ctx) avcodec_free_context(&ctx);
  if (pkt) av_packet_free(&pkt);
  if (frm) av_frame_free(&frm);
}

// hevc：1 = H.265，0 = H.264。成功返回 0
int dec_open(int hevc) {
  dec_close();
  const AVCodec *c = avcodec_find_decoder(hevc ? AV_CODEC_ID_HEVC : AV_CODEC_ID_H264);
  if (!c) return -1;
  ctx = avcodec_alloc_context3(c);
  if (!ctx) return -2;
  // 远控码流没有 B 帧：低延迟模式下送进一帧就出一帧，不攒帧
  ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
  ctx->thread_count = 1;
  if (avcodec_open2(ctx, c, NULL) < 0) { dec_close(); return -3; }
  pkt = av_packet_alloc();
  frm = av_frame_alloc();
  return pkt && frm ? 0 : -4;
}

// 给 n 字节的输入要一块缓冲（尾部留 FFmpeg 要求的填充）
uint8_t *dec_buf(int n) {
  if (n + AV_INPUT_BUFFER_PADDING_SIZE > cap) {
    av_free(buf);
    cap = n + AV_INPUT_BUFFER_PADDING_SIZE + 65536;
    buf = av_malloc(cap);
    if (!buf) { cap = 0; return 0; }
  }
  memset(buf + n, 0, AV_INPUT_BUFFER_PADDING_SIZE);
  return buf;
}

int *dec_info(void) { return info; }

// 解缓冲里的 n 字节。返回 1 = 解出一帧（看 dec_info），0 = 这次没出帧，负数 = 出错
int dec_decode(int n) {
  if (!ctx) return -100;
  pkt->data = buf;
  pkt->size = n;
  int r = avcodec_send_packet(ctx, pkt);
  if (r < 0 && r != AVERROR(EAGAIN)) return r;
  r = avcodec_receive_frame(ctx, frm);
  if (r == AVERROR(EAGAIN)) return 0;
  if (r < 0) return r;
  const AVPixFmtDescriptor *d = av_pix_fmt_desc_get(frm->format);
  if (!d || d->comp[0].depth != 8 || (d->flags & AV_PIX_FMT_FLAG_RGB)) return -200;
  int sub = d->nb_components < 3 ? 3 : (d->log2_chroma_w == 0 ? 2 : (d->log2_chroma_h == 0 ? 1 : 0));
  info[0] = frm->width;
  info[1] = frm->height;
  info[2] = sub;
  info[3] = (int)(intptr_t)frm->data[0];
  info[4] = (int)(intptr_t)frm->data[1];
  info[5] = (int)(intptr_t)frm->data[2];
  info[6] = frm->linesize[0];
  info[7] = frm->linesize[1];
  info[8] = frm->linesize[2];
  info[9] = AV_CEIL_RSHIFT(frm->width, d->log2_chroma_w);
  info[10] = AV_CEIL_RSHIFT(frm->height, d->log2_chroma_h);
  info[11] = frm->color_range == AVCOL_RANGE_JPEG || frm->format == AV_PIX_FMT_YUVJ420P || frm->format == AV_PIX_FMT_YUVJ444P || frm->format == AV_PIX_FMT_YUVJ422P;
  info[12] = frm->colorspace;
  return 1;
}
