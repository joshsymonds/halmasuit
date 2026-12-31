//! User-mode shader authoring. No daemon configuration, seat fds or IPC.
mod controls;
mod panel;
mod render;
mod studio;
mod window;

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::wallpaper::{Phase, WallpaperConfig, config};
use render::Studio;

const USAGE: &str = "halmasuit backdrop new DIR
halmasuit backdrop validate DIR
halmasuit backdrop preview DIR [--size WIDTHxHEIGHT] [--heads N] [--ms MS]
halmasuit backdrop render DIR OUT.png [--size WIDTHxHEIGHT] [--heads N] [--ms MS]

Size is per monitor (default 1152x648). Arrange 1-4 monitors horizontally.
Replay spans 0-12500 ms. Render defaults to 2500 ms. Preview loops unless
opened paused with --ms. Drag to seek, Space to play/pause, arrows to step,
1-7 to jump to a cue, H for heads, S for size, R to reload, Esc to quit.";

const END: u16 = 12_500;
const CUES: [(u16, &str); 7] = [
    (0, Phase::Boot.name()),
    (
        1000,
        halmasuit_events::canonical_name(&halmasuit_introspect::Event::LuksPromptShown).unwrap(),
    ),
    (2000, Phase::Greeter.name()),
    (4000, Phase::Desktop.name()),
    (7000, Phase::Locked.name()),
    (8500, Phase::Desktop.name()),
    (10500, Phase::Shutdown.name()),
];

fn cues_at(ms: u16) -> &'static [(u16, &'static str)] {
    &CUES[..CUES.partition_point(|&(at, _)| at <= ms)]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    width: u16,
    height: u16,
    heads: u16,
}

