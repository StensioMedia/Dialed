//! Frame builders and parsers for the 916 protocol (docs/protocol.md).
//!
//! Pure functions only: no I/O. Every frame that may leave Dialed is built
//! here, and [`verify`] is the final whitelist gate (docs/protocol.md §4).
//! Frames are the 519-byte payload that follows the report ID.

use std::fmt;
use std::ops::RangeInclusive;

use super::{PAYLOAD_LEN, Payload, TABLE_LEN, Table};

/// Length of the command header in front of the 512 data bytes.
const HEADER_LEN: usize = 7;

const IDENTIFY_HEADER: [u8; HEADER_LEN] = [0x82, 0x01, 0x00, 0x01, 0x00, 0x0A, 0x00];
const READ_PROFILE_HEADER: [u8; HEADER_LEN] = [0x84, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00];
const READ_COLORS_HEADER: [u8; HEADER_LEN] = [0x8A, 0x00, 0x00, 0x01, 0x00, 0xE3, 0x01];
const RESET_HEADER: [u8; HEADER_LEN] = [0x11, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00];
const WRITE_PROFILE_HEADER: [u8; HEADER_LEN] = [0x04, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00];
const WRITE_COLORS_HEADER: [u8; HEADER_LEN] = [0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02];

pub const CMD_WRITE_PROFILE: u8 = 0x04;
pub const CMD_WRITE_COLORS: u8 = 0x0A;

/// Trailer written over `payload[513..515)` in every colour write.
const COLOR_TRAILER: [u8; 2] = [0x5A, 0xA5];
const COLOR_TRAILER_AT: usize = 513;
/// The trailer as colour-table indexes (`C[506..508)`).
const COLOR_TRAILER_C: usize = COLOR_TRAILER_AT - HEADER_LEN;

/// Bytes per mode in the colour table (`C[21m..21m+3)` is the RGB of mode m).
const COLOR_STRIDE: usize = 21;

/// Profile bytes holding the current mode, big endian.
const MODE_HI: usize = 9;
const MODE_LO: usize = 10;

/// Only `build_light` (test-only) sets the mode to off by constant.
#[cfg(test)]
const MODE_OFF: u16 = 0;
const MODE_STATIC: u16 = 1;

/// Modes Dialed may set with [`Edit::Mode`]: the GAM-206 list of §2.4
/// without colour wheel (6) and custom (275/277).
pub const ALLOWED_MODES: [u16; 16] = [0, 1, 2, 3, 4, 5, 7, 8, 9, 10, 11, 12, 13, 15, 16, 17];

/// Modes whose brightness/speed bytes are neither read nor written (§2.2, §2.4).
const NO_TABLE_MODES: [u16; 4] = [0, 19, 275, 277];

/// Brightness level 0..=5 is sent as level × 4 (§2.4).
pub const MAX_LEVEL: u8 = 5;
const BRIGHTNESS_STEP: u8 = 4;
const MAX_BRIGHT_RAW: u8 = 20;
/// Highest speed (high nibble) and palette index (low nibble) of a speed byte.
const MAX_SPEED: u8 = 5;
pub const MAX_PALETTE: u8 = 7;

/// Colour nibble in the speed byte: 0 = single colour, 7 = multicolour.
const NIBBLE_MULTICOLOR: u8 = 7;

/// UUIDs (`R[7..13)`) accepted as GAM-206 (§2.0).
const KNOWN_UUIDS: [([u8; 6], Model); 3] = [
    ([0x06, 0x00, 0x00, 0x00, 0x00, 0xED], Model::Gam206),
    ([0x06, 0x00, 0x00, 0x00, 0x00, 0xC5], Model::Gam206),
    ([0x06, 0x00, 0x00, 0x00, 0x00, 0xEE], Model::Gam206Ch),
];

/// Anders' DK490 (§7): its profile has no `FF FF`/`FF F0` marker, but the
/// table sits at c = 58, right after the single `FF` at `P[57]`.
const FALLBACK_UUID: [u8; 6] = [0x06, 0x00, 0x00, 0x00, 0x00, 0xED];
const FALLBACK_VERSION: [u8; 2] = [0x10, 0x06];
const FALLBACK_MARKER_AT: usize = 57;
const FALLBACK_BASE: usize = 58;
/// Modes whose pair must look sane before the fallback base is trusted.
const PLAUSIBLE_MODES: RangeInclusive<usize> = 1..=17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// Whole light states from the app's `setKeyboardLight` (§2.4/§2.5), for the
/// `FF FF` firmware. Test-only since 4-fw: not tried on the DK490, so it is
/// no second write path in the program; kept for the E1–E10 tests.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Light {
    Off,
    /// Mode 1, single colour. `level` is 0..=5.
    Static {
        color: Rgb,
        level: u8,
    },
}

/// One single-field change on the current mode `m = P[10]` (4-fw).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    /// `P[c+2m-2] = level × 4`, level 0..=5.
    Brightness(u8),
    /// Low nibble of `P[c+2m-1]`, 0..=7; the speed nibble is kept.
    Palette(u8),
    /// `P[9] = 0`, `P[10] = m`, m in [`ALLOWED_MODES`].
    Mode(u16),
    /// Palette nibble 0 in the profile, and `C[21m..21m+3) = rgb`.
    Color(Rgb),
}

/// Keyboard model identified by its UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Model {
    Gam206,
    Gam206Ch,
}

/// Identify answer: model (from the UUID), UUID and firmware version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub model: Model,
    pub uuid: [u8; 6],
    /// `R[13..15)`.
    pub version: [u8; 2],
}

/// How the base index was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BaseSource {
    /// Deltaco's `findSecond255Index`: `FF FF` or `FF F0`.
    Marker,
    /// The DK490 firmware `10 06` fallback, c = 58.
    Fallback,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Base {
    pub index: usize,
    pub source: BaseSource,
}

/// Everything one operation read from the keyboard: identity, `P` and `C`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub id: Identity,
    pub profile: Table,
    pub colors: Table,
}

