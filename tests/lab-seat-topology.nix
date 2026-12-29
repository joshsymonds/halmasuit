# Same test and provider as the peripheral arm. Remove its synthetic seat
# and PAM override, then check both real seatless sessions.
{ base }:
base.extend {
  modules = [
    {
      playback.seatless = true;
    }
  ];
}
