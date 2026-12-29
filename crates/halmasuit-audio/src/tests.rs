use super::*;

fn pair() -> (OwnedFd, OwnedFd) {
    net::socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::NONBLOCK | SocketFlags::CLOEXEC,
        None,
    )
    .unwrap()
}

fn receive(fd: &OwnedFd) -> rustix::io::Result<Vec<u8>> {
    let mut data = vec![0; PACKET + 1];
    let (n, _) = net::recv(fd, &mut data, RecvFlags::empty())?;
    data.truncate(n);
    Ok(data)
}

#[test]
fn lab_invocation_and_sink_are_stable() {
    assert_eq!(Login::parse(std::iter::empty()).unwrap(), Login::Lab);
    assert_eq!(playback_monitor().sink, "lab-sink");
    assert!(Login::parse(["--other".into()].into_iter()).is_err());
    assert!(Login::parse(["--seatless".into(), "extra".into()].into_iter()).is_err());
}

#[test]
fn seatless_login_only_confirms_without_activation() {
    let login = Login::parse(["--seatless".into()].into_iter()).unwrap();
    assert_eq!(login, Login::Seatless);
    let (client, server) = pair();
    let (parent, _alive) = pair();
    net::send(&server, b"+", SendFlags::empty()).unwrap();
    assert!(confirm(&client, &parent, || login.select()).is_err());
    assert_eq!(receive(&server), Err(Errno::AGAIN));
    net::send(&server, b"=", SendFlags::empty()).unwrap();
    assert!(confirm(&client, &parent, || login.select()).unwrap());
    assert_eq!(receive(&server).unwrap(), b"+");
}

#[test]
fn only_an_exact_greeting_can_trigger_selection() {
    let (client, server) = pair();
    let (parent, _alive) = pair();
    for greeting in [b"-".as_slice(), b"++", b"+suffix", b"=="] {
        net::send(&server, greeting, SendFlags::empty()).unwrap();
        assert!(!confirm(&client, &parent, || panic!("unexpected activation")).unwrap());
        assert_eq!(receive(&server), Err(Errno::AGAIN));
    }
    net::send(&server, b"=", SendFlags::empty()).unwrap();
    assert!(confirm(&client, &parent, || panic!("recovery changed seats")).unwrap());
    assert_eq!(receive(&server).unwrap(), b"+");
    net::send(&server, b"+", SendFlags::empty()).unwrap();
    assert!(
        confirm(&client, &parent, || {
            assert_eq!(receive(&server), Err(Errno::AGAIN));
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(receive(&server).unwrap(), b"+");
}

#[test]
fn failed_or_superseded_selection_never_confirms() {
    let (parent, alive) = pair();
    let (client, server) = pair();
    net::send(&server, b"+", SendFlags::empty()).unwrap();
    assert!(confirm(&client, &parent, || Err("denied".into())).is_err());
    assert_eq!(receive(&server), Err(Errno::AGAIN));
    net::send(&server, b"+", SendFlags::empty()).unwrap();
    assert!(
        !confirm(&client, &parent, || {
            drop(alive);
            Ok(())
        })
        .unwrap()
    );
    assert_eq!(receive(&server), Err(Errno::AGAIN));
}

#[test]
fn split_large_quantum_at_frame_boundaries() {
    let (client, server) = pair();
    let samples = [23; 1024 * FRAME];
    assert!(send_pcm(&client, &samples));
    for packet in samples.chunks(PACKET) {
        assert_eq!(receive(&server).unwrap(), packet);
    }
    assert!(!send_pcm(&client, &samples[1..]));
    assert!(send_pcm(&client, &[]));
    assert_eq!(receive(&server), Err(Errno::AGAIN));
}

#[test]
fn full_socket_discards_audio_and_next_callback_sends_fresh_frames() {
    let (client, server) = pair();
    sockopt::set_socket_send_buffer_size(&client, 4 * PACKET).unwrap();
    let full = [1; PACKET];
    while net::send(&client, &full, SendFlags::empty()).is_ok() {}
    assert!(send_pcm(&client, &[2; PACKET]));
    while let Ok(queued) = receive(&server) {
        assert_eq!(queued, full);
    }
    assert!(send_pcm(&client, &[3; FRAME]));
    assert_eq!(receive(&server).unwrap(), [3; FRAME]);
    drop(server);
    assert!(!send_pcm(&client, &full));
}
