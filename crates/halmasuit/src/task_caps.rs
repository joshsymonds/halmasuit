//! Verify inherited renderer credentials in every `/proc/self/task/*/status`.
//!
//! Bootstrap drops privileges before exec. The renderer only checks the
//! result, including threads created during graphics initialization.

use std::io;

#[derive(Clone, Copy, Debug)]
pub enum Renderer {
    Bootstrapped { uid: u32, gid: u32 },
    Development,
}

/// The credential fields of one `/proc/<pid>/task/<tid>/status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCreds {
    /// Real, effective, saved, and filesystem uid.
    pub uids: [u32; 4],
    /// Real, effective, saved, and filesystem gid.
    pub gids: [u32; 4],
    /// Supplementary gids (the `Groups:` line).
    pub groups: Vec<u32>,
    pub cap_inh: u64,
    pub cap_prm: u64,
    pub cap_eff: u64,
    pub cap_bnd: u64,
    pub cap_amb: u64,
    pub no_new_privs: bool,
}

/// Parse a `Uid:` or `Gid:` value: exactly `N` space-separated ids.
fn id_slots<const N: usize>(name: &str, raw: &str) -> Result<[u32; N], String> {
    let parsed: Vec<u32> = raw
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("{name}: {raw:?}: {e}"))?;
    let len = parsed.len();
    parsed
        .try_into()
        .map_err(|_| format!("{name}: expected {N} values, got {len}"))
}

/// Parse the identity, capability and NoNewPrivs fields of a status file.
///
/// # Errors
/// A required line is missing or malformed.
pub fn parse_status(text: &str) -> Result<TaskCreds, String> {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .map(str::trim)
            .ok_or_else(|| format!("missing {name}: line"))
    };
    let cap = |name: &str| {
        let raw = field(name)?;
        u64::from_str_radix(raw, 16).map_err(|e| format!("{name}: {raw:?}: {e}"))
    };
    let uids: [u32; 4] = id_slots("Uid", field("Uid")?)?;
    let gids: [u32; 4] = id_slots("Gid", field("Gid")?)?;
    let groups_raw = field("Groups")?;
    let groups: Vec<u32> = groups_raw
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<_, _>>()
        .map_err(|e| format!("Groups: {groups_raw:?}: {e}"))?;
    Ok(TaskCreds {
        uids,
        gids,
        groups,
        cap_inh: cap("CapInh")?,
        cap_prm: cap("CapPrm")?,
        cap_eff: cap("CapEff")?,
        cap_bnd: cap("CapBnd")?,
        cap_amb: cap("CapAmb")?,
        no_new_privs: match field("NoNewPrivs")? {
            "1" => true,
            "0" => false,
            raw => return Err(format!("invalid NoNewPrivs: {raw:?}")),
        },
    })
}

/// A direct developer launch may inherit the user's groups, bounding
/// and inheritable sets, and NoNewPrivs setting. Both paths reject root,
/// mixed IDs and any permitted, effective or ambient capabilities.
fn check(creds: &TaskCreds, renderer: Renderer) -> Result<(), String> {
    let mut violations = Vec::new();
    let (uid, gid) = match renderer {
        Renderer::Bootstrapped { uid, gid } => {
            if !creds.groups.is_empty() {
                violations.push(format!("Groups {:?} != []", creds.groups));
            }
            if !creds.no_new_privs {
                violations.push("NoNewPrivs != 1".to_owned());
            }
            (uid, gid)
        }
        Renderer::Development => (creds.uids[0], creds.gids[0]),
    };
    for (name, ids, expected) in [("Uid", creds.uids, uid), ("Gid", creds.gids, gid)] {
        if matches!(expected, 0 | u32::MAX) {
            violations.push(format!("invalid {name} {expected}"));
        } else if ids != [expected; 4] {
            violations.push(format!("{name} {ids:?} != {expected}"));
        }
    }
    let mut check_cap = |name: &str, value: u64| {
        if value != 0 {
            violations.push(format!("{name} {value:016x} != 0"));
        }
    };
    check_cap("CapPrm", creds.cap_prm);
    check_cap("CapEff", creds.cap_eff);
    check_cap("CapAmb", creds.cap_amb);
    if matches!(renderer, Renderer::Bootstrapped { .. }) {
        check_cap("CapInh", creds.cap_inh);
        check_cap("CapBnd", creds.cap_bnd);
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations.join(", "))
    }
}

