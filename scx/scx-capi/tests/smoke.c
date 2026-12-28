#include "scx.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static int roundtrip(uint32_t ch) {
    const uint32_t w = 97, h = 61;
    const size_t stride = ch * w + 5; /* padded rows */
    uint8_t *img = malloc(stride * h);
    for (uint32_t y = 0; y < h; y++)
        for (size_t x = 0; x < stride; x++) img[y * stride + x] = (uint8_t)((x / 7 + y / 3) * 40 + (x % ch));
    ScxEncodeOptions o = scx_encode_options_default();
    o.threads = 2;
    uint8_t *enc; size_t enc_len;
    if (scx_encode(img, w, h, ch, stride, &o, &enc, &enc_len) != SCX_OK) { printf("encode: %s\n", scx_last_error()); return 1; }
    uint8_t *dec; size_t dec_len; uint32_t dw, dh, dc;
    if (scx_decode(enc, enc_len, 2, &dec, &dec_len, &dw, &dh, &dc) != SCX_OK) { printf("decode: %s\n", scx_last_error()); return 1; }
    if (dw != w || dh != h || dc != ch || dec_len != (size_t)ch * w * h) { printf("size mismatch\n"); return 1; }
    for (uint32_t y = 0; y < h; y++)
        if (memcmp(dec + (size_t)y * ch * w, img + y * stride, (size_t)ch * w)) { printf("pixel mismatch ch=%u row %u\n", ch, y); return 1; }
    enc[enc_len / 2] ^= 1;
    uint8_t *bad; size_t bl; uint32_t bw, bh, bc;
    int rc = scx_decode(enc, enc_len, 1, &bad, &bl, &bw, &bh, &bc);
    if (rc != SCX_ERR_CORRUPT) { printf("corruption not detected (rc=%d)\n", rc); return 1; }
    printf("ok: channels %u, %zu bytes, corrupt input -> \"%s\"\n", ch, enc_len, scx_last_error());
    scx_free(enc, enc_len);
    scx_free(dec, dec_len);
    free(img);
    return 0;
}

/* a UI-like frame with a moving box and a counter stripe, padded rows */
static void make_frame(uint8_t *f, uint32_t w, uint32_t h, uint32_t ch, size_t stride, uint32_t t) {
    for (uint32_t y = 0; y < h; y++)
        for (uint32_t x = 0; x < w; x++)
            for (uint32_t c = 0; c < ch; c++) {
                uint8_t v = ((x / 6 + y / 9) % 5 == 0) ? 30 : 230;
                if (x >= 10 + 3 * t && x < 50 + 3 * t && y >= 20 && y < 60) v = (uint8_t)(t * 37 + c * 50);
                if (y < 8) v = (uint8_t)((x + t * 11) * 3 + c);
                f[y * stride + x * ch + c] = v;
            }
}

