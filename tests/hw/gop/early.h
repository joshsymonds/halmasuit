/* SPDX-License-Identifier: MIT */
#pragma once

/* Keep the synthetic ACPI tree private to the measured write, too. */
static void fixture_present(const EarlyTarget *target, GopSample *sample, bool eligible) {
        Fixture *f;
        if (BS->AllocatePool(EfiBootServicesData, sizeof(*f), (void **)&f))
                return;
        fixture_setup(f);
        EFI_SYSTEM_TABLE *saved = ST, test = *ST;
        typeof(*ST->ConfigurationTable) table = { .VendorGuid = GOP_ACPI_GUID, .VendorTable = f->rsdp };
        test.ConfigurationTable = &table;
        test.NumberOfTableEntries = 1;
        ST = &test;
        early_present(target, sample, eligible);
        ST = saved;
        (void)BS->FreePool(f);
}

/* Independent full-image readback at the later initrd hook. */
static bool early_verify(const GopSample *entry) {
        if (entry->width == 800 && entry->height == 600)
                return entry->flags == GOP_MATCH;
        EarlyTarget now = early_target();
        if (!now.gop || entry->flags != (GOP_MATCH | GOP_WRITTEN))
                return false;
        static GopPixel row[FRAME_W];
        for (unsigned y = 0; y < FRAME_H; y++) {
                if (!gop_read(now.gop, row, 0, y, FRAME_W))
                        return false;
                for (unsigned x = 0; x < FRAME_W; x++)
                        if (memcmp(row + x, frame_pixels + y * FRAME_STRIDE + x * sizeof(GopPixel), 3))
                                return false;
        }
        return true;
}
