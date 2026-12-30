/* SPDX-License-Identifier: MIT */
#pragma once
#include "proto/device-path.h"
#include "proto/graphics-output.h"
#include "ticks.h"
#include "sample.h"

#define GOP_ACPI_GUID GUID_DEF(0x8868e871, 0xe4f1, 0x11d3, 0xbc, 0x22, 0x00, 0x80, 0xc7, 0x3c, 0x88, 0x81)

static const void *gop_root(void) {
        const void *root = NULL;
        if (!ST->ConfigurationTable || ST->NumberOfTableEntries > 256)
                return NULL;
        for (size_t i = 0; i < ST->NumberOfTableEntries; i++) {
                if (!efi_guid_equal(&ST->ConfigurationTable[i].VendorGuid, MAKE_GUID_PTR(GOP_ACPI)))
                        continue;
                if (root || !ST->ConfigurationTable[i].VendorTable)
                        return NULL;
                root = ST->ConfigurationTable[i].VendorTable;
        }
        return root;
}

#define GOP_CONOUT_GUID GUID_DEF(0xd3b36f2c, 0xd551, 0x11d4, 0x9a, 0x46, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d)

static EFI_HANDLE gop_device(uint32_t *reason) {
        EFI_HANDLE handles[16], console = ST->ConsoleOutHandle;
        size_t size = sizeof(handles);
        *reason = GOP_ENUMERATION;
        if (!console || BS->LocateHandle(ByProtocol, MAKE_GUID_PTR(EFI_GRAPHICS_OUTPUT_PROTOCOL),
                                         NULL, &size, handles) != EFI_SUCCESS ||
            !size || size > sizeof(handles) || size % sizeof(EFI_HANDLE))
                return NULL;

        size_t count = size / sizeof(EFI_HANDLE);
        if (count == 1 && handles[0] == console)
                return console;

        /* EDK II exposes the pathless console splitter and its backing GOP. */
        if (count == 2 && (handles[0] == console || handles[1] == console)) {
                EFI_HANDLE other = handles[handles[0] == console ? 1 : 0];
                void *path = NULL;
                if (other && BS->HandleProtocol(console, MAKE_GUID_PTR(EFI_DEVICE_PATH_PROTOCOL), &path) == EFI_UNSUPPORTED &&
                    BS->HandleProtocol(other, MAKE_GUID_PTR(EFI_DEVICE_PATH_PROTOCOL), &path) == EFI_SUCCESS && path)
                        return console;
        }

        /* The text console need not itself offer GOP. Require exactly one
         * GOP marked as a console output device, independent of handle order. */
        EFI_HANDLE chosen = NULL;
        *reason = GOP_UNMARKED;
        for (size_t i = 0; i < count; i++) {
                void *marker = NULL;
                if (!handles[i])
                        return NULL;
                EFI_STATUS status = BS->HandleProtocol(handles[i], MAKE_GUID_PTR(GOP_CONOUT), &marker);
                if (status == EFI_UNSUPPORTED)
                        continue;
                if (status != EFI_SUCCESS || chosen) {
                        *reason = GOP_AMBIGUOUS;
                        return NULL;
                }
                chosen = handles[i];
        }
        return chosen;
}

static EFI_GRAPHICS_OUTPUT_PROTOCOL *gop_protocol(EFI_HANDLE device, uint32_t *reason) {
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = NULL;
        if (!device)
                return NULL;
        *reason = GOP_PROTOCOL;
        if (BS->HandleProtocol(device, MAKE_GUID_PTR(EFI_GRAPHICS_OUTPUT_PROTOCOL), (void **)&gop) != EFI_SUCCESS ||
            !gop || !gop->Blt || !gop->Mode || !gop->Mode->Info)
                return NULL;
        *reason = GOP_MODE;
        if (gop->Mode->Mode >= gop->Mode->MaxMode || gop->Mode->SizeOfInfo < sizeof(*gop->Mode->Info) ||
            gop->Mode->Info->Version != 0 || gop->Mode->Info->PixelFormat >= PixelFormatMax)
                return NULL;
        return gop;
}

typedef struct {
        GopPixel row[GOP_WIDTH];
        uint64_t descriptors[8192];
} GopScratch;

typedef bool (*GopCheck)(EFI_GRAPHICS_OUTPUT_PROTOCOL *, GopPixel *, const GopMemoryMap *, const uint8_t *);

static bool gop_inspect(GopSample *result, uint32_t stage, EFI_GRAPHICS_OUTPUT_PROTOCOL *required, GopCheck check) {
        bool accepted = false;
        uint64_t start = time_usec();
        *result = (GopSample){ .stage = stage, .flags = GOP_SKIP };
        EFI_HANDLE device = gop_device(&result->reason);
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = gop_protocol(device, &result->reason);
        GopScratch *scratch = NULL;
        if (!gop || (required && gop != required))
                goto finish;
        uint32_t w = gop->Mode->Info->HorizontalResolution, h = gop->Mode->Info->VerticalResolution;
        result->reason = GOP_DIMENSIONS;
        if (!w || w > GOP_WIDTH || h < 8 || h > GOP_HEIGHT ||
            (gop->Mode->Info->PixelFormat != PixelBltOnly && gop->Mode->Info->PixelsPerScanLine < w))
                goto finish;
        result->width = w;
        result->height = h;

        result->reason = GOP_ALLOCATE;
        if (BS->AllocatePool(EfiLoaderData, sizeof(*scratch), (void **)&scratch) != EFI_SUCCESS)
                goto finish;
        GopMemoryMap map = { .bytes = (const uint8_t *)scratch->descriptors, .size = sizeof(scratch->descriptors) };
        size_t key;
        uint32_t version;
        result->reason = GOP_MAP;
        if (BS->GetMemoryMap &&
            BS->GetMemoryMap(&map.size, scratch->descriptors, &key, &map.stride, &version) == EFI_SUCCESS &&
            version == 1 && map.stride >= 40 && map.size <= sizeof(scratch->descriptors) && map.size % map.stride == 0) {
                const uint8_t *bgrt = gop_bgrt(&map, (uintptr_t)gop_root());
                result->reason = GOP_TABLE;
                if (bgrt) {
                        result->reason = GOP_BITMAP;
                        result->flags = gop_compare(gop, scratch->row, &map, bgrt, w, h, &result->reason);
                        if (result->flags != GOP_SKIP) {
                                result->reason = GOP_OK;
                                accepted = !check || check(gop, scratch->row, &map, bgrt);
                        }
                }
        }
        explicit_bzero_safe(scratch, sizeof(*scratch));
        (void)BS->FreePool(scratch);
finish:
        uint64_t end = time_usec();
        if (start && end >= start && end - start <= UINT32_MAX)
                result->elapsed_us = (uint32_t)(end - start);
        return accepted;
}

static void gop_sample(GopSample *result, uint32_t stage) {
        (void)gop_inspect(result, stage, NULL, NULL);
}
