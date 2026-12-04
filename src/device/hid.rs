//! HID transport for the keyboard config collection. See docs/briefs/4-hid.md.
//!
//! Moves bytes only: it knows no commands. Open per operation and drop right
//! after, so Deltaco's web tool can share the device.

use std::fmt;

use hidapi::{HidApi, HidDevice};

use super::protocol::VerifiedFrame;
use super::{PAYLOAD_LEN, Payload};

const VID: u16 = 0x258A;
const PID: u16 = 0x019D;
const USAGE_PAGE: u16 = 0xFF02;
const USAGE: u16 = 0x02;

/// Feature report ID of the config collection.
const REPORT_ID: u8 = 9;
/// Report ID byte plus payload.
const WIRE_LEN: usize = 1 + PAYLOAD_LEN;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HidError {
    /// The keyboard (or its config collection) is not present.
    NotConnected,
    /// The OS or hidapi reported an error.
    Io(String),
    /// A received report had this length (report ID included) instead of 1..=520.
    BadLength(usize),
    /// A received report started with this ID instead of 9.
    BadReportId(u8),
}

impl fmt::Display for HidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => write!(f, "keyboard not connected"),
            Self::Io(msg) => write!(f, "HID I/O error: {msg}"),
            Self::BadLength(n) => {
                write!(f, "unexpected report length {n} (expected 1..={WIRE_LEN})")
            }
            Self::BadReportId(id) => write!(f, "unexpected report ID {id} (expected {REPORT_ID})"),
        }
    }
}

impl std::error::Error for HidError {}

/// Moves one feature report at a time to and from the keyboard. Only
/// [`VerifiedFrame`]s can be sent: the whitelist is part of the signature.
pub trait Transport {
    fn send(&mut self, frame: &VerifiedFrame) -> Result<(), HidError>;
    /// Returns the zero-padded payload and the real number of bytes the
    /// device answered with after the report ID.
    fn receive(&mut self) -> Result<(Payload, usize), HidError>;
}

/// Prepends report ID 9 to the payload.
pub fn frame(payload: &Payload) -> [u8; WIRE_LEN] {
    let mut buf = [0u8; WIRE_LEN];
    buf[0] = REPORT_ID;
    buf[1..].copy_from_slice(payload);
    buf
}

/// Checks length and report ID of the first `len` bytes of `buf` (`len`
/// includes the report ID). Returns the payload, zero-filled after the real
/// data, and the real length after the ID. Short answers are normal.
pub fn unframe(buf: &[u8; WIRE_LEN], len: usize) -> Result<(Payload, usize), HidError> {
    if !(1..=WIRE_LEN).contains(&len) {
        return Err(HidError::BadLength(len));
    }
    if buf[0] != REPORT_ID {
        return Err(HidError::BadReportId(buf[0]));
    }
    let mut payload = [0u8; PAYLOAD_LEN];
    payload[..len - 1].copy_from_slice(&buf[1..len]);
    Ok((payload, len - 1))
}

pub struct HidTransport {
    device: HidDevice,
}

fn is_config(info: &hidapi::DeviceInfo) -> bool {
    info.vendor_id() == VID
        && info.product_id() == PID
        && info.usage_page() == USAGE_PAGE
        && info.usage() == USAGE
}

/// Opens the config collection. Dropping the result closes it. Only the
/// controller in `device` opens the keyboard.
pub(super) fn open() -> Result<HidTransport, HidError> {
    let api = HidApi::new().map_err(|e| HidError::Io(e.to_string()))?;
    let info = api.device_list().find(|d| is_config(d)).ok_or(HidError::NotConnected)?;
    let device = api.open_path(info.path()).map_err(|e| HidError::Io(e.to_string()))?;
    Ok(HidTransport { device })
}

/// Enumeration only: never opens the device or sends anything.
pub fn is_connected() -> bool {
    HidApi::new().is_ok_and(|api| api.device_list().any(is_config))
}

impl Transport for HidTransport {
    fn send(&mut self, verified: &VerifiedFrame) -> Result<(), HidError> {
        self.device
            .send_feature_report(&frame(verified.payload()))
            .map_err(|e| HidError::Io(e.to_string()))
    }