/* group 0: key frames; else group mode */
static int sequence(uint32_t ch, uint32_t group) {
    const uint32_t w = 160, h = 120, n = 20, key = 6;
    const size_t stride = ch * w + 3;
    uint8_t *frames = malloc(stride * h * n);
    for (uint32_t t = 0; t < n; t++) make_frame(frames + t * stride * h, w, h, ch, stride, t);
    ScxSeqEncoder *enc;
    if ((group ? scx_seq_encoder_new_grouped(w, h, ch, group, NULL, &enc) : scx_seq_encoder_new(w, h, ch, key, NULL, &enc)) != SCX_OK) { printf("seq new: %s\n", scx_last_error()); return 1; }
    for (uint32_t t = 0; t < n; t++)
        if (scx_seq_encoder_add(enc, frames + t * stride * h, stride) != SCX_OK) { printf("seq add: %s\n", scx_last_error()); return 1; }
    uint8_t *file; size_t file_len;
    if (scx_seq_encoder_finish(enc, &file, &file_len) != SCX_OK) { printf("seq finish: %s\n", scx_last_error()); return 1; }

    ScxSeqDecoder *dec; uint32_t nf, dw, dh, dc;
    if (scx_seq_decoder_new(file, file_len, 2, &dec, &nf, &dw, &dh, &dc) != SCX_OK) { printf("seq open: %s\n", scx_last_error()); return 1; }
    if (nf != n || dw != w || dh != h || dc != ch) { printf("seq header mismatch\n"); return 1; }
    const uint8_t *px; size_t px_len;
    #define SAME(k) do { if (px_len != (size_t)ch * w * h) { printf("seq frame %u size\n", (unsigned)(k)); return 1; } \
        for (uint32_t y = 0; y < h; y++) if (memcmp(px + (size_t)y * ch * w, frames + (k) * stride * h + y * stride, (size_t)ch * w)) { printf("seq frame %u mismatch\n", (unsigned)(k)); return 1; } } while (0)
    uint32_t k = 0;
    int rc;
    while ((rc = scx_seq_decoder_next(dec, &px, &px_len)) == SCX_OK) { SAME(k); k++; }
    if (rc != SCX_END || k != n) { printf("seq next ended rc=%d after %u frames\n", rc, k); return 1; }
    const uint32_t jumps[] = {13, 2, 7, 8, 19, 0, 11};
    for (size_t j = 0; j < sizeof jumps / sizeof *jumps; j++) {
        if (scx_seq_decoder_frame(dec, jumps[j], &px, &px_len) != SCX_OK) { printf("seq frame: %s\n", scx_last_error()); return 1; }
        SAME(jumps[j]);
    }
    if (scx_seq_decoder_frame(dec, n, &px, &px_len) != SCX_ERR_ARG) { printf("seq out of range not refused\n"); return 1; }
    scx_seq_decoder_free(dec);
    /* corrupt one byte inside a frame: decoding must fail cleanly at or before the end */
    file[file_len - 40] ^= 0x10;
    if (scx_seq_decoder_new(file, file_len, 1, &dec, &nf, &dw, &dh, &dc) == SCX_OK) {
        int bad = 0;
        while ((rc = scx_seq_decoder_next(dec, &px, &px_len)) == SCX_OK) {}
        bad = rc == SCX_ERR_CORRUPT;
        scx_seq_decoder_free(dec);
        if (!bad) { printf("seq corruption not detected (rc=%d)\n", rc); return 1; }
    }
    printf("ok: sequence channels %u group %u, %u frames, %zu bytes (%.0f per frame), corrupt -> \"%s\"\n", ch, group, n, file_len, (double)file_len / n, scx_last_error());
    /* an encoder dropped without finishing */
    if (group) scx_seq_encoder_new_grouped(w, h, ch, 0, NULL, &enc);
    else scx_seq_encoder_new(w, h, ch, 0, NULL, &enc);
    scx_seq_encoder_add(enc, frames, stride);
    scx_seq_encoder_free(enc);
    scx_free(file, file_len);
    free(frames);
    return 0;
}

/* lossless WebP output: a RIFF/WEBP/VP8L file of the right size (decoding needs libwebp) */
static int webp(uint32_t ch) {
    const uint32_t w = 97, h = 61;
    const size_t stride = ch * w + 3;
    uint8_t *img = malloc(stride * h);
    for (uint32_t y = 0; y < h; y++)
        for (size_t x = 0; x < stride; x++) img[y * stride + x] = (uint8_t)((x / 5 + y / 4) * 50 + (x % ch));
    uint8_t *out; size_t n;
    for (uint32_t level = 0; level <= 4; level++) {
        if (scx_webp_encode(img, w, h, ch, stride, level, 2, &out, &n) != SCX_OK) { printf("webp: %s\n", scx_last_error()); return 1; }
        uint32_t riff = out[4] | out[5] << 8 | out[6] << 16 | (uint32_t)out[7] << 24;
        if (n < 21 || memcmp(out, "RIFF", 4) || memcmp(out + 8, "WEBPVP8L", 8) || riff + 8 != n || out[20] != 0x2f) { printf("webp: bad container\n"); return 1; }
        scx_free(out, n);
    }
    if (scx_webp_encode(img, w, h, ch, stride, 5, 1, &out, &n) != SCX_ERR_ARG) { printf("webp: level 5 accepted\n"); return 1; }
    printf("ok: webp channels %u\n", ch);
    free(img);
    return 0;
}

