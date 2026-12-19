//! REST bodies: what a client sends and what it gets back.
//!
//! These were `openroom-http`'s private structs until ADR-0023 gave the desktop
//! client the same dependency; the definitions moved here and the server
//! re-exports them, so the handlers did not change.

use serde::{Deserialize, Serialize};

// -- mode --------------------------------------------------------------------

/// `GET /api/mode` — what this deployment is, for a client that has not signed
/// in and will not: anonymous mode has no `/api/me` to probe, so "signed out"
/// cannot be inferred from a 404.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Mode {
    /// "anonymous" | "accounts"
    pub auth_mode: String,
    pub room_id: RoomIdRules,
    /// The domain's `DisplayName` cap, so a form can refuse what the server
    /// would refuse instead of round-tripping to be told.
    pub display_name_max: usize,
    /// The media host candidates this deployment hands out in SDP answers
    /// (`http.advertise`). Read-only information for a client or a diagnostic
    /// tool that wants to see where media will be offered; the client does not
    /// need it to connect.
    pub media_advertise: Vec<String>,
    /// The public page URL the invitation link is built on (`http.public_base_url`),
    /// or `null` to use the browser's own address bar.
    pub public_base_url: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RoomIdRules {
    pub min_len: usize,
    pub max_len: usize,
    pub require_all_classes: bool,
}

// -- screen share ----------------------------------------------------

/// Who may start a screen share in a room. The shipped default is
/// `All`: every participant may share, and the host/co-host may narrow it to
/// `HostOnly` at any time (mirroring lock/unlock). It rides the same room
/// state the roster does, so a client renders the right control without a
/// round-trip; the server enforces it regardless.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum SharePolicy {
    #[default]
    All,
    HostOnly,
}

impl SharePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::HostOnly => "host_only",
        }
    }
}

/// Which content a video m-line carries: the camera or the screen. It travels
/// beside the SDP offer in [`OfferBody::video_kinds`], in the same order as the
/// offer's `m=video` sections: the explicit tag intended to replace inferring a
/// slot from a mid's arithmetic once the media plane consumes it.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum VideoKind {
    Camera,
    Screen,
}

// -- accounts ----------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Credentials {
    pub user_id: String,
    pub password: String,
    #[serde(default)]
    pub display_name: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Me {
    pub user_id: String,
    pub display_name: String,
    pub plan: String,
    pub limits: LimitsDto,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LimitsDto {
    pub max_room_participants: u32,
    pub max_live_rooms_per_user: u32,
}

// -- rooms -------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CreateRoom {
    /// The ID the host typed. Validated and normalised by the domain under the
    /// deployment's policy; never generated for them.
    pub room_id: String,
    /// The host's display name. Free text; duplicates are allowed.
    pub display_name: String,
    #[serde(default)]
    pub passcode: String,
    /// "allow" (default) | "strict" — what a host mute means for the muted
    /// participant (ADR-0018). An unknown value is refused, not guessed.
    #[serde(default)]
    pub mute_mode: Option<String>,
}

/// What a client needs to act as the participant it just became. The token is
/// the one place a credential leaves the server, and it goes to its owner.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Issued {
    pub room_id: String,
    pub participant_id: String,
    pub token: String,
    pub has_passcode: bool,
    /// A breakout transition this credential must take. Present when a seated
    /// participant reconnects to the parent while its breakout is still open
    /// (the reconnect-affinity path): the client joins `target_room_id` with
    /// the token above and `transition_token` instead of staying here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<crate::breakout::TransitionGrant>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct JoinRoom {
    pub display_name: String,
    #[serde(default)]
    pub passcode: String,
    /// The credential this client already holds, when it is coming back: a
    /// refreshed tab, a reconnect, or a member whose removal it has not heard
    /// about yet (the third case is why it is presented at all).
    #[serde(default)]
    pub token: Option<String>,
    /// The short-lived grant a breakout move handed this client. Required to
    /// enter a breakout room; a grant naming another room is refused, so a
    /// stale token is an error rather than silently ignored. Additive: a
    /// client from before breakout rooms omits it and is admitted as always.
    #[serde(default)]
    pub transition_token: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct RoomStateDto {
    /// "active" | "ended"
    pub state: String,
    pub locked: bool,
    /// Unix seconds, when the plan set a deadline.
    pub ends_at: Option<u64>,
    /// "host" | "expired", once ended.
    pub ended_by: Option<String>,
    /// "strict" | "allow" (ADR-0018).
    pub mute_mode: String,
    /// Who may screen-share here. Optional on the way in so an older
    /// client (and a state body that predates the field) still parses.
    #[serde(default)]
    pub share_policy: SharePolicy,
    /// The participant currently sharing their screen, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presenter_id: Option<String>,
}

// -- roster ------------------------------------------------------------------

/// `GET /api/rooms/{id}/roster` — the seated members and their roles.
///
/// A subscriber needs this before it can offer: it names, in order, the
/// participants it wants media from, and the server answers one m-line per name.
/// The entries are the WebSocket's own [`RosterEntry`](crate::ws::RosterEntry),
/// so a reconnecting client and a live one describe a member identically.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Roster {
    pub members: Vec<crate::ws::RosterEntry>,
}

// -- moderation --------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct LockBody {
    pub locked: bool,
}

/// One participant, named. Used by mute, remove and allow-back alike.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TargetBody {
    pub participant_id: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct CoHostBody {
    pub participant_id: String,
    pub co_host: bool,
}

// -- media -------------------------------------------------------------------

/// The client's SDP offer. `kind` picks the session shape: one publisher
/// session ("pub") and one subscriber session ("sub") per client — the layout
/// the browser gate validated, and the one the desktop client uses.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct OfferBody {
    pub kind: String,
    /// str0m's `SdpOffer`, as produced by the client's `sdp_api`.
    pub sdp: serde_json::Value,
    /// Which participants a subscriber wants, **in the order it added m-lines**.
    ///
    /// The SFU answers one video m-line per entry, in this order, so this is
    /// what tells a client which mid is which participant. Omitted (old
    /// clients): the server falls back to roster order. A list the server
    /// cannot honour exactly is refused rather than trimmed — a silently
    /// dropped entry would shift every later m-line onto the wrong person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wanted: Option<Vec<String>>,
    /// The kind of each `m=video` section of `sdp`, in the offer's own order.
    /// The shipped clients send one `Camera` per participant (a subscriber one
    /// per wanted participant), so an absent or empty list means the same as a
    /// camera-only list: the shape that predates screen share. A screen share
    /// adds a second, `Screen`-tagged m-line, and the SFU reads this list to
    /// bind it: a subscriber must offer either one `Camera` per participant or
    /// a `Camera` then a `Screen` per participant (a whole number of
    /// `[Camera, Screen]` pairs), and any other shape is refused rather than
    /// allowed to bind a stream to the wrong tile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub video_kinds: Vec<VideoKind>,
}

/// Force a subscriber onto a layer (`q` or `h` — the SFU's rid names).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SwitchBody {
    /// The subscriber whose layer is forced.
    pub participant_id: String,
    /// `q` (low) or `h` (high).
    pub to: String,
}

// -- screen share requests -------------------------------------------

/// `POST /api/rooms/{id}/share-policy` — a host or co-host narrows or reopens
/// who may share (`all` | `host_only`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SharePolicyBody {
    pub policy: SharePolicy,
}

/// `POST /api/rooms/{id}/stop-share` — end a screen share. The target is
/// `participant_id`; a presenter names themselves, a moderator names someone
/// else. The permission (self always; host any; co-host guests only) is the
/// domain's, not this body's.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct StopShareBody {
    pub participant_id: String,
}
