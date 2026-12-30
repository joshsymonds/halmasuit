/* SPDX-License-Identifier: MIT */
#pragma once
#include "fixture.h"

/* OVMF test only. Draw the fixture once, add only the footer before the
 * second sample. Present a private ACPI tree without editing firmware tables. */
static void fixture_sample(GopSample *sample, uint32_t stage) {
        EFI_GRAPHICS_OUTPUT_PROTOCOL *gop = gop_protocol(gop_device(&sample->reason), &sample->reason);
        *sample = (GopSample){ .stage = stage, .flags = GOP_SKIP };
        if (!gop)
                return;
        uint32_t w = gop->Mode->Info->HorizontalResolution, h = gop->Mode->Info->VerticalResolution;
        if (w < 550 || h < 400)
                return;
        GopPixel black = {}, gold = {32, 192, 255, 0}, blue = {255, 224, 32, 0};
        if (stage == GOP_ENTRY) {
                if (gop->Blt(gop, &black, EfiBltVideoFill, 0, 0, 0, 0, w, h, 0) ||
                    gop->Blt(gop, &gold, EfiBltVideoFill, 0, 0, 300, 175, 125, 150, 0) ||
                    gop->Blt(gop, &blue, EfiBltVideoFill, 0, 0, 425, 175, 125, 75, 0))
                        return;
        } else if (w == 800 && gop->Blt(gop, &gold, EfiBltVideoFill, 0, 0, 100, h - 20, 200, 4, 0))
                return;

        Fixture *f;
        if (BS->AllocatePool(EfiBootServicesData, sizeof(*f), (void **)&f))
                return;
        fixture_setup(f);
        EFI_SYSTEM_TABLE *saved = ST, test = *ST;
        typeof(*ST->ConfigurationTable) table = { .VendorGuid = GOP_ACPI_GUID, .VendorTable = f->rsdp };
        test.ConfigurationTable = &table;
        test.NumberOfTableEntries = 1;
        ST = &test;
        gop_sample(sample, stage);
        ST = saved;
        (void)BS->FreePool(f);
}
