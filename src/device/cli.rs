//! `dialed rgb …`: console command for the first reads and writes at the
//! stop point. Default is dry-run; `--send` sends writes, `--offline` uses
//! an in-memory copy of Anders' DK490. Every edit changes one field of the
//! current mode. Output is Swedish.

use std::path::PathBuf;
use std::process::ExitCode;

use super::Table;
use crate::config::Config;
use crate::logger;
use super::control::{self, Op, Outcome, SendMode, Step};
use super::protocol::{self, BaseSource, Edit, Identity, LightState, MAX_LEVEL, MAX_PALETTE, Rgb};

const USAGE: &str = "\
Användning: dialed rgb <kommando> [--offline | --send] [--yes]
  identify               läs modell (UUID och firmware)
  read                   läs aktuellt ljus och basindex
  brightness <0-5>       ljusstyrka för aktuellt läge
  palette <0-7>          palettfärg för aktuellt läge (7 = flerfärgad)
  mode <läge>            byt läge: 0-5, 7-13, 15-17 (0 = av)
  color RRGGBB           egen färg för aktuellt läge (palett 0)
  off                    släck (samma som mode 0)
  reset                  fabriksåterställning (--send kräver även --yes)
Standard är dry-run: bara läsningar skickas, skrivningar visas.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Args {
    pub mode: SendMode,
    pub op: Op,
}

/// Parses the arguments after `rgb`. Errors are Swedish messages.
pub fn parse(args: &[String]) -> Result<Args, String> {
    let (mut offline, mut send, mut yes) = (false, false, false);
    let mut words = Vec::new();
    for a in args {
        match a.as_str() {
            "--offline" => offline = true,
            "--send" => send = true,
            "--yes" => yes = true,
            f if f.starts_with("--") => return Err(format!("okänd flagga {f}")),
            w => words.push(w),
        }
    }
    let mode = match (offline, send) {
        (true, true) => return Err("--offline och --send går inte ihop".into()),
        (true, false) => SendMode::Offline,
        (false, true) => SendMode::Send,
        (false, false) => SendMode::DryRun,
    };

    let (cmd, rest) = words.split_first().ok_or("inget kommando angivet")?;
    let op = match (*cmd, rest) {
        ("identify", []) => Op::Identify,
        ("read", []) => Op::Read,
        ("brightness", [level]) => Op::Edit(Edit::Brightness(parse_small(level, MAX_LEVEL, "nivå")?)),
        ("palette", [index]) => {
            Op::Edit(Edit::Palette(parse_small(index, MAX_PALETTE, "palettindex")?))
        }
        ("mode", [m]) => Op::Edit(Edit::Mode(parse_mode(m)?)),
        ("color", [hex]) => Op::Edit(Edit::Color(parse_rgb(hex)?)),
        ("off", []) => Op::Edit(Edit::Mode(0)),
        ("reset", []) => Op::Reset,
        ("identify" | "read" | "brightness" | "palette" | "mode" | "color" | "off" | "reset", _) => {
            return Err(format!("fel antal argument till {cmd}"));
        }
        _ => return Err(format!("okänt kommando {cmd}")),
    };

    if op == Op::Reset && mode == SendMode::Send && !yes {
        return Err("reset --send kräver även --yes".into());
    }
    Ok(Args { mode, op })
}

fn parse_rgb(s: &str) -> Result<Rgb, String> {
    let bad = || format!("ogiltig färg {s} (väntade RRGGBB)");
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad());
    }
    let v = u32::from_str_radix(s, 16).map_err(|_| bad())?;
    let [_, r, g, b] = v.to_be_bytes();
    Ok(Rgb { r, g, b })
}

fn parse_small(s: &str, max: u8, what: &str) -> Result<u8, String> {
    match s.parse::<u8>() {
        Ok(v) if v <= max => Ok(v),
        _ => Err(format!("ogiltig {what} {s} (0-{max})")),
    }
}

fn parse_mode(s: &str) -> Result<u16, String> {
    match s.parse::<u16>() {
        Ok(m) if protocol::is_allowed_mode(m) => Ok(m),
        _ => Err(format!("ogiltigt läge {s} (tillåtna: 0-5, 7-13, 15-17)")),
    }
}

