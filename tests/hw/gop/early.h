/* SPDX-License-Identifier: MIT */
#pragma once
/* Only the synthetic OVMF image includes this file. Never infer that
 * matching a logo makes a real console safe to cover. */
enum { FRAME_W = 1024, FRAME_H = 768, FRAME_STRIDE = FRAME_W * sizeof(GopPixel) };
static const uint8_t frame_pixels[] = {
#embed "early.bgr0"
};
_Static_assert(sizeof(frame_pixels) == FRAME_H * FRAME_STRIDE, "wrong BGR0 size");

static EFI_GRAPHICS_OUTPUT_PROTOCOL *entry_gop;
static uint32_t entry_mode;
static unsigned writes;
static bool written;

static void early_entry(GopSample *sample) {
        fixture_sample(sample, GOP_ENTRY);
        uint32_t reason;
        entry_gop = gop_console(&reason);
        if (entry_gop)
                entry_mode = entry_gop->Mode->Mode;
}

static EFI_GRAPHICS_OUTPUT_PROTOCOL *early_target(void) {
        uint32_t reason;
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = gop_console(&reason);
        if (!gop || gop != entry_gop || gop->Mode->Mode != entry_mode ||
            gop->Mode->Info->HorizontalResolution != FRAME_W ||
            gop->Mode->Info->VerticalResolution != FRAME_H)
                return NULL;
        return gop;
}

static void early_write(const GopSample *entry, bool splash) {
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = early_target();
        if (!gop || splash || writes || entry->flags != GOP_MATCH ||
            entry->width != FRAME_W || entry->height != FRAME_H)
                return;
        writes++;
        written = gop->Blt(gop, (GopPixel *)frame_pixels, EfiBltBufferToVideo,
                           0, 0, 0, 0, FRAME_W, FRAME_H, FRAME_STRIDE) == EFI_SUCCESS;
}

/* Independent full-image readback at the later initrd hook. Ignore the
 * reserved byte. The original 800x600 fixture must observe no write. */
static bool early_verify(const GopSample *sample) {
        if (sample->width == 800 && sample->height == 600)
                return writes == 0;
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = early_target();
        if (writes != 1 || !written || !gop)
                return false;
        static GopPixel row[FRAME_W];
        for (unsigned y = 0; y < FRAME_H; y++) {
                if (!gop_read(gop, row, 0, y, FRAME_W))
                        return false;
                for (unsigned x = 0; x < FRAME_W; x++)
                        if (memcmp(row + x, frame_pixels + y * FRAME_STRIDE + x * sizeof(GopPixel), 3))
                                return false;
        }
        return true;
}

static void early_initrd(GopSample *sample) {
        fixture_sample(sample, GOP_INITRD);
        if (!early_verify(sample))
                *sample = (GopSample){ .stage = GOP_INITRD, .flags = GOP_SKIP, .reason = GOP_READ };
}
