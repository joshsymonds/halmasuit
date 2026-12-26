//! The initrd renderer needs live device, bus and socket mounts after
//! switch-root. Anchor these on a separate root before dropping privilege.
//!
//! The renderer never receives a handle to the host root filesystem.

use nix::mount::{MsFlags, mount};
use nix::sched::{CloneFlags, unshare};
use std::{fs, io, path::Path};

pub fn prepare() -> io::Result<()> {
    if !Path::new("/etc/initrd-release").try_exists()? {
        return Ok(());
    }
    unshare(CloneFlags::CLONE_NEWNS)?;
    let none = None::<&str>;
    mount(none, "/", none, MsFlags::MS_REC | MsFlags::MS_PRIVATE, none)?;
    let root = Path::new("/halmasuit-runtime");
    fs::create_dir_all(root)?;
    mount(
        Some("tmpfs"),
        root,
        Some("tmpfs"),
        MsFlags::MS_NOSUID | MsFlags::MS_NODEV,
        Some("mode=0755"),
    )?;
    for name in [
        "dev", "sys", "proc", "run", "etc", "nix", "bin", "usr", "lib", "lib64",
    ] {
        let source = Path::new("/").join(name);
        let dest = root.join(name);
        if source.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(source)?, dest)?;
        } else if source.is_dir() {
            fs::create_dir(&dest)?;
            mount(
                Some(source.as_path()),
                dest.as_path(),
                none,
                MsFlags::MS_BIND | MsFlags::MS_REC,
                none,
            )?;
        }
    }
    fs::create_dir(root.join("var"))?;
    std::os::unix::fs::symlink("/run", root.join("var/run"))?;
    fs::create_dir(root.join("tmp"))?;
    fs::set_permissions(
        root.join("tmp"),
        std::os::unix::fs::PermissionsExt::from_mode(0o1777),
    )?;
    std::env::set_current_dir(root)?;
    nix::unistd::chroot(".")?;
    std::env::set_current_dir("/")
}
