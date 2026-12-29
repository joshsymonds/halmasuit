# Local recording driver. Use the Phase B boot and the production nested
# session in one guest, with an export that survives both root pivots.
{ nixpkgs, packages, hexrain, niri-flake, dms, dank-greeter }:
let
  driverInputs = import ./driver-inputs.nix pkgs.lib;
  pkgs = import nixpkgs { system = "x86_64-linux"; config.allowUnfree = true; };
  # A prebuilt DMS bundle is also the input accepted by the live service.
  # Explicit single-pass Nix scenes remain useful as the comparison case.
  wallpaper = if builtins.pathExists (hexrain + "/chrome_hexrain_cells.frag")
    then { type = "hexrain"; source = hexrain; }
    else let scene = import hexrain { inherit (pkgs) lib; }; in {
      type = "shader"; source = scene.halmasuitSource pkgs; inherit (scene) uniforms;
    };
  inherit (packages) niri-hosted dms-hosted;
  traceClient = import ./lib/trace-client.nix pkgs;
  # The local capture recipe evaluates this driver with --impure.
  camera = builtins.getEnv "HALMASUIT_LAB_CAMERA_SYNC" == "1";
  # Seed the Phase B side volume once, without a setup boot per take.
  volume = pkgs.runCommand "recording-luks.qcow2" { } ''
    truncate -s 64M disk
    printf 'luks-test-unlock-secret' | ${pkgs.cryptsetup}/bin/cryptsetup \
      luksFormat -q --iter-time 1 --pbkdf pbkdf2 disk -
    ${pkgs.qemu_kvm}/bin/qemu-img convert -f raw -O qcow2 disk "$out"
  '';
in
pkgs.testers.runNixOSTest {
  name = "record-hexrain";
  skipTypeCheck = true;
  nodes.machine = { lib, ... }: {
    imports = [
      ../nix/module.nix
      ./lib/test-user.nix
      (import ./lib/phase-b-golden.nix {
        inherit wallpaper;
        wallpaperStorePaths = [ wallpaper.source ];
        lukshape = "side-volume";
        interactive = true;
        hosted = packages;
        gpu = "virtio-gpu-gl-pci";
        inherit niri-flake dms dank-greeter;
        inherit (packages) halmasuit-debug halmasuit-luks halmasuit-session halmasuit-vm-client;
      })
    ];
    services.halmasuit = {
      rendering.backend = "mesa";
      rendering.firmwareDissolve = "fit";
      diagnostic.kernelLog = true;
      diagnostic.recordFrames = "/run/hsrec/frames";
      niriSession = { enable = true; package = niri-hosted; };
    };
    # The tty agent would otherwise race the graphical prompt for Enter.
    boot.kernelParams = [ "printk.devkmsg=on" "rd.systemd.mask=systemd-ask-password-console.path" ];
    # Flush the host-visible index frequently while the recorder holds
    # its descriptor open through the shutdown pivot.
    boot.kernel.sysctl = {
      "vm.dirty_writeback_centisecs" = 5;
      "vm.dirty_expire_centisecs" = 5;
    };
    boot.initrd.kernelModules = [ "9p" "9pnet_virtio" ];
    boot.initrd.systemd.storePaths = [ "${pkgs.util-linux}/bin/mount" ];
    boot.initrd.systemd.services.halmasuit = {
      # The recording checks post-pivot liveness on the VM serial console.
      serviceConfig.StandardOutput = lib.mkForce "file:/dev/kmsg";
      environment = {
        HALMASUIT_LIVENESS_INTERVAL_MS = "25";
        HALMASUIT_FIRMWARE_CAPTURE = "/run/hsrec/firmware";
      } // lib.optionalAttrs camera {
        HALMASUIT_LAB_CAMERA_SYNC = "1";
      };
      serviceConfig.ExecStartPre = lib.mkBefore [
        "${pkgs.coreutils}/bin/mkdir -p /run/hsrec"
        "${pkgs.util-linux}/bin/mount -t 9p -o trans=virtio,version=9p2000.L,msize=524288,cache=mmap hsrec /run/hsrec"
      ];
    };
    virtualisation = {
      # Boot the same initrd directly. The local capture supplies the
      # firmware picture, independent of the VM's boot loader.
      useBootLoader = lib.mkForce false;
      useEFIBoot = lib.mkForce false;
      cores = lib.mkForce 12;
      memorySize = lib.mkForce 6144;
      qemu.package = lib.mkForce pkgs.qemu_kvm;
      qemu.options = [
        "-display egl-headless,rendernode=/dev/dri/renderD128"
        ''-virtfs local,path="$SHARED_DIR/film",mount_tag=hsrec,security_model=mapped-xattr''
      ];
    };
    # Keep Alice the sole graphical login, as in the shared Phase B arc.
    users.users.test.shell = "${pkgs.shadow}/bin/nologin";
    users.users.alice.packages = [ pkgs.quickshell dms-hosted ];
    security.pam.services.dankshell = {};
    environment.sessionVariables = {
      LIBGL_ALWAYS_SOFTWARE = "1";
      GALLIUM_DRIVER = "llvmpipe";
      MESA_LOADER_DRIVER_OVERRIDE = "llvmpipe";
      LIBGL_DRI3_DISABLE = "1";
    };
    # Match an existing desktop rather than showing the first-run tour.
    systemd.user.units."dms.service" = {
      wantedBy = [ "graphical-session.target" ];
      text = ''
        [Unit]
        PartOf=graphical-session.target
        After=graphical-session.target

        [Service]
        Environment=QS_DISABLE_CRASH_HANDLER=1
        # Keep Qt Quick on GL, but use one scene graph thread in the
        # llvmpipe guest. The threaded loop can stall after the first bar.
        Environment=QSG_RENDER_LOOP=basic
        ExecStartPre=${pkgs.coreutils}/bin/mkdir -p %h/.config/dms
        ExecStartPre=${pkgs.coreutils}/bin/touch %h/.config/dms/.firstlaunch %h/.config/dms/.changelog-2.0
        ExecStart=${traceClient "dms" "${dms-hosted}/bin/dms"}/bin/dms run --session
      '';
    };
  };
  testScript = ''
    import sys
    sys.path.insert(0, "${driverInputs.recording}")
    import record_hexrain
    record_hexrain.run(machine, "${dms-hosted}/bin/dms", "${niri-hosted}/bin/niri", "${volume}")
  '';
}