/// Light state decoded from a read profile and colour table (§2.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LightState {
    pub mode: u16,
    pub bright_raw: u8,
    pub speed: u8,
    pub multicolor: bool,
    /// Low nibble of the speed byte (palette index on the DK490, §7).
    pub palette: u8,
    /// `None` for modes without a colour (0, 275, 277) or outside the table.
    pub color: Option<Rgb>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    /// The identify answer has a UUID outside the known GAM-206 list.
    UnknownUuid([u8; 6]),
    /// No `FF FF` / `FF F0` pair and no trusted fallback ("Configuration table is incorrect").
    NoBaseIndex,
    /// The marker gives base `index`, but the pairs there do not look like
    /// brightness/speed bytes (a marker in the wrong place).
    ImplausibleTable { index: usize },
    /// The marker gives base `index` on a keyboard whose base is known (§7).
    UnexpectedBase { index: usize, expected: usize },
    /// Brightness/speed byte for the mode would lie outside the profile.
    BaseIndexOutOfRange { index: usize },
    /// RGB of the mode would lie outside the colour table or over the trailer.
    ColorOutOfRange { index: usize },
    /// The base index moved between the read profile and the frame.
    BaseIndexChanged { read: usize, frame: usize },
    /// Brightness level above 5.
    LevelOutOfRange(u8),
    /// Palette index above 7.
    PaletteOutOfRange(u8),
    /// The read profile has `P[9] != 0`; Dialed only edits modes below 256.
    ModeHighByte(u8),
    /// The current mode has no brightness/speed/colour bytes (0, 19, 275, 277).
    NoTableForMode(u16),
    /// The command byte is not on the whitelist.
    ForbiddenCommand(u8),
    /// A whitelisted command whose fixed bytes differ from the spec.
    NotWhitelisted { cmd: u8 },
    /// A write frame was checked without the tables it was built from.
    MissingRead { cmd: u8 },
    /// A mode Dialed never sets or edits.
    ForbiddenMode(u16),
    /// A write frame changes a byte outside the allowed positions.
    UnexpectedChange { cmd: u8, index: usize },
    /// An allowed byte carries a value Dialed never sends.
    InvalidValue { cmd: u8, index: usize, value: u8 },
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownUuid(u) => write!(
                f,
                "unknown device UUID {:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
                u[0], u[1], u[2], u[3], u[4], u[5]
            ),
            Self::NoBaseIndex => write!(f, "configuration table is incorrect (no FF FF/FF F0)"),
            Self::ImplausibleTable { index } => {
                write!(f, "profile table at index {index} does not look like a light table")
            }
            Self::UnexpectedBase { index, expected } => {
                write!(f, "profile base index is {index}, expected {expected} for this keyboard")
            }
            Self::BaseIndexOutOfRange { index } => {
                write!(f, "profile index {index} is outside the table")
            }
            Self::ColorOutOfRange { index } => {
                write!(f, "colour index {index} is outside the table")
            }
            Self::BaseIndexChanged { read, frame } => {
                write!(f, "profile base index changed from {read} to {frame}")
            }
            Self::LevelOutOfRange(l) => write!(f, "brightness level {l} is above {MAX_LEVEL}"),
            Self::PaletteOutOfRange(i) => write!(f, "palette index {i} is above {MAX_PALETTE}"),
            Self::ModeHighByte(b) => write!(f, "profile mode high byte is {b:02X}, not 00"),
            Self::NoTableForMode(m) => write!(f, "light mode {m} has no brightness or colour"),
            Self::ForbiddenCommand(c) => write!(f, "command {c:02X} is not whitelisted"),
            Self::NotWhitelisted { cmd } => {
                write!(
                    f,
                    "frame for command {cmd:02X} differs from the whitelisted bytes"
                )
            }
            Self::MissingRead { cmd } => {
                write!(
                    f,
                    "write {cmd:02X} cannot be verified without the read tables"
                )
            }
            Self::ForbiddenMode(m) => write!(f, "light mode {m} is not allowed"),
            Self::UnexpectedChange { cmd, index } => {
                write!(f, "write {cmd:02X} changes forbidden payload byte {index}")
            }
            Self::InvalidValue { cmd, index, value } => {
                write!(
                    f,
                    "write {cmd:02X} has invalid value {value:02X} at payload byte {index}"
                )
            }
        }
    }
}

impl std::error::Error for ProtocolError {}

fn frame(header: &[u8; HEADER_LEN], data: Option<&Table>) -> Payload {
    let mut p = [0u8; PAYLOAD_LEN];
    p[..HEADER_LEN].copy_from_slice(header);
    if let Some(d) = data {
        p[HEADER_LEN..].copy_from_slice(d);
    }
    p
}

fn color_frame(c: &Table) -> Payload {
    let mut f = frame(&WRITE_COLORS_HEADER, Some(c));
    f[COLOR_TRAILER_AT..COLOR_TRAILER_AT + 2].copy_from_slice(&COLOR_TRAILER);
    f
}

/// `82 01 00 01 00 0A 00`: ask for UUID and version (§2.0).
pub fn identify() -> Payload {
    frame(&IDENTIFY_HEADER, None)
}

/// `84 00 00 01 00 80`: read the profile `P` (§2.1).
pub fn read_profile() -> Payload {
    frame(&READ_PROFILE_HEADER, None)
}

/// `8A 00 00 01 00 E3 01`: read the colour table `C` (§2.3).
pub fn read_colors() -> Payload {
    frame(&READ_COLORS_HEADER, None)
}

/// `11 00 00 01 00 01 00 00`: factory reset, type 0 only (§2.6).
pub fn factory_reset() -> Payload {
    frame(&RESET_HEADER, None)
}

/// The data part `R[7..519)` of an answer.
pub fn data(resp: &Payload) -> Table {
    let mut t = [0u8; TABLE_LEN];
    t.copy_from_slice(&resp[HEADER_LEN..]);
    t
}

/// Checks the UUID `R[7..13)` of an identify answer against §2.0 and reads
/// the firmware version `R[13..15)`.
pub fn parse_identity(resp: &Payload) -> Result<Identity, ProtocolError> {
    let mut uuid = [0u8; 6];
    uuid.copy_from_slice(&resp[7..13]);
    let model = KNOWN_UUIDS
        .iter()
        .find(|(u, _)| *u == uuid)
        .map(|(_, m)| *m)
        .ok_or(ProtocolError::UnknownUuid(uuid))?;
    Ok(Identity {
        model,
        uuid,
        version: [resp[13], resp[14]],
    })
}

/// `findSecond255Index` (§2.1): first `i < 511` with `P[i] == FF` and
/// `P[i+1]` in {FF, F0}; the base index is `i + 2`.
pub fn base_index(p: &Table) -> Result<usize, ProtocolError> {
    (0..TABLE_LEN - 1)
        .find(|&i| p[i] == 0xFF && (p[i + 1] == 0xFF || p[i + 1] == 0xF0))
        .map(|i| i + 2)
        .ok_or(ProtocolError::NoBaseIndex)
}

/// Base index for this keyboard: Deltaco's search first; if it finds
/// nothing, c = 58 only for the measured DK490 (§7) with a plausible table.
/// A marker base must also give a plausible table, and on the measured
/// DK490 it must be 58: a stray `FF FF`/`FF F0` earlier in `P` would
/// otherwise move every edit onto the wrong bytes.
pub fn find_base(p: &Table, id: &Identity) -> Result<Base, ProtocolError> {
    let known_dk490 = id.uuid == FALLBACK_UUID && id.version == FALLBACK_VERSION;
    if let Ok(index) = base_index(p) {
        if known_dk490 && index != FALLBACK_BASE {
            return Err(ProtocolError::UnexpectedBase {
                index,
                expected: FALLBACK_BASE,
            });
        }
        if !plausible_table(p, index) {
            return Err(ProtocolError::ImplausibleTable { index });
        }
        return Ok(Base {
            index,
            source: BaseSource::Marker,
        });
    }
    let trusted = known_dk490
        && p[FALLBACK_MARKER_AT] == 0xFF
        && plausible_table(p, FALLBACK_BASE);
    if trusted {
        Ok(Base {
            index: FALLBACK_BASE,
            source: BaseSource::Fallback,
        })
    } else {
        Err(ProtocolError::NoBaseIndex)
    }
}

/// Every pair of modes 1..=17 at base `c` lies inside `P` and looks like
/// brightness ≤ 20, speed ≤ 5 and palette ≤ 7.
fn plausible_table(p: &Table, c: usize) -> bool {
    PLAUSIBLE_MODES.into_iter().all(|m| {
        let i = c + 2 * m - 2;
        p.get(i..i + 2).is_some_and(|pair| {
            let (bright, sp) = (pair[0], pair[1]);
            bright <= MAX_BRIGHT_RAW && sp >> 4 <= MAX_SPEED && sp & 0x0F <= MAX_PALETTE
        })
    })
}

/// Profile indexes of the brightness and speed bytes for mode `m`
/// (`c + 2m - 2`, `c + 2m - 1`), bounds checked.
fn table_indexes(c: usize, m: usize) -> Result<(usize, usize), ProtocolError> {
    // c >= 2 always, so c + 2m - 2 cannot underflow.
    let bright = c + 2 * m - 2;
    let speed = bright + 1;
    if speed >= TABLE_LEN {
        return Err(ProtocolError::BaseIndexOutOfRange { index: speed });
    }
    Ok((bright, speed))
}

