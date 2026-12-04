//! RGB controller: identify → read → build → verify → send (docs/protocol.md §1, §2).
//!
//! Every operation starts with identify and reads `P`/`C` fresh (O9); nothing
//! is cached between operations. Every frame passes [`protocol::verify`] right
//! before it is sent. In dry-run, write frames are verified and logged but
//! never sent; reads and identify are always sent.

use std::fmt;
use std::time::Duration;

use super::hid::{self, HidError, Transport};
use super::protocol::{
    self, Base, Edit, Identity, LightState, Model, ProtocolError, Snapshot, VerifiedFrame,
};
use super::{PAYLOAD_LEN, Payload, Table};

/// Pause after every sent frame (§1 "Kö och väntetider").
pub const FRAME_PAUSE: Duration = Duration::from_millis(30);
/// Wait after a factory reset before reading again (§2.6).
pub const RESET_WAIT: Duration = Duration::from_millis(500);

/// Bytes of the command/response header in front of the data.
const HEADER_LEN: usize = 7;

/// How far bytes may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendMode {
    /// No HID at all: an in-memory copy of Anders' DK490 (§7).
    Offline,
    /// Real device; only identify and reads are sent, writes are logged.
    DryRun,
    /// Real device; writes are sent too.
    Send,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceError {
    Hid(HidError),
    Protocol(ProtocolError),
    /// The keyboard answered a read with fewer bytes than the frame asks for.
    ShortAnswer { cmd: u8, got: usize, expected: usize },
    /// The answer header `R[0..7)` is not the echo of the request (the
    /// keyboard echoes all seven bytes, docs/dumps/2026-11-21-read1.md), e.g.
    /// another program read in between. Nothing is decoded or built from it.
    UnexpectedAnswer { cmd: u8, header: [u8; HEADER_LEN] },
    /// Only identify, read-profile and read-colours frames may take the read path.
    NotReadFrame(u8),
}

impl fmt::Display for DeviceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hid(e) => write!(f, "{e}"),
            Self::Protocol(e) => write!(f, "{e}"),
            Self::ShortAnswer { cmd, got, expected } => write!(
                f,
                "answer to {cmd:02X} too short: {got} bytes, expected {expected}"
            ),
            Self::UnexpectedAnswer { cmd, header } => write!(
                f,
                "answer to {cmd:02X} has an unexpected header: {}",
                hex_bytes(header)
            ),
            Self::NotReadFrame(cmd) => write!(f, "{cmd:02X} is not a read frame"),
        }
    }
}

impl std::error::Error for DeviceError {}

impl From<HidError> for DeviceError {
    fn from(e: HidError) -> Self {
        Self::Hid(e)
    }
}

impl From<ProtocolError> for DeviceError {
    fn from(e: ProtocolError) -> Self {
        Self::Protocol(e)
    }
}

/// Injected clock so tests never sleep.
pub trait Sleeper {
    fn sleep(&mut self, d: Duration);
}

/// Real sleeper for the device.
pub struct ThreadSleeper;

impl Sleeper for ThreadSleeper {
    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Sleeper that returns at once (offline keyboard).
pub struct NoSleep;

impl Sleeper for NoSleep {
    fn sleep(&mut self, _: Duration) {}
}

/// One thing that happened on the wire, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A read or identify was sent and answered; `header` is `R[0..7)` (O4),
    /// `len` the real answer length after the report ID and `answer` is `R[0..len)`.
    Read {
        cmd: u8,
        header: [u8; HEADER_LEN],
        len: usize,
        answer: Vec<u8>,
    },
    /// A verified write frame, recorded *before* it is sent. `diff` lists
    /// `(table index, old, new)` against the read `P` (04) or `C` (0A);
    /// `None` for frames without a table (reset).
    Planned {
        frame: Box<Payload>,
        diff: Option<Vec<(usize, u8, u8)>>,
    },
    /// The planned frame went out (`sent`) or was held back in dry-run.
    Write { frame: Box<Payload>, sent: bool },
}

