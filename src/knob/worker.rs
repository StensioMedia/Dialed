//! Worker: runs the press detector and mode logic, and injects actions.
//! Owners: steps 2-wire and 3-wire.
//!
//! `Knob` is the pure state machine (time injected in ms). `spawn` drives it
//! from a channel on its own thread, waking up at the press detector's
//! deadline so a lone press turns into a mode change on time.
//!
//! The hook gets its own channel and `relay` forwards it into the worker's
//! channel, which the tray also sends `SetMode` on. That way the end of the
//! hook thread is still seen (the hook's channel closes) although the tray
//! keeps the worker's channel open.

use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::KnobEvent;
use super::inject::Injector;
use super::modes::{self, Action, Mode, ModeSettings};
use super::press::{PressAction, PressDetector};

/// Knob state: current mode, press detector, settings and injector.
pub struct Knob<I: Injector> {
    mode: Mode,
    press: PressDetector,
    settings: ModeSettings,
    injector: I,
}

impl<I: Injector> Knob<I> {
    /// Starts in the first enabled mode (Scroll if none is enabled).
    pub fn new(settings: ModeSettings, window_ms: u64, injector: I) -> Self {
        let mode = settings.enabled.first().copied().unwrap_or(Mode::Scroll);
        Self {
            mode,
            press: PressDetector::new(window_ms),
            settings,
            injector,
        }
    }

