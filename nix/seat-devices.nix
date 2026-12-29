# Physical media policy for concurrent logins. The provider accounts and
# their service sandboxes belong to the importing module.
{
  config,
  lib,
  options,
  pkgs,
  ...
}:
let
  cfg = config.services.halmasuit;
  enabled = cfg.fastUserSwitching && (cfg.enable || cfg.fromInitrd.enable);
  mic = cfg.seatDevices.microphoneDevice;
  micLink = if mic == null then null else
    builtins.match "/dev/snd/by-(id|path)/([a-zA-Z0-9_.:+-]+):([0-9]+)" mic;
  # Scope capture ownership to the chosen node. For a control link,
  # reproduce 60-persistent-alsa's identity on its sibling PCM. The
  # provider independently resolves the actual link at consent time.
  micRule = if mic == null then "" else if micLink == null then ''
    SUBSYSTEM=="sound", KERNEL=="${baseNameOf mic}", OWNER:="seat-mic"
  '' else let
    index = builtins.elemAt micLink 2;
    name = builtins.elemAt micLink 1;
    match = ''SUBSYSTEM=="sound", KERNEL=="pcmC[0-9]*D${index}c"'';
  in if builtins.head micLink == "path" then ''
    ${match}, IMPORT{builtin}="path_id"
    ${match}, ENV{ID_PATH}=="${name}", OWNER:="seat-mic"
    ${match}, ENV{ID_PATH_WITH_USB_REVISION}=="${name}", OWNER:="seat-mic"
  '' else ''
    ${match}, SUBSYSTEMS=="usb", IMPORT{builtin}="usb_id"
    ${match}, ENV{ID_SERIAL}=="?*", ENV{ID_USB_INTERFACE_NUM}=="?*", ENV{.HALMASUIT_MIC}="$env{ID_BUS}-$env{ID_SERIAL}-$env{ID_USB_INTERFACE_NUM}"
    ${match}, ENV{ID_SERIAL}=="?*", ENV{ID_USB_INTERFACE_NUM}=="", ENV{.HALMASUIT_MIC}="$env{ID_BUS}-$env{ID_SERIAL}"
    ${match}, ENV{.HALMASUIT_MIC}=="${name}", OWNER:="seat-mic"
  '';
  restriction = "72-halmasuit-seat-devices";
  fallback = "75-halmasuit-seat-root";
  marker = "/run/udev/rules.d/${restriction}.rules";
  rootOnly = "/run/udev/rules.d/${fallback}.rules";
  rule = name: pkgs.writeTextDir "lib/udev/rules.d/${name}.rules";

  # 50-udev-default imports usb_id and 70-uaccess adds the access tags.
  # Intercept before 73-seat-late can queue the uaccess builtin. udev
  # applies node permissions only after processing the whole event.
  restrict = rule restriction ''
    ACTION=="remove", GOTO="halmasuit_end"
    ENV{MAJOR}=="", GOTO="halmasuit_end"

    # udevd also processes static nodes at startup outside the event loop.
    # Keep tags off this line, even TAG-= would export a static tag.
    SUBSYSTEM=="sound", KERNEL=="seq|timer", OWNER:="0", GROUP:="0", MODE:="0600", OPTIONS+="static_node=snd/seq", OPTIONS+="static_node=snd/timer"
    SUBSYSTEM=="sound|video4linux|media|dvb|cec", GOTO="halmasuit_private"
    SUBSYSTEM=="firewire", ENV{IEEE1394_UNIT_FUNCTION_AUDIO}=="1", GOTO="halmasuit_private"
    SUBSYSTEM=="firewire", ENV{IEEE1394_UNIT_FUNCTION_MIDI}=="1", GOTO="halmasuit_private"
    SUBSYSTEM=="firewire", ENV{IEEE1394_UNIT_FUNCTION_VIDEO}=="1", GOTO="halmasuit_private"

    # usbfs exposes the whole composite device. Match audio, still image,
    # video and audio/video interfaces, including on non-media device classes.
    SUBSYSTEM!="usb", GOTO="halmasuit_end"
    ENV{DEVTYPE}!="usb_device", GOTO="halmasuit_end"
    ATTR{bDeviceClass}=="01|06|0e|10", GOTO="halmasuit_private"
    ENV{ID_USB_INTERFACES}=="*:01????:*|*:06????:*|*:0e????:*|*:10????:*", GOTO="halmasuit_private"
    ENV{ID_GPHOTO2}!="?*", GOTO="halmasuit_end"

    LABEL="halmasuit_private"
    ENV{.HALMASUIT_PRIVATE}="1", OWNER="0", GROUP:="0", MODE:="0600"
    # TAG-= removes only the current tag, and takes no wildcards. Reset
    # access-tagged nodes, retaining the seat tag assigned by 71-seat.
    TAG=="uaccess|xaccess-*", TAG=="seat", TAG="seat"
    TAG=="uaccess|xaccess-*", TAG="halmasuit-private"
    LABEL="halmasuit_end"
  '';

  # Only the real root has provider identities. Defer exceptions until
  # 73-seat-late has inherited ID_SEAT. Missing ID_SEAT means seat0.
  providers = rule "74-halmasuit-seat-providers" ''
    ENV{.HALMASUIT_PRIVATE}!="1", GOTO="halmasuit_end"
    ENV{ID_SEAT}=="?*", ENV{ID_SEAT}!="seat0", GOTO="halmasuit_root"
    SUBSYSTEM=="sound", KERNEL=="controlC[0-9]*|pcmC[0-9]*D[0-9]*p", OWNER:="seat-output"
    ${micRule}
    SUBSYSTEM=="video4linux", KERNEL=="video[0-9]*", ENV{ID_V4L_CAPABILITIES}=="*:capture:*", OWNER:="seat-camera"
    LABEL="halmasuit_root"
    OWNER:="0"
    LABEL="halmasuit_end"
  '';

  # The real root's 74 rule finalizes owners first. If it goes away,
  # including on a rollback, no provider gets new devices.
  initrdOwners = rule fallback ''
    ENV{.HALMASUIT_PRIVATE}=="1", OWNER:="0"
  '';

  ready.unitConfig.AssertFileNotEmpty = [
    marker
    rootOnly
    "/etc/udev/rules.d/${restriction}.rules"
    "/etc/udev/rules.d/74-halmasuit-seat-providers.rules"
  ];

  # A live switch cannot establish that old raw handles are gone. Compare
  # the entire rule set since other packages can also supply device grants.
  unsafeSwitch =
    if enabled then
      ''
        ! -s ${marker} || ! -s ${rootOnly} ||
        ! /run/booted-system/etc/udev/rules.d -ef "$1/etc/udev/rules.d" ||
        ! /run/current-system/etc/udev/rules.d -ef "$1/etc/udev/rules.d"
      ''
    else
      "-e ${marker} || -e ${rootOnly}";
