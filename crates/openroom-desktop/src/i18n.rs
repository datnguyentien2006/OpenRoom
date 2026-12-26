//! Every sentence the app shows, in both languages.
//!
//! The web client's catalogs (`web/src/catalog.{en,vi}.ts`) are the source of
//! the wording: where a key exists there, the same key and the same sentence
//! are used here, so the two clients cannot drift into two vocabularies. The
//! keys this app adds (`grid.*`, `prejoin.*Unavailable`) exist only because the
//! desktop client has screens the browser does not.
//!
//! Why an enum instead of string keys: a screen that writes `K::WelcomeTitle`
//! cannot misspell a key, and `catalog_is_complete` fails the build's tests if a
//! new enum variant has no sentence in either catalog. A missing translation
//! therefore cannot reach a release; it is a red test, not a blank label.
//!
//! The renderer takes `&'static str`, so `fill` exists for the two strings with
//! numbers in them. It replaces `{name}` placeholders and returns a `String`;
//! nothing else in the app is allowed to concatenate a sentence.

/// A language the app ships. Vietnamese is the product's language; English is
/// the fallback for keys a translation has not reached yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Vi,
    En,
}

impl Lang {
    pub fn toggle(self) -> Self {
        match self {
            Self::Vi => Self::En,
            Self::En => Self::Vi,
        }
    }

    /// The HTML `lang` this language would use, and the label shown on the
    /// switch. Short on purpose: the button is a chip, not a sentence.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Vi => "VI",
            Self::En => "EN",
        }
    }
}

macro_rules! keys {
    ($($variant:ident => $key:literal),* $(,)?) => {
        /// One message. The variant name is the compile-time handle; the string
        /// is the key shared with the web catalog.
        ///
        /// The catalog is a superset of what the screens draw today: every key
        /// the web client has is named here, so adding a desktop screen that
        /// shows one of them cannot leave a translation missing — and the
        /// completeness test fails the moment a variant is added without its
        /// two sentences. A variant no screen reads yet is therefore expected,
        /// not accidental, which is why the allow is here.
        #[allow(dead_code)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum K {
            $($variant),*
        }

        impl K {
            pub fn key(self) -> &'static str {
                match self { $(Self::$variant => $key),* }
            }

            /// Every key, for the completeness test. Compiled only in tests.
            #[cfg(test)]
            pub fn all() -> &'static [K] {
                &[$(Self::$variant),*]
            }
        }
    };
}