    /// Starts in `mode` instead, if it is enabled.
    pub fn with_mode(mut self, mode: Mode) -> Self {
        if self.settings.enabled.contains(&mode) {
            self.mode = mode;
        }
        self
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// When `tick` must be called next, if a press is pending.
    pub fn deadline(&self) -> Option<u64> {
        self.press.deadline()
    }

    /// Handles one event. Returns the new mode if the mode changed.
    pub fn handle(&mut self, ev: KnobEvent, now_ms: u64) -> Option<Mode> {
        match ev {
            KnobEvent::Turn(dir) => {
                // A pending press is settled first, so the turn lands in the new mode.
                let changed = self.press.flush().and_then(|a| self.apply(a));
                self.send(modes::action(self.mode, dir, &self.settings));
                changed
            }
            KnobEvent::Press => self.press.on_press(now_ms).and_then(|a| self.apply(a)),
            KnobEvent::SetMode(mode) => {
                // The menu choice wins over a press that is still pending.
                let _ = self.press.flush();
                let changed = mode != self.mode && self.settings.enabled.contains(&mode);
                changed.then(|| {
                    self.mode = mode;
                    mode
                })
            }
            KnobEvent::Configure { settings, window_ms } => {
                // A pending press belongs to the old window; drop it like SetMode does.
                let _ = self.press.flush();
                self.press = PressDetector::new(window_ms);
                self.settings = settings;
                if self.settings.enabled.contains(&self.mode) {
                    None
                } else {
                    let first = self.settings.enabled.first().copied().unwrap_or(Mode::Scroll);
                    (first != self.mode).then(|| {
                        self.mode = first;
                        first
                    })
                }
            }
        }
    }

    /// Settles an expired lone press. Returns the new mode if the mode changed.
    pub fn tick(&mut self, now_ms: u64) -> Option<Mode> {
        self.press.poll(now_ms).and_then(|a| self.apply(a))
    }

    fn apply(&mut self, a: PressAction) -> Option<Mode> {
        match a {
            PressAction::Mute => {
                self.send(Action::VolumeMute);
                None
            }
            PressAction::NextMode => {
                let next = modes::next_mode(self.mode, &self.settings);
                (next != self.mode).then(|| {
                    self.mode = next;
                    next
                })
            }
        }
    }

    fn send(&mut self, action: Action) {
        if let Err(e) = self.injector.send(action) {
            log::warn!("injecting {action:?} failed: {e}");
        }
    }
}

/// Runs `knob` on a thread named "dialed-worker" until the channel closes.
/// `on_mode` is called on that thread after every mode change.
pub fn spawn<I>(
    rx: Receiver<KnobEvent>,
    knob: Knob<I>,
    on_mode: impl FnMut(Mode) + Send + 'static,
) -> io::Result<JoinHandle<()>>
where
    I: Injector + Send + 'static,
{
    thread::Builder::new()
        .name("dialed-worker".into())
        .spawn(move || run(rx, knob, on_mode))
        .inspect_err(|e| log::error!("spawning the worker thread failed: {e}"))
}

/// Forwards `from` into `to` on a thread named "dialed-relay". When `from`
/// closes (the hook thread ended) or `to` is gone, calls `on_closed` once and ends.
pub fn relay(
    from: Receiver<KnobEvent>,
    to: Sender<KnobEvent>,
    on_closed: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("dialed-relay".into())
        .spawn(move || {
            for ev in from {
                if to.send(ev).is_err() {
                    break;
                }
            }
            drop(to);
            on_closed();
        })
        .inspect_err(|e| log::error!("spawning the relay thread failed: {e}"))
}

fn run<I: Injector>(rx: Receiver<KnobEvent>, mut knob: Knob<I>, mut on_mode: impl FnMut(Mode)) {
    let start = Instant::now();
    let now_ms = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    loop {
        let ev = match knob.deadline() {
            Some(deadline) => {
                let wait = Duration::from_millis(deadline.saturating_sub(now_ms()));
                match rx.recv_timeout(wait) {
                    Ok(ev) => Some(ev),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(ev) => Some(ev),
                Err(_) => break,
            },
        };
        let now = now_ms();
        let changed = match ev {
            Some(ev) => knob.handle(ev, now),
            None => knob.tick(now),
        };
        if let Some(mode) = changed {
            on_mode(mode);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::mpsc;

    use super::*;
    use crate::knob::inject::RecordingInjector;
    use crate::knob::modes::Dir;

    const W: u64 = 300;

    fn knob() -> Knob<RecordingInjector> {
        Knob::new(ModeSettings::default(), W, RecordingInjector::default())
    }

    fn turn(k: &mut Knob<RecordingInjector>, dir: Dir, now: u64) -> Action {
        assert_eq!(k.handle(KnobEvent::Turn(dir), now), None);
        *k.injector.sent.last().expect("turn sends an action")
    }

    #[test]
    fn starts_in_first_enabled_mode() {
        assert_eq!(knob().mode(), Mode::Scroll);
        let s = ModeSettings {
            enabled: vec![Mode::Frame, Mode::Zoom],
            ..ModeSettings::default()
        };
        assert_eq!(
            Knob::new(s, W, RecordingInjector::default()).mode(),
            Mode::Frame
        );
    }

    #[test]
    fn turn_in_each_default_mode() {
        let mut k = knob();
        assert_eq!(turn(&mut k, Dir::Right, 0), Action::Wheel(-120));
        assert_eq!(turn(&mut k, Dir::Left, 1), Action::Wheel(120));
        k.mode = Mode::Volume;
        assert_eq!(turn(&mut k, Dir::Right, 2), Action::VolumeUp);
        assert_eq!(turn(&mut k, Dir::Left, 3), Action::VolumeDown);
        k.mode = Mode::Zoom;
        assert_eq!(turn(&mut k, Dir::Right, 4), Action::CtrlWheel(120));
        assert_eq!(turn(&mut k, Dir::Left, 5), Action::CtrlWheel(-120));
        assert_eq!(k.injector.sent.len(), 6);
    }

    #[test]
    fn single_press_changes_mode_after_window() {
        let mut k = knob();
        assert_eq!(k.handle(KnobEvent::Press, 1000), None);
        assert_eq!(k.deadline(), Some(1000 + W));
        assert_eq!(k.tick(1000 + W - 1), None);
        assert_eq!(k.mode(), Mode::Scroll);
        assert_eq!(k.tick(1000 + W), Some(Mode::Volume));
        assert_eq!(k.mode(), Mode::Volume);
        assert_eq!(k.deadline(), None);
        assert!(k.injector.sent.is_empty());
    }

    #[test]
    fn presses_rotate_and_wrap() {
        let mut k = knob();
        let mut seen = Vec::new();
        for i in 0..3 {
            let t = i * 1000;
            k.handle(KnobEvent::Press, t);
            seen.extend(k.tick(t + W));
        }
        assert_eq!(seen, [Mode::Volume, Mode::Zoom, Mode::Scroll]);
    }

    #[test]
    fn double_press_mutes_without_mode_change() {
        let mut k = knob();
        assert_eq!(k.handle(KnobEvent::Press, 0), None);
        assert_eq!(k.handle(KnobEvent::Press, 100), None);
        assert_eq!(k.injector.sent, [Action::VolumeMute]);
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(10_000), None);
        assert_eq!(k.mode(), Mode::Scroll);
    }

    #[test]
    fn press_then_turn_changes_mode_first() {
        let mut k = knob();
        k.handle(KnobEvent::Press, 0);
        assert_eq!(
            k.handle(KnobEvent::Turn(Dir::Right), 50),
            Some(Mode::Volume)
        );
        assert_eq!(k.injector.sent, [Action::VolumeUp]);
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(10_000), None);
    }

    #[test]
    fn late_second_press_counts_as_two_singles() {
        let mut k = knob();
        k.handle(KnobEvent::Press, 0);
        // tick was missed; the stale press still changes mode.
        assert_eq!(k.handle(KnobEvent::Press, 2 * W), Some(Mode::Volume));
        assert_eq!(k.tick(3 * W), Some(Mode::Zoom));
        assert!(k.injector.sent.is_empty());
    }

    #[test]
    fn single_enabled_mode_reports_no_change() {
        let s = ModeSettings {
            enabled: vec![Mode::Frame],
            ..ModeSettings::default()
        };
        let mut k = Knob::new(s, W, RecordingInjector::default());
        k.handle(KnobEvent::Press, 0);
        assert_eq!(k.tick(W), None);
        assert_eq!(k.mode(), Mode::Frame);
    }

    #[test]
    fn starts_in_given_mode_only_if_enabled() {
        assert_eq!(knob().with_mode(Mode::Zoom).mode(), Mode::Zoom);
        assert_eq!(knob().with_mode(Mode::Frame).mode(), Mode::Scroll);
    }

    #[test]
    fn set_mode_changes_and_reports() {
        let mut k = knob();
        assert_eq!(k.handle(KnobEvent::SetMode(Mode::Zoom), 0), Some(Mode::Zoom));
        assert_eq!(k.mode(), Mode::Zoom);
        assert_eq!(turn(&mut k, Dir::Right, 1), Action::CtrlWheel(120));
        assert_eq!(k.injector.sent.len(), 1);
    }

    #[test]
    fn set_mode_to_current_or_disabled_mode_is_no_change() {
        let mut k = knob();
        assert_eq!(k.handle(KnobEvent::SetMode(Mode::Scroll), 0), None);
        assert_eq!(k.handle(KnobEvent::SetMode(Mode::Frame), 1), None);
        assert_eq!(k.mode(), Mode::Scroll);
        assert!(k.injector.sent.is_empty());
    }

    #[test]
    fn set_mode_drops_pending_press() {
        let mut k = knob();
        k.handle(KnobEvent::Press, 0);
        assert_eq!(k.handle(KnobEvent::SetMode(Mode::Zoom), 10), Some(Mode::Zoom));
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(10_000), None);
        assert_eq!(k.mode(), Mode::Zoom);
        assert!(k.injector.sent.is_empty());
    }

    fn configure(enabled: Vec<Mode>, speed: u8, reverse: bool, window_ms: u64) -> KnobEvent {
        KnobEvent::Configure {
            settings: ModeSettings { enabled, scroll_speed: speed, reverse },
            window_ms,
        }
    }

    #[test]
    fn configure_new_order_changes_rotation() {
        let mut k = knob();
        let ev = configure(vec![Mode::Zoom, Mode::Scroll, Mode::Volume], 1, false, W);
        assert_eq!(k.handle(ev, 0), None);
        assert_eq!(k.mode(), Mode::Scroll);
        k.handle(KnobEvent::Press, 10);
        assert_eq!(k.tick(10 + W), Some(Mode::Volume));
        k.handle(KnobEvent::Press, 1000);
        assert_eq!(k.tick(1000 + W), Some(Mode::Zoom));
    }

    #[test]
    fn configure_disabling_current_mode_switches_and_reports() {
        let mut k = knob();
        let ev = configure(vec![Mode::Frame, Mode::Zoom], 1, false, W);
        assert_eq!(k.handle(ev, 0), Some(Mode::Frame));
        assert_eq!(k.mode(), Mode::Frame);
    }

    #[test]
    fn configure_changes_window() {
        let mut k = knob();
        k.handle(configure(ModeSettings::default().enabled, 1, false, 1000), 0);
        k.handle(KnobEvent::Press, 0);
        assert_eq!(k.deadline(), Some(1000));
        // 500 ms apart is a double press under the new window (mute), not two singles.
        assert_eq!(k.handle(KnobEvent::Press, 500), None);
        assert_eq!(k.injector.sent, [Action::VolumeMute]);
    }

    #[test]
    fn configure_drops_pending_press() {
        let mut k = knob();
        k.handle(KnobEvent::Press, 0);
        k.handle(configure(ModeSettings::default().enabled, 1, false, W), 10);
        assert_eq!(k.deadline(), None);
        assert_eq!(k.tick(10_000), None);
    }

    #[test]
    fn configure_changes_speed_and_reverse() {
        let mut k = knob();
        assert_eq!(turn(&mut k, Dir::Right, 0), Action::Wheel(-120));
        k.handle(configure(ModeSettings::default().enabled, 3, true, W), 1);
        let a = turn(&mut k, Dir::Right, 2);
        let Action::Wheel(d) = a else { panic!("{a:?}") };
        assert!(d > 0 && d.abs() > 120, "{d}");
    }

    #[test]
    fn relay_forwards_then_reports_close() {
        let (hook_tx, hook_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel();
        let (closed_tx, closed_rx) = mpsc::channel();
        let join = relay(hook_rx, tx, move || closed_tx.send(()).unwrap()).unwrap();
        let long = Duration::from_secs(5);

        hook_tx.send(KnobEvent::Press).unwrap();
        assert_eq!(rx.recv_timeout(long), Ok(KnobEvent::Press));
        assert!(closed_rx.try_recv().is_err());

        drop(hook_tx);
        assert_eq!(closed_rx.recv_timeout(long), Ok(()));
        join.join().unwrap();
        // The relay's sender is gone, so the worker side sees the close too.
        assert!(rx.recv_timeout(long).is_err());
    }

    struct FailingInjector(usize);

    impl Injector for FailingInjector {
        fn send(&mut self, _: Action) -> io::Result<()> {
            self.0 += 1;
            Err(io::Error::other("boom"))
        }
    }

    #[test]
    fn injection_error_is_swallowed() {
        let mut k = Knob::new(ModeSettings::default(), W, FailingInjector(0));
        assert_eq!(k.handle(KnobEvent::Turn(Dir::Right), 0), None);
        k.handle(KnobEvent::Press, 10);
        k.handle(KnobEvent::Press, 20); // mute, fails too
        k.handle(KnobEvent::Press, 1000);
        assert_eq!(
            k.handle(KnobEvent::Turn(Dir::Left), 1010),
            Some(Mode::Volume)
        );
        assert_eq!(k.injector.0, 3);
    }

    /// Forwards every action over a channel so the thread test can see it.
    struct ChannelInjector(mpsc::Sender<Action>);

    impl Injector for ChannelInjector {
        fn send(&mut self, a: Action) -> io::Result<()> {
            self.0.send(a).map_err(io::Error::other)
        }
    }

    #[test]
    fn spawned_worker_times_press_and_stops_on_close() {
        let (tx, rx) = mpsc::channel();
        let (act_tx, act_rx) = mpsc::channel();
        let (mode_tx, mode_rx) = mpsc::channel();
        let k = Knob::new(ModeSettings::default(), 20, ChannelInjector(act_tx));
        let join = spawn(rx, k, move |m| mode_tx.send(m).unwrap()).unwrap();
        let long = Duration::from_secs(5);

        // Lone press: the worker wakes at the deadline without further events.
        tx.send(KnobEvent::Press).unwrap();
        assert_eq!(mode_rx.recv_timeout(long), Ok(Mode::Volume));
        tx.send(KnobEvent::Turn(Dir::Right)).unwrap();
        assert_eq!(act_rx.recv_timeout(long), Ok(Action::VolumeUp));

        // A menu choice is reported like a press; the same mode again is not.
        tx.send(KnobEvent::SetMode(Mode::Zoom)).unwrap();
        assert_eq!(mode_rx.recv_timeout(long), Ok(Mode::Zoom));
        tx.send(KnobEvent::SetMode(Mode::Zoom)).unwrap();
        tx.send(KnobEvent::Turn(Dir::Right)).unwrap();
        assert_eq!(act_rx.recv_timeout(long), Ok(Action::CtrlWheel(120)));
        assert!(mode_rx.try_recv().is_err());

        drop(tx);
        join.join().unwrap();
    }
}
