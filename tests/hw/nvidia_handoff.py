"""Interpret opt-in HS-DP records. No profile verdict or wire continuity inference."""

from fractions import Fraction

EDGES = ("sync_end_x", "sync_end_y", "blank_start_x", "blank_start_y",
         "blank_end_x", "blank_end_y", "hsync_polarity", "vsync_polarity")


def number(fields: dict[str, str], key: str) -> int | None:
    try:
        value = int(fields.get(key, ""), 0)
        return value if 0 <= value < 2**32 else None
    except ValueError:
        return None


def raster_summary(armed: dict[str, str], proposed: dict[str, str]) -> str:
    """Compare EVO coordinates, including the split 31+4 bit clock (C97D/CA7D)."""
    old = new = None
    if number(armed, "core_class") in (0xC97D, 0xCA7D):
        lo, hi, adj = (number(armed, k) for k in (
            "pixel_clock_hz_lo", "pixel_clock_hz_hi", "adj1000div1001"))
        if (lo is not None and 0 <= lo < 2**31 and hi is not None and 0 <= hi < 16
                and adj in (0, 1)):
            hz = Fraction((hi << 31) + lo) * (Fraction(1000, 1001) if adj else 1)
            old = (hz, number(armed, "raster_width"), number(armed, "raster_height"))
    khz = number(proposed, "pixel_khz")
    if khz:
        new = (khz * 1000, number(proposed, "htotal"), number(proposed, "vtotal"))

    def refresh(mode):
        if mode and all(v and v > 0 for v in mode):
            return f"{float(mode[0] / (mode[1] * mode[2])):.3f}"
        return "unknown"

    cached, requested = refresh(old), refresh(new)
    result = "unknown"
    if "unknown" not in (cached, requested):
        before = tuple(number(armed, k) for k in EDGES)
        after = tuple(number(proposed, k) for k in EDGES)
        if old != new:
            result = "different"
        elif None not in before + after:
            sx, sy, bx, by, ex, ey, hp, vp = before
            if (sx <= ex < bx < old[1] and sy <= ey < by < old[2] and hp <= 1 and vp <= 1
                    and bx - ex == number(proposed, "width") and by - ey == number(proposed, "height")):
                result = "match" if before == after else "different"
    return f"cached_hz={cached} proposed_hz={requested} raster={result}"


def payload_summary(samples, proposed):
    """Rule out a fixed link at nominal refresh. Never certify that a mode fits."""
    unknown = "payload=unknown"
    # Only the four classic 8b/10b rates. Even ignoring blanking, audio,
    # guard bands, packets and any FEC, active pixels must fit this ceiling.
    readings = {tuple(number(row, key) for key in ("status", "lanes", "rate_10mbps"))
                for row in samples}
    if len(readings) != 1:
        return unknown
    status, lanes, rate = readings.pop()
    if status != 0 or lanes not in (1, 2, 4) or rate not in (162, 270, 540, 810):
        return unknown
    if (number(proposed, "protocol") != 3
            or any(number(proposed, key) != 0 for key in
                   ("color_format", "dsc_type", "doublescan", "yuv420_mode"))):
        return unknown
    width, height, ht, vt, clock, bpc = (number(proposed, key) for key in (
        "width", "height", "htotal", "vtotal", "pixel_khz", "bpc"))
    if (not all((width, height, ht, vt, clock)) or width > ht or height > vt
            or bpc not in (6, 8, 10, 12, 16)):
        return unknown
    ceiling = lanes * rate * 8
    rgb = Fraction(width * height * clock * 3, ht * vt * 1000)

    def bound(bits):
        return "exceeds" if bits * rgb > ceiling else "not_excluded"

    return (f"payload_ceiling_mbps={ceiling} active_rgb_mbps={float(rgb * bpc):.3f} "
            f"requested={bound(bpc)} rgb8={bound(8)}")