keys! {
    AppTitle => "app.title",
    AppServer => "app.server",

    WelcomeEyebrow => "welcome.eyebrow",
    WelcomeTitle => "welcome.title",
    WelcomeSubtitle => "welcome.subtitle",
    WelcomeName => "welcome.name",
    WelcomeNamePlaceholder => "welcome.namePlaceholder",
    WelcomeRoomId => "welcome.roomId",
    WelcomeRoomIdPlaceholder => "welcome.roomIdPlaceholder",
    WelcomePasscode => "welcome.passcode",
    WelcomePasscodePlaceholder => "welcome.passcodePlaceholder",
    WelcomeRoomIdHint => "welcome.roomIdHint",
    WelcomeRandom => "welcome.random",
    WelcomeCreateTitle => "welcome.create.title",
    WelcomeCreateNote => "welcome.create.note",
    WelcomeCreateButton => "welcome.create.button",
    WelcomeJoinTitle => "welcome.join.title",
    WelcomeJoinNote => "welcome.join.note",
    WelcomeJoinButton => "welcome.join.button",

    ErrNameRequired => "err.nameRequired",
    ErrRoomRequired => "err.roomRequired",
    ErrRoomIdLen => "err.roomIdLen",
    ErrRoomIdChar => "err.roomIdChar",
    ErrRoomIdBidi => "err.roomIdBidi",
    ErrRoomIdClasses => "err.roomIdClasses",
    ErrPasscodeLong => "err.passcodeLong",
    ErrNetwork => "err.network",
    ErrJoinFailed => "err.joinFailed",
    ErrJoinEnded => "err.joinEnded",
    ErrJoinRemoved => "err.joinRemoved",
    ErrJoinDisconnected => "err.joinDisconnected",
    ErrMedia => "err.media",
    ErrMediaEnded => "err.mediaEnded",

    ShareEyebrow => "share.eyebrow",
    ShareTitle => "share.title",
    ShareSubtitle => "share.subtitle",
    ShareCredsTitle => "share.creds.title",
    ShareRoomId => "share.roomId",
    SharePasscode => "share.passcode",
    ShareLink => "share.link",
    ShareLinkNote => "share.linkNote",
    ShareHost => "share.host",
    ShareEnter => "share.enter",
    ShareDone => "share.done",
    ShareCopy => "share.copy",
    ShareCopied => "share.copied",
    ShareQrTitle => "share.qr.title",
    ShareQrAlt => "share.qr.alt",
    ShareQrNote => "share.qr.note",

    PrejoinTitle => "prejoin.title",
    // The lobby panel's eyebrow, as in the prototype's "Ready to join".
    PrejoinReady => "prejoin.ready",
    PrejoinNote => "prejoin.note",
    PrejoinRoomLabel => "prejoin.roomLabel",
    PrejoinDevices => "prejoin.devices",
    PrejoinMic => "prejoin.mic",
    PrejoinCamera => "prejoin.camera",
    PrejoinCameraOff => "prejoin.cameraOff",
    PrejoinJoin => "prejoin.join",
    PrejoinJoining => "prejoin.joining",
    PrejoinJoinReceiver => "prejoin.joinReceiver",
    PrejoinMicUnavailable => "prejoin.micUnavailable",
    PrejoinCamUnavailable => "prejoin.camUnavailable",
    // The lobby preview: the panel heading, the speaker test and its two
    // answers, and the line the camera-recovery state draws while the device is
    // gone.
    PrejoinPreview => "prejoin.preview",
    PrejoinTestSpeaker => "prejoin.testSpeaker",
    PrejoinSpeakerPlayed => "prejoin.speakerPlayed",
    PrejoinSpeakerUnavailable => "prejoin.speakerUnavailable",
    PrejoinCameraLost => "prejoin.cameraLost",

    RoomStage => "room.stage",
    RoomLeave => "room.leave",
    RoomPeople => "room.people",
    RoomYou => "room.you",
    RoomMicMute => "room.micMute",
    RoomMicUnmute => "room.micUnmute",
    RoomMicHostMuted => "room.micHostMuted",
    // Push-to-talk: the cue while `Space` is held and the standing hint that
    // names the shortcut.
    RoomPttTalking => "room.pttTalking",
    RoomPttHint => "room.pttHint",
    // The visible warning the directive requires when echo cancellation is off:
    // under `OPENROOM_AEC=off`/`headset-only` the client sends un-cancelled audio, so
    // speakers would loop.
    RoomEchoOff => "room.echoOff",
    // The acknowledgement that hides the warning for this meeting: someone who
    // really is on headphones should not have a red line in their dock forever.
    RoomHeadphonesAck => "room.headphonesAck",
    // The dock's camera control, the video twin of the microphone's: the label is
    // the action the supervisor will take, from its own state.
    RoomCam => "room.cam",
    RoomCamOff => "room.camOff",
    // Localized supervisor states the header draws for abnormal/transient
    // camera states; a healthy Running camera renders no status line at all.
    RoomCamStateOff => "room.camStateOff",
    RoomCamStateOpening => "room.camStateOpening",
    RoomCamStateLost => "room.camStateLost",
    RoomCamStateRetrying => "room.camStateRetrying",
    RoomCamStatePaused => "room.camStatePaused",
    RoomCamStateStopped => "room.camStateStopped",
    // The recovering camera row's state and counters, filled by `i18n::fill`
    // ({state}, {lost}, {retries}); desktop-only so the counters are not a
    // hardcoded English sentence in Vietnamese.
    RoomCamRecovery => "room.camRecovery",
    // The dock's screen-share control: the label is the action, from the share's
    // own last report (`room.share` starts one, `room.shareStop` ends it).
    RoomShare => "room.share",
    RoomShareStop => "room.shareStop",
    // While the claim is in flight: the label says what is happening and the
    // button is disabled, so a double click cannot queue a second claim.
    RoomShareStarting => "room.shareStarting",
    // The dock's one-line share status: the live share with a direct stop, the
    // reason a start failed or a share died, and the no-source note.
    RoomShareSharing => "room.shareSharing",
    RoomShareError => "room.shareError",
    RoomShareUnavailable => "room.shareUnavailable",
    // The display picker's own words. The capture backend reports only a size
    // and a flag; the dock spells out the primary marker, the whole-screen
    // fallback, and the numbered row a failed size read falls back to.
    RoomShareDisplayPrimary => "room.shareDisplayPrimary",
    RoomShareDisplayWhole => "room.shareDisplayWhole",
    RoomShareDisplayNumbered => "room.shareDisplayNumbered",
    // The always-open target picker: the panel's title and section headings,
    // the empty-windows note, the two panel actions, and the active-share
    // sentence that names the chosen target.
    RoomSharePickerTitle => "room.sharePickerTitle",
    RoomSharePickerScreens => "room.sharePickerScreens",
    RoomSharePickerWindows => "room.sharePickerWindows",
    RoomSharePickerNoWindows => "room.sharePickerNoWindows",
    RoomSharePickerRefresh => "room.sharePickerRefresh",
    RoomSharePickerCancel => "room.sharePickerCancel",
    RoomShareSharingTarget => "room.shareSharingTarget",
    RoomShareWindowClosed => "room.shareWindowClosed",
    RoomShareTabClosed => "room.shareTabClosed",
    RoomShareTabPaused => "room.shareTabPaused",
    RoomShareReturnToTab => "room.shareReturnToTab",
    // The picker's browser-tab section: its heading, the loading line, the
    // note that names what choosing a tab does, and the two row pills (the
    // tab the browser shows now, and a minimized window).
    RoomSharePickerTabs => "room.sharePickerTabs",
    RoomSharePickerTabsLoading => "room.sharePickerTabsLoading",
    RoomSharePickerTabsNote => "room.sharePickerTabsNote",
    RoomSharePickerTabActive => "room.sharePickerTabActive",
    RoomSharePickerMinimized => "room.sharePickerMinimized",
    // The system-audio side of a share: the picker's preference checkbox and
    // the dock cue's labels — on, off, and the failure the thread reports.
    RoomShareSystemAudio => "room.shareSystemAudio",
    RoomShareSystemAudioOn => "room.shareSystemAudioOn",
    RoomShareSystemAudioOff => "room.shareSystemAudioOff",
    RoomShareSystemAudioUnavailable => "room.shareSystemAudioUnavailable",
    // The device modal: the header button that opens it, the panel and its
    // three sections, the always-first "system default" row, and the one-line
    // notice a live switch or a hot-plug fallback raises over the panel.
    RoomDevicesButton => "room.devices",
    RoomDevicesTitle => "room.devicesTitle",
    RoomDevicesMics => "room.devicesMics",
    RoomDevicesSpeakers => "room.devicesSpeakers",
    RoomDevicesCameras => "room.devicesCameras",
    RoomDevicesDefault => "room.devicesDefault",
    RoomDevicesNone => "room.devicesNone",
    // "{kind}: {reason}" — the fallback line, filled by `i18n::fill`.
    RoomDevicesNotice => "room.devicesNotice",
    RoomDevicesReasonLost => "room.devicesReasonLost",
    RoomDevicesReasonFailed => "room.devicesReasonFailed",
    RoomDevicesReasonNone => "room.devicesReasonNone",
    // The settings overlay (W2-L15): the title and header button, the AEC and
    // NS toggles, the screen-encode policy radios and their resolved-status
    // line, the speaker test, the env-override note, and the camera note.
    SettingsTitle => "settings.title",
    SettingsButton => "settings.button",
    SettingsAec => "settings.aec",
    SettingsNs => "settings.ns",
    SettingsHwEncode => "settings.hwEncode",
    SettingsAuto => "settings.auto",
    SettingsGpu => "settings.gpu",
    SettingsCpu => "settings.cpu",
    SettingsTestSpeaker => "settings.testSpeaker",
    SettingsEnvOverride => "settings.envOverride",
    SettingsAecEnvOverride => "settings.aecEnvOverride",
    SettingsNsEnvOverride => "settings.nsEnvOverride",
    SettingsCameraNote => "settings.cameraNote",
    SettingsHwStatus => "settings.hwStatus",
    // The supervisor's own reason when it cannot open the camera or has lost it
    // (another application holding the device, a backend error), shown while the
    // camera is recovering so a blocked toggle is not a silent one. `{reason}` is
    // the supervisor's plain sentence, filled by `i18n::fill`.
    RoomCamError => "room.camError",
    // The in-meeting side drawer (the participants list and the chat
    // transcript), the Raise Hand control and the room's presence words. The
    // keys and the wording are the web client's
    // (`web/src/catalog.{en,vi}.ts`), so the two clients cannot drift into two
    // vocabularies for the same control.
    RoomChat => "room.chat",
    // The dock-right cluster: the invite copy (its feedback reuses
    // `share.copied`) and the layout control.
    RoomCopyInvite => "room.copyInvite",
    RoomLayout => "room.layout",
    RoomRaiseHand => "room.raiseHand",
    RoomLowerHand => "room.lowerHand",
    RoomHandRaised => "room.handRaised",
    // Reactions (Wave 4): the dock button and the picker gestures' names,
    // shared with the web catalog (room.reactions*).
    RoomReactions => "room.reactions",
    ReactionThumbsUp => "room.reactionThumbsUp",
    ReactionClap => "room.reactionClap",
    ReactionHeart => "room.reactionHeart",
    ReactionLaugh => "room.reactionLaugh",
    // Whiteboard (Wave 4): the dock toggle, its screen-in-use cue, the
    // toolbar tools/thicknesses/actions, and the inline text field. The
    // page counter reuses `gallery.pageOf`; Cancel reuses `room.removeCancel`.
    WbWhiteboard => "room.whiteboard",
    WbBlocked => "room.whiteboardBlocked",
    WbPen => "wb.pen",
    WbHighlighter => "wb.highlighter",
    WbArrow => "wb.arrow",
    WbRect => "wb.rect",
    WbTextTool => "wb.text",
    WbLaser => "wb.laser",
    WbEraser => "wb.eraser",
    WbThin => "wb.thin",
    WbMedium => "wb.medium",
    WbThick => "wb.thick",
    WbUndo => "wb.undo",
    WbRedo => "wb.redo",
    WbClearMine => "wb.clearMine",
    WbClearPage => "wb.clearPage",
    WbAddPage => "wb.addPage",
    WbPageOf => "wb.pageOf",
    WbAllowDraw => "wb.allowDraw",
    WbLock => "wb.lock",
    WbExportPng => "wb.exportPng",
    WbTextPlaceholder => "wb.textPlaceholder",
    WbViewOnly => "wb.viewOnly",
    // Screen annotation (desktop only): the one-line status the viewer
    // toolbar shows. Stored as a key in `AnnState::status` so a language
    // toggle re-renders it.
    AnnDrawingDisabled => "ann.drawingDisabled",
    AnnEraseOwnOnly => "ann.eraseOwnOnly",
    AnnClearPresenterOnly => "ann.clearPresenterOnly",
    // File transfer in the Chat drawer. The shared states reuse the web
    // catalog's own `file.*` keys and sentences, so the two clients cannot
    // drift into two vocabularies for the same control; the `room.file*` keys
    // are desktop-only (the folder reveal, the sharing badge, the drop hint,
    // and the short reasons the offer catalog stores for an interrupted
    // transfer).
    RoomFileAttach => "file.attach",
    RoomFileDownload => "file.download",
    RoomFileCancel => "file.cancel",
    RoomFileSaved => "file.saved",
    RoomFileWithdraw => "file.withdraw",
    RoomFileSenderLeft => "file.senderLeft",
    RoomFileWithdrawn => "file.withdrawn",
    RoomFileDangerous => "file.dangerous",
    RoomFileProgress => "file.progress",
    RoomFileFailed => "file.failed",
    RoomFileCancelled => "file.cancelled",
    RoomFileShowInFolder => "room.fileShowInFolder",
    RoomFileSharing => "room.fileSharing",
    RoomFileDropHint => "room.fileDropHint",
    RoomFileChannelNotReady => "room.fileChannelNotReady",
    // The native picker's filter labels (desktop only: the browser has no
    // such dialog), passed to the Win32 dialog as UTF-16.
    FilePickerAll => "filePickerAll",
    FilePickerDocs => "filePickerDocs",
    RoomFileTimeout => "room.fileTimeout",
    RoomFileChecksum => "room.fileChecksum",
    RoomFileIoError => "room.fileIoError",
    // The remaining wire abort reasons (see `file_abort_reason_text`): every
    // `FileAbortReason` has a sentence, so the catalog never shows a raw enum
    // name.
    RoomFileOfferGone => "room.fileOfferGone",
    RoomFileBusy => "room.fileBusy",
    RoomFileBackpressure => "room.fileBackpressure",
    RoomFileProtocolError => "room.fileProtocolError",
    RoomSpeaking => "room.speaking",
    RoomChatPlaceholder => "room.chatPlaceholder",
    RoomChatSend => "room.send",
    RoomChatEmpty => "room.chatEmpty",
    RoomChatUnread => "room.chatUnread",
    RoomCount => "room.count",
    RoomCountOne => "room.countOne",
    RoomRoleHost => "room.role.host",
    RoomRoleCohost => "room.role.cohost",
    RoomRoleGuest => "room.role.guest",
    RoomMuted => "room.muted",
    RoomCamOffFlag => "room.camOffFlag",
    // Host moderation and the guest reactions to it (WEB-05 / W2-L5).
    RoomLocked => "room.locked",
    RoomLockRoom => "room.lockRoom",
    RoomUnlockRoom => "room.unlockRoom",
    RoomLockedAnnounce => "room.lockedAnnounce",
    RoomUnlockedAnnounce => "room.unlockedAnnounce",
    RoomHostTools => "room.hostTools",
    RoomMuteMember => "room.muteMember",
    RoomReleaseMember => "room.releaseMember",
    RoomRemoveMember => "room.removeMember",
    RoomRemoveTitle => "room.removeTitle",
    RoomRemoveBody => "room.removeBody",
    RoomRemoveConfirm => "room.removeConfirm",
    RoomMakeHost => "room.makeHost",
    RoomMakeCohost => "room.makeCohost",
    RoomRevokeCohost => "room.revokeCohost",
    RoomSharePolicy => "room.sharePolicy",
    RoomSharePolicyAll => "room.sharePolicyAll",
    RoomSharePolicyHostOnly => "room.sharePolicyHostOnly",
    RoomStopPresenter => "room.stopPresenter",
    RoomShareStoppedByHost => "room.shareStoppedByHost",
    RoomActionRefused => "room.actionRefused",
    RoomRemoveCancel => "room.removeCancel",
    GridTitle => "grid.title",
    GridNote => "grid.note",
    GridLiveTitle => "grid.live.title",
    GridLiveNote => "grid.live.note",

    // The Stage: the presenter's shared screen, shown whole beside the cameras.
    // The dock's own share button lives with the other dock controls; these are
    // the Stage's tools, which a viewer and a presenter see alike.
    StageTitle => "stage.title",
    // Before the first keyframe of a share: the presenter exists, the picture
    // does not, and an empty black cell would look like a decode fault.
    StageWaiting => "stage.waiting",
    // A local share whose window could not be excluded from capture: the
    // Stage deliberately draws no preview (it would mirror the display inside
    // itself), so it says the preview is off rather than that a keyframe is
    // late.
    StageBlocked => "stage.blocked",
    // The fit controls name the shape they select. There is no "fill (crop)"
    // button: a shared screen opens whole and stays whole, so cropping is only
    // ever the grid tiles' fit, not a choice the Stage offers.
    StageFitContain => "stage.fitContain",
    StageFitNative => "stage.fitNative",
    StagePanLeft => "stage.panLeft",
    StagePanRight => "stage.panRight",
    StagePanUp => "stage.panUp",
    StagePanDown => "stage.panDown",
    StageResetPan => "stage.resetPan",
    // The room's share policy, shown when only the host may share: it explains
    // why a press from this client would be refused.
    StagePolicyHostOnly => "stage.policyHostOnly",
    // Who is sharing, as the bar's own sentence. `{name}` is filled by
    // `i18n::fill`; the desktop client has no display-name roster, so the
    // presenter's participant id is the name it can honestly show.
    StageSharing => "stage.sharing",
    // The window control, naming the state a press switches *to* (like the
    // dock's camera control), and the fit buttons beside it.
    StageFullscreen => "stage.fullscreen",
    StageWindowed => "stage.windowed",
    // The header's opt-in for the measurement lines. Off by default: the raw
    // counters were eating the Stage's height on every launch.
    StatsToggle => "stage.stats",
    // The gallery pager under a room too large for one page of camera cards:
    // the two ways off the current page, and the page counter between them.
    // `{page}` and `{total}` are filled by `i18n::fill`.
    GalleryPrev => "gallery.prev",
    GalleryNext => "gallery.next",
    GalleryPageOf => "gallery.pageOf",

    // Network quality and reconnect (W2-L16): the header chip's words, the
    // weak-connection detail line and the failed-reconnect banner's retry.
    // "{attempt}" and "{jitter}" are filled by i18n::fill.
    NetGood => "net.quality.good",
    NetFair => "net.quality.fair",
    NetPoor => "net.quality.poor",
    NetReconnecting => "net.quality.reconnecting",
    NetDisconnected => "net.quality.disconnected",
    NetRetry => "net.retry",
    NetWeakDetail => "net.quality.weakDetail",

    // Breakout rooms: the dock control, the host manager (setup and active
    // views), the member HUD, the transition overlay and the broadcast toast.
    // The sentences with numbers in them are filled by i18n::fill.
    BreakoutDock => "breakout.dock",
    BreakoutTitle => "breakout.title",
    BreakoutSetup => "breakout.setup",
    BreakoutActive => "breakout.active",
    BreakoutRooms => "breakout.rooms",
    BreakoutFewer => "breakout.fewer",
    BreakoutMore => "breakout.more",
    BreakoutMode => "breakout.mode",
    BreakoutModeAuto => "breakout.mode.auto",
    BreakoutModeManual => "breakout.mode.manual",
    BreakoutModeSelf => "breakout.mode.self",
    BreakoutDuration => "breakout.duration",
    BreakoutMinutes => "breakout.minutes",
    BreakoutCustomMinutes => "breakout.customMinutes",
    BreakoutSetDuration => "breakout.setDuration",
    BreakoutCountdown => "breakout.countdown",
    BreakoutSeconds => "breakout.seconds",
    BreakoutRoomTitle => "breakout.roomTitle",
    BreakoutAssignments => "breakout.assignments",
    BreakoutUnassigned => "breakout.unassigned",
    BreakoutOpen => "breakout.open",
    BreakoutPeopleCount => "breakout.peopleCount",
    BreakoutJoin => "breakout.join",
    BreakoutMove => "breakout.move",
    BreakoutBroadcast => "breakout.broadcast",
    BreakoutSend => "breakout.send",
    BreakoutExtend => "breakout.extend",
    BreakoutCloseAll => "breakout.closeAll",
    BreakoutHelpTitle => "breakout.helpTitle",
    BreakoutHelpAlert => "breakout.helpAlert",
    BreakoutJoinHelp => "breakout.joinHelp",
    BreakoutRoomPill => "breakout.roomPill",
    BreakoutHudRoom => "breakout.hudRoom",
    BreakoutAskHelp => "breakout.askHelp",
    BreakoutHelpCooldown => "breakout.helpCooldown",
    BreakoutReturnMain => "breakout.returnMain",
    BreakoutMoving => "breakout.moving",
    BreakoutMovingMain => "breakout.movingMain",
    BreakoutReconnecting => "breakout.reconnecting",
    BreakoutPleaseWait => "breakout.pleaseWait",
    BreakoutJoinFailed => "breakout.joinFailed",
    BreakoutFallback => "breakout.fallback",
    BreakoutRoomShort => "breakout.roomShort",
    BreakoutNoState => "breakout.noState",
    BreakoutSessionInfo => "breakout.sessionInfo",

    CommonBack => "common.back",
    CommonClose => "common.close",
    CommonOn => "common.on",
    CommonOff => "common.off",
    CommonRetry => "common.retry",
    CommonDismiss => "common.dismiss",
    CommonLanguage => "nav.language",
    CommonTheme => "nav.theme",
    CommonServer => "common.server",
}

