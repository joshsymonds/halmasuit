/* SPDX-License-Identifier: MIT */
#pragma once
/* Synthetic input only. Both tests use the BMP from firmware-fixture.nix. */
static const uint8_t fixture_logo[] = {
#embed "image"
};

typedef struct {
        uint8_t rsdp[36], xsdt[52], bgrt[56], bmp[sizeof(fixture_logo)];
} Fixture;

static void fixture_checksum(uint8_t *p, size_t size, size_t index) {
        p[index] = 0;
        uint8_t sum = 0;
        for (size_t i = 0; i < size; i++)
                sum += p[i];
        p[index] = (uint8_t)(0 - sum);
}

static void fixture_setup(Fixture *f) {
        memset(f, 0, sizeof(*f));
        memcpy(f->bmp, fixture_logo, sizeof(f->bmp));
        memcpy(f->bgrt, "BGRT", 4);
        f->bgrt[4] = 56;
        f->bgrt[8] = f->bgrt[36] = f->bgrt[38] = 1;
        unaligned_write_ne64(f->bgrt + 40, (uintptr_t)f->bmp);
        unaligned_write_ne32(f->bgrt + 48, 300);
        unaligned_write_ne32(f->bgrt + 52, 175);
        fixture_checksum(f->bgrt, 56, 9);
        memcpy(f->xsdt, "XSDT", 4);
        f->xsdt[4] = 44;
        unaligned_write_ne64(f->xsdt + 36, (uintptr_t)f->bgrt);
        fixture_checksum(f->xsdt, 44, 9);
        memcpy(f->rsdp, "RSD PTR ", 8);
        f->rsdp[15] = 2;
        f->rsdp[20] = 36;
        unaligned_write_ne64(f->rsdp + 24, (uintptr_t)f->xsdt);
        fixture_checksum(f->rsdp, 20, 8);
        fixture_checksum(f->rsdp, 36, 32);
}
