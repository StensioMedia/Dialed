//! Shows Dialed in Windows "Installerade appar" (per-user Uninstall key) and
//! removes everything Dialed created (`dialed uninstall`).

use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, HWND_MESSAGE, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION,
    MB_OK, MB_YESNO, MESSAGEBOX_STYLE, MessageBoxW, PostMessageW,
};
use windows::core::HSTRING;

use crate::{autostart, instance};

/// The only folder name `dialed uninstall` ever removes under %APPDATA%.
const DATA_DIR_NAME: &str = "Dialed";
/// How long a running tray gets to quit before the removal goes on anyway.
const QUIT_WAIT: Duration = Duration::from_secs(5);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) const CONFIRM_TEXT: &str = "Ta bort Dialed från datorn?\n\nAutostart, inställningar och loggar tas bort. Tangentbordets ljus ligger kvar.";

/// The Uninstall key Windows lists under "Installerade appar".
pub const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Dialed";

/// One value of the Uninstall key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegValue {
    Str(String),
    Dword(u32),
}

/// The values of the Uninstall key for this exe (pure, so it can be tested).
pub fn uninstall_values(exe: &Path, size_bytes: u64, version: &str) -> Vec<(&'static str, RegValue)> {
    let exe_s = exe.display().to_string();
    let folder = exe.parent().map(|p| p.display().to_string()).unwrap_or_default();
    let s = |v: &str| RegValue::Str(v.to_string());
    vec![
        ("DisplayName", s("Dialed")),
        ("DisplayVersion", s(version)),
        ("Publisher", s("Anders Stensiö")),
        ("DisplayIcon", RegValue::Str(format!("\"{exe_s}\",0"))),
        ("InstallLocation", RegValue::Str(folder)),
        ("UninstallString", RegValue::Str(format!("\"{exe_s}\" uninstall"))),
        ("QuietUninstallString", RegValue::Str(format!("\"{exe_s}\" uninstall --yes"))),
        ("NoModify", RegValue::Dword(1)),
        ("NoRepair", RegValue::Dword(1)),
        ("EstimatedSize", RegValue::Dword(u32::try_from(size_bytes.div_ceil(1024)).unwrap_or(u32::MAX))),
    ]
}

/// Writes the values under `subkey` in HKCU.
pub fn register_at(subkey: &str, exe: &Path, size_bytes: u64, version: &str) -> io::Result<()> {
    for (name, value) in uninstall_values(exe, size_bytes, version) {
        match value {
            RegValue::Str(v) => autostart::write_value(subkey, name, &v)?,
            RegValue::Dword(v) => autostart::write_dword(subkey, name, v)?,
        }
    }
    Ok(())
}

/// Registers the running exe in "Installerade appar". Release builds only, like
/// the autostart refresh: a debug exe must not become the registered one.
pub fn register() {
    if !cfg!(not(debug_assertions)) {
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            log::warn!("cannot find the exe path, not registering: {e}");
            return;
        }
    };
    let size = std::fs::metadata(&exe).map(|m| m.len()).unwrap_or(0);
    if let Err(e) = register_at(UNINSTALL_KEY, &exe, size, env!("CARGO_PKG_VERSION")) {
        log::warn!("registering in installed apps failed: {e}");
    }
}

// ------------------------------------------------------------ uninstall

/// What `dialed uninstall` does, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    StopTray,
    RunValue,
    UninstallKey,
    DataDir,
    /// The exe deletes itself last, through a detached `cmd.exe`.
    Exe,
}

pub fn steps() -> [Step; 5] {
    [Step::StopTray, Step::RunValue, Step::UninstallKey, Step::DataDir, Step::Exe]
}

fn step_label(step: Step) -> &'static str {
    match step {
        Step::StopTray => "programmet kunde inte avslutas",
        Step::RunValue => "autostart",
        Step::UninstallKey => "posten i Installerade appar",
        Step::DataDir => "inställningar och loggar",
        Step::Exe => "programfilen",
    }
}

/// `Ok(yes)` for `dialed uninstall [--yes]`; `Err(arg)` for anything else.
pub fn parse_args(args: &[String]) -> Result<bool, String> {
    let mut yes = false;
    for a in args {
        if a == "--yes" {
            yes = true;
        } else {
            return Err(a.clone());
        }
    }
    Ok(yes)
}