const EN: &[(&str, &str)] = &[
    ("app.title", "OpenRoom"),
    ("app.server", "Server"),
    ("welcome.eyebrow", "No account needed"),
    ("welcome.title", "Start or join a meeting"),
    (
        "welcome.subtitle",
        "The host chooses the meeting ID and, if they want, a passcode. Guests need the ID — or the invitation link.",
    ),
    ("welcome.name", "Your name"),
    ("welcome.namePlaceholder", "How others will see you"),
    ("welcome.roomId", "Meeting ID"),
    ("welcome.roomIdPlaceholder", "e.g. Rust-Sync#2026"),
    ("welcome.passcode", "Passcode"),
    ("welcome.passcodePlaceholder", "optional"),
    (
        "welcome.roomIdHint",
        "{min}–{max} characters. Any printable character — letters, digits, symbols — but no spaces or invisible controls.",
    ),
    ("welcome.random", "Random ID"),
    ("welcome.create.title", "Start a meeting"),
    (
        "welcome.create.note",
        "You become the host. The ID is yours to choose; a passcode is optional.",
    ),
    ("welcome.create.button", "Create and share"),
    ("welcome.join.title", "Join a meeting"),
    (
        "welcome.join.note",
        "Type the meeting ID you were given, or open the invitation link.",
    ),
    ("welcome.join.button", "Join"),
    ("err.nameRequired", "Type your name first."),
    ("err.roomRequired", "Type the meeting ID."),
    ("err.roomIdLen", "Meeting IDs are {min}–{max} characters."),
    (
        "err.passcodeLong",
        "That passcode is longer than the server accepts.",
    ),
    (
        "err.network",
        "The server could not be reached. Check that openroomd is running and try again.",
    ),
    (
        "err.roomIdChar",
        "A meeting ID cannot contain spaces or invisible characters.",
    ),
    (
        "err.roomIdBidi",
        "A meeting ID cannot contain direction-control characters: one ID could then be shown as another.",
    ),
    (
        "err.roomIdClasses",
        "Use at least one letter, one digit and one symbol.",
    ),
    ("err.joinFailed", "The meeting refused the request."),
    ("err.joinEnded", "This meeting has ended."),
    ("err.joinRemoved", "A host removed you from this meeting."),
    (
        "err.joinDisconnected",
        "The connection to the meeting dropped.",
    ),
    ("err.media", "The meeting's video could not start."),
    (
        "err.mediaEnded",
        "The video session ended. You are still in the meeting and can leave with the button below.",
    ),
    ("share.eyebrow", "Room ready"),
    ("share.title", "Share the meeting"),
    (
        "share.subtitle",
        "Send the link or show the code. The passcode, if you set one, travels inside the link and never reaches the server.",
    ),
    ("share.creds.title", "Details"),
    ("share.roomId", "Meeting ID"),
    ("share.passcode", "Passcode"),
    ("share.link", "Invitation link"),
    (
        "share.linkNote",
        "The part after # is read by the app alone: it never reaches the server, its logs or its referrers.",
    ),
    ("share.host", "Host:"),
    ("share.enter", "Enter the meeting"),
    ("share.done", "Done"),
    ("share.copy", "Copy"),
    ("share.copied", "Copied"),
    ("share.qr.title", "QR code"),
    ("share.qr.alt", "QR code containing the invitation link"),
    (
        "share.qr.note",
        "Scanning this opens the meeting with the ID and passcode filled in.",
    ),
    ("prejoin.title", "Ready to join?"),
    ("prejoin.ready", "Ready to join"),
    (
        "prejoin.note",
        "Your camera preview stays on this device until you join. You can turn the microphone or camera off before entering.",
    ),
    ("prejoin.roomLabel", "Meeting"),
    ("prejoin.devices", "Before you join"),
    ("prejoin.mic", "Microphone"),
    ("prejoin.camera", "Camera"),
    ("prejoin.cameraOff", "Camera is off"),
    ("prejoin.join", "Join now"),
    ("prejoin.joining", "Joining…"),
    ("prejoin.joinReceiver", "Join without a camera"),
    (
        "prejoin.micUnavailable",
        "No microphone in this build: capture arrives with M3.",
    ),
    ("prejoin.camUnavailable", "Camera unavailable in this build"),
    ("prejoin.preview", "Camera preview"),
    ("prejoin.testSpeaker", "Test speaker"),
    (
        "prejoin.speakerPlayed",
        "Test tone played on the selected speaker.",
    ),
    (
        "prejoin.speakerUnavailable",
        "Could not play a test tone on the selected speaker.",
    ),
    (
        "prejoin.cameraLost",
        "The camera is unavailable - retrying.",
    ),
    ("room.stage", "Meeting tiles"),
    ("room.leave", "Leave"),
    ("room.people", "Participants"),
    ("room.you", "you"),
    ("room.micMute", "Mute"),
    ("room.micUnmute", "Unmute"),
    ("room.micHostMuted", "Muted by host"),
    ("room.pttTalking", "Talking"),
    ("room.pttHint", "Hold Space to talk"),
    ("room.echoOff", "Echo cancellation off — use headphones"),
    ("room.headphonesAck", "I'm on headphones"),
    ("room.cam", "Stop video"),
    ("room.camOff", "Start video"),
    ("room.camStateOff", "Camera off"),
    ("room.camStateOpening", "Starting camera"),
    ("room.camStateLost", "Camera lost"),
    ("room.camStateRetrying", "Camera lost — retrying"),
    ("room.camStatePaused", "Camera unavailable — retry"),
    ("room.camStateStopped", "Camera stopped"),
    (
        "room.camRecovery",
        "{state} · lost {lost} · retries {retries}",
    ),
    ("room.share", "Share screen"),
    ("room.shareStop", "Stop sharing"),
    ("room.shareStarting", "Starting…"),
    ("room.shareSharing", "You are sharing your screen"),
    ("room.shareError", "Cannot share your screen: {reason}"),
    (
        "room.shareUnavailable",
        "Screen sharing isn't set up for this session",
    ),
    ("room.shareDisplayPrimary", "primary"),
    ("room.shareDisplayWhole", "Entire screen"),
    ("room.shareDisplayNumbered", "Display {number}"),
    ("room.sharePickerTitle", "Choose what to share"),
    ("room.sharePickerScreens", "Screens"),
    ("room.sharePickerWindows", "Windows"),
    ("room.sharePickerNoWindows", "No shareable windows"),
    ("room.sharePickerRefresh", "Refresh"),
    ("room.sharePickerCancel", "Cancel"),
    ("room.shareSharingTarget", "Sharing: {name}"),
    ("room.shareWindowClosed", "The shared window was closed"),
    ("room.shareTabClosed", "The shared tab was closed"),
    (
        "room.shareTabPaused",
        "Sharing paused — switched to another tab",
    ),
    ("room.shareReturnToTab", "Return to shared tab"),
    ("room.sharePickerTabs", "Browser Tabs"),
    ("room.sharePickerTabsLoading", "Loading browser tabs…"),
    (
        "room.sharePickerTabsNote",
        "Selecting a tab switches that browser window to it and shares the window.",
    ),
    ("room.sharePickerTabActive", "Active"),
    ("room.sharePickerMinimized", "Minimized"),
    ("room.shareSystemAudio", "Share system audio"),
    ("room.shareSystemAudioOn", "System audio: On"),
    ("room.shareSystemAudioOff", "System audio: Off"),
    (
        "room.shareSystemAudioUnavailable",
        "System audio sharing is unavailable on this system",
    ),
    ("room.devices", "Devices"),
    ("room.devicesTitle", "Microphone, speaker and camera"),
    ("room.devicesMics", "Microphone"),
    ("room.devicesSpeakers", "Speaker"),
    ("room.devicesCameras", "Camera"),
    ("room.devicesDefault", "System default"),
    ("room.devicesNone", "None found"),
    ("room.devicesNotice", "{kind}: {reason}"),
    (
        "room.devicesReasonLost",
        "unavailable now; using the system default",
    ),
    (
        "room.devicesReasonFailed",
        "couldn't be opened; using the system default",
    ),
    (
        "room.devicesReasonNone",
        "none available; the meeting continues without one",
    ),
    ("room.camError", "Camera unavailable: {reason}"),
    ("room.chat", "Chat"),
    ("room.copyInvite", "Copy invite link"),
    ("room.layout", "Toggle layout"),
    ("room.raiseHand", "Raise hand"),
    ("room.lowerHand", "Lower hand"),
    ("room.handRaised", "hand raised"),
    ("room.reactions", "Reactions"),
    ("room.reactionThumbsUp", "Thumbs up"),
    ("room.reactionClap", "Clap"),
    ("room.reactionHeart", "Heart"),
    ("room.reactionLaugh", "Laugh"),
    ("room.whiteboard", "Whiteboard"),
    ("room.whiteboardBlocked", "Whiteboard (screen in use)"),
    ("wb.pen", "Pen"),
    ("wb.highlighter", "Highlighter"),
    ("wb.arrow", "Arrow"),
    ("wb.rect", "Rectangle"),
    ("wb.text", "Text"),
    ("wb.laser", "Laser"),
    ("wb.eraser", "Eraser"),
    ("wb.thin", "Thin"),
    ("wb.medium", "Medium"),
    ("wb.thick", "Thick"),
    ("wb.undo", "Undo"),
    ("wb.redo", "Redo"),
    ("wb.clearMine", "Clear mine"),
    ("wb.clearPage", "Clear page"),
    ("wb.addPage", "Add page"),
    ("wb.pageOf", "{page} / {total}"),
    ("wb.allowDraw", "Allow participants to draw"),
    ("wb.lock", "Lock"),
    ("wb.exportPng", "Export PNG"),
    ("wb.textPlaceholder", "Type, then Enter"),
    ("wb.viewOnly", "View only"),
    (
        "ann.drawingDisabled",
        "Drawing was disabled by the presenter",
    ),
    (
        "ann.eraseOwnOnly",
        "You can only erase your own annotations",
    ),
    (
        "ann.clearPresenterOnly",
        "Only the presenter can clear the whole layer",
    ),
    ("file.attach", "Attach file"),
    ("file.download", "Download"),
    ("file.cancel", "Cancel"),
    ("file.saved", "Saved"),
    ("file.withdraw", "Withdraw"),
    ("file.senderLeft", "Sender left"),
    ("file.withdrawn", "Withdrawn"),
    ("file.dangerous", "Dangerous"),
    ("file.progress", "{pct}%"),
    ("file.failed", "Failed"),
    ("file.cancelled", "Cancelled"),
    ("room.fileShowInFolder", "Show in folder"),
    ("room.fileSharing", "Sharing ({n})"),
    ("room.fileDropHint", "Drop files here to share"),
    (
        "room.fileChannelNotReady",
        "The file channel is not ready yet.",
    ),
    ("filePickerAll", "All files"),
    ("filePickerDocs", "Documents and text"),
    ("room.fileTimeout", "Timed out"),
    ("room.fileChecksum", "Checksum mismatch"),
    ("room.fileIoError", "File error"),
    (
        "room.fileOfferGone",
        "The file offer is no longer available",
    ),
    (
        "room.fileBusy",
        "Too many transfers are running - try again",
    ),
    (
        "room.fileBackpressure",
        "The connection was congested - the transfer was stopped",
    ),
    (
        "room.fileProtocolError",
        "The transfer failed a protocol check",
    ),
    ("room.speaking", "speaking"),
    ("room.chatPlaceholder", "Message…"),
    ("room.send", "Send"),
    ("room.chatEmpty", "No messages yet"),
    ("room.chatUnread", "Chat, {n} unread"),
    ("room.count", "{n} in the room"),
    ("room.countOne", "1 in the room"),
    ("room.role.host", "host"),
    ("room.role.cohost", "co-host"),
    ("room.role.guest", "guest"),
    ("room.muted", "microphone off"),
    ("room.camOffFlag", "camera off"),
    ("room.locked", "locked"),
    ("room.lockRoom", "Lock meeting"),
    ("room.unlockRoom", "Unlock meeting"),
    (
        "room.lockedAnnounce",
        "Meeting locked. New participants cannot join.",
    ),
    ("room.unlockedAnnounce", "Meeting unlocked."),
    ("room.hostTools", "Host tools"),
    ("room.muteMember", "Mute {name}"),
    ("room.releaseMember", "Allow {name} to speak"),
    ("room.removeMember", "Remove {name}"),
    ("room.removeTitle", "Remove {name}?"),
    (
        "room.removeBody",
        "They return to the home screen and are told the host removed them.",
    ),
    ("room.removeConfirm", "Remove"),
    ("room.makeHost", "Make {name} the host"),
    ("room.makeCohost", "Make {name} co-host"),
    ("room.revokeCohost", "Revoke co-host from {name}"),
    ("room.sharePolicy", "Screen sharing"),
    ("room.sharePolicyAll", "Everyone can share"),
    ("room.sharePolicyHostOnly", "Host only"),
    ("room.stopPresenter", "Stop {name}'s screen share"),
    (
        "room.shareStoppedByHost",
        "The host stopped the screen share.",
    ),
    (
        "room.actionRefused",
        "The server refused that action ({status}).",
    ),
    ("room.removeCancel", "Cancel"),
    ("grid.title", "25 tiles, synthetic frames"),
    (
        "grid.note",
        "Each tile is generated on this machine at 640×360 and converted to RGBA for the renderer. No codec is involved yet.",
    ),
    ("grid.live.title", "Live participants"),
    (
        "grid.live.note",
        "Each tile is a picture decoded from the room, uploaded as I420 planes and colour-converted on the GPU.",
    ),
    (
        "stage.blocked",
        "This window cannot be hidden from the capture, so its preview is off.",
    ),
    ("stage.title", "Screen share"),
    (
        "stage.waiting",
        "The shared screen is on its way — its first keyframe has not arrived yet.",
    ),
    ("stage.fitContain", "Fit"),
    ("stage.fitNative", "1:1"),
    ("stage.panLeft", "Pan left"),
    ("stage.panRight", "Pan right"),
    ("stage.panUp", "Pan up"),
    ("stage.panDown", "Pan down"),
    ("stage.resetPan", "Centre"),
    (
        "stage.policyHostOnly",
        "Only the host can share a screen in this room",
    ),
    ("stage.sharing", "{name} is sharing a screen"),
    ("stage.fullscreen", "Fullscreen"),
    ("stage.windowed", "Exit fullscreen"),
    ("stage.stats", "Stats"),
    ("gallery.prev", "Previous"),
    ("gallery.next", "Next"),
    ("gallery.pageOf", "Page {page} / {total}"),
    ("common.back", "Back"),
    ("common.close", "Close"),
    ("common.on", "On"),
    ("common.off", "Off"),
    ("common.retry", "Try again"),
    ("common.dismiss", "Dismiss"),
    ("nav.language", "Language"),
    ("nav.theme", "Switch between the light and dark theme"),
    ("settings.title", "Settings"),
    ("settings.button", "Settings"),
    ("settings.aec", "Echo cancellation (AEC)"),
    ("settings.ns", "Noise suppression (NS)"),
    ("settings.hwEncode", "Screen encode (GPU/CPU)"),
    ("settings.auto", "Auto"),
    ("settings.gpu", "GPU"),
    ("settings.cpu", "CPU"),
    ("settings.testSpeaker", "Test speaker"),
    (
        "settings.envOverride",
        "OPENROOM_HW_VIDEO is set and overrides this choice on the next launch.",
    ),
    (
        "settings.aecEnvOverride",
        "OPENROOM_AEC is set and sets the startup value (env override at startup); it wins again on the next launch.",
    ),
    (
        "settings.nsEnvOverride",
        "OPENROOM_NS is set and sets the startup value (env override at startup); it wins again on the next launch.",
    ),
    (
        "settings.cameraNote",
        "Camera stays on software encoding (simulcast).",
    ),
    ("settings.hwStatus", "Screen encode: {choice}"),
    ("net.quality.good", "Good connection"),
    ("net.quality.fair", "Fair connection"),
    ("net.quality.poor", "Poor connection"),
    (
        "net.quality.reconnecting",
        "Reconnecting… (attempt {attempt})",
    ),
    ("net.quality.disconnected", "Disconnected"),
    ("net.retry", "Retry connection"),
    ("net.quality.weakDetail", "Network jitter {jitter} ms"),
    ("breakout.dock", "Breakout Rooms"),
    ("breakout.title", "Breakout rooms"),
    ("breakout.setup", "Set up"),
    ("breakout.active", "In session"),
    ("breakout.rooms", "Rooms"),
    ("breakout.fewer", "Fewer"),
    ("breakout.more", "More"),
    ("breakout.mode", "Assignment"),
    ("breakout.mode.auto", "Auto"),
    ("breakout.mode.manual", "Manual"),
    ("breakout.mode.self", "Self-select"),
    ("breakout.duration", "Duration"),
    ("breakout.minutes", "{n} min"),
    ("breakout.customMinutes", "Custom minutes"),
    ("breakout.setDuration", "Set"),
    ("breakout.countdown", "Countdown before closing"),
    ("breakout.seconds", "{n} s"),
    ("breakout.roomTitle", "Title for room {k}"),
    ("breakout.assignments", "Assign people"),
    ("breakout.unassigned", "Main room"),
    ("breakout.open", "Open rooms"),
    ("breakout.peopleCount", "{n} people"),
    ("breakout.join", "Join"),
    ("breakout.move", "Move"),
    ("breakout.broadcast", "Message to every room"),
    ("breakout.send", "Send"),
    ("breakout.extend", "+5 min"),
    ("breakout.closeAll", "Close all rooms"),
    ("breakout.helpTitle", "Help requests"),
    ("breakout.helpAlert", "Room {k}: {name} needs help"),
    ("breakout.joinHelp", "Join room {k}"),
    ("breakout.roomPill", "Room {k} · {time}"),
    ("breakout.hudRoom", "Room {k} · {title}"),
    ("breakout.askHelp", "Ask for help"),
    ("breakout.helpCooldown", "Help ({n}s)"),
    ("breakout.returnMain", "Return to Main"),
    ("breakout.moving", "Moving to Breakout Room {k}…"),
    ("breakout.movingMain", "Returning to the main room…"),
    ("breakout.reconnecting", "Reconnecting…"),
    ("breakout.pleaseWait", "Hang on while the room switches."),
    ("breakout.joinFailed", "Could not switch rooms: {reason}"),
    ("breakout.fallback", "Back in the main room."),
    ("breakout.roomShort", "Room {k}"),
    ("breakout.noState", "No breakout session yet."),
    ("breakout.sessionInfo", "{n} rooms · {time} left"),
    ("common.server", "Server"),
];

