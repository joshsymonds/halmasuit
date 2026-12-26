"""Check client-side Wayland messages from the single-output handover VM."""

import re


def _event(trace, pattern):
    match = re.search(pattern, trace, re.MULTILINE)
    assert match, f"Missing {pattern} in Wayland trace:\n{trace[:1600]}"
    return match


def _mapped(trace, role, surface):
    """Match the ack to this role and the first buffer to its wl_surface."""
    ack = _event(trace, rf"^{role}\.ack_configure\((\d+)\)")
    _event(trace[:ack.start()], rf"^{role}\.configure\({ack[1]}[,)]")
    attach = _event(trace, rf"^{surface}\.attach\(wl_buffer#")
    commit = _event(trace[attach.end():], rf"^{surface}\.commit\(")
    mapped = attach.end() + commit.end()
    assert ack.start() < mapped, f"{surface} committed before ack"
    return mapped


def assert_session_map(trace):
    created = _event(trace, r"get_xdg_surface\(new id (xdg_surface#\d+), (wl_surface#\d+)\)")
    role, surface = created.groups()
    messages = trace[created.end():]
    toplevel = _event(messages, rf"^{role}\.get_toplevel\(new id (xdg_toplevel#\d+)\)")
    initial = _event(messages, rf"^{surface}\.commit\(")
    configure = _event(messages, rf"^{toplevel[1]}\.configure\(")
    assert toplevel.start() < initial.start() < configure.start()
    assert initial.start() < _event(messages, rf"^{role}\.configure\(").start()
    assert initial.start() < _event(messages, rf"^{surface}\.attach\(wl_buffer#").start()
    mapped = _mapped(messages, role, surface)
    for device in ("keyboard", "pointer"):
        enter = _event(messages, rf"^wl_{device}#\d+\.enter\(\d+, {surface},")
        assert mapped <= enter.start(), f"{device} focus before first mapped frame"
    print(f"PASS: {toplevel[1]} configured, mapped, received keyboard and stationary pointer")


def assert_lock_cycle(trace):
    request = _event(trace, r"\.lock\(new id (ext_session_lock_v1#\d+)\)")
    lock = request[1]
    messages = trace[request.end():]
    created = _event(messages, rf"^{lock}\.get_lock_surface\(new id (\w+#\d+), (wl_surface#\d+),")
    role, surface = created.groups()
    # A compositor may signal locked after presenting a protective blank
    # frame, even before the locker maps. Do not impose an order here.
    locked = _event(messages, rf"^{lock}\.locked\(")
    release = _event(messages, rf"^{lock}\.unlock_and_destroy\(")
    assert locked.end() < release.start()
    assert f"{lock}.finished(" not in messages[:release.start()]
    active = messages[created.end():release.start()]
    _event(active, rf"^wl_keyboard#\d+\.enter\(\d+, {surface},")
    first = _event(active, rf"^{surface}\.commit\(")
    assert _mapped(active, role, surface) == first.end(), "lock committed without a buffer"
    print(f"PASS: {lock} locked, {surface} mapped and focused, explicit unlock")
