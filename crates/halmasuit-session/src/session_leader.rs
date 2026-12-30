//! Session-leader validation + supplementary-group derivation
//! (Epic R7/R11; group source per Amendment A9, HANDOFF §0.13).
//!
//! The PURE, privilege-free, PAM-free security core of the Design-A
//! session leader: validate the PAM-resolved identity + session
//! command/env, and compute the MERGED supplementary-group set.
//!
//! The hardened discipline (UID/GID floor, `(uid_t)-1`/overflow
//! rejection, pwent (uid,gid,user) cross-check, env allowlist) is
//! PORTED from `crates/halmasuit-spawn` (Epic R11). `halmasuit-spawn`
//! the standalone setuid binary is DELETED as part of the epic (R15,
//! the R14 pattern) — the broker is already root and forks-then-drops
//! in a non-setuid child, so the setuid bit is obsolete; this is its
//! fuzzable successor function. NOT a dependency/wrapper of
//! halmasuit-spawn (it encodes the deleted setuid model).
//!
//! Supplementary groups are `getgrouplist(PAM-resolved username,
//! PAM-resolved primary gid)` ONLY (Amendment A9, HANDOFF §0.13),
//! derived in the fork-drop child from the R8 identity — the
//! OpenSSH/login/GDM `initgroups` shape. The handle-owner's own
//! `getgroups()` is NEVER a source: under R1 `pam_setcred` runs in the
//! privileged broker (which carries its own groups, e.g. `shadow`), so
//! merging that process's set into the dropped session is the
//! CVE-2021-41617 / sddm#1159 privilege-escalation class. `pam_group`/
//! `group.conf` conditional grants are out of scope under the
//! one-handle-in-parent model. (A9 RESCINDS the earlier
//! "getgrouplist-MERGE the established set / blind initgroups is
//! forbidden" R7/R11 sub-clause — it was written on a wrong model of
//! the PAM group contract; `pam_setcred(3)` assigns the group base to
//! the application via `initgroups`/`getgrouplist`, and no
//! `pam_getgrouplist` exists.)
//!
//! `#![forbid(unsafe_code)]` — this module is the pure
//! validation/group core; the unsafe `fork`/`setres*`/`execve`
//! privilege-drop sequence that consumes its [`SessionSpec`] lives in
//! [`crate::worker::spawn_session_leader`] (the unsafe-quarantine
//! module), which re-checks the UID/GID floor + sentinel before the
//! fork as defence-in-depth.

#![forbid(unsafe_code)]

use std::ffi::CString;

use nix::unistd::{Gid, User, getgrouplist};
use thiserror::Error;
use zeroize::{Zeroize, Zeroizing};

/// Minimum uid/gid (Epic R8). NEVER relax — ARCHITECTURE threat row
/// 11. Ported from `halmasuit-spawn::UID_MIN` (R11; that crate is
/// deleted at epic close per R15).
pub const UID_MIN: u32 = 1000;

/// Env names that survive the privilege drop. Ported from
/// `halmasuit-spawn::ENV_ALLOWLIST` (R11). `LD_*`/`GCONV_*`/`MALLOC_*`/
/// `IFS` are deliberately absent — and since the session-leader child
/// is NOT setuid the kernel does NOT auto-strip them, so this
/// allowlist is the ONLY defense (Epic R11).
const ENV_ALLOWLIST: &[&str] = &[
    "XDG_RUNTIME_DIR",
    "PATH",
    "LANG",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    // R8b-render — cursor theme unification. Halmasuit reads these
    // at startup to load the xcursor theme it composites for its own
    // surface tree; the session leader (niri / cosmic-comp / sway /
    // any child compositor) reads the same env keys to render the
    // same theme inside its surface, so the cursor looks consistent
    // across the halmasuit → child boundary. Pure path/integer
    // values, no shell-injection / library-loader surface (unlike
    // LD_*) — safe to pass through unaltered.
    "XCURSOR_THEME",
    "XCURSOR_SIZE",
    // The session's display and logind identity. The compositor sets
    // WAYLAND_DISPLAY (its own socket) and XDG_SESSION_TYPE on the
    // StartSession env; pam_systemd sets XDG_SESSION_ID. A session such
    // as niri-session imports these into the systemd user manager, which
    // is how its compositor service finds halmasuit. Plain path and
    // identifier values with no library-loader or shell surface.
    "WAYLAND_DISPLAY",
    "XDG_SESSION_TYPE",
    "XDG_SESSION_ID",
];

