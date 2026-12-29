"""Exercise worktree scheduling without booting guests."""
import fcntl
from pathlib import Path
import select
import subprocess
import tempfile
import unittest


RUNNER = Path(__file__).resolve().parent / "lib" / "vm-batch"


class Scheduling(unittest.TestCase):
    def test_linked_tree_waits_then_propagates_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            linked = Path(tmp) / "linked"
            subprocess.run(["git", "init", "-q", repo], check=True)
            subprocess.run(["git", "worktree", "add", "-q", "--orphan", "-b", "other", linked],
                           cwd=repo, check=True)
            with (repo / ".git" / "halmasuit-vm.lock").open("a") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                with subprocess.Popen(["bash", RUNNER, "bash", "-c", "touch started && exit 17"],
                                      cwd=linked, stderr=subprocess.PIPE, text=True) as child:
                    try:
                        readable, _, _ = select.select([child.stderr], [], [], 10)
                        self.assertTrue(readable, "missing wait notification")
                        notice = child.stderr.readline()
                        self.assertFalse((linked / "started").exists())
                    finally:
                        fcntl.flock(lock, fcntl.LOCK_UN)
                    _, log = child.communicate(timeout=10)
                    self.assertIn("Waiting", notice)
                    self.assertEqual(child.returncode, 17)
                    self.assertIn("exit 17", log)
            self.assertTrue((linked / "started").exists())
            subprocess.run(["bash", RUNNER, "true"], cwd=repo, check=True, timeout=10)


if __name__ == "__main__":
    unittest.main()
