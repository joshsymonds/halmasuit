# Only the compiled passes and scene enter the initrd.
{ pkgs, target }:
assert builtins.elem target [ "halmasuit" "halmasuit-native" "android" "qt" ];
pkgs.runCommand "hexrain-${target}" {
  nativeBuildInputs = [ (pkgs.lib.getBin pkgs.qt6.qtshadertools) pkgs.python3 ];
  dontWrapQtApps = true;
} ''
  bash ${../hexrain}/compile-hexrain ${target} "$out"
''
