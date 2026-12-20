/* SPDX-License-Identifier: MIT
 * Minimal zero-dependency PNG + zlib/DEFLATE (RFC 1950/1951) decoder for
 * /data/boot/splash.png. Supports non-interlaced 8-bit grayscale, RGB, indexed
 * palette (with optional tRNS), grayscale+alpha, and RGBA images up to 480x360.
 * Returns 0 on success (output pixels are XRGB8888, alpha-composited over bg). */
#ifndef Y2_SPLASH_PNG_H
#define Y2_SPLASH_PNG_H

#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define SPNG_MAX_FILE_BYTES (4u * 1024u * 1024u)
#define SPNG_MAX_W 480u
#define SPNG_MAX_H 360u
#define SPNG_MAX_BITS 15
#define SPNG_MAX_LCODES 288
#define SPNG_MAX_DCODES 32

typedef struct {
    unsigned width;
    unsigned height;
    uint32_t *pixels; /* XRGB8888, width * height */
} spng_image;

typedef struct {
    const uint8_t *in;
    size_t in_len;
    size_t in_pos;
    uint32_t bit_buf;
    int bit_cnt;
    uint8_t *out;
    size_t out_cap;
    size_t out_pos;
} spng_inf;

typedef struct {
    int count[SPNG_MAX_BITS + 1];
    int symbol[SPNG_MAX_LCODES];
    int max_sym;
} spng_huff;

static uint32_t spng_be32(const uint8_t *p) {
    return ((uint32_t)p[0] << 24) | ((uint32_t)p[1] << 16) |
           ((uint32_t)p[2] << 8) | (uint32_t)p[3];
}

static int spng_bits(spng_inf *s, int need) {
    uint32_t val = s->bit_buf;
    while (s->bit_cnt < need) {
        if (s->in_pos >= s->in_len) return -1;
        val |= (uint32_t)s->in[s->in_pos++] << s->bit_cnt;
        s->bit_cnt += 8;
    }
    s->bit_buf = val >> need;
    s->bit_cnt -= need;
    return (int)(val & ((1u << need) - 1u));
}

static int spng_build_huff(spng_huff *h, const int *lengths, int n) {
    int offs[SPNG_MAX_BITS + 1];
    memset(h->count, 0, sizeof(h->count));
    h->max_sym = n;
    for (int i = 0; i < n; i++) {
        if (lengths[i] < 0 || lengths[i] > SPNG_MAX_BITS) return -1;
        h->count[lengths[i]]++;
    }
    if (h->count[0] == n) return 0;
    int left = 1;
    for (int len = 1; len <= SPNG_MAX_BITS; len++) {
        left <<= 1;
        left -= h->count[len];
        if (left < 0) return -1;
    }
    offs[1] = 0;
    for (int len = 1; len < SPNG_MAX_BITS; len++) {
        offs[len + 1] = offs[len] + h->count[len];
    }
    for (int sym = 0; sym < n; sym++) {
        if (lengths[sym] != 0) {
            h->symbol[offs[lengths[sym]]++] = sym;
        }
    }
    return 0;
}

static int spng_decode_sym(spng_inf *s, const spng_huff *h) {
    int code = 0, first = 0, index = 0;
    for (int len = 1; len <= SPNG_MAX_BITS; len++) {
        int b = spng_bits(s, 1);
        if (b < 0) return -1;
        code |= b;
        int cnt = h->count[len];
        if (code - cnt < first) {
            int pos = index + (code - first);
            if (pos < 0 || pos >= h->max_sym) return -1;
            return h->symbol[pos];
        }
        index += cnt;
        first += cnt;
        first <<= 1;
        code <<= 1;
    }
    return -1;
}

static int spng_codes(spng_inf *s, const spng_huff *lcode, const spng_huff *dcode) {
    static const int lbase[29] = {
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31,
        35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258
    };
    static const int lext[29] = {
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2,
        3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0
    };
    static const int dbase[30] = {
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193,
        257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
        8193, 12289, 16385, 24577
    };
    static const int dext[30] = {
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6,
        7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13
    };

    for (;;) {
        int sym = spng_decode_sym(s, lcode);
        if (sym < 0) return -1;
        if (sym < 256) {
            if (s->out_pos >= s->out_cap) return -1;
            s->out[s->out_pos++] = (uint8_t)sym;
        } else if (sym == 256) {
            return 0;
        } else {
            sym -= 257;
            if (sym < 0 || sym >= 29) return -1;
            int ex = lext[sym];
            int eb = ex ? spng_bits(s, ex) : 0;
            if (eb < 0) return -1;
            size_t len = (size_t)(lbase[sym] + eb);
            int dsym = spng_decode_sym(s, dcode);
            if (dsym < 0 || dsym >= 30) return -1;
            int dex = dext[dsym];
            int db = dex ? spng_bits(s, dex) : 0;
            if (db < 0) return -1;
            size_t dist = (size_t)(dbase[dsym] + db);
            if (dist == 0 || dist > s->out_pos || s->out_pos + len > s->out_cap) return -1;
            for (size_t i = 0; i < len; i++) {
                s->out[s->out_pos] = s->out[s->out_pos - dist];
                s->out_pos++;
            }
        }
    }
}

