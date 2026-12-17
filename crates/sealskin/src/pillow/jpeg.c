/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

/* libjpeg-turbo driven as Pillow drives it (`JpegDecode.c`, `JpegEncode.c`, `ImageFile.load`).
 *
 * The decoder is fed the file 64 KiB at a time through a suspending source, as `ImageFile.load`
 * reads it: whatever libjpeg leaves unread is handed back with the next block, warnings pass in
 * silence, an error is a broken stream, and a file that ends while libjpeg still wants data is
 * truncated. Rows are written straight into the picture, four bytes a pixel: RGBX for a gray or
 * colour file (libjpeg's own expansion of the values Pillow reads as L or RGB) or CMYK, each row as
 * wide as Pillow's own marker walk read, so a narrower frame leaves the rest of the row zero. */

#include <setjmp.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <jpeglib.h>

/* `ImageFile.MAXBLOCK`, the bytes `load` reads at a time. */
#define BLOCK 65536

enum { DONE = 0, BROKEN = 1, TRUNCATED = 2 };

struct failure {
  struct jpeg_error_mgr pub;
  jmp_buf jump;
};

struct source {
  struct jpeg_source_mgr pub;
  long skip;
};

static void stub(j_decompress_ptr cinfo) { (void)cinfo; }

static boolean suspend(j_decompress_ptr cinfo) {
  (void)cinfo;
  return FALSE;
}

static void skip_input(j_decompress_ptr cinfo, long count) {
  struct source *source = (struct source *)cinfo->src;
  if (count > (long)source->pub.bytes_in_buffer) {
    source->skip = count - (long)source->pub.bytes_in_buffer;
    source->pub.next_input_byte += source->pub.bytes_in_buffer;
    source->pub.bytes_in_buffer = 0;
  } else {
    source->pub.bytes_in_buffer -= (size_t)count;
    source->pub.next_input_byte += count;
    source->skip = 0;
  }
}

static void fail(j_common_ptr cinfo) { longjmp(((struct failure *)cinfo->err)->jump, 1); }

static void quiet(j_common_ptr cinfo) { (void)cinfo; }

/* Decode `data` into `pixels`, `width` by `height` at four bytes a pixel, as RGBX or (`cmyk`) as
 * CMYK as libjpeg writes it. DONE, BROKEN, or TRUNCATED. */
int sealskin_jpeg_decode(const unsigned char *data, size_t size, int cmyk, unsigned width,
                         unsigned height, unsigned char *pixels) {
  struct jpeg_decompress_struct cinfo;
  struct failure failure;
  struct source source;
  volatile size_t consumed = 0, fed = 0;
  volatile unsigned row = 0;
  volatile int state = 1;
  size_t stride = (size_t)width * 4;

  memset(&cinfo, 0, sizeof cinfo);
  cinfo.err = jpeg_std_error(&failure.pub);
  failure.pub.error_exit = fail;
  failure.pub.output_message = quiet;
  if (setjmp(failure.jump)) {
    jpeg_destroy_decompress(&cinfo);
    return BROKEN;
  }
  jpeg_create_decompress(&cinfo);
  memset(&source, 0, sizeof source);
  source.pub.init_source = stub;
  source.pub.fill_input_buffer = suspend;
  source.pub.skip_input_data = skip_input;
  source.pub.resync_to_restart = jpeg_resync_to_restart;
  source.pub.term_source = stub;
  cinfo.src = &source.pub;

  for (;;) {
    size_t block = size - fed < BLOCK ? size - fed : BLOCK;
    int ok;
    if (block == 0) {
      jpeg_destroy_decompress(&cinfo);
      return TRUNCATED;
    }
    fed += block;
    const unsigned char *buffer = data + consumed;
    source.pub.next_input_byte = buffer;
    source.pub.bytes_in_buffer = fed - consumed;
    if (source.skip > 0) {
      skip_input(&cinfo, source.skip);
      if (source.skip > 0) {
        consumed += (size_t)(source.pub.next_input_byte - buffer);
        continue;
      }
    }
    switch (state) {
    case 1:
      do {
        ok = jpeg_read_header(&cinfo, FALSE);
      } while (ok == JPEG_HEADER_TABLES_ONLY);
      if (ok == JPEG_SUSPENDED)
        break;
      cinfo.out_color_space = cmyk ? JCS_CMYK : JCS_EXT_RGBX;
      state = 2;
      /* fall through */
    case 2:
      if (!jpeg_start_decompress(&cinfo))
        break;
      if (cinfo.output_width > width) {
        jpeg_destroy_decompress(&cinfo);
        return BROKEN;
      }
      state = 3;
      /* fall through */
    case 3:
      ok = 1;
      while (row < height) {
        JSAMPROW rows[1] = {pixels + (size_t)row * stride};
        ok = (int)jpeg_read_scanlines(&cinfo, rows, 1);
        if (ok != 1)
          break;
        row++;
      }
      if (ok != 1)
        break;
      state = 4;
      /* fall through */
    case 4:
      if (!jpeg_finish_decompress(&cinfo) && row < height)
        break;
      jpeg_destroy_decompress(&cinfo);
      return DONE;
    }
    consumed += (size_t)(source.pub.next_input_byte - buffer);
  }
}

/* RGB `pixels` as the baseline JPEG Pillow's `save(..., "JPEG", quality=quality,
 * optimize=True)` writes: libjpeg's defaults (JFIF, 4:2:0, the accurate DCT), its tables scaled
 * to `quality`, optimized Huffman tables. The file is malloc'd into `*out`; 0, or -1 where libjpeg
 * failed. */
int sealskin_jpeg_encode(const unsigned char *pixels, unsigned width, unsigned height, int quality,
                         unsigned char **out, unsigned long *size) {
  struct jpeg_compress_struct cinfo;
  struct failure failure;
  size_t stride = (size_t)width * 3;

  *out = NULL;
  *size = 0;
  memset(&cinfo, 0, sizeof cinfo);
  cinfo.err = jpeg_std_error(&failure.pub);
  failure.pub.error_exit = fail;
  failure.pub.output_message = quiet;
  if (setjmp(failure.jump)) {
    jpeg_destroy_compress(&cinfo);
    free(*out);
    *out = NULL;
    return -1;
  }
  jpeg_create_compress(&cinfo);
  jpeg_mem_dest(&cinfo, out, size);
  cinfo.image_width = width;
  cinfo.image_height = height;
  cinfo.input_components = 3;
  cinfo.in_color_space = JCS_RGB;
  jpeg_set_defaults(&cinfo);
  jpeg_set_quality(&cinfo, quality, TRUE);
  cinfo.smoothing_factor = 0;
  cinfo.optimize_coding = TRUE;
  cinfo.restart_interval = 0;
  cinfo.restart_in_rows = 0;
  jpeg_start_compress(&cinfo, TRUE);
  while (cinfo.next_scanline < cinfo.image_height) {
    JSAMPROW rows[1] = {(JSAMPROW)(pixels + (size_t)cinfo.next_scanline * stride)};
    jpeg_write_scanlines(&cinfo, rows, 1);
  }
  jpeg_finish_compress(&cinfo);
  jpeg_destroy_compress(&cinfo);
  return 0;
}
