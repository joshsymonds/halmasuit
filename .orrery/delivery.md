# Studio on Gnomon

Use only under the current Orrery shipping grant. This is a single-host Nix
delivery. The separate public preview procedure below is out of scope.
Record the accepted Halmasuit SHA as `HS` and the new nix-config SHA as
`CFG`. Never deploy a moving branch or introduce a separate Studio input.

## Publish the accepted source

1. On Vermissian use dedicated clean worktrees of `joshsymonds/halmasuit`
   and `joshsymonds/nix-config`. Check remotes, signatures, branch tips,
   hooks and unrelated changes. Fetch first. Verify the Candidate with
   `git verify-commit "$HS"` and `git merge-base --is-ancestor origin/main "$HS"`.
   If the tip diverged, return to integration and review. Preserve both
   histories. Check the accepted revision's actual quality and VM evidence,
   including login-flash. The live app checks are in `tests/studio/run`.
2. Push `git push origin "$HS:refs/heads/main"` with normal hooks. Confirm
   the remote ref by `git ls-remote origin refs/heads/main` and inspect
   the exact SHA's CI run (.github/workflows/ci.yml). Verify the revision
   is fetchable via `nix flake metadata "github:joshsymonds/halmasuit/$HS"`.
   No release tag, website, AUR or firmware operation belongs here.
3. Read nix-config's current AGENTS.md. Start at its current remote default
   branch tip. In home-manager/hosts/gnomon.nix add one home.packages item,
   `inputs.halmasuit.packages.${pkgs.stdenv.hostPlatform.system}.halmasuit-studio`.
   hosts/gnomon/continuity.nix already uses this input for the compositor,
   hosted clients and Hexrain. Keep nativeTurns true and dual 120 Hz.
   Set the existing flake.nix halmasuit URL to
   `github:joshsymonds/halmasuit/<full HS>`, preserving follows. Run
   `nix flake lock` and review the exact lock diff. Resolve unrelated churn
   before proceeding. Run the accepted checkout's `tests/studio/pin-check "$HS"`
   from nix-config. This checks the lock only. Use `tests/studio/pin-test`
   for disposable lock and consumer fixtures. The effective consumer
   checks below are mandatory on Gnomon.
4. Stage just the reviewed configuration paths. Sign with `git commit -S`,
   verify the signature and diff, record CFG, push normally and read back
   the remote ref before pulling on Gnomon. Reconcile any intervening
   upstream commits without a force push.

## Plan and activate on Gnomon only

Start an SSH shell with `ssh joshsymonds@gnomon`. **All** commands in
this section, including evaluations and Home Manager work, run there.
Check hostname, clean tree, tracking branch and absence of unrelated local
commits before `cd ~/nix-config && git pull --ff-only`. Verify HEAD equals
CFG, inspect the lock against HS and read AGENTS.md again.

Record these readings before and after activation. Identify the existing
Wayland login by ID, user and leader with loginctl, and its nested compositor
PID. Capture only process metadata, never the owner's screen or environment.

```sh
readlink -f /run/current-system /run/booted-system /nix/var/nix/profiles/system
sudo nix-env -p /nix/var/nix/profiles/system --list-generations
bootctl status
loginctl list-sessions
systemctl show halmasuit halmasuit-session -p Id -p MainPID -p ActiveState -p ExecMainStartTimestamp
pid=$(systemctl show halmasuit -p MainPID --value)
sudo readlink "/proc/$pid/exe"
pgrep -a -u "$USER" -x niri
systemctl --user show halmasuit-niri.service dms.service graphical-session.target \
  -p Id -p ActiveState -p MainPID -p ExecMainStartTimestampMonotonic -p InvocationID \
  -p FragmentPath -p DropInPaths -p BindsTo -p PartOf
systemctl --failed
```

Use `loginctl show-session "$sid" -p Leader -p Active -p Type -p Seat` for
the recorded login. Record the leader's start time and the running Niri
executable via `/proc/<MainPID>/exe`. Confirm the same login, processes,
user service invocations and responsive desktop survive the switch.

