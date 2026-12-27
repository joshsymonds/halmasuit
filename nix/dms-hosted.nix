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

  # The setting on its own leaves both the base colour and DBackdrop.
  substituteInPlace Modules/Greetd/GreeterContent.qml \
    --replace-fail 'path: "/etc/pam.d/greetd"' 'path: "/etc/pam.d/halmasuit"' \
    --replace-fail 'color: SettingsData.effectiveWallpaperBackgroundColor' 'color: "transparent"' \
    --replace-fail 'visible: root.wallpaperSource === "" || wallpaperBackground.status === Image.Error' 'visible: false' \
    --replace-fail 'source: root.wallpaperSource' 'source: ""' \
    --replace-fail 'visible: !GreetdSettings.greeterTransparentBackground' 'visible: false'
  substituteInPlace Modules/Lock/LockScreenContent.qml \
    --replace-fail 'LockScreenBackground {' 'LockScreenBackground {
        visible: false'
''
