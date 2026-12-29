/* SCX: fast lossless codec for screenshots. BSD-3-Clause. */
#ifndef SCX_H
#define SCX_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Threads: any function may be called from any thread, but an encoder or decoder handle is for one
   thread at a time, up to the end of your use of a frame it lent you. Use a lock, or one handle per
   thread.
   Everything an SCX encoder returns has been decoded again and compared with its pixels. */

#define SCX_OK 0
#define SCX_ERR_ARG 1      /* bad argument */
#define SCX_ERR_CORRUPT 2  /* not an SCX file, truncated, or checksum mismatch */
#define SCX_ERR_INTERNAL 3 /* bug: please report */
#define SCX_END 4          /* scx_seq_decoder_next: no more frames */

typedef struct ScxEncodeOptions {
    uint32_t threads; /* worker threads; output is identical for any value. 0 = 1 */
    uint32_t level;   /* effort 0 (fastest) to 9 (smallest), default 5 */
    uint32_t photo;   /* 1 = photo tiles on (default), 0 = off */
} ScxEncodeOptions;

ScxEncodeOptions scx_encode_options_default(void);
/* Borrow count immutable packed RGB buffers until return. Free output with scx_free. */
int scx_rgb_batch(const uint8_t *const *frames, uint32_t count, uint32_t width,
                  uint32_t height, uint32_t group, const ScxEncodeOptions *opt,
                  uint8_t **out, size_t *len);

/* Encode 8-bit pixels: channels = 1 gray, 2 gray+alpha, 3 RGB, 4 RGBA (interleaved),
   rows `stride` bytes apart (stride >= channels*width). opt may be NULL.
   On success *out and *out_len hold the file: free with scx_free. */
int scx_encode(const uint8_t *px, uint32_t width, uint32_t height, uint32_t channels, size_t stride,
               const ScxEncodeOptions *opt, uint8_t **out, size_t *out_len);

/* Encode 8-bit pixels (as scx_encode) as a standard lossless WebP file, readable by any WebP
   decoder and browser. level 0 (fastest) to 4 (smallest); 1 = about libwebp's default size
   at 3x its speed. threads 0 = 1. Width and height at most 16384. Free *out with scx_free. */
int scx_webp_encode(const uint8_t *px, uint32_t width, uint32_t height, uint32_t channels, size_t stride,
                    uint32_t level, uint32_t threads, uint8_t **out, size_t *out_len);

/* Read width, height and channels from the header only. Use it to refuse oversized images
   before scx_decode: a small file can describe a large flat image. */
int scx_info(const uint8_t *data, size_t len, uint32_t *width, uint32_t *height, uint32_t *channels);

/* Decode to packed pixels (channels*width bytes per row; channels as stored in the file).
   Free *px with scx_free. */
int scx_decode(const uint8_t *data, size_t len, uint32_t threads,
               uint8_t **px, size_t *px_len, uint32_t *width, uint32_t *height, uint32_t *channels);

void scx_free(uint8_t *p, size_t len);

/* ---- Screenshot sequences (SCXQ) --------------------------------------------------------
   Frames of one size and channel count. Each frame is coded against the previous one; a key
   frame every key_interval frames bounds how far back a random access must decode.
   Typical use: an agent or recorder adds each screenshot as it is taken, then writes the file. */

typedef struct ScxSeqEncoder ScxSeqEncoder;

/* key_interval 0 = 60. opt may be NULL. On success *enc holds the encoder. */
int scx_seq_encoder_new(uint32_t width, uint32_t height, uint32_t channels, uint32_t key_interval,
                        const ScxEncodeOptions *opt, ScxSeqEncoder **enc);

/* Group mode, for storing finished runs: up to `group` frames (0 = 60) are held and coded
   together, so each can copy from all the others before it. Smaller files; the group's pixels
   stay in memory (60 frames of 1080p RGB: 373 MB) in the encoder, and a frame decodes only
   after the frames of its group before it. The decoder holds one frame and what the later
   frames changed in it; for a group of screenshots with few colours, and after
   scx_seq_decoder_take_group, the whole group. Fewer frames per group are used when `group` of them do
   not fit in one block (65535 rows, 2^28 pixels). Same functions from here on. */
int scx_seq_encoder_new_grouped(uint32_t width, uint32_t height, uint32_t channels, uint32_t group,
                                const ScxEncodeOptions *opt, ScxSeqEncoder **enc);

/* Add the next frame (rows `stride` bytes apart, stride >= channels*width). It is coded now
   (group mode: when its group is full, or at finish); the encoder keeps a copy. */
int scx_seq_encoder_add(ScxSeqEncoder *enc, const uint8_t *px, size_t stride);

/* Write the file to *out / *out_len (free with scx_free). Frees the encoder in all cases. */
int scx_seq_encoder_finish(ScxSeqEncoder *enc, uint8_t **out, size_t *out_len);

/* The same for a group-mode encoder, but the file is an archive (SCXA): every group carries its number,
   its frame numbers and checksums, so scx_recover saves all intact groups when a part of the file is
   damaged. 128 bytes larger for one group, 92 more for each further one. Versions up to 0.5.1
   cannot read it. The scx_seq_decoder functions below read both. */