/* stream packets: lose every 5th, repeat every 3rd; each frame out must be the frame sent */
static int packets(void) {
    const uint32_t w = 80, h = 50, ch = 3;
    const size_t n = (size_t)w * h * ch, stride = ch * w + 5;
    uint8_t *img = malloc(stride * h), *sent = malloc(n * 40);
    ScxPacketEncoder *enc; ScxPacketDecoder *dec;
    if (scx_packet_encoder_new(42, 8, NULL, &enc) != SCX_OK || scx_packet_decoder_new(0, 1, &dec) != SCX_OK) return 1;
    scx_packet_decoder_pin(dec, 42);
    const uint8_t *px; size_t px_len; ScxPacketInfo info;
    if (scx_packet_decoder_frame(dec, &px, &px_len, &info) != SCX_END) { printf("packets: frame before any packet\n"); return 1; }
    int ok = 0, waited = 0;
    for (uint32_t k = 0; k < 40; k++) {
        for (uint32_t y = 0; y < h; y++)
            for (uint32_t x = 0; x < ch * w; x++)
                sent[k * n + y * ch * w + x] = img[y * stride + x] = (uint8_t)(y < k ? 200 + x % ch : 30);
        const uint8_t *p; size_t len; int key;
        if (scx_packet_encoder_encode(enc, img, w, h, ch, stride, scx_packet_decoder_needs_keyframe(dec) && k % 2, &p, &len, &key) != SCX_OK) { printf("packets: %s\n", scx_last_error()); return 1; }
        if (scx_packet_info(p, len, &info) != SCX_PACKET_OK || info.seq != k || info.stream_id != 42 || info.width != w || info.payload_len + SCX_PACKET_HEADER_LEN != len || (int)info.key != key) { printf("packets: bad header\n"); return 1; }
        if (k % 5 == 4) continue;
        int st = scx_packet_decoder_push(dec, p, len);
        if (k % 3 == 0 && scx_packet_decoder_push(dec, p, len) != SCX_PACKET_DUPLICATE) { printf("packets: repeat accepted\n"); return 1; }
        if (st == SCX_PACKET_NEED_KEYFRAME) { waited++; continue; }
        if (st != SCX_PACKET_OK || scx_packet_decoder_frame(dec, &px, &px_len, &info) != SCX_OK || info.seq != k || px_len != n || memcmp(px, sent + k * n, n)) { printf("packets: frame %u status %d\n", k, st); return 1; }
        ok++;
    }
    uint8_t junk[SCX_PACKET_HEADER_LEN] = "SCXP\1";
    if (scx_packet_decoder_push(dec, junk, sizeof junk) != SCX_PACKET_CORRUPT_PACKET || scx_packet_decoder_push(dec, NULL, 0) != SCX_PACKET_ERR) { printf("packets: junk accepted\n"); return 1; }
    if (ok < 16 || waited == 0) { printf("packets: %d ok, %d waited\n", ok, waited); return 1; }
    printf("ok: packets (%d frames, %d waited for a key frame)\n", ok, waited);
    scx_packet_decoder_free(dec);
    scx_packet_encoder_free(enc);
    free(img); free(sent);
    return 0;
}

int main(void) {
    if (packets()) return 1;
    for (uint32_t ch = 1; ch <= 4; ch++)
        if (roundtrip(ch) || sequence(ch, 0) || sequence(ch, 7) || sequence(ch, 60) || webp(ch)) return 1;
    return 0;
}
