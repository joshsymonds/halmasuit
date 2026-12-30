/* SPDX-License-Identifier: MIT */
#pragma once
#include "sha256.h"
#include "logo.h"

enum { FRAME_W = 1024, FRAME_H = 768, FRAME_STRIDE = FRAME_W * sizeof(GopPixel) };
static const uint8_t frame_pixels[] = {
#embed "early.bgr0"
};
_Static_assert(sizeof(frame_pixels) == FRAME_H * FRAME_STRIDE, "wrong BGR0 size");

typedef struct {
        EFI_HANDLE device;
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop;
        uint32_t mode;
        EFI_GRAPHICS_OUTPUT_MODE_INFORMATION info;
} EarlyTarget;

static EarlyTarget early_target(void) {
        uint32_t reason;
        EFI_HANDLE device = gop_device(&reason);
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = gop_protocol(device, &reason);
        if (!gop || gop->Mode->Info->HorizontalResolution != FRAME_W ||
            gop->Mode->Info->VerticalResolution != FRAME_H)
                return (EarlyTarget){};
        return (EarlyTarget){ device, gop, gop->Mode->Mode, *gop->Mode->Info };
}

static bool early_same(const EarlyTarget *entry) {
        EarlyTarget now = early_target();
        return entry->gop && now.device == entry->device && now.gop == entry->gop &&
               now.mode == entry->mode && !memcmp(&entry->info, &now.info, sizeof(now.info));
}

/* gop_compare has validated the BMP extent and checked the logo and footer.
 * Reject even one unrelated pixel above the footer. Preserve the entire
 * bottom eighth when occupied, even on a known unattended boot. */
static bool early_background(EFI_GRAPHICS_OUTPUT_PROTOCOL *gop, GopPixel *row,
                             const GopMemoryMap *map, const uint8_t *bgrt) {
        uint64_t address = unaligned_read_ne64(bgrt + 40);
        const uint8_t *bmp = gop_ram(map, address, 54);
        uint32_t size = bmp ? unaligned_read_ne32(bmp + 2) : 0;
        if (gop->Mode->Info->HorizontalResolution != FRAME_W || gop->Mode->Info->VerticalResolution != FRAME_H ||
            size < 54 || size > 5 * 1024 * 1024 || !gop_ram(map, address, size) ||
            unaligned_read_ne32(bgrt + 48) != LOGO_X || unaligned_read_ne32(bgrt + 52) != LOGO_Y ||
            unaligned_read_ne32(bmp + 18) != LOGO_W || unaligned_read_ne32(bmp + 22) != LOGO_H ||
            memcmp(SHA256_DIRECT(bmp, size), expected_logo, SHA256_DIGEST_SIZE))
                return false;
        for (unsigned y = 0; y < FRAME_H - FRAME_H / 8; y++) {
                if (!gop_read(gop, row, 0, y, FRAME_W))
                        return false;
                for (unsigned x = 0; x < FRAME_W; x++) {
                        if (y >= LOGO_Y && y < LOGO_Y + LOGO_H && x >= LOGO_X && x < LOGO_X + LOGO_W)
                                continue;
                        if (row[x].Red || row[x].Green || row[x].Blue)
                                return false;
                }
        }
        return true;
}

static void early_present(const EarlyTarget *target, GopSample *entry, bool eligible) {
        if (!eligible || (entry->flags != GOP_MATCH && entry->flags != (GOP_MATCH | GOP_BAND)) ||
            entry->width != FRAME_W || entry->height != FRAME_H || !early_same(target))
                return;
        GopSample current;
        if (!gop_inspect(&current, GOP_ENTRY, target->gop, early_background) || current.flags != entry->flags ||
            !early_same(target))
                return;

        /* A failed BLT can be partial. Never clear, retry, wait or replay pixels. */
        bool footer = current.flags & GOP_BAND;
        EFI_STATUS status = target->gop->Blt(target->gop, (GopPixel *)frame_pixels, EfiBltBufferToVideo,
                                             0, 0, 0, 0, FRAME_W, footer ? FRAME_H - FRAME_H / 8 : FRAME_H,
                                             FRAME_STRIDE);
        entry->flags |= status == EFI_SUCCESS ? GOP_WRITTEN : GOP_FAILED;
}