static int spng_zlib_inflate(const uint8_t *in, size_t in_len, uint8_t *out, size_t out_cap, size_t *out_len) {
    if (in_len < 6) return -1;
    uint8_t cmf = in[0], flg = in[1];
    if ((cmf & 0x0f) != 8 || (cmf >> 4) > 7) return -1;
    if (((unsigned)cmf * 256u + flg) % 31u != 0) return -1;
    if (flg & 0x20) return -1; /* preset dictionary not supported */

    spng_inf s = {
        .in = in + 2,
        .in_len = in_len - 2,
        .out = out,
        .out_cap = out_cap
    };
    int last = 0;
    while (!last) {
        last = spng_bits(&s, 1);
        int type = spng_bits(&s, 2);
        if (last < 0 || type < 0) return -1;
        if (type == 0) {
            s.bit_buf = 0;
            s.bit_cnt = 0;
            if (s.in_pos + 4 > s.in_len) return -1;
            size_t len = (size_t)s.in[s.in_pos] | ((size_t)s.in[s.in_pos + 1] << 8);
            size_t nlen = (size_t)s.in[s.in_pos + 2] | ((size_t)s.in[s.in_pos + 3] << 8);
            s.in_pos += 4;
            if ((len ^ 0xffffu) != nlen) return -1;
            if (s.in_pos + len > s.in_len || s.out_pos + len > s.out_cap) return -1;
            memcpy(s.out + s.out_pos, s.in + s.in_pos, len);
            s.in_pos += len;
            s.out_pos += len;
        } else if (type == 1) {
            int llen[SPNG_MAX_LCODES], dlen[SPNG_MAX_DCODES];
            for (int i = 0; i < 144; i++) llen[i] = 8;
            for (int i = 144; i < 256; i++) llen[i] = 9;
            for (int i = 256; i < 280; i++) llen[i] = 7;
            for (int i = 280; i < 288; i++) llen[i] = 8;
            for (int i = 0; i < 32; i++) dlen[i] = 5;
            spng_huff lc, dc;
            if (spng_build_huff(&lc, llen, 288) || spng_build_huff(&dc, dlen, 32)) return -1;
            if (spng_codes(&s, &lc, &dc)) return -1;
        } else if (type == 2) {
            static const int order[19] = {
                16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15
            };
            int nlen = spng_bits(&s, 5);
            int ndist = spng_bits(&s, 5);
            int ncode = spng_bits(&s, 4);
            if (nlen < 0 || ndist < 0 || ncode < 0) return -1;
            nlen += 257;
            ndist += 1;
            ncode += 4;
            if (nlen > 286 || ndist > 30) return -1;
            int clen[19];
            memset(clen, 0, sizeof(clen));
            for (int i = 0; i < ncode; i++) {
                int v = spng_bits(&s, 3);
                if (v < 0) return -1;
                clen[order[i]] = v;
            }
            spng_huff cc;
            if (spng_build_huff(&cc, clen, 19)) return -1;
            int lengths[SPNG_MAX_LCODES + SPNG_MAX_DCODES];
            memset(lengths, 0, sizeof(lengths));
            int idx = 0, total = nlen + ndist;
            while (idx < total) {
                int sym = spng_decode_sym(&s, &cc);
                if (sym < 0) return -1;
                if (sym < 16) {
                    lengths[idx++] = sym;
                } else {
                    int rep = 0, val = 0;
                    if (sym == 16) {
                        if (idx == 0) return -1;
                        val = lengths[idx - 1];
                        int b = spng_bits(&s, 2);
                        if (b < 0) return -1;
                        rep = 3 + b;
                    } else if (sym == 17) {
                        int b = spng_bits(&s, 3);
                        if (b < 0) return -1;
                        rep = 3 + b;
                    } else {
                        int b = spng_bits(&s, 7);
                        if (b < 0) return -1;
                        rep = 11 + b;
                    }
                    if (idx + rep > total) return -1;
                    while (rep-- > 0) lengths[idx++] = val;
                }
            }
            spng_huff lc, dc;
            if (spng_build_huff(&lc, lengths, nlen) || spng_build_huff(&dc, lengths + nlen, ndist))
                return -1;
            if (spng_codes(&s, &lc, &dc)) return -1;
        } else {
            return -1;
        }
    }
    *out_len = s.out_pos;
    return 0;
}

