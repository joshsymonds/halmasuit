/* SPDX-License-Identifier: MIT */
#pragma once
/* tests/lib/firmware-fixture.nix */
static const uint8_t expected_logo[] =
        "\x8d\x6a\xb8\x14\xb9\x7f\xee\xca\x96\x7d\x71\x51\xce\x61\x97\x58"
        "\xc8\xc9\x37\xc8\x7e\xd5\xf9\xfa\xa3\xc1\x4f\x39\x82\xdb\x01\x57";
enum { LOGO_X = 300, LOGO_Y = 175, LOGO_W = 250, LOGO_H = 150 };
