/* SPDX-License-Identifier: MIT */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "memory-util.h"
#include "probe.h"
#include "fixture.h"
#include "early.h"

#define CHECK(c) do { if (!(c)) { fprintf(stderr, "line %d: %s\n", __LINE__, #c); exit(1); } } while (0)

static _Alignas(4096) Fixture fixture;
static GopScratch scratch;
static GopPixel screen[FRAME_H][FRAME_W];
static unsigned writes, written_rows;
static bool fail_write;
static EFI_GRAPHICS_OUTPUT_MODE_INFORMATION info = { .HorizontalResolution = 800, .VerticalResolution = 600, .PixelsPerScanLine = 800 };
static typeof(*((EFI_GRAPHICS_OUTPUT_PROTOCOL *)0)->Mode) mode = {
        .Info = &info, .SizeOfInfo = sizeof(info), .MaxMode = 1,
};
static unsigned reads, fail_at, outputs = 1;
static bool splitter, reversed;
static unsigned marked;
static EFI_GUID marker = GUID_DEF(0xd3b36f2c, 0xd551, 0x11d4, 0x9a, 0x46, 0x00, 0x90, 0x27, 0x3f, 0xc1, 0x4d);
static bool allocated, no_memory, protected_memory;

uint64_t time_usec(void) {
        static uint64_t ticks = 1;
        return ticks++;
}

static EFI_STATUS EFIAPI read_row(EFI_GRAPHICS_OUTPUT_PROTOCOL *gop, GopPixel *row,
                                 EFI_GRAPHICS_OUTPUT_BLT_OPERATION op, size_t x, size_t y,
                                 size_t dx, size_t dy, size_t w, size_t h, size_t delta) {
        if (op == EfiBltBufferToVideo) {
                CHECK(gop && row == (const GopPixel *)frame_pixels && !x && !y && !dx && !dy);
                CHECK(w == FRAME_W && h <= FRAME_H && delta == FRAME_STRIDE);
                writes++;
                written_rows = h;
                return fail_write ? EFI_DEVICE_ERROR : EFI_SUCCESS;
        }
        CHECK(gop && op == EfiBltVideoToBltBuffer && dx == 0 && dy == 0 && h == 1 && delta == 0);
        CHECK(w > 0 && w <= info.HorizontalResolution && x <= info.HorizontalResolution - w && y < info.VerticalResolution);
        memcpy(row, &screen[y][x], w * sizeof(*row));
        return ++reads == fail_at ? EFI_DEVICE_ERROR : EFI_SUCCESS;
}

static EFI_GRAPHICS_OUTPUT_PROTOCOL console = { .Mode = &mode, .Blt = read_row };

