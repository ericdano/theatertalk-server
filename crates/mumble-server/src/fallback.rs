//! Moving a client whose UDP voice loses packets onto TCP.
//!
//! On a crowded Wi-Fi network some devices lose UDP voice packets in bursts
//! of a third of a second or so, which is heard as choppy audio. TCP
//! resends what is lost: a little more delay, but no gaps. Clients choose
//! for themselves whether to send voice over UDP or tunnel it over TCP.
//! TheaterTalk's client tunnels when its UDP pings go unanswered; Mumble's
//! when the server's ping replies say none of its UDP arrived. So while a
//! client is moved to TCP the server sends it voice over TCP, stops
//! answering its UDP pings and reports zero UDP packets received; after a
//! while it lets the client try UDP again.
//!
//! Each client ping (every few seconds) carries both counts: the client's
//! loss on what the server sends it, and the server's on what it receives.

use std::time::{Duration, Instant};

/// Loss is judged over at least this many packets (about two seconds of
/// speech), so a couple of lost pings do not count.
const MIN_WINDOW: u32 = 100;
/// How long a client stays on TCP the first time.
const FIRST_HOLD: Duration = Duration::from_secs(60);
/// The hold doubles each time a client goes back to TCP soon after
/// returning to UDP, up to this.
const MAX_HOLD: Duration = Duration::from_secs(600);
/// A client that has done well on UDP this long starts again at FIRST_HOLD.
const FORGET_AFTER: Duration = Duration::from_secs(600);

/// Cumulative packet counts for one direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub good: u32,
    pub lost: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change {
    None,
    /// Loss passed the threshold: voice goes over TCP until `for_` has passed.
    ToTcp { from_client: f32, to_client: f32, for_: Duration },
    /// The hold ended: the client may use UDP again.
    BackToUdp,
}

#[derive(Debug)]
pub struct LossWatch {
    /// Counts at the start of the current window.
    up_base: Counts,
    down_base: Counts,
    forced_until: Option<Instant>,
    hold: Duration,
    last_forced: Option<Instant>,
}

impl Default for LossWatch {
    fn default() -> Self {
        Self { up_base: Counts::default(), down_base: Counts::default(), forced_until: None, hold: FIRST_HOLD, last_forced: None }
    }
}

impl LossWatch {
    /// Whether the client is being kept on TCP.
    pub fn forced(&self) -> bool {
        self.forced_until.is_some()
    }

    /// Takes the counts from one client ping. `up` is what the server
    /// received from the client, `down` what the client received from the
    /// server. `threshold` is the loss fraction (0.05 for 5 %) that moves
    /// the client to TCP; 0 turns this off.
    pub fn update(&mut self, now: Instant, threshold: f32, up: Counts, down: Counts) -> Change {
        if let Some(until) = self.forced_until {
            self.up_base = up;
            self.down_base = down;
            if now >= until {
                self.forced_until = None;
                return Change::BackToUdp;
            }
            return Change::None;
        }
        // Counters restart when the client re-keys; start a fresh window.
        if up.good < self.up_base.good || down.good < self.down_base.good {
            self.up_base = up;
            self.down_base = down;
            return Change::None;
        }
        let from_client = loss(self.up_base, up);
        let to_client = loss(self.down_base, down);
        if from_client.is_some() {
            self.up_base = up;
        }
        if to_client.is_some() {
            self.down_base = down;
        }
        let (from_client, to_client) = (from_client.unwrap_or(0.0), to_client.unwrap_or(0.0));
        if threshold <= 0.0 || (from_client <= threshold && to_client <= threshold) {
            return Change::None;
        }
        self.hold = match self.last_forced {
            Some(t) if now.duration_since(t) < self.hold + FORGET_AFTER => (self.hold * 2).min(MAX_HOLD),
            _ => FIRST_HOLD,
        };
        self.last_forced = Some(now);
        self.forced_until = Some(now + self.hold);
        Change::ToTcp { from_client, to_client, for_: self.hold }
    }
}

/// The fraction lost since `base`, once the window holds enough packets.
fn loss(base: Counts, now: Counts) -> Option<f32> {
    let good = now.good.saturating_sub(base.good);
    // `lost` can shrink when a packet thought lost arrives late.
    let lost = now.lost.saturating_sub(base.lost);
    let total = good + lost;
    (total >= MIN_WINDOW).then_some(lost as f32 / total as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(good: u32, lost: u32) -> Counts {
        Counts { good, lost }
    }

    #[test]
    fn steady_udp_stays() {
        let mut w = LossWatch::default();
        let t = Instant::now();
        assert_eq!(w.update(t, 0.05, c(250, 2), c(250, 0)), Change::None);
        assert_eq!(w.update(t, 0.05, c(500, 4), c(500, 0)), Change::None);
        assert!(!w.forced());
    }

    #[test]
    fn burst_loss_from_client_moves_to_tcp_then_back() {
        // What the iPad did at the theater: 16 lost in a 5-second window.
        let mut w = LossWatch::default();
        let t = Instant::now();
        let ch = w.update(t, 0.05, c(234, 16), c(10, 0));
        assert!(matches!(ch, Change::ToTcp { for_, .. } if for_ == FIRST_HOLD), "{ch:?}");
        assert!(w.forced());
        assert_eq!(w.update(t + Duration::from_secs(30), 0.05, c(240, 16), c(10, 0)), Change::None);
        assert_eq!(w.update(t + FIRST_HOLD, 0.05, c(245, 16), c(10, 0)), Change::BackToUdp);
        assert!(!w.forced());
    }

    #[test]
    fn loss_to_client_counts_too() {
        let mut w = LossWatch::default();
        let ch = w.update(Instant::now(), 0.05, c(0, 0), c(180, 20));
        assert!(matches!(ch, Change::ToTcp { to_client, .. } if (to_client - 0.1).abs() < 1e-6), "{ch:?}");
    }

    #[test]
    fn small_windows_accumulate() {
        let mut w = LossWatch::default();
        let t = Instant::now();
        // 10 lost of 60: too few packets to judge yet.
        assert_eq!(w.update(t, 0.05, c(50, 10), c(0, 0)), Change::None);
        // Now 120 packets with 10 lost: judged together.
        assert!(matches!(w.update(t, 0.05, c(110, 10), c(0, 0)), Change::ToTcp { .. }));
    }

    #[test]
    fn zero_threshold_is_off() {
        let mut w = LossWatch::default();
        assert_eq!(w.update(Instant::now(), 0.0, c(100, 100), c(100, 100)), Change::None);
    }

    #[test]
    fn repeat_trips_hold_longer() {
        let mut w = LossWatch::default();
        let mut t = Instant::now();
        let mut good = 0;
        let mut holds = Vec::new();
        for _ in 0..6 {
            good += 200;
            if let Change::ToTcp { for_, .. } = w.update(t, 0.05, c(good, good / 10), c(0, 0)) {
                holds.push(for_.as_secs());
            }
            t += w.hold;
            assert_eq!(w.update(t, 0.05, c(good, good / 10), c(0, 0)), Change::BackToUdp);
        }
        assert_eq!(holds, [60, 120, 240, 480, 600, 600]);
        // A long good spell starts over.
        t += FORGET_AFTER + MAX_HOLD;
        assert!(matches!(w.update(t, 0.05, c(good + 200, good / 10 + 30), c(0, 0)), Change::ToTcp { for_, .. } if for_ == FIRST_HOLD));
    }
}
