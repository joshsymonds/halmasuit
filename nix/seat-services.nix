# Fast-switch logins never own the physical media handles. Each provider
# has a separate account, a root-only control listener and a device class.
{ config, lib, pkgs, ... }:
let
  cfg = config.services.halmasuit;
  media = cfg.seatDevices;
  camera = media.cameraDevice != null;
  mic = media.microphoneDevice != null;
  # Only login processes handle pixels/samples. The compositor authorizes
  # a specific stream over its existing presentation channel.
  captureClient = name: parser: class: pkgs.writeShellScriptBin "halmasuit-${name}" ''
    set -euo pipefail
    if (( EUID == 0 || $# != 0 )); then
      echo "Run halmasuit-${name} without arguments in the active desktop." >&2
      exit 2
    fi
    export GST_PLUGIN_SYSTEM_PATH_1_0="${lib.makeSearchPath "lib/gstreamer-1.0" [
      pkgs.gst_all_1.gstreamer.out pkgs.gst_all_1.gst-plugins-base pkgs.pipewire
    ]}"
    ${pkgs.python3}/bin/python3 -I ${./seat-capture.py} ${name} |
      ${lib.getExe' pkgs.gst_all_1.gstreamer "gst-launch-1.0"} -q fdsrc fd=0 do-timestamp=true \
        ! ${parser} \
        ! pipewiresink mode=provide sync=false client-name=Halmasuit \
          stream-properties='properties,media.class=${class}/Source,node.name=halmasuit-${name},node.description=Halmasuit-${name}'
  '';
  cameraClient = captureClient "camera"
    "rawvideoparse format=yuy2 width=640 height=480 framerate=30/1" "Video";
  micClient = captureClient "microphone"
    "rawaudioparse format=pcm pcm-format=s16le sample-rate=48000 num-channels=1" "Audio";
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
    microphoneDevice = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "/dev/snd/(pcmC[0-9]+D[0-9]+c|by-(id|path)/[a-zA-Z0-9_.:+-]+:[0-9]+)");
      default = null;
      example = "/dev/snd/by-path/pci-0000:00:1f.3:0";
      description = ''
        Physical ALSA capture PCM for concurrent logins. Prefer a stable
        control link under /dev/snd/by-id or /dev/snd/by-path with
        `:N` appended for capture device N. Null disables delivery.
        Run `halmasuit-microphone`
        in the active login and press Ctrl+Alt+Shift+M to approve or stop.
        Sharing is scoped to the login and ends when it locks or switches.
      '';
    };
    cameraDevice = lib.mkOption {
      type = lib.types.nullOr (lib.types.strMatching "/dev/(video[0-9]+|v4l/by-(id|path)/[a-zA-Z0-9_.:+-]+)");
      default = null;
      example = "/dev/v4l/by-id/usb-Example_Camera-video-index0";
      description = ''
        V4L2 capture device for concurrent logins. Prefer a stable by-id
        path. Null disables camera delivery. Applications never receive
        the physical descriptor. Run `halmasuit-camera` in the active
        login and press Ctrl+Alt+Shift+C to approve or stop. Sharing
        is scoped to the login and ends when it locks or switches.
      '';
    };
  };

  config = lib.mkIf (cfg.fastUserSwitching && (cfg.enable || cfg.fromInitrd.enable)) {
    environment.systemPackages = lib.optional camera cameraClient ++ lib.optional mic micClient;
    users.groups.seat-output = {};
    users.groups.seat-camera = {};
    users.groups.seat-mic = lib.mkIf mic {};
    users.users.seat-mic = lib.mkIf mic (owner "seat-mic");
    users.users.seat-output = owner "seat-output";
    users.users.seat-camera = owner "seat-camera";
    systemd.sockets.seat-playback = listener "seat-playback";
    systemd.services.seat-playback = lib.mkMerge [
      (provider "seat-playback" "seat-output" "alsa" "seat0")
      (lib.mkIf (media.playback != null) {
        environment.HALMASUIT_PLAYBACK = media.playback;
      })
    ];
    systemd.sockets.seat-mic = lib.mkIf mic (listener "seat-mic");
    systemd.services.seat-mic = lib.mkIf mic
      (provider "seat-mic" "seat-mic" "alsa" "microphone ${media.microphoneDevice}");
    systemd.sockets.seat-camera = lib.mkIf camera (listener "seat-camera");
    systemd.services.seat-camera = lib.mkIf camera
      (provider "seat-camera" "seat-camera" "video4linux" "camera ${media.cameraDevice}");
  };
}
