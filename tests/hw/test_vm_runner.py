"""Exercise the real recipes with a fake nix. Run just lab-selftest test_vm_runner."""

import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
CHECK = ".#checks.x86_64-linux."
SOLO = ["visual-wallpaper-render-rate", "visual-dankgreeter"]
LABS = ["lab-seat-playback", "lab-seat-topology"]

SHARED = {
    "visual-protocols": ["visual-sync-subsurface", "visual-deferred-configure", "visual-popup"],
    "visual-lifecycle": ["visual-foreground", "visual-revert", "visual-pidfd-revert"],
    "halmasuit-observability": ["compositor1-dbus", "diagnostic-overlay"],
    "halmasuit-greeter-contracts": ["halmasuit-input", "halmasuit-greeter-focus"],
}


def parallel(*names, jobs=2):
    args = ["build", "--keep-going", "--max-jobs", str(jobs), "--no-link", "-L"]
    return args + [CHECK + name for name in names]


def alone(name):
    return ["build", "--no-link", "-L", CHECK + name]


class VmRunnerTest(unittest.TestCase):
    def invoke(self, *args, size=None, fail="", status=0):
        with tempfile.TemporaryDirectory() as tmp:
            # Never fall through to the real nix, even if the stub cannot run.
            for tool in ("just", "sh", "bash", "git", "flock"):
                (Path(tmp) / tool).symlink_to(shutil.which(tool))
            # Keep fake invocations separate from real worktrees waiting for KVM.
            repo = Path(tmp) / "fixture"
            subprocess.run(["git", "init", "-q", repo], check=True)
            shutil.copyfile(ROOT / "Justfile", repo / "Justfile")
            (repo / "tests").symlink_to(ROOT / "tests")
            # Even with 13 CPUs the default caps VM concurrency at two.
            nproc = Path(tmp) / "nproc"
            nproc.write_text("#!/usr/bin/env sh\necho 13\n")
            nproc.chmod(0o755)
            log = Path(tmp) / "calls"
            log.touch()
            nix = Path(tmp) / "nix"
            nix.write_text(r"""#!/usr/bin/env bash
printf '%s\n' "$@" "" >> "$VM_LOG"
for arg in "$@"; do
    if [[ $arg == "$FAIL_GATE" ]]; then exit 42; fi
done
""")
            nix.chmod(0o755)
            env = dict(os.environ, PATH=tmp, VM_LOG=str(log), FAIL_GATE=CHECK + fail)
            env.pop("HALMASUIT_VM_BATCH_SIZE", None)
            if size is not None:
                env["HALMASUIT_VM_BATCH_SIZE"] = size
            run = subprocess.run(
                ["just", *args], cwd=repo, env=env, capture_output=True, text=True, timeout=10
            )
            self.assertEqual(run.returncode, status, run.stderr)
            return [call.splitlines() for call in log.read_text().split("\n\n") if call]

    def test_default_covers_manifest_once_in_eights_then_solos(self):
        # Read the literal list so future gate changes need only one manifest.
        recipe = (ROOT / "Justfile").read_text().split("test-vm jobs=", 1)[1]
        manifest = recipe.split("gates=(\n", 1)[1].split("\n    )", 1)[0]
        gates = shlex.split(manifest, comments=True)
        self.assertEqual(len(set(gates + SOLO)), len(gates + SOLO))
        self.assertIn("login-flash", gates)
        self.assertTrue(set(LABS).isdisjoint(gates))
        batches = [parallel(*gates[i : i + 8]) for i in range(0, len(gates), 8)]
        self.assertEqual(self.invoke("test-vm"), batches + [alone(name) for name in SOLO])

    def test_shared_boot_cases_still_run_standalone(self):
        default = {arg for call in self.invoke("test-vm") for arg in call}
        for group, cases in SHARED.items():
            with self.subTest(group=group):
                self.assertIn(CHECK + group, default)
                for case in cases:
                    self.assertNotIn(CHECK + case, default)
                self.assertEqual(self.invoke("test-vm-only", *cases), [parallel(*cases)])

    def test_named_labs_and_duplicates(self):
        calls = self.invoke("test-vm-only", SOLO[0], *LABS, *LABS, SOLO[0], size="1")
        self.assertEqual(calls, [parallel(lab) for lab in LABS] + [alone(SOLO[0])])

    def test_early_failure_survives_successful_batches_and_solo(self):
        calls = self.invoke(
            "test-vm", "3", "login-flash", *LABS, SOLO[1], size="2", fail="login-flash", status=42
        )
        self.assertEqual(
            calls,
            [parallel("login-flash", LABS[0], jobs=3), parallel(LABS[1], jobs=3), alone(SOLO[1])],
        )

    def test_solo_only_keeps_going_after_failure(self):
        calls = self.invoke("test-vm-only", *SOLO, fail=SOLO[0], status=42)
        self.assertEqual(calls, [alone(name) for name in SOLO])

    def test_unknown_name_rejected_before_any_build(self):
        self.assertEqual(self.invoke("test-vm-only", *LABS, "unknown", size="1", status=2), [])

    def test_invalid_sizes_rejected_before_any_build(self):
        for size in ("", "0", "-1", "08", "1+1", "18446744073709551616"):
            with self.subTest(size=size):
                self.assertEqual(self.invoke("test-vm", "2", "login-flash", size=size, status=2), [])