in
{
  config = lib.mkMerge [
    {
      # A switch runs the *incoming* generation's checks. Keep the reverse
      # guard even in single-login configurations. Older generations lacking
      # this check and administrative overrides require operational discipline.
      system.preSwitchChecks.halmasuitSeatDevices = ''
        case "$2" in
          switch|test)
            if [[ ${lib.trim unsafeSwitch} ]]; then
              echo "Changing Halmasuit seat device policy requires nixos-rebuild boot and a reboot. Open device handles survive live permission changes." >&2
              exit 1
            fi
            ;;
        esac
      '';
    }

    (lib.mkIf enabled {
      assertions =
        map
          (user: {
            assertion = config.users.users.${user}.isSystemUser or false;
            message = "Halmasuit fast user switching requires the dedicated ${user} system account.";
          })
          ([ "seat-output" "seat-camera" ] ++ lib.optional (mic != null) "seat-mic");

      # Stage-one tmpfiles install the rules that survive switch-root.
      # Older nixpkgs still expose a choice of initrd implementations.
      boot.initrd.systemd.enable =
        lib.mkIf (options.boot.initrd.systemd.enable.visible or true) true;
      boot.initrd.services.udev.packages = [
        restrict
        initrdOwners
      ];
      services.udev.packages = [
        restrict
        providers
      ];

      # 50-udev-default and tmpfiles can briefly restore group access to
      # static ALSA nodes on daemon startup. Guard lookup independently.
      # logind also follows static_node-tags/uaccess links for these nodes
      # without checking the dynamic tags when no driver is loaded.
      boot.initrd.systemd.tmpfiles.settings.halmasuit."/dev/snd".d.mode = "0700";
      systemd.tmpfiles.rules = [
        "d /dev/snd 0700 root root -"
        "a /dev/snd - - - - u::rwx,u:seat-output:r-x,${lib.optionalString (mic != null) "u:seat-mic:--x,"}g::---,m::r-x,o::---"
      ];
      systemd.services.systemd-logind.serviceConfig.InaccessiblePaths = [ "-/dev/snd" ];

      # Only stage 1 writes these files. Copy the deny rules into /run,
      # which survives switch-root. Even an older generation without the
      # pre-switch check then leaves a root-only fallback for hotplug.
      boot.initrd.systemd.tmpfiles.settings.halmasuit.${marker}.C.argument =
        "/etc/udev/rules.d/${restriction}.rules";
      boot.initrd.systemd.tmpfiles.settings.halmasuit.${rootOnly}.C.argument =
        "/etc/udev/rules.d/${fallback}.rules";
      systemd.sockets.halmasuit-session = ready;
      systemd.services.halmasuit-session = ready;
      systemd.services.halmasuit = lib.mkIf cfg.enable ready;
      systemd.services.halmasuit-seat-ready = lib.mkIf cfg.fromInitrd.enable ready;
    })
  ];
}