def boot_dp_summary(markers):
    """Join a single firmware root to its first commit, never by DRM name or list order."""
    events = [e for e in markers if e["source"] == "kernel"]
    begins = [i for i, e in enumerate(events) if e["detail"] == "modeset_begin"]
    if not begins:
        return []
    start = begins[0]
    end = begins[1] if len(begins) > 1 else len(events)
    first = events[start]["fields"]
    # The main UPDATE ends the commit. A delayed teardown can precede
    # the next modeset_begin, or there may be no second modeset at all.
    for i in range(start, end):
        if events[i]["detail"] == "update_commit" and events[i]["fields"].get("phase") == "main":
            end = i + 1
            break
    commit = events[start:end]
    unresolved = ["boot DP unresolved (missing or ambiguous first-core route)"]

    def rows(scope, name, **keys):
        return [e["fields"] for e in scope if e["detail"] == name
                and all(number(e["fields"], k) == v for k, v in keys.items())]

    def unique(matches):
        return matches[0] if len(matches) == 1 else {}

    # Link events have no GPU identifier. Restrict the join to one GPU/disp.
    gpu, sd = number(first, "gpu"), number(first, "sd")
    if (first.get("first_core") != "1" or None in (gpu, sd)
            or any(number(e["fields"], k) != v for e in events
                   for k, v in (("gpu", gpu), ("sd", sd)) if k in e["fields"])):
        return unresolved
    boot = unique(rows(commit, "boot_head", gpu=gpu, sd=sd))
    head, root = number(boot, "head"), number(boot, "connector")
    if (head is None or head >= 32 or not root or root.bit_count() != 1
            or number(boot, "rm_id") != root or number(boot, "vbios_dpys") != root
            or not unique(rows(events[:start], "firmware_head", head=head,
                               connector=root, display=root, dynamic=0))):
        return unresolved
    change = unique(rows(commit, "head_change", gpu=gpu, sd=sd, active=1,
                         connector=root, hw_mask=1 << head))
    api = number(change, "api_head")
    if api is None or api >= 32:
        return unresolved
    keys = dict(gpu=gpu, sd=sd, api_head=api)
    # The retained preflight reads ARMED before modeset_begin. Include
    # only the single successful live sample window on the firmware root.
    samples = [i for i, e in enumerate(events[:start]) if e["detail"] == "live_sample"
               and number(e["fields"], "connector") == root
               and all(number(e["fields"], k) == v for k, v in
                       (("publish", 0), ("complete", 1), ("ok", 1)))]
    armed_scope = events[samples[0]:end] if len(samples) == 1 else commit
    armed = unique(rows(armed_scope, "armed_raster", head=head, connector_id=root, display_id=root))
    proposed = {}
    if number(change, "new_connector") == root and number(change, "new_active") == 1:
        proposed = unique(rows(commit, "proposed_mode", **keys))
    reasons = [r["reason"] for r in rows(commit, "shutdown_reason", **keys) if r.get("reason")]
    mask = number(change, "new_hw_mask")
    remap = "unknown"
    if mask is not None:
        remap = "hw_remap" if mask and mask != 1 << head else "none"
    forced = bool(rows(events[:start], "shutdown_force_all", gpu=gpu, sd=sd))

    def field(row, key):
        return row.get(key, "unknown")

    # RM readbacks can be absent or fail, even when DPLib cached a guess.
    samples = rows(events[:start], "rm_link", connector=root)
    link = samples[-1] if samples else {}
    if number(link, "status") != 0:
        link = {}
    detach = unique(rows(commit, "detach_end", connector=root, head=head))

    def requests(scope, reason):
        times = []
        for e in scope:
            f = e["fields"]
            if (e["detail"] == "link_train_start" and number(f, "connector") == root
                    and f.get("reason") == reason and f.get("fake") == f.get("skip_hw") == "0"):
                times.append(str(e["mono_us"]))
        return ",".join(times) or "unknown"

    return [
        f"boot DP connector={root} api_head={api} first_core_us={events[start]['mono_us']} "
        f"requested_mask={first.get('requested_mask', 'unknown')} force_all_seen={int(forced)} "
        f"hw_mask={1 << head}->{change.get('new_hw_mask', 'unknown')} "
        f"logged={','.join(reasons) or 'unknown'} mask_implies={remap}",
        f"boot DP {raster_summary(armed, proposed)}",
        f"boot DP precommit_rm_lanes={field(link, 'lanes')} "
        f"rate_10mbps={field(link, 'rate_10mbps')} fec={field(link, 'fec')} "
        f"detach_path={field(detach, 'path')} guessed={field(detach, 'guessed')} "
        f"keep_link={field(detach, 'keep_link')}",
        f"boot DP {payload_summary(samples, proposed)}",
        f"boot DP hardware requests earlier_powerdown_us={requests(events[:start], 'powerdown')} "
        f"powerdown_us={requests(commit, 'powerdown')} "
        f"train_us={requests(commit, 'train')} later_powerdown_us={requests(events[end:], 'powerdown')} "
        f"later_assess_us={requests(events[end:], 'assess')} later_train_us={requests(events[end:], 'train')}",
    ]