/// `C[21m]`, checked to stay clear of the trailer `C[506..508)`.
fn color_at(m: u16) -> Result<usize, ProtocolError> {
    let at = usize::from(m) * COLOR_STRIDE;
    if at + 3 > COLOR_TRAILER_C {
        return Err(ProtocolError::ColorOutOfRange { index: at + 2 });
    }
    Ok(at)
}

fn read_mode(p: &Table) -> u16 {
    u16::from(p[MODE_HI]) << 8 | u16::from(p[MODE_LO])
}

pub fn is_allowed_mode(m: u16) -> bool {
    ALLOWED_MODES.contains(&m)
}

/// Decodes the current light from `P` and `C` (§2.2).
pub fn decode_light(s: &Snapshot) -> Result<LightState, ProtocolError> {
    let (p, c) = (&s.profile, &s.colors);
    let base = find_base(p, &s.id)?.index;
    let mode = read_mode(p);

    let (mut bright_raw, mut speed, mut multicolor, mut palette) = (0, 0, false, 0);
    if !NO_TABLE_MODES.contains(&mode) {
        // The app indexes with P[10] only, not the full mode.
        let (bi, si) = table_indexes(base, usize::from(p[MODE_LO]))?;
        bright_raw = p[bi];
        speed = p[si] >> 4;
        palette = p[si] & 0x0F;
        multicolor = palette == NIBBLE_MULTICOLOR;
        if mode == MODE_STATIC {
            speed = 0;
        }
    }

    let color = match mode {
        0 | 275 | 277 => None,
        m => {
            let at = usize::from(m) * COLOR_STRIDE;
            c.get(at..at + 3).map(|s| Rgb {
                r: s[0],
                g: s[1],
                b: s[2],
            })
        }
    };

    Ok(LightState {
        mode,
        bright_raw,
        speed,
        multicolor,
        palette,
        color,
    })
}

/// Profile indexes of the current mode's pair, for the table edits.
fn edit_indexes(s: &Snapshot, m: u16) -> Result<(usize, usize), ProtocolError> {
    if NO_TABLE_MODES.contains(&m) {
        return Err(ProtocolError::NoTableForMode(m));
    }
    let base = find_base(&s.profile, &s.id)?.index;
    table_indexes(base, usize::from(m))
}

/// Builds the frames for one [`Edit`] of the current mode from a fresh read:
/// a 04 if the profile changes, a 0A if the colour changes, nothing if the
/// value is already there. Every frame has passed [`verify`].
pub fn build_edit(s: &Snapshot, edit: Edit) -> Result<Vec<Payload>, ProtocolError> {
    let p = &s.profile;
    if p[MODE_HI] != 0 {
        return Err(ProtocolError::ModeHighByte(p[MODE_HI]));
    }
    let m = u16::from(p[MODE_LO]);
    let mut np = *p;
    let mut nc = s.colors;

    match edit {
        Edit::Brightness(level) => {
            if level > MAX_LEVEL {
                return Err(ProtocolError::LevelOutOfRange(level));
            }
            let (bi, _) = edit_indexes(s, m)?;
            np[bi] = level * BRIGHTNESS_STEP;
        }
        Edit::Palette(index) => {
            if index > MAX_PALETTE {
                return Err(ProtocolError::PaletteOutOfRange(index));
            }
            let (_, si) = edit_indexes(s, m)?;
            np[si] = (p[si] & 0xF0) | index;
        }
        Edit::Mode(new) => {
            if !is_allowed_mode(new) {
                return Err(ProtocolError::ForbiddenMode(new));
            }
            // Every allowed mode is below 256, so P[9] stays 0.
            np[MODE_LO] = new as u8;
        }
        Edit::Color(rgb) => {
            let (_, si) = edit_indexes(s, m)?;
            np[si] = p[si] & 0xF0;
            let at = color_at(m)?;
            nc[at..at + 3].copy_from_slice(&[rgb.r, rgb.g, rgb.b]);
        }
    }

    let mut frames = Vec::with_capacity(2);
    if np != *p {
        frames.push(frame(&WRITE_PROFILE_HEADER, Some(&np)));
    }
    if nc != s.colors {
        frames.push(color_frame(&nc));
    }
    for f in &frames {
        verify(f, Some(s))?;
    }
    Ok(frames)
}

/// Builds the frames that set `light` from freshly read `P` and `C`
/// (§2.4/§2.5): the profile write, and for `Static` also the colour write.
/// The speed nibble is kept (the gate refuses speed changes since 4-fw).
/// The colour frame is verified against the profile the 04 leaves behind.
#[cfg(test)]
pub fn build_light(s: &Snapshot, light: Light) -> Result<Vec<Payload>, ProtocolError> {
    let p = &s.profile;
    let mut np = *p;

    match light {
        Light::Off => {
            np[MODE_HI] = 0;
            np[MODE_LO] = MODE_OFF as u8;
            // Same order as the app: base index after setting the mode.
            find_base(&np, &s.id)?;
            let f = frame(&WRITE_PROFILE_HEADER, Some(&np));
            verify(&f, Some(s))?;
            Ok(vec![f])
        }
        Light::Static { color, level } => {
            if level > MAX_LEVEL {
                return Err(ProtocolError::LevelOutOfRange(level));
            }
            np[MODE_HI] = 0;
            np[MODE_LO] = MODE_STATIC as u8;
            let base = find_base(&np, &s.id)?.index;
            let (bi, si) = table_indexes(base, usize::from(MODE_STATIC))?;
            np[bi] = level * BRIGHTNESS_STEP;
            // Single colour (nibble 0), speed kept.
            np[si] = p[si] & 0xF0;
            let fp = frame(&WRITE_PROFILE_HEADER, Some(&np));
            verify(&fp, Some(s))?;

            let mut nc = s.colors;
            let at = color_at(MODE_STATIC)?;
            nc[at..at + 3].copy_from_slice(&[color.r, color.g, color.b]);
            let fc = color_frame(&nc);
            let after = Snapshot {
                profile: np,
                ..s.clone()
            };
            verify(&fc, Some(&after))?;
            Ok(vec![fp, fc])
        }
    }
}

/// A frame that has passed [`verify`]. [`super::hid::Transport::send`]
/// takes nothing else, so the whitelist is enforced by the type: the field
/// is private and [`verified`] is the only constructor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedFrame(Payload);

impl VerifiedFrame {
    /// The checked bytes, unchanged.
    pub fn payload(&self) -> &Payload {
        &self.0
    }
}

/// Runs [`verify`] and wraps the frame so a transport accepts it.
pub(super) fn verified(
    frame: &Payload,
    read: Option<&Snapshot>,
) -> Result<VerifiedFrame, ProtocolError> {
    verify(frame, read)?;
    Ok(VerifiedFrame(*frame))
}

fn header_is(frame: &Payload, header: &[u8; HEADER_LEN]) -> bool {
    frame[..HEADER_LEN] == header[..]
}

/// The final gate (§4). `read` is the snapshot that write frames were built
/// from; read, identify and reset frames must match byte for byte.
pub fn verify(frame: &Payload, read: Option<&Snapshot>) -> Result<(), ProtocolError> {
    let cmd = frame[0];
    match cmd {
        0x82 | 0x84 | 0x8A | 0x11 => {
            let expected = match cmd {
                0x82 => identify(),
                0x84 => read_profile(),
                0x8A => read_colors(),
                _ => factory_reset(),
            };
            if *frame == expected {
                Ok(())
            } else {
                Err(ProtocolError::NotWhitelisted { cmd })
            }
        }
        CMD_WRITE_PROFILE => {
            let s = read.ok_or(ProtocolError::MissingRead { cmd })?;
            verify_profile_write(frame, s)
        }
        CMD_WRITE_COLORS => {
            let s = read.ok_or(ProtocolError::MissingRead { cmd })?;
            verify_color_write(frame, s)
        }
        other => Err(ProtocolError::ForbiddenCommand(other)),
    }
}

