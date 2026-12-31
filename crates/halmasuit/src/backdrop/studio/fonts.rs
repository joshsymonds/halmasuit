//! Creator fonts are runtime data. File-oriented commands never need a desktop.
use egui::{FontData, FontDefinitions, FontFamily};
use std::{fs, io, path::PathBuf, process::Command};

fn read(key: &str, family: &str) -> io::Result<FontData> {
    let path = if let Some(path) = std::env::var_os(key) {
        PathBuf::from(path)
    } else {
        let out = Command::new("fc-match")
            .args(["-f", "%{file}", family])
            .output()
            .map_err(|e| io::Error::other(format!("set {key} or install fontconfig: {e}")))?;
        PathBuf::from(String::from_utf8(out.stdout).map_err(io::Error::other)?)
    };
    let bytes = fs::read(&path)
        .map_err(|e| io::Error::other(format!("set {key} to a readable font: {e}")))?;
    Ok(FontData::from_owned(bytes))
}

pub fn load() -> io::Result<FontDefinitions> {
    let mut fonts = FontDefinitions::empty();
    fonts.font_data.insert(
        "Studio".into(),
        read("HALMASUIT_STUDIO_FONT", "Inter")?.into(),
    );
    fonts.font_data.insert(
        "Code".into(),
        read("HALMASUIT_STUDIO_MONO", "monospace")?.into(),
    );
    fonts.families.insert(
        FontFamily::Proportional,
        vec!["Studio".into(), "Code".into()],
    );
    fonts
        .families
        .insert(FontFamily::Monospace, vec!["Code".into(), "Studio".into()]);
    Ok(fonts)
}