In a Bash shell over SSH, set `HS` to the verified full Halmasuit SHA. Stop on
any failure. Compare the merged compositor and Home Manager packages with
the two expected outputs from that input. Check initrd ownership and
native Hexrain in the same evaluation. A package can be in the closure
even when another module overrides the service. Save the previous system
path and generation as rollback anchors.

```sh
set -euo pipefail
export HS="${HS:?set the verified Halmasuit SHA}"
pins=$(nix eval --impure --json --expr '
  let
    flake = builtins.getFlake (toString ./.);
    input = flake.inputs.halmasuit;
  in
  assert input.rev == builtins.getEnv "HS";
  import (input.outPath + "/tests/studio/pin-consumers.nix") {
    inherit input;
    config = flake.nixosConfigurations.gnomon.config;
    user = "joshsymonds";
  }')
compositor=$(jq -er .compositor <<<"$pins")
studio=$(jq -er .studio <<<"$pins")
base=.#nixosConfigurations.gnomon.config
old=$(readlink -f /run/current-system)
next=$(nix build --no-link --print-out-paths "$base.system.build.toplevel")
nix store diff-closures "$old" "$next"
nix-store -qR "$next" | grep -Fx "$compositor"
nix-store -qR "$next" | grep -Fx "$studio"
sudo "$next/bin/switch-to-configuration" dry-activate
```

**Check the user manager separately, even if dry-activate lists no user
actions.** The system plan can exit before the per-user pass. As the
desktop user, compare both generated trees and check which definitions
actually win. Review diff exit 1 as changes. Stop on read errors.

```sh
unit=halmasuit-niri.service
systemctl --user cat "$unit" graphical-session.target dms.service
systemctl --user list-dependencies --reverse "$unit"
diff -ru --no-dereference "$old/etc/systemd/user/" "$next/etc/systemd/user/" || test "$?" -eq 1
diff -u "$old/etc/systemd/user/$unit" "$next/etc/systemd/user/$unit" || test "$?" -eq 1
```

Follow changed links and compare contents, including drop-ins, dependency
links and Home Manager's active and proposed units and activation actions.
Check the target's pinned nixpkgs
`pkgs/by-name/sw/switch-to-configuration-ng/src/main.rs` (`do_user_switch`,
`collect_unit_changes`, `handle_modified_unit`). A new absolute readiness
helper in `ExecStart` alone can trigger stop/start. Stopping Niri releases
the session wrapper's `systemctl --user --wait` and tears down the desktop.
For the NixOS-managed service require `X-RestartIfChanged=false` in the
incoming `[Service]`, no overriding reload policy, and intact readiness for
the next login. `X-StopIfChanged=false` still allows a restart. Check that
the system renderer's own restart protection in `nix/module.nix` also holds.

**Block activation** on any risk of session teardown, including removal,
masking, a change of unit owner, a dependency stop or a Home Manager
restart that could disrupt Niri, the shell, seat or graphics stack. Also
block stops or restarts of the active `halmasuit-session.service` or its
required socket. The broker holds the login's PAM handle until logout.
Hold if the effective actions are uncertain. Resolve unrelated changes and
review initrd assets. Keep an independent SSH connection.
Only after reconciling the plan use Gnomon's update command or equivalent
`sudo nixos-rebuild switch --flake .#gnomon` at exactly CFG. Never restart
halmasuit, log out the user, or reboot to prove the new version.

## Verify and recover

- Match /run/current-system and the configured profile generation to next,
  the next-boot service executable to the accepted input's `$compositor`
  store path, and the boot loader's
  default entry and initrd to that generation (`bootctl list` and the entry
  for the selected generation). Report /run/booted-system, the still-running
  initrd renderer PID, start time and /proc executable separately. The old
  process normally survives until a future boot. Check both heads at 120 Hz,
  active session leader and Niri identity, Home Manager status and journal.
