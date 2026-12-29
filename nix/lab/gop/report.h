/* SPDX-License-Identifier: MIT */
#pragma once
#include <stdint.h>

/* Two fixed-size little-endian records in a root-only generated initrd file. */
enum { GOP_ENTRY, GOP_INITRD, GOP_STAGES };
enum { GOP_SKIP = 1, GOP_MATCH = 2, GOP_BAND = 4 };

typedef struct {
        uint32_t stage, width, height, elapsed_us, flags;
} GopSample;

_Static_assert(sizeof(GopSample) == 20, "no padding in GOP report");