static EFI_STATUS EFIAPI protocol(EFI_HANDLE handle, EFI_GUID *guid, void **ptr) {
        if (!handle)
                return EFI_UNSUPPORTED;
        if (efi_guid_equal(guid, MAKE_GUID_PTR(EFI_GRAPHICS_OUTPUT_PROTOCOL)))
                *ptr = &console;
        else if (efi_guid_equal(guid, &marker)) {
                *ptr = NULL; /* A marker protocol need not have an interface. */
                return (marked & (handle == &console ? 1 : 2)) ? EFI_SUCCESS : EFI_UNSUPPORTED;
        } else if (handle == &console && splitter)
                return EFI_UNSUPPORTED;
        else
                *ptr = handle;
        return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI locate(EFI_LOCATE_SEARCH_TYPE type, EFI_GUID *guid, void *key,
                               size_t *size, EFI_HANDLE *handles) {
        CHECK(type == ByProtocol && guid && !key && *size >= 2 * sizeof(EFI_HANDLE));
        if (outputs > 2)
                return EFI_BUFFER_TOO_SMALL;
        handles[reversed] = &console;
        handles[!reversed] = &info;
        *size = outputs * sizeof(EFI_HANDLE);
        return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI memory_map(size_t *size, void *raw, size_t *key, size_t *stride, uint32_t *version) {
        CHECK(*size >= 48 && key);
        uint8_t *d = raw;
        unaligned_write_ne64(d + 32, protected_memory ? EFI_MEMORY_RP : 0);
        *version = 1;
        *size = *stride = 48;
        unaligned_write_ne32(d, EfiBootServicesData);
        unaligned_write_ne64(d + 8, (uintptr_t)&fixture);
        unaligned_write_ne64(d + 24, (sizeof(fixture) + 4095) / 4096);
        return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI allocate(EFI_MEMORY_TYPE type, size_t size, void **ptr) {
        CHECK(!allocated && type == EfiLoaderData && size == sizeof(scratch));
        if (no_memory)
                return EFI_OUT_OF_RESOURCES;
        allocated = true;
        memset(&scratch, 0xaa, sizeof(scratch));
        *ptr = &scratch;
        return EFI_SUCCESS;
}

static EFI_STATUS EFIAPI release(void *ptr) {
        CHECK(allocated && ptr == &scratch);
        for (size_t i = 0; i < sizeof(scratch); i++)
                CHECK(((uint8_t *)ptr)[i] == 0);
        allocated = false;
        return EFI_SUCCESS;
}

static EFI_BOOT_SERVICES services = {
        .AllocatePool = allocate, .FreePool = release, .GetMemoryMap = memory_map,
        .HandleProtocol = protocol, .LocateHandle = locate,
};
EFI_BOOT_SERVICES *BS = &services;
static typeof(*ST->ConfigurationTable) table = { .VendorGuid = GOP_ACPI_GUID, .VendorTable = fixture.rsdp };
static EFI_SYSTEM_TABLE system_table = {
        .ConsoleOutHandle = &console, .NumberOfTableEntries = 1, .ConfigurationTable = &table,
};
EFI_SYSTEM_TABLE *ST = &system_table;

static void expect(unsigned flags, unsigned count) {
        reads = 0;
        GopSample s;
        gop_sample(&s, GOP_ENTRY);
        CHECK(!allocated && s.flags == flags && s.stage == GOP_ENTRY && s.elapsed_us == 1 && reads == count);
        CHECK((flags == GOP_SKIP) == (s.reason != GOP_OK));
        if (flags != GOP_SKIP)
                CHECK(s.width == 800 && s.height == 600);
}

static void test_early(void) {
        info.HorizontalResolution = FRAME_W;
        info.VerticalResolution = FRAME_H;
        info.PixelsPerScanLine = 1100;
        EarlyTarget target = early_target();
        GopSample entry;
        gop_sample(&entry, GOP_ENTRY);
        CHECK(entry.flags == GOP_MATCH);
        early_present(&target, &entry, false);
        info.PixelsPerScanLine++;
        early_present(&target, &entry, true);
        info.PixelsPerScanLine--;
        outputs = 2;
        early_present(&target, &entry, true);
        outputs = 1;
        screen[671][1023].Red = 1;
        early_present(&target, &entry, true);
        screen[671][1023].Red = 0;
        screen[175][300].Red--;
        early_present(&target, &entry, true);
        screen[175][300].Red++;
        fixture.bmp[38]++;
        early_present(&target, &entry, true);
        fixture.bmp[38]--;
        fail_at = reads + 150 + 96 + 672;
        early_present(&target, &entry, true);
        CHECK(reads == fail_at && !writes && !allocated);
        fail_at = 0;
        screen[672][0].Blue = 1;
        early_present(&target, &entry, true);
        CHECK(!writes);
        gop_sample(&entry, GOP_ENTRY);
        early_present(&target, &entry, true);
        CHECK(writes == 1 && written_rows == 672 && (entry.flags & GOP_WRITTEN));
        screen[672][0].Blue = 0;
        gop_sample(&entry, GOP_ENTRY);
        fail_write = true;
        early_present(&target, &entry, true);
        early_present(&target, &entry, true);
        CHECK(writes == 2 && written_rows == FRAME_H && (entry.flags & GOP_FAILED));
        CHECK(!allocated);
        info.HorizontalResolution = 800;
        info.VerticalResolution = 600;
        info.PixelsPerScanLine = 800;
        puts("GOP early eligibility, background, footer, changed mode, read and write errors passed");
}

int main(void) {
        fixture_setup(&fixture);
        for (unsigned y = 0; y < 600; y++)
                for (unsigned x = 0; x < 800; x++) {
                        GopPixel *p = &screen[y][x];
                        if (y >= 175 && y < 325 && x >= 300 && x < 425)
                                *p = (GopPixel){32, 192, 255, 0};
                        if (y >= 175 && y < 250 && x >= 425 && x < 550)
                                *p = (GopPixel){255, 224, 32, 0};
                        p->Reserved = 255;
                }
        test_early();
        screen[524][0].Blue = 1; /* Immediately above the prompt band. */
        expect(GOP_MATCH, 225);
        /* A top-down 32-bit BMP with unrelated reserved bytes. */
        unaligned_write_ne32(fixture.bmp + 18, 1);
        unaligned_write_ne32(fixture.bmp + 22, UINT32_MAX - 149);
        unaligned_write_ne16(fixture.bmp + 28, 32);
        for (unsigned i = 0; i < 150; i++) {
                GopPixel p = {32, 192, 255, 3};
                if (i == 0)
                        p.Red = screen[175][300].Red = 5;
                memcpy(fixture.bmp + 54 + 4 * i, &p, 4);
        }
        expect(GOP_MATCH, 225);
        fixture_setup(&fixture);
        screen[175][300].Red = 255;
        screen[599][799].Red = 1;
        expect(GOP_MATCH | GOP_BAND, 225);
        screen[324][549].Green = 1;
        expect(GOP_BAND, 225);
        fail_at = 1;
        expect(GOP_SKIP, 1);
        fail_at = 225;
        expect(GOP_SKIP, 225);
        fail_at = 0;

        /* The logo itself must never count as the footer. */
        memset(screen, 0, sizeof(screen));
        screen[525][300].Red = 1;
        unaligned_write_ne32(fixture.bgrt + 52, 450);
        fixture_checksum(fixture.bgrt, 56, 9);
        expect(0, 225);

        for (unsigned status = 0; status <= 7; status++) {
                if (status == 1)
                        continue;
                fixture.bgrt[38] = status;
                fixture_checksum(fixture.bgrt, 56, 9);
                expect(GOP_SKIP, 0);
        }
        fixture_setup(&fixture);
        fixture.bgrt[9]++;
        expect(GOP_SKIP, 0);
        fixture_setup(&fixture);
        fixture.xsdt[4] = 52;
        unaligned_write_ne64(fixture.xsdt + 44, (uintptr_t)fixture.bgrt);
        fixture_checksum(fixture.xsdt, 52, 9);
        expect(GOP_SKIP, 0);
        fixture_setup(&fixture);
        unaligned_write_ne64(fixture.bgrt + 40, UINT64_MAX);
        fixture_checksum(fixture.bgrt, 56, 9);
        expect(GOP_SKIP, 0);
        const unsigned offsets[] = {2, 10, 18, 22, 30};
        for (unsigned i = 0; i < sizeof(offsets) / sizeof(*offsets); i++) {
                fixture_setup(&fixture);
                unaligned_write_ne32(fixture.bmp + offsets[i], 0x80000000U);
                expect(GOP_SKIP, 0);
        }
        fixture_setup(&fixture);
        info.HorizontalResolution = UINT32_MAX;
        expect(GOP_SKIP, 0);
        info.HorizontalResolution = 800;
        info.PixelsPerScanLine = 799;
        expect(GOP_SKIP, 0);
        info.PixelsPerScanLine = 800;
        protected_memory = true;
        expect(GOP_SKIP, 0);
        protected_memory = false;
        outputs = 3;
        expect(GOP_SKIP, 0);
        outputs = 2;
        expect(GOP_SKIP, 0);
        memset(screen, 0, sizeof(screen));
        splitter = true;
        expect(0, 225);
        splitter = false;
        /* No GOP on the text console. Only a unique ConOut device qualifies. */
        ST->ConsoleOutHandle = &table;
        marked = 2;
        expect(0, 225);
        reversed = true;
        expect(0, 225);
        marked = 3;
        expect(GOP_SKIP, 0);
        marked = 0;
        expect(GOP_SKIP, 0);
        outputs = 1;
        reversed = false;
        marked = 1;
        expect(0, 225);
        ST->ConsoleOutHandle = &console;
        no_memory = true;
        expect(GOP_SKIP, 0);
        puts("GOP logo, footer, skip paths and scratch erasure passed");
}
