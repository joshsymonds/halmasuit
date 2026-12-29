# Keep boot state independent, but share immutable inputs across the
# wallpaper matrix. A change to an unrelated test helper or golden
# should not invalidate these VM results.
{ pkgs, shutdown ? false }:
let
  inherit (pkgs.lib) fileset;
in
{
  scripts = fileset.toSource {
    root = ./lib;
    fileset = fileset.unions ([
      ./lib/visual.py
      ./lib/phase_b_testscript.py
      ./lib/phash_progression.py
    ] ++ pkgs.lib.optional shutdown ./lib/shutdown_testscript.py);
  };

  imageGoldens = cell: fileset.toSource {
    root = ./goldens;
    fileset = fileset.unions [
      (./goldens + "/${cell}-session.png")
      (./goldens + "/${cell}-wallpaper.png")
    ];
  };

  # 2s, 320x240, 30fps, baseline-profile h264 in mp4 — short enough
  # that the loop-on-EOF path fires during the test window (same
  # rationale as tests/visual-wallpaper-video.nix).
  videoFixture = pkgs.runCommand "phase-b-side-video.mp4" {
    nativeBuildInputs = [ pkgs.ffmpeg ];
  } ''
    ffmpeg -y -hide_banner -loglevel error \
      -f lavfi -i 'testsrc=duration=2:size=320x240:rate=30' \
      -c:v libx264 -pix_fmt yuv420p -profile:v baseline -tune zerolatency \
      -movflags +faststart \
      $out
    test -s $out
  '';

  # PNG fallback: WallpaperEngine swaps to this if the decoder relay's
  # restart budget exhausts. Solid blue.
  fallbackFixture = pkgs.runCommand "phase-b-side-video-fallback.png" {
    nativeBuildInputs = [ pkgs.ffmpeg ];
  } ''
    ffmpeg -y -hide_banner -loglevel error \
      -f lavfi -i 'color=c=blue:s=320x240:d=1' \
      -frames:v 1 \
      $out
    test -s $out
  '';
}