/// Result of [`read_state`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadState {
    pub snap: Snapshot,
    pub base: Base,
    pub light: LightState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Identify,
    Read,
    Edit(Edit),
    Reset,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Identified(Identity),
    State(Box<ReadState>),
    Edited {
        model: Model,
        before: LightState,
        edit: Edit,
        /// Number of write frames; 0 when the value was already set.
        frames: usize,
    },
    Reset {
        model: Model,
        after: LightState,
    },
}

/// Called with every step as it happens (writes before they are sent).
pub type Observer<'a> = &'a mut (dyn FnMut(&Step) + 'a);

/// One open device for the length of one operation, plus its trace.
pub struct Link<'a> {
    transport: &'a mut dyn Transport,
    sleeper: &'a mut dyn Sleeper,
    send_writes: bool,
    steps: Vec<Step>,
    observer: Option<Observer<'a>>,
}

impl<'a> Link<'a> {
    /// `send_writes == false` is dry-run: write frames are only logged.
    pub fn new(
        transport: &'a mut dyn Transport,
        sleeper: &'a mut dyn Sleeper,
        send_writes: bool,
    ) -> Self {
        Self {
            transport,
            sleeper,
            send_writes,
            steps: Vec::new(),
            observer: None,
        }
    }

    /// Shows every step to `observer` as it happens.
    pub fn with_observer(mut self, observer: Observer<'a>) -> Self {
        self.observer = Some(observer);
        self
    }

    #[cfg(test)]
    pub fn steps(&self) -> &[Step] {
        &self.steps
    }

    pub fn into_steps(self) -> Vec<Step> {
        self.steps
    }

    fn record(&mut self, step: Step) {
        if let Some(o) = self.observer.as_mut() {
            o(&step);
        }
        self.steps.push(step);
    }

    /// Sends a read/identify frame and receives its answer.
    fn read(&mut self, frame: &Payload) -> Result<Payload, DeviceError> {
        if !matches!(frame[0], 0x82 | 0x84 | 0x8A) {
            return Err(DeviceError::NotReadFrame(frame[0]));
        }
        let checked = protocol::verified(frame, None)?;
        // Answer length after the report ID: 7 header bytes + the requested count.
        let expected = HEADER_LEN + usize::from(u16::from_le_bytes([frame[5], frame[6]]));
        self.transport.send(&checked)?;
        self.sleeper.sleep(FRAME_PAUSE);
        let (resp, len) = self.transport.receive()?;
        let mut header = [0u8; HEADER_LEN];
        header.copy_from_slice(&resp[..HEADER_LEN]);
        log::info!(
            "rgb: read {:02X}, {len} bytes, response header {}",
            frame[0],
            hex_bytes(&header)
        );
        self.record(Step::Read {
            cmd: frame[0],
            header,
            len,
            answer: resp[..len].to_vec(),
        });
        // The keyboard echoes the whole request header; anything else is an
        // answer to some other request and must not be used (§HID safety).
        // Answers shorter than the header are left to the length check below.
        if len >= HEADER_LEN && header[..] != frame[..HEADER_LEN] {
            log::warn!(
                "rgb: answer to {:02X} has an unexpected header {}, stopping",
                frame[0],
                hex_bytes(&header)
            );
            return Err(DeviceError::UnexpectedAnswer {
                cmd: frame[0],
                header,
            });
        }
        if len < expected {
            return Err(DeviceError::ShortAnswer {
                cmd: frame[0],
                got: len,
                expected,
            });
        }
        Ok(resp)
    }

    /// Verifies, shows (with its diff) and then sends or in dry-run only
    /// logs a write frame. No receive follows.
    fn write(&mut self, frame: &Payload, read: Option<&Snapshot>) -> Result<(), DeviceError> {
        let checked = protocol::verified(frame, read)?;
        self.record(Step::Planned {
            frame: Box::new(*frame),
            diff: read.map(|s| protocol::diff(frame, s)),
        });
        if self.send_writes {
            self.transport.send(&checked)?;
            log::info!("rgb: sent {}", protocol::hex(frame));
            self.record(Step::Write {
                frame: Box::new(*frame),
                sent: true,
            });
            self.sleeper.sleep(FRAME_PAUSE);
        } else {
            log::info!("rgb: dry-run, not sent {}", protocol::hex(frame));
            self.record(Step::Write {
                frame: Box::new(*frame),
                sent: false,
            });
        }
        Ok(())
    }