/// Audit every thread of this process against [`check`].
///
/// A thread that exits between the directory read and the status read
/// is skipped: it holds nothing any more.
///
/// # Errors
/// `/proc/self/task` is unreadable, a status file is malformed, or any
/// thread violates the invariant (all violations are reported).
pub fn audit_all_tasks(renderer: Renderer) -> io::Result<()> {
    let mut violations = Vec::new();
    let mut audited = 0_usize;
    for entry in std::fs::read_dir("/proc/self/task")? {
        let entry = entry?;
        let tid = entry.file_name().to_string_lossy().into_owned();
        let text = match std::fs::read_to_string(entry.path().join("status")) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let creds =
            parse_status(&text).map_err(|e| io::Error::other(format!("task {tid} status: {e}")))?;
        audited += 1;
        if let Err(v) = check(&creds, renderer) {
            violations.push(format!("task {tid}: {v}"));
        }
    }
    if audited == 0 {
        return Err(io::Error::other("/proc/self/task listed no readable task"));
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(io::Error::other(violations.join("; ")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `groups` is the kernel's `Groups:` field verbatim: space-separated
    /// gids, possibly empty. `gid` is the `Gid:` field verbatim: real,
    /// effective, saved, and filesystem gid.
    fn status(uid: &str, gid: &str, groups: &str, prm: &str, eff: &str, bnd: &str) -> String {
        format!(
            "Name:\thalmasuit\nUid:\t{uid}\nGid:\t{gid}\n\
             Groups:\t{groups}\n\
             CapInh:\t0000000000000000\nCapPrm:\t{prm}\nCapEff:\t{eff}\n\
             CapBnd:\t{bnd}\nCapAmb:\t0000000000000000\nNoNewPrivs:\t1\n"
        )
    }

    const KILL: &str = "0000000000000020";
    const NONE: &str = "0000000000000000";
    const FULL: &str = "000001ffffffffff";
    const UID: &str = "998\t998\t998\t998";
    const GID: &str = "997\t997\t997\t997";
    const RENDERER: Renderer = Renderer::Bootstrapped { uid: 998, gid: 997 };

    fn unprivileged() -> TaskCreds {
        parse_status(&status(UID, GID, "", NONE, NONE, NONE)).unwrap()
    }

    #[test]
    fn parses_uid_gid_group_and_capability_lines() {
        let creds = parse_status(&status(UID, GID, "", KILL, KILL, NONE)).unwrap();
        assert_eq!(
            creds,
            TaskCreds {
                uids: [998; 4],
                gids: [997; 4],
                groups: Vec::new(),
                cap_inh: 0,
                cap_prm: 32,
                cap_eff: 32,
                cap_bnd: 0,
                cap_amb: 0,
                no_new_privs: true,
            }
        );
    }

    #[test]
    fn main_and_worker_threads_require_empty_capabilities() {
        assert_eq!(check(&unprivileged(), RENDERER), Ok(()));
        let creds = parse_status(&status(UID, GID, "", KILL, KILL, NONE)).unwrap();
        let err = check(&creds, RENDERER).unwrap_err();
        assert!(err.contains("CapPrm") && err.contains("CapEff"), "{err}");
    }

    #[test]
    fn no_new_privs_is_required() {
        let text = status(UID, GID, "", NONE, NONE, NONE);
        let (prefix, _) = text.split_once("NoNewPrivs:").unwrap();
        for invalid in [prefix.to_owned(), format!("{prefix}NoNewPrivs: 2")] {
            assert!(parse_status(&invalid).unwrap_err().contains("NoNewPrivs"));
        }
        let unset = parse_status(&format!("{prefix}NoNewPrivs: 0")).unwrap();
        assert!(check(&unset, RENDERER).unwrap_err().contains("NoNewPrivs"));
    }

    #[test]
    fn development_allows_ordinary_login_credentials() {
        let mut creds = parse_status(&status(UID, GID, "42 997", NONE, NONE, FULL)).unwrap();
        creds.no_new_privs = false;
        creds.cap_inh = 1;
        assert_eq!(check(&creds, Renderer::Development), Ok(()));
        creds.cap_prm = 1;
        assert!(check(&creds, Renderer::Development).is_err());
    }

    #[test]
    fn root_and_invalid_ids_are_refused_even_if_configured() {
        for id in [0, u32::MAX] {
            let mut creds = unprivileged();
            creds.uids = [id; 4];
            creds.gids = [id; 4];
            for renderer in [
                Renderer::Development,
                Renderer::Bootstrapped { uid: id, gid: id },
            ] {
                let err = check(&creds, renderer).unwrap_err();
                assert!(err.contains("Uid") && err.contains("Gid"), "{err}");
            }
        }
    }

    /// Supplementary `shadow` (gid 42) inherited from the unit would let
    /// the compositor read /etc/shadow.
    #[test]
    fn supplementary_group_shadow_fails() {
        let creds = parse_status(&status(UID, GID, "42", NONE, NONE, NONE)).unwrap();
        let err = check(&creds, RENDERER).unwrap_err();
        assert!(err.contains("Groups"), "{err}");
    }

    #[test]
    fn supplementary_input_group_fails() {
        let creds = parse_status(&status(UID, GID, "990", NONE, NONE, NONE)).unwrap();
        let err = check(&creds, RENDERER).unwrap_err();
        assert!(err.contains("Groups"), "{err}");
    }

    #[test]
    fn each_wrong_uid_and_gid_slot_fails() {
        for slot in 0..4 {
            let mut creds = unprivileged();
            creds.uids[slot] = 0;
            creds.gids[slot] = 990;
            for renderer in [RENDERER, Renderer::Development] {
                let err = check(&creds, renderer).unwrap_err();
                assert!(
                    err.contains("Uid") && err.contains("Gid"),
                    "slot {slot}: {err}"
                );
            }
        }
    }

    #[test]
    fn uniform_ids_must_match_the_configured_account() {
        let other = Renderer::Bootstrapped { uid: 997, gid: 998 };
        let err = check(&unprivileged(), other).unwrap_err();
        assert!(err.contains("Uid") && err.contains("Gid"), "{err}");
    }

    #[test]
    fn each_nonempty_capability_set_fails() {
        let text = status(UID, GID, "", NONE, NONE, NONE);
        for name in ["CapInh", "CapPrm", "CapEff", "CapBnd", "CapAmb"] {
            let changed = text.replace(&format!("{name}:\t{NONE}"), &format!("{name}:\t{FULL}"));
            let err = check(&parse_status(&changed).unwrap(), RENDERER).unwrap_err();
            assert!(err.contains(name), "{err}");
        }
    }

    #[test]
    fn missing_gid_line_is_a_parse_error() {
        let text = "Uid:\t998\t998\t998\t998\nGroups:\t\nCapInh:\t0\nCapPrm:\t0\n\
                    CapEff:\t0\nCapBnd:\t0\nCapAmb:\t0\n";
        let err = parse_status(text).unwrap_err();
        assert!(err.contains("Gid"), "{err}");
    }

    #[test]
    fn gid_line_with_three_values_is_a_parse_error() {
        let err = parse_status(&status(UID, "998\t998\t990", "", NONE, NONE, NONE)).unwrap_err();
        assert!(err.contains("Gid"), "{err}");
    }

    #[test]
    fn non_numeric_gid_is_a_parse_error() {
        let err =
            parse_status(&status(UID, "998\t998\tinput\t998", "", NONE, NONE, NONE)).unwrap_err();
        assert!(err.contains("Gid"), "{err}");
    }

    #[test]
    fn missing_groups_line_is_a_parse_error() {
        let text = "Uid:\t998\t998\t998\t998\nGid:\t998\t998\t998\t998\nCapInh:\t0\n\
                    CapPrm:\t0\nCapEff:\t0\nCapBnd:\t0\nCapAmb:\t0\n";
        let err = parse_status(text).unwrap_err();
        assert!(err.contains("Groups"), "{err}");
    }

    #[test]
    fn missing_capability_line_is_a_parse_error() {
        let text = "Uid:\t998\t998\t998\t998\nGid:\t998\t998\t990\t998\nGroups:\t\n\
                    CapPrm:\t0000000000000020\n";
        let err = parse_status(text).unwrap_err();
        assert!(err.contains("CapInh"), "{err}");
    }
}
