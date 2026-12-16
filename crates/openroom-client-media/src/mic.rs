//! When this client's microphone is allowed to send: self-mute and host-mute.
//!
//! The two are opposite for the participant (ADR-0018): one is a choice, the
//! other is a rule. `mic_muted` on the wire cannot tell them apart — the roster
//! carries `host_muted` beside it for exactly that reason — so the policy is a
//! value here, with the room's `mute_mode` deciding what a host mute *means*:
//!
//! - **strict** — the capture is forced down and the mic control is not the
//!   participant's until the host releases it. A self-unmute does **not** clear a
//!   host mute.
//! - **allow** — a host mute still forces the capture down (the media plane is
//!   the same), but a self-unmute clears it: the participant may talk again, and
//!   the host's mute is spent.
//!
//! This module is the policy only — no socket, no device — so both ends of the
//! rule are exercised on a virtual clock and the media thread and the UI read one
//! answer ([`MicPolicy::sending`]).
//!
//! **Compliance is not a courtesy.** The server gates a host-muted publisher's
//! audio on the media thread regardless (`openroom_media::sfu::MediaGate::gate_audio`),
//! so a client that ignored this message would send packets the SFU drops. Doing
//! it here as well means the microphone is actually off — no capture leaves the
//! machine — rather than only unheard.

/// The room's host-mute policy (ADR-0018), from `ServerMsg::Joined::mute_mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MicMode {
    /// A self-unmute clears a host mute.
    #[default]
    Allow,
    /// A host mute holds until the host releases it.
    Strict,
}

impl MicMode {
    /// Parse the wire word (`"strict"` / `"allow"`). Anything else is `Allow`,
    /// the room's default, because an unknown word must not become a rule the
    /// participant cannot escape.
    pub fn from_wire(s: &str) -> Self {
        match s {
            "strict" => Self::Strict,
            _ => Self::Allow,
        }
    }

    pub fn as_wire(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Allow => "allow",
        }
    }
}

/// This participant's microphone: what they chose and what the host imposed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicPolicy {
    mode: MicMode,
    self_muted: bool,
    host_muted: bool,
}

