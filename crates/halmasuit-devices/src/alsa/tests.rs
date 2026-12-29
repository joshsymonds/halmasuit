use std::ffi::OsStr;
use std::fs::{self, File};
use std::io;
use std::os::fd::AsFd;

use nix::poll::{PollFd, PollFlags, poll};

use super::{Description, Identity, Monitor, Pcm, Preference, Unavailable, describe_card};

#[test]
fn card_metadata_must_be_ready_and_on_the_configured_seat() {
    let mut properties =
        std::collections::BTreeMap::from([("ID_ID", "usb-model"), ("ID_PATH", "left-port")]);
    assert!(describe_card("seat0", None, |k| properties.get(k).map(OsStr::new)).is_none());
    properties.insert("SOUND_INITIALIZED", "1");
    let card = |k: &str| properties.get(k).map(OsStr::new);
    assert!(describe_card("elsewhere", None, card).is_none());
    assert!(describe_card("seat0", Some(OsStr::new("elsewhere")), card).is_none());
    assert_eq!(
        describe_card("seat0", None, card).unwrap().identity,
        Some(Identity::Port("left-port".into()))
    );
    properties.insert("ID_SERIAL_SHORT", "example");
    properties.insert("ID_ID", "usb-model-example");
    properties.insert("ID_SEAT", "elsewhere");
    let card = |k: &str| properties.get(k).map(OsStr::new);
    assert_eq!(
        describe_card("elsewhere", None, card).unwrap().identity,
        Some(Identity::Serial("usb-model-example".into()))
    );
}

#[test]
fn numeric_playback_names_only() {
    for name in [
        "pcmC1D3c",
        "controlC1",
        "pcmC3D+4p",
        "pcmC11D02p",
        "pcmC999999999999D1p",
        "pcmC2D8p.tmp",
    ] {
        assert_eq!(Pcm::parse(OsStr::new(name)), None);
    }
    assert_eq!(
        Pcm::parse(OsStr::new("pcmC13D11p"))
            .unwrap()
            .hardware_name(),
        "hw:13,11"
    );
}

// Exercise real watch setup, poll, enumeration, pinning and descriptor
// comparisons on a private directory. Substitute only the hardware probe.
fn scan(monitor: &mut Monitor) -> io::Result<()> {
    monitor.scan(&Preference::Only, |_, _, _, _| {
        Ok(Some(Description { identity: None }))
    })
}

fn event(monitor: &Monitor) {
    let mut fds = [PollFd::new(monitor.as_fd(), PollFlags::POLLIN)];
    assert_eq!(poll(&mut fds, 500_u16).unwrap(), 1);
    assert_eq!(fds[0].revents(), Some(PollFlags::POLLIN));
}

#[test]
fn cold_scan_and_real_events_for_replacement_removal_and_renumber() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("snd");
    fs::create_dir(&dir)?;
    let path = dir.join("pcmC7D2p");
    let original = File::create(&path)?;
    File::create(dir.join("pcmC7D2c"))?;
    let mut monitor = Monitor::at(dir.clone(), "fixture")?;
    // Production probe rejects these regular files.
    monitor.refresh(&Preference::Only)?;
    assert_eq!(monitor.current().unwrap_err(), Unavailable::Missing);
    scan(&mut monitor)?;
    let first = monitor.current().unwrap();
    let token = first.token.clone();
    assert!(first.endpoint.connection.matches(&original)?);
    File::create(dir.join("pcmC11D3c"))?;
    event(&monitor);
    scan(&mut monitor)?;
    assert!(monitor.is_current(&token));

    fs::remove_file(&path)?;
    let recycled = File::create(&path)?;
    event(&monitor);
    scan(&mut monitor)?;
    assert!(!monitor.is_current(&token));
    let current = &monitor.current().unwrap().endpoint.connection;
    assert!(!current.matches(&original)?);
    assert!(current.matches(&recycled)?);

    fs::remove_file(&path)?;
    event(&monitor);
    scan(&mut monitor)?;
    assert_eq!(monitor.current().unwrap_err(), Unavailable::Missing);
    File::create(dir.join("pcmC15D10p"))?;
    event(&monitor);
    scan(&mut monitor)?;
    assert_eq!(
        monitor.current().unwrap().endpoint.node.hardware_name(),
        "hw:15,10"
    );
    Ok(())
}

