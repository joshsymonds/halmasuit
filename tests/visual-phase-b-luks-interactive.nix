# visual-phase-b-luks-interactive — interactive LUKS unlock gate.
#
# The end-to-end proof that the initramfs interactive unlock works
# (epic req 11): halmasuit-luks runs WITHOUT --passphrase-from, so it
# maps a real Wayland prompt over halmasuit's wallpaper, and the volume
# is unlocked by TYPING the passphrase — keystrokes flow
# machine.send_chars → QEMU keyboard → halmasuit's initramfs libinput →
# the seat → wl_keyboard → halmasuit-luks. Without the initramfs
# keyboard wiring (task #7) this prompt would receive nothing.
#
# Asserts:
#   - The unprivileged renderer handles the prompt before switch-root
#     and the same PID still has empty capability sets in the rootfs.
#   - LuksPromptShown is emitted (the interactive prompt mapped).
#   - The prompt was handled via the centered, self-sized window path
#     (NOT fullscreen) — the windowed-path log line (centering math
#     itself is unit-tested in drm::centered_origin).
#   - A rejected passphrase produces a fresh, empty retry prompt.
#   - The corrected passphrase unlocks /dev/mapper/test-luks-data and the
#     boot proceeds to the rootfs (multi-user.target).
#
# The non-interactive matrix covers the file responder and session goldens.

{
  system,
  nixpkgs,
  niri-flake,
  dms,
  dank-greeter,
  halmasuit-debug,
  halmasuit-luks,
  halmasuit-session,
  halmasuit-vm-client,
}:

let
  inputs = import ./phase-b-inputs.nix { inherit pkgs; };
  pkgs = import nixpkgs {
    inherit system;
    config.allowUnfree = true;
  };
in
pkgs.testers.runNixOSTest {
  name = "visual-phase-b-luks-interactive";

  skipTypeCheck = true;

  nodes.machine = {
    # The graphical agent must receive both attempts, including Enter.
    boot.kernelParams = [ "rd.systemd.mask=systemd-ask-password-console.path" ];
    imports = [
      ../nix/module.nix
      (import ./lib/phase-b-golden.nix {
        wallpaper = {
          type = "image";
          source = ./fixtures/wallpaper.png;
        };
        lukshape    = "side-volume";
        interactive = true;
        inherit halmasuit-debug halmasuit-luks halmasuit-session
                halmasuit-vm-client niri-flake dms dank-greeter;
        wallpaperStorePaths = [ ./fixtures/wallpaper.png ];
      })
    ];
  };

  testScript = ''
    import sys

    sys.path.insert(0, "${inputs.scripts}")
    import phase_b_testscript as boot

    PASSPHRASE = "luks-test-unlock-secret"

    # ── First boot: format the side volume, then crash ───────────────
    # /dev/vdb has no LUKS header yet, so the unlock unit's `isLuks`
    # guard skips on this boot. We luksFormat it, then crash; the second
    # boot's unlock unit then drives systemd-cryptsetup, which asks for
    # the passphrase.
    machine.start()
    machine.wait_for_unit("multi-user.target")
    first_boot = machine.succeed("journalctl -b -u halmasuit-luks -o cat")
    assert "prompt committed" not in first_boot, "no volume needs a prompt yet"
    machine.succeed(
        f"printf '{PASSPHRASE}' | "
        "cryptsetup luksFormat -q --iter-time 1 /dev/vdb -"
    )
    machine.succeed("sync")
    machine.crash()

    # ── Second boot: the INTERACTIVE prompt + typed unlock ───────────
    # CRUCIAL: the whole unlock happens in the INITRAMFS, where the test
    # driver's shell backdoor does NOT exist (it comes up only with the
    # rootfs, post-pivot) — and the pivot is itself blocked by
    # systemd-cryptsetup waiting for this passphrase. So every step here
    # is asserted on the SERIAL CONSOLE (halmasuit + halmasuit-luks +
    # systemd-cryptsetup all log there pre-pivot), never via journalctl /
    # machine.succeed. Once the volume unlocks, the rootfs shell can
    # verify the mapper and the renderer that handled the prompt.
    machine.start()

    # The interactive agent mapped its prompt → LuksPromptShown, and
    # halmasuit handled it via the centered, self-sized window path (NOT
    # fullscreen; the centering arithmetic itself is unit-tested in
    # drm::centered_origin). The request can precede or follow the map.
    # Match both against the same forward-only console buffer.
    machine.wait_for_console_text(
        r"(?s)\A(?=.*luks_prompt_shown.*centered, self-sized)(?=.*new ask-password request)"
    )
    print("PASS: interactive LUKS prompt mapped as a centered, non-fullscreen window")

    # No rootfs opener exists yet. The same bootstrap keyboard must work
    # after a VT round trip. A deferred X would spoil the first attempt.
    machine.send_key("ctrl-alt-f2")
    machine.wait_for_console_text("VT_RELSIG_HANDLED", timeout=30)
    machine.send_key("x")
    machine.send_key("ctrl-alt-f1")
    machine.wait_for_console_text("VT_ACQSIG_HANDLED", timeout=30)

    # Type the passphrase on the emulated keyboard. This reaches the
    # agent ONLY because halmasuit wired libinput in the initramfs
    # (device enumerated) and routed keyboard focus to the prompt
    # (epic req 11 / task #7).
    machine.send_chars("incorrect")
    machine.send_key("ret")
    machine.wait_for_console_text("Failed to activate with specified passphrase")
    machine.wait_for_console_text("new ask-password request")
    machine.wait_for_console_text("disk unlock retry prompt committed")
    # Erase to empty, then correct a typo in the middle of the input.
    machine.send_chars("x")
    machine.send_key("backspace")
    machine.send_chars(PASSPHRASE[:4] + "x")
    machine.send_key("backspace")
    machine.send_chars(PASSPHRASE[4:])
    machine.send_key("ret")

    # The cipher message appears on failed attempts too. Check that
    # cryptsetup received this attempt, then verify the actual mapping.
    machine.wait_for_console_text("key size 512 bits for device /dev/vdb")
    machine.wait_for_unit("multi-user.target")
    machine.succeed("test -b /dev/mapper/test-luks-data")
    machine.succeed("journalctl -b -u halmasuit-luks -o cat | grep -F 'passphrase submitted'")
    agent = machine.succeed("journalctl -b -u halmasuit-luks -o cat")
    assert agent.count("passphrase submitted") == 2, "expected two replies"
    assert "disk unlock retry prompt committed" in agent, "missing visible retry"
    assert (
        agent.index("disk unlock prompt committed")
        < agent.index("passphrase submitted")
        < agent.index("disk unlock retry prompt committed")
        < agent.rindex("passphrase submitted")
    ), "the retry must appear between the two attempts"
    assert PASSPHRASE not in agent
    print("PASS: cryptsetup rejected the first attempt and accepted the corrected retry")
    pid = boot.check_renderer_start(
        machine, from_initrd=True, frame_audit=True, interactive=True
    )
    print(f"PASS: unprivileged renderer PID {pid} handled the prompt and survived switch-root")
  '';
}
