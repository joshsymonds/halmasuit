"""Keep the Nix hosted-shell substitutions strict against the pinned QML."""
from pathlib import Path


def replace(name, before, after):
    path = Path(name)
    text = path.read_text()
    if text.count(before) != 1:
        raise SystemExit(f"Unexpected {name} at {before!r}")
    path.write_text(text.replace(before, after))


replace("Modules/Greetd/GreeterSurface.qml", "model: Quickshell.screens",
        "model: Quickshell.screens.slice(0, 1)")
replace("shell.qml", "id: wallpaperLoader\n        active: !entrypoint.runGreeter",
        "id: wallpaperLoader\n        active: false")
replace("Widgets/ChromeShader.qml", 'bool hasShader: shaderSource.toString() !== ""',
        'bool hasShader: mode !== "hexrain" && shaderSource.toString() !== ""')
Path("Modules/Lock/LockScreenBackground.qml").write_text("""import QtQuick

Item {
    property string screenName: ""
    property bool sessionSurface: false
    readonly property bool ready: true
    readonly property string renderKey: ""
}
""")

# Standalone sessions try to take the DRM device. Keep them available only
# to the original display manager, including when it is restored on rollback.
greeter = "Modules/Greetd/GreeterContent.qml"
content = Path(greeter).read_text()
start = content.index("    property var sessionDirs: {")
end = content.index("    property var _pendingFiles:", start)
replace(greeter, content[start:end],
        '    readonly property var sessionDirs: ["/usr/share/halmasuit/wayland-sessions"]\n\n')
