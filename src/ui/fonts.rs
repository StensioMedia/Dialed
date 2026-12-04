//! System fonts for the settings window: the bundled egui fonts are left out
//! of the exe, so the Windows ones are read from `%WINDIR%\Fonts` at start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use eframe::egui;

/// Files to load, in priority order, per egui font family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontPlan {
    pub proportional: Vec<PathBuf>,
    pub monospace: Vec<PathBuf>,
    /// Titles: seguisb (semibold) first, then the same fonts as `proportional`.
    pub semibold: Vec<PathBuf>,
}

/// Picks the font files for a fonts folder. `exists` says whether a file is there.
/// Proportional: segoeui (else arial), then seguisym for symbols.
/// Monospace: consola, then the proportional text font. `None` if no text font exists.
pub fn plan_fonts(dir: &Path, exists: impl Fn(&Path) -> bool) -> Option<FontPlan> {
    let pick = |name: &str| {
        let p = dir.join(name);
        exists(&p).then_some(p)
    };
    let text = pick("segoeui.ttf").or_else(|| pick("arial.ttf"));
    let symbols = pick("seguisym.ttf");
    let mut proportional: Vec<PathBuf> = text.iter().cloned().collect();
    proportional.extend(symbols);
    if proportional.is_empty() {
        return None;
    }
    let mut monospace: Vec<PathBuf> = pick("consola.ttf").into_iter().collect();
    monospace.extend(proportional.iter().cloned());
    let mut semibold: Vec<PathBuf> = pick("seguisb.ttf").into_iter().collect();
    semibold.extend(proportional.iter().cloned());
    Some(FontPlan { proportional, monospace, semibold })
}

fn fonts_dir() -> PathBuf {
    let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    win.join("Fonts")
}

/// Reads the system fonts and installs them in `ctx`.
pub fn install(ctx: &egui::Context) -> Result<(), String> {
    let dir = fonts_dir();
    let plan = plan_fonts(&dir, |p| p.is_file())
        .ok_or_else(|| format!("no usable system font found in {}", dir.display()))?;
    let mut data = BTreeMap::new();
    let mut load = |paths: &[PathBuf]| -> Vec<String> {
        let mut names = Vec::new();
        for p in paths {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if !data.contains_key(&name) {
                match std::fs::read(p) {
                    Ok(bytes) => {
                        data.insert(name.clone(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
                    }
                    Err(e) => {
                        log::warn!("reading {} failed: {e}", p.display());
                        continue;
                    }
                }
            }
            names.push(name);
        }
        names
    };
    let proportional = load(&plan.proportional);
    let monospace = load(&plan.monospace);
    let semibold = load(&plan.semibold);
    if proportional.is_empty() {
        return Err(format!("could not read any system font in {}", dir.display()));
    }
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.extend(data);
    fonts.families.insert(egui::FontFamily::Proportional, proportional.clone());
    fonts.families.insert(
        super::theme::semibold(),
        if semibold.is_empty() { proportional.clone() } else { semibold },
    );
    fonts.families.insert(
        egui::FontFamily::Monospace,
        if monospace.is_empty() { proportional } else { monospace },
    );
    ctx.set_fonts(fonts);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has<'a>(names: &'a [&'a str]) -> impl Fn(&Path) -> bool + 'a {
        move |p| names.iter().any(|n| p.file_name().is_some_and(|f| f == *n))
    }
    fn names(v: &[PathBuf]) -> Vec<String> {
        v.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn all_present() {
        let p = plan_fonts(Path::new("F"), has(&["segoeui.ttf", "seguisym.ttf", "consola.ttf", "arial.ttf"])).unwrap();
        assert_eq!(names(&p.proportional), ["segoeui.ttf", "seguisym.ttf"]);
        assert_eq!(names(&p.monospace), ["consola.ttf", "segoeui.ttf", "seguisym.ttf"]);
    }

    #[test]
    fn semibold_first_then_regular_and_falls_back() {
        let p = plan_fonts(Path::new("F"), has(&["segoeui.ttf", "seguisb.ttf"])).unwrap();
        assert_eq!(names(&p.semibold), ["seguisb.ttf", "segoeui.ttf"]);
        let p = plan_fonts(Path::new("F"), has(&["segoeui.ttf"])).unwrap();
        assert_eq!(names(&p.semibold), ["segoeui.ttf"]);
    }

    #[test]
    fn segoeui_missing_falls_back_to_arial() {
        let p = plan_fonts(Path::new("F"), has(&["arial.ttf", "seguisym.ttf"])).unwrap();
        assert_eq!(names(&p.proportional), ["arial.ttf", "seguisym.ttf"]);
        assert_eq!(names(&p.monospace), ["arial.ttf", "seguisym.ttf"]);
    }

    #[test]
    fn nothing_gives_none() {
        assert!(plan_fonts(Path::new("F"), has(&[])).is_none());
        assert!(plan_fonts(Path::new("F"), has(&["consola.ttf"])).is_none());
    }
}