int scx_seq_encoder_finish_archive(ScxSeqEncoder *enc, uint8_t **out, size_t *out_len);

/* Group mode, for long recordings: call this after every add. When that add completed a group, *out is the coded
   group (free with scx_free) and the encoder no longer holds it; else *out is NULL and *out_len 0. Store the groups
   in order. The two finish functions then return the file without these groups, and they belong in it like this:
     scx_seq_encoder_finish:         the first 16 + 4 * g bytes (g = frames / group, rounded up), the stored groups, the rest
     scx_seq_encoder_finish_archive: before each stored group the next 48 bytes, then the rest
   The result is the same file, byte for byte. (group is bytes 8 to 11 of the first: fewer than asked for when a
   block cannot hold that many.) */
int scx_seq_encoder_take_group(ScxSeqEncoder *enc, uint8_t **out, size_t *out_len);

/* Free an encoder without writing the file. NULL is ignored. */
void scx_seq_encoder_free(ScxSeqEncoder *enc);

typedef struct ScxSeqDecoder ScxSeqDecoder;

/* Open a sequence held in memory. `data` must stay valid and unchanged until
   scx_seq_decoder_free. Gives the frame count and the size of every frame: check it before
   decoding untrusted input. A group-mode file can decode a whole group at once: up to 65535 rows
   and 2^28 pixels, whatever the frame size. */
int scx_seq_decoder_new(const uint8_t *data, size_t len, uint32_t threads, ScxSeqDecoder **dec,
                        uint32_t *frames, uint32_t *width, uint32_t *height, uint32_t *channels);

/* Next frame: the first after open, frame k+1 after scx_seq_decoder_frame(k). *px holds
   channels*width bytes per row, is owned by the decoder and valid until its next call.
   Returns SCX_END after the last frame. */
int scx_seq_decoder_next(ScxSeqDecoder *dec, const uint8_t **px, size_t *px_len);

/* Frame k (0-based): decodes from the nearest earlier key frame, or on from the current frame
   when that is closer. *px as for scx_seq_decoder_next. */
int scx_seq_decoder_frame(ScxSeqDecoder *dec, uint32_t k, const uint8_t **px, size_t *px_len);
/* The frames decoded together with frame k: the first, how many, *present = 1. A recovered archive can lack
   frames; scx_seq_decoder_frame then fails for them, and this gives the gap around k and *present = 0.
   SCX_END when k is after the last frame. */
int scx_seq_decoder_span(const ScxSeqDecoder *dec, uint32_t k, uint32_t *first, uint32_t *frames, int *present);
/* Group mode only. k must start a group. Caller owns packed pixels until
   scx_free(*px, *px_len). Invalidates earlier borrowed frame pointers. */
int scx_seq_decoder_take_group(ScxSeqDecoder *dec, uint32_t k, uint8_t **px, size_t *px_len);

/* NULL is ignored. */
void scx_seq_decoder_free(ScxSeqDecoder *dec);

/* ---- Recovery --------------------------------------------------------------------------
   Find the intact groups of a damaged, cut or half-written archive (scx_seq_encoder_finish_archive). `data` is only
   read. A group counts as intact when the checksums of its header and payload are right, it belongs to this
   archive, and it decodes. *report is JSON (UTF-8, *report_len bytes, no NUL at the end): recovered groups and
   frames, missing frames, damaged places, percent. *archive is a new archive of the intact groups, or NULL
   when there is none; the frames keep their numbers, and the missing ones stay missing. Pass NULL for both
   `archive` and `archive_len` for the report alone. Free both with scx_free. Groups with more than max_pixels
   pixels (0 = 2^28) are not decoded and count as missing. SCX_OK also when nothing could be saved. */
int scx_recover(const uint8_t *data, size_t len, uint32_t threads, size_t max_pixels,
                uint8_t **report, size_t *report_len, uint8_t **archive, size_t *archive_len);

/* ---- Live streams ----------------------------------------------------------------------
   Frame in, coded frame out (send each as it is coded); nothing is kept but the previous frame.
   Decode the frames in order (scx-wasm in browsers). A key frame comes every key_interval
   frames, or when force_key is set (e.g. when a viewer joins or after it dropped frames). */

typedef struct ScxStreamEncoder ScxStreamEncoder;

/* key_interval 0 = 60. opt may be NULL. */
int scx_stream_encoder_new(uint32_t width, uint32_t height, uint32_t channels, uint32_t key_interval,
                           const ScxEncodeOptions *opt, ScxStreamEncoder **enc);

/* Code the next frame (rows `stride` bytes apart). *frame is owned by the encoder and valid
   until its next call; *is_key = 1 for a key frame. */
int scx_stream_encoder_encode(ScxStreamEncoder *enc, const uint8_t *px, size_t stride, int force_key,
                              const uint8_t **frame, size_t *frame_len, int *is_key);

/* NULL is ignored. */
void scx_stream_encoder_free(ScxStreamEncoder *enc);

