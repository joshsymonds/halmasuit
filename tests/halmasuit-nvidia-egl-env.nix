# tests/halmasuit-nvidia-egl-env.nix — regression gate for the
# NVIDIA EGL environment, initrd-only graphics link and shared
# device-node setup in the initrd and rootfs units.
#
# Why this exists: we cannot replicate the actual NVIDIA-EGL failure
# in CI (consumer Blackwell + single GPU has no passthrough route to
# a guest VM; the headless test substrate is virtio-gpu-pci). What we
# CAN catch deterministically is the SHAPE of the unit — every
# regression we've hit so far that this gate covers showed up as
# either (a) the wrong/missing env var on the halmasuit.service
# definition or (b) a writeShellScript referenced from the unit but
# not baked into the initramfs storePaths closure.
#
# Evaluate the initramfs and rootfs services on a synthetic NVIDIA
# system. The shell test checks their settings, reads EGL descriptors,
# runs the module's devnodes script and scans initrd text files.

{
  system,
  nixpkgs,
  halmasuit,
  halmasuit-session,
  halmasuit-luks,
}:

let
  pkgs = import nixpkgs { inherit system; };

  # Give the stand-in its own store path so a hardcoded Mesa link
  # cannot pass the NVIDIA backend check.
  stubNvidiaPackage = pkgs.runCommand "stub-nvidia" { } ''
    ln -s ${pkgs.mesa} "$out"
  '';
  stubExtraStorePaths = [ pkgs.egl-wayland pkgs.egl-gbm ];

  expectedConfigDirs = pkgs.lib.makeSearchPath
    "share/egl/egl_external_platform.d"
    stubExtraStorePaths;

  # Evaluate the halmasuit module against a synthetic NixOS config.
  # The bare-minimum extras (fileSystems, bootloader, stateVersion)
  # exist solely to satisfy NixOS's required-option assertions; we
  # don't read anything from them.
  testEval = nixpkgs.lib.nixosSystem {
    inherit system;
    modules = [
      ../nix/module.nix
      ({ ... }: {
        services.halmasuit = {
          fromInitrd.enable = true;
          package           = halmasuit;
          session.package   = halmasuit-session;
          luks.package      = halmasuit-luks;
          greeterUid        = 999;
          greeterGroup      = "halmasuit-greeter";
          compositorUid     = 998;

          rendering = {
            backend               = "nvidia";
            nvidiaPackage         = stubNvidiaPackage;
            extraInitrdStorePaths = stubExtraStorePaths;
          };

          greeterCommand = "${pkgs.writeShellScript "halmasuit-test-greeter" ''
            exec ${pkgs.coreutils}/bin/sleep infinity
          ''}";

          # Epic #42 R4: assert the diagnostic trace option wires onto
          # the broker's systemd Environment= when enabled.
          diagnostic.brokerTraceFrames = true;
        };

        systemd.services.halmasuit-greeter-setup.script = "true";
        users.users.halmasuit-greeter = {
          isSystemUser = true;
          uid          = 999;
          group        = "halmasuit-greeter";
        };
        users.groups.halmasuit-greeter.gid = 999;
        users.users.halmasuit-compositor = {
          isSystemUser = true;
          uid          = 998;
          group        = "halmasuit-greeter";
        };

        # Required-option stubs. Nothing reads these.
        fileSystems."/" = { device = "/dev/disk/by-label/nixos"; fsType = "ext4"; };
        boot.loader.systemd-boot.enable = true;
        system.stateVersion = "26.05";
      })
    ];
  };

  cfg = testEval.config;
  cdi = "nvidia-container-toolkit-cdi-generator.service";
  rootOnly = (testEval.extendModules {
    modules = [{
      services.halmasuit.enable = true;
      services.halmasuit.fromInitrd.enable = pkgs.lib.mkForce false;
    }];
  }).config;
  followsCdi = unit:
    builtins.elem cdi unit.after
    && !(builtins.elem cdi unit.requires)
    && !(builtins.elem cdi unit.wants);
  restricted = (testEval.extendModules {
    modules = [{
      services.halmasuit.rendering.nvidiaDeviceGid = 912;
      services.halmasuit.luks = {
        passphraseRuntimePath = "/run/secret";
        passphraseVolumes = [ "/dev/vdb" "/dev/disk/by-uuid/1234-abcd" ];
      };
    }];
  }).config;
  restrictedGroups = restricted.systemd.services."halmasuit-greeter@".serviceConfig.SupplementaryGroups;
  restrictedRule = ''OWNER="998", GROUP="912", MODE="0660"'';
  responder = restricted.boot.initrd.systemd.services.halmasuit-luks.serviceConfig.ExecStart;
  missingVolumes = (testEval.extendModules {
    modules = [{
      services.halmasuit.luks.passphraseRuntimePath = "/run/secret";
      users.users.gpu-client = { isNormalUser = true; extraGroups = [ "video" ]; };
    }];
  }).config;
  collision = (testEval.extendModules {
    modules = [{ services.halmasuit.rendering.nvidiaDeviceGid = cfg.users.groups.video.gid; }];
  }).config;
  videoGid = toString cfg.users.groups.video.gid;
  svc = cfg.boot.initrd.systemd.services.halmasuit;

  greeter = cfg.systemd.services."halmasuit-greeter@";
  greeterEnv = greeter.environment;
  greeterEnvFlat = builtins.concatStringsSep "\n"
    (pkgs.lib.mapAttrsToList (k: v: "${k}=${toString v}") greeterEnv);
  brokerSvc = cfg.systemd.services."halmasuit-session";
  brokerEnv = brokerSvc.environment;
  brokerEnvFlat = builtins.concatStringsSep "\n"
    (pkgs.lib.mapAttrsToList (k: v: "${k}=${toString v}") brokerEnv);

  # The initramfs closure ROOTS. Each entry is a submodule attrset
  # `{ source, target, enable, dlopen }` — `.source` is the /nix/store
  # path that NixOS copies into the cpio. The devnodes script and
  # the tools it invokes need separate entries (check #6).
  initrd = cfg.boot.initrd.systemd;
  initrdStorePaths = map (e: "${e.source}") initrd.storePaths;

  # Check these exact Rust ELFs and the generated unit directory at
  # evaluation time. The text scan skips ELFs and directories, and
  # building the unit directory alone would pull both releases back in.
  # Any other entry, including a new script, still goes through file(1).
  nonTextPaths = [
    "${halmasuit}/bin/halmasuit-bootstrap"
    "${halmasuit}/bin/halmasuit"
    "${halmasuit}/bin/halmasuit-tty-graphics"
    "${halmasuit-luks}/bin/halmasuit-luks"
    "${initrd.contents."/etc/systemd/system".source}"
  ];
  scanPaths = builtins.filter (path: !builtins.elem path nonTextPaths) initrdStorePaths;

  # Keep every path for reference matching and diagnostics. Only the
  # scan list below needs the string contexts that realize the files.
  manifest = builtins.unsafeDiscardStringContext (builtins.concatStringsSep "\n" initrdStorePaths);

  # Service definition fields — we assert against the structured
  # values that NixOS will use to render the unit, not the rendered
  # text itself (which has `text = null` when the unit comes from
  # services.X; the rendered output lives in a sibling derivation).
  serviceEnv         = svc.environment;
  serviceExecPre     = builtins.concatStringsSep "\n" svc.serviceConfig.ExecStartPre;
  rootfsExecPre      = builtins.concatStringsSep "\n"
    cfg.systemd.services.halmasuit.serviceConfig.ExecStartPre;
  seatReadyExec = builtins.concatStringsSep "\n"
    cfg.systemd.services.halmasuit-seat-ready.serviceConfig.ExecStart;
  rootfsUdevRules = cfg.services.udev.extraRules;
  initrdUdevRules = cfg.boot.initrd.services.udev.rules;
  modprobeConfig = cfg.boot.extraModprobeConfig;
  initrdModprobePath = cfg.boot.initrd.systemd.contents."/etc/modprobe.d/nixos.conf".source;
  accessTagPackage = pkgs.lib.findFirst
    (p: pkgs.lib.hasInfix "70-halmasuit-nvidia-access" (toString p))
    null
    cfg.services.udev.packages;

  # Pull the nvidia-devnodes script out of ExecStartPre — used by
  # the script-runtime simulation in check #7 below.
  devnodesScriptPath = pkgs.lib.findFirst
    (s: pkgs.lib.hasInfix "halmasuit-nvidia-devnodes" (toString s))
    null
    svc.serviceConfig.ExecStartPre;

  # Stringify env for grep — `Environment=KEY=value` is the unit-file
  # shape NixOS will emit, but the structured `environment` attrset
  # is the source of truth.
  envFlat = builtins.concatStringsSep "\n"
    (pkgs.lib.mapAttrsToList (k: v: "${k}=${toString v}") serviceEnv);