static uint8_t spng_paeth(uint8_t a, uint8_t b, uint8_t c) {
    int p = (int)a + (int)b - (int)c;
    int pa = p > (int)a ? p - (int)a : (int)a - p;
    int pb = p > (int)b ? p - (int)b : (int)b - p;
    int pc = p > (int)c ? p - (int)c : (int)c - p;
    if (pa <= pb && pa <= pc) return a;
    if (pb <= pc) return b;
    return c;
}

static uint32_t spng_blend(uint8_t r, uint8_t g, uint8_t b, uint8_t a, uint32_t bg) {
    if (a == 255) return ((uint32_t)r << 16) | ((uint32_t)g << 8) | b;
    if (a == 0) return bg & 0x00ffffffu;
    unsigned br = (bg >> 16) & 0xffu, bgg = (bg >> 8) & 0xffu, bb = bg & 0xffu;
    unsigned rr = ((unsigned)r * a + br * (255u - a) + 127u) / 255u;
    unsigned gg = ((unsigned)g * a + bgg * (255u - a) + 127u) / 255u;
    unsigned bbb = ((unsigned)b * a + bb * (255u - a) + 127u) / 255u;
    return (rr << 16) | (gg << 8) | bbb;
}

static void spng_free(spng_image *img) {
    free(img->pixels);
    img->pixels = NULL;
    img->width = 0;
    img->height = 0;
}