    fn read_tables(&mut self) -> Result<(Table, Table), DeviceError> {
        let p = protocol::data(&self.read(&protocol::read_profile())?);
        let c = protocol::data(&self.read(&protocol::read_colors())?);
        Ok((p, c))
    }
}

/// Identify; an unknown UUID is an error before anything else is sent.
pub fn identify(link: &mut Link) -> Result<Identity, DeviceError> {
    let resp = link.read(&protocol::identify())?;
    Ok(protocol::parse_identity(&resp)?)
}

/// Identify, then read and decode `P` and `C`.
pub fn read_state(link: &mut Link) -> Result<ReadState, DeviceError> {
    let id = identify(link)?;
    let (profile, colors) = link.read_tables()?;
    let snap = Snapshot {
        id,
        profile,
        colors,
    };
    let base = protocol::find_base(&snap.profile, &snap.id)?;
    let light = protocol::decode_light(&snap)?;
    Ok(ReadState { snap, base, light })
}

/// Applies one single-field edit to the current mode from a fresh read.
pub fn edit(link: &mut Link, edit: Edit) -> Result<Outcome, DeviceError> {
    let st = read_state(link)?;
    let frames = protocol::build_edit(&st.snap, edit)?;
    for f in &frames {
        link.write(f, Some(&st.snap))?;
    }
    Ok(Outcome::Edited {
        model: st.snap.id.model,
        before: st.light,
        edit,
        frames: frames.len(),
    })
}

/// Factory reset (type 0), wait 500 ms, then read the state again.
pub fn factory_reset(link: &mut Link) -> Result<Outcome, DeviceError> {
    let id = identify(link)?;
    link.write(&protocol::factory_reset(), None)?;
    if link.send_writes {
        link.sleeper.sleep(RESET_WAIT);
    }
    let (profile, colors) = link.read_tables()?;
    let after = protocol::decode_light(&Snapshot {
        id,
        profile,
        colors,
    })?;
    Ok(Outcome::Reset {
        model: id.model,
        after,
    })
}

/// Runs one operation on an already open link.
pub fn run_op(link: &mut Link, op: Op) -> Result<Outcome, DeviceError> {
    match op {
        Op::Identify => identify(link).map(Outcome::Identified),
        Op::Read => read_state(link).map(|s| Outcome::State(Box::new(s))),
        Op::Edit(e) => edit(link, e),
        Op::Reset => factory_reset(link),
    }
}

/// Opens the device (or the offline keyboard), runs `op` and closes it again.
/// `observer` sees every step as it happens, writes before they are sent.
/// The steps are returned even when the operation fails.
pub fn run(
    mode: SendMode,
    op: Op,
    observer: &mut dyn FnMut(&Step),
) -> (Result<Outcome, DeviceError>, Vec<Step>) {
    match mode {
        SendMode::Offline => {
            let mut kb = OfflineKeyboard::new();
            let mut sleeper = NoSleep;
            let mut link = Link::new(&mut kb, &mut sleeper, true).with_observer(observer);
            let r = run_op(&mut link, op);
            (r, link.into_steps())
        }
        SendMode::DryRun | SendMode::Send => {
            let mut dev = match hid::open() {
                Ok(d) => d,
                Err(e) => return (Err(e.into()), Vec::new()),
            };
            let mut sleeper = ThreadSleeper;
            let mut link = Link::new(&mut dev, &mut sleeper, mode == SendMode::Send)
                .with_observer(observer);
            let r = run_op(&mut link, op);
            (r, link.into_steps())
            // `dev` is dropped here, closing the device.
        }
    }
}

