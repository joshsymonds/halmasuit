# Synthetic x86 boot parameters and matching unrotated BGRT.
{ pkgs }:
let
  python = pkgs.python3.withPackages (ps: [ ps.pillow ]);
in
pkgs.runCommand "halmasuit-firmware" { } ''
    mkdir -p "$out"/{acpi/bgrt,boot_params}
    cd "$out"
    ${python}/bin/python3 - <<'PY'
    import struct
    from pathlib import Path
    from PIL import Image

    params = bytearray(4096)
    struct.pack_into("<HH", params, 0x12, 800, 600)  # screen_info.lfb_width, lfb_height
    Path("boot_params/data").write_bytes(params)
    bgrt = Path("acpi/bgrt")
    for key, value in dict(type=0, status=1, xoffset=300, yoffset=175).items():
        (bgrt / key).write_text(f"{value}\n")
    logo = Image.new("RGB", (250, 150))
    logo.paste((255, 192, 32), (0, 0, 125, 150))
    logo.paste((32, 224, 255), (125, 0, 250, 75))
    logo.save(bgrt / "image", "BMP")
    PY
  ''
