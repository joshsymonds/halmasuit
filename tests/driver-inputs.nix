# A directory interpolated into a test script is a dependency of the
# entire VM result. Include transitive Python imports, and only the
# golden PNGs actually compared by the driver.
lib:
let
  scripts = files: lib.fileset.toSource {
    root = ./lib;
    fileset = lib.fileset.unions files;
  };
  bootFiles = [ ./lib/phase_b_testscript.py ./lib/phash_progression.py ./lib/visual.py ];
  shutdownFiles = [ ./lib/shutdown_testscript.py ./lib/phash_progression.py ];
in
{
  visual = scripts [ ./lib/visual.py ];
  lifecycle = scripts [ ./lib/lifecycle.py ./lib/visual.py ];
  boot = scripts bootFiles;
  shutdown = scripts shutdownFiles;
  visualShutdown = scripts (shutdownFiles ++ [ ./lib/visual.py ]);
  bootShutdown = scripts (bootFiles ++ shutdownFiles);
  pacing = scripts [ ./lib/pacing.py ];
  handover = scripts [ ./lib/pacing.py ./lib/visual.py ./lib/wayland_handover.py ];
  recording = scripts (bootFiles ++ shutdownFiles ++ [
    ./lib/record_hexrain.py ./lib/wayland_handover.py
  ]);

  goldens = names: lib.fileset.toSource {
    root = ./goldens;
    fileset = lib.fileset.unions (map (name: ./goldens + "/${name}.png") names);
  };
}