/// A 04 may differ from the read `P` only at `P[9]`, `P[10]` and the pair
/// `P[c+2m-2]`, `P[c+2m-1]` of the mode it sets, with `P[9] = 0`, m in
/// [`ALLOWED_MODES`], brightness level × 4 and the speed nibble kept.
fn verify_profile_write(frame: &Payload, s: &Snapshot) -> Result<(), ProtocolError> {
    let cmd = CMD_WRITE_PROFILE;
    if !header_is(frame, &WRITE_PROFILE_HEADER) {
        return Err(ProtocolError::NotWhitelisted { cmd });
    }
    let p = &s.profile;
    let np = data(frame);
    let invalid = |i: usize| ProtocolError::InvalidValue {
        cmd,
        index: HEADER_LEN + i,
        value: np[i],
    };
    if np[MODE_HI] != 0 {
        return Err(invalid(MODE_HI));
    }
    let mode = u16::from(np[MODE_LO]);
    if !is_allowed_mode(mode) {
        return Err(ProtocolError::ForbiddenMode(mode));
    }

    let read_base = find_base(p, &s.id)?.index;
    let frame_base = find_base(&np, &s.id)?.index;
    if read_base != frame_base {
        return Err(ProtocolError::BaseIndexChanged {
            read: read_base,
            frame: frame_base,
        });
    }

    let mut allowed = vec![MODE_HI, MODE_LO];
    if !NO_TABLE_MODES.contains(&mode) {
        let (bi, si) = table_indexes(frame_base, usize::from(mode))?;
        if np[bi] != p[bi] && (np[bi] > MAX_BRIGHT_RAW || !np[bi].is_multiple_of(BRIGHTNESS_STEP)) {
            return Err(invalid(bi));
        }
        if np[si] != p[si] && (np[si] >> 4 != p[si] >> 4 || np[si] & 0x0F > MAX_PALETTE) {
            return Err(invalid(si));
        }
        allowed.extend([bi, si]);
    }

    match (0..TABLE_LEN).find(|&i| np[i] != p[i] && !allowed.contains(&i)) {
        Some(i) => Err(ProtocolError::UnexpectedChange {
            cmd,
            index: HEADER_LEN + i,
        }),
        None => Ok(()),
    }
}

/// A 0A may differ from the read `C` only at `C[21m..21m+3)` of the current
/// mode `m = P[10]` (`P[9] = 0`) plus the trailer.
fn verify_color_write(frame: &Payload, s: &Snapshot) -> Result<(), ProtocolError> {
    let cmd = CMD_WRITE_COLORS;
    if !header_is(frame, &WRITE_COLORS_HEADER) {
        return Err(ProtocolError::NotWhitelisted { cmd });
    }
    if frame[COLOR_TRAILER_AT..COLOR_TRAILER_AT + 2] != COLOR_TRAILER {
        return Err(ProtocolError::NotWhitelisted { cmd });
    }
    let mode = read_mode(&s.profile);
    if s.profile[MODE_HI] != 0 || NO_TABLE_MODES.contains(&mode) || !is_allowed_mode(mode) {
        return Err(ProtocolError::ForbiddenMode(mode));
    }
    let at = color_at(mode)?;
    let colour = at..at + 3;
    let trailer = COLOR_TRAILER_C..COLOR_TRAILER_C + 2;
    let c = &s.colors;
    let nc = data(frame);
    match (0..TABLE_LEN).find(|&i| nc[i] != c[i] && !colour.contains(&i) && !trailer.contains(&i)) {
        Some(i) => Err(ProtocolError::UnexpectedChange {
            cmd,
            index: HEADER_LEN + i,
        }),
        None => Ok(()),
    }
}

/// Bytes a write frame changes against the read table it replaces, as
/// `(table index, old, new)`: `P` for 04, `C` for 0A, nothing otherwise.
pub fn diff(frame: &Payload, s: &Snapshot) -> Vec<(usize, u8, u8)> {
    let old = match frame[0] {
        CMD_WRITE_PROFILE => &s.profile,
        CMD_WRITE_COLORS => &s.colors,
        _ => return Vec::new(),
    };
    let new = data(frame);
    (0..TABLE_LEN)
        .filter(|&i| new[i] != old[i])
        .map(|i| (i, old[i], new[i]))
        .collect()
}

/// Short dry-run form: the 7 header bytes, then `[k]=xx` for every
/// non-zero byte after the header (k = payload index).
pub fn hex(frame: &Payload) -> String {
    let mut s = frame[..HEADER_LEN]
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");
    for (k, b) in frame.iter().enumerate().skip(HEADER_LEN) {
        if *b != 0 {
            s.push_str(&format!(" [{k}]={b:02X}"));
        }
    }
    s
}

/// Anders' DK490 as read on 2026-11-21 (docs/dumps/2026-11-21-read1.md):
/// the offline keyboard and the tests use it.
pub mod dk490 {
    use super::{TABLE_LEN, Table};
    #[cfg(test)]
    use super::{Identity, Model};

    pub const UUID: [u8; 6] = [0x06, 0x00, 0x00, 0x00, 0x00, 0xED];
    pub const VERSION: [u8; 2] = [0x10, 0x06];

    /// `R[7..135)` of the profile answer; the rest of `P` is zero.
    pub const PROFILE: [u8; 128] = [
        0x00, 0x03, 0x03, 0x00, 0x00, 0x00, 0x13, 0x04, 0x0B, 0x00, 0x09, 0x20, 0x01, 0x02, 0x00, 0x04,
        0x04, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x99, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x35, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x00,
        0x00, 0x00, 0x63, 0x01, 0x01, 0x00, 0x00, 0x01, 0x8C, 0xFF, 0x08, 0x27, 0x14, 0x17, 0x14, 0x17,
        0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x0C, 0x15, 0x10, 0x17, 0x14, 0x17,
        0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17,
        0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17, 0x14, 0x17,
        0x14, 0x17, 0x14, 0x17, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x14, 0x5A, 0xA5,
    ];

    /// One 21-byte palette, repeated over `C[0..483)` (the colour answer
    /// carries 483 data bytes); the rest of `C` is zero.
    pub const PALETTE: [u8; 21] = [
        0xFF, 0x00, 0x00, 0x00, 0xFF, 0x00, 0x00, 0x00, 0xFF, 0xFF, 0xFF, 0x00, 0xFF, 0x00, 0xFF,
        0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
    ];
    const COLOR_DATA_LEN: usize = 483;

    #[cfg(test)]
    pub fn identity() -> Identity {
        Identity {
            model: Model::Gam206,
            uuid: UUID,
            version: VERSION,
        }
    }

    pub fn profile() -> Table {
        let mut p = [0u8; TABLE_LEN];
        p[..PROFILE.len()].copy_from_slice(&PROFILE);
        p
    }

    pub fn colors() -> Table {
        let mut c = [0u8; TABLE_LEN];
        for (i, b) in c[..COLOR_DATA_LEN].iter_mut().enumerate() {
            *b = PALETTE[i % PALETTE.len()];
        }
        c
    }