in
assert builtins.elem "halmasuit-greeter-setup.service" greeter.wants;
assert builtins.elem "halmasuit-greeter-setup.service" greeter.after;
assert builtins.all (path: builtins.elem path initrdStorePaths) nonTextPaths;
assert builtins.elem devnodesScriptPath scanPaths;
assert accessTagPackage != null;
assert followsCdi cfg.systemd.services.halmasuit-seat-ready;
assert followsCdi rootOnly.systemd.services.halmasuit;
assert !(builtins.elem cdi svc.after);
assert restricted.users.groups.halmasuit-nvidia.gid == 912;
assert builtins.elem "halmasuit-nvidia" restrictedGroups;
assert !(builtins.elem "video" restrictedGroups);
assert pkgs.lib.hasInfix restrictedRule restricted.services.udev.extraRules;
assert pkgs.lib.hasInfix restrictedRule restricted.boot.initrd.services.udev.rules;
assert pkgs.lib.hasInfix "NVreg_DeviceFileGID=912" restricted.boot.extraModprobeConfig;
assert builtins.any (pkgs.lib.hasInfix "persistent access to the video group") missingVolumes.warnings;
assert builtins.any (a: !a.assertion && pkgs.lib.hasInfix "nvidiaDeviceGid" a.message)
  collision.assertions;
