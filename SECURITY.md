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