    #[cfg(test)]
    pub fn snapshot() -> super::Snapshot {
        super::Snapshot {
            id: identity(),
            profile: profile(),
            colors: colors(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgb = Rgb {
        r: 0xFF,
        g: 0,
        b: 0,
    };

    /// Payload with only the listed bytes set (the `[k]=xx` notation of §5).
    fn sparse(bytes: &[(usize, u8)]) -> Payload {
        let mut p = [0u8; PAYLOAD_LEN];
        for &(k, v) in bytes {
            p[k] = v;
        }
        p
    }

    /// Any known keyboard on the `FF FF` firmware (version unknown).
    fn generic_id() -> Identity {
        Identity {
            model: Model::Gam206,
            uuid: dk490::UUID,
            version: [0, 0],
        }
    }

    /// Synthetic profile from §5: P[10]=02, P[30]=P[31]=FF, so c = 32.
    fn synth_p() -> Table {
        let mut p = [0u8; TABLE_LEN];
        p[10] = 0x02;
        p[30] = 0xFF;
        p[31] = 0xFF;
        p
    }

    fn synth_c() -> Table {
        [0u8; TABLE_LEN]
    }

    fn snap(p: Table, c: Table) -> Snapshot {
        Snapshot {
            id: generic_id(),
            profile: p,
            colors: c,
        }
    }

    fn synth() -> Snapshot {
        snap(synth_p(), synth_c())
    }

    fn header_only(header: &[u8]) -> Payload {
        let mut p = [0u8; PAYLOAD_LEN];
        p[..header.len()].copy_from_slice(header);
        p
    }

    /// `(index, old, new)` of every byte the frame changes in its table.
    fn changes(f: &Payload, s: &Snapshot) -> Vec<(usize, u8, u8)> {
        diff(f, s)
    }

    #[test]
    fn e1_identify() {
        assert_eq!(
            identify(),
            header_only(&[0x82, 0x01, 0x00, 0x01, 0x00, 0x0A, 0x00])
        );
    }

    #[test]
    fn e2_read_profile() {
        assert_eq!(
            read_profile(),
            header_only(&[0x84, 0x00, 0x00, 0x01, 0x00, 0x80])
        );
    }

    #[test]
    fn e3_read_colors() {
        assert_eq!(
            read_colors(),
            header_only(&[0x8A, 0x00, 0x00, 0x01, 0x00, 0xE3, 0x01])
        );
    }

    #[test]
    fn e4_factory_reset() {
        assert_eq!(
            factory_reset(),
            header_only(&[0x11, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00])
        );
    }

    #[test]
    fn synthetic_profile_base_index_is_32() {
        assert_eq!(base_index(&synth_p()), Ok(32));
        assert_eq!(
            find_base(&synth_p(), &generic_id()),
            Ok(Base {
                index: 32,
                source: BaseSource::Marker
            })
        );
    }

    #[test]
    fn e5_static_red_full() {
        let frames = build_light(
            &synth(),
            Light::Static {
                color: RED,
                level: 5,
            },
        )
        .unwrap();
        assert_eq!(frames.len(), 2);
        let profile = sparse(&[
            (0, 0x04),
            (3, 0x01),
            (5, 0x80),
            (17, 0x01),
            (37, 0xFF),
            (38, 0xFF),
            (39, 0x14),
        ]);
        let colors = sparse(&[(0, 0x0A), (6, 0x02), (28, 0xFF), (513, 0x5A), (514, 0xA5)]);
        assert_eq!(frames[0], profile);
        assert_eq!(frames[1], colors);
    }

    #[test]
    fn e6_static_white_level_3() {
        let white = Rgb {
            r: 0xFF,
            g: 0xFF,
            b: 0xFF,
        };
        let frames = build_light(
            &synth(),
            Light::Static {
                color: white,
                level: 3,
            },
        )
        .unwrap();
        let profile = sparse(&[
            (0, 0x04),
            (3, 0x01),
            (5, 0x80),
            (17, 0x01),
            (37, 0xFF),
            (38, 0xFF),
            (39, 0x0C),
        ]);
        let colors = sparse(&[
            (0, 0x0A),
            (6, 0x02),
            (28, 0xFF),
            (29, 0xFF),
            (30, 0xFF),
            (513, 0x5A),
            (514, 0xA5),
        ]);
        assert_eq!(frames, vec![profile, colors]);
    }

    #[test]
    fn e7_static_blue_level_0() {
        let blue = Rgb {
            r: 0,
            g: 0,
            b: 0xFF,
        };
        let frames = build_light(
            &synth(),
            Light::Static {
                color: blue,
                level: 0,
            },
        )
        .unwrap();
        let profile = sparse(&[
            (0, 0x04),
            (3, 0x01),
            (5, 0x80),
            (17, 0x01),
            (37, 0xFF),
            (38, 0xFF),
        ]);
        let colors = sparse(&[(0, 0x0A), (6, 0x02), (30, 0xFF), (513, 0x5A), (514, 0xA5)]);
        assert_eq!(frames, vec![profile, colors]);
        assert_eq!(frames[0][39], 0x00);
        assert_eq!(frames[0][40], 0x00);
    }

    #[test]
    fn e8_off() {
        let frames = build_light(&synth(), Light::Off).unwrap();
        let profile = sparse(&[(0, 0x04), (3, 0x01), (5, 0x80), (37, 0xFF), (38, 0xFF)]);
        assert_eq!(frames, vec![profile]);
    }

    #[test]
    fn e9_round_trip() {
        let frames = build_light(
            &synth(),
            Light::Static {
                color: RED,
                level: 5,
            },
        )
        .unwrap();
        let state = decode_light(&snap(data(&frames[0]), data(&frames[1]))).unwrap();
        assert_eq!(
            state,
            LightState {
                mode: 1,
                bright_raw: 20,
                speed: 0,
                multicolor: false,
                palette: 0,
                color: Some(RED),
            }
        );
        assert_eq!(state.bright_raw / BRIGHTNESS_STEP, 5);
    }

    #[test]
    fn e10_no_base_index_builds_nothing() {
        let mut p = synth_p();
        p[31] = 0x00;
        assert_eq!(base_index(&p), Err(ProtocolError::NoBaseIndex));
        let s = snap(p, synth_c());
        assert_eq!(
            build_light(
                &s,
                Light::Static {
                    color: RED,
                    level: 5
                }
            ),
            Err(ProtocolError::NoBaseIndex)
        );
        assert_eq!(build_light(&s, Light::Off), Err(ProtocolError::NoBaseIndex));
        assert_eq!(decode_light(&s), Err(ProtocolError::NoBaseIndex));
        assert_eq!(
            build_edit(&s, Edit::Brightness(1)),
            Err(ProtocolError::NoBaseIndex)
        );
        assert_eq!(build_edit(&s, Edit::Mode(1)), Err(ProtocolError::NoBaseIndex));
    }

    #[test]
    fn e10_level_above_5_builds_nothing() {
        // Level 6 would be bright_raw 24 > 20.
        assert_eq!(
            build_light(
                &synth(),
                Light::Static {
                    color: RED,
                    level: 6
                }
            ),
            Err(ProtocolError::LevelOutOfRange(6))
        );
    }

    #[test]
    fn base_index_accepts_ff_f0() {
        let mut p = [0u8; TABLE_LEN];
        p[100] = 0xFF;
        p[101] = 0xF0;
        assert_eq!(base_index(&p), Ok(102));
    }

    #[test]
    fn base_index_near_end_is_error() {
        // c = 511: the mode pairs would lie outside P, so the table is refused.
        let mut p = [0u8; TABLE_LEN];
        p[509] = 0xFF;
        p[510] = 0xFF;
        assert_eq!(base_index(&p), Ok(511));
        let refused = ProtocolError::ImplausibleTable { index: 511 };
        assert_eq!(
            build_light(
                &snap(p, synth_c()),
                Light::Static {
                    color: RED,
                    level: 1
                }
            ),
            Err(refused.clone())
        );
        p[MODE_LO] = 1;
        assert_eq!(decode_light(&snap(p, synth_c())), Err(refused.clone()));
        assert_eq!(build_edit(&snap(p, synth_c()), Edit::Brightness(1)), Err(refused));
        // The last base whose 17 pairs fit (c + 33 = 511) is still accepted.
        let mut p = [0u8; TABLE_LEN];
        p[476] = 0xFF;
        p[477] = 0xFF;
        assert_eq!(find_base(&p, &generic_id()).map(|b| b.index), Ok(478));
        assert_eq!(table_indexes(478, 17), Ok((510, 511)));
    }

    #[test]
    fn decode_multicolor_speed_and_special_modes() {
        let mut p = synth_p();
        // Mode 2 (breathing): bright at c+2, speed byte at c+3.
        p[34] = 0x10;
        p[35] = 0x37;
        let s = decode_light(&snap(p, synth_c())).unwrap();
        assert_eq!(
            (s.mode, s.bright_raw, s.speed, s.multicolor, s.palette),
            (2, 0x10, 3, true, 7)
        );
        assert_eq!(s.color, Some(Rgb { r: 0, g: 0, b: 0 }));

        p[MODE_LO] = 0;
        let s = decode_light(&snap(p, synth_c())).unwrap();
        assert_eq!(
            (s.mode, s.bright_raw, s.speed, s.multicolor, s.color),
            (0, 0, 0, false, None)
        );
    }

    #[test]
    fn known_uuids_pass() {
        for (last, model) in [
            (0xED, Model::Gam206),
            (0xC5, Model::Gam206),
            (0xEE, Model::Gam206Ch),
        ] {
            let resp = sparse(&[(0, 0x82), (7, 0x06), (12, last), (13, 0x10), (14, 0x06)]);
            let id = parse_identity(&resp).unwrap();
            assert_eq!(id.model, model);
            assert_eq!(id.uuid, [0x06, 0, 0, 0, 0, last]);
            assert_eq!(id.version, [0x10, 0x06]);
        }
    }

    #[test]
    fn unknown_uuid_is_error() {
        let resp = sparse(&[(7, 0x06), (12, 0x81)]);
        assert_eq!(
            parse_identity(&resp),
            Err(ProtocolError::UnknownUuid([0x06, 0, 0, 0, 0, 0x81]))
        );
        assert!(parse_identity(&[0u8; PAYLOAD_LEN]).is_err());
    }

    #[test]
    fn verify_accepts_fixed_frames() {
        for f in [identify(), read_profile(), read_colors(), factory_reset()] {
            assert_eq!(verify(&f, None), Ok(()));
        }
    }

    #[test]
    fn verify_rejects_forbidden_commands() {
        let s = synth();
        for cmd in [
            0x03, 0x83, 0x05, 0x85, 0x06, 0x86, 0x08, 0x0B, 0x0C, 0x0D, 0x12, 0x92, 0x87,
        ] {
            let f = header_only(&[cmd, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00]);
            assert_eq!(verify(&f, None), Err(ProtocolError::ForbiddenCommand(cmd)));
            assert_eq!(
                verify(&f, Some(&s)),
                Err(ProtocolError::ForbiddenCommand(cmd))
            );
        }
    }

    #[test]
    fn verify_rejects_reset_type_1() {
        let mut f = factory_reset();
        f[7] = 0x01;
        assert_eq!(
            verify(&f, None),
            Err(ProtocolError::NotWhitelisted { cmd: 0x11 })
        );
    }

    #[test]
    fn verify_rejects_altered_fixed_frames() {
        for mut f in [identify(), read_profile(), read_colors()] {
            f[100] = 0x01;
            assert!(verify(&f, None).is_err());
        }
    }

    #[test]
    fn verify_rejects_writes_without_read() {
        let frames = build_edit(&dk490::snapshot(), Edit::Color(Rgb { r: 1, g: 2, b: 3 })).unwrap();
        assert_eq!(frames.len(), 2);
        for f in &frames {
            assert_eq!(
                verify(f, None),
                Err(ProtocolError::MissingRead { cmd: f[0] })
            );
        }
    }

    #[test]
    fn verify_rejects_profile_write_touching_debounce_or_sleep() {
        let s = synth();
        let frames = build_light(
            &s,
            Light::Static {
                color: RED,
                level: 5,
            },
        )
        .unwrap();
        for k in [3, 24] {
            let mut f = frames[0];
            f[HEADER_LEN + k] = 0x05;
            assert_eq!(
                verify(&f, Some(&s)),
                Err(ProtocolError::UnexpectedChange {
                    cmd: 0x04,
                    index: HEADER_LEN + k
                })
            );
        }
    }

    #[test]
    fn verify_rejects_profile_write_with_other_mode_or_values() {
        let s = synth();
        let frames = build_light(
            &s,
            Light::Static {
                color: RED,
                level: 5,
            },
        )
        .unwrap();

        let mut f = frames[0];
        f[HEADER_LEN + MODE_LO] = 0x06; // colour wheel, hidden for GAM-206
        assert_eq!(verify(&f, Some(&s)), Err(ProtocolError::ForbiddenMode(6)));

        let mut f = frames[0];
        f[HEADER_LEN + MODE_HI] = 0x01;
        assert!(verify(&f, Some(&s)).is_err());

        let mut f = frames[0];
        f[39] = 21; // bright_raw above 20
        assert!(verify(&f, Some(&s)).is_err());

        let mut f = frames[0];
        f[39] = 10; // not a level × 4
        assert!(verify(&f, Some(&s)).is_err());

        let mut f = frames[0];
        f[40] = 0x08; // palette nibble above 7
        assert!(verify(&f, Some(&s)).is_err());

        let mut f = frames[0];
        f[40] = 0x10; // speed change
        assert!(verify(&f, Some(&s)).is_err());

        let mut f = frames[0];
        f[1] = 0x01; // header change
        assert_eq!(
            verify(&f, Some(&s)),
            Err(ProtocolError::NotWhitelisted { cmd: 0x04 })
        );

        // Off must not touch the brightness bytes of any mode.
        let off = build_light(&s, Light::Off).unwrap();
        let mut f = off[0];
        f[39] = 0x10;
        assert!(verify(&f, Some(&s)).is_err());
    }

    #[test]
    fn verify_rejects_color_write_changing_other_mode() {
        let s = synth();
        let frames = build_light(
            &s,
            Light::Static {
                color: RED,
                level: 5,
            },
        )
        .unwrap();
        let after = snap(data(&frames[0]), synth_c());
        assert_eq!(verify(&frames[1], Some(&after)), Ok(()));
        // Mode 2's red byte: C[42] = payload[49].
        let mut f = frames[1];
        f[HEADER_LEN + 42] = 0xFF;
        assert_eq!(
            verify(&f, Some(&after)),
            Err(ProtocolError::UnexpectedChange {
                cmd: 0x0A,
                index: HEADER_LEN + 42
            })
        );
    }

    #[test]
    fn verify_rejects_color_write_without_trailer() {
        let s = dk490::snapshot();
        let frames = build_edit(&s, Edit::Color(Rgb { r: 1, g: 2, b: 3 })).unwrap();
        let mut f = frames[1];
        f[514] = 0x00;
        assert!(verify(&f, Some(&s)).is_err());
    }

    #[test]
    fn build_preserves_unknown_profile_and_color_bytes() {
        let mut p = synth_p();
        let mut c = synth_c();
        p[3] = 0x05;
        p[24] = 0x0A;
        p[200] = 0x33;
        c[42] = 0x11;
        c[506] = 0x77;
        let frames = build_light(
            &snap(p, c),
            Light::Static {
                color: RED,
                level: 2,
            },
        )
        .unwrap();
        assert_eq!(frames[0][HEADER_LEN + 3], 0x05);
        assert_eq!(frames[0][HEADER_LEN + 24], 0x0A);
        assert_eq!(frames[0][HEADER_LEN + 200], 0x33);
        assert_eq!(frames[0][39], 8);
        assert_eq!(frames[1][HEADER_LEN + 42], 0x11);
        assert_eq!(frames[1][513], 0x5A);
    }

    #[test]
    fn hex_is_short() {
        let frames = build_light(
            &synth(),
            Light::Static {
                color: RED,
                level: 5,
            },
        )
        .unwrap();
        assert_eq!(
            hex(&frames[0]),
            "04 00 00 01 00 80 00 [17]=01 [37]=FF [38]=FF [39]=14"
        );
        assert_eq!(hex(&identify()), "82 01 00 01 00 0A 00");
    }

    #[test]
    fn verified_wraps_only_frames_that_pass_the_gate() {
        let f = verified(&identify(), None).unwrap();
        assert_eq!(f.payload(), &identify());
        let s = dk490::snapshot();
        let w = build_edit(&s, Edit::Brightness(2)).unwrap()[0];
        assert_eq!(verified(&w, Some(&s)).unwrap().payload(), &w);
        assert_eq!(
            verified(&w, None),
            Err(ProtocolError::MissingRead { cmd: 0x04 })
        );
        let bad = header_only(&[0x03, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00]);
        assert_eq!(
            verified(&bad, None),
            Err(ProtocolError::ForbiddenCommand(0x03))
        );
    }

    #[test]
    fn errors_display() {
        let e: Box<dyn std::error::Error> = Box::new(ProtocolError::ForbiddenCommand(0x03));
        assert_eq!(e.to_string(), "command 03 is not whitelisted");
    }

    // --- DK490 firmware 10 06 (docs/protocol.md §7) ---

    #[test]
    fn dk490_fixture_matches_dump() {
        let p = dk490::profile();
        assert_eq!((p[9], p[10], p[57], p[74], p[75]), (0x00, 0x09, 0xFF, 0x0C, 0x15));
        assert_eq!(p[126..128], [0x5A, 0xA5]);
        assert!(p[128..].iter().all(|&b| b == 0));
        let c = dk490::colors();
        assert_eq!(c[189..192], [0xFF, 0x00, 0x00]);
        assert!(c[483..].iter().all(|&b| b == 0));
    }

    #[test]
    fn dk490_uses_fallback_58() {
        let s = dk490::snapshot();
        assert_eq!(base_index(&s.profile), Err(ProtocolError::NoBaseIndex));
        assert_eq!(
            find_base(&s.profile, &s.id),
            Ok(Base {
                index: 58,
                source: BaseSource::Fallback
            })
        );
    }

    #[test]
    fn dk490_decodes_mode_9() {
        let st = decode_light(&dk490::snapshot()).unwrap();
        assert_eq!(st.mode, 9);
        assert_eq!(st.bright_raw / BRIGHTNESS_STEP, 3);
        assert_eq!((st.bright_raw, st.speed, st.palette), (0x0C, 1, 5));
        assert!(!st.multicolor);
    }

    #[test]
    fn fallback_refused_for_other_identity_or_marker() {
        let good = dk490::snapshot();
        let mut other_uuid = good.clone();
        other_uuid.id.uuid = [0x06, 0, 0, 0, 0, 0xC5];
        let mut other_version = good.clone();
        other_version.id.version = [0x10, 0x07];
        let mut no_marker = good.clone();
        no_marker.profile[57] = 0xFE;
        for s in [other_uuid, other_version, no_marker] {
            assert_eq!(
                find_base(&s.profile, &s.id),
                Err(ProtocolError::NoBaseIndex)
            );
            assert_eq!(decode_light(&s), Err(ProtocolError::NoBaseIndex));
            assert_eq!(
                build_edit(&s, Edit::Brightness(2)),
                Err(ProtocolError::NoBaseIndex)
            );
            assert_eq!(build_edit(&s, Edit::Mode(10)), Err(ProtocolError::NoBaseIndex));
        }
    }

    #[test]
    fn fallback_refused_for_one_implausible_pair() {
        // (index, value): brightness 21, speed 6, palette 8; first and last mode.
        for (i, v) in [(58, 21), (59, 0x67), (59, 0x28), (90, 24), (91, 0x18)] {
            let mut s = dk490::snapshot();
            s.profile[i] = v;
            assert_eq!(
                find_base(&s.profile, &s.id),
                Err(ProtocolError::NoBaseIndex),
                "P[{i}] = {v:02X}"
            );
            assert_eq!(
                build_edit(&s, Edit::Brightness(2)),
                Err(ProtocolError::NoBaseIndex)
            );
        }
    }

    #[test]
    fn dk490_marker_at_58_still_passes() {
        // The documented FF FF firmware layout: marker on P[56..58), c = 58.
        let mut s = dk490::snapshot();
        s.profile[56] = 0xFF;
        assert_eq!(
            find_base(&s.profile, &s.id),
            Ok(Base {
                index: 58,
                source: BaseSource::Marker
            })
        );
        let frames = build_edit(&s, Edit::Brightness(2)).unwrap();
        assert_eq!(changes(&frames[0], &s), vec![(74, 0x0C, 0x08)]);
    }

    #[test]
    fn dk490_marker_at_wrong_place_is_refused() {
        // E.g. the keyboard's own menu writes FF FF / FF F0 before P[57].
        for (i, second) in [(30, 0xFF), (40, 0xF0), (54, 0xFF)] {
            let mut s = dk490::snapshot();
            s.profile[i] = 0xFF;
            s.profile[i + 1] = second;
            let refused = ProtocolError::UnexpectedBase {
                index: i + 2,
                expected: 58,
            };
            assert_eq!(find_base(&s.profile, &s.id), Err(refused.clone()), "marker at P[{i}]");
            assert_eq!(decode_light(&s), Err(refused.clone()));
            for e in [Edit::Brightness(2), Edit::Palette(0), Edit::Mode(10), Edit::Color(RED)] {
                assert_eq!(build_edit(&s, e), Err(refused.clone()), "{e:?}");
            }
        }
    }

    #[test]
    fn marker_with_implausible_table_is_refused() {
        // Other firmware (no base rule): a marker at P[30..32) in the DK490
        // dump gives c = 32, where P[38] = 35 is no brightness.
        let mut s = dk490::snapshot();
        s.id = generic_id();
        s.profile[30] = 0xFF;
        s.profile[31] = 0xFF;
        let refused = ProtocolError::ImplausibleTable { index: 32 };
        assert_eq!(find_base(&s.profile, &s.id), Err(refused.clone()));
        assert_eq!(decode_light(&s), Err(refused.clone()));
        assert_eq!(build_edit(&s, Edit::Mode(10)), Err(refused.clone()));
        assert_eq!(build_edit(&s, Edit::Brightness(2)), Err(refused));
    }

    #[test]
    fn verify_refuses_frame_with_a_marker_moved_into_it() {
        // A 04 that plants FF FF before P[57] fails on the frame's own base.
        let s = dk490::snapshot();
        let mut f = build_edit(&s, Edit::Brightness(2)).unwrap()[0];
        f[HEADER_LEN + 30] = 0xFF;
        f[HEADER_LEN + 31] = 0xFF;
        assert_eq!(
            verify(&f, Some(&s)),
            Err(ProtocolError::UnexpectedBase {
                index: 32,
                expected: 58
            })
        );
    }

    #[test]
    fn dk490_brightness_2_changes_only_p74() {
        let s = dk490::snapshot();
        let frames = build_edit(&s, Edit::Brightness(2)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0][..HEADER_LEN], WRITE_PROFILE_HEADER);
        assert_eq!(changes(&frames[0], &s), vec![(74, 0x0C, 0x08)]);
    }

    #[test]
    fn dk490_palette_0_changes_only_p75() {
        let s = dk490::snapshot();
        let frames = build_edit(&s, Edit::Palette(0)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(changes(&frames[0], &s), vec![(75, 0x15, 0x10)]);
    }

    #[test]
    fn dk490_mode_10_changes_only_p10() {
        let s = dk490::snapshot();
        let frames = build_edit(&s, Edit::Mode(10)).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(changes(&frames[0], &s), vec![(10, 0x09, 0x0A)]);
        // Off is mode 0.
        let off = build_edit(&s, Edit::Mode(0)).unwrap();
        assert_eq!(changes(&off[0], &s), vec![(10, 0x09, 0x00)]);
    }

    #[test]
    fn dk490_color_red_sets_nibble_and_colour() {
        let s = dk490::snapshot();
        let frames = build_edit(&s, Edit::Color(RED)).unwrap();
        // C[189..192) is already FF 00 00 in the read: only the 04 is needed.
        assert_eq!(frames.len(), 1);
        assert_eq!(changes(&frames[0], &s), vec![(75, 0x15, 0x10)]);
        assert_eq!(frames[0][HEADER_LEN + 75], 0x10);

        // With the colour slot changed first, both frames are needed.
        let mut s = dk490::snapshot();
        s.colors[189..192].copy_from_slice(&[0x00, 0xFF, 0x00]);
        let frames = build_edit(&s, Edit::Color(RED)).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(changes(&frames[0], &s), vec![(75, 0x15, 0x10)]);
        assert_eq!(frames[1][..HEADER_LEN], WRITE_COLORS_HEADER);
        assert_eq!(
            changes(&frames[1], &s),
            vec![(189, 0x00, 0xFF), (190, 0xFF, 0x00), (506, 0x00, 0x5A), (507, 0x00, 0xA5)]
        );
        assert_eq!(frames[1][HEADER_LEN + 189..HEADER_LEN + 192], [0xFF, 0x00, 0x00]);
    }

    #[test]
    fn dk490_color_writes_rgb_to_current_mode() {
        let s = dk490::snapshot();
        let rgb = Rgb {
            r: 0x12,
            g: 0x34,
            b: 0x56,
        };
        let frames = build_edit(&s, Edit::Color(rgb)).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(
            changes(&frames[1], &s),
            vec![
                (189, 0xFF, 0x12),
                (190, 0x00, 0x34),
                (191, 0x00, 0x56),
                (506, 0x00, 0x5A),
                (507, 0x00, 0xA5)
            ]
        );
        assert_eq!(frames[1][513..515], COLOR_TRAILER);
    }

    #[test]
    fn same_value_gives_no_frames() {
        let s = dk490::snapshot();
        for e in [Edit::Brightness(3), Edit::Palette(5), Edit::Mode(9)] {
            assert_eq!(build_edit(&s, e), Ok(vec![]), "{e:?}");
        }
        let mut s = dk490::snapshot();
        s.profile[75] = 0x10;
        assert_eq!(build_edit(&s, Edit::Color(RED)), Ok(vec![]));
    }

    #[test]
    fn out_of_range_edits_are_refused() {
        let s = dk490::snapshot();
        assert_eq!(build_edit(&s, Edit::Mode(6)), Err(ProtocolError::ForbiddenMode(6)));
        assert_eq!(build_edit(&s, Edit::Mode(18)), Err(ProtocolError::ForbiddenMode(18)));
        assert_eq!(build_edit(&s, Edit::Mode(14)), Err(ProtocolError::ForbiddenMode(14)));
        assert_eq!(
            build_edit(&s, Edit::Mode(275)),
            Err(ProtocolError::ForbiddenMode(275))
        );
        assert_eq!(
            build_edit(&s, Edit::Palette(8)),
            Err(ProtocolError::PaletteOutOfRange(8))
        );
        assert_eq!(
            build_edit(&s, Edit::Brightness(6)),
            Err(ProtocolError::LevelOutOfRange(6))
        );
    }

    #[test]
    fn table_edits_refused_without_table_mode() {
        let mut s = dk490::snapshot();
        s.profile[MODE_LO] = 0;
        for e in [Edit::Brightness(2), Edit::Palette(1), Edit::Color(RED)] {
            assert_eq!(build_edit(&s, e), Err(ProtocolError::NoTableForMode(0)));
        }
        s.profile[MODE_LO] = 19;
        assert_eq!(
            build_edit(&s, Edit::Brightness(2)),
            Err(ProtocolError::NoTableForMode(19))
        );
        // Turning the light on from mode 0 is a mode edit and allowed.
        s.profile[MODE_LO] = 0;
        assert_eq!(build_edit(&s, Edit::Mode(9)).unwrap().len(), 1);

        let mut s = dk490::snapshot();
        s.profile[MODE_HI] = 0x01;
        assert_eq!(
            build_edit(&s, Edit::Mode(9)),
            Err(ProtocolError::ModeHighByte(1))
        );
    }

    #[test]
    fn edit_on_unknown_current_mode_is_refused_by_the_gate() {
        let mut s = dk490::snapshot();
        s.profile[MODE_LO] = 14;
        assert_eq!(
            build_edit(&s, Edit::Brightness(2)),
            Err(ProtocolError::ForbiddenMode(14))
        );
    }

    #[test]
    fn dk490_verify_refuses_other_bytes() {
        let s = dk490::snapshot();
        let ok = build_edit(&s, Edit::Brightness(2)).unwrap()[0];
        assert_eq!(verify(&ok, Some(&s)), Ok(()));
        // P[3] debounce, P[24] sleep, mode 10's pair, the trailer P[126..128).
        for k in [3, 24, 76, 77, 126, 127] {
            let mut f = ok;
            f[HEADER_LEN + k] ^= 0x01;
            assert_eq!(
                verify(&f, Some(&s)),
                Err(ProtocolError::UnexpectedChange {
                    cmd: 0x04,
                    index: HEADER_LEN + k
                }),
                "P[{k}]"
            );
        }
        // Mode 10's pair is refused even with plausible values.
        let mut f = ok;
        f[HEADER_LEN + 76] = 0x08;
        assert!(verify(&f, Some(&s)).is_err());
    }

    #[test]
    fn dk490_verify_checks_pair_values() {
        let s = dk490::snapshot();
        let ok = build_edit(&s, Edit::Brightness(2)).unwrap()[0];
        // Brightness 24 or palette 8 already fail the fallback plausibility check.
        for (k, v) in [(74, 0x18), (75, 0x18)] {
            let mut f = ok;
            f[HEADER_LEN + k] = v;
            assert_eq!(verify(&f, Some(&s)), Err(ProtocolError::NoBaseIndex));
        }
        // Not a level × 4, and a speed change.
        for (k, v) in [(74, 0x09), (75, 0x25)] {
            let mut f = ok;
            f[HEADER_LEN + k] = v;
            assert_eq!(
                verify(&f, Some(&s)),
                Err(ProtocolError::InvalidValue {
                    cmd: 0x04,
                    index: HEADER_LEN + k,
                    value: v
                }),
                "P[{k}] = {v:02X}"
            );
        }
    }

    #[test]
    fn dk490_verify_colour_write_only_current_mode() {
        let s = dk490::snapshot();
        let rgb = Rgb { r: 1, g: 2, b: 3 };
        let ok = build_edit(&s, Edit::Color(rgb)).unwrap()[1];
        assert_eq!(verify(&ok, Some(&s)), Ok(()));
        // Mode 10's slot C[210].
        let mut f = ok;
        f[HEADER_LEN + 210] = 0x01;
        assert_eq!(
            verify(&f, Some(&s)),
            Err(ProtocolError::UnexpectedChange {
                cmd: 0x0A,
                index: HEADER_LEN + 210
            })
        );
        // No colour write while the light is off.
        let mut off = s.clone();
        off.profile[MODE_LO] = 0;
        assert_eq!(verify(&ok, Some(&off)), Err(ProtocolError::ForbiddenMode(0)));
    }
}