assert pkgs.lib.hasSuffix '' --passphrase-from "/run/secret" --volume "/dev/vdb" --volume "/dev/disk/by-uuid/1234-abcd"'' responder;
assert builtins.any (a: !a.assertion && pkgs.lib.hasInfix "passphraseVolumes" a.message)
  missingVolumes.assertions;
pkgs.runCommand "halmasuit-nvidia-egl-env-gate" { } ''
  set -eu

  mkdir -p $out

  cat > $out/service.env <<'EOF'
${envFlat}
EOF

  cat > $out/exec-start-pre.txt <<'EOF'
${serviceExecPre}
EOF

  cat > $out/rootfs-exec-start-pre.txt <<'EOF'
${rootfsExecPre}
EOF

  cat > $out/seat-ready-exec.txt <<'EOF'
${seatReadyExec}
EOF
  cat > $out/rootfs-udev.rules <<'EOF'
${rootfsUdevRules}
EOF
  cat > $out/initrd-udev.rules <<'EOF'
${initrdUdevRules}
EOF
  cat > $out/modprobe.conf <<'EOF'
${modprobeConfig}
EOF

  cat > $out/initrd-store-paths.txt <<'EOF'
${manifest}
EOF

  cat > $out/broker.env <<'EOF'
${brokerEnvFlat}
EOF

  fail() {
    echo "──── halmasuit.service environment ──"
    cat $out/service.env
    echo "──── initrd halmasuit.service ExecStartPre ─"
    cat $out/exec-start-pre.txt
    echo "──── rootfs halmasuit.service ExecStartPre ─"
    cat $out/rootfs-exec-start-pre.txt
    echo "──── initramfs storePaths ───────────"
    cat $out/initrd-store-paths.txt
    echo "─────────────────────────────────────"
    echo "FAIL: $1"
    exit 1
  }

  # ── (1) Env: __EGL_EXTERNAL_PLATFORM_CONFIG_DIRS ─────────────────
  expected='__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS=${expectedConfigDirs}'
  grep -qF "$expected" $out/service.env \
    || fail "missing env line: $expected"

  # ── (2) Sibling env: NVIDIA glvnd ICD pointer ────────────────────
  grep -qF '__EGL_VENDOR_LIBRARY_FILENAMES=' $out/service.env \
    || fail "__EGL_VENDOR_LIBRARY_FILENAMES env missing"
  grep -qF '__GLX_VENDOR_LIBRARY_NAME=nvidia' $out/service.env \
    || fail '__GLX_VENDOR_LIBRARY_NAME=nvidia missing'

  # The supervisor supplies the graphics environment to the greeter.
  cat > $out/greeter.env <<'EOF'
