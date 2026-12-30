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

For ordinary startup, rendering or compatibility problems, use the
[public bug form](https://github.com/joshsymonds/halmasuit/issues/new/choose)
with a short, redacted log excerpt. If unsure, report privately.

## What Halmasuit protects

The compositor handles input and displayed content from boot through
logout. It runs without Linux capabilities. The session broker alone
handles PAM, resolves the authenticated account and launches the session.
Changes to this privileged boundary require security review.

The compositor, greeter and disk unlock agent must be trusted with the
input they receive. Processes running as the same admitted Linux user
share that account's Wayland access. Logout closes existing connections.
A later login by the same user can accept new connections from that
user's processes.

## December 2026 security review

We asked what someone could do from the keyboard, from another account,
or with control of a component or deployment input. For each case we
distinguished the access they already had from decisions that still
required independent authorization.

We modeled **11 adversary goals across eight starting positions** and
recorded 152 proposed security properties. An AI-assisted code review
covered all 11 goals. We checked the reported issues against the
implementation and added regression tests for the corrections. The
property count describes the scope of the model. We have not verified
every property or obtained independent certification.

### What we changed and why

| Area | Protection strengthened |
| --- | --- |
| Session launch and credentials | The broker isolates the user's standard streams and clears temporary environment data. Tighter service limits reduce the chance that sensitive data persists after use. |
| Locking and logout | Halmasuit retires old display and input access during transitions and restores lock monitoring after interruptions. If a desktop disappears, the broker retains ownership of the session to protect work that may still be running. |
| Devices and media | NVIDIA device access can be limited to a dedicated group. The audio provider must confirm a successful cutoff before reporting that playback has stopped. |
| Boot and disk unlock | Unattended unlock requires an explicit list of eligible volumes. Boot prompts lose access when the normal system takes over. |
| Availability | Bounded logging reduces work on the display thread. The watchdog checks each output independently so activity on one monitor cannot conceal a stall on another. |

### Verification

We exercised real PAM sign-in, locking, logout, disk unlock and console
recovery in Linux VMs. The login test checks process continuity in a
production build. A second guest audits the frame stream through the
handover. Negative tests check that premature transitions and incomplete
frame records fail the audit.

The recovery test switches to a text login and back while the session
leader survives. It checks that the compositor stays running and the
seat stays reserved. Unit tests simulate one output stalling while
another keeps rendering. They check frame submission in software.

At `8b48423`, `just check` passed all 905 Rust tests. All 61 VM gates
passed across the full run and a focused retry. One wallpaper guest
timed out during VM startup and passed unchanged on retry.

A hardware trial prompted a follow-up change to when Halmasuit applies
NVIDIA permissions during startup. The revised configuration passed
`just check` and a system image build. We have yet to confirm the
effective permissions after booting that image.

Run `just check` and `just test-vm` in the development shell to repeat
the [CI checks](.github/workflows/ci.yml). Test results apply to the
revision and configurations exercised. We keep detailed review notes
and sensitive reproductions private.

## Deployment responsibilities

- Protect the [boot chain](design/getting-started.md#boot-integrity),
  key provisioning and PAM configuration. Before upgrading an unattended
  installation, [configure its volume list](design/getting-started.md#unattended-unlock).
- Review GPU group membership. NVIDIA nodes use the host `video` group
  unless the operator selects a dedicated group. Verify effective access,
  display continuity and audio cutoff on the target hardware.
- Keep a [recovery console](design/desktop-reference.md#recovering-a-missing-desktop)
  available. Verify that the host's keyboard mapping can reach it and
  that a login prompt is visible. Switching leaves the session intact. The
  graphical seat stays reserved until the broker finishes teardown.