/// Why a session spec / group merge was refused. Fail-closed on every
/// check.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SpecError {
    #[error("uid {0} is below UID_MIN ({UID_MIN})")]
    UidFloor(u32),
    #[error("gid {0} is below UID_MIN ({UID_MIN})")]
    GidFloor(u32),
    #[error("id {0} is the (uid_t)-1 sentinel / overflow (CVE-2019-14287 class)")]
    BadId(u32),
    #[error("pwent cross-check failed: {0}")]
    PwentMismatch(String),
    #[error("session command must be an absolute path")]
    RelativeCommand,
    #[error("session command is empty")]
    EmptyCommand,
    #[error("group resolution failed: {0}")]
    Groups(String),
}

/// A validated, ready-to-launch session spec. Constructed ONLY via
/// [`validate`]; `env` is already allowlist-sanitized and carries the
/// PAM-resolved user's passwd identity (see [`with_passwd_identity`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSpec {
    pub username: String,
    pub uid: u32,
    pub gid: u32,
    pub cmd: Vec<String>,
    pub env: Vec<(String, String)>,
}

fn is_env_allowed(key: &str) -> bool {
    ENV_ALLOWLIST.contains(&key) || key.starts_with("LC_")
}

fn zeroize_env_pair(key: &mut String, value: &mut String) {
    key.zeroize();
    value.zeroize();
}

/// Filter env to the allowlist (+ `LC_*`). Ported from
/// `halmasuit-spawn::sanitize_env` (R11).
#[must_use]
pub fn sanitize_env(env: Vec<(String, String)>) -> Vec<(String, String)> {
    env.into_iter()
        .filter_map(|(mut key, mut value)| {
            if is_env_allowed(&key) {
                Some((key, value))
            } else {
                zeroize_env_pair(&mut key, &mut value);
                None
            }
        })
        .collect()
}

/// Set `USER`, `LOGNAME`, `HOME` and `SHELL` from the PAM-resolved
/// user's passwd entry, replacing any PAM-supplied value, as login(1)
/// and greetd do. A session such as niri-session re-execs through the
/// login `SHELL` to pick up the user's profile (their PATH) before it
/// imports its env into the systemd user manager; without these the
/// session's services cannot find the user's own programs.
fn with_passwd_identity(
    mut env: Vec<(String, String)>,
    username: &str,
    home: String,
    shell: String,
) -> Vec<(String, String)> {
    const IDENTITY: [&str; 4] = ["USER", "LOGNAME", "HOME", "SHELL"];
    env.retain_mut(|(key, value)| {
        if IDENTITY.contains(&key.as_str()) {
            zeroize_env_pair(key, value);
            false
        } else {
            true
        }
    });
    env.extend([
        ("USER".to_owned(), username.to_owned()),
        ("LOGNAME".to_owned(), username.to_owned()),
        ("HOME".to_owned(), home),
        ("SHELL".to_owned(), shell),
    ]);
    env
}

fn lookup_user(username: &str) -> Result<User, SpecError> {
    match User::from_name(username) {
        Ok(Some(u)) => Ok(u),
        Ok(None) => Err(SpecError::PwentMismatch(format!(
            "unknown user: {username:?}"
        ))),
        Err(e) => Err(SpecError::PwentMismatch(format!(
            "NSS lookup failed for {username:?}: {e}"
        ))),
    }
}

/// Validate the PAM-resolved identity + session command/env (Epic
/// R7/R8/R11).
///
/// Discipline ported from `halmasuit-spawn` (deleted at epic close,
/// R15) — this is its fuzzable successor: `(uid_t)-1`/overflow
/// rejection → UID/GID floor → command shape → pwent (uid,gid,user)
/// cross-check → env allowlist.
///
/// # Errors
/// See [`SpecError`]. Fail-closed on every check.
pub fn validate(
    username: &str,
    uid: u32,
    gid: u32,
    cmd: Vec<String>,
    env: Vec<(String, String)>,
) -> Result<SessionSpec, SpecError> {
    // Validation can fail before env filtering; wipe all input on that path.
    let mut env = Zeroizing::new(env);
    let (home, shell) = validate_launch(username, uid, gid, &cmd)?;
    let env = std::mem::take(&mut *env);
    Ok(SessionSpec {
        username: username.to_owned(),
        uid,
        gid,
        cmd,
        env: with_passwd_identity(sanitize_env(env), username, home, shell),
    })
}

