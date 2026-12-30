# Keep only surface lifecycle, output timing and focus. Never record wl_keyboard.key
# (including the test password), clipboard contents or the full trace.
pkgs: name: cmd: pkgs.writeShellScriptBin name ''
  export WAYLAND_DEBUG=client
  exec ${cmd} "$@" 2> >(${pkgs.gawk}/bin/awk '
    match($0, /hosted wallpaper hidden=(true|false) output=Virtual-[0-9]+/) {
      print substr($0, RSTART, RLENGTH)
      fflush()
    }
    match($0, /wl_pointer[@#][0-9]+\.motion\(/) {
      print substr($0, RSTART)
      fflush()
    }
    match($0, /wp_presentation_feedback[@#][0-9]+\.presented\([0-9, ]+\)/) {
      print substr($0, RSTART, RLENGTH)
      fflush()
    }
    match($0, /(halmasuit_refresh_v1|ext_session_lock(_manager|_surface)?_v1|xdg_(wm_base|surface|toplevel)|wl_subcompositor|wl_subsurface|wl_output|wl_surface|wl_keyboard|wl_pointer)[@#][0-9]+\.(status|prefer_vrr|scanout_card|get_xdg_surface|get_toplevel|get_subsurface|set_position|set_desync|name|lock|get_lock_surface|configure|ack_configure|attach|commit|locked|finished|unlock_and_destroy|set_cursor|enter|leave)\(/) {
      msg = substr($0, RSTART)
      gsub(/@/, "#", msg)
      print msg
      fflush()
    }
  ' > "$XDG_RUNTIME_DIR/${name}.wire")
''