def validation_summary(markers):
    """Summarize observed trials independently. No inference from silence or timing proximity."""
    candidates = {}
    requests = []
    incomplete = 0
    capped = set()
    for event in markers:
        kind = event["detail"]
        if event["source"] != "kernel" or kind not in ("sst_check", "kapi_result"):
            continue
        f = event["fields"]
        width, height, ht, vt, clock = (number(f, k) for k in (
            "width", "height", "htotal", "vtotal", "pixel_khz"))
        if ((width, height) != (2560, 1440) or not ht or not vt or not clock
                or ht < width or vt < height):
            incomplete += 1
            continue
        timing = f"{width}x{height}@{clock * 1000 / (ht * vt):.3f} {clock}kHz totals={ht}x{vt}"
        if kind == "sst_check":
            connector, sample, ok, lanes, rate = (number(f, k) for k in (
                "connector", "sample", "ok", "lanes", "rate_10mbps"))
            check = f.get("check")
            keys = ("bpc", "depth", "format", "dsc", "audio2", "audio8", "coding132", "fec", "enhanced", "mst")
            if (not connector or not sample or sample > 64 or ok not in (0, 1)
                    or check not in ("invalid_link", "watermark", "link_config", "slots", "dp2")
                    or lanes not in (0, 1, 2, 4) or rate is None or (ok and (not lanes or not rate))
                    or any(number(f, k) is None for k in keys)):
                incomplete += 1
                continue
            if sample == 64:
                capped.add(connector)
            details = " ".join(f"{k}={f[k]}" for k in keys)
            label = f"SST candidate connector={connector} {timing} {lanes}x{rate * 10}Mbps {check} {details}"
            counts = candidates.setdefault(label, [0, 0])
            counts[ok] += 1
        else:
            display, head, mask, commit, ioctl = (number(f, k) for k in (
                "display", "head", "requested_mask", "commit", "ioctl_ok"))
            if (not display or head is None or head >= 32 or not mask or not mask & (1 << head)
                    or commit not in (0, 1) or ioctl not in (0, 1)):
                incomplete += 1
                continue
            result = "ioctl_failed"
            if ioctl:
                status, disp_status, head_status = (number(f, k) for k in (
                    "status", "disp_status", "head_status"))
                if None in (status, disp_status, head_status):
                    incomplete += 1
                    continue
                # KmsSetMode returns the whole request's top-level result.
                result = "accepted" if status == 0 else "rejected"
                result += f" status={status} disp_status={disp_status} head_status={head_status}"
            phase = "commit" if commit else "validate"
            requests.append(f"KMS {phase} display={display} {timing} head={head} mask={mask} "
                            f"at_us={event['mono_us']} result={result}")

    lines = [f"{key} pass={passed} fail={failed}" for key, (failed, passed) in candidates.items()]
    lines.extend(f"SST sample limit reached connector={c}" for c in sorted(capped))
    if incomplete:
        lines.append(f"incomplete validation records={incomplete}")
    return lines + requests
