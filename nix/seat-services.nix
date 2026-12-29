# Fast-switch logins never own the physical media handles. Each provider
# has a separate account, a root-only control listener and a device class.
{ config, lib, pkgs, ... }:
let
  cfg = config.services.halmasuit;
  media = cfg.seatDevices;
  camera = media.cameraDevice != null;
  # Approval never starts GStreamer. Only the requesting user's process
  # handles pixels and publishes the private PipeWire source.
  cameraClient = pkgs.writeShellScriptBin "halmasuit-camera" ''
    set -euo pipefail
    if (( EUID == 0 )); then
      exec ${pkgs.python3}/bin/python3 -I ${./seat-camera.py} "$@"
    fi
    export GST_PLUGIN_SYSTEM_PATH_1_0="${lib.makeSearchPath "lib/gstreamer-1.0" [
      pkgs.gst_all_1.gstreamer.out pkgs.gst_all_1.gst-plugins-base pkgs.pipewire
    ]}"
    ${pkgs.python3}/bin/python3 -I ${./seat-camera.py} "$@" |
      ${lib.getExe' pkgs.gst_all_1.gstreamer "gst-launch-1.0"} -q fdsrc fd=0 do-timestamp=true \
        ! rawvideoparse format=yuy2 width=640 height=480 framerate=30/1 \
        ! pipewiresink mode=provide sync=false client-name=Halmasuit \
          stream-properties='properties,media.class=Video/Source,node.name=halmasuit-camera,node.description=Halmasuit'
  '';
  owner = name: { isSystemUser = true; group = name; };
  listener = name: {
    wantedBy = [ "sockets.target" ];
    socketConfig = {
      ListenSequentialPacket = "/run/${name}.sock";
      SocketMode = "0600";
      RemoveOnStop = true;
    };
  };
  provider = name: user: device: args: {
    requires = [ "${name}.socket" ];
    bindsTo = [ "systemd-logind.service" ];
    after = [ "systemd-logind.service" ];
    environment.HALMASUIT_PAM_SERVICE = cfg.pamService;
    serviceConfig = {
      User = user;
      ExecStart = "${media.outputPackage}/bin/halmasuit-output ${args}";
      RuntimeDirectory = name;
      NoNewPrivileges = true;
      CapabilityBoundingSet = "";
      RestrictAddressFamilies = "AF_UNIX";
      ProtectSystem = "strict";
      ProtectHome = true;
      DevicePolicy = "closed";
      DeviceAllow = [ "char-${device} rw" ];
      PrivateTmp = true;
      ProtectKernelTunables = true;
      ProtectControlGroups = true;
      ProtectKernelModules = true;
      RestrictNamespaces = true;
      LockPersonality = true;
      LimitCORE = 0;
    };
  };
in {
  options.services.halmasuit.seatDevices = {
    outputPackage = lib.mkPackageOption pkgs "halmasuit-output" {};
    audioPackage = lib.mkPackageOption pkgs "halmasuit-audio" {};
    playback = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "(serial|port):[^[:space:]]+");
      default = null;
      description = ''
        Playback selection for concurrent logins. Use `serial:ID_ID` for
        a card with a serial number or `port:ID_PATH` otherwise, using the
        udev property value on the sound card. With null, select the sole
        eligible playback endpoint. Missing or ambiguous matches stay silent.
      '';
    };
    cameraDevice = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "/dev/(video[0-9]+|v4l/by-(id|path)/[a-zA-Z0-9_.:+-]+)");
      default = null;
      example = "/dev/v4l/by-id/usb-Example_Camera-video-index0";
      description = ''
        V4L2 capture device for concurrent logins. Prefer a stable by-id
        path. Null disables camera delivery. Applications never receive
        the physical descriptor. Each new stream requires approval.
      '';
    };
  };

  config = lib.mkIf (cfg.fastUserSwitching && (cfg.enable || cfg.fromInitrd.enable)) {
    environment.systemPackages = lib.optional camera cameraClient;
    users.groups.seat-output = {};
    users.groups.seat-camera = {};
    users.users.seat-output = owner "seat-output";
    users.users.seat-camera = owner "seat-camera";
    systemd.sockets.seat-playback = listener "seat-playback";
    systemd.services.seat-playback = lib.mkMerge [
      (provider "seat-playback" "seat-output" "alsa" "seat0")
      (lib.mkIf (media.playback != null) {
        environment.HALMASUIT_PLAYBACK = media.playback;
      })
    ];
    systemd.sockets.seat-camera = lib.mkIf camera (listener "seat-camera");
    systemd.services.seat-camera = lib.mkIf camera
      (provider "seat-camera" "seat-camera" "video4linux" "camera ${media.cameraDevice}");
  };
}