/// Shared by post-auth account resolution and session launch.
pub(crate) const fn validate_ids(uid: u32, gid: u32) -> Result<(), SpecError> {
    // (uid_t)-1 sentinel / overflow FIRST: setres*(-1) means "no
    // change"; u32::MAX is that bit pattern (CVE-2019-14287 class).
    if uid == u32::MAX {
        return Err(SpecError::BadId(uid));
    }
    if gid == u32::MAX {
        return Err(SpecError::BadId(gid));
    }
    // UID/GID floor — NEVER relax (threat row 11).
    if uid < UID_MIN {
        return Err(SpecError::UidFloor(uid));
    }
    if gid < UID_MIN {
        return Err(SpecError::GidFloor(gid));
    }
    Ok(())
}

/// Check StartSession and return the passwd home and login shell.
/// Repeat the lookup in `validate` when building the leader's environment.
pub(crate) fn validate_launch(
    username: &str,
    uid: u32,
    gid: u32,
    cmd: &[String],
) -> Result<(String, String), SpecError> {
    validate_ids(uid, gid)?;
    // Command shape.
    let first = cmd.first().ok_or(SpecError::EmptyCommand)?;
    if !first.starts_with('/') {
        return Err(SpecError::RelativeCommand);
    }
    // pwent (uid,gid,user) cross-check — the load-bearing defense
    // against identity substitution (a `1000 1000 root` triple would
    // otherwise resolve root's `getgrouplist`, A9 group source).
    let user = lookup_user(username)?;
    if user.uid.as_raw() != uid {
        return Err(SpecError::PwentMismatch(format!(
            "{username:?} has uid={} in passwd but spec says {uid}",
            user.uid.as_raw()
        )));
    }
    if user.gid.as_raw() != gid {
        return Err(SpecError::PwentMismatch(format!(
            "{username:?} has gid={} in passwd but spec says {gid}",
            user.gid.as_raw()
        )));
    }
    let home = user.dir.into_os_string().into_string().map_err(|_| {
        SpecError::PwentMismatch(format!("{username:?} has a non-UTF-8 home directory"))
    })?;
    let shell = user.shell.into_os_string().into_string().map_err(|_| {
        SpecError::PwentMismatch(format!("{username:?} has a non-UTF-8 login shell"))
    })?;
    Ok((home, shell))
}

fn dedup_push(out: &mut Vec<u32>, g: u32) {
    if !out.contains(&g) {
        out.push(g);
    }
}