- In the user's normal environment check `type -a halmasuit halmasuit-studio`,
  compare the resolved Studio command and desktop entry with the built
  package, and check the icon. Require
  `readlink -f "$(command -v halmasuit-studio)"` to match
  `readlink -f "$studio/bin/halmasuit-studio"` and compare the resolved
  launcher with `$studio/share/applications/org.halmasuit.Studio.desktop`. As the ordinary user launch Studio from the
  desktop entry in a private Wayland test session or an authorized desktop.
  Use `halmasuit-studio list` and explicitly select the new target. Exercise
  status, seek, capture, profile and close as in design/studio/native.md.
  Confirm hardware identity, pixels and job results. Rehearse the authored
  export with `tests/studio/run` from HS using the installed command. It uses
  disposable projects and a test module. Leave the owner's wallpaper intact.
- Record both verified SHAs, old/new generations and store paths, observed
  running versus boot-default identity, surviving session and evidence in
  Orrery. If interrupted, inspect both remote refs, local HEADs, current
  system/profile, boot entries, user profile and service state before any
  retry. A failed activation can still change the boot default or user files.
  Preserve logs, old generations and SSH access. Stop on mismatches and
  notify the Director through Orrery. Review the saved generation's
  dry-activate plan, repeat the user-unit comparison in the rollback
  direction (the older unit may lack protection), and review any Home
  Manager recovery separately with the owner before rollback. Do not
  repeat pushes or switch blindly.

---

# Halmasuit technical previews

The public source and signed prerelease live in `joshsymonds/halmasuit`.
The separate `joshsymonds/halmasuit.dev` repository holds the static site
and media releases. Production is the `halmasuit` Cloudflare Worker at
<https://halmasuit.dev/>. Keep the website repository private. Publishing
the site exposes the contents of its `site/` directory.

## Prepare

1. Review both remotes and outstanding changes. Identify the exact commits,
   release tag, release notes, media and intended publication targets.
   Confirm authority for each write. A source release does not imply AUR
   submission, social announcements or a system upgrade on any machine.
2. From the compositor checkout run `nix develop -c just check`, then
   `nix develop -c just test-vm` once for the integrated change. Keep
   `login-flash` and the frame continuity assertions intact. Record all
   failures and any targeted reruns on the same revision. Run the two
   backdrop validations with the built creator package. Record the GPU,
   driver and screen layout for hardware claims.
3. Restore site media with `just media` on a fresh checkout. For new
   media, keep raw material private. Review edits for personal information
   and identify simulations, cuts and VM footage. Check the SHA-256
   manifest and verify the chapter links. Run `just check`, `just browser`
   and `just gallery-media` as described in the site README.

## Publish and verify

- Pushing compositor main triggers `.github/workflows/ci.yml`. Inspect
  the run for that exact commit. A green build does not establish GPU
  compatibility or continuous physical scanout.
- Use a signed annotated tag on the tested commit, verify it locally,
  then push it explicitly. Use `gh release create --verify-tag --prerelease`
  with the reviewed notes. Read back the remote tag's peeled commit and
  `gh release view`. A preview tag is immutable. Use a new tag for fixes.
- Publish new films in a versioned media release in the site repo. Verify
  hashes after downloading into a fresh directory. Push the site commit
  and deploy the tested static directory using its Wrangler configuration.
  Check HTTPS, the gallery, a film byte range, chapter playback, install
  instructions and public source links. Record the Worker version ID.
- If a command loses its response, check the remote ref, release assets
  or `wrangler deployments list` before retrying. Never overwrite a
  conflicting tag, asset or remote history. Keep previous media available.

## Recovery

Roll back a bad site deploy to a verified earlier Worker version with
`wrangler rollback <version-id>`. For a first deployment, prepare and
verify a corrected build. Mark a broken prerelease clearly in the release
notes, then issue a corrected signed tag. For local NixOS recovery see
[the guide](../design/getting-started.md#roll-back). For suspected
security issues use [private reporting](../SECURITY.md).
