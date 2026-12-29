use super::{Endpoint, Preference, Resolver, Unavailable};

type Graph = Resolver<&'static str, u32, u64>;

fn sink(identity: &'static str, node: u32, serial: u64) -> Endpoint<&'static str, u32, u64> {
    Endpoint {
        identity: Some(identity),
        node,
        connection: serial,
        profile: Some("stereo".into()),
    }
}

const HEADSET: Preference<&str> = Preference::Pinned {
    identity: "headset",
    profile: None,
};

#[test]
fn cold_missing_replug_renumber_and_address_reuse() {
    let mut graph = Graph::default();
    assert_eq!(graph.current().unwrap_err(), Unavailable::Unsynchronized);
    assert_eq!(
        graph.reconcile(vec![], None, &HEADSET).unwrap_err(),
        Unavailable::Missing
    );
    let first = graph
        .reconcile(vec![sink("headset", 10, 43)], None, &HEADSET)
        .unwrap()
        .token
        .clone();
    let other = || sink("dock", 10, 44);
    assert_eq!(
        graph
            .reconcile(vec![other()], Some(&10), &HEADSET)
            .unwrap_err(),
        Unavailable::Missing
    );
    assert!(!graph.is_current(&first));

    let selected = graph
        .reconcile(vec![other(), sink("headset", 27, 45)], Some(&10), &HEADSET)
        .unwrap();
    assert_eq!(selected.endpoint.node, 27);
    let second = selected.token.clone();
    assert_ne!(first, second);
    graph
        .reconcile(vec![sink("headset", 27, 46)], None, &HEADSET)
        .unwrap();
    assert!(!graph.is_current(&second));
}

#[test]
fn default_moves_and_late_open_never_survives_a_round_trip() {
    let mut graph = Graph::default();
    let outputs = || vec![sink("internal", 5, 30), sink("dock", 8, 25)];
    let first = graph
        .reconcile(outputs(), Some(&5), &Preference::Default)
        .unwrap()
        .token
        .clone();
    let mut reordered = outputs();
    reordered.reverse();
    graph
        .reconcile(reordered, Some(&5), &Preference::Default)
        .unwrap();
    assert!(graph.is_current(&first));

    let dock = graph
        .reconcile(outputs(), Some(&8), &Preference::Default)
        .unwrap();
    assert_eq!(dock.endpoint.identity, Some("dock"));
    assert_ne!(dock.token, first);
    graph
        .reconcile(outputs(), Some(&5), &Preference::Default)
        .unwrap();
    assert!(!graph.is_current(&first));
    for missing in [Some(&21), None] {
        assert_eq!(
            graph
                .reconcile(outputs(), missing, &Preference::Default)
                .unwrap_err(),
            Unavailable::Missing
        );
    }
}

#[test]
fn profile_changes_require_reopen_and_pinned_profiles_never_fall_back() {
    let mut graph = Graph::default();
    let stereo = sink("headset", 7, 40);
    let first = graph
        .reconcile(vec![stereo], None, &HEADSET)
        .unwrap()
        .token
        .clone();
    let voice = || Endpoint {
        profile: Some("voice".into()),
        ..sink("headset", 7, 40)
    };
    let duplex = graph
        .reconcile(vec![voice()], None, &HEADSET)
        .unwrap()
        .token
        .clone();
    assert!(!graph.is_current(&first));
    graph
        .reconcile(vec![sink("headset", 7, 40)], None, &HEADSET)
        .unwrap();
    assert!(!graph.is_current(&duplex));
    assert!(!graph.is_current(&first));

    let pinned = Preference::Pinned {
        identity: "headset",
        profile: Some("stereo".into()),
    };
    assert_eq!(
        graph.reconcile(vec![voice()], None, &pinned).unwrap_err(),
        Unavailable::Missing
    );
    assert_eq!(
        graph
            .reconcile(vec![voice(), sink("headset", 8, 42)], Some(&8), &pinned)
            .unwrap_err(),
        Unavailable::Ambiguous
    );
}

#[test]
fn identity_change_alone_invalidates_the_default_selection() {
    let mut graph = Graph::default();
    let pending = graph
        .reconcile(vec![sink("dock", 8, 25)], Some(&8), &Preference::Default)
        .unwrap()
        .token
        .clone();
    graph
        .reconcile(vec![sink("headset", 8, 25)], Some(&8), &Preference::Default)
        .unwrap();
    assert!(!graph.is_current(&pending));
}

#[test]
fn duplicates_and_conflicting_addresses_break_continuity() {
    let mut graph = Graph::default();
    let first = || sink("headset", 6, 41);
    let pending = graph
        .reconcile(vec![first()], None, &HEADSET)
        .unwrap()
        .token
        .clone();
    for policy in [HEADSET, Preference::Only] {
        assert_eq!(
            graph
                .reconcile(vec![first(), sink("headset", 9, 42)], None, &policy)
                .unwrap_err(),
            Unavailable::Ambiguous
        );
    }
    graph.reconcile(vec![first()], None, &HEADSET).unwrap();
    assert!(!graph.is_current(&pending));
    assert_eq!(
        graph
            .reconcile(vec![first(), sink("dock", 6, 44)], None, &HEADSET)
            .unwrap_err(),
        Unavailable::InvalidInventory
    );
    assert!(graph.current().is_err());
}

#[test]
fn loss_and_restart_reject_an_identical_snapshot_token() {
    let mut graph = Graph::default();
    let inventory = || {
        vec![Endpoint {
            identity: None,
            ..sink("anonymous", 4, 50)
        }]
    };
    let old = graph
        .reconcile(inventory(), None, &Preference::Only)
        .unwrap()
        .token
        .clone();
    graph.invalidate();
    assert!(!graph.is_current(&old));
    graph
        .reconcile(inventory(), None, &Preference::Only)
        .unwrap();
    assert!(!graph.is_current(&old));
    let mut restarted = Graph::default();
    restarted
        .reconcile(inventory(), None, &Preference::Only)
        .unwrap();
    assert!(!restarted.is_current(&graph.current().unwrap().token));
    assert_eq!(
        graph.reconcile(inventory(), None, &HEADSET).unwrap_err(),
        Unavailable::Missing
    );
}
