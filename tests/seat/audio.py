"""Playback oracle for two continuous stereo S16 signals at 48 kHz."""

import cmath
import itertools
import time

TONES = {"test": 440, "alice": 880}
POLARITY = {"test": 1, "alice": -1}
WINDOW = 9600  # 200 ms for the original positive and isolation checks
BLOCK = WINDOW // 4  # 50 ms, an integer number of cycles of either tone
BASIS = {
    hz: [cmath.exp(-2j * cmath.pi * hz * i / 48000) for i in range(WINDOW)]
    for hz in TONES.values()
}


def amplitude(pcm, hz):
    return round(2 * abs(sum(x * w for x, w in zip(pcm, BASIS[hz]))) / len(pcm))


class Audio:
    """Consume every appended frame, including waits between positive probes."""

    def __init__(self, read, owner=None):
        self.read = read
        self.owner = owner
        self.pending = []
        self.frames = 0
        self.trailing_silence = 0

    def observe(self):
        samples = self.read()
        assert len(samples) % 2 == 0
        self.frames += len(samples) // 2
        if self.owner is None:
            assert not any(samples), (
                "nonzero while parked",
                self.frames,
                max(map(abs, samples)),
            )
            return samples

        # A discontinuous sine can also excite the other frequency bin.
        # Independent stereo signs identify the writer even in a single
        # frame, including partial blocks and samples before the next read.
        sign = POLARITY[self.owner]
        for i in range(0, len(samples), 2):
            left, right = samples[i], samples[i + 1]
            self.trailing_silence = 0 if left or right else self.trailing_silence + 1
            # Allow only small integer rounding differences in the graph.
            assert abs(left - sign * right) <= 4, (
                "foreign tone or broken stereo identity",
                self.owner,
                self.frames - (len(samples) - i) // 2,
                left,
                right,
            )

        # Keep incomplete blocks across reads. Never discard the leading
        # samples while waiting for a route to become audible.
        self.pending.extend(samples)
        end = len(self.pending) // (2 * BLOCK) * (2 * BLOCK)
        for start in range(0, end, 2 * BLOCK):
            first = self.frames - (len(self.pending) - start) // 2
            self.check_other(self.pending[start : start + 2 * BLOCK], first)
        del self.pending[:end]
        return samples

    def check_other(self, samples, first):
        other = next(hz for user, hz in TONES.items() if user != self.owner)
        for channel in (0, 1):
            pcm = samples[channel::2]
            # Zero-pad only at the end of a grant, to keep the noise
            # threshold meaningful even for a fractional final cycle.
            pcm.extend([0] * (BLOCK - len(pcm)))
            level = amplitude(pcm, other)
            assert level < 500, (
                "foreign tone",
                self.owner,
                f"frames {first}..{first + len(samples) // 2}",
                f"channel {channel}",
                f"{other} Hz = {level}",
                f"wanted {TONES[self.owner]} Hz = {amplitude(pcm, TONES[self.owner])}",
                f"stereo identity matched {self.owner}",
                f"silent samples = {pcm.count(0)}",
                f"largest adjacent step = {max(abs(a - b) for a, b in itertools.pairwise(pcm))}",
            )

    def allow(self, user):
        self.observe()
        if user != self.owner:
            assert user is None or self.owner is None, (
                "missing cutoff",
                self.owner,
                user,
            )
            if self.pending:
                self.check_other(self.pending, self.frames - len(self.pending) // 2)
                self.pending.clear()
            print("Playback owner", self.owner, "->", user, "at frame", self.frames)
            self.owner = user
            if user is not None:
                self.trailing_silence = 0

    def silence(self):
        # Only the outgoing tone is permitted during downstream drain.
        # A second silence probe never reopens the grace period.
        if self.owner is not None:
            time.sleep(0.15)
            self.allow(None)
        time.sleep(0.4)
        self.observe()

    def audible(self, user):
        assert self.owner == user, (self.owner, user)
        self.observe()
        end = time.monotonic() + 12
        seen = []
        good = 0
        pending = []
        while time.monotonic() < end:
            time.sleep(0.25)
            pending.extend(self.observe())
            if len(pending) < 2 * WINDOW:
                continue
            window = pending[-2 * WINDOW :]
            pending.clear()
            self.check_other(window, self.frames - WINDOW)
            levels = [amplitude(window[i::2], TONES[user]) for i in (0, 1)]
            seen.append((self.frames, levels))
            good += min(levels) > 3000
            if good >= 2:
                print("Playback", user, seen)
                return
        raise AssertionError(("missing playback", user, TONES[user], self.frames, seen))