${greeterEnvFlat}
EOF
  echo "── greeter.env ──────────────────────────────────────────────"
  cat $out/greeter.env
  echo "────────────────────────────────────────────────────────────"
  grep -qF '__EGL_VENDOR_LIBRARY_FILENAMES=' $out/greeter.env \
    || fail "Epic #42 R2: __EGL_VENDOR_LIBRARY_FILENAMES missing on halmasuit-greeter@.service env"
  grep -qF '__GLX_VENDOR_LIBRARY_NAME=nvidia' $out/greeter.env \
    || fail "Epic #42 R2: __GLX_VENDOR_LIBRARY_NAME=nvidia missing on halmasuit-greeter@.service env"
  grep -qF '__EGL_EXTERNAL_PLATFORM_CONFIG_DIRS=' $out/greeter.env \
    || fail "Epic #42 R2: __EGL_EXTERNAL_PLATFORM_CONFIG_DIRS missing on halmasuit-greeter@.service env"

  # ── (2c) Epic #42 R4: brokerTraceFrames option wires Environment= ─
  # The option `services.halmasuit.diagnostic.brokerTraceFrames` is
  # set to `true` in the test config above; the unit's Environment=
  # MUST therefore carry `HALMASUIT_BROKER_TRACE_FRAMES=1` so the
  # broker's `wire_trace` module reads it at startup and turns on
  # frame logging. Defends against a future refactor that renames
  # the env key, or moves the wire into a drop-in that doesn't get
  # rendered, etc.
  grep -qF 'HALMASUIT_BROKER_TRACE_FRAMES=1' $out/broker.env \
    || fail "Epic #42 R4: HALMASUIT_BROKER_TRACE_FRAMES=1 missing on halmasuit-session.service env (option wired but not propagated)"

  # ── (3) Descriptor dirs actually contain *.json plugins ──────────
  for d in $(echo '${expectedConfigDirs}' | tr ':' ' '); do
    [ -n "$(ls $d/*.json 2>/dev/null)" ] \
      || fail "plugin descriptor dir $d has no *.json files"
  done

  # ── (4) Only the initrd may replace the graphics driver link ─────
  # A rootfs restart must leave NixOS's full graphics farm intact.
  link='${pkgs.coreutils}/bin/ln -sfn ${stubNvidiaPackage} /run/opengl-driver'
  grep -qxF "$link" $out/exec-start-pre.txt \
    || fail "initrd ExecStartPre missing NVIDIA driver link"
  if grep -qF /run/opengl-driver $out/rootfs-exec-start-pre.txt; then
    fail "rootfs ExecStartPre touches the system graphics driver link"
  fi
  grep -qE '/bin/install -d .* /run/halmasuit$' $out/exec-start-pre.txt \
    || fail "ExecStartPre missing runtime directory setup"
  grep -qE 'halmasuit-nvidia-devnodes' $out/exec-start-pre.txt \
    || fail "ExecStartPre missing halmasuit-nvidia-devnodes"
  grep -vxF "$link" $out/exec-start-pre.txt | cmp -s - $out/rootfs-exec-start-pre.txt \
    || fail "rootfs ExecStartPre must retain the shared initrd setup"
  grep -qF '${devnodesScriptPath}' $out/seat-ready-exec.txt \
    || fail "surviving compositor has no rootfs NVIDIA permission repair"

  # Active logind sessions need the tag before 73-seat-late.rules;
  # the base owner/group/mode rule in 99-local.rules must apply in
  # both stages, including when rootfs udev revisits inherited nodes.
  tagRules='${accessTagPackage}/lib/udev/rules.d/70-halmasuit-nvidia-access.rules'
  for node in nvidiactl nvidia-modeset 'nvidia[0-9]*' nvidia-uvm nvidia-uvm-tools; do
    grep -qF "KERNEL==\"$node\", TAG+=\"uaccess\"" "$tagRules" \
      || fail "missing early uaccess tag for $node"
    rule="KERNEL==\"$node\", OWNER=\"998\", GROUP=\"${videoGid}\", MODE=\"0660\""
    grep -qF "$rule" $out/initrd-udev.rules \
      || fail "missing restrictive initrd rule for $node"
    grep -qF "$rule" $out/rootfs-udev.rules \
      || fail "missing restrictive rootfs rule for $node"
  done
  grep -qF 'options nvidia NVreg_DeviceFileMode=0660 NVreg_DeviceFileUID=998 NVreg_DeviceFileGID=${videoGid}' $out/modprobe.conf \
    || fail "NVIDIA module may create world-writable nodes before reconciliation"
  grep -qF 'options nvidia NVreg_DeviceFileMode=0660 NVreg_DeviceFileUID=998 NVreg_DeviceFileGID=${videoGid}' '${initrdModprobePath}' \
    || fail "restrictive NVIDIA module defaults missing from initrd"
  [ -n '${builtins.concatStringsSep " " greeter.serviceConfig.SupplementaryGroups}' ] \
    || fail "greeter has no NVIDIA device group"
  grep -qF 'video' <<<'${builtins.concatStringsSep " " greeter.serviceConfig.SupplementaryGroups}' \
    || fail "greeter cannot access group-owned NVIDIA nodes"

  # ── (5) The devnodes script IS in initramfs storePaths ───────────
  # THE gen-383 regression gate. NixOS's initrd-builder follows
  # transitive closures of storePaths roots — it does NOT scan unit
  # text for additional refs. A writeShellScript referenced from a
  # unit but absent from storePaths lands in the unit file but not
  # in the cpio, and systemd dies with status=203/EXEC.
  grep -qE 'halmasuit-nvidia-devnodes' $out/initrd-store-paths.txt \
    || fail "halmasuit-nvidia-devnodes not in boot.initrd.systemd.storePaths"

  # ── (7) Script-runtime simulation: nvidia-devnodes against
  #       a fixture /proc tree ─────────────────────────────────────
  # The gen-386 regression gate. Closure checks (#5, #6) verify the
  # script's binary deps are present, but they say nothing about
  # whether the script's LOGIC actually creates the expected /dev
  # nodes. Gen 386 shipped a buggy `grep '^Minor'` pattern that
  # silently matched nothing on the real /proc/driver/nvidia/gpus/*/
  # information format (which has "Device Minor:" — the line starts
  # with "Device"). Script succeeded with set -e, /dev/nvidia0 never
  # got mknod'd, libEGL_nvidia died at GBM platform registration.
  #
  # Strategy: set up a minimal fake /proc tree mimicking the kernel's
  # output format, sed-substitute the script's absolute mknod into
  # `echo` and the /dev + /proc paths into the fixture dirs, then
  # assert the expected mknod-calls fire by grepping stdout.
  echo "── script-runtime simulation ─────────────────────────────"
  fixture=$TMPDIR/devnode-fixture
  mkdir -p $fixture/proc/driver/nvidia/gpus/0/ $fixture/dev
  printf 'Model:         NVIDIA TestGPU\nDevice Minor: \t 0\n' \
    > $fixture/proc/driver/nvidia/gpus/0/information
  printf 'Character devices:\n  1 mem\n235 nvidia-uvm\n' \
    > $fixture/proc/devices

  # Simulate device creation with ordinary files because Nix builders
  # cannot mknod. Keep the parser and reconciliation flow intact;
  # substitute the character-device check with existence only here.
  # Existing nvidiactl exercises repair rather than creation.
  : > $fixture/dev/nvidiactl
  patched=$TMPDIR/script-patched.sh
  ${pkgs.gnused}/bin/sed \
    -e "s|/nix/store/[^/]*-coreutils[^/]*/bin/mknod|mknod_fixture|g" \
    -e "s|/nix/store/[^/]*-coreutils[^/]*/bin/chmod|echo CHMOD|g" \
    -e "s|/nix/store/[^/]*-coreutils[^/]*/bin/chown|echo CHOWN|g" \
    -e 's/\[ ! -c "$node" \]/[ ! -e "$node" ]/' \
    -e "s|/proc/driver|$fixture/proc/driver|g" \
    -e "s|/proc/devices|$fixture/proc/devices|g" \
    -e "s|/dev/nvidia|$fixture/dev/nvidia|g" \
    "${devnodesScriptPath}" > $patched
  chmod +x $patched

  # The helper creates a fixture file and records the exact mknod args.
  cat > $TMPDIR/fixture-helper.sh <<'EOF'
  mknod_fixture() {
    echo "MKNOD $*"
    shift 2
    : > "$1"
  }