    fn receive(&mut self) -> Result<(Payload, usize), HidError> {
        let mut buf = [0u8; WIRE_LEN];
        buf[0] = REPORT_ID;
        let len = self
            .device
            .get_feature_report(&mut buf)
            .map_err(|e| HidError::Io(e.to_string()))?;
        unframe(&buf, len)
    }
}

/// Records sent payloads and replays scripted responses (for controller tests).
#[cfg(test)]
pub struct MockTransport {
    responses: std::collections::VecDeque<(Payload, usize)>,
    sent: Vec<Payload>,
}

#[cfg(test)]
impl MockTransport {
    /// Every answer is full length (519 bytes after the ID).
    pub fn new(responses: Vec<Payload>) -> Self {
        Self::with_lens(responses.into_iter().map(|p| (p, PAYLOAD_LEN)).collect())
    }

    /// Scripted answers with their real lengths after the ID.
    pub fn with_lens(responses: Vec<(Payload, usize)>) -> Self {
        Self { responses: responses.into(), sent: Vec::new() }
    }

    pub fn sent(&self) -> &[Payload] {
        &self.sent
    }
}

#[cfg(test)]
impl Transport for MockTransport {
    fn send(&mut self, frame: &VerifiedFrame) -> Result<(), HidError> {
        self.sent.push(*frame.payload());
        Ok(())
    }

    fn receive(&mut self) -> Result<(Payload, usize), HidError> {
        self.responses
            .pop_front()
            .ok_or_else(|| HidError::Io("mock: no scripted response left".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::protocol;

    fn payload(fill: u8) -> Payload {
        [fill; PAYLOAD_LEN]
    }

    #[test]
    fn frame_prepends_report_id() {
        let mut p = payload(0xAB);
        p[0] = 1;
        let f = frame(&p);
        assert_eq!(f.len(), 520);
        assert_eq!(f[0], 9);
        assert_eq!(&f[1..], &p[..]);
    }

    #[test]
    fn unframe_roundtrip() {
        let p = payload(7);
        assert_eq!(unframe(&frame(&p), 520), Ok((p, 519)));
    }

    #[test]
    fn unframe_accepts_short_answer_and_zero_fills() {
        let mut f = frame(&payload(0xEE)); // stale bytes beyond the real answer
        f[1..18].copy_from_slice(&[0x11; 17]);
        let (p, n) = unframe(&f, 18).unwrap();
        assert_eq!(n, 17);
        assert_eq!(&p[..17], &[0x11; 17]);
        assert!(p[17..].iter().all(|b| *b == 0));
    }

    #[test]
    fn unframe_rejects_bad_length() {
        let f = frame(&payload(0));
        assert_eq!(unframe(&f, 0), Err(HidError::BadLength(0)));
        assert_eq!(unframe(&f, 521), Err(HidError::BadLength(521)));
    }

    #[test]
    fn unframe_rejects_bad_report_id() {
        let mut f = frame(&payload(0));
        f[0] = 3;
        assert_eq!(unframe(&f, 520), Err(HidError::BadReportId(3)));
    }

    #[test]
    fn mock_records_and_replays() {
        let mut m = MockTransport::new(vec![payload(1), payload(2)]);
        let id = protocol::verified(&protocol::identify(), None).unwrap();
        let rp = protocol::verified(&protocol::read_profile(), None).unwrap();
        m.send(&id).unwrap();
        m.send(&rp).unwrap();
        assert_eq!(m.sent(), &[protocol::identify(), protocol::read_profile()]);
        assert_eq!(m.receive(), Ok((payload(1), 519)));
        assert_eq!(m.receive(), Ok((payload(2), 519)));
        assert!(matches!(m.receive(), Err(HidError::Io(_))));
    }

    #[test]
    fn error_display() {
        assert_eq!(HidError::NotConnected.to_string(), "keyboard not connected");
        assert_eq!(HidError::Io("x".into()).to_string(), "HID I/O error: x");
        assert!(HidError::BadLength(5).to_string().contains('5'));
        assert!(HidError::BadReportId(3).to_string().contains('3'));
    }
}