/// Lower-cased path without trailing separators, for comparing paths.
fn norm(p: &Path) -> PathBuf {
    let s = p.to_string_lossy().to_lowercase();
    PathBuf::from(s.trim_end_matches(['\\', '/']).to_string())
}

/// The one folder that may be removed: `<appdata>\Dialed`. `None` (refuse) unless its
/// final component is exactly "Dialed", it is not a drive root and not `appdata`
/// itself, and it neither is, contains nor lies inside the exe's folder.
pub fn data_dir_to_remove(appdata: &Path, exe_dir: &Path) -> Option<PathBuf> {
    if !appdata.is_absolute() || appdata.parent().is_none() {
        return None; // relative, or a drive root as APPDATA
    }
    let dir = appdata.join(DATA_DIR_NAME);
    if dir.file_name()?.to_str()? != DATA_DIR_NAME || dir.parent().is_none() {
        return None;
    }
    let (d, a, e) = (norm(&dir), norm(appdata), norm(exe_dir));
    if d == a || d.starts_with(&e) || e.starts_with(&d) {
        return None;
    }
    Some(dir)
}

/// Arguments for `cmd.exe` that wait a moment and delete the exe. `None` when the path
/// has a character that cannot be quoted safely for cmd (`"` or `%`).
pub fn cleanup_args(exe: &Path) -> Option<String> {
    let p = exe.to_str()?;
    if p.contains(['"', '%']) {
        return None;
    }
    Some(format!("/c ping -n 6 127.0.0.1 >nul & del /f /q \"{p}\""))
}

/// Removes the data folder after `data_dir_to_remove` approved it. A missing folder is fine.
fn remove_data_dir(appdata: &Path, exe_dir: &Path) -> Result<(), String> {
    let dir = data_dir_to_remove(appdata, exe_dir)
        .ok_or_else(|| "mappen godkändes inte för borttagning".to_string())?;
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn message_box(text: &str, title: &str, style: MESSAGEBOX_STYLE) -> bool {
    // SAFETY: both strings outlive the call; no owner window.
    let r = unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), style) };
    r == IDYES
}

/// Posts `WM_QUIT_DIALED` to the tray's message-only window, if there is one.
fn ask_tray_to_quit() {
    // SAFETY: no pointers we own; a vanished window only makes the post fail.
    unsafe {
        let class = HSTRING::from(crate::RELOAD_CLASS);
        if let Ok(hwnd) = FindWindowExW(Some(HWND_MESSAGE), None, &class, None) {
            let _ = PostMessageW(Some(hwnd), crate::WM_QUIT_DIALED, WPARAM(0), LPARAM(0));
        }
    }
}

/// Takes the instance mutex, waiting up to `QUIT_WAIT` for a running tray to let go.
/// The guard also keeps a new tray from starting while files are removed.
fn wait_for_tray() -> Option<instance::InstanceGuard> {
    let start = Instant::now();
    loop {
        match instance::acquire(instance::MUTEX_NAME) {
            Ok(Some(g)) => return Some(g),
            Ok(None) if start.elapsed() < QUIT_WAIT => std::thread::sleep(Duration::from_millis(100)),
            _ => return None,
        }
    }
}

/// `dialed uninstall [--yes]`.
pub fn run(args: &[String]) -> ExitCode {
    let yes = match parse_args(args) {
        Ok(y) => y,
        Err(a) => {
            message_box(&format!("Okänt argument: {a}\n\nAnvänd: dialed uninstall [--yes]"), "Dialed", MB_OK | MB_ICONERROR);
            return ExitCode::from(2);
        }
    };
    if !yes && !message_box(CONFIRM_TEXT, "Dialed", MB_YESNO | MB_ICONQUESTION) {
        return ExitCode::SUCCESS;
    }

    let exe = std::env::current_exe();
    let mut failed: Vec<String> = Vec::new();
    let mut guard = None;
    for step in steps() {
        let result: Result<(), String> = match step {
            Step::StopTray => {
                ask_tray_to_quit();
                guard = wait_for_tray();
                if guard.is_none() { Err("körs fortfarande".into()) } else { Ok(()) }
            }
            Step::RunValue => autostart::set_enabled(false).map_err(|e| e.to_string()),
            Step::UninstallKey => autostart::delete_key(UNINSTALL_KEY).map_err(|e| e.to_string()),
            Step::DataDir => match (std::env::var_os("APPDATA"), &exe) {
                (Some(appdata), Ok(exe)) => {
                    remove_data_dir(Path::new(&appdata), exe.parent().unwrap_or(exe))
                }
                (None, _) => Ok(()), // nothing was ever created without APPDATA
                (_, Err(e)) => Err(format!("exe path unknown: {e}")),
            },
            Step::Exe => match &exe {
                Ok(exe) => spawn_cleanup(exe),
                Err(e) => Err(e.to_string()),
            },
        };
        if let Err(e) = result {
            failed.push(format!("{} ({e})", step_label(step)));
        }
    }
    drop(guard);

    if failed.is_empty() {
        if !yes {
            message_box("Dialed är borttaget.", "Dialed", MB_OK | MB_ICONINFORMATION);
        }
        ExitCode::SUCCESS
    } else {
        message_box(
            &format!("Det här kunde inte tas bort:\n\n{}", failed.join("\n")),
            "Dialed",
            MB_OK | MB_ICONERROR,
        );
        ExitCode::FAILURE
    }
}