EOF

  echo "── patched script output ────────────────────────"
  set +e
  sim_out=$(${pkgs.bash}/bin/bash -c 'source "$1"; source "$2"' _ $TMPDIR/fixture-helper.sh $patched 2>&1)
  sim_rc=$?
  set -e
  echo "$sim_out"
  [ $sim_rc -eq 0 ] || fail "script returned non-zero rc=$sim_rc"

  echo "── verifying expected mknod calls ────────────────"
  if echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qE 'MKNOD.*nvidiactl'; then
    fail "existing nvidiactl was recreated"
  fi
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qF "CHMOD 0660 $fixture/dev/nvidiactl" \
    || fail "existing nvidiactl was not restricted"
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qF "CHOWN 998:${videoGid} $fixture/dev/nvidiactl" \
    || fail "existing nvidiactl was not assigned to renderer and greeter"
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qF "MKNOD -m 660 $fixture/dev/nvidia0 c 195 0" \
    || fail "new nvidia0 was not created with restricted permissions"
  if echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qE 'MKNOD -m 666|CHMOD 0666'; then
    fail "NVIDIA script creates or restores world-writable nodes"
  fi
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qE 'MKNOD.*nvidia0 c 195 0' \
    || fail "no mknod for /dev/nvidia0 (regex broke?)"
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qE 'MKNOD.*nvidia-modeset c 195 254' \
    || fail "no mknod for /dev/nvidia-modeset"
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qE 'MKNOD.*nvidia-uvm c 235 0' \
    || fail "no mknod for /dev/nvidia-uvm (uvm major regex broke?)"
  echo "$sim_out" | ${pkgs.gnugrep}/bin/grep -qE 'MKNOD.*nvidia-uvm-tools c 235 1' \
    || fail "no mknod for /dev/nvidia-uvm-tools"

  # On the real host the UVM nodes already exist at the rootfs handoff.
  repaired=$(${pkgs.bash}/bin/bash -c 'source "$1"; source "$2"' _ $TMPDIR/fixture-helper.sh $patched)
  for node in nvidia-uvm nvidia-uvm-tools; do
    grep -Fxq "CHMOD 0660 $fixture/dev/$node" <<<"$repaired" \
      || fail "existing $node was not restricted"
    grep -Fxq "CHOWN 998:${videoGid} $fixture/dev/$node" <<<"$repaired" \
      || fail "existing $node has the wrong owner or group"
  done

  # A preexisting symlink must fail closed before chmod/chown can
  # follow it to an unrelated target.
  rm $fixture/dev/nvidiactl
  ln -s $fixture/dev/nvidia0 $fixture/dev/nvidiactl
  set +e
  symlink_out=$(${pkgs.bash}/bin/bash -c 'source "$1"; source "$2"' _ $TMPDIR/fixture-helper.sh $patched 2>&1)
  symlink_rc=$?
  set -e
  [ $symlink_rc -ne 0 ] || fail "symlinked NVIDIA node was accepted"
  echo "$symlink_out" | ${pkgs.gnugrep}/bin/grep -qF 'refusing symlink' \
    || fail "symlink failure lacked the expected diagnostic"
  if echo "$symlink_out" | ${pkgs.gnugrep}/bin/grep -qE '^CHMOD |^CHOWN '; then
    fail "symlink target was modified"
  fi

  # ── (6) Every text-format storePaths entry's /nix/store refs are
  #       ALSO in storePaths ────────────────────────────────────────
  # THE gen-384 regression gate. make-initrd-ng walks runtime deps
  # via ELF RUNPATH/NEEDED only — for text files (shell scripts,
  # config files, etc.), /nix/store references inside the body are
  # NOT followed. So every binary a script INVOKES via absolute path
  # must be listed as its OWN storePaths entry. The gen-384 failure
  # mode: the devnodes script was in storePaths, but its bare
  # gnugrep ref was not, and systemd's ExecStartPre crashed with
  # "/nix/store/.../gnugrep-3.12/bin/grep: No such file or directory".
  #
  # The check: extract every /nix/store/HASH-NAME prefix referenced
  # by any text-format storePaths entry, then for each one verify
  # SOME storePaths entry has that prefix (the binary must be
  # reachable as a storePaths entry; make-initrd-ng will resolve
  # the rest via the directory walk).
  #
  # Tools: file(1) to classify (skip ELF — those follow runpath),
  # grep -oP to extract refs.
  echo "── closure check: text-format storePaths entries ─────────"
  any_failed=0
  while IFS= read -r entry; do
    [ -z "$entry" ] && continue
    if [ ! -e "$entry" ]; then continue; fi
    # ELF: make-initrd-ng follows RUNPATH, skip the text-scan check.
    if ${pkgs.file}/bin/file -bL "$entry" 2>/dev/null | grep -q ELF; then
      continue
    fi
    # Some "entries" are directories (e.g. a package root). For
    # those, make-initrd-ng walks the contents — each file gets
    # its own pass through copy_file, ELF deps are followed. We
    # only need to scan PLAIN-TEXT files at storePaths leaves.
    if [ -d "$entry" ]; then continue; fi
    if ! ${pkgs.file}/bin/file -bL "$entry" 2>/dev/null | grep -qiE 'text|script'; then
      continue
    fi
    refs=$(${pkgs.gnugrep}/bin/grep -oP '/nix/store/[a-z0-9]{32}-[^/[:space:]"'"'"']+' "$entry" 2>/dev/null | sort -u || true)
    [ -z "$refs" ] && continue
    while IFS= read -r ref; do
      [ -z "$ref" ] && continue
      # Extract the store-prefix (everything up to the second `/`
      # under /nix/store/). A ref like
      # `/nix/store/HASH-coreutils-9.10/bin/cut` reduces to
      # `/nix/store/HASH-coreutils-9.10`.
      prefix=$(echo "$ref" | ${pkgs.gnugrep}/bin/grep -oP '^/nix/store/[a-z0-9]{32}-[^/]+')
      # Does ANY storePaths entry have this prefix?
      if ! ${pkgs.gnugrep}/bin/grep -qxF "$prefix" $out/initrd-store-paths.txt \
        && ! ${pkgs.gnugrep}/bin/grep -q "^$prefix/" $out/initrd-store-paths.txt; then
        echo "  MISS: $entry refs $ref"
        echo "        but $prefix not in storePaths"
        any_failed=1
      fi
    done <<EOF
$refs
EOF
  done <<'EOF'
${builtins.concatStringsSep "\n" scanPaths}
EOF
  if [ "$any_failed" -ne 0 ]; then
    fail "text-format storePaths entries reference paths not in storePaths"
  fi

  echo "halmasuit-nvidia-egl-env-gate: PASS"
''