impl MicPolicy {
    /// An open microphone in an `allow` room — the room's own default before the
    /// `Joined` message arrives.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn mode(&self) -> MicMode {
        self.mode
    }

    pub fn self_muted(&self) -> bool {
        self.self_muted
    }

    pub fn host_muted(&self) -> bool {
        self.host_muted
    }

    /// Whether audio may leave the machine right now. False under either mute:
    /// a self-mute is the participant's choice, a host mute is the room's rule,
    /// and both silence the capture.
    pub fn sending(&self) -> bool {
        !self.self_muted && !self.host_muted
    }

    /// Whether the mic control belongs to the participant. Under a **strict**
    /// host mute it does not — the UI disables it until the host releases — while
    /// an `allow` room lets them unmute themselves.
    pub fn control_enabled(&self) -> bool {
        !self.host_muted || self.mode == MicMode::Allow
    }

    /// The room's mute policy, from `Joined`.
    pub fn on_joined(&mut self, mode: MicMode) {
        self.mode = mode;
    }

    /// A host muted or released this participant. A release restores the
    /// participant's *control*, not their microphone: the capture stays down and
    /// they unmute themselves (ADR-0018's consent rule). It lands as a self-mute
    /// the participant can lift, so `sending()` cannot become true from a host
    /// action alone — a host may silence someone, never speak for them.
    pub fn on_host_mute(&mut self, host_muted: bool, mode: MicMode) {
        if self.host_muted && !host_muted {
            // The rule that held the capture down has ended; leave the mic down.
            self.self_muted = true;
        }
        self.host_muted = host_muted;
        self.mode = mode;
    }

    /// The participant pressed the mic control.
    ///
    /// Unmuting in an `allow` room **clears a host mute** — that is the whole
    /// difference between the two modes. In a `strict` room it does not: the
    /// request is remembered as a self-mute state, but [`MicPolicy::sending`]
    /// stays false while the host mute holds.
    pub fn set_self_muted(&mut self, muted: bool) {
        self.self_muted = muted;
        if !muted && self.mode == MicMode::Allow {
            self.host_muted = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_open_mic_sends_and_a_self_mute_stops_it() {
        let mut mic = MicPolicy::new();
        assert!(mic.sending());
        mic.set_self_muted(true);
        assert!(!mic.sending());
        mic.set_self_muted(false);
        assert!(mic.sending());
    }

    #[test]
    fn a_host_mute_silences_the_capture_in_both_modes() {
        let mut strict = MicPolicy::new();
        strict.on_joined(MicMode::Strict);
        strict.on_host_mute(true, MicMode::Strict);
        assert!(!strict.sending());

        let mut allow = MicPolicy::new();
        allow.on_joined(MicMode::Allow);
        allow.on_host_mute(true, MicMode::Allow);
        assert!(!allow.sending());
    }

    #[test]
    fn an_allow_room_lets_a_self_unmute_clear_the_host_mute() {
        let mut mic = MicPolicy::new();
        mic.on_joined(MicMode::Allow);
        mic.on_host_mute(true, MicMode::Allow);
        assert!(!mic.host_muted() || mic.control_enabled());
        mic.set_self_muted(false);
        assert!(mic.sending(), "an allow room must let the participant talk");
        assert!(!mic.host_muted(), "the host mute was spent");
    }

    #[test]
    fn a_strict_room_holds_the_host_mute_until_the_host_releases_it() {
        let mut mic = MicPolicy::new();
        mic.on_joined(MicMode::Strict);
        mic.on_host_mute(true, MicMode::Strict);
        assert!(
            !mic.control_enabled(),
            "the control is not the participant's"
        );
        mic.set_self_muted(false);
        assert!(!mic.sending(), "strict holds until the host releases");
        assert!(mic.host_muted());
        // The host releasing restores the *control*, not the microphone: the
        // participant is left muted and unmutes themselves (ADR-0018).
        mic.on_host_mute(false, MicMode::Strict);
        assert!(mic.control_enabled());
        assert!(!mic.sending(), "a release does not open the mic");
        mic.set_self_muted(false);
        assert!(mic.sending(), "the participant's own unmute is what speaks");
    }

    #[test]
    fn a_host_release_never_opens_a_microphone_the_participant_did_not_open() {
        for mode in [MicMode::Allow, MicMode::Strict] {
            let mut mic = MicPolicy::new();
            mic.on_joined(mode);
            mic.on_host_mute(true, mode);
            assert!(
                !mic.sending(),
                "a host mute silences the capture ({mode:?})"
            );
            mic.on_host_mute(false, mode);
            assert!(
                !mic.sending(),
                "a host release is not an unmute button ({mode:?})"
            );
            mic.set_self_muted(false);
            assert!(
                mic.sending(),
                "the participant's own action is what speaks ({mode:?})"
            );
        }
    }

    #[test]
    fn a_self_mute_beats_a_strict_unmute_until_the_participant_speaks() {
        // The participant muted themselves before the host's rule arrived; a
        // host releasing the mute must not turn their microphone back on.
        let mut mic = MicPolicy::new();
        mic.on_joined(MicMode::Strict);
        mic.set_self_muted(true);
        mic.on_host_mute(true, MicMode::Strict);
        mic.on_host_mute(false, MicMode::Strict);
        assert!(!mic.sending(), "a host release is not an unmute button");
        mic.set_self_muted(false);
        assert!(mic.sending(), "the participant's own unmute is what speaks");
    }

    #[test]
    fn an_unknown_mode_word_is_allow_not_a_rule() {
        assert_eq!(MicMode::from_wire("strict"), MicMode::Strict);
        assert_eq!(MicMode::from_wire("allow"), MicMode::Allow);
        assert_eq!(MicMode::from_wire("nonsense"), MicMode::Allow);
        assert_eq!(MicMode::default().as_wire(), "allow");
    }
}
