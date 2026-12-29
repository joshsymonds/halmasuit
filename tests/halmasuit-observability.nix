# Keep the greeter idle for the chord before launching the D-Bus window.
import ./lib/observability.nix {
  name = "halmasuit-observability";
  cases = [ "diagnostic-overlay" "compositor1-dbus" ];
}