impl Layout {
    fn new((width, height): (u16, u16), heads: u16) -> io::Result<Self> {
        if !(1..=4).contains(&heads) {
            return Err(io::Error::other("expected --heads 1 to 4"));
        }
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || u32::from(width) * u32::from(height) * u32::from(heads) > 33_554_432
        {
            return Err(io::Error::other(
                "expected --size WIDTHxHEIGHT (1-8192 per side, at most 32 Mi pixels total)",
            ));
        }
        Ok(Self {
            width,
            height,
            heads,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Help,
    New(PathBuf),
    Validate(PathBuf),
    Preview(PathBuf, Layout, Option<u16>),
    Render(PathBuf, PathBuf, Layout, u16),
}

fn parse(args: &[OsString]) -> io::Result<Command> {
    use Command::{Help, New, Preview, Render, Validate};
    let usage = || io::Error::other(USAGE);
    let (dir, out, flags) = match args {
        [] => return Ok(Help),
        [help] | [_, help] if help == "--help" || help == "-h" => return Ok(Help),
        [cmd, dir] if cmd == "new" => return Ok(New(dir.into())),
        [cmd, dir] if cmd == "validate" => return Ok(Validate(dir.into())),
        [cmd, dir, flags @ ..] if cmd == "preview" => (dir, None, flags),
        [cmd, dir, out, flags @ ..]
            if cmd == "render"
                && Path::new(out)
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("png")) =>
        {
            (dir, Some(out), flags)
        }
        _ => return Err(usage()),
    };
    let mut size = None;
    let mut heads = None;
    let mut ms = None;
    let (pairs, rest) = flags.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(usage());
    }
    for [key, val] in pairs {
        let value = val.to_str().ok_or_else(usage)?;
        match key.to_str() {
            Some("--size") if size.is_none() => {
                let (w, h) = value.split_once('x').ok_or_else(usage)?;
                size = Some((
                    w.parse().map_err(|_| usage())?,
                    h.parse().map_err(|_| usage())?,
                ));
            }
            Some("--heads") if heads.is_none() => heads = Some(value.parse().map_err(|_| usage())?),
            Some("--ms") if ms.is_none() => {
                ms = Some(
                    value
                        .parse::<u16>()
                        .ok()
                        .filter(|&v| v <= END)
                        .ok_or_else(|| io::Error::other("expected --ms 0 to 12500"))?,
                );
            }
            _ => return Err(usage()),
        }
    }
    let layout = Layout::new(size.unwrap_or((1152, 648)), heads.unwrap_or(1))?;
    Ok(out.map_or_else(
        || Preview(dir.into(), layout, ms),
        |out| Render(dir.into(), out.into(), layout, ms.unwrap_or(2500)),
    ))
}

const MANIFEST: &str = "wallpaper.json";
const SOURCE: &str = "main.glsl";

fn scaffold(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    if fs::read_dir(dir)?.next().transpose()?.is_some() {
        return Err(io::Error::other(format!("{} is not empty", dir.display())));
    }
    for (name, contents) in [
        (SOURCE, include_str!("template/main.glsl")),
        (MANIFEST, include_str!("template/wallpaper.json")),
        ("README.md", include_str!("template/README.md")),
    ] {
        fs::File::create_new(dir.join(name))?.write_all(contents.as_bytes())?;
    }
    println!("Created Tideline in {}", dir.display());
    Ok(())
}

fn manifest(dir: &Path) -> io::Result<std::collections::HashMap<String, config::UniformBinding>> {
    let WallpaperConfig::Shader { source, uniforms } = config::from_json_file(&dir.join(MANIFEST))?
    else {
        return Err(io::Error::other("wallpaper.json must have type \"shader\""));
    };
    if source != Path::new(SOURCE) {
        return Err(io::Error::other(
            "wallpaper.json source must be main.glsl relative to the manifest",
        ));
    }
    if uniforms
        .keys()
        .any(|name| name.is_empty() || name.contains('\0'))
    {
        return Err(io::Error::other(
            "invalid empty or NUL-containing uniform name",
        ));
    }
    Ok(uniforms)
}

pub fn run() -> io::Result<()> {
    if std::env::var_os("HALMASUIT_BOOTSTRAPPED").is_some()
        || std::env::var_os("HALMASUIT_SEAT_FDS").is_some()
    {
        return Err(io::Error::other(
            "run backdrop outside the compositor as your desktop user",
        ));
    }
    crate::audit_renderer()?;
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "studio")
    {
        return studio::run();
    }
    // Smithay sends shader compiler diagnostics through tracing.
    tracing_subscriber::fmt()
        .without_time()
        .with_writer(io::stderr)
        .with_max_level(tracing::Level::ERROR)
        .init();
    match parse(&std::env::args_os().skip(2).collect::<Vec<_>>())? {
        Command::Help => println!("{USAGE}"),
        Command::New(dir) => scaffold(&dir)?,
        Command::Preview(dir, layout, ms) => window::run(&dir, layout, ms)?,
        Command::Validate(dir) => {
            let mut studio = Studio::new()?;
            studio.load(&dir)?;
            println!("Validated {} with GLES", dir.display());
        }
        Command::Render(dir, out, layout, ms) => {
            let mut studio = Studio::new()?;
            let mut shader = studio.load(&dir)?;
            let frame = studio.draw(&mut shader, layout, ms)?;
            frame.image.save(&out).map_err(io::Error::other)?;
            eprintln!("{}", frame.timing);
            println!("Rendered {} at {ms} ms", out.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn command(s: &str) -> io::Result<Command> {
        parse(&s.split_whitespace().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn commands_accept_custom_per_head_resolution_and_exact_end() {
        assert_eq!(
            command("render p a.png --size 1152x648 --heads 1 --ms 2500").unwrap(),
            Command::Render(
                "p".into(),
                "a.png".into(),
                Layout::new((1152, 648), 1).unwrap(),
                2500
            )
        );
        assert_eq!(
            command("preview p --ms 12500 --heads 3 --size 480x800").unwrap(),
            Command::Preview("p".into(), Layout::new((480, 800), 3).unwrap(), Some(END))
        );
    }

    #[test]
    fn reject_out_of_range_or_ambiguous_options() {
        for invalid in [
            "--size 0x10",
            "--size 8192x8192",
            "--size 65536x1",
            "--heads 0",
            "--heads 5",
            "--ms 12501",
            "--ms 1 --ms 2",
            "--bad 3",
            "--size",
        ] {
            assert!(
                command(&format!("render dir out.png {invalid}")).is_err(),
                "{invalid}"
            );
        }
        assert!(command("render p main.glsl").is_err());
    }

    #[test]
    fn seek_is_inclusive_and_second_desktop_replaces_first() {
        for (i, (at, name)) in [
            (0, "halmasuit.visual.boot"),
            (1000, "halmasuit.luks.prompt"),
            (2000, "halmasuit.visual.greeter"),
            (4000, "halmasuit.visual.desktop"),
            (7000, "halmasuit.visual.locked"),
            (8500, "halmasuit.visual.desktop"),
            (10500, "halmasuit.visual.shutdown"),
        ]
        .into_iter()
        .enumerate()
        {
            assert_eq!(cues_at(at).last(), Some(&(at, name)));
            if at > 0 {
                assert_eq!(cues_at(at - 1).len(), i);
            }
        }
        assert_eq!(cues_at(END), CUES);
    }

    #[test]
    fn scaffold_uses_runtime_config_and_never_overwrites() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("nested/backdrop");
        scaffold(&dir).unwrap();
        let uniforms = manifest(&dir).unwrap();
        let config::UniformBinding::EventTrack { targets, .. } = &uniforms["uLight"] else {
            panic!("missing track")
        };
        for (_, cue) in CUES {
            assert!(targets.contains_key(cue));
        }
        assert!(dir.join("README.md").is_file());
        fs::write(dir.join(SOURCE), "edited").unwrap();
        assert!(scaffold(&dir).is_err());
        assert_eq!(fs::read_to_string(dir.join(SOURCE)).unwrap(), "edited");
    }

    #[test]
    fn only_accept_a_local_shader_manifest() {
        let dir = tempfile::tempdir().unwrap();
        for json in [
            r#"{"type":"image","source":"main.glsl"}"#,
            r#"{"type":"shader","source":"../main.glsl"}"#,
            r#"{"type":"shader","source":"/main.glsl"}"#,
            r#"{"type":"shader","source":"main.glsl","uniforms":{"x":{"kind":"event_track"}}}"#,
            r#"{"type":"shader","source":"main.glsl","uniforms":{"x\u0000":{"kind":"auto_time"}}}"#,
        ] {
            fs::write(dir.path().join(MANIFEST), json).unwrap();
            assert!(manifest(dir.path()).is_err(), "{json}");
        }
    }
}
