"""Installed native journey checks, shared by software and render-node runs."""


MAIN = [
    (0, "boot"), (3000, "show_luks"), (3750, "retry"), (5000, "unlock_disk"),
    (9000, "login"), (14000, "lock"), (17250, "retry"), (18500, "unlock"),
    (23000, "shutdown"),
]


def events(state):
    return [(e["ms"], e["action"]) for e in state["events"]]


def command(app, *args, rejected=False):
    return app.cli("attach", app.target, *map(str, args), rejected=rejected)


def frame(app, ms):
    state = app.call("seek", ms=ms)
    assert state["ms"] == ms
    return app.parity()


def exercise(app, evaluate):
    main = app.call()
    assert main.get("scenario") == "Main", "pathless Studio must start on Main"
    assert main["scenarios"] == ["Main"] and events(main) == MAIN
    assert main["end_ms"] == 25500 and main["ms"] == 8500 and not main["playing"]
    assert main["chrome_visible"] and main["state"] == "greeter"
    assert main["prompt"] == "login" and set(main["actions"]) == {"retry", "login", "shutdown"}
    assert len(main["transitions"]) == len(MAIN)
    assert not main["transitions"][2] and not main["transitions"][6]
    assert [9000, 12000] in main["transitions"][4]
    app.call("layout", width=320, height=180, heads=1, hz=60)
    disk = app.call("seek", ms=3750)
    assert disk["prompt"] == "luks" and disk["failures"] == 1
    locked = app.call("seek", ms=17250)
    assert locked["state"] == "locked" and locked["prompt"] == "unlock"
    assert locked["failures"] == 1 and locked["session"] == 1
    resumed = app.call("seek", ms=18500)
    assert resumed["session"] == 1 and resumed["phase"] == "unlock"
    assert resumed["failures"] == 0 and resumed["prompt"] is None
    branch(app)
    visits(app)
    export(app, evaluate)


def branch(app):
    # Compare independent, content-checked readbacks on each path, including
    # a turn in flight and the last whole millisecond before divergence.
    prefix = {ms: frame(app, ms) for ms in (3750, 6150, 8499)}
    future = frame(app, 9550)
    before = frame(app, 8500)
    current = app.call()
    command(app, "record", "retry", "--revision", current["revision"] - 1, rejected=True)
    app.call("record", action="unlock", reject=True)
    unchanged = app.call()
    for key in ("revision", "draft", "ms", "events", "scenarios"):
        assert unchanged[key] == current[key], key
    fork = command(app, "record", "retry", "--revision", current["revision"])
    name = fork["scenario"]
    assert name != "Main" and set(fork["scenarios"]) == {"Main", name}
    assert events(fork) == MAIN[:4] + [(8500, "retry")]
    assert fork["ms"] == 9500 and fork["failures"] == 1 and fork["prompt"] == "login"
    twice = command(app, "record", "retry")
    assert twice["failures"] == 2 and twice["ms"] == 10500
    signed_in = command(app, "record", "login")
    assert signed_in["failures"] == 0 and signed_in["session"] == 1
    assert signed_in["ms"] == 14500
    assert events(signed_in) == events(fork) + [(9500, "retry"), (10500, "login")]
    assert frame(app, 9550) != future
    assert frame(app, 8500) == before
    assert not command(app, "toggle-chrome", "false")["chrome_visible"]
    assert app.parity() == before
    assert command(app, "toggle-chrome", "true")["chrome_visible"]
    for ms in reversed(prefix):
        assert frame(app, ms) == prefix[ms], ms
    restored = command(app, "scenario", "Main")
    assert events(restored) == MAIN and restored["end_ms"] == 25500
    assert frame(app, 9550) == future
    assert events(command(app, "scenario", name)) == events(signed_in)


def visits(app):
    new = command(app, "new-scenario", "Cycles")
    assert new["ms"] == 0 and events(new) == [(0, "boot")]
    assert {"show_luks", "show_greeter"} <= set(new["actions"])
    # Mirror story/journeys.rs's long desktop and interrupted lock cycles.
    # Then revisit Greeter and retry at the exact time of the second login.
    path = [
        (3000, "show_greeter"), (6000, "login"), (100000, "lock"), (100750, "unlock"),
        (101125, "lock"), (101500, "unlock"), (105000, "logout"), (109000, "retry"),
        (109000, "login"), (113000, "lock"), (116000, "shutdown"),
    ]
    for index, (ms, action) in enumerate(path, 1):
        state = command(app, "record", action, "--ms", ms)
        assert state["scenario"] == "Cycles" and state["ms"] == ms
        assert state["event_index"] == index and events(state) == [(0, "boot"), *path[:index]]
    assert state["state"] == "shutdown" and not state["actions"]
    for ms, stage in [(101500, 2.75), (90000, 3), (101125, 2.875), (100750, 2.75)]:
        app.call("seek", ms=ms)
        rendered = app.rendered()
        assert rendered["ms"] == ms and rendered["session"] == 1
        assert rendered["sampled"]["hexrain"]["stage"] == stage, ms
        app.parity(rendered)
    login = app.call("seek", ms=109000)
    assert login["state"] == "desktop" and login["session"] == 2 and login["failures"] == 0
    interrupted = frame(app, 100900)
    command(app, "retime-event", 4, 101126, rejected=True)
    retimed = command(app, "retime-event", 4, 101000)
    changed = events(state)
    changed[4] = (101000, "unlock")
    assert events(retimed) == changed
    locked = app.call("seek", ms=100900)
    assert locked["ms"] == 100900 and locked["state"] == "locked"
    assert app.parity() != interrupted
    assert events(app.call("undo")) == events(state)
    assert frame(app, 100900) == interrupted
    assert events(app.call("redo")) == changed
    saved = app.root / "cycles.json"
    app.call("save", path=saved)
    original = frame(app, 101050)
    command(app, "scenario", "Main")
    reopened = app.call("open", path=saved, discard=True)
    assert reopened["scenario"] == "Cycles" and events(reopened) == changed
    assert reopened["scenarios"] == new["scenarios"]
    assert frame(app, 101050) == original
    restarted = command(app, "restart")
    assert restarted["playing"] and restarted["ms"] == 0
    app.until("journey playback", lambda s: s["playing"] and s["ms"] > 0)
    app.call("pause")
    app.call("seek", ms=101000)
    app.job("profile", frames=4, warmup=1)
    command(app, "scenario", "Main")
    replay = app.call("replay", point=0, index=3)
    assert replay["scenario"] == "Cycles" and replay["ms"] == 101050
    assert app.parity() == original


def export(app, evaluate):
    command(app, "scenario", "Main")
    altered = command(app, "turn", "unlock", 700)
    assert altered["export_errors"], "shared Desktop binding cannot represent unequal turns"
    invalid = app.root / "unequal-turns"
    app.call("export", path=invalid, reject=True)
    assert not invalid.exists()
    restored = command(app, "turn", "unlock", "native")
    assert not restored["export_errors"], restored["export_errors"]
    dest = app.root / "journey-export"
    app.call("export", path=dest)
    assert evaluate(dest / "default.nix")["type"] == "hexrain"
