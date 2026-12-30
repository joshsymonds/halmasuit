/* SPDX-License-Identifier: MIT */
#pragma once
#include <stdint.h>

/* Two fixed-size little-endian records in a root-only generated initrd file. */
enum { GOP_ENTRY, GOP_INITRD, GOP_STAGES };
enum { GOP_SKIP = 1, GOP_MATCH = 2, GOP_BAND = 4, GOP_WRITTEN = 8, GOP_FAILED = 16 };

enum {
        GOP_OK, GOP_ENUMERATION, GOP_UNMARKED, GOP_AMBIGUOUS, GOP_PROTOCOL, GOP_MODE, GOP_DIMENSIONS,
        GOP_ALLOCATE, GOP_MAP, GOP_TABLE, GOP_BITMAP, GOP_READ, GOP_REASONS
};

typedef struct {
        uint32_t stage, width, height, elapsed_us, flags, reason;
} GopSample;

_Static_assert(sizeof(GopSample) == 24, "no padding in GOP report");
