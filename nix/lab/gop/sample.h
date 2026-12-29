/* SPDX-License-Identifier: MIT */
#pragma once
#include "proto/memory-attribute.h"
#include "report.h"
#include "unaligned.h"

enum { GOP_WIDTH = 4096, GOP_HEIGHT = 2160, GOP_LOGO_PIXELS = 1024 * 1024 };

typedef struct {
        const uint8_t *bytes;
        size_t size, stride;
} GopMemoryMap;

/* Only follow firmware pointers within one known RAM descriptor. Firmware
 * tables can be unaligned. Never read a framebuffer address or MMIO. */
static const uint8_t *gop_ram(const GopMemoryMap *map, uint64_t address, size_t length) {
        /* Require a low canonical identity mapping on x64. */
        if (address < 4096 || address >= (1ULL << 47) || length > (1ULL << 47) - address)
                return NULL;
        for (size_t i = 0; i < map->size; i += map->stride) {
                const uint8_t *d = map->bytes + i;
                uint32_t type = unaligned_read_ne32(d);
                if ((unaligned_read_ne64(d + 32) & EFI_MEMORY_RP) ||
                    (type != EfiACPIReclaimMemory && type != EfiACPIMemoryNVS && type != EfiBootServicesData))
                        continue;
                uint64_t start = unaligned_read_ne64(d + 8), pages = unaligned_read_ne64(d + 24);
                if (start % 4096 == 0 && pages <= (UINT64_MAX - start) / 4096 &&
                    address >= start && address + length <= start + pages * 4096)
                        return (const uint8_t *)(uintptr_t)address;
        }
        return NULL;
}

static bool gop_checksum(const uint8_t *p, size_t size) {
        uint8_t sum = 0;
        for (size_t i = 0; i < size; i++)
                sum += p[i];
        return sum == 0;
}

/* ACPI 2+ XSDT only. Refuse duplicate, rotated or undisplayed logos. */
static const uint8_t *gop_bgrt(const GopMemoryMap *map, uint64_t root) {
        const uint8_t *rsdp = gop_ram(map, root, 36);
        if (!rsdp || memcmp(rsdp, "RSD PTR ", 8) || rsdp[15] < 2 ||
            unaligned_read_ne32(rsdp + 20) != 36 || !gop_checksum(rsdp, 20) || !gop_checksum(rsdp, 36))
                return NULL;

        uint64_t address = unaligned_read_ne64(rsdp + 24);
        const uint8_t *xsdt = gop_ram(map, address, 36);
        if (!xsdt || memcmp(xsdt, "XSDT", 4))
                return NULL;
        uint32_t length = unaligned_read_ne32(xsdt + 4);
        if (length < 36 || length > 36 + 256 * 8 || (length - 36) % 8 ||
            !gop_ram(map, address, length) || !gop_checksum(xsdt, length))
                return NULL;

        const uint8_t *bgrt = NULL;
        for (size_t i = 36; i < length; i += 8) {
                address = unaligned_read_ne64(xsdt + i);
                const uint8_t *table = gop_ram(map, address, 36);
                if (!table)
                        return NULL;
                if (memcmp(table, "BGRT", 4))
                        continue;
                if (bgrt || unaligned_read_ne32(table + 4) != 56 || table[8] != 1 ||
                    !gop_ram(map, address, 56) || !gop_checksum(table, 56) ||
                    unaligned_read_ne16(table + 36) != 1 || table[38] != 1 || table[39] != 0)
                        return NULL;
                bgrt = table;
        }
        return bgrt;
}

typedef EFI_GRAPHICS_OUTPUT_BLT_PIXEL GopPixel;

static bool gop_read(EFI_GRAPHICS_OUTPUT_PROTOCOL *gop, GopPixel *row, size_t x, size_t y, size_t width) {
        return gop->Blt(gop, row, EfiBltVideoToBltBuffer, x, y, 0, 0, width, 1, 0) == EFI_SUCCESS;
}

/* BMP with BITMAPINFOHEADER, BI_RGB. Bound both work and row arithmetic
 * before reading any pixels. BLT is always BGRx, regardless of GOP mode. */
static uint32_t gop_compare(EFI_GRAPHICS_OUTPUT_PROTOCOL *gop, GopPixel *row, const GopMemoryMap *map,
                            const uint8_t *bgrt, uint32_t width, uint32_t height, uint32_t *reason) {
        uint64_t address = unaligned_read_ne64(bgrt + 40);
        const uint8_t *bmp = gop_ram(map, address, 54);
        if (!bmp || memcmp(bmp, "BM", 2) || unaligned_read_ne32(bmp + 14) != 40 ||
            unaligned_read_ne16(bmp + 26) != 1 || unaligned_read_ne32(bmp + 30) != 0)
                return GOP_SKIP;
        uint32_t size = unaligned_read_ne32(bmp + 2), offset = unaligned_read_ne32(bmp + 10);
        uint32_t x = unaligned_read_ne32(bgrt + 48), y = unaligned_read_ne32(bgrt + 52);
        uint32_t w = unaligned_read_ne32(bmp + 18), h = unaligned_read_ne32(bmp + 22);
        bool top_down = h > INT32_MAX;
        if (top_down)
                h = 0U - h;
        uint16_t bits = unaligned_read_ne16(bmp + 28);
        if (!width || width > GOP_WIDTH || height < 8 || height > GOP_HEIGHT ||
            !w || !h || w > width || h > height || x > width - w || y > height - h ||
            w * h > GOP_LOGO_PIXELS || (bits != 24 && bits != 32))
                return GOP_SKIP;
        size_t bytes = bits / 8, stride = (w * bytes + 3) & ~(size_t)3;
        if (offset < 54 || offset > size || size > 5 * 1024 * 1024 || stride * h > size - offset ||
            !gop_ram(map, address, size))
                return GOP_SKIP;

        *reason = GOP_READ;
        bool match = true, band = false;
        for (uint32_t i = 0; i < h; i++) {
                if (!gop_read(gop, row, x, y + i, w))
                        return GOP_SKIP;
                const uint8_t *p = bmp + offset + (top_down ? i : h - 1 - i) * stride;
                for (uint32_t j = 0; j < w; j++, p += bytes)
                        if (row[j].Blue != p[0] || row[j].Green != p[1] || row[j].Red != p[2])
                                match = false;
        }
        for (uint32_t i = height - height / 8; i < height; i++) {
                if (!gop_read(gop, row, 0, i, width))
                        return GOP_SKIP;
                for (uint32_t j = 0; j < width; j++) {
                        if (i >= y && i < y + h && j >= x && j < x + w)
                                continue;
                        if (row[j].Blue || row[j].Green || row[j].Red)
                                band = true;
                }
        }
        return (match ? GOP_MATCH : 0U) | (band ? GOP_BAND : 0U);
}