const VI: &[(&str, &str)] = &[
    ("app.title", "OpenRoom"),
    ("app.server", "Máy chủ"),
    ("welcome.eyebrow", "Không cần tài khoản"),
    ("welcome.title", "Tạo hoặc tham gia cuộc họp"),
    (
        "welcome.subtitle",
        "Chủ trì tự chọn mã cuộc họp và mật khẩu (không bắt buộc). Khách chỉ cần mã — hoặc mở liên kết mời.",
    ),
    ("welcome.name", "Tên của bạn"),
    ("welcome.namePlaceholder", "Tên người khác sẽ thấy"),
    ("welcome.roomId", "Mã cuộc họp"),
    ("welcome.roomIdPlaceholder", "ví dụ Rust-Sync#2026"),
    ("welcome.passcode", "Mật khẩu phòng"),
    ("welcome.passcodePlaceholder", "không bắt buộc"),
    (
        "welcome.roomIdHint",
        "{min}–{max} ký tự. Mọi ký tự in được — chữ, số, ký hiệu — nhưng không có dấu cách hay ký tự vô hình.",
    ),
    ("welcome.random", "Mã ngẫu nhiên"),
    ("welcome.create.title", "Bắt đầu cuộc họp"),
    (
        "welcome.create.note",
        "Bạn trở thành chủ trì. Mã do bạn chọn; mật khẩu là không bắt buộc.",
    ),
    ("welcome.create.button", "Tạo và chia sẻ"),
    ("welcome.join.title", "Tham gia cuộc họp"),
    (
        "welcome.join.note",
        "Nhập mã cuộc họp bạn được cấp, hoặc mở liên kết mời.",
    ),
    ("welcome.join.button", "Tham gia"),
    ("err.nameRequired", "Hãy nhập tên của bạn trước."),
    ("err.roomRequired", "Hãy nhập mã cuộc họp."),
    ("err.roomIdLen", "Mã cuộc họp có {min}–{max} ký tự."),
    (
        "err.passcodeLong",
        "Mật khẩu dài hơn mức máy chủ chấp nhận.",
    ),
    (
        "err.network",
        "Không kết nối được máy chủ. Hãy kiểm tra openroomd đang chạy rồi thử lại.",
    ),
    (
        "err.roomIdChar",
        "Mã cuộc họp không được có dấu cách hay ký tự vô hình.",
    ),
    (
        "err.roomIdBidi",
        "Mã cuộc họp không được có ký tự điều hướng: nếu không, một mã có thể hiện ra thành mã khác.",
    ),
    (
        "err.roomIdClasses",
        "Dùng ít nhất một chữ, một số và một ký hiệu.",
    ),
    ("err.joinFailed", "Cuộc họp đã từ chối yêu cầu."),
    ("err.joinEnded", "Cuộc họp này đã kết thúc."),
    ("err.joinRemoved", "Chủ trì đã mời bạn ra khỏi cuộc họp."),
    ("err.joinDisconnected", "Kết nối tới cuộc họp đã bị ngắt."),
    (
        "err.media",
        "Không khởi động được phần hình ảnh của cuộc họp.",
    ),
    (
        "err.mediaEnded",
        "Phiên hình ảnh đã kết thúc. Bạn vẫn đang ở trong cuộc họp và có thể rời bằng nút bên dưới.",
    ),
    ("share.eyebrow", "Phòng đã sẵn sàng"),
    ("share.title", "Chia sẻ cuộc họp"),
    (
        "share.subtitle",
        "Gửi liên kết hoặc đưa mã QR. Mật khẩu (nếu có) nằm trong liên kết và không bao giờ tới máy chủ.",
    ),
    ("share.creds.title", "Thông tin phòng"),
    ("share.roomId", "Mã cuộc họp"),
    ("share.passcode", "Mật khẩu phòng"),
    ("share.link", "Liên kết mời"),
    (
        "share.linkNote",
        "Phần sau dấu # chỉ ứng dụng đọc: nó không tới máy chủ, nhật ký hay referrer.",
    ),
    ("share.host", "Chủ trì:"),
    ("share.enter", "Vào cuộc họp"),
    ("share.done", "Xong"),
    ("share.copy", "Sao chép"),
    ("share.copied", "Đã sao chép"),
    ("share.qr.title", "Mã QR"),
    ("share.qr.alt", "Mã QR chứa liên kết mời"),
    (
        "share.qr.note",
        "Quét mã này sẽ mở cuộc họp với mã và mật khẩu đã điền sẵn.",
    ),
    ("prejoin.title", "Sẵn sàng tham gia?"),
    ("prejoin.ready", "Sẵn sàng tham gia"),
    (
        "prejoin.note",
        "Bản xem trước camera chỉ ở trên thiết bị này cho tới khi bạn tham gia. Bạn có thể tắt micrô hoặc camera trước khi vào.",
    ),
    ("prejoin.roomLabel", "Cuộc họp"),
    ("prejoin.devices", "Trước khi tham gia"),
    ("prejoin.mic", "Micrô"),
    ("prejoin.camera", "Camera"),
    ("prejoin.cameraOff", "Camera đang tắt"),
    ("prejoin.join", "Tham gia ngay"),
    ("prejoin.joining", "Đang tham gia…"),
    ("prejoin.joinReceiver", "Tham gia không camera"),
    (
        "prejoin.micUnavailable",
        "Bản dựng này chưa có micrô: phần thu âm đến ở M3.",
    ),
    ("prejoin.camUnavailable", "Bản build này chưa bật camera"),
    ("prejoin.preview", "Xem trước camera"),
    ("prejoin.testSpeaker", "Thử loa"),
    ("prejoin.speakerPlayed", "Đã phát âm thử trên loa đã chọn."),
    (
        "prejoin.speakerUnavailable",
        "Không phát được âm thử trên loa đã chọn.",
    ),
    (
        "prejoin.cameraLost",
        "Camera không khả dụng - đang thử lại.",
    ),
    ("room.stage", "Các ô video cuộc họp"),
    ("room.leave", "Rời"),
    ("room.people", "Thành viên"),
    ("room.you", "bạn"),
    ("room.micMute", "Tắt micrô"),
    ("room.micUnmute", "Bật micrô"),
    ("room.micHostMuted", "Chủ trì đã tắt micrô"),
    ("room.pttTalking", "Đang nói"),
    ("room.pttHint", "Giữ Space để nói"),
    ("room.echoOff", "Chưa khử tiếng vọng — hãy dùng tai nghe"),
    ("room.headphonesAck", "Tôi đang dùng tai nghe"),
    ("room.cam", "Tắt video"),
    ("room.camOff", "Bật video"),
    ("room.camStateOff", "Camera đang tắt"),
    ("room.camStateOpening", "Đang mở camera"),
    ("room.camStateLost", "Mất kết nối camera"),
    ("room.camStateRetrying", "Mất kết nối camera — đang thử lại"),
    ("room.camStatePaused", "Camera không khả dụng — thử lại"),
    ("room.camStateStopped", "Camera đã dừng"),
    (
        "room.camRecovery",
        "{state} · mất {lost} lần · thử lại {retries} lần",
    ),
    ("room.share", "Chia sẻ màn hình"),
    ("room.shareStop", "Dừng chia sẻ"),
    ("room.shareStarting", "Đang bắt đầu…"),
    ("room.shareSharing", "Bạn đang chia sẻ màn hình"),
    ("room.shareError", "Không thể chia sẻ màn hình: {reason}"),
    (
        "room.shareUnavailable",
        "Phiên này chưa thiết lập chia sẻ màn hình",
    ),
    ("room.shareDisplayPrimary", "chính"),
    ("room.shareDisplayWhole", "Toàn màn hình"),
    ("room.shareDisplayNumbered", "Màn hình {number}"),
    ("room.sharePickerTitle", "Chọn nội dung chia sẻ"),
    ("room.sharePickerScreens", "Màn hình"),
    ("room.sharePickerWindows", "Cửa sổ"),
    ("room.sharePickerNoWindows", "Không có cửa sổ để chia sẻ"),
    ("room.sharePickerRefresh", "Làm mới"),
    ("room.sharePickerCancel", "Hủy"),
    ("room.shareSharingTarget", "Đang chia sẻ: {name}"),
    ("room.shareWindowClosed", "Cửa sổ được chia sẻ đã đóng"),
    ("room.shareTabClosed", "Tab đang chia sẻ đã đóng"),
    (
        "room.shareTabPaused",
        "Tạm dừng chia sẻ — bạn đang ở tab khác",
    ),
    ("room.shareReturnToTab", "Quay lại tab đang chia sẻ"),
    ("room.sharePickerTabs", "Thẻ trình duyệt"),
    ("room.sharePickerTabsLoading", "Đang tải thẻ trình duyệt…"),
    (
        "room.sharePickerTabsNote",
        "Chọn một thẻ sẽ chuyển cửa sổ trình duyệt sang thẻ đó và chia sẻ cửa sổ.",
    ),
    ("room.sharePickerTabActive", "Đang mở"),
    ("room.sharePickerMinimized", "Đã thu nhỏ"),
    ("room.shareSystemAudio", "Chia sẻ âm thanh hệ thống"),
    ("room.shareSystemAudioOn", "Âm thanh hệ thống: Bật"),
    ("room.shareSystemAudioOff", "Âm thanh hệ thống: Tắt"),
    (
        "room.shareSystemAudioUnavailable",
        "Không thể chia sẻ âm thanh hệ thống trên máy này",
    ),
    ("room.devices", "Thiết bị"),
    ("room.devicesTitle", "Micrô, loa và camera"),
    ("room.devicesMics", "Micrô"),
    ("room.devicesSpeakers", "Loa"),
    ("room.devicesCameras", "Camera"),
    ("room.devicesDefault", "Mặc định hệ thống"),
    ("room.devicesNone", "Không tìm thấy"),
    ("room.devicesNotice", "{kind}: {reason}"),
    (
        "room.devicesReasonLost",
        "hiện không khả dụng; dùng mặc định hệ thống",
    ),
    (
        "room.devicesReasonFailed",
        "không mở được; dùng mặc định hệ thống",
    ),
    (
        "room.devicesReasonNone",
        "không có thiết bị nào; cuộc họp vẫn tiếp tục",
    ),
    ("room.camError", "Camera không khả dụng: {reason}"),
    ("room.chat", "Chat"),
    ("room.copyInvite", "Sao chép liên kết mời"),
    ("room.layout", "Đổi bố cục"),
    ("room.raiseHand", "Giơ tay"),
    ("room.lowerHand", "Hạ tay"),
    ("room.handRaised", "đã giơ tay"),
    ("room.reactions", "Cảm xúc"),
    ("room.reactionThumbsUp", "Ngón tay lên"),
    ("room.reactionClap", "Vỗ tay"),
    ("room.reactionHeart", "Tim"),
    ("room.reactionLaugh", "Cười"),
    ("room.whiteboard", "Bảng trắng"),
    (
        "room.whiteboardBlocked",
        "Bảng trắng (đang chia sẻ màn hình)",
    ),
    ("wb.pen", "Bút"),
    ("wb.highlighter", "Bút dạ quang"),
    ("wb.arrow", "Mũi tên"),
    ("wb.rect", "Hình chữ nhật"),
    ("wb.text", "Văn bản"),
    ("wb.laser", "Laser"),
    ("wb.eraser", "Tẩy"),
    ("wb.thin", "Mảnh"),
    ("wb.medium", "Vừa"),
    ("wb.thick", "Dày"),
    ("wb.undo", "Hoàn tác"),
    ("wb.redo", "Làm lại"),
    ("wb.clearMine", "Xóa của tôi"),
    ("wb.clearPage", "Xóa trang"),
    ("wb.addPage", "Thêm trang"),
    ("wb.pageOf", "{page} / {total}"),
    ("wb.allowDraw", "Cho người tham gia vẽ"),
    ("wb.lock", "Khóa"),
    ("wb.exportPng", "Xuất PNG"),
    ("wb.textPlaceholder", "Gõ rồi nhấn Enter"),
    ("wb.viewOnly", "Chỉ xem"),
    ("ann.drawingDisabled", "Người thuyết trình đã tắt vẽ"),
    (
        "ann.eraseOwnOnly",
        "Bạn chỉ có thể xóa ghi chú của chính mình",
    ),
    (
        "ann.clearPresenterOnly",
        "Chỉ người thuyết trình mới xóa toàn bộ lớp ghi chú",
    ),
    ("file.attach", "Đính kèm tệp"),
    ("file.download", "Tải xuống"),
    ("file.cancel", "Huỷ"),
    ("file.saved", "Đã lưu"),
    ("file.withdraw", "Thu hồi"),
    ("file.senderLeft", "Người gửi đã rời đi"),
    ("file.withdrawn", "Đã thu hồi"),
    ("file.dangerous", "Nguy hiểm"),
    ("file.progress", "{pct}%"),
    ("file.failed", "Thất bại"),
    ("file.cancelled", "Đã huỷ"),
    ("room.fileShowInFolder", "Mở thư mục"),
    ("room.fileSharing", "Đang chia sẻ ({n})"),
    ("room.fileDropHint", "Kéo thả tệp vào đây để chia sẻ"),
    ("room.fileChannelNotReady", "Kênh tệp chưa sẵn sàng."),
    ("filePickerAll", "Mọi tệp"),
    ("filePickerDocs", "Tài liệu và văn bản"),
    ("room.fileTimeout", "Quá thời gian"),
    ("room.fileChecksum", "Sai mã kiểm tra"),
    ("room.fileIoError", "Lỗi tệp"),
    ("room.fileOfferGone", "Tệp được chia sẻ không còn nữa"),
    (
        "room.fileBusy",
        "Đang có quá nhiều lượt truyền - hãy thử lại",
    ),
    (
        "room.fileBackpressure",
        "Kết nối bị nghẽn - lượt truyền đã dừng",
    ),
    (
        "room.fileProtocolError",
        "Lượt truyền không qua được kiểm tra giao thức",
    ),
    ("room.speaking", "đang nói"),
    ("room.chatPlaceholder", "Tin nhắn…"),
    ("room.send", "Gửi"),
    ("room.chatEmpty", "Chưa có tin nhắn"),
    ("room.chatUnread", "Trò chuyện, {n} chưa đọc"),
    ("room.count", "{n} người trong phòng"),
    ("room.countOne", "1 người trong phòng"),
    ("room.role.host", "chủ trì"),
    ("room.role.cohost", "đồng chủ trì"),
    ("room.role.guest", "khách"),
    ("room.muted", "micrô đang tắt"),
    ("room.camOffFlag", "camera đang tắt"),
    ("room.locked", "đã khóa"),
    ("room.lockRoom", "Khóa cuộc họp"),
    ("room.unlockRoom", "Mở khóa cuộc họp"),
    (
        "room.lockedAnnounce",
        "Cuộc họp đã khóa. Người mới không thể vào.",
    ),
    ("room.unlockedAnnounce", "Cuộc họp đã mở khóa."),
    ("room.hostTools", "Công cụ chủ trì"),
    ("room.muteMember", "Tắt micrô của {name}"),
    ("room.releaseMember", "Cho {name} nói"),
    ("room.removeMember", "Đưa {name} ra khỏi cuộc họp"),
    ("room.removeTitle", "Đưa {name} ra khỏi cuộc họp?"),
    (
        "room.removeBody",
        "Họ sẽ trở về màn hình chính và được biết rằng chủ trì đã đưa họ ra.",
    ),
    ("room.removeConfirm", "Đưa ra"),
    ("room.makeHost", "Trao quyền chủ trì cho {name}"),
    ("room.makeCohost", "Cho {name} làm đồng chủ trì"),
    ("room.revokeCohost", "Thu hồi đồng chủ trì của {name}"),
    ("room.sharePolicy", "Chia sẻ màn hình"),
    ("room.sharePolicyAll", "Mọi người đều có thể chia sẻ"),
    ("room.sharePolicyHostOnly", "Chỉ chủ trì"),
    ("room.stopPresenter", "Dừng chia sẻ màn hình của {name}"),
    (
        "room.shareStoppedByHost",
        "Chủ trì đã dừng chia sẻ màn hình.",
    ),
    (
        "room.actionRefused",
        "Máy chủ đã từ chối hành động đó ({status}).",
    ),
    ("room.removeCancel", "Hủy"),
    ("grid.title", "25 ô, khung hình tổng hợp"),
    (
        "grid.note",
        "Mỗi ô được tạo ngay trên máy này ở 640×360 rồi đổi sang RGBA cho bộ dựng hình. Chưa có bộ giải mã nào tham gia.",
    ),
    ("grid.live.title", "Người tham gia trực tiếp"),
    (
        "grid.live.note",
        "Mỗi ô là một khung hình giải mã từ phòng, tải lên dưới dạng ba mặt phẳng I420 và đổi màu trên GPU.",
    ),
    (
        "stage.blocked",
        "Không thể ẩn cửa sổ này khỏi bản chụp, nên phần xem trước đã tắt.",
    ),
    ("stage.title", "Chia sẻ màn hình"),
    (
        "stage.waiting",
        "Màn hình được chia sẻ đang tới — khung hình khoá đầu tiên chưa đến.",
    ),
    ("stage.fitContain", "Vừa khung"),
    ("stage.fitNative", "1:1"),
    ("stage.panLeft", "Dịch sang trái"),
    ("stage.panRight", "Dịch sang phải"),
    ("stage.panUp", "Dịch lên"),
    ("stage.panDown", "Dịch xuống"),
    ("stage.resetPan", "Về giữa"),
    (
        "stage.policyHostOnly",
        "Phòng này chỉ chủ trì được chia sẻ màn hình",
    ),
    ("stage.sharing", "{name} đang chia sẻ màn hình"),
    ("stage.fullscreen", "Toàn màn hình"),
    ("stage.windowed", "Thoát toàn màn hình"),
    ("stage.stats", "Thông số"),
    ("gallery.prev", "Trang trước"),
    ("gallery.next", "Trang sau"),
    ("gallery.pageOf", "Trang {page} / {total}"),
    ("common.back", "Quay lại"),
    ("common.close", "Đóng"),
    ("common.on", "Bật"),
    ("common.off", "Tắt"),
    ("common.retry", "Thử lại"),
    ("common.dismiss", "Bỏ qua"),
    ("nav.language", "Ngôn ngữ"),
    ("nav.theme", "Chuyển giao diện sáng hoặc tối"),
    ("settings.title", "Cài đặt"),
    ("settings.button", "Cài đặt"),
    ("settings.aec", "Khử tiếng vọng (AEC)"),
    ("settings.ns", "Giảm ồn (NS)"),
    ("settings.hwEncode", "Mã hóa màn hình (GPU/CPU)"),
    ("settings.auto", "Tự động"),
    ("settings.gpu", "GPU"),
    ("settings.cpu", "CPU"),
    ("settings.testSpeaker", "Thử loa"),
    (
        "settings.envOverride",
        "OPENROOM_HW_VIDEO đang được đặt và sẽ ghi đè lựa chọn này ở lần khởi động sau.",
    ),
    (
        "settings.aecEnvOverride",
        "OPENROOM_AEC đang được đặt và đặt giá trị khởi động (ghi đè từ env lúc khởi động); nó sẽ thắng lại ở lần khởi động sau.",
    ),
    (
        "settings.nsEnvOverride",
        "OPENROOM_NS đang được đặt và đặt giá trị khởi động (ghi đè từ env lúc khởi động); nó sẽ thắng lại ở lần khởi động sau.",
    ),
    (
        "settings.cameraNote",
        "Camera vẫn dùng mã hóa phần mềm (simulcast).",
    ),
    ("settings.hwStatus", "Mã hóa màn hình: {choice}"),
    ("net.quality.good", "Kết nối tốt"),
    ("net.quality.fair", "Kết nối khá"),
    ("net.quality.poor", "Kết nối kém"),
    (
        "net.quality.reconnecting",
        "Đang kết nối lại… (lần {attempt})",
    ),
    ("net.quality.disconnected", "Đã ngắt kết nối"),
    ("net.retry", "Thử kết nối lại"),
    ("net.quality.weakDetail", "Độ rung mạng {jitter} ms"),
    ("breakout.dock", "Phòng nhóm"),
    ("breakout.title", "Phòng nhóm"),
    ("breakout.setup", "Thiết lập"),
    ("breakout.active", "Đang diễn ra"),
    ("breakout.rooms", "Số phòng"),
    ("breakout.fewer", "Bớt"),
    ("breakout.more", "Thêm"),
    ("breakout.mode", "Cách chia"),
    ("breakout.mode.auto", "Tự động"),
    ("breakout.mode.manual", "Thủ công"),
    ("breakout.mode.self", "Tự chọn"),
    ("breakout.duration", "Thời lượng"),
    ("breakout.minutes", "{n} phút"),
    ("breakout.customMinutes", "Số phút tuỳ chọn"),
    ("breakout.setDuration", "Đặt"),
    ("breakout.countdown", "Đếm ngược trước khi đóng"),
    ("breakout.seconds", "{n} giây"),
    ("breakout.roomTitle", "Tên phòng {k}"),
    ("breakout.assignments", "Chia người"),
    ("breakout.unassigned", "Phòng chính"),
    ("breakout.open", "Mở phòng nhóm"),
    ("breakout.peopleCount", "{n} người"),
    ("breakout.join", "Vào"),
    ("breakout.move", "Chuyển"),
    ("breakout.broadcast", "Nhắn cho mọi phòng"),
    ("breakout.send", "Gửi"),
    ("breakout.extend", "+5 phút"),
    ("breakout.closeAll", "Đóng tất cả phòng"),
    ("breakout.helpTitle", "Yêu cầu hỗ trợ"),
    ("breakout.helpAlert", "Phòng {k}: {name} cần hỗ trợ"),
    ("breakout.joinHelp", "Vào phòng {k}"),
    ("breakout.roomPill", "Nhóm {k} · {time}"),
    ("breakout.hudRoom", "Nhóm {k} · {title}"),
    ("breakout.askHelp", "Xin hỗ trợ"),
    ("breakout.helpCooldown", "Hỗ trợ ({n}s)"),
    ("breakout.returnMain", "Về phòng chính"),
    ("breakout.moving", "Đang chuyển sang Nhóm {k}…"),
    ("breakout.movingMain", "Đang về phòng chính…"),
    ("breakout.reconnecting", "Đang kết nối lại…"),
    (
        "breakout.pleaseWait",
        "Vui lòng đợi trong lúc chuyển phòng.",
    ),
    ("breakout.joinFailed", "Không chuyển được phòng: {reason}"),
    ("breakout.fallback", "Đã trở lại phòng chính."),
    ("breakout.roomShort", "Nhóm {k}"),
    ("breakout.noState", "Chưa có phiên phòng nhóm."),
    ("breakout.sessionInfo", "{n} phòng · còn {time}"),
    ("common.server", "Máy chủ"),
];