/// Starts `"<this exe>" uninstall --yes` as a separate process (used by the settings
/// window, which must close at once so the exe is not in use).
pub fn start_detached() {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let result = std::env::current_exe().and_then(|exe| {
        std::process::Command::new(exe)
            .args(["uninstall", "--yes"])
            .creation_flags(DETACHED_PROCESS)
            .spawn()
    });
    if let Err(e) = result {
        log::warn!("starting the uninstall failed: {e}");
    }
}

fn spawn_cleanup(exe: &Path) -> Result<(), String> {
    let args = cleanup_args(exe).ok_or_else(|| "sökvägen kan inte tas bort automatiskt".to_string())?;
    std::process::Command::new("cmd.exe")
        .raw_arg(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get<'a>(v: &'a [(&'static str, RegValue)], name: &str) -> &'a RegValue {
        &v.iter().find(|(n, _)| *n == name).unwrap().1
    }

    #[test]
    fn values_for_an_exe() {
        let exe = Path::new(r"H:\dev\dialed\dist\dialed.exe");
        let v = uninstall_values(exe, 2_500_000, "1.0.0");
        assert_eq!(get(&v, "DisplayName"), &RegValue::Str("Dialed".into()));
        assert_eq!(get(&v, "DisplayVersion"), &RegValue::Str("1.0.0".into()));
        assert_eq!(get(&v, "Publisher"), &RegValue::Str("Anders Stensiö".into()));
        assert_eq!(get(&v, "DisplayIcon"), &RegValue::Str(r#""H:\dev\dialed\dist\dialed.exe",0"#.into()));
        assert_eq!(get(&v, "InstallLocation"), &RegValue::Str(r"H:\dev\dialed\dist".into()));
        assert_eq!(get(&v, "UninstallString"), &RegValue::Str(r#""H:\dev\dialed\dist\dialed.exe" uninstall"#.into()));
        assert_eq!(
            get(&v, "QuietUninstallString"),
            &RegValue::Str(r#""H:\dev\dialed\dist\dialed.exe" uninstall --yes"#.into())
        );
        assert_eq!(get(&v, "NoModify"), &RegValue::Dword(1));
        assert_eq!(get(&v, "NoRepair"), &RegValue::Dword(1));
        assert_eq!(get(&v, "EstimatedSize"), &RegValue::Dword(2442)); // 2_500_000 / 1024 rounded up
    }

    #[test]
    fn registration_roundtrip_in_test_key() {
        let sub = format!("Software\\DialedTest\\uninstall-{}", std::process::id());
        let exe = Path::new(r"C:\x y\dialed.exe");
        register_at(&sub, exe, 1024, "9.9.9").unwrap();
        assert_eq!(autostart::read_value(&sub, "DisplayName").unwrap().as_deref(), Some("Dialed"));
        assert_eq!(autostart::read_value(&sub, "DisplayVersion").unwrap().as_deref(), Some("9.9.9"));
        assert_eq!(
            autostart::read_value(&sub, "UninstallString").unwrap().as_deref(),
            Some(r#""C:\x y\dialed.exe" uninstall"#)
        );
        assert_eq!(autostart::read_dword(&sub, "NoModify").unwrap(), Some(1));
        assert_eq!(autostart::read_dword(&sub, "EstimatedSize").unwrap(), Some(1));
        // refresh overwrites
        register_at(&sub, exe, 2048, "9.9.10").unwrap();
        assert_eq!(autostart::read_dword(&sub, "EstimatedSize").unwrap(), Some(2));
        // cleanup: values first, then the key and its parent
        for (name, _) in uninstall_values(exe, 0, "") {
            autostart::delete_value(&sub, name).unwrap();
        }
        autostart::delete_key(&sub).unwrap();
        autostart::delete_key("Software\\DialedTest").unwrap();
        assert_eq!(autostart::read_value(&sub, "DisplayName").unwrap(), None);
    }

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parses_arguments() {
        assert_eq!(parse_args(&args(&[])), Ok(false));
        assert_eq!(parse_args(&args(&["--yes"])), Ok(true));
        assert_eq!(parse_args(&args(&["--force"])), Err("--force".to_string()));
        assert_eq!(parse_args(&args(&["--yes", "x"])), Err("x".to_string()));
    }

    #[test]
    fn data_dir_rules() {
        let exe_dir = Path::new(r"H:\dev\dialed\dist");
        let appdata = Path::new(r"C:\Users\a\AppData\Roaming");
        assert_eq!(
            data_dir_to_remove(appdata, exe_dir),
            Some(PathBuf::from(r"C:\Users\a\AppData\Roaming\Dialed"))
        );
        // drive root and relative APPDATA
        assert_eq!(data_dir_to_remove(Path::new(r"C:\"), exe_dir), None);
        assert_eq!(data_dir_to_remove(Path::new("Roaming"), exe_dir), None);
        // the exe lives in the data folder, or the data folder lives in the exe's folder
        let in_data = Path::new(r"C:\Users\a\AppData\Roaming\Dialed");
        assert_eq!(data_dir_to_remove(appdata, in_data), None);
        assert_eq!(data_dir_to_remove(appdata, Path::new(r"C:\USERS\a\appdata\roaming\dialed\")), None);
        assert_eq!(data_dir_to_remove(appdata, Path::new(r"C:\Users\a\AppData\Roaming\Dialed\bin")), None);
        assert_eq!(data_dir_to_remove(appdata, appdata), None);
        assert_eq!(data_dir_to_remove(appdata, Path::new(r"C:\Users\a")), None);
        assert_eq!(data_dir_to_remove(appdata, Path::new(r"C:\")), None);
    }

    #[test]
    fn removes_only_the_dialed_folder() {
        let base = std::env::temp_dir().join(format!("dialed-uninst-{}", std::process::id()));
        let appdata = base.join("Roaming");
        let data = appdata.join("Dialed");
        let other = appdata.join("Other");
        let exe_dir = base.join("bin");
        for d in [&data, &other, &exe_dir] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(data.join("config.toml"), "x").unwrap();
        std::fs::write(other.join("keep.txt"), "x").unwrap();
        std::fs::write(exe_dir.join("dialed.exe"), "x").unwrap();

        remove_data_dir(&appdata, &exe_dir).unwrap();
        assert!(!data.exists());
        assert!(other.join("keep.txt").exists());
        assert!(exe_dir.join("dialed.exe").exists());
        remove_data_dir(&appdata, &exe_dir).unwrap(); // already gone is fine

        // refused when the exe is inside the data folder: nothing is touched
        std::fs::create_dir_all(&data).unwrap();
        assert!(remove_data_dir(&appdata, &data).is_err());
        assert!(data.exists());
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn cleanup_command_quotes_the_path() {
        assert_eq!(
            cleanup_args(Path::new(r"H:\my apps\dialed.exe")).as_deref(),
            Some(r#"/c ping -n 6 127.0.0.1 >nul & del /f /q "H:\my apps\dialed.exe""#)
        );
        assert_eq!(cleanup_args(Path::new(r"H:\a%b\dialed.exe")), None);
        assert_eq!(cleanup_args(Path::new("H:\\a\"b\\dialed.exe")), None);
    }

    #[test]
    fn steps_end_with_the_exe() {
        let s = steps();
        assert_eq!(s[0], Step::StopTray);
        assert_eq!(s[4], Step::Exe);
        assert_eq!(s.iter().filter(|&&x| x == Step::DataDir).count(), 1);
    }
}
