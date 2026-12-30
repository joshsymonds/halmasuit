# Security policy

[Report a vulnerability privately on GitHub](https://github.com/joshsymonds/halmasuit/security/advisories/new).
You can also open the repository's **Security** tab and choose **Report a
vulnerability**. Keep suspected vulnerabilities, reproductions and fixes
out of public issues, Discussions and pull requests.

Include the affected revision, relevant configuration, expected boundary,
observed impact and the smallest reproduction you can share safely.
Identify the stage where it occurred, such as disk unlock, sign-in, lock,
user switching or logout. Omit passwords, passphrases, tokens, keys,
complete journals and captures of private screens, even in a private report.

## What to report

Examples include input or content reaching the wrong login, access to a
parked desktop, exposed credentials, a session starting without successful
PAM authentication, or unexpected privilege or device access.

The [security model](ARCHITECTURE.md#security-analysis) places trust in the
renderer for input and displayed content, including disk unlock. The
greeter handles login credentials. The renderer runs with zero capabilities.
The [session broker](crates/halmasuit-session/src/broker.rs) owns PAM,
resolves the account and launches the session. Changes to that privileged
boundary need explicit security review.

For ordinary startup, rendering or compatibility problems, use the
[public bug form](https://github.com/joshsymonds/halmasuit/issues/new/choose)
with a short, redacted log excerpt. If unsure, report privately.

## December 2026 security review

We modeled 11 adversary goals from eight starting positions, ranging
from someone at the keyboard to a compromised component or an untrusted
deployment input. We considered what each actor could already do and
which decisions still required independent authorization.

The review covered sign-in and disk unlock, account and session isolation,
trusted prompts, credential handling, device access, logout, recovery
and the integrity of software and configuration. We recorded 152 proposed
properties. That count describes the scope of the model. Verification
remains open for the full set.

### What changed

We closed a gap in the login regression test. A compositor can keep the
same process ID without displaying the new desktop. The original check
could therefore pass without observing the handover it described.

The [login check](tests/login-flash.nix) retains the production process
check. A second guest uses real PAM and an instrumented renderer to check
that the greeter stays in front until the broker opens the session and
the desktop supplies its first frame. It checks the same process across
that transition and every recorded frame from startup through the swap.
[Negative tests](tests/lib/lifecycle_test.py) reject premature transitions
and incomplete frame records. These checks cover compositor output in a
VM. Physical display behavior still requires hardware testing.

This correction changed test coverage. The initial review established no
production vulnerability from this test discrepancy.

### Follow-up code audit

A separate code review of all 11 goals found and corrected implementation
gaps in session child file descriptors, credential-bearing environment
cleanup, broker and greeter service limits, NVIDIA device permissions,
session and display teardown, recovery, logging, audio cutoff reporting,
and render health reporting. The broker remains the sole privileged PAM
surface. Focused guest checks exercise the changed boundaries, including
real PAM sign-in.

Processes with an admitted user's UID share account-wide Wayland authority;
a process surviving logout may reconnect under that UID. Per-login process
isolation is not a security claim of this release. Multi-output render
faults and physical display, audio, and NVIDIA behavior still require
hardware validation. An orphaned session holds the seat until its broker
session ends.

### How to check the evidence

Both `login-flash` and `visual-lifecycle` passed in fresh VM runs.
The follow-up passed `just check` (902 Rust tests) and all 61 VM gates.
One guest initially failed before boot because a QEMU virtiofs socket was
missing; it passed on retry, then the full suite passed using cached Nix
results. No security assertion was weakened for the retry.

Run `just check` and `just test-vm-only login-flash` in the development
shell. [CI](.github/workflows/ci.yml) also runs the full VM suite.
Results apply to the tested revision and configuration. Deployment
choices such as the PAM stack, lock mode and host boot policy matter.
We keep sensitive reports and reproduction details private.
