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

static EFI_GRAPHICS_OUTPUT_PROTOCOL *gop_console(void) {
        EFI_HANDLE handles[2], console = ST->ConsoleOutHandle;
        size_t size = sizeof(handles);
        EFI_GUID *guid = MAKE_GUID_PTR(EFI_GRAPHICS_OUTPUT_PROTOCOL);
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = NULL;
        if (!console || BS->HandleProtocol(console, guid, (void **)&gop) != EFI_SUCCESS ||
            !gop || !gop->Blt || !gop->Mode || !gop->Mode->Info ||
            gop->Mode->Mode >= gop->Mode->MaxMode || gop->Mode->SizeOfInfo < sizeof(*gop->Mode->Info) ||
            gop->Mode->Info->Version != 0 || gop->Mode->Info->PixelFormat >= PixelFormatMax ||
            BS->LocateHandle(ByProtocol, guid, NULL, &size, handles) != EFI_SUCCESS)
                return NULL;

        if (size == sizeof(EFI_HANDLE))
                return handles[0] == console ? gop : NULL;

        /* EDK II can expose both a pathless console splitter and its single
         * backing device. Never choose between physical outputs by order. */
        if (size != sizeof(handles) || (handles[0] != console && handles[1] != console))
                return NULL;
        EFI_HANDLE other = handles[handles[0] == console ? 1 : 0];
        void *path = NULL;
        if (BS->HandleProtocol(console, MAKE_GUID_PTR(EFI_DEVICE_PATH_PROTOCOL), &path) != EFI_UNSUPPORTED ||
            BS->HandleProtocol(other, MAKE_GUID_PTR(EFI_DEVICE_PATH_PROTOCOL), &path) != EFI_SUCCESS || !path)
                return NULL;
        return gop;
}

typedef struct {
        GopPixel row[GOP_WIDTH];
        uint64_t descriptors[8192];
} GopScratch;

static void gop_sample(GopSample *result, uint32_t stage) {
        uint64_t start = time_usec();
        *result = (GopSample){ .stage = stage, .flags = GOP_SKIP };
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = gop_console();
        GopScratch *scratch = NULL;
        if (!gop)
                goto finish;
        uint32_t w = gop->Mode->Info->HorizontalResolution, h = gop->Mode->Info->VerticalResolution;
        if (!w || w > GOP_WIDTH || h < 8 || h > GOP_HEIGHT ||
            (gop->Mode->Info->PixelFormat != PixelBltOnly && gop->Mode->Info->PixelsPerScanLine < w))
                goto finish;
        result->width = w;
        result->height = h;

        if (BS->AllocatePool(EfiLoaderData, sizeof(*scratch), (void **)&scratch) != EFI_SUCCESS)
                goto finish;
        GopMemoryMap map = { .bytes = (const uint8_t *)scratch->descriptors, .size = sizeof(scratch->descriptors) };
        size_t key;
        uint32_t version;
        if (BS->GetMemoryMap &&
            BS->GetMemoryMap(&map.size, scratch->descriptors, &key, &map.stride, &version) == EFI_SUCCESS &&
            version == 1 && map.stride >= 40 && map.size <= sizeof(scratch->descriptors) && map.size % map.stride == 0) {
                const uint8_t *bgrt = gop_bgrt(&map, (uintptr_t)gop_root());
                if (bgrt)
                        result->flags = gop_compare(gop, scratch->row, &map, bgrt, w, h);
        }
        explicit_bzero_safe(scratch, sizeof(*scratch));
        (void)BS->FreePool(scratch);
finish:
        uint64_t end = time_usec();
        if (start && end >= start && end - start <= UINT32_MAX)
                result->elapsed_us = (uint32_t)(end - start);
}
