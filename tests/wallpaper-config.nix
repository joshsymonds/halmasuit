# Check the actual serialized config used by both systemd units. The
# fixture directory stands in for a compiled bundle, no GPU needed.
{ nixpkgs, system, backdrops }:
let
  pkgs = nixpkgs.legacyPackages.${system};
  configFor = { early, type ? "shader", backdrop ? null }:
    let
      host = nixpkgs.lib.nixosSystem {
        inherit system;
        modules = [
          ../nix/module.nix
          {
            system.stateVersion = "26.05";
            services.halmasuit = {
              enable = !early;
              fromInitrd.enable = early;
              wallpaper = if backdrop != null then backdrop else {
                inherit type;
                source = if type == "hexrain" then ./fixtures else ./fixtures/wallpaper-event-shader.glsl;
                uniforms.stage = {
                  kind = "event_track";
                  targets."halmasuit.fullscreen.entered" = { value = 2; duration_ms = 600; };
                };
              };
            };
          }
        ];
      };
      service = if early then host.config.boot.initrd.systemd.services.halmasuit
                else host.config.systemd.services.halmasuit;
    in service.environment.HALMASUIT_WALLPAPER_CONFIG;
  hexrain = configFor { early = true; type = "hexrain"; };
  shader = configFor { early = false; type = "shader"; };
in
pkgs.runCommand "wallpaper-config" { nativeBuildInputs = [ pkgs.jq ]; } ''
  jq -e '.type == "hexrain"' ${hexrain}
  jq -e '.type == "shader"' ${shader}
  for file in ${hexrain} ${shader}; do
    jq -e '.uniforms.stage.kind == "event_track" and
           .uniforms.stage.targets["halmasuit.fullscreen.entered"].duration_ms == 600' "$file"
  done
  ${pkgs.lib.concatMapStringsSep "\n" (name:
    let
      manifest = ../backdrops + "/${name}/wallpaper.json";
      source = ../backdrops + "/${name}/main.glsl";
      check = early:
        let cfg = configFor { inherit early; backdrop = backdrops.${name}; };
        in ''
          jq -e --slurpfile original ${manifest} '
            .type == "shader" and .uniforms == $original[0].uniforms and
            any(.uniforms[]; .targets["halmasuit.visual.desktop"])
          ' ${cfg}
          cmp ${source} "$(jq -r .source ${cfg})"
        '';
    in check true + check false
  ) [ "aurora" "hanami" "horizon" ]}
  touch "$out"
''