#[test]
fn absent_directory_racing_scan_and_failed_resync_are_fail_closed() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("snd");
    let mut monitor = Monitor::at(dir.clone(), "fixture")?;
    scan(&mut monitor)?;
    assert_eq!(monitor.current().unwrap_err(), Unavailable::Missing);
    fs::create_dir(&dir)?;
    File::create(dir.join("pcmC2D1p"))?;
    event(&monitor);
    scan(&mut monitor)?;
    let first = monitor.current().unwrap().token.clone();

    let err = monitor.scan(&Preference::Only, |_, path, _, _| {
        fs::remove_file(path)?;
        File::create(path)?;
        Ok(Some(Description { identity: None }))
    });
    assert_eq!(err.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert_eq!(monitor.current().unwrap_err(), Unavailable::Unsynchronized);
    scan(&mut monitor)?;
    assert!(!monitor.is_current(&first));
    let err = monitor.scan(&Preference::Only, |_, _, _, _| {
        Err(io::ErrorKind::PermissionDenied.into())
    });
    assert_eq!(err.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(monitor.current().unwrap_err(), Unavailable::Unsynchronized);
    Ok(())
}

#[test]
fn watch_disruption_invalidates_even_if_the_inode_returns() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("snd");
    let away = tmp.path().join("away");
    fs::create_dir(&dir)?;
    let original = File::create(dir.join("pcmC6D4p"))?;
    let mut monitor = Monitor::at(dir.clone(), "fixture")?;
    scan(&mut monitor)?;
    let previous = monitor.current().unwrap().token.clone();
    fs::rename(&dir, &away)?;
    fs::rename(&away, &dir)?;
    event(&monitor);
    scan(&mut monitor)?;
    assert!(!monitor.is_current(&previous));
    assert!(
        monitor
            .current()
            .unwrap()
            .endpoint
            .connection
            .matches(&original)?
    );
    Ok(())
}

#[test]
fn enumerate_competing_outputs_and_pin_one_across_renumbering() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    for (name, serial) in [("pcmC3D1p", "internal"), ("pcmC9D2p", "dock")] {
        fs::write(dir.join(name), serial)?;
    }
    let describe = |_: &str, path: &std::path::Path, _: Pcm, _: &nix::sys::stat::FileStat| {
        Ok(Some(Description {
            identity: Some(Identity::Serial(fs::read_to_string(path)?)),
        }))
    };
    let mut monitor = Monitor::at(dir.to_owned(), "fixture")?;
    monitor.scan(&Preference::Only, describe)?;
    assert_eq!(monitor.current().unwrap_err(), Unavailable::Ambiguous);
    assert_eq!(monitor.available().len(), 2);
    let node = Pcm { card: 9, device: 2 };
    let preference = Preference::Pinned {
        identity: monitor.available()[&node].clone().unwrap(),
        profile: None,
    };
    monitor.scan(&preference, describe)?;
    let selected = monitor.current().unwrap();
    assert_eq!(selected.endpoint.node, node);
    let token = selected.token.clone();
    fs::rename(dir.join("pcmC9D2p"), dir.join("pcmC5D8p"))?;
    monitor.scan(&preference, describe)?;
    assert_eq!(
        monitor.current().unwrap().endpoint.node.hardware_name(),
        "hw:5,8"
    );
    assert!(!monitor.is_current(&token));
    monitor.invalidate();
    assert!(monitor.available().is_empty());
    Ok(())
}
