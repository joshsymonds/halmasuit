# The renderer detects scaled turns from turnPitch. Android scales too,
# but has a per-surface canvas and a fixed scatter pitch.
{ pkgs, packages }:
pkgs.runCommand "hexrain-bundles" { nativeBuildInputs = [ pkgs.jq ]; } ''
  for bundle in ${packages.hexrain} ${packages.hexrain-native} ${packages.hexrain-android} ${packages.hexrain-qt}; do
    cmp "${../hexrain/controls.json}" "$bundle/controls.json"
  done

  for pass in chrome_hexrain{,_light,_cells,_scatter,_desktop}.frag; do
    test -s "${packages.hexrain-qt}/$pass.qsb"
    for bundle in ${packages.hexrain} ${packages.hexrain-native} ${packages.hexrain-android}; do
      grep -q '^#version 300 es' "$bundle/$pass"
    done
  done

  for desktop in ${packages.hexrain} ${packages.hexrain-native}; do
    jq -e '.shader.scatterPitch == 4' "$desktop/scene.json"
    grep -q 'ubuf.scatterPitch' "$desktop/chrome_hexrain.frag"
  done
  cmp ${packages.hexrain}/scene.json ${packages.hexrain-native}/scene.json
  cmp ${packages.hexrain-android}/scene.json ${../hexrain/scenes/wallpaper.json}
  if grep -q 'scatterPitch' ${packages.hexrain-android}/chrome_hexrain.frag; then exit 1; fi
  for pass in chrome_hexrain{,_cells}.frag; do
    grep -q 'ubuf.turnPitch' "${packages.hexrain}/$pass"
    grep -q 'ubuf.turnPitch' "${packages.hexrain-android}/$pass"
    if grep -q 'turnPitch' "${packages.hexrain-native}/$pass"; then exit 1; fi
  done
  touch "$out"
''
