# Private playback for fast switching. Each UID has one PipeWire graph,
# shared by that login's desktops. The output service authorizes the
# actual login independently of the graph or the adapter.
{ config, lib, pkgs, ... }:

let
  cfg = config.services.halmasuit;
  adapter = lib.getExe' cfg.seatDevices.audioPackage "halmasuit-audio";

  # The renderer prepends this command to the resolved StartSession argv
  # for a new login only. The broker drops privileges before executing it.
  # The adapter must stay in the PAM session even if the desktop itself
  # runs in a user unit. Its parent pidfd follows the leader across exec.
  launcher = pkgs.writeShellScript "halmasuit-audio-session" ''
    if [[ $1 != /* ]]; then
      echo "halmasuit-audio-session requires an absolute desktop command" >&2
      exit 2
    fi
    ${adapter} --seatless </dev/null &
    exec -- "$@"
  '';

  # Logins only start on the real root. Keep the adapter and PipeWire
  # closure out of the initrd even when the renderer starts there.
  renderer.environment.HALMASUIT_AUDIO_SESSION = "/etc/halmasuit/audio-session";
in
{
  config = lib.mkIf (cfg.fastUserSwitching && (cfg.enable || cfg.fromInitrd.enable)) {
    environment.etc."halmasuit/audio-session".source = launcher;
    systemd.services.halmasuit = lib.mkIf cfg.enable renderer;
    boot.initrd.systemd.services.halmasuit = lib.mkIf cfg.fromInitrd.enable renderer;

    services.pipewire = {
      enable = true;
      systemWide = false;
      audio.enable = true;
      pulse.enable = true;
      wireplumber.enable = true;
      # A VM supplying this same drop-in must still get exactly one sink.
      extraConfig.pipewire."91-lab-sink"."context.objects" = lib.mkDefault [
        {
          factory = "adapter";
          args = {
            "factory.name" = "support.null-audio-sink";
            # Stable monitor target used by the native adapter and VM probes.
            "node.name" = "lab-sink";
            "node.description" = "Halmasuit Playback";
            "media.class" = "Audio/Sink";
            "audio.position" = "FL,FR";
            "priority.session" = 1200;
          };
        }
      ];
    };
  };
}
