# Use the pinned shell's controls, input handlers and authentication.
# The only wallpaper in this session belongs to the parent compositor.
{ pkgs, dmsShell }:
pkgs.runCommand "dms-hosted" {
  meta.mainProgram = "dms";
} ''
  mkdir -p "$out"/{bin,share/quickshell}
  cp ${dmsShell}/bin/dms "$out/bin/"
  cp -r ${dmsShell}/share/quickshell/dms "$out/share/quickshell/"
  chmod -R u+w "$out"
  cd "$out/share/quickshell/dms"
  patch --fuzz=0 -p1 < ${./dms-system-lock.patch}
  # DMS already gives its first screen keyboard focus. Keep one login
  # panel there, leaving the other outputs to Halmasuit's wallpaper.
  substituteInPlace Modules/Greetd/GreeterSurface.qml \
    --replace-fail 'model: Quickshell.screens' 'model: Quickshell.screens.slice(0, 1)'

  substituteInPlace "$out/bin/dms" \
    --replace-fail "${dmsShell}/share/quickshell/dms" "$PWD"

  # Disable the dedicated wallpaper loader, including the shader,
  # blur layer and placement sampler. Leave the shell loader alone.
  substituteInPlace shell.qml \
    --replace-fail 'id: wallpaperLoader
          active: !entrypoint.runGreeter' 'id: wallpaperLoader
          active: false'

  # A bar can request Hexrain independently. Gate both the effect
  # loader and its FrameAnimation while preserving other bar modes.
  substituteInPlace Widgets/ChromeShader.qml \
    --replace-fail 'bool hasShader: shaderSource.toString() !== ""' \
                   'bool hasShader: mode !== "hexrain" && shaderSource.toString() !== ""'

  # Nested locking still needs an Item for widget placement. Hiding
  # the upstream background leaves its loaders and wallpaper clock live.
  # Newer DMS also sets sessionSurface on this item.
  cat > Modules/Lock/LockScreenBackground.qml <<'QML'
  import QtQuick

  Item {
      property string screenName: ""
      property bool sessionSurface: false
      readonly property bool ready: true
      readonly property string renderKey: ""
  }
  QML
''