/// The supplementary-group set for the session leader (Amendment A9,
/// HANDOFF §0.13).
///
/// `getgrouplist(username, primary_gid)` from the PAM-resolved identity
/// ONLY, with `primary_gid` included, deduped (insertion order stable,
/// deterministic). This is the OpenSSH/login/GDM `initgroups` shape.
///
/// The handle-owner's own `getgroups()` is NEVER a source: under R1
/// `pam_setcred` runs in the privileged broker, which carries its own
/// groups (e.g. `shadow` for pam_unix's in-process getspnam); grafting
/// that process's set onto the dropped session is the CVE-2021-41617 /
/// sddm#1159 privilege-escalation class. `pam_group`/`group.conf`
/// conditional grants are out of scope under the one-handle-in-parent
/// model (A9 RESCINDS the prior getgrouplist-MERGE sub-clause).
///
/// Fail-closed on an unknown user — `getgrouplist` alone does NOT error
/// for an unknown name (it returns just the primary gid), so existence
/// is verified first.
///
/// # Errors
/// [`SpecError::Groups`] on NSS failure / interior NUL;
/// [`SpecError::PwentMismatch`] for the unknown-user case.
pub fn user_groups(username: &str, primary_gid: u32) -> Result<Vec<u32>, SpecError> {
    // Fail-closed: getgrouplist returns Ok([primary]) for an unknown
    // user, so verify existence first.
    lookup_user(username)?;
    let cname = CString::new(username)
        .map_err(|_| SpecError::Groups("username contains interior NUL".to_owned()))?;
    let base = getgrouplist(&cname, Gid::from_raw(primary_gid))
        .map_err(|e| SpecError::Groups(format!("getgrouplist({username:?}): {e}")))?;
    let mut out: Vec<u32> = Vec::new();
    dedup_push(&mut out, primary_gid);
    for g in base {
        dedup_push(&mut out, g.as_raw());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok_cmd() -> Vec<String> {
        vec!["/run/current-system/sw/bin/niri".into(), "--session".into()]
    }

    // `root` is universally present (uid 0, gid 0) — used to exercise
    // the pwent cross-check deterministically without a ≥1000 fixture.
    fn root_ids() -> (u32, u32) {
        let u = nix::unistd::User::from_name("root").unwrap().unwrap();
        (u.uid.as_raw(), u.gid.as_raw())
    }

    #[test]
    fn uid_floor_and_gid_floor_rejected() {
        assert!(matches!(
            validate("x", 0, 1000, ok_cmd(), vec![]),
            Err(SpecError::UidFloor(0))
        ));
        assert!(matches!(
            validate("x", 1000, 42, ok_cmd(), vec![]),
            Err(SpecError::GidFloor(42))
        ));
    }

    #[test]
    fn sentinel_minus_one_and_overflow_rejected_cve_2019_14287() {
        assert!(matches!(
            validate("x", u32::MAX, 1000, ok_cmd(), vec![]),
            Err(SpecError::BadId(u32::MAX))
        ));
        assert!(matches!(
            validate("x", 1000, u32::MAX, ok_cmd(), vec![]),
            Err(SpecError::BadId(u32::MAX))
        ));
    }

    #[test]
    fn pwent_mismatch_rejected() {
        // "root" with a ≥1000 uid/gid that is NOT root's real pwent →
        // the identity-substitution vector (would resolve root's
        // getgrouplist under A9), refused.
        let r = validate("root", 4000, 4000, ok_cmd(), vec![]);
        assert!(matches!(r, Err(SpecError::PwentMismatch(_))), "got {r:?}");
        // An unknown account also fails closed.
        let r = validate("halmasuit_no_such_user_zz", 4000, 4000, ok_cmd(), vec![]);
        assert!(matches!(r, Err(SpecError::PwentMismatch(_))), "got {r:?}");
    }

    #[test]
    fn matching_pwent_validates_when_above_floor_or_explained() {
        // root's real ids are 0/0 → fails the floor (correct: the
        // session leader never runs anything below the UID floor).
        let (ru, rg) = root_ids();
        assert_eq!((ru, rg), (0, 0));
        assert!(matches!(
            validate("root", ru, rg, ok_cmd(), vec![]),
            Err(SpecError::UidFloor(0))
        ));
        // Floor+pwent are independent: a ≥1000 uid whose name/ids do
        // not agree is PwentMismatch, proving the cross-check runs
        // even past the floor.
        assert!(matches!(
            validate("root", 1000, 1000, ok_cmd(), vec![]),
            Err(SpecError::PwentMismatch(_))
        ));
    }

    #[test]
    fn passwd_identity_replaces_pam_supplied_values() {
        let env = vec![
            ("PATH".to_owned(), "/run/current-system/sw/bin".to_owned()),
            ("HOME".to_owned(), "/somewhere/else".to_owned()),
            ("USER".to_owned(), "mallory".to_owned()),
        ];
        let out = with_passwd_identity(
            env,
            "alice",
            "/home/alice".into(),
            "/run/current-system/sw/bin/zsh".into(),
        );
        let get = |k: &str| {
            out.iter()
                .filter(|(key, _)| key == k)
                .map(|(_, v)| v.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(get("USER"), ["alice"]);
        assert_eq!(get("LOGNAME"), ["alice"]);
        assert_eq!(get("HOME"), ["/home/alice"]);
        assert_eq!(get("SHELL"), ["/run/current-system/sw/bin/zsh"]);
        assert_eq!(get("PATH"), ["/run/current-system/sw/bin"]);
    }

    #[test]
    fn command_must_be_absolute_and_nonempty() {
        let (ru, rg) = (1000u32, 1000u32);
        assert!(matches!(
            validate("x", ru, rg, vec![], vec![]),
            Err(SpecError::EmptyCommand)
        ));
        assert!(matches!(
            validate("x", ru, rg, vec!["niri".into()], vec![]),
            Err(SpecError::RelativeCommand)
        ));
    }

    #[test]
    fn sanitize_env_allowlist_strips_escalation_vectors() {
        let raw = vec![
            ("LD_PRELOAD".into(), "/evil.so".into()),
            ("LD_LIBRARY_PATH".into(), "/evil".into()),
            ("GCONV_PATH".into(), "/evil".into()),
            ("IFS".into(), " ".into()),
            ("PATH".into(), "/run/current-system/sw/bin".into()),
            ("HOME".into(), "/home/alice".into()),
            ("XDG_RUNTIME_DIR".into(), "/run/user/1000".into()),
            ("LC_ALL".into(), "C".into()),
            ("WAYLAND_DISPLAY".into(), "/run/halmasuit/wayland-0".into()),
            ("XDG_SESSION_TYPE".into(), "wayland".into()),
            ("XDG_SESSION_ID".into(), "3".into()),
            ("HACKER_VAR".into(), "x".into()),
        ];
        let out = sanitize_env(raw);
        let keys: Vec<&str> = out.iter().map(|(k, _)| k.as_str()).collect();
        for bad in [
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "GCONV_PATH",
            "IFS",
            "HACKER_VAR",
        ] {
            assert!(!keys.contains(&bad), "must strip {bad}: {keys:?}");
        }
        for good in [
            "PATH",
            "HOME",
            "XDG_RUNTIME_DIR",
            "LC_ALL",
            "WAYLAND_DISPLAY",
            "XDG_SESSION_TYPE",
            "XDG_SESSION_ID",
        ] {
            assert!(keys.contains(&good), "must keep {good}: {keys:?}");
        }
    }

    #[test]
    fn rejected_and_replaced_env_pairs_are_cleared() {
        let (mut key, mut value) = ("LD_PRELOAD".to_owned(), "/secret.so".to_owned());
        zeroize_env_pair(&mut key, &mut value);
        assert_eq!(key, "");
        assert_eq!(value, "");

        let out = with_passwd_identity(
            sanitize_env(vec![
                ("LD_PRELOAD".into(), "/secret.so".into()),
                ("HOME".into(), "/wrong-home".into()),
                ("PATH".into(), "/usr/bin".into()),
            ]),
            "alice",
            "/home/alice".into(),
            "/bin/sh".into(),
        );
        assert!(out.contains(&("HOME".into(), "/home/alice".into())));
        assert!(out.contains(&("PATH".into(), "/usr/bin".into())));
        assert!(!out.iter().any(|(key, _)| key == "LD_PRELOAD"));
    }

    #[test]
    fn user_groups_is_exactly_getgrouplist_no_ambient_source() {
        // Amendment A9: the leader's supplementary set is
        // `getgrouplist(user, primary)` ONLY — never the handle-owner's
        // ambient `getgroups()`. Pin it against an independent
        // getgrouplist computation, and assert a sentinel gid that the
        // test process may carry ambiently but that is NOT in root's
        // grouplist is ABSENT (the CVE-2021-41617 / sddm#1159 leak
        // regression — a `shadow`-style broker group must never reach
        // the session via this path).
        let got = user_groups("root", 0).expect("getgrouplist");
        assert!(got.contains(&0), "primary gid present: {got:?}");

        let cname = CString::new("root").unwrap();
        let expected_base = getgrouplist(&cname, Gid::from_raw(0)).expect("getgrouplist");
        let mut expected: Vec<u32> = Vec::new();
        dedup_push(&mut expected, 0);
        for g in expected_base {
            dedup_push(&mut expected, g.as_raw());
        }
        assert_eq!(
            got, expected,
            "A9: result must be exactly getgrouplist(root,0), no ambient gids: {got:?}"
        );

        // The real A9 leak vector: this test process carries its own
        // ambient supplementary groups (analogue of the broker's
        // `shadow`). Any of them NOT in root's grouplist must NOT
        // appear in `user_groups("root",0)` — proving the result is
        // derived from the resolved identity, never the caller's
        // ambient `getgroups()`. (Skips only in the degenerate case
        // where the runner shares all of root's groups and nothing
        // else — then the exact-equality assertion above already
        // fully pins it.)
        let ambient: Vec<u32> = nix::unistd::getgroups()
            .expect("getgroups")
            .iter()
            .map(|g| g.as_raw())
            .filter(|g| !expected.contains(g))
            .collect();
        for g in &ambient {
            assert!(
                !got.contains(g),
                "ambient caller gid {g} leaked into the leader set \
                 (A9 regression — must derive from getgrouplist(user), \
                 never the caller's getgroups()): {got:?}"
            );
        }

        // Deduped.
        let mut sorted = got.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), got.len(), "no duplicate gids: {got:?}");
    }

    #[test]
    fn user_groups_unknown_user_fails_closed() {
        assert!(user_groups("halmasuit_no_such_user_zz", 1000).is_err());
    }
}