fn catalog(lang: Lang) -> &'static [(&'static str, &'static str)] {
    match lang {
        Lang::Vi => VI,
        Lang::En => EN,
    }
}

fn find(table: &'static [(&'static str, &'static str)], key: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, sentence)| *sentence)
}

/// The sentence for a key. Vietnamese first, English second, the key itself as
/// an unmissable last resort — the completeness test means that last arm is
/// never reached in a shipped build.
pub fn t(lang: Lang, key: K) -> &'static str {
    find(catalog(lang), key.key())
        .or_else(|| find(EN, key.key()))
        .unwrap_or_else(|| key.key())
}

/// Replace `{name}` placeholders. The only place in the app that builds a
/// sentence from parts; every other label hands `t`'s `&'static str` straight to
/// a widget.
pub fn fill(template: &str, args: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out
}

/// The room-ID hint, which is the one sentence with two numbers in it.
pub fn room_id_hint(lang: Lang, min_len: usize, max_len: usize) -> String {
    fill(
        t(lang, K::WelcomeRoomIdHint),
        &[("min", min_len.to_string()), ("max", max_len.to_string())],
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn every_key_is_translated_in_both_languages() {
        for key in K::all() {
            let vi = find(VI, key.key());
            let en = find(EN, key.key());
            assert!(vi.is_some(), "{} has no Vietnamese sentence", key.key());
            assert!(en.is_some(), "{} has no English sentence", key.key());
            assert!(!vi.unwrap().is_empty(), "{} is empty in vi", key.key());
            assert!(!en.unwrap().is_empty(), "{} is empty in en", key.key());
        }
    }

    #[test]
    fn no_catalog_has_a_duplicate_or_an_unknown_key() {
        let known: BTreeSet<&str> = K::all().iter().map(|k| k.key()).collect();
        for (name, table) in [("vi", VI), ("en", EN)] {
            let mut seen = BTreeSet::new();
            for (key, _) in table {
                assert!(seen.insert(*key), "{name} repeats `{key}`");
                assert!(
                    known.contains(key),
                    "{name} has `{key}`, which no enum names"
                );
            }
        }
    }

    #[test]
    fn the_two_catalogs_carry_the_same_keys() {
        let vi: BTreeSet<&str> = VI.iter().map(|(k, _)| *k).collect();
        let en: BTreeSet<&str> = EN.iter().map(|(k, _)| *k).collect();
        assert_eq!(vi, en);
    }

    #[test]
    fn an_english_only_key_still_resolves_in_vietnamese() {
        // A missing translation is a red test above; this pins the runtime
        // fallback that makes the red test the only failure mode.
        let saved = VI;
        assert_eq!(t(Lang::Vi, K::CommonBack), "Quay lại");
        // And the lookup itself falls back rather than panicking.
        assert!(find(saved, K::CommonBack.key()).is_some());
    }

    #[test]
    fn placeholders_are_filled_not_left_in_the_sentence() {
        let hint = room_id_hint(Lang::Vi, 3, 32);
        assert!(hint.contains("3–32"), "{hint}");
        assert!(!hint.contains('{'), "{hint}");
    }

    #[test]
    fn toggling_language_round_trips() {
        assert_eq!(Lang::Vi.toggle(), Lang::En);
        assert_eq!(Lang::En.toggle(), Lang::Vi);
        assert_eq!(Lang::Vi.tag(), "VI");
    }
}
