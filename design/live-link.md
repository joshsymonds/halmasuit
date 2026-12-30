# Gnomon matched lab only, NVIDIA 615.78.08

Include `"dp/nvdp-live-link.h"` from `src/nvidia-modeset/src/nvkms-modeset.c`.
The header lives beside the DP implementation and declares both C symbols.

```c
NvBool nvDPPreflightLiveLink(NVDPLibConnectorPtr connector,
                             const NVDPLibModesetStateRec *state);
NvBool nvDPTakeOverLiveLink(NVDPLibConnectorPtr connector,
                            const NVDPLibModesetStateRec *state);
```

Pass `pConnectorEvo->pDpLibConnector` and
`pProposedDisp->head[0].pDpLibModesetState` from the same validated
commit to both calls. Keep the NVKMS lock, route and both objects stable.
Call once on the real first commit after all ordinary checks including
post-IMP, before shutdown, stream teardown or any channel submission.
The caller must verify the retained SOR and head 0, unchanged timing
including sync and vertical blanks, console registration, fetch budget,
window ownership and no other affected outputs. Restrict to matched
Gnomon with fbdev disabled. A false preflight takes the stock path.

Keep the head attached and omit the ordinary DP detach/attach pair for
this connector only on the retained path. After verified completion of
both core and window updates, call takeover once. It rechecks the link
and publishes native group ownership only on success. A false result
after submission requires caller recovery with references held until
safe displacement. Never treat timeout or synthetic completion as success.
No cancellation call is needed on abandonment. Never reuse a preflight.

The transport target is connector mask 8192, direct SST, 2560×1440 RGB10
at 241.5 MHz, totals 2720×1481, no DSC or audio, four enhanced 2.7 Gbit/s
lanes, 8b/10b and no FEC. Publish this measured configuration as the highest verified speed for
the retained attachment. Leaving the guessed flag set caused a compound
query for DP-2 to reset DP-3 34 ms after the first frame. In the absence
of a link event, detach restores ordinary assessment. Hotplug and fault
handling remain with the driver.

## What the patch checks

Apply [the transport patch](../tests/lib/nvidia-live-link.patch) after
the matched series including [link evidence](nvidia-link-evidence.md).
It adds no caller or deployment switch. The recorded physical port is
0, SOR 1, display owner 0. The stock proposal remaps hardware head 0 to
3. An unchanged proposal with that remap will be refused.

* Both calls require a single plugged native DP sink, completed discovery,
  an attached empty firmware group, an empty native group and no pending
  transition, protection, tunneling, repeater or intervening HPD pulse.
  The DP2 implementation checks sink and source support for the exact link.
* The proposed horizontal blank endpoints must be 2671 and 111. NVKMS
  zero-allocates the modeset state, so disabled DSC can leave the unused
  mode enum at zero. The only permitted MSA override repeats vertical
  total 1481, as for Adaptive Sync. The transfer never writes MSA.
* Each check brackets complete native AUX reads with two RM transmitter
  queries. Require setup `0a 84 00`, spread/coding `10 01`, D0 and
  `77 77 01` at 0x202–204. The final byte must show alignment alone.
  Preserve downstream and link change bits for the next normal IRQ parse
  and clear pending bits on unplug. The passive probe still stops at 0x203.
  Each accepted sample requires a fresh successful, positive DP IMP reply
  built from the validated state. The `live_sample` log covers this check
  only. Use the API return value for the decision.
* Preflight reserves one membership node outside the groups. A second
  preflight disarms the attempt. Takeover consumes it and checks the same
  state, SOR protocol, sink and group. Publication moves the node, transfers
  attachment, sets the head pointer and current link, fills the display
  list and clears firmware ownership. Head mask 1 stays set. No allocation
  or hardware calls occur during publication. An unused node belongs to
  the connector and is reclaimed at destruction.

## Offline evidence and limits

The patch applied with zero fuzz to the matched base. The NVKMS object
built and a C translation unit linked against both C++ definitions.
The existing userspace replay, with this patch appended in a disposable
copy, matched pristine stdout. A separate temporary harness exercised
the new functions with simulated discovery, RM and AUX, NVIDIA lists,
head attachment code and NVKMS display lookup. One transfer succeeded.
31 preflight and 32 takeover refusals preserved firmware ownership,
including an allocation failure before submission and a protocol change
between checks. The harness also checked that repeated calls fail.

These checks cannot establish RM/GSP acceptance, continuous video,
delivery of a racing IRQ or safe recovery after a channel submission.
They do not test hardware, change the ordinary 120 Hz path or establish
a new maximum link rate.