/* ---- Stream packets (SCXP, STREAM_PROTOCOL.md) ---------------------------------------------
   A live stream over a network that may drop, repeat, reorder or damage messages. The encoder
   wraps each coded frame in a 60-byte header; the decoder gives a frame only when it is exactly
   the sender's, and says why not otherwise. One packet = one message of your transport (WebSocket
   binary message, WebTransport datagram, ...); sending it is yours. */

#define SCX_PACKET_OK 0                  /* decoded and verified: a new frame */
#define SCX_PACKET_NEED_KEYFRAME 1       /* a packet is missing, or no key frame yet: ask the sender for one */
#define SCX_PACKET_DUPLICATE 2           /* the last packet again; dropped */
#define SCX_PACKET_OUT_OF_ORDER 3        /* older than one already received; dropped */
#define SCX_PACKET_CORRUPT_PACKET 4      /* not a packet, truncated, or checksum mismatch; dropped */
#define SCX_PACKET_INVALID_REFERENCE 5   /* intact delta, but not for the frame the decoder holds: ask for a key frame */
#define SCX_PACKET_UNSUPPORTED_VERSION 6 /* dropped */
#define SCX_PACKET_WRONG_STREAM 7        /* from another stream; dropped */
#define SCX_PACKET_TOO_LARGE 8           /* frame over the decoder's max_pixels; dropped */
#define SCX_PACKET_ERR (-1)              /* not a status: NULL argument or a bug, see scx_last_error */

#define SCX_PACKET_HEADER_LEN 60

typedef struct ScxPacketInfo {
    uint64_t stream_id;
    uint64_t seq;
    uint64_t ref_seq;     /* the frame a delta was coded against (key frame: seq) */
    uint32_t width, height, channels;
    uint32_t key;         /* 1 = key frame */
    uint32_t payload_len; /* the coded SCX7 frame after the header */
} ScxPacketInfo;

/* Check a packet (framing, fields, checksum) without decoding it; fills *info (may be NULL) on
   SCX_PACKET_OK. Returns a packet status. For relays that route by stream id. */
int scx_packet_info(const uint8_t *packet, size_t len, ScxPacketInfo *info);

typedef struct ScxPacketEncoder ScxPacketEncoder;

/* stream_id names this run of the encoder: use a new (random) one whenever an encoder starts.
   key_interval 0 = 60. opt may be NULL. */
int scx_packet_encoder_new(uint64_t stream_id, uint32_t key_interval, const ScxEncodeOptions *opt,
                           ScxPacketEncoder **enc);

/* Code the next frame (rows `stride` bytes apart) into a packet: *packet is owned by the encoder
   and valid until its next call. A key frame when force_key is set (a receiver asked), every
   key_interval frames, and whenever width, height or channels differ from the frame before.
   is_key may be NULL. Returns SCX_OK or SCX_ERR_*. */
int scx_packet_encoder_encode(ScxPacketEncoder *enc, const uint8_t *px, uint32_t width, uint32_t height,
                              uint32_t channels, size_t stride, int force_key,
                              const uint8_t **packet, size_t *packet_len, int *is_key);

/* NULL is ignored. */
void scx_packet_encoder_free(ScxPacketEncoder *enc);

typedef struct ScxPacketDecoder ScxPacketDecoder;

/* Frames over max_pixels (0 = 2^26) are refused. The decoder holds at most two frames (its
   reference and the one being decoded) and queues nothing. It follows the stream of the first key
   frame, and a new stream when a key frame of one arrives (the sender restarted). */
int scx_packet_decoder_new(uint64_t max_pixels, uint32_t threads, ScxPacketDecoder **dec);

/* Decode only this stream: packets of any other return SCX_PACKET_WRONG_STREAM. */
void scx_packet_decoder_pin(ScxPacketDecoder *dec, uint64_t stream_id);

/* Take one packet (one whole message). Returns a packet status. Only SCX_PACKET_OK changes the
   frame; SCX_PACKET_NEED_KEYFRAME and SCX_PACKET_INVALID_REFERENCE mean nothing will decode until
   a key frame arrives. */
int scx_packet_decoder_push(ScxPacketDecoder *dec, const uint8_t *packet, size_t len);

/* The last verified frame, channels*width bytes per row. *px is the decoder's reference frame,
   lent read-only: valid until the next push that returns SCX_PACKET_OK, or free. Do not write to
   it; copy it to change it. info may be NULL (ref_seq and payload_len are 0 here).
   Returns SCX_END before the first frame. */
int scx_packet_decoder_frame(const ScxPacketDecoder *dec, const uint8_t **px, size_t *px_len,
                             ScxPacketInfo *info);

/* 1 while the decoder waits for a key frame. */
int scx_packet_decoder_needs_keyframe(const ScxPacketDecoder *dec);

/* Forget the stream position and the reference, e.g. after connecting to another source. */
void scx_packet_decoder_reset(ScxPacketDecoder *dec);

/* NULL is ignored. */
void scx_packet_decoder_free(ScxPacketDecoder *dec);

/* Message for the last error on this thread; valid until the next SCX call on this thread. */
const char *scx_last_error(void);

#ifdef __cplusplus
}
#endif
#endif
