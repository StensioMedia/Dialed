//! Desktop-only persistence and recovery of saved settings.
pub use dialed_config::{Config, OverlayPosition, RgbConfig, WINDOW_RANGE};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Reads the config. Never fails: a missing file gives defaults, a broken file is
/// renamed to `config.toml.bad` and gives defaults.
pub fn load(path: &Path) -> Config {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Config::default(),
        Err(e) => {
            log::warn!("cannot read {}: {e}", path.display());
            return Config::default();
        }
    };
    match Config::parse(&text) {
        Ok(cfg) => cfg,
        Err(e) => {
            log::warn!("broken config {}: {e}", path.display());
            let mut bad = path.as_os_str().to_owned();
            bad.push(".bad");
            let bad = PathBuf::from(bad);
            // rename overwrites an old .bad on Windows only if removed first
            let _ = std::fs::remove_file(&bad);
            if let Err(e) = std::fs::rename(path, &bad) {
                log::warn!("cannot move broken config aside: {e}");
            }
            Config::default()
        }
    }
}

/// Writes the config via a temp file and rename.
fn save(config: &Config, path: &Path) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text =
        toml::to_string(config).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    // Unique per write, so two writers (tray and settings window, or two threads)
    // never share a temp file.
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Load-modify-save: reads the file as it is now (defaults if missing), applies `f`,
/// sanitizes and writes it back, so fields another process saved are kept.
/// If the file exists but cannot be read or parsed, nothing is written and an
/// error is returned, so a transient failure never replaces the settings with defaults.
pub fn update(path: &Path, f: impl FnOnce(&mut Config)) -> io::Result<Config> {
    // Both the tray and the settings window can save. Hold the same lock from
    // the initial read through the atomic replacement; keep its path stable.
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_name)?;
    lock.lock()?;
    let mut cfg = match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str::<Config>(&text).map_err(|e| {
            log::warn!("not updating broken config {}: {e}", path.display());
            io::Error::new(io::ErrorKind::InvalidData, e)
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Config::default(),
        Err(e) => {
            log::warn!("not updating unreadable config {}: {e}", path.display());
            return Err(e);
        }
    };
    f(&mut cfg);
    cfg.sanitize();
    save(&cfg, path)?;
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dialed_config::{DEFAULT_WINDOW_MS, Mode};

    /// Process-specific test directory; removed on drop.
    struct TestDir(PathBuf);
    impl TestDir {
        fn new(name: &str) -> Self {
            let d =
                std::env::temp_dir().join(format!("dialed-config-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            TestDir(d)
        }
        fn file(&self) -> PathBuf {
            self.0.join("config.toml")
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(
            c.enabled_modes,
            vec![Mode::Scroll, Mode::Volume, Mode::Zoom]
        );
        assert_eq!(c.last_mode, Mode::Scroll);
        assert_eq!(c.scroll_speed, 1);
        assert_eq!(c.window_ms, DEFAULT_WINDOW_MS);
        assert!(!c.reverse);
        assert_eq!(c.overlay_position, OverlayPosition::BottomRight);
        assert_eq!(c.rgb, None);
    }

    #[test]
    fn concurrent_updates_keep_both_fields() {
        let dir = TestDir::new("two-updates");
        let path = dir.file();
        let (entered, wait) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                update(&path, |c| {
                    entered.send(()).unwrap();
                    std::thread::sleep(std::time::Duration::from_millis(40));
                    c.scroll_speed = 3;
                })
                .unwrap()
            });
            wait.recv().unwrap();
            update(&path, |c| c.reverse = true).unwrap();
        });
        let config = load(&path);
        assert!(config.reverse);
        assert_eq!(config.scroll_speed, 3);
    }

    #[test]
    fn roundtrip() {
        let d = TestDir::new("roundtrip");
        let c = Config {
            enabled_modes: vec![Mode::Zoom, Mode::Frame],
            last_mode: Mode::Frame,
            scroll_speed: 4,
            window_ms: 500,
            reverse: true,
            overlay_position: OverlayPosition::Cursor,
            rgb: Some(RgbConfig {
                color: [1, 2, 3],
                brightness: 4,
                on: true,
            }),
        };
        // nested dir is created by save
        let p = d.0.join("sub").join("config.toml");
        save(&c, &p).unwrap();
        assert_eq!(load(&p), c);
    }

    #[test]
    fn missing_file_gives_default() {
        let d = TestDir::new("missing");
        assert_eq!(load(&d.file()), Config::default());
    }

    #[test]
    fn broken_file_gives_default_and_bad() {
        let d = TestDir::new("broken");
        let bad = d.0.join("config.toml.bad");
        std::fs::write(&bad, "old").unwrap();
        std::fs::write(d.file(), "this is = = not toml [").unwrap();
        assert_eq!(load(&d.file()), Config::default());
        assert!(bad.exists());
        assert!(!d.file().exists());
        assert!(std::fs::read_to_string(&bad).unwrap().contains("not toml"));
    }

    #[test]
    fn update_keeps_fields_written_by_others() {
        let d = TestDir::new("update");
        let other = Config {
            reverse: true,
            scroll_speed: 4,
            ..Config::default()
        };
        save(&other, &d.file()).unwrap();
        let got = update(&d.file(), |c| c.last_mode = Mode::Volume).unwrap();
        assert_eq!(
            got,
            Config {
                last_mode: Mode::Volume,
                ..other
            }
        );
        assert_eq!(load(&d.file()), got);
    }

    #[test]
    fn update_tolerates_missing_file() {
        let d = TestDir::new("update-missing");
        let p = d.0.join("sub").join("config.toml");
        let got = update(&p, |c| c.last_mode = Mode::Zoom).unwrap();
        assert_eq!(
            got,
            Config {
                last_mode: Mode::Zoom,
                ..Config::default()
            }
        );
        assert_eq!(load(&p), got);
    }

    #[test]
    fn update_refuses_garbled_file() {
        let d = TestDir::new("update-garbled");
        std::fs::write(d.file(), "this is = = not toml [").unwrap();
        assert!(update(&d.file(), |c| c.reverse = true).is_err());
        assert_eq!(
            std::fs::read_to_string(d.file()).unwrap(),
            "this is = = not toml ["
        );
    }

    #[test]
    fn update_refuses_unreadable_file() {
        let d = TestDir::new("update-unreadable");
        // A directory where the file should be: read fails with something but NotFound.
        std::fs::create_dir_all(d.file()).unwrap();
        assert!(update(&d.file(), |c| c.reverse = true).is_err());
        assert!(d.file().is_dir());
    }

    #[test]
    fn parallel_writers_never_break_the_file() {
        let d = TestDir::new("parallel");
        let p = d.file();
        save(&Config::default(), &p).unwrap();
        let writers: Vec<_> = (0..2u8)
            .map(|n| {
                let p = p.clone();
                std::thread::spawn(move || {
                    let mut ok = 0;
                    for i in 0..300u32 {
                        let c = Config {
                            scroll_speed: 1 + n + (i % 3) as u8,
                            ..Config::default()
                        };
                        // On Windows a rename can lose to a concurrent open; that is
                        // an Err, never a broken file.
                        if save(&c, &p).is_ok() {
                            ok += 1;
                        }
                    }
                    ok
                })
            })
            .collect();
        let reader = {
            let p = p.clone();
            std::thread::spawn(move || {
                for _ in 0..300 {
                    let text = std::fs::read_to_string(&p).unwrap_or_default();
                    assert!(
                        text.is_empty() || toml::from_str::<Config>(&text).is_ok(),
                        "{text}"
                    );
                }
            })
        };
        let ok: u32 = writers.into_iter().map(|w| w.join().unwrap()).sum();
        reader.join().unwrap();
        assert!(ok > 0);
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(toml::from_str::<Config>(&text).is_ok(), "{text}");
        let leftovers = std::fs::read_dir(&d.0)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
    }

    #[test]
    fn partial_file() {
        let d = TestDir::new("partial");
        std::fs::write(d.file(), "reverse = true\n").unwrap();
        let c = load(&d.file());
        assert_eq!(
            c,
            Config {
                reverse: true,
                ..Config::default()
            }
        );
    }

    #[test]
    fn sanitize_clamps_and_fixes() {
        let mut c = Config {
            scroll_speed: 9,
            window_ms: 5,
            ..Config::default()
        };
        c.sanitize();
        assert_eq!((c.scroll_speed, c.window_ms), (5, 50));
        c.scroll_speed = 0;
        c.window_ms = 99_999;
        c.sanitize();
        assert_eq!((c.scroll_speed, c.window_ms), (1, 2000));

        c.enabled_modes = vec![Mode::Zoom, Mode::Volume, Mode::Zoom, Mode::Volume];
        c.last_mode = Mode::Zoom;
        c.sanitize();
        assert_eq!(c.enabled_modes, vec![Mode::Zoom, Mode::Volume]);

        c.enabled_modes = vec![];
        c.sanitize();
        assert_eq!(c.enabled_modes, Config::default().enabled_modes);

        c.enabled_modes = vec![Mode::Volume, Mode::Frame];
        c.last_mode = Mode::Scroll;
        c.sanitize();
        assert_eq!(c.last_mode, Mode::Volume);

        c.rgb = Some(RgbConfig {
            color: [0; 3],
            brightness: 200,
            on: false,
        });
        c.sanitize();
        assert_eq!(c.rgb.unwrap().brightness, 5);
    }

    #[test]
    fn load_sanitizes() {
        let d = TestDir::new("loadsan");
        std::fs::write(d.file(), "scroll_speed = 50\nenabled_modes = []\n").unwrap();
        let c = load(&d.file());
        assert_eq!(c.scroll_speed, 5);
        assert_eq!(c.enabled_modes, Config::default().enabled_modes);
    }

    #[test]
    fn mode_settings_maps_fields() {
        let c = Config {
            enabled_modes: vec![Mode::Volume, Mode::HScroll],
            scroll_speed: 3,
            reverse: true,
            ..Config::default()
        };
        let m = c.mode_settings();
        assert_eq!(m.enabled, vec![Mode::Volume, Mode::HScroll]);
        assert_eq!(m.scroll_speed, 3);
        assert!(m.reverse);
    }

    #[test]
    fn file_format_sample() {
        let text = toml::to_string(&Config::default()).unwrap();
        println!("{text}");
        assert!(
            text.contains(r#"enabled_modes = ["scroll", "volume", "zoom"]"#),
            "{text}"
        );
        assert!(
            text.contains(r#"overlay_position = "bottom-right""#),
            "{text}"
        );
    }
}