/// Release builds use the windows subsystem and start without a console:
/// borrow the console of the shell that started us, so `println!` is seen.
/// Fails harmlessly when there is none or one is already attached (debug).
fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    // SAFETY: plain Win32 call without pointers; failure is ignored on purpose.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

/// `%APPDATA%\Dialed\rgb.log`, next to config.toml; None if APPDATA is not set.
fn log_path() -> Option<PathBuf> {
    Config::default_path()?.parent().map(|d| d.join("rgb.log"))
}

/// Entry point for `dialed rgb …`.
pub fn run(args: &[String]) -> ExitCode {
    attach_parent_console();
    logger::init(log_path().as_deref(), log::LevelFilter::Info);
    let parsed = match parse(args) {
        Ok(a) => a,
        Err(e) => {
            log::warn!("rgb: bad arguments: {e}");
            eprintln!("Fel: {e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    println!("{}", mode_line(parsed.mode));
    log::info!("rgb: {:?} in {:?}", parsed.op, parsed.mode);

    // Steps are printed as they happen, so every write and its diff is on
    // screen before the frame is sent.
    let mut show = |s: &Step| println!("{}", step_line(s, parsed.mode));
    let (result, _) = control::run(parsed.mode, parsed.op, &mut show);
    match result {
        Ok(out) => {
            for line in outcome_lines(&out) {
                println!("{line}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            log::warn!("rgb: {e}");
            println!("Fel: {e}");
            ExitCode::FAILURE
        }
    }
}

fn mode_line(mode: SendMode) -> &'static str {
    match mode {
        SendMode::Offline => "Läge: offline (inget HID, kopia av Anders DK490)",
        SendMode::DryRun => "Läge: dry-run (bara läsningar skickas)",
        SendMode::Send => "Läge: skarpt (skrivningar skickas)",
    }
}

fn step_line(step: &Step, mode: SendMode) -> String {
    match step {
        Step::Read { cmd, header, len, answer } => {
            let mut s = format!(
                "Läsning {cmd:02X}: svar R[0..7) = {}, längd {len} byte\nSvar R[0..{len}):",
                control::hex_bytes(header)
            );
            for (i, chunk) in answer.chunks(32).enumerate() {
                s.push_str(&format!("\n  {:04}: {}", i * 32, control::hex_bytes(chunk)));
            }
            s
        }
        Step::Planned { frame, diff } => {
            let cmd = frame[0];
            let mut s = format!("Skrivning {cmd:02X}: {}", protocol::hex(frame));
            let table = match cmd {
                protocol::CMD_WRITE_COLORS => "C",
                _ => "P",
            };
            match diff {
                None => s.push_str("\n  (ingen tabell att jämföra med)"),
                Some(d) if d.is_empty() => s.push_str("\n  (inga byte ändras)"),
                Some(d) => {
                    s.push_str(&format!("\n  Ändras mot läst {table}:"));
                    for (i, old, new) in d {
                        s.push_str(&format!("\n  {table}[{i}]: {old:02X} → {new:02X}"));
                    }
                }
            }
            s
        }
        Step::Write { frame, sent } => {
            let marker = match (sent, mode) {
                (true, SendMode::Offline) => "skickad (offline)",
                (true, _) => "skickad",
                (false, _) => "inte skickad (dry-run)",
            };
            format!("Skrivning {:02X}: {marker}", frame[0])
        }
    }
}

fn outcome_lines(out: &Outcome) -> Vec<String> {
    match out {
        Outcome::Identified(id) => vec![model_line(id)],
        Outcome::State(st) => vec![
            model_line(&st.snap.id),
            format!(
                "Basindex c = {} ({})",
                st.base.index,
                match st.base.source {
                    BaseSource::Marker => "FF FF",
                    BaseSource::Fallback => "fallback 58",
                }
            ),
            mode_fields(&st.light),
            format!("Ljus: {}", light_state(&st.light)),
            format!("P: {}", table_hex(&st.snap.profile)),
            format!("C: {}", table_hex(&st.snap.colors)),
            format!(
                "C[506..508) = {} (5A A5 väntat enligt O7)",
                control::hex_bytes(&st.snap.colors[506..508])
            ),
        ],
        Outcome::Edited {
            model,
            before,
            edit,
            frames,
        } => {
            let mut v = vec![
                model_name(*model).to_string(),
                format!("Före: {}", light_state(before)),
                format!("Ändring: {}", edit_text(edit)),
            ];
            if *frames == 0 {
                v.push("Inget att skriva: värdet är redan satt".into());
            }
            v
        }
        Outcome::Reset { model, after } => vec![
            model_name(*model).to_string(),
            format!("Efter återställning: {}", light_state(after)),
        ],
    }
}

fn model_name(m: protocol::Model) -> &'static str {
    match m {
        protocol::Model::Gam206 => "Modell: GAM-206",
        protocol::Model::Gam206Ch => "Modell: GAM-206 CH",
    }
}

fn model_line(id: &Identity) -> String {
    format!(
        "{} (UUID {}, firmware {})",
        model_name(id.model),
        control::hex_bytes(&id.uuid),
        control::hex_bytes(&id.version)
    )
}

fn rgb_hex(c: Rgb) -> String {
    format!("{:02X}{:02X}{:02X}", c.r, c.g, c.b)
}

/// The current mode's table fields, as the edits see them.
fn mode_fields(s: &LightState) -> String {
    format!(
        "Aktuellt läge {}: ljusstyrka {} (rå {:02X}), hastighet {}, palett {}",
        s.mode,
        s.bright_raw / 4,
        s.bright_raw,
        s.speed,
        s.palette
    )
}

fn light_state(s: &LightState) -> String {
    let name = match s.mode {
        0 => "av".to_string(),
        m => format!("läge {m}"),
    };
    let color = s.color.map_or("ingen".to_string(), rgb_hex);
    format!(
        "{name}, ljusstyrka {} (rå {}), hastighet {}, palett {}, {}, färg {color}",
        s.bright_raw / 4,
        s.bright_raw,
        s.speed,
        s.palette,
        if s.multicolor { "flerfärgad" } else { "enfärgad" },
    )
}

fn edit_text(e: &Edit) -> String {
    match e {
        Edit::Brightness(l) => format!("ljusstyrka {l}"),
        Edit::Palette(i) => format!("palett {i}"),
        Edit::Mode(0) => "läge 0 (av)".into(),
        Edit::Mode(m) => format!("läge {m}"),
        Edit::Color(c) => format!("färg {}", rgb_hex(*c)),
    }
}

/// Non-zero bytes as `[k]=xx`, or "bara nollor".
fn table_hex(t: &Table) -> String {
    let parts: Vec<String> = t
        .iter()
        .enumerate()
        .filter(|(_, b)| **b != 0)
        .map(|(k, b)| format!("[{k}]={b:02X}"))
        .collect();
    if parts.is_empty() {
        "bara nollor".into()
    } else {
        parts.join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Args, String> {
        let v: Vec<String> = s.split_whitespace().map(String::from).collect();
        parse(&v)
    }

    fn op(s: &str) -> Result<Op, String> {
        p(s).map(|a| a.op)
    }

    #[test]
    fn default_is_dry_run() {
        assert_eq!(
            p("read"),
            Ok(Args {
                mode: SendMode::DryRun,
                op: Op::Read
            })
        );
        assert_eq!(p("identify --offline").map(|a| a.mode), Ok(SendMode::Offline));
        assert_eq!(p("--send off").map(|a| a.mode), Ok(SendMode::Send));
    }

    #[test]
    fn edits_parse() {
        let red = Rgb { r: 0xFF, g: 0, b: 0 };
        assert_eq!(op("color ff0000"), Ok(Op::Edit(Edit::Color(red))));
        assert_eq!(op("brightness 0"), Ok(Op::Edit(Edit::Brightness(0))));
        assert_eq!(op("brightness 5"), Ok(Op::Edit(Edit::Brightness(5))));
        assert_eq!(op("palette 7"), Ok(Op::Edit(Edit::Palette(7))));
        assert_eq!(op("mode 10"), Ok(Op::Edit(Edit::Mode(10))));
        assert_eq!(op("mode 0"), Ok(Op::Edit(Edit::Mode(0))));
        assert_eq!(op("off"), Ok(Op::Edit(Edit::Mode(0))));
    }

    #[test]
    fn color_takes_no_level_and_on_is_gone() {
        assert!(p("color FF0000 5").is_err());
        assert!(p("on").is_err());
        assert!(p("on 2").is_err());
    }

    #[test]
    fn bad_hex_refused() {
        for s in ["color FF00", "color GG0000", "color FF00000", "color +F0000", "color #FF000"] {
            assert!(p(s).is_err(), "{s}");
        }
    }

    #[test]
    fn out_of_range_refused() {
        for s in [
            "brightness 6",
            "brightness -1",
            "palette 8",
            "mode 6",
            "mode 14",
            "mode 18",
            "mode 275",
            "mode x",
        ] {
            assert!(p(s).is_err(), "{s}");
        }
    }

    #[test]
    fn reset_send_needs_yes() {
        assert!(p("reset --send").is_err());
        assert_eq!(
            p("reset --send --yes"),
            Ok(Args {
                mode: SendMode::Send,
                op: Op::Reset
            })
        );
        assert_eq!(p("reset").map(|a| a.mode), Ok(SendMode::DryRun));
        assert_eq!(op("reset --offline"), Ok(Op::Reset));
    }

    #[test]
    fn bad_input_refused() {
        assert!(p("").is_err());
        assert!(p("blink").is_err());
        assert!(p("read extra").is_err());
        assert!(p("brightness").is_err());
        assert!(p("mode").is_err());
        assert!(p("off --force").is_err());
        assert!(p("off --offline --send").is_err());
    }

    #[test]
    fn read_step_prints_length_and_offsets() {
        let step = Step::Read {
            cmd: 0x82,
            header: [0x82, 1, 0, 1, 0, 0x0A, 0],
            len: 40,
            answer: (0..40).collect(),
        };
        let s = step_line(&step, SendMode::DryRun);
        assert!(s.contains("längd 40 byte"));
        let lines: Vec<&str> = s.lines().collect();
        assert!(lines[2].starts_with("  0000: 00 01"));
        assert!(lines[3].starts_with("  0032: 20 21"));
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn planned_step_prints_frame_and_diff() {
        let snap = protocol::dk490::snapshot();
        let f = protocol::build_edit(&snap, Edit::Brightness(2)).unwrap()[0];
        let step = Step::Planned {
            frame: Box::new(f),
            diff: Some(protocol::diff(&f, &snap)),
        };
        let s = step_line(&step, SendMode::DryRun);
        assert!(s.starts_with("Skrivning 04: 04 00 00 01 00 80 00"));
        assert!(s.ends_with("P[74]: 0C → 08"), "{s}");
    }

    #[test]
    fn write_marker_follows_mode() {
        let step = Step::Write {
            frame: Box::new(protocol::read_profile()),
            sent: false,
        };
        assert!(step_line(&step, SendMode::DryRun).ends_with("inte skickad (dry-run)"));
        let step = Step::Write {
            frame: Box::new(protocol::read_profile()),
            sent: true,
        };
        assert_eq!(step_line(&step, SendMode::Send), "Skrivning 84: skickad");
    }

    #[test]
    fn read_outcome_names_base_source() {
        let snap = protocol::dk490::snapshot();
        let st = control::ReadState {
            base: protocol::find_base(&snap.profile, &snap.id).unwrap(),
            light: protocol::decode_light(&snap).unwrap(),
            snap,
        };
        let lines = outcome_lines(&Outcome::State(Box::new(st)));
        assert!(lines[0].contains("firmware 10 06"));
        assert_eq!(lines[1], "Basindex c = 58 (fallback 58)");
        assert_eq!(
            lines[2],
            "Aktuellt läge 9: ljusstyrka 3 (rå 0C), hastighet 1, palett 5"
        );
    }
}
