# Studio lifecycle review

Open [index.html](index.html) directly in Chromium from this checkout. Keep
the sibling [Studio artwork](../artwork/) directory alongside this one.
No server, package install or connection to Halmasuit is needed.

## Walkthrough

1. **Simulator** opens on Main at 8.500 s. Choose **Simulate failure**.
   The same prompt shows a retry. The action creates Fork 1 at the playhead
   and leaves Main intact. Use the actions beside the preview. The dots and
   arrow in the simulated prompt are artwork and accept no input.
2. **Sign in**, **Lock**, then **Unlock**. Check the Files and Notes windows
   and the desktop number before, under and after the lock. **Hide chrome**
   removes all overlays across states. In a narrow window use **Actions**
   if the inspector is tucked away. **F** enlarges the preview.
3. **Timeline** collapses in either view. Drag the ruler, click a retry or
   event, or type seconds or `mm:ss.mmm` in the gold clock. Hatching marks
   incoming turns. Pick Main to replay the original future. Try 9.550 s,
   14.600 s and 17.600 s for sign-in, lock and the failed unlock.
4. **+ New** starts a recording at Boot. Actions record at the playhead and
   advance by the turn plus a one-second hold. To change an event, select it
   in the log, enter whole milliseconds and press **Retime**. Use Undo or
   Redo to review edits. **Save** replaces one local browser snapshot of
   all paths and visual settings. **Reopen** restores it in the same browser
   profile at the same URL, where local storage is enabled.
5. **Lifecycle** shows the visual states. Choose a state to change its
   backdrop or an arrow to change timing. Try **Resume** → **Linear ramp**.
   Entry and resume share the Desktop event. The inspector flags a mismatch
   without changing the other transition. Visual settings apply across paths.
   In small windows close the floating editor with **Close** or Escape.
6. Choose **Shutdown** to edit its backdrop. The **Shut down** and
   **Power off** arrows each start with the native 1800 ms turn. In
   **Simulator** on Main with Hexrain, compare 24.799 s and 24.800 s.
   The shutdown still and wordmark give way to black through 25.500 s.
   Seek back to 17 s and shut down from Locked to try the other route.

## Scope and checks

The ten 1280 × 720 WebP images are staged native Hexrain stills from
Vermissian. Scrubbing selects representative stills, including mid-turn
frames. Milliseconds refer to this mock recording. The browser does no
shader rendering, authentication, export, cost measurement or native draft
I/O. The pre-fork test compares simulated frame state at every earlier
millisecond. Native frame comparisons belong to the implementation milestone.

Run these from the repository root with local Node and Chromium. Both
browser runs use disposable private profiles and a DevTools pipe. The
second command writes review PNGs to a new private temporary directory
and prints its path. They are separate from the DOM tests.

```sh
node --test design/studio/lifecycle/*.test.mjs
node design/studio/lifecycle/review.mjs
```
