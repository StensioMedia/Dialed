//! RGB control of the DK490 / GAM-206 keyboard over HID (see docs/protocol.md).
//!
//! Only frames whitelisted in `protocol` may ever reach `hid`.

pub mod cli;
pub mod control;
pub mod hid;
pub mod protocol;

/// Bytes after the report ID in every feature report (send and receive).
pub const PAYLOAD_LEN: usize = 519;

/// One feature report without its report ID.
pub type Payload = [u8; PAYLOAD_LEN];

/// Length of a profile or colour table (`R[7..519)`).
pub const TABLE_LEN: usize = 512;

/// Profile (`P`) or colour table (`C`) as read from the keyboard.
pub type Table = [u8; TABLE_LEN];