/// Space separated upper-case hex.
pub fn hex_bytes(b: &[u8]) -> String {
    b.iter()
        .map(|x| format!("{x:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// In-memory keyboard for `--offline`: answers like Anders' DK490 (§7,
/// docs/dumps/2026-11-21-read1.md), with the real answer lengths, and
/// applies profile/colour writes and reset.
pub struct OfflineKeyboard {
    profile: Table,
    colors: Table,
    pending: Option<Payload>,
}

impl OfflineKeyboard {
    pub fn new() -> Self {
        Self {
            profile: protocol::dk490::profile(),
            colors: protocol::dk490::colors(),
            pending: None,
        }
    }

    /// UUID, firmware version and screen size index (`R[7..16)`).
    fn identity_data() -> [u8; 9] {
        let mut d = [0u8; 9];
        d[..6].copy_from_slice(&protocol::dk490::UUID);
        d[6..8].copy_from_slice(&protocol::dk490::VERSION);
        d
    }

    /// Answer as long as the request asks for (like the real keyboard), rest zero.
    fn answer(request: &Payload, data: &[u8]) -> (Payload, usize) {
        let len = HEADER_LEN + usize::from(u16::from_le_bytes([request[5], request[6]]));
        let n = (len - HEADER_LEN).min(data.len());
        let mut r = [0u8; PAYLOAD_LEN];
        // The real keyboard echoes the request header (dumps 2026-11-21).
        r[..HEADER_LEN].copy_from_slice(&request[..HEADER_LEN]);
        r[HEADER_LEN..HEADER_LEN + n].copy_from_slice(&data[..n]);
        (r, len)
    }
}

impl Default for OfflineKeyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Transport for OfflineKeyboard {
    fn send(&mut self, frame: &VerifiedFrame) -> Result<(), HidError> {
        let payload = frame.payload();
        match payload[0] {
            0x82 | 0x84 | 0x8A => self.pending = Some(*payload),
            0x04 => self.profile = protocol::data(payload),
            0x0A => self.colors = protocol::data(payload),
            0x11 => *self = Self::new(),
            other => return Err(HidError::Io(format!("offline: unknown command {other:02X}"))),
        }
        Ok(())
    }

    fn receive(&mut self) -> Result<(Payload, usize), HidError> {
        let req = self
            .pending
            .take()
            .ok_or_else(|| HidError::Io("offline: nothing to answer".into()))?;
        Ok(match req[0] {
            0x82 => Self::answer(&req, &Self::identity_data()),
            0x84 => Self::answer(&req, &self.profile),
            _ => Self::answer(&req, &self.colors),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::TABLE_LEN;
    use crate::device::hid::MockTransport;
    use crate::device::protocol::{BaseSource, Rgb, dk490};

    const RED: Rgb = Rgb {
        r: 0xFF,
        g: 0,
        b: 0,
    };

    #[derive(Default)]
    struct RecSleeper(Vec<Duration>);

    impl Sleeper for RecSleeper {
        fn sleep(&mut self, d: Duration) {
            self.0.push(d);
        }
    }

    /// Answer to `req`: the echoed request header (as the real keyboard
    /// does, docs/dumps/2026-11-21-read1.md), then `data`.
    fn resp(req: Payload, data: &[u8]) -> Payload {
        let mut r = [0u8; PAYLOAD_LEN];
        r[..HEADER_LEN].copy_from_slice(&req[..HEADER_LEN]);
        r[HEADER_LEN..HEADER_LEN + data.len()].copy_from_slice(data);
        r
    }

    fn p_resp(p: &Table) -> Payload {
        resp(protocol::read_profile(), p)
    }

    fn c_resp(c: &Table) -> Payload {
        resp(protocol::read_colors(), c)
    }

    /// Known UUID, firmware version unknown (`FF FF` firmware).
    fn id_resp() -> Payload {
        resp(protocol::identify(), &dk490::UUID)
    }

    fn dk_id_resp() -> Payload {
        resp(protocol::identify(), &OfflineKeyboard::identity_data())
    }

    /// §5: `P` all zero except `P[10]=02`, `P[30]=P[31]=FF`, so c = 32.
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

    fn reads() -> Vec<Payload> {
        vec![
            protocol::identify(),
            protocol::read_profile(),
            protocol::read_colors(),
        ]
    }

    /// `FF FF` firmware, full-length answers.
    fn mock(p: Table, c: Table) -> MockTransport {
        MockTransport::new(vec![id_resp(), p_resp(&p), c_resp(&c)])
    }

    /// Anders' DK490 with the real lengths: identify 17, profile 135, colours 490.
    fn dk_mock() -> MockTransport {
        MockTransport::with_lens(vec![
            (dk_id_resp(), 17),
            (p_resp(&dk490::profile()), 135),
            (c_resp(&dk490::colors()), 490),
        ])
    }

    fn writes(steps: &[Step]) -> Vec<(Payload, bool)> {
        steps
            .iter()
            .filter_map(|st| match st {
                Step::Write { frame, sent } => Some((**frame, *sent)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn unknown_uuid_sends_only_identify() {
        let mut t = MockTransport::new(vec![
            resp(protocol::identify(), &[6, 0, 0, 0, 0, 0x01]),
            p_resp(&synth_p()),
        ]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Mode(1));
        assert!(matches!(
            r,
            Err(DeviceError::Protocol(ProtocolError::UnknownUuid(_)))
        ));
        assert_eq!(t.sent(), &[protocol::identify()]);
    }

    #[test]
    fn dry_run_edit_sends_only_reads() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, false);
        let e = Edit::Color(Rgb { r: 1, g: 2, b: 3 });
        edit(&mut link, e).unwrap();
        let built = protocol::build_edit(&dk490::snapshot(), e).unwrap();
        assert_eq!(
            writes(link.steps()),
            vec![(built[0], false), (built[1], false)]
        );
        assert_eq!(t.sent(), reads().as_slice());
    }

    #[test]
    fn send_color_writes_profile_then_colors() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let e = Edit::Color(Rgb { r: 1, g: 2, b: 3 });
        let mut link = Link::new(&mut t, &mut s, true);
        let out = edit(&mut link, e).unwrap();
        assert!(matches!(
            out,
            Outcome::Edited { model: Model::Gam206, frames: 2, .. }
        ));
        let built = protocol::build_edit(&dk490::snapshot(), e).unwrap();
        let mut expected = reads();
        expected.extend(built);
        assert_eq!(t.sent(), expected.as_slice());
        // 30 ms after each of the five sent frames.
        assert_eq!(s.0, vec![FRAME_PAUSE; 5]);
    }

    #[test]
    fn brightness_sends_one_profile_frame_changing_p74() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        edit(&mut link, Edit::Brightness(2)).unwrap();
        let sent = t.sent();
        assert_eq!(sent.len(), 4);
        assert_eq!(&sent[..3], reads().as_slice());
        let mut expected = dk490::profile();
        expected[74] = 0x08;
        assert_eq!(sent[3][0], 0x04);
        assert_eq!(protocol::data(&sent[3]), expected);
    }

    #[test]
    fn planned_step_with_diff_comes_before_the_send() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut seen = Vec::new();
        let mut obs = |st: &Step| seen.push(st.clone());
        let mut link = Link::new(&mut t, &mut s, true).with_observer(&mut obs);
        edit(&mut link, Edit::Brightness(2)).unwrap();
        drop(link);
        let tail: Vec<&Step> = seen.iter().skip(3).collect();
        assert!(matches!(
            tail.as_slice(),
            [Step::Planned { diff: Some(d), .. }, Step::Write { sent: true, .. }]
                if d == &vec![(74, 0x0C, 0x08)]
        ));
    }

    #[test]
    fn same_value_sends_no_write() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let out = edit(&mut link, Edit::Brightness(3)).unwrap();
        assert!(matches!(out, Outcome::Edited { frames: 0, .. }));
        assert_eq!(t.sent(), reads().as_slice());
    }

    #[test]
    fn off_has_no_color_write() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        edit(&mut link, Edit::Mode(0)).unwrap();
        let sent = t.sent();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[3][0], 0x04);
        assert_eq!(sent[3][HEADER_LEN + 10], 0);
    }

    #[test]
    fn reset_waits_and_reads_again() {
        let mut t = mock(synth_p(), synth_c());
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let out = factory_reset(&mut link).unwrap();
        assert!(matches!(out, Outcome::Reset { after, .. } if after.mode == 2));
        assert!(link
            .into_steps()
            .iter()
            .any(|st| matches!(st, Step::Planned { diff: None, .. })));
        assert_eq!(
            t.sent(),
            &[
                protocol::identify(),
                protocol::factory_reset(),
                protocol::read_profile(),
                protocol::read_colors(),
            ]
        );
        assert_eq!(
            s.0,
            vec![FRAME_PAUSE, FRAME_PAUSE, RESET_WAIT, FRAME_PAUSE, FRAME_PAUSE]
        );
    }

    #[test]
    fn dry_run_reset_is_not_sent() {
        let mut t = mock(synth_p(), synth_c());
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, false);
        factory_reset(&mut link).unwrap();
        assert_eq!(t.sent(), reads().as_slice());
        assert!(!s.0.contains(&RESET_WAIT));
    }

    #[test]
    fn failed_receive_sends_no_write() {
        // Colour read has no scripted answer.
        let mut t = MockTransport::new(vec![id_resp(), p_resp(&synth_p())]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Mode(0));
        assert!(matches!(r, Err(DeviceError::Hid(HidError::Io(_)))));
        assert_eq!(t.sent(), reads().as_slice());
    }

    /// Answers every receive with a short report.
    struct ShortReceive(Vec<Payload>);

    impl Transport for ShortReceive {
        fn send(&mut self, p: &VerifiedFrame) -> Result<(), HidError> {
            self.0.push(*p.payload());
            Ok(())
        }
        fn receive(&mut self) -> Result<(Payload, usize), HidError> {
            Err(HidError::BadLength(8))
        }
    }

    #[test]
    fn short_identify_passes() {
        let mut t = MockTransport::with_lens(vec![(dk_id_resp(), 17)]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let id = identify(&mut link).unwrap();
        assert_eq!(id.model, Model::Gam206);
        assert_eq!(id.version, dk490::VERSION);
        assert!(matches!(
            link.steps(),
            [Step::Read { cmd: 0x82, len: 17, answer, .. }] if answer.len() == 17
        ));
    }

    #[test]
    fn too_short_identify_is_refused() {
        let mut t = MockTransport::with_lens(vec![(id_resp(), 12), (p_resp(&synth_p()), 135)]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Mode(0));
        assert_eq!(
            r,
            Err(DeviceError::ShortAnswer { cmd: 0x82, got: 12, expected: 17 })
        );
        assert_eq!(t.sent(), &[protocol::identify()]);
    }

    #[test]
    fn profile_answer_of_134_sends_no_write() {
        let mut t = MockTransport::with_lens(vec![(id_resp(), 17), (p_resp(&synth_p()), 134)]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Mode(0));
        assert_eq!(
            r,
            Err(DeviceError::ShortAnswer { cmd: 0x84, got: 134, expected: 135 })
        );
        assert_eq!(t.sent(), &[protocol::identify(), protocol::read_profile()]);
    }

    fn planned_or_written(steps: &[Step]) -> bool {
        steps
            .iter()
            .any(|st| matches!(st, Step::Planned { .. } | Step::Write { .. }))
    }

    #[test]
    fn dump_headers_are_echoes_of_the_requests() {
        // R[0..7) of the real answers (docs/dumps/2026-11-21-read1.md and the
        // raw reads a–d of the same day): identical to the request headers.
        let dumped: [(Payload, [u8; HEADER_LEN]); 3] = [
            (protocol::identify(), [0x82, 0x01, 0x00, 0x01, 0x00, 0x0A, 0x00]),
            (protocol::read_profile(), [0x84, 0x00, 0x00, 0x01, 0x00, 0x80, 0x00]),
            (protocol::read_colors(), [0x8A, 0x00, 0x00, 0x01, 0x00, 0xE3, 0x01]),
        ];
        for (req, header) in dumped {
            assert_eq!(req[..HEADER_LEN], header);
        }
        // And the real answers with their real lengths pass the read path.
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, false);
        assert!(read_state(&mut link).is_ok());
    }

    #[test]
    fn every_wrong_header_byte_is_refused_before_any_write() {
        for which in 0..3 {
            for at in 0..HEADER_LEN {
                let mut answers = vec![
                    (dk_id_resp(), 17),
                    (p_resp(&dk490::profile()), 135),
                    (c_resp(&dk490::colors()), 490),
                ];
                answers[which].0[at] ^= 0x01;
                let header: [u8; HEADER_LEN] = answers[which].0[..HEADER_LEN].try_into().unwrap();
                let mut t = MockTransport::with_lens(answers);
                let mut s = RecSleeper::default();
                let mut link = Link::new(&mut t, &mut s, true);
                let r = edit(&mut link, Edit::Color(RED));
                let cmd = reads()[which][0];
                assert_eq!(
                    r,
                    Err(DeviceError::UnexpectedAnswer { cmd, header }),
                    "answer {which}, byte {at}"
                );
                assert!(!planned_or_written(link.steps()), "answer {which}, byte {at}");
                assert_eq!(t.sent(), &reads()[..=which], "answer {which}, byte {at}");
            }
        }
    }

    #[test]
    fn colour_answer_to_the_profile_read_is_refused() {
        // Another program's 8A answered in between: the colour table must
        // never be taken as the profile (or the reverse).
        let mut t = MockTransport::with_lens(vec![
            (dk_id_resp(), 17),
            (c_resp(&dk490::colors()), 490),
            (p_resp(&dk490::profile()), 135),
        ]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Brightness(2));
        assert_eq!(
            r,
            Err(DeviceError::UnexpectedAnswer {
                cmd: 0x84,
                header: [0x8A, 0x00, 0x00, 0x01, 0x00, 0xE3, 0x01],
            })
        );
        assert!(!planned_or_written(link.steps()));
        assert_eq!(t.sent(), &reads()[..2]);
    }

    #[test]
    fn answer_shorter_than_the_header_is_a_short_answer() {
        let mut t = MockTransport::with_lens(vec![(dk_id_resp(), 5)]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        assert_eq!(
            identify(&mut link),
            Err(DeviceError::ShortAnswer { cmd: 0x82, got: 5, expected: 17 })
        );
    }

    #[test]
    fn read_path_refuses_other_frames() {
        let mut t = MockTransport::new(vec![]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        assert_eq!(
            link.read(&protocol::factory_reset()),
            Err(DeviceError::NotReadFrame(0x11))
        );
        assert!(t.sent().is_empty());
    }

    #[test]
    fn short_receive_stops_at_identify() {
        let mut t = ShortReceive(Vec::new());
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Mode(0));
        assert_eq!(r, Err(DeviceError::Hid(HidError::BadLength(8))));
        assert_eq!(t.0, vec![protocol::identify()]);
    }

    #[test]
    fn verify_failure_sends_nothing() {
        let mut t = MockTransport::new(vec![]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let mut forbidden = [0u8; PAYLOAD_LEN];
        forbidden[0] = 0x03;
        assert!(matches!(
            link.write(&forbidden, None),
            Err(DeviceError::Protocol(ProtocolError::ForbiddenCommand(0x03)))
        ));
        let mut bad_read = protocol::read_profile();
        bad_read[100] = 1;
        assert!(link.read(&bad_read).is_err());
        assert!(link.steps().is_empty());
        assert!(t.sent().is_empty());
    }

    #[test]
    fn bad_profile_sends_no_write() {
        // No FF FF / FF F0 pair and no fallback (E10): nothing is written.
        let mut t = mock([0u8; TABLE_LEN], synth_c());
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Mode(0));
        assert_eq!(r, Err(DeviceError::Protocol(ProtocolError::NoBaseIndex)));
        assert_eq!(t.sent(), reads().as_slice());
    }

    #[test]
    fn dk490_profile_without_firmware_version_is_refused() {
        // Same profile, but the identify answer lacks the version 10 06.
        let mut t = mock(dk490::profile(), dk490::colors());
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Brightness(2));
        assert_eq!(r, Err(DeviceError::Protocol(ProtocolError::NoBaseIndex)));
        assert_eq!(t.sent(), reads().as_slice());
    }

    #[test]
    fn out_of_range_edits_send_no_write() {
        for e in [
            Edit::Brightness(6),
            Edit::Palette(8),
            Edit::Mode(6),
            Edit::Mode(18),
        ] {
            let mut t = dk_mock();
            let mut s = RecSleeper::default();
            let mut link = Link::new(&mut t, &mut s, true);
            assert!(edit(&mut link, e).is_err(), "{e:?}");
            assert_eq!(t.sent(), reads().as_slice());
        }
    }

    #[test]
    fn brightness_refused_when_off() {
        let mut p = dk490::profile();
        p[10] = 0;
        let mut t = MockTransport::new(vec![dk_id_resp(), p_resp(&p), c_resp(&dk490::colors())]);
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, true);
        let r = edit(&mut link, Edit::Brightness(2));
        assert_eq!(
            r,
            Err(DeviceError::Protocol(ProtocolError::NoTableForMode(0)))
        );
        assert_eq!(t.sent(), reads().as_slice());
    }

    #[test]
    fn read_state_reports_fallback_base() {
        let mut t = dk_mock();
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, false);
        let st = read_state(&mut link).unwrap();
        assert_eq!(st.base.index, 58);
        assert_eq!(st.base.source, BaseSource::Fallback);
        assert_eq!(
            (st.light.mode, st.light.bright_raw, st.light.speed, st.light.palette),
            (9, 0x0C, 1, 5)
        );
        assert_eq!(st.snap, dk490::snapshot());
        let cmds: Vec<u8> = link
            .steps()
            .iter()
            .filter_map(|s| match s {
                Step::Read { cmd, .. } => Some(*cmd),
                _ => None,
            })
            .collect();
        assert_eq!(cmds, vec![0x82, 0x84, 0x8A]);
    }

    #[test]
    fn read_state_marker_base_on_ff_ff_firmware() {
        let mut t = mock(synth_p(), synth_c());
        let mut s = RecSleeper::default();
        let mut link = Link::new(&mut t, &mut s, false);
        let st = read_state(&mut link).unwrap();
        assert_eq!(st.light.mode, 2);
        assert_eq!(st.base.index, 32);
        assert_eq!(st.base.source, BaseSource::Marker);
    }

    #[test]
    fn offline_keyboard_roundtrip() {
        let mut seen = 0;
        let (r, steps) = run(SendMode::Offline, Op::Edit(Edit::Brightness(2)), &mut |_| {
            seen += 1
        });
        assert!(r.is_ok());
        assert_eq!(seen, steps.len());
        assert!(steps.iter().any(|s| matches!(s, Step::Write { sent: true, .. })));

        // Writes land in the offline keyboard and read back.
        let mut kb = OfflineKeyboard::new();
        let mut s = NoSleep;
        let mut link = Link::new(&mut kb, &mut s, true);
        edit(&mut link, Edit::Brightness(2)).unwrap();
        edit(&mut link, Edit::Color(RED)).unwrap();
        let st = read_state(&mut link).unwrap();
        assert_eq!(st.light.mode, 9);
        assert_eq!(st.light.bright_raw, 8);
        assert_eq!((st.light.speed, st.light.palette), (1, 0));
        assert_eq!(st.light.color, Some(RED));
        assert_eq!(st.base.source, BaseSource::Fallback);
    }

    #[test]
    fn error_display() {
        assert_eq!(
            DeviceError::Hid(HidError::NotConnected).to_string(),
            "keyboard not connected"
        );
        assert!(DeviceError::NotReadFrame(0x11).to_string().contains("11"));
        let e = DeviceError::UnexpectedAnswer {
            cmd: 0x84,
            header: [0x8A, 0, 0, 1, 0, 0xE3, 1],
        };
        assert_eq!(
            e.to_string(),
            "answer to 84 has an unexpected header: 8A 00 00 01 00 E3 01"
        );
    }
}
