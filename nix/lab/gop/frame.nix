# Build-time only. Use the same two-head scene and viewport as the boot head,
# then undo the firmware's assumed full-panel stretch.
{ pkgs, halmasuit, hexrain }:
let
  preview = halmasuit.overrideAttrs (old: {
    pname = "halmasuit-early-preview";
    src = import ../../rust-sources.nix { inherit pkgs; } {
      name = "halmasuit";
      frameAudit = true;
      backdrop = true;
    };
    postPatch = (old.postPatch or "") + ''
      cp ${../../../crates/halmasuit/src/preview.rs} crates/halmasuit/src/preview.rs
    '';
    cargoBuildFlags = old.cargoBuildFlags ++ [ "--bin" "halmasuit" "--features" "preview" ];
  });
in
pkgs.runCommand "early.bgr0" {
  LIBGL_ALWAYS_SOFTWARE = "1";
  __EGL_VENDOR_LIBRARY_FILENAMES = "${pkgs.mesa}/share/glvnd/egl_vendor.d/50_mesa.json";
} ''
  export HOME="$TMPDIR"
  ${preview}/bin/halmasuit --preview --wallpaper ${hexrain} scene.png 2560x1440 2 0 1
  ${pkgs.ffmpeg_8-headless}/bin/ffmpeg -nostdin -v error -i scene.png \
    -vf 'crop=2560:1440:0:0,scale=1024:768:flags=lanczos,format=bgra,lutrgb=a=0' \
    -frames:v 1 -pix_fmt bgra -f rawvideo "$out"
  test "$(stat -c %s "$out")" = 3145728
''
