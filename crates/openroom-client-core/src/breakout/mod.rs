//! Breakout rooms: the pure client-side rules and the transition barrier.
//!
//! Nothing here knows about a socket, a window or a media pipeline. The
//! desktop and the web client both walk the same sequence — drain the old
//! room completely, wait a short anti-herd jitter, then join the target — and
//! this module is where that sequence is pinned so it cannot be skipped by a
//! UI bug.

pub mod assign;
pub mod transition;

pub use assign::{
    AssignError, ParticipantId, assign_auto, assign_auto_seeded, manual_assignments,
    shuffled_order, validate_manual,
};
pub use transition::{
    BROADCAST_TOAST_MS, HelpAlert, HelpQueue, MAX_HELP_QUEUE, TimerTone, TransitionAction,
    TransitionBarrier, TransitionDeduplicator, TransitionPhase, TransitionTarget, countdown_tone,
    format_mmss, is_countdown_warning, toast_alive,
};