static int spng_decode(const uint8_t *buf, size_t len, uint32_t bg, spng_image *out) {
    static const uint8_t sig[8] = {0x89, 'P', 'N', 'G', '\r', '\n', 0x1a, '\n'};
    memset(out, 0, sizeof(*out));
    if (len < 33 || memcmp(buf, sig, 8) != 0) return -1;

    uint32_t w = 0, h = 0;
    uint8_t bit_depth = 0, color_type = 0;
    bool have_ihdr = false, have_iend = false;
    uint8_t plte[256 * 3];
    size_t plte_entries = 0;
    uint8_t trns[256];
    memset(trns, 255, sizeof(trns));
    uint8_t *idat = NULL;
    size_t idat_len = 0, idat_cap = 0;
    uint8_t *raw = NULL;
    int rc = -1;

    size_t pos = 8;
    while (pos + 12 <= len) {
        uint32_t clen = spng_be32(buf + pos);
        const uint8_t *ctype = buf + pos + 4;
        pos += 8;
        if (clen > len - pos - 4) goto done;
        const uint8_t *cdata = buf + pos;
        pos += clen + 4; /* skip CRC */

        if (!memcmp(ctype, "IHDR", 4)) {
            if (have_ihdr || clen != 13) goto done;
            w = spng_be32(cdata);
            h = spng_be32(cdata + 4);
            bit_depth = cdata[8];
            color_type = cdata[9];
            uint8_t comp = cdata[10], filt = cdata[11], interlace = cdata[12];
            if (w == 0 || h == 0 || w > SPNG_MAX_W || h > SPNG_MAX_H) goto done;
            if (bit_depth != 8 || comp != 0 || filt != 0 || interlace != 0) goto done;
            if (color_type != 0 && color_type != 2 && color_type != 3 &&
                color_type != 4 && color_type != 6) goto done;
            have_ihdr = true;
        } else if (!memcmp(ctype, "PLTE", 4)) {
            if (clen == 0 || (clen % 3) != 0 || clen > 768) goto done;
            memcpy(plte, cdata, clen);
            plte_entries = clen / 3;
        } else if (!memcmp(ctype, "tRNS", 4)) {
            if (color_type == 3 && clen <= 256) {
                memcpy(trns, cdata, clen);
            }
        } else if (!memcmp(ctype, "IDAT", 4)) {
            if (!have_ihdr) goto done;
            if (clen > SPNG_MAX_FILE_BYTES - idat_len) goto done;
            size_t need = idat_len + clen;
            if (need > idat_cap) {
                size_t ncap = idat_cap ? idat_cap * 2 : 4096;
                while (ncap < need) ncap *= 2;
                if (ncap > SPNG_MAX_FILE_BYTES * 2) goto done;
                uint8_t *tmp = realloc(idat, ncap);
                if (!tmp) goto done;
                idat = tmp;
                idat_cap = ncap;
            }
            memcpy(idat + idat_len, cdata, clen);
            idat_len += clen;
        } else if (!memcmp(ctype, "IEND", 4)) {
            have_iend = true;
            break;
        }
    }

    if (!have_ihdr || !have_iend || !idat_len) goto done;
    if (color_type == 3 && plte_entries == 0) goto done;

    size_t bpp = (color_type == 0) ? 1 :
                 (color_type == 2) ? 3 :
                 (color_type == 3) ? 1 :
                 (color_type == 4) ? 2 : 4;
    size_t stride = (size_t)w * bpp;
    size_t raw_cap = (size_t)h * (stride + 1);
    raw = malloc(raw_cap);
    if (!raw) goto done;

    size_t raw_len = 0;
    if (spng_zlib_inflate(idat, idat_len, raw, raw_cap, &raw_len) || raw_len != raw_cap) goto done;

    for (unsigned y = 0; y < h; y++) {
        uint8_t *row = raw + (size_t)y * (stride + 1) + 1;
        uint8_t *prev = y ? (raw + (size_t)(y - 1) * (stride + 1) + 1) : NULL;
        uint8_t f = raw[(size_t)y * (stride + 1)];
        if (f > 4) goto done;
        for (size_t x = 0; x < stride; x++) {
            uint8_t a = (x >= bpp) ? row[x - bpp] : 0;
            uint8_t b = prev ? prev[x] : 0;
            uint8_t c = (prev && x >= bpp) ? prev[x - bpp] : 0;
            if (f == 1) row[x] = (uint8_t)(row[x] + a);
            else if (f == 2) row[x] = (uint8_t)(row[x] + b);
            else if (f == 3) row[x] = (uint8_t)(row[x] + ((unsigned)a + b) / 2u);
            else if (f == 4) row[x] = (uint8_t)(row[x] + spng_paeth(a, b, c));
        }
    }

    uint32_t *pixels = malloc((size_t)w * h * sizeof(uint32_t));
    if (!pixels) goto done;
    for (unsigned y = 0; y < h; y++) {
        const uint8_t *row = raw + (size_t)y * (stride + 1) + 1;
        uint32_t *dst = pixels + (size_t)y * w;
        for (unsigned x = 0; x < w; x++) {
            const uint8_t *px = row + (size_t)x * bpp;
            if (color_type == 0) {
                dst[x] = spng_blend(px[0], px[0], px[0], 255, bg);
            } else if (color_type == 2) {
                dst[x] = spng_blend(px[0], px[1], px[2], 255, bg);
            } else if (color_type == 3) {
                uint8_t idx = px[0];
                if (idx >= plte_entries) { free(pixels); goto done; }
                dst[x] = spng_blend(plte[idx * 3], plte[idx * 3 + 1], plte[idx * 3 + 2], trns[idx], bg);
            } else if (color_type == 4) {
                dst[x] = spng_blend(px[0], px[0], px[0], px[1], bg);
            } else {
                dst[x] = spng_blend(px[0], px[1], px[2], px[3], bg);
            }
        }
    }

    out->width = w;
    out->height = h;
    out->pixels = pixels;
    rc = 0;

done:
    free(idat);
    free(raw);
    return rc;
}

static int spng_load_file(const char *path, uint32_t bg, spng_image *out) {
    memset(out, 0, sizeof(*out));
    int fd = open(path, O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) return -1;
    struct stat st;
    if (fstat(fd, &st) || !S_ISREG(st.st_mode) || st.st_size <= 0 ||
        (uint64_t)st.st_size > SPNG_MAX_FILE_BYTES) {
        close(fd);
        return -1;
    }
    size_t len = (size_t)st.st_size;
    uint8_t *buf = malloc(len);
    if (!buf) { close(fd); return -1; }
    size_t got = 0;
    while (got < len) {
        ssize_t n = read(fd, buf + got, len - got);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) { free(buf); close(fd); return -1; }
        got += (size_t)n;
    }
    close(fd);
    int rc = spng_decode(buf, len, bg, out);
    free(buf);
    return rc;
}

#endif /* Y2_SPLASH_PNG_H */
