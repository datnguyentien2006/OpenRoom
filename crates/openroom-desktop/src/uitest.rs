//! Headless renders: each screen, built and laid out by the real renderer.
//!
//! The unit tests beside each module check the *model* — a form validates, the
//! grid counts frames — and they do it without ever drawing anything. That
//! leaves one gap: a screen whose view panics, mis-types a widget or lays out to
//! nothing passes every one of those tests. This module closes it by handing the
//! view to `iced_test`'s [`Simulator`](iced_test::Simulator), which builds the
//! widget tree off-screen, lays it out at a real size and lets us query it — no
//! window, no compositor, no GPU required.
//!
//! Why the assertions are `find` (the screen shows this text) and not pixel
//! hashes: a PNG hash depends on the fonts and the rasteriser installed on the
//! machine, not on our view. A committed baseline would go red on a host with a
//! different font stack, which is a fact about the host and not about the code.
//! The one pixel assertion is *self-referential* — the same view rendered twice
//! must produce the same bytes, and two themes must not — which is deterministic
//! on any host and still proves the renderer is painting what we style.
//!
//! These run in the ordinary `cargo test` pass, so a screen that cannot draw is
//! a red test in the same run as everything else.

use iced_test::simulator;

use crate::app;
use crate::grid::Grid;
use crate::i18n::{self, K, Lang};
use crate::screens::{Meeting, Prejoin, Screen, Share};
use openroom_client_media::device_select::{
    DeviceId, DeviceInfo, DeviceInventory, DeviceSelection,
};

// The model comes from `app::test_model`: one constructor for every test that
// needs an app without a socket, so a new field is added in one place.

/// The recovering camera row's exact text in `lang`, built through the same
/// i18n key and `fill` the view uses, so tests assert the translated sentence
/// rather than a hardcoded English template.
fn camera_recovery_row(
    lang: Lang,
    state: openroom_client_media::camera_supervisor::CameraState,
    lost: u64,
    retries: u64,
) -> String {
    let key = crate::screens::meeting::camera_state_key(state)
        .expect("a recovering state has a localized key");
    i18n::fill(
        i18n::t(lang, K::RoomCamRecovery),
        &[
            ("state", i18n::t(lang, key).to_string()),
            ("lost", lost.to_string()),
            ("retries", retries.to_string()),
        ],
    )
}

#[test]
fn the_welcome_screen_lays_out_both_cards() {
    let app = app::test_model(Screen::Welcome);
    let mut ui = simulator(app::view(&app));

    for key in [
        K::WelcomeTitle,
        K::WelcomeCreateTitle,
        K::WelcomeJoinTitle,
        K::WelcomeRandom,
    ] {
        assert!(
            ui.find(i18n::t(Lang::Vi, key)).is_ok(),
            "the welcome screen does not show {key:?}"
        );
    }
}

#[test]
fn the_welcome_buttons_stay_reachable_at_the_shipped_and_minimum_window() {
    // The operator's defect: at 125%/150% DPI the shipped window was taller
    // than the panel and the Create & Share / Join buttons - the lobby's last
    // row - were clipped off the bottom. The body scrolls now, so both buttons
    // stay in the tree (and can be scrolled to) at the shipped size and at the
    // minimum the window may be dragged to.
    for (w, h) in [(1180.0_f32, 820.0_f32), (760.0, 520.0)] {
        let app = app::test_model(Screen::Welcome);
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        let viewport = ui
            .find(crate::screens::welcome::welcome_body_id())
            .unwrap_or_else(|_| panic!("the lobby body is not scrollable at {w}x{h}"))
            .bounds();
        for key in [K::WelcomeCreateButton, K::WelcomeJoinButton] {
            let b = ui
                .find(i18n::t(Lang::Vi, key))
                .unwrap_or_else(|_| panic!("{key:?} is not reachable at {w}x{h}"))
                .bounds();
            assert!(
                b.width > 1.0 && b.height > 1.0,
                "{key:?} has no box at {w}x{h}: {b:?}"
            );
        }
        if h <= 520.0 {
            // At the minimum the cards really are taller than the viewport:
            // the scroll container is load-bearing, not decoration. (If the
            // content ever fits, this test should stop demanding a scroll.)
            let content = ui
                .find(crate::screens::welcome::welcome_content_id())
                .expect("the lobby content is not in the tree")
                .bounds();
            assert!(
                content.height > viewport.height,
                "the minimum window should need to scroll: content {} vs viewport {}",
                content.height,
                viewport.height
            );
        }
    }
}

/// The live loop's finding: at the shipped 1180x820 window a mouse press on
/// the welcome screen's Join button did nothing while the keyboard did. The
/// layout test above only proves the label has a box; this one presses the
/// control through the simulator's own hit testing and asserts the Join
/// message is emitted - the click, not merely the box.
#[test]
fn the_welcome_join_button_answers_a_click_at_the_shipped_window() {
    let (w, h) = (1180.0_f32, 820.0_f32);
    let mut app = app::test_model(Screen::Welcome);
    app.form.room = "HOP-1234".into();
    app.form.passcode = "12345678".into();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    ui.click(i18n::t(Lang::Vi, K::WelcomeJoinButton))
        .unwrap_or_else(|error| panic!("the Join control is not clickable at {w}x{h}: {error}"));
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::WelcomeJoin]),
        "the Join control sent {messages:?} at {w}x{h}"
    );
}

#[test]
fn the_share_screen_shows_the_room_code() {
    let mut app = app::test_model(Screen::Share);
    app.share = Some(Share {
        room: "HOP-1234".into(),
        passcode: String::new(),
        link: "http://localhost:8080/#join=HOP-1234".into(),
        // No QR data: encoding is exercised elsewhere, and this test is about
        // the screen laying out the code, not the encoder.
        qr: None,
    });
    let mut ui = simulator(app::view(&app));

    assert!(
        ui.find("HOP-1234").is_ok(),
        "the room code is not on screen"
    );
    assert!(ui.find(i18n::t(Lang::Vi, K::ShareTitle)).is_ok());
}

#[test]
fn the_prejoin_screen_shows_the_room_and_both_toggles() {
    let mut app = app::test_model(Screen::Prejoin);
    app.prejoin = Prejoin {
        room: "HOP-1234".into(),
        passcode: String::new(),
        mic: true,
        cam: false,
    };
    let mut ui = simulator(app::view(&app));

    assert!(ui.find(i18n::t(Lang::Vi, K::PrejoinTitle)).is_ok());
    assert!(ui.find("HOP-1234").is_ok(), "the room is not on screen");
    // The toggles carry their own state word, so it is queried as one string.
    let mic = format!(
        "{}: {}",
        i18n::t(Lang::Vi, K::PrejoinMic),
        i18n::t(Lang::Vi, K::CommonOn)
    );
    let cam = format!(
        "{}: {}",
        i18n::t(Lang::Vi, K::PrejoinCamera),
        i18n::t(Lang::Vi, K::CommonOff)
    );
    assert!(ui.find(mic).is_ok(), "the microphone toggle is missing");
    assert!(ui.find(cam).is_ok(), "the camera toggle is missing");
}

#[test]
fn the_prejoin_screen_offers_a_preview_a_meter_and_a_speaker_test() {
    let app = app::test_model(Screen::Prejoin);
    let mut ui = simulator(app::view(&app));

    assert!(
        ui.find(i18n::t(Lang::Vi, K::PrejoinPreview)).is_ok(),
        "the camera preview heading is missing"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::PrejoinTestSpeaker)).is_ok(),
        "the speaker test is missing"
    );
    // The meter's own label, drawn with the level bar under the preview.
    assert!(
        ui.find(i18n::t(Lang::Vi, K::PrejoinMic)).is_ok(),
        "the microphone meter label is missing"
    );
}

/// The Pre-Join visibility predicate, shared by the positive test and its
/// negative proof so the two can never disagree: the control must draw a
/// non-zero box and lie wholly inside the window (a half-pixel slack for layout
/// rounding).
fn inside_window(b: iced_test::core::Rectangle, w: f32, h: f32) -> bool {
    b.width > 1.0
        && b.height > 1.0
        && b.x >= 0.0
        && b.y >= 0.0
        && b.x + b.width <= w + 0.5
        && b.y + b.height <= h + 0.5
}

/// The operator's bug: at the shipped 980x640 window the Pre-Join body is taller
/// than the window, so the Join action — the last thing in the old single
/// column — was pushed below the fold and the window had to be resized before the
/// room could be entered. The action bar is pinned now; this proves its control
/// draws inside the window (and stays wired) at the shipped size, at a shorter
/// one, and at a narrower one, in both languages, with the longest device names
/// and an error banner — the two things that make the body tallest.
#[test]
fn the_prejoin_join_action_stays_visible_and_wired_at_the_shipped_window() {
    for lang in [Lang::Vi, Lang::En] {
        for (w, h) in [(980.0_f32, 640.0_f32), (980.0, 540.0), (800.0, 560.0)] {
            let mut app = app::test_model(Screen::Prejoin);
            app.lang = lang;
            app.prejoin = Prejoin {
                room: "HOP-1234".into(),
                passcode: "s3cret".into(),
                mic: true,
                cam: true,
            };
            // A picker of long, disambiguated names and a locked-room banner:
            // the tallest the body gets, which must still leave Join reachable.
            let mic = DeviceInfo {
                id: DeviceId::new("mic-1"),
                label: "Microphone Array (Realtek(R) Audio, USB Composite Device)".into(),
                is_default: true,
            };
            let spk = DeviceInfo {
                id: DeviceId::new("spk-1"),
                label: "Speakers (High Definition Audio Device, NVIDIA High Definition Audio)"
                    .into(),
                is_default: true,
            };
            let cam = DeviceInfo {
                id: DeviceId::new("cam-1"),
                label: "HD Pro Webcam C920 (046d:082d)".into(),
                is_default: true,
            };
            app.mic_device = DeviceSelection::Specific(mic.id.clone());
            app.speaker_device = DeviceSelection::Specific(spk.id.clone());
            app.camera_device = DeviceSelection::Specific(cam.id.clone());
            app.devices = DeviceInventory {
                mics: vec![mic],
                speakers: vec![spk],
                cameras: vec![cam],
            };
            app.notice = Some(app::Notice {
                heading: "Phòng đã bị khoá".into(),
                detail: Some("Chủ phòng đã khoá phòng này. Hãy thử lại sau.".into()),
                retryable: true,
            });

            let mut ui = iced_test::Simulator::with_size(
                iced_test::core::Settings::default(),
                (w, h),
                app::view(&app),
            );

            for (name, id) in [
                ("join", crate::screens::prejoin::join_button_id()),
                ("back", crate::screens::prejoin::back_button_id()),
            ] {
                let b = ui
                    .find(id)
                    .unwrap_or_else(|_| {
                        panic!("the {name} action is not in the tree at {w}x{h} {lang:?}")
                    })
                    .bounds();
                assert!(
                    inside_window(b, w, h),
                    "the {name} action is not a non-zero box inside the {w}x{h} window at \
                     {lang:?}: {b:?}"
                );
            }

            // Wire proof: the control the operator could not reach must still
            // emit the join message when it is pressed.
            ui.click(crate::screens::prejoin::join_button_id())
                .expect("the Join action is not clickable");
            let messages: Vec<app::Message> = ui.into_messages().collect();
            assert!(
                matches!(messages.as_slice(), [app::Message::PrejoinJoin]),
                "the Join action must emit PrejoinJoin at {w}x{h} {lang:?}: {messages:?}"
            );
        }
    }
}

#[test]
fn the_prejoin_back_action_is_wired_at_the_shipped_window() {
    let app = app::test_model(Screen::Prejoin);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    ui.click(crate::screens::prejoin::back_button_id())
        .expect("the Back action is not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::PrejoinBack]),
        "the Back action must emit PrejoinBack: {messages:?}"
    );
}

/// Negative proof for the test above. The visibility assertion is only worth
/// anything if it fails when the action is not pinned, so compose the real body
/// and the real action bar the old way - body first, actions last, no
/// scrollable, no pinned bar - and show the Join control fails the same
/// "non-zero box, inside the window" test: at 980x640 the un-pinned column
/// pushes it to the bottom edge, where the layout clips it to zero height. That
/// clipped box is the control the operator could not find until they dragged the
/// window taller. Re-flatten `prejoin::view` and
/// `the_prejoin_join_action_stays_visible_and_wired_at_the_shipped_window` goes
/// red here.
#[test]
fn the_join_box_assertion_detects_a_flattened_prejoin() {
    let app = app::test_model(Screen::Prejoin);
    let tokens = crate::theme::tokens(app.dark);
    let (w, h) = (980.0_f32, 640.0_f32);
    // The un-pinned arrangement, carrying the extra content the operator had (a
    // picked-device list and a locked-room banner), is taller than the window.
    // The filler keeps that margin comfortably large, because layout pixels do
    // depend on the host's font stack (the module note) and the proof must not.
    let flat = iced::widget::column![
        crate::screens::prejoin::body(&app, tokens),
        iced::widget::Space::new().height(iced::Length::Fixed(400.0)),
        crate::screens::prejoin::actions(&app, tokens),
    ]
    .spacing(crate::theme::size::S5);
    let mut ui =
        iced_test::Simulator::with_size(iced_test::core::Settings::default(), (w, h), flat);
    let b = ui
        .find(crate::screens::prejoin::join_button_id())
        .expect("the flat Join action is not in the tree")
        .bounds();
    // The same predicate the positive test asserts; re-flatten `prejoin::view`
    // and the positive test goes red here.
    assert!(
        !inside_window(b, w, h),
        "the flat (unpinned) Join action must fail the visibility check: {b:?}"
    );
}

#[test]
fn the_meeting_screen_lays_out_the_grid() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    });
    let mut ui = simulator(app::view(&app));

    assert!(ui.find(i18n::t(Lang::Vi, K::GridTitle)).is_ok());
    // The dock controls are glyphs now; they are found by id (their labels are
    // tooltips, which a headless tree does not contain).
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("leave"))
            .is_ok(),
        "the dock drew no Leave control"
    );
    assert!(
        ui.find("An").is_ok(),
        "the participant's name is not on the dock"
    );
    // A subscribe-only meeting has no microphone, so the dock offers no mute
    // control: the button would be one the send path cannot back.
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("mic"))
            .is_err(),
        "a meeting with no publisher showed a mute control"
    );
}

#[test]
fn the_dock_clock_runs_with_a_live_session() {
    // The dock's left zone carries the meeting clock, and only a live session
    // has one: the synthetic budget grid is not a call.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("clock"))
                .is_ok(),
            "a live meeting drew no clock"
        );
    }
    app.meeting = Some(plain_meeting());
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("clock"))
            .is_err(),
        "a synthetic grid drew a meeting clock"
    );
}

#[test]
fn the_dock_right_cluster_opens_both_panels_and_the_layout() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    for id in ["people", "chat", "copy-invite", "layout"] {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id(id))
                .is_ok(),
            "the dock drew no {id} control"
        );
    }

    {
        let mut ui = simulator(app::view(&app));
        ui.click(crate::screens::meeting::dock_control_id("people"))
            .expect("the Participants control was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(
                messages.as_slice(),
                [app::Message::TogglePanel(crate::screens::PanelTab::People)]
            ),
            "the Participants control sent {messages:?}"
        );
    }
    {
        let mut ui = simulator(app::view(&app));
        ui.click(crate::screens::meeting::dock_control_id("chat"))
            .expect("the Chat control was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(
                messages.as_slice(),
                [app::Message::TogglePanel(crate::screens::PanelTab::Chat)]
            ),
            "the Chat control sent {messages:?}"
        );
    }
    {
        let mut ui = simulator(app::view(&app));
        ui.click(crate::screens::meeting::dock_control_id("layout"))
            .expect("the Layout control was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(
                messages.as_slice(),
                [app::Message::Stage(
                    crate::screens::meeting::StageMsg::SetFullscreen(true)
                )]
            ),
            "the Layout control sent {messages:?}"
        );
    }
}

#[test]
fn a_fullscreen_meeting_draws_no_app_chrome() {
    // Fullscreen used to relabel the button and nothing else: the header, the
    // participant line, the camera strip and the dock stayed on top of the Stage.
    // A fullscreen Stage is the window, and Esc is the way out.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.window_fullscreen = true;
    let mut ui = simulator(app::view(&app));

    for (key, what) in [
        (K::AppTitle, "the app header"),
        (K::GridLiveTitle, "the participant line"),
    ] {
        assert!(
            ui.find(i18n::t(Lang::Vi, key)).is_err(),
            "{what} was drawn over a fullscreen Stage"
        );
    }
    // The dock is chrome too: its Leave control (a glyph now) must be gone.
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("leave"))
            .is_err(),
        "the dock was drawn over a fullscreen Stage"
    );
}

#[test]
fn a_fullscreen_window_with_no_stage_still_draws_its_controls() {
    // The flag can outlive the Stage by a frame - the share ends, or the layout
    // has not arrived - and a bare grid with no dock has no way out but the
    // keyboard. The windowed layout is the answer, not an empty screen.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    });
    app.window_fullscreen = true;
    let mut ui = simulator(app::view(&app));

    assert!(
        ui.find(crate::screens::meeting::dock_control_id("leave"))
            .is_ok(),
        "a fullscreen window with no Stage drew no way out"
    );
}

#[test]
fn a_fullscreen_share_fills_the_window_and_floats_its_bar() {
    // The operator's defect: in fullscreen the share kept the 28 px Stage bar
    // in flow (plus the column gap) and its 22 px rounded frame, so the picture
    // sat in a band with empty strips above and below it. Fullscreen is the
    // window: the picture's box is the whole window, and the bar floats over it
    // at the bottom instead of taking a row.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.window_fullscreen = true;
    let title = i18n::fill(
        i18n::t(Lang::Vi, K::StageSharing),
        &[("name", "WebHost".to_string())],
    );
    for (w, h) in [(1180.0_f32, 820.0_f32), (760.0, 520.0)] {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        let picture = ui
            .find(crate::screens::meeting::stage_picture_id())
            .unwrap_or_else(|_| panic!("fullscreen drew no Stage picture at {w}x{h}"))
            .bounds();
        assert!(
            picture.x.abs() < 0.5
                && picture.y.abs() < 0.5
                && (picture.width - w).abs() < 0.5
                && (picture.height - h).abs() < 0.5,
            "the fullscreen picture is not the window at {w}x{h}: {picture:?}"
        );
        // The bar survived as a floating pill at the bottom, not a row that
        // shrank the picture.
        let bar = ui
            .find(title.clone())
            .unwrap_or_else(|_| panic!("the Stage bar is missing at {w}x{h}"))
            .bounds();
        assert!(
            bar.center().y > h / 2.0,
            "the Stage bar is not floating at the bottom at {w}x{h}: {bar:?}"
        );
        assert!(
            bar.is_within(&picture),
            "the Stage bar is not over the picture at {w}x{h}: {bar:?} picture {picture:?}"
        );
    }

    // A share that has not decoded its first picture is still the Stage: the
    // waiting card keeps the fullscreen layout (no windowed chrome around it).
    if let Some(live) = app.meeting.as_ref().and_then(|m| m.live.as_ref())
        && let Ok(mut cells) = live.frames.lock()
    {
        cells.clear();
        cells.resize(2, None);
    }
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (1180.0_f32, 820.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("leave"))
            .is_err(),
        "a fullscreen waiting Stage fell back to the windowed layout"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::StageWaiting)).is_ok(),
        "the waiting Stage did not say what it waits for"
    );
}

#[test]
fn a_fullscreen_hud_hides_when_idle_and_returns_with_the_picture_intact() {
    // Web parity (web/src/screens/room.ts pokeHud/HUD_IDLE_MS): in fullscreen
    // the Stage bar is a HUD that hides after an idle window and comes back on
    // any pointer move - and the picture never depends on it.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.window_fullscreen = true;
    let title = i18n::fill(
        i18n::t(Lang::Vi, K::StageSharing),
        &[("name", "WebHost".to_string())],
    );
    let (w, h) = (1180.0_f32, 820.0_f32);

    app.stage_hud.idle = false;
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        assert!(
            ui.find(title.clone()).is_ok(),
            "the awake fullscreen HUD drew no Stage bar"
        );
        // The dock (the pen's usual entry) is hidden in fullscreen, so the HUD's
        // Pen toggle is the only way in. The tooltip label is not in the widget
        // tree the finder walks, so the button is identified by its container id.
        assert!(
            ui.find(crate::screens::meeting::stage_hud_pen_id()).is_ok(),
            "the fullscreen HUD drew no Pen toggle"
        );
        let picture = ui
            .find(crate::screens::meeting::stage_picture_id())
            .expect("fullscreen drew no Stage picture")
            .bounds();
        assert!(
            picture.x.abs() < 0.5
                && picture.y.abs() < 0.5
                && (picture.width - w).abs() < 0.5
                && (picture.height - h).abs() < 0.5,
            "the fullscreen picture is not the window: {picture:?}"
        );
    }

    app.stage_hud.idle = true;
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    assert!(
        ui.find(title).is_err(),
        "the idle fullscreen HUD was still drawn"
    );
    let picture = ui
        .find(crate::screens::meeting::stage_picture_id())
        .expect("the idle HUD took the Stage picture with it")
        .bounds();
    assert!(
        picture.x.abs() < 0.5
            && picture.y.abs() < 0.5
            && (picture.width - w).abs() < 0.5
            && (picture.height - h).abs() < 0.5,
        "the idle HUD shrank the picture: {picture:?}"
    );
}

/// A pointer move over the fullscreen Stage reaches the HUD's MouseArea: the
/// poke is what brings a hidden bar back, so the wiring itself is under test
/// (the idle state alone would stay green if `on_move` were deleted).
#[test]
fn a_pointer_move_over_the_fullscreen_stage_pokes_the_hud() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.window_fullscreen = true;
    let (w, h) = (1180.0_f32, 820.0_f32);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    let at = iced::Point::new(w / 2.0, h / 2.0);
    ui.point_at(at);
    ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: at,
    })]);
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        messages.iter().any(|message| matches!(
            message,
            app::Message::Stage(crate::screens::meeting::StageMsg::HudPoke)
        )),
        "a pointer move over the fullscreen Stage sent {messages:?}"
    );
}

/// A meeting with one publisher presenting a 320x180 screen, so
/// `is_presenting()` is true and the Stage - not the camera grid - is what the
/// screen draws. The handle is the throwaway one the app's own tests build: it
/// spawns, fails to reach `meet.example`, and only its frame buffer and layout
/// matter here.
fn presenting_meeting() -> Meeting {
    let handle = crate::media::Handle::start(
        crate::media::Start {
            base: "https://meet.example".to_string(),
            room: "hop-1".to_string(),
            me: "me".to_string(),
            token: openroom_client_core::secret::Secret::new("tok_test"),
            cam: false,
            initial_mic_muted: false,
            mic_device: openroom_client_media::device_select::DeviceSelection::Default,
            speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_device: openroom_client_media::device_select::DeviceSelection::Default,
            display_name: String::new(),
            passcode: String::new(),
            camera_source_override: None,
            publish_override: None,
        },
        0,
    );
    let frames = handle.frames();
    let mut live = crate::screens::Live::new(handle, frames);
    live.layout.publishers.push("p1".to_string());
    live.layout
        .names
        .insert("p1".to_string(), "WebHost".to_string());
    live.share.presenter = Some("p1".to_string());
    // Camera slot 0, screen slot 1: the screen half follows the camera half.
    let picture = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
    if let Ok(mut cells) = live.frames.lock() {
        cells.clear();
        cells.resize(2, None);
        cells[1] = Some((1, picture));
    }
    Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: Some(live),
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    }
}

#[test]
fn the_self_view_draws_a_gallery_cell_at_the_shipped_window_size() {
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    // The operator's defect: a one-person room drew a blank card where the local
    // camera should be. With a running camera and a decoded frame, the self-view
    // must be a real gallery cell at the 980x640 window the app opens.
    let handle = crate::media::Handle::start(
        crate::media::Start {
            base: "https://meet.example".to_string(),
            room: "hop-1".to_string(),
            me: "me".to_string(),
            token: openroom_client_core::secret::Secret::new("tok_test"),
            cam: false,
            initial_mic_muted: false,
            mic_device: openroom_client_media::device_select::DeviceSelection::Default,
            speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_device: openroom_client_media::device_select::DeviceSelection::Default,
            display_name: String::new(),
            passcode: String::new(),
            camera_source_override: None,
            publish_override: None,
        },
        0,
    );
    let frames = handle.frames();
    let live = crate::screens::Live::new(handle, frames);
    let self_frame = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(640, 360));
    if let Ok(mut slot) = live.camera_preview.lock() {
        *slot = Some(crate::screen::PreviewFrame {
            generation: 1,
            frame: self_frame,
        });
    }
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: Some(live),
        mic: None,
        camera: Some(crate::media::CameraReply {
            state: CameraState::Running,
            counters: Counters::default(),
            last_error: None,
        }),
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    });

    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let cell = ui
        .find(crate::screens::meeting::gallery_cell_id(0))
        .expect("the self-view drew no gallery cell at 980x640")
        .bounds();
    assert!(
        cell.width > 1.0 && cell.height > 1.0,
        "the self-view cell has no box: {cell:?}"
    );
    assert!(
        cell.x >= 0.0
            && cell.y >= 0.0
            && cell.x + cell.width <= 980.5
            && cell.y + cell.height <= 640.5,
        "the self-view cell is outside the 980x640 window: {cell:?}"
    );
    // A one-person room draws the one person, not the 25-cell synthetic
    // baseline: the second cell must not exist. This is what separates the
    // self-view from the grid it replaced.
    assert!(
        ui.find(crate::screens::meeting::gallery_cell_id(1))
            .is_err(),
        "a one-person self-view drew more than one gallery cell"
    );
}

#[test]
fn the_dock_shows_the_microphone_the_publisher_reports() {
    let mut app = app::test_model(Screen::Meeting);
    let meeting = Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: Some(crate::media::MicReply {
            sending: true,
            control_enabled: true,
        }),
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    };
    app.meeting = Some(meeting);

    // Sending, muted, host-muted: the control is drawn in every state, and its
    // face (the action label and the dashed "off" pill) is pinned by the unit
    // test in meeting.rs. A tooltip is not in the headless tree, so the control
    // is found by its id.
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("mic"))
                .is_ok(),
            "a sending microphone showed no mute control"
        );
    }

    // Muted: the label flips to unmute, so the dock always names what the
    // capture will do rather than only what it once was.
    if let Some(meeting) = &mut app.meeting {
        meeting.mic = Some(crate::media::MicReply {
            sending: false,
            control_enabled: true,
        });
    }
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("mic"))
                .is_ok(),
            "a muted microphone showed no unmute control"
        );
    }

    // A strict host mute disables the control and says who holds it.
    if let Some(meeting) = &mut app.meeting {
        meeting.mic = Some(crate::media::MicReply {
            sending: false,
            control_enabled: false,
        });
    }
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("mic"))
            .is_ok(),
        "a strict host mute removed the microphone control"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomPttHint)).is_err(),
        "a strict host mute named a shortcut that does nothing"
    );
}

/// The dock's microphone meter and its push-to-talk cue, laid out at the
/// window size the manual run uses. A build that draws the meter but never sizes
/// it, or that leaves the cue off, fails here without a GPU.
#[test]
fn the_dock_draws_the_level_meter_and_the_push_to_talk_cue() {
    // Built per render rather than once: the simulator borrows the view, which
    // borrows `app`, so a fresh one after each mutation of the level is the
    // honest way to see what a redraw draws.
    fn render(app: &crate::app::App) -> iced_test::Simulator<'_, crate::app::Message> {
        iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(app),
        )
    }

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: Some(crate::media::MicReply {
            sending: true,
            control_enabled: true,
        }),
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    });

    // The track carries a box and the shortcut is named rather than hidden.
    app.mic_level = 0.5;
    let half = {
        let mut ui = render(&app);
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomPttHint)).is_ok(),
            "the dock did not name the push-to-talk shortcut"
        );
        ui.find(crate::screens::meeting::dock_control_id("mic-meter"))
            .expect("the meter track drew nothing");
        ui.find(crate::screens::meeting::dock_control_id("mic-meter-fill"))
            .expect("the meter fill drew nothing at half scale")
            .bounds()
            .width
    };

    // Full scale: the fill grows inside the constant track.
    app.mic_level = 1.0;
    {
        let mut ui = render(&app);
        let full = ui
            .find(crate::screens::meeting::dock_control_id("mic-meter-fill"))
            .expect("the meter fill drew nothing")
            .bounds();
        let track = ui
            .find(crate::screens::meeting::dock_control_id("mic-meter"))
            .expect("the meter track drew nothing")
            .bounds();
        assert!(
            full.width > half + 10.0,
            "a louder meter grew no fill: half={half} full={:?}",
            full
        );
        assert!(
            full.width <= track.width + 0.5,
            "the meter fill overflowed its track: fill={full:?} track={track:?}"
        );
    }

    // Silence: the fill has no box at all — a zero-width container is not laid
    // out — so nothing is drawn over the constant track.
    app.mic_level = 0.0;
    {
        let mut ui = render(&app);
        let silent = ui.find(crate::screens::meeting::dock_control_id("mic-meter-fill"));
        assert!(
            silent.map_or(true, |fill| fill.bounds().width == 0.0),
            "the meter drew a fill at silence"
        );
    }

    // Held: the cue switches from the hint to "Talking".
    app.mic_level = 0.0;
    app.ptt_active = true;
    {
        let mut ui = render(&app);
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomPttTalking)).is_ok(),
            "a held push-to-talk did not say so"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomPttHint)).is_err(),
            "the hint stayed on screen while talking"
        );
    }

    // No microphone: no meter and no cue, the same rule the button follows.
    if let Some(meeting) = &mut app.meeting {
        meeting.mic = None;
    }
    app.ptt_active = false;
    let mut ui = render(&app);
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("mic-meter"))
            .is_err(),
        "a meeting with no microphone drew a meter"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomPttHint)).is_err(),
        "a meeting with no microphone named a shortcut that does nothing"
    );
}

#[test]
fn the_dock_shows_the_camera_the_supervisor_reports() {
    use crate::media::CameraReply;
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    let reply = |state| CameraReply {
        state,
        counters: Counters::default(),
        last_error: None,
    };
    let meeting = |camera| Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    };

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(meeting(Some(reply(CameraState::Running))));

    // Running: the control is drawn, and NO stray "camera on" status line is
    // put in the header. The control's face flips with the state; a tooltip is
    // not in the headless tree, so it is found by its id.
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("cam"))
                .is_ok(),
            "a running camera showed no stop control"
        );
        assert!(
            ui.find(CameraState::Running.label()).is_err(),
            "a running camera drew the stray English 'camera on' status line"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomCamStateOff)).is_err()
                && ui.find(i18n::t(Lang::En, K::RoomCamStateOff)).is_err(),
            "a running camera drew an abnormal-status line"
        );
    }

    // Off: the control stays drawn, and the abnormal state is named in the
    // current language ("Camera đang tắt") rather than the raw English label.
    app.meeting = Some(meeting(Some(reply(CameraState::Off))));
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("cam"))
                .is_ok(),
            "an off camera showed no start control"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomCamStateOff)).is_ok(),
            "an off camera is not named in Vietnamese"
        );
    }

    // Other abnormal/transient states localize their status; Running never does.
    for (state, key) in [
        (CameraState::Opening, K::RoomCamStateOpening),
        (CameraState::Stopped, K::RoomCamStateStopped),
    ] {
        app.meeting = Some(meeting(Some(reply(state))));
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(i18n::t(Lang::Vi, key)).is_ok(),
            "{state:?} did not show its localized status"
        );
    }

    // A recovering device is named as such in the current language, with its
    // counters (F9): the screen says "lost, retrying" rather than a stale "on".
    app.meeting = Some(meeting(Some(CameraReply {
        state: CameraState::Lost,
        counters: Counters {
            lost: 2,
            retries: 3,
            ..Counters::default()
        },
        last_error: None,
    })));
    {
        let mut ui = simulator(app::view(&app));
        let expected = camera_recovery_row(Lang::Vi, CameraState::Lost, 2, 3);
        assert!(
            ui.find(expected).is_ok(),
            "a recovering camera is not named on the screen"
        );
    }
    {
        // The counters are translated too, not an English template glued onto
        // a Vietnamese state word; the English row is still rendered in EN.
        let vi_row = camera_recovery_row(Lang::Vi, CameraState::Lost, 2, 3);
        let en_row = camera_recovery_row(Lang::En, CameraState::Lost, 2, 3);
        assert_ne!(en_row, vi_row, "the camera recovery row is not translated");
        assert!(
            !vi_row.contains("retries"),
            "the Vietnamese row kept English counters: {vi_row}"
        );
        app.lang = Lang::En;
        {
            let mut ui = simulator(app::view(&app));
            assert!(
                ui.find(en_row).is_ok(),
                "a recovering camera is not named in English"
            );
            assert!(
                ui.find(vi_row).is_err(),
                "the Vietnamese recovery row survived a switch to English"
            );
        }
        app.lang = Lang::Vi;
    }

    // Parked after the attempt budget (the live `lost 90 · retries 90` shape):
    // named as unavailable in the current language, and the dock offers to turn
    // it on again rather than showing a stop control for a device not held.
    app.meeting = Some(meeting(Some(CameraReply {
        state: CameraState::Paused,
        counters: Counters {
            lost: 5,
            retries: 5,
            ..Counters::default()
        },
        last_error: None,
    })));
    {
        let mut ui = simulator(app::view(&app));
        let expected = camera_recovery_row(Lang::Vi, CameraState::Paused, 5, 5);
        assert!(
            ui.find(expected).is_ok(),
            "a parked camera is not named on the screen"
        );
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("cam"))
                .is_ok(),
            "a parked camera did not offer to turn back on"
        );
    }

    // No supervisor: no control at all, the way a subscribe-only meeting shows
    // no microphone.
    app.meeting = Some(meeting(None));
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("cam"))
            .is_err(),
        "a meeting with no camera showed a control"
    );
}

/// The measurement block is an opt-in: its "room.stage" heading exists only
/// behind the `Stats` toggle, so six lines of counters cannot take a third of
/// the window from the Stage on every launch.
#[test]
fn the_measurement_lines_stay_behind_the_stats_toggle() {
    let meeting = Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    };
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(meeting);

    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomStage)).is_err(),
            "the measurement lines were drawn without the stats toggle"
        );
    }

    app.show_stats = true;
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomStage)).is_ok(),
            "the stats toggle did not reveal the measurement lines"
        );
    }
}

#[test]
fn the_dock_shows_the_camera_error_and_clears_it_when_the_camera_runs() {
    use crate::media::CameraReply;
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    const REASON: &str = "another application is using the camera";

    let meeting = |camera| Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    };
    // `iced_test` matches a text node by exact equality, so the assertion is the
    // catalogue's own sentence with the supervisor's reason substituted — the
    // exact string the meeting view must draw.
    let expected = || {
        i18n::fill(
            i18n::t(Lang::Vi, K::RoomCamError),
            &[("reason", REASON.to_string())],
        )
    };

    let mut app = app::test_model(Screen::Meeting);
    // A camera the supervisor cannot open: Lost, carrying the device's own reason
    // (a device held by another application). The reason must reach the screen,
    // not only the log, or a blocked toggle looks like a dead one.
    app.meeting = Some(meeting(Some(CameraReply {
        state: CameraState::Lost,
        counters: Counters::default(),
        last_error: Some(REASON.to_string()),
    })));
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(expected()).is_ok(),
            "a camera that could not open did not show the supervisor's reason"
        );
    }

    // Running again, and healthy: the reason clears on its own, so a recovered
    // camera does not keep a stale error on the dock.
    app.meeting = Some(meeting(Some(CameraReply {
        state: CameraState::Running,
        counters: Counters::default(),
        last_error: None,
    })));
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(expected()).is_err(),
            "a running camera still showed the stale reason"
        );
    }
}

#[test]
fn the_camera_recovery_row_retries_instead_of_toggling_the_camera_off() {
    use crate::media::CameraReply;
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    // The live shape: a device another application holds. `Lost` is `is_on()`,
    // so the dock's `ToggleCam` would compute `!is_on() == false` and *release*
    // the camera. The recovery row's button must emit `RetryCam`, whose handler
    // re-asserts "on" (fresh backoff/budget) and never closes the device.
    let meeting = |camera| Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    };

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(meeting(Some(CameraReply {
        state: CameraState::Lost,
        counters: Counters::default(),
        last_error: Some("another application is using the camera".to_string()),
    })));

    let retry = i18n::t(Lang::Vi, K::CommonRetry);
    let mut ui = simulator(app::view(&app));
    ui.click(retry)
        .expect("the recovery row's Retry was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::RetryCam]),
        "the recovery row's Retry must emit RetryCam, not the dock's ToggleCam: {messages:?}"
    );
}

#[test]
fn acknowledging_headphones_hides_the_echo_warning() {
    // The directive's visible warning is a statement about the audio path, not a
    // script: a participant who confirms they are on headphones stops seeing it
    // for the rest of this meeting (and only this meeting).
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: Some(crate::media::MicReply {
            sending: true,
            control_enabled: true,
        }),
        camera: None,
        stats: None,
        // The explicit `OPENROOM_AEC=off`/`headset-only` opt-out: the warning stands.
        aec: crate::media::AecChoice::HeadsetOnly,
        render: Default::default(),
    });

    // Un-acked: the warning and its acknowledgement are both on the dock.
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomEchoOff)).is_ok(),
            "a live microphone did not carry the echo warning"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomHeadphonesAck)).is_ok(),
            "the warning offered no way to acknowledge it"
        );
    }

    // Acknowledged: both are gone. The mic control stays — only the warning is
    // dismissed.
    app.headphones_ack = true;
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomEchoOff)).is_err(),
        "the warning survived the acknowledgement"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomHeadphonesAck)).is_err(),
        "the acknowledgement button survived the acknowledgement"
    );
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("mic"))
            .is_ok(),
        "acknowledging headphones must not remove the mic control"
    );
}

#[test]
fn a_recovering_camera_says_its_state_on_one_row() {
    // The defect: the header stacked the state+counter badge above the red reason,
    // two lines for one condition. They are one row now. If they are stacked
    // again the two texts no longer share a vertical centre, so that is what this
    // pins — not merely that both strings exist.
    use crate::media::CameraReply;
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    const REASON: &str = "the camera stopped producing frames";
    let meeting = |state| Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: Some(CameraReply {
            state,
            counters: Counters {
                lost: 5,
                retries: 5,
                ..Counters::default()
            },
            last_error: Some(REASON.to_string()),
        }),
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    };

    for state in [CameraState::Lost, CameraState::Paused] {
        let mut app = app::test_model(Screen::Meeting);
        app.meeting = Some(meeting(state));
        let mut ui = simulator(app::view(&app));

        let badge = ui
            .find(camera_recovery_row(Lang::Vi, state, 5, 5))
            .expect("the camera state row is not on screen");
        let reason = ui
            .find(i18n::fill(
                i18n::t(Lang::Vi, K::RoomCamError),
                &[("reason", REASON.to_string())],
            ))
            .expect("the camera reason is not on screen");

        let dy = (badge.bounds().center().y - reason.bounds().center().y).abs();
        assert!(
            dy < 4.0,
            "{state:?}: the camera state and its reason are on two lines (dy={dy})"
        );
    }
}

#[test]
fn a_stopped_share_lays_out_a_grid_of_named_cards() {
    // The Step-4 defect: after `WebHost` stopped sharing, two or three solid-black
    // 320x180 pictures sat in a five-wide row at ~1/5 width with no visible frame,
    // so the room read as one flat black rectangle with floating names. This
    // renders the real view for 2 and 3 peers and measures what is on screen: one
    // row of side-by-side cards with a real gutter between them, every card named.
    for count in [2usize, 3] {
        let names = ["WebHost", "WebViewer", "WebGuest"];
        let handle = crate::media::Handle::start(
            crate::media::Start {
                base: "https://meet.example".to_string(),
                room: "hop-1".to_string(),
                me: "me".to_string(),
                token: openroom_client_core::secret::Secret::new("tok_test"),
                cam: false,
                initial_mic_muted: false,
                mic_device: openroom_client_media::device_select::DeviceSelection::Default,
                speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
                camera_device: openroom_client_media::device_select::DeviceSelection::Default,
                display_name: String::new(),
                passcode: String::new(),
                camera_source_override: None,
                publish_override: None,
            },
            0,
        );
        let frames = handle.frames();
        let mut live = crate::screens::Live::new(handle, frames);
        for name in &names[..count] {
            live.layout.publishers.push(name.to_string());
            live.layout.names.insert(name.to_string(), name.to_string());
        }
        live.share.presenter = None;
        // Every peer but the last sends a solid-black picture; the last is
        // camera-less and must draw a named slate card.
        let black = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
        if let Ok(mut cells) = live.frames.lock() {
            cells.clear();
            cells.resize(count, None);
            for slot in 0..count.saturating_sub(1) {
                cells[slot] = Some((1, black.clone()));
            }
        }

        let mut app = app::test_model(Screen::Meeting);
        app.meeting = Some(Meeting {
            grid: Grid::new(30),
            fps: 30,
            name: "Me".into(),
            live: Some(live),
            mic: None,
            camera: None,
            stats: None,
            aec: Default::default(),
            render: Default::default(),
        });
        let mut ui = simulator(app::view(&app));

        // The canvas the cards sit in, and each card's real rectangle. The card
        // container carries a stable id, so this measures the cell the renderer
        // laid out rather than where a name's text happened to land.
        let canvas = ui
            .find(crate::screens::meeting::gallery_canvas_id())
            .expect("the gallery canvas is not on screen")
            .bounds();
        let mut cards = Vec::new();
        for slot in 0..count {
            let card = ui
                .find(crate::screens::meeting::gallery_cell_id(slot))
                .unwrap_or_else(|_| panic!("{count} peers: card {slot} is not on screen"))
                .bounds();
            assert!(
                card.width > 1.0 && card.height > 1.0,
                "{count} peers: card {slot} has no on-screen box"
            );
            cards.push(card);
        }

        // One row: every card shares a vertical band (not a stacked column).
        let y = cards[0].center().y;
        for (slot, card) in cards.iter().enumerate() {
            assert!(
                (card.center().y - y).abs() < 4.0,
                "{count} peers: card {slot} is on a second row"
            );
        }
        // A real gutter between adjacent cards: a zero gutter (the defect) or
        // overlapping cells fails here.
        for (slot, pair) in cards.windows(2).enumerate() {
            let gap = pair[1].x - (pair[0].x + pair[0].width);
            assert!(
                gap >= 10.0,
                "{count} peers: cards {slot}/{} are only {gap:.1} px apart",
                slot + 1
            );
        }
        // A real canvas margin: the first card starts clear of the canvas edge
        // and the last ends clear of the other. A grid flush to the edge fails.
        let left = cards[0].x - canvas.x;
        let right = (canvas.x + canvas.width) - (cards[count - 1].x + cards[count - 1].width);
        assert!(left >= 12.0, "{count} peers: only {left:.1} px left margin");
        assert!(
            right >= 12.0,
            "{count} peers: only {right:.1} px right margin"
        );

        // Every participant's name is inside its own card, so no name floats on
        // the shared canvas — the defect's "floating names" cannot pass.
        for (slot, name) in names[..count].iter().enumerate() {
            let name = ui
                .find(*name)
                .unwrap_or_else(|_| panic!("{count} peers: {name} is not on screen"))
                .bounds();
            let card = cards[slot].expand(0.5);
            assert!(
                name.is_within(&card),
                "{count} peers: {name:?} is outside its card ({card:?})"
            );
        }
    }
}

#[test]
fn a_rendered_screen_is_deterministic_and_theme_sensitive() {
    // Two renders of one view must agree byte for byte, and the dark theme must
    // not — that is what proves the renderer is painting our tokens rather than
    // a constant, without pinning a hash to this host's fonts. `matches_image`
    // writes the file on first use and compares on the next, which is exactly a
    // two-render comparison.
    let app = app::test_model(Screen::Welcome);
    let theme = app.theme();

    let path = std::env::temp_dir().join(format!("zr-ui-snapshot-{}.png", std::process::id()));

    let first = simulator(app::view(&app))
        .snapshot(&theme)
        .expect("render the welcome screen");
    assert!(
        first.matches_image(&path).expect("write the baseline"),
        "the baseline write should report a match"
    );

    let second = simulator(app::view(&app))
        .snapshot(&theme)
        .expect("render the welcome screen again");
    assert!(
        second
            .matches_image(&path)
            .expect("compare to the baseline"),
        "the same view rendered twice differs — the renderer is not deterministic"
    );

    let mut dark = app::test_model(Screen::Welcome);
    dark.dark = true;
    let dark = simulator(app::view(&dark))
        .snapshot(&dark.theme())
        .expect("render the dark theme");
    assert!(
        !dark.matches_image(&path).expect("compare the dark theme"),
        "the light and dark themes render identically — the tokens are not reaching the renderer"
    );

    // The baseline is a working file, not an artifact: leave the tree as found.
    let written = std::fs::read_dir(std::env::temp_dir())
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("zr-ui-snapshot-"))
        });
    for file in written {
        let _ = std::fs::remove_file(file);
    }
}

/// A subscribe-only meeting with no microphone, camera or session: the dock
/// draws only the share control (and leave), so the share tests exercise that
/// control without a publisher deciding anything.
fn plain_meeting() -> Meeting {
    Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    }
}

#[test]
fn the_share_control_starts_a_share_and_the_running_share_offers_to_stop() {
    use crate::media::ScreenReply;

    // Idle and backed: the control offers to start, and a press dispatches the
    // start command. A button left unwired would emit nothing here.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::dock_control_id("share"))
                .is_ok(),
            "an idle share showed no start control"
        );
        ui.click(crate::screens::meeting::dock_control_id("share"))
            .expect("the share control was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::ToggleShare]),
            "the share control must emit ToggleShare: {messages:?}"
        );
    }

    // Running: the status line says a share is live and the share control's own
    // face flips to stop — the one stop control on the bar, so there is exactly
    // one place to press rather than a duplicate on the status line too.
    app.screen_share = Some(ScreenReply {
        sharing: true,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomShareSharing)).is_ok(),
        "a running share did not say so on the dock"
    );
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("share"))
            .is_ok(),
        "a running share offered no stop"
    );
    ui.click(crate::screens::meeting::dock_control_id("share"))
        .expect("the stop control was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::ToggleShare]),
        "the stop control must emit ToggleShare: {messages:?}"
    );
}

#[test]
fn a_claim_in_flight_disables_the_share_control_and_refuses_a_second_press() {
    use crate::media::ScreenReply;

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: true,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("share"))
            .is_ok(),
        "a claim in flight was not named on the dock"
    );
    // The button carries no message while the claim is in flight: a second press
    // would queue behind the first and could not cancel it, so the control is
    // disabled and this click must produce nothing.
    let _ = ui.click(crate::screens::meeting::dock_control_id("share"));
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        messages.is_empty(),
        "a claiming share control dispatched a second command: {messages:?}"
    );
}

#[test]
fn a_publishing_meeting_with_no_screen_source_shows_a_transient_notice_on_press() {
    use crate::media::ScreenReply;

    // A meeting that publishes but has no screen source (a build without
    // `screen-wgc`, `OPENROOM_SCREEN` unset) reports `control:false`. The dock
    // no longer carries a permanent status line: the control stays pressable
    // and a press raises the 6 s `RoomShareUnavailable` notice instead.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: false,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    let unavailable = i18n::t(Lang::Vi, K::RoomShareUnavailable).to_string();
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(unavailable.clone()).is_err(),
            "the permanent share-unavailable status line is still on the dock"
        );
        ui.click(crate::screens::meeting::dock_control_id("share"))
            .expect("the share control was not pressable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::ToggleShare]),
            "the screen-source-less share control did not emit ToggleShare: {messages:?}"
        );
    }

    // The handler shows the transient notice and arms its auto-dismiss.
    let _ = app::update(&mut app, app::Message::ToggleShare);
    assert_eq!(
        app.notice.as_ref().map(|notice| notice.heading.as_str()),
        Some(unavailable.as_str()),
        "pressing share with no screen source did not raise the notice"
    );
    assert!(
        app.notice_delay.is_some(),
        "the share-unavailable notice did not arm its auto-dismiss"
    );
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(unavailable.clone()).is_ok(),
            "the transient share-unavailable notice is not drawn"
        );
    }
    // Auto-dismiss expires it after the 6 s TTL.
    let _ = app::update(&mut app, app::Message::NoticeExpired);
    assert!(
        app.notice.is_none(),
        "the share-unavailable notice did not auto-dismiss"
    );
}

#[test]
fn a_share_failure_shows_one_dismissible_line_and_clears() {
    use crate::media::ScreenReply;

    const REASON: &str = "the display is busy";
    let expected = || {
        i18n::fill(
            i18n::t(Lang::Vi, K::RoomShareError),
            &[("reason", REASON.to_string())],
        )
    };

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: Some(REASON.to_string()),
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(expected()).is_ok(),
            "a failed share did not show the send thread's reason"
        );
        ui.click(i18n::t(Lang::Vi, K::CommonDismiss))
            .expect("the share error's Dismiss was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::DismissShareError]),
            "the Dismiss action must emit DismissShareError: {messages:?}"
        );
    }

    // The handler itself clears the sentence, not a hand-built reply: a
    // DismissShareError arm that stopped clearing would fail here.
    let _ = app::update(&mut app, app::Message::DismissShareError);
    assert!(
        app.screen_share
            .as_ref()
            .expect("a share reply")
            .error
            .is_none(),
        "DismissShareError did not clear the failure"
    );
    // Cleared: the line is gone, so a recovered share does not keep a stale
    // failure on the dock (the discipline the camera banner follows).
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(expected()).is_err(),
        "a cleared share still showed the stale failure"
    );
}

#[test]
fn a_multi_line_share_reason_is_folded_to_one_line() {
    use crate::media::ScreenReply;

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: Some("first line\nsecond line".to_string()),
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    let mut ui = simulator(app::view(&app));
    let folded = i18n::fill(
        i18n::t(Lang::Vi, K::RoomShareError),
        &[("reason", "first line".to_string())],
    );
    let unfurled = i18n::fill(
        i18n::t(Lang::Vi, K::RoomShareError),
        &[("reason", "first line\nsecond line".to_string())],
    );
    assert!(
        ui.find(folded).is_ok(),
        "the share banner did not draw the reason's first line"
    );
    assert!(
        ui.find(unfurled).is_err(),
        "a pasted multi-line reason split the one-line share banner"
    );
}

#[test]
fn a_remote_presenter_this_client_cannot_see_is_named_on_the_dock() {
    use crate::media::ScreenReply;

    // A presenter the client does not subscribe to: `is_presenting()` is false,
    // so the Stage draws the camera grid and the dock is the only place the
    // room's share shows. The dock names the presenter so a Share press is not a
    // mystery.
    let mut app = app::test_model(Screen::Meeting);
    let mut meeting = presenting_meeting();
    if let Some(live) = meeting.live.as_mut() {
        live.layout.publishers.clear();
        live.layout.names.clear();
        live.share.presenter = Some("ghost".to_string());
    }
    app.meeting = Some(meeting);
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    {
        let mut ui = simulator(app::view(&app));
        let expected = i18n::fill(
            i18n::t(Lang::Vi, K::StageSharing),
            &[("name", "ghost".to_string())],
        );
        assert!(
            ui.find(expected).is_ok(),
            "a remote presenter this client cannot see was not named on the dock"
        );
    }

    // A subscribed presenter draws the Stage, whose own bar already names them:
    // the dock stays quiet so the name is not printed twice.
    app.meeting = Some(presenting_meeting());
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(crate::screens::meeting::dock_status_id()).is_err(),
        "the dock duplicated the Stage bar's presenter name"
    );
}

#[test]
fn an_interactive_join_draws_the_share_control_even_when_the_camera_is_lost() {
    use crate::media::{AecChoice, CameraReply};
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    // The operator's report: a normal interactive join with the webcam busy in
    // another app (camera Lost), and the dock drew no Share button at all. A
    // product meeting now reports a share reply from its first tick, and the
    // dock must draw it inside the shipped 980x640 window whatever the camera
    // did.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: Some(CameraReply {
            state: CameraState::Lost,
            counters: Counters::default(),
            last_error: Some("the camera is busy".into()),
        }),
        stats: None,
        aec: AecChoice::HeadsetOnly,
        render: Default::default(),
    });
    // The exact reply a product meeting emits on its first tick with a screen
    // source: taken from the real function, so this test fails if that first
    // reply stops backing the control.
    app.screen_share = Some(crate::media::initial_screen_reply(true));
    assert!(
        app.screen_share.as_ref().is_some_and(|r| r.control),
        "a product meeting with a screen offer must start with a backed Share control"
    );

    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let dock = ui
        .find(crate::screens::meeting::dock_id())
        .expect("the dock is not on screen")
        .bounds();
    let share = ui
        .find(crate::screens::meeting::dock_control_id("share"))
        .expect("a normal join with a lost camera drew no Share control")
        .bounds();
    assert!(
        share.width > 1.0 && share.height > 1.0,
        "the Share control has no on-screen box: {share:?}"
    );
    assert!(
        share.x >= 0.0
            && share.y >= 0.0
            && share.x + share.width <= 980.5
            && share.y + share.height <= 640.5
            && share.is_within(&dock),
        "the Share control is outside the dock or the 980x640 window: {share:?} dock {dock:?}"
    );
    // And it is the action the dock offers, not a dead label.
    ui.click(crate::screens::meeting::dock_control_id("share"))
        .expect("the Share control was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::ToggleShare]),
        "the Share control must emit ToggleShare: {messages:?}"
    );
}

#[test]
fn the_dock_stays_in_bounds_with_no_overlapping_controls_at_the_shipped_window_size() {
    use crate::media::{AecChoice, CameraReply, MicReply, ScreenReply};
    use openroom_client_media::camera_supervisor::{CameraState, Counters};

    // The widest the dock gets: a name, a share failure line, the echo warning,
    // and all four controls, at the window the app actually opens (980x640,
    // `main.rs`).
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: Some(MicReply {
            sending: true,
            control_enabled: true,
        }),
        camera: Some(CameraReply {
            state: CameraState::Running,
            counters: Counters::default(),
            last_error: None,
        }),
        stats: None,
        aec: AecChoice::HeadsetOnly,
        render: Default::default(),
    });
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: Some("the display is busy".to_string()),
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    // The picker is no longer part of the dock (it is an overlay), so the dock's
    // own width is what this measures: a name, a share failure line, the echo
    // warning, and the four controls.
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let dock = ui
        .find(crate::screens::meeting::dock_id())
        .expect("the dock is not on screen")
        .bounds();
    assert!(
        dock.x >= 0.0
            && dock.y >= 0.0
            && dock.x + dock.width <= 980.5
            && dock.y + dock.height <= 640.5,
        "the dock is not within the 980x640 window: {dock:?}"
    );
    let mut rects = Vec::new();
    for id in ["mic", "cam", "share", "leave"] {
        let r = ui
            .find(crate::screens::meeting::dock_control_id(id))
            .unwrap_or_else(|_| panic!("the {id} control is not on screen"))
            .bounds();
        assert!(
            r.width > 1.0 && r.height > 1.0,
            "the {id} control has no on-screen box: {r:?}"
        );
        assert!(
            r.is_within(&dock),
            "the {id} control is outside the dock: {r:?}"
        );
        rects.push((id, r));
    }
    // Left to right in the row, with a real gap or zero overlap: two controls
    // sharing pixels fails here.
    for pair in rects.windows(2) {
        let (a_id, a) = pair[0];
        let (b_id, b) = pair[1];
        assert!(
            a.x + a.width <= b.x + 0.5,
            "{a_id} and {b_id} overlap: {a:?} {b:?}"
        );
    }
}

#[test]
fn the_share_button_always_opens_the_picker() {
    use crate::media::ScreenReply;
    use openroom_client_media::screen_source::{CaptureTarget, TargetLabel};

    // A 1-monitor meeting: Share must still open the picker, never auto-start
    // the only display. The control keeps emitting ToggleShare; the model turns
    // that into "open the picker".
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    app.share_targets = vec![(
        CaptureTarget::Primary,
        TargetLabel::Monitor {
            number: 1,
            size: Some((1920, 1080)),
            primary: true,
        },
    )];
    {
        let mut ui = simulator(app::view(&app));
        ui.click(crate::screens::meeting::dock_control_id("share"))
            .expect("the share control was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::ToggleShare]),
            "the share control must emit ToggleShare: {messages:?}"
        );
    }

    // With the picker open (the state ToggleShare produces), the panel is on
    // screen with both sections and the monitor row, all inside the window.
    app.share_picker_open = true;
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let window = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 980.0,
        height: 640.0,
    };
    let panel = ui
        .find(crate::screens::meeting::share_picker_id())
        .expect("the picker panel is not on screen")
        .bounds();
    assert!(
        panel.is_within(&window),
        "the picker panel is outside the 980x640 window: {panel:?}"
    );
    for text in [
        i18n::t(Lang::Vi, K::RoomSharePickerTitle),
        i18n::t(Lang::Vi, K::RoomSharePickerScreens),
        i18n::t(Lang::Vi, K::RoomSharePickerTabs),
        i18n::t(Lang::Vi, K::RoomSharePickerWindows),
        i18n::t(Lang::Vi, K::RoomSharePickerRefresh),
        i18n::t(Lang::Vi, K::RoomSharePickerCancel),
    ] {
        let found = ui
            .find(text)
            .unwrap_or_else(|_| panic!("the picker did not draw {text:?}"))
            .bounds();
        assert!(
            found.is_within(&window),
            "{text:?} is outside the 980x640 window: {found:?}"
        );
    }
    let row = ui
        .find(crate::screens::meeting::share_picker_row_id(0))
        .expect("the picker drew no monitor row")
        .bounds();
    assert!(
        row.is_within(&window),
        "the monitor row is outside the 980x640 window: {row:?}"
    );
}

#[test]
fn the_picker_lists_screens_and_windows_and_starts_the_chosen_window() {
    use crate::media::ScreenReply;
    use openroom_client_media::screen_source::{CaptureTarget, TargetLabel};

    let window_target = CaptureTarget::Window {
        hwnd: 0x1234,
        process_name: "chrome.exe".to_string(),
        class_name: "Chrome_WidgetWin_1".to_string(),
        minimized: true,
        width: 1280,
        height: 720,
    };
    let window_title = "OpenRoomShareTarget";
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    app.share_targets = vec![
        (
            CaptureTarget::Primary,
            TargetLabel::Monitor {
                number: 1,
                size: Some((1920, 1080)),
                primary: true,
            },
        ),
        (
            window_target.clone(),
            TargetLabel::Window {
                title: window_title.to_string(),
                process_name: "chrome.exe".to_string(),
                minimized: true,
            },
        ),
    ];
    app.share_tabs = vec![openroom_client_media::window_tabs::BrowserTabInfo {
        hwnd: 0x1234,
        browser_name: "Chrome".to_string(),
        window_title: "Inbox - Gmail".to_string(),
        tab_title: "Inbox (2)".to_string(),
        tab_index: 0,
        runtime_id: vec![1, 2, 3],
        is_active: true,
    }];
    app.share_picker_open = true;

    let window = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 980.0,
        height: 640.0,
    };

    // The window's title is on screen, inside the window, and clicking its row
    // starts exactly that window.
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        let title = ui
            .find(window_title)
            .expect("the picker did not list the window title")
            .bounds();
        assert!(
            title.is_within(&window),
            "the window title is outside the 980x640 window: {title:?}"
        );
        // The window row badges its process name and (being minimized) its
        // Minimized pill, and the browser-tabs section heads the tab row.
        assert!(
            ui.find("chrome.exe").is_ok(),
            "the window row drew no process-name badge"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomSharePickerMinimized))
                .is_ok(),
            "the minimized window row drew no Minimized pill"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomSharePickerTabs)).is_ok(),
            "the picker drew no browser-tabs section"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomSharePickerTabActive))
                .is_ok(),
            "the active tab row drew no Active pill"
        );
        // Row 1 is the window (row 0 is the monitor), by its index in `targets`.
        ui.click(crate::screens::meeting::share_picker_row_id(1))
            .expect("the window row was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(
                messages.as_slice(),
                [app::Message::StartShare(target)] if *target == window_target
            ),
            "the window row must emit StartShare(window): {messages:?}"
        );
    }

    // The tab row: clicking it starts a share on that tab, named as a
    // browser-tab target carrying the tab's own facts.
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        ui.find("[Chrome] Inbox (2)")
            .expect("the picker did not list the browser tab");
        ui.click(crate::screens::meeting::share_picker_tab_row_id(0))
            .expect("the browser-tab row was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        let tab_target = CaptureTarget::BrowserTab {
            hwnd: 0x1234,
            browser_name: "Chrome".to_string(),
            window_title: "Inbox - Gmail".to_string(),
            tab_title: "Inbox (2)".to_string(),
            tab_index: 0,
            runtime_id: vec![1, 2, 3],
        };
        assert!(
            matches!(
                messages.as_slice(),
                [app::Message::StartShare(target)] if *target == tab_target
            ),
            "the tab row named the wrong tab: {messages:?}"
        );
    }

    // Cancel closes the picker without starting anything.
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        ui.click(crate::screens::meeting::share_picker_cancel_id())
            .expect("the picker's Cancel was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::CloseSharePicker]),
            "Cancel must emit CloseSharePicker: {messages:?}"
        );
    }

    // Refresh re-enumerates the targets.
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        ui.click(crate::screens::meeting::share_picker_refresh_id())
            .expect("the picker's Refresh was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::RefreshShareTargets]),
            "Refresh must emit RefreshShareTargets: {messages:?}"
        );
    }
}

#[test]
fn the_device_modal_lists_every_kind_and_its_rows_switch_that_kind() {
    use openroom_client_media::device_select::{
        DeviceId, DeviceInfo, DeviceInventory, DeviceKind, DeviceSelection,
    };

    // One device per section: a row wired to the wrong kind would send another
    // kind's pick, which the message assertions below catch.
    let mic = DeviceId::new("mic-1");
    let speaker = DeviceId::new("spk-1");
    let camera = DeviceId::new("cam-1");
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.devices = DeviceInventory {
        mics: vec![DeviceInfo {
            id: mic.clone(),
            label: "Mic One".into(),
            is_default: false,
        }],
        speakers: vec![DeviceInfo {
            id: speaker.clone(),
            label: "Speaker One".into(),
            is_default: false,
        }],
        cameras: vec![DeviceInfo {
            id: camera.clone(),
            label: "Camera One".into(),
            is_default: false,
        }],
    };
    app.devices_open = true;

    // Every section is drawn, and each listed device is a real clickable row.
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        for heading in [
            K::RoomDevicesMics,
            K::RoomDevicesSpeakers,
            K::RoomDevicesCameras,
        ] {
            ui.find(i18n::t(Lang::Vi, heading))
                .unwrap_or_else(|_| panic!("the modal did not draw {heading:?}"));
        }
        for dev in ["Mic One", "Speaker One", "Camera One"] {
            ui.find(dev)
                .unwrap_or_else(|_| panic!("the modal did not draw the row {dev:?}"));
        }
        ui.click(crate::screens::meeting::device_picker_row_id(
            DeviceKind::Mic,
            1,
        ))
        .expect("the microphone row was not clickable");
        ui.click(crate::screens::meeting::device_picker_row_id(
            DeviceKind::Speaker,
            1,
        ))
        .expect("the speaker row was not clickable");
        ui.click(crate::screens::meeting::device_picker_row_id(
            DeviceKind::Camera,
            1,
        ))
        .expect("the camera row was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert_eq!(messages.len(), 3, "not one message per row: {messages:?}");
        assert!(
            matches!(&messages[0], app::Message::PickMic(DeviceSelection::Specific(id)) if id.as_str() == "mic-1"),
            "the microphone row sent {:?}",
            messages[0]
        );
        assert!(
            matches!(&messages[1], app::Message::PickSpeaker(DeviceSelection::Specific(id)) if id.as_str() == "spk-1"),
            "the speaker row sent {:?}",
            messages[1]
        );
        assert!(
            matches!(&messages[2], app::Message::PickCamera(DeviceSelection::Specific(id)) if id.as_str() == "cam-1"),
            "the camera row sent {:?}",
            messages[2]
        );
    }

    // Refresh asks for a fresh inventory, and Close dismisses the modal.
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        ui.click(crate::screens::meeting::device_picker_refresh_id())
            .expect("the modal's Refresh was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::RefreshDevices]),
            "Refresh must emit RefreshDevices: {messages:?}"
        );
    }
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        ui.click(crate::screens::meeting::device_picker_cancel_id())
            .expect("the modal's Close was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::CloseDevices]),
            "Close must emit CloseDevices: {messages:?}"
        );
    }

    // The header control is the modal's door, and it is drawn only for a live
    // meeting: with no media handle there would be nothing to switch.
    let mut header_app = app::test_model(Screen::Meeting);
    header_app.meeting = Some(presenting_meeting());
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&header_app),
        );
        ui.click(crate::screens::meeting::devices_button_id())
            .expect("the header device control was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::ToggleDevices]),
            "the header control must emit ToggleDevices: {messages:?}"
        );
    }
}

#[test]
fn a_closed_window_share_returns_to_the_gallery_with_one_notice() {
    use crate::media::ScreenReply;

    // A live local share with its own preview: the fixture really is on the
    // Stage, so "back to the gallery" is a transition rather than a state that
    // holds for any screen reply.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(local_share_meeting());
    app.capture_excluded = true;
    app.screen_share = Some(ScreenReply {
        sharing: true,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    assert!(
        app.meeting
            .as_ref()
            .is_some_and(|meeting| meeting.is_presenting()),
        "the fixture must be on the Stage before the window closes"
    );

    // What the runtime does with `ScreenEnd::TargetClosed`: the capture
    // thread's preview is cleared, the share is no longer live, and the flag
    // says why. `is_presenting` is the fact `meeting::stage` reads to choose
    // the grid over the Stage, so this is the gallery return.
    if let Some(live) = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
    {
        let mut slot = live.preview.lock().expect("the preview slot");
        *slot = None;
    }
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: true,
        tab_paused: false,
        tab_closed: false,
    });

    let mut ui = simulator(app::view(&app));
    // `Simulator` has no count selectors in this version, so the exactly-once
    // claim is made as presence plus the absence of the sharing sentence the
    // closed share must have replaced.
    let notice = i18n::t(Lang::Vi, K::RoomShareWindowClosed);
    let found = ui
        .find(notice)
        .expect("a closed window share was not named on the dock")
        .bounds();
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomShareSharing)).is_err(),
        "a closed window share still claimed to be sharing"
    );
    assert!(
        app.meeting
            .as_ref()
            .is_some_and(|meeting| !meeting.is_presenting()),
        "a closed window share did not return to the gallery"
    );
    let dock = ui
        .find(crate::screens::meeting::dock_id())
        .expect("the dock is not on screen")
        .bounds();
    assert!(
        found.is_within(&dock),
        "the closed-window notice is outside the dock: {found:?} dock {dock:?}"
    );
}

/// A local share's own preview is what a share this client runs puts on the
/// Stage, and it is drawn only when the window is verifiably out of the
/// captured display. When the exclusion was refused, drawing it would mirror
/// the display inside itself, so the Stage shows the `stage.blocked` card.
/// Reverting the `LocalShare.excluded` gate in `meeting::stage` fails this.
#[test]
fn a_local_share_is_drawn_only_when_the_window_is_excluded() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(local_share_meeting());
    app.screen_share = Some(crate::media::ScreenReply {
        sharing: true,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });

    // Not excluded: the preview is withheld, and the Stage says why.
    app.capture_excluded = false;
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(i18n::t(Lang::Vi, K::StageBlocked)).is_ok(),
            "an unexcluded local share did not show the blocked card"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::StageWaiting)).is_err(),
            "an unexcluded local share claimed to be waiting for a keyframe"
        );
    }

    // Excluded: the preview is safe, so the Stage draws it and not the card.
    // Only the absence of the blocked card would also hold if the Stage hid the
    // preview whenever this client shares at all; the absence of the waiting card
    // is what proves the picture itself is drawn.
    app.capture_excluded = true;
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(i18n::t(Lang::Vi, K::StageBlocked)).is_err(),
            "an excluded local share still withheld its preview"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::StageWaiting)).is_err(),
            "an excluded local share drew a card instead of its preview"
        );
    }
}

/// A meeting running its own share: the capture thread's preview slot is what
/// `local_stage` reads, so the Stage has a picture with no remote presenter.
fn local_share_meeting() -> Meeting {
    let handle = crate::media::Handle::start(
        crate::media::Start {
            base: "https://meet.example".to_string(),
            room: "hop-1".to_string(),
            me: "me".to_string(),
            token: openroom_client_core::secret::Secret::new("tok_test"),
            cam: false,
            initial_mic_muted: false,
            mic_device: openroom_client_media::device_select::DeviceSelection::Default,
            speaker_device: openroom_client_media::device_select::DeviceSelection::Default,
            camera_device: openroom_client_media::device_select::DeviceSelection::Default,
            display_name: String::new(),
            passcode: String::new(),
            camera_source_override: None,
            publish_override: None,
        },
        0,
    );
    let frames = handle.frames();
    let live = crate::screens::Live::new(handle, frames);
    let picture = std::sync::Arc::new(openroom_client_media::frame::YuvFrame::black(320, 180));
    if let Ok(mut slot) = live.preview.lock() {
        *slot = Some(crate::screen::PreviewFrame {
            generation: 1,
            frame: picture,
        });
    }
    Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: Some(live),
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    }
}

#[test]
fn the_collab_drawer_draws_beside_the_stage_and_stays_in_the_window() {
    use openroom_proto::ws::{ChatLine, RosterEntry};

    let entry = |id: &str, name: &str, role: &str, hand: bool, mic_muted: bool| RosterEntry {
        participant_id: id.into(),
        name: name.into(),
        role: role.into(),
        mic_muted,
        camera_off: false,
        host_muted: false,
        hand_raised: hand,
        speaking: false,
    };

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    });
    app.roster = vec![
        entry("me", "An", "host", false, false),
        entry("bob", "Bob", "guest", true, true),
    ];
    app.chat = vec![ChatLine {
        msg_id: "1".into(),
        sender_id: "bob".into(),
        sender_name: "Bob".into(),
        sent_at_ms: 0,
        text: "xin chao".into(),
    }];
    app.panel = Some(crate::screens::PanelTab::People);

    // Participants: the panel draws beside the meeting column, inside the window.
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let panel = ui
        .find(crate::screens::meeting::panel_id())
        .expect("the drawer is not on screen")
        .bounds();
    let dock = ui
        .find(crate::screens::meeting::dock_id())
        .expect("the dock is not on screen")
        .bounds();
    assert!(
        panel.x >= 0.0
            && panel.y >= 0.0
            && panel.x + panel.width <= 980.5
            && panel.y + panel.height <= 640.5,
        "the drawer is outside the 980x640 window: {panel:?}"
    );
    assert!(
        panel.x >= dock.x + dock.width - 0.5,
        "the drawer overlaps the meeting column instead of sitting beside it: panel {panel:?} dock {dock:?}"
    );
    let people_tab = ui
        .find(crate::screens::meeting::panel_tab_id("people"))
        .expect("the Participants tab did not draw")
        .bounds();
    let chat_tab = ui
        .find(crate::screens::meeting::panel_tab_id("chat"))
        .expect("the Chat tab did not draw")
        .bounds();
    // VI labels ("Thành viên" / "Chat") must not wrap to 2–3 lines in the
    // 344 px drawer: single-line tabs share one compact height.
    assert!(
        people_tab.height < 44.0 && chat_tab.height < 44.0,
        "drawer tabs wrapped to multiple lines: people {people_tab:?} chat {chat_tab:?}"
    );
    assert!(
        (people_tab.height - chat_tab.height).abs() < 1.0,
        "drawer tabs have mismatched heights (a wrapped label): people {people_tab:?} chat {chat_tab:?}"
    );
    // The Vietnamese label, the count badge and the segmented pill must be
    // content-sized. iced clamps child layout nodes to the parent's offer, so
    // mere containment cannot catch the pre-fix squeeze (a clamped label and a
    // zero-width badge still pass is_within): check the pill hugs its two tabs,
    // the label keeps its natural width, and the badge has a real box.
    let tabs = ui
        .find(crate::screens::meeting::panel_tabs_id())
        .expect("the segmented tab pill did not draw")
        .bounds();
    assert!(
        (tabs.width - (people_tab.width + chat_tab.width + 2.0 + 6.0)).abs() < 0.5,
        "segmented pill does not hug its tabs: pill {tabs:?} people {people_tab:?} chat {chat_tab:?}"
    );
    let people_label = ui
        .find(i18n::t(Lang::Vi, K::RoomPeople))
        .expect("the VI Participants label did not draw")
        .bounds();
    let natural_label_widget: iced::Element<'_, app::Message> =
        iced::widget::text(i18n::t(Lang::Vi, K::RoomPeople))
            .size(12)
            .wrapping(iced::widget::text::Wrapping::None)
            .into();
    let mut natural_ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (400.0_f32, 100.0_f32),
        natural_label_widget,
    );
    let natural_label = natural_ui
        .find(i18n::t(Lang::Vi, K::RoomPeople))
        .expect("the natural-width VI label did not draw")
        .bounds();
    assert!(
        (people_label.width - natural_label.width).abs() < 0.5,
        "drawer Participants label was clamped: laid out {people_label:?} natural {natural_label:?}"
    );
    assert!(
        people_label.is_within(&people_tab),
        "drawer Participants label is clipped outside its tab: label {people_label:?} tab {people_tab:?}"
    );
    let people_badge = ui
        .find(crate::screens::meeting::panel_tab_badge_id("people"))
        .expect("the Participants count badge did not draw")
        .bounds();
    assert!(
        people_badge.width > 8.0 && people_badge.height > 4.0,
        "drawer Participants badge collapsed: badge {people_badge:?} tab {people_tab:?}"
    );
    assert!(
        people_badge.is_within(&people_tab),
        "drawer Participants badge is clipped outside its tab: badge {people_badge:?} tab {people_tab:?}"
    );
    assert!(
        ui.find("Bob").is_ok(),
        "the roster did not name the participant"
    );
    // The simulator holds an immutable borrow of `app`; release it before
    // switching the tab and building the second view.
    drop(ui);

    // Chat: the transcript and the composer both draw.
    app.panel = Some(crate::screens::PanelTab::Chat);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::chat_input_id()).is_ok(),
        "the chat composer did not draw"
    );
    assert!(
        ui.find("xin chao").is_ok(),
        "the chat transcript did not draw its line"
    );
}

#[test]
fn the_raise_hand_control_is_drawn_and_emits_its_toggle() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());

    // Hand down: the control is drawn, and pressing it emits the toggle. Its
    // label is a tooltip now (pinned in meeting.rs's face test), so the control
    // is found by its id.
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let dock = ui
        .find(crate::screens::meeting::dock_id())
        .expect("the dock is not on screen")
        .bounds();
    let hand = ui
        .find(crate::screens::meeting::dock_control_id("hand"))
        .expect("a live meeting drew no Raise hand control")
        .bounds();
    assert!(
        hand.width > 1.0 && hand.height > 1.0,
        "the hand control has no on-screen box: {hand:?}"
    );
    assert!(
        hand.is_within(&dock),
        "the hand control is outside the dock: {hand:?}"
    );
    ui.click(crate::screens::meeting::dock_control_id("hand"))
        .expect("the Raise hand control was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::ToggleHand]),
        "the hand control must emit ToggleHand: {messages:?}"
    );

    // Hand up: the control stays drawn (its face flips to "lower hand").
    app.hand_raised = true;
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::dock_control_id("hand"))
            .is_ok(),
        "a raised hand lost its control"
    );
}

#[test]
fn the_pen_dock_stays_hidden_until_the_dock_control_arms_it() {
    use crate::pen::{PenMsg, PenTool};

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    // Joining a room must not arm the pen (the mission's contract).
    assert!(!app.pen.armed);

    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::pen_dock_id()).is_err(),
        "the floating pen dock is drawn before the pen is armed"
    );
    ui.click(crate::screens::meeting::dock_control_id("pen"))
        .expect("the dock's Pen control was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(
            messages.as_slice(),
            [app::Message::Pen(PenMsg::Tool(PenTool::Pen))]
        ),
        "the Pen control must emit Pen(Tool(Pen)): {messages:?}"
    );

    // Armed: the floating dock is drawn, and its tools are inside it.
    app.pen.toggle_armed();
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let dock = ui
        .find(crate::screens::meeting::pen_dock_id())
        .expect("the armed pen drew no floating dock")
        .bounds();
    assert!(
        dock.width > 1.0 && dock.height > 1.0,
        "the pen dock has no on-screen box: {dock:?}"
    );
    let text_tool = ui
        .find(crate::screens::meeting::pen_tool_id(PenTool::Text))
        .expect("the pen dock drew no text tool")
        .bounds();
    assert!(
        text_tool.is_within(&dock),
        "the text tool is outside the pen dock: {text_tool:?}"
    );
}

#[test]
fn the_pen_dock_belongs_to_the_meeting_only() {
    let app = app::test_model(Screen::Welcome);
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(crate::screens::meeting::pen_dock_id()).is_err(),
        "the pen dock leaked onto the welcome screen"
    );
}

/// A seated phase for the moderation tests: the identity `App::me` and
/// `App::my_role` read. The token is never used on the view path.
fn seated(
    participant: &str,
    role: openroom_client_core::join::Role,
) -> openroom_client_core::join::JoinPhase {
    openroom_client_core::join::JoinPhase::Seated(openroom_client_core::join::Seated {
        room_id: "hop-1".into(),
        participant_id: participant.into(),
        display_name: "An".into(),
        role,
        token: openroom_client_core::secret::Secret::new("tok_test"),
    })
}

/// A roster row with the flags at their defaults, so a test sets only what it
/// reads.
fn peer(id: &str, name: &str, role: &str, host_muted: bool) -> openroom_proto::ws::RosterEntry {
    openroom_proto::ws::RosterEntry {
        participant_id: id.into(),
        name: name.into(),
        role: role.into(),
        mic_muted: false,
        camera_off: false,
        host_muted,
        hand_raised: false,
        speaking: false,
    }
}

#[test]
fn a_host_sees_the_moderation_controls_and_a_guest_does_not() {
    use openroom_client_core::join::Role;

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.phase = seated("me", Role::Host);
    app.roster = vec![
        peer("me", "An", "host", false),
        peer("bob", "Bob", "guest", false),
    ];
    app.panel = Some(crate::screens::PanelTab::People);

    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::host_lock_id()).is_ok(),
        "a host was not offered the lock control"
    );
    assert!(
        ui.find(crate::screens::meeting::roster_action_id("bob-mic"))
            .is_ok(),
        "a host was not offered a per-peer action"
    );
    drop(ui);

    // A guest sees neither the header switch nor a per-peer action.
    app.phase = seated("me", Role::Guest);
    app.roster = vec![
        peer("me", "An", "guest", false),
        peer("bob", "Bob", "host", false),
    ];
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::host_lock_id()).is_err(),
        "a guest was offered the host lock control"
    );
    assert!(
        ui.find(crate::screens::meeting::roster_action_id("bob-mic"))
            .is_err(),
        "a guest was offered a per-peer action"
    );
    drop(ui);

    // The lock badge is room-wide: a locked room shows it to a guest, who still
    // gets none of the moderator controls.
    app.room_locked = true;
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::room_lock_badge_id())
            .is_ok(),
        "a guest did not see the room-lock badge"
    );
    assert!(
        ui.find(crate::screens::meeting::host_lock_id()).is_err(),
        "a locked room offered a guest the host lock control"
    );
    drop(ui);
    app.room_locked = false;

    // A co-host may moderate guests only (the server's rule): the host row
    // offers no per-peer action, a guest row does.
    app.phase = seated("me", Role::CoHost);
    app.roster = vec![
        peer("me", "An", "cohost", false),
        peer("boss", "Boss", "host", false),
    ];
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::roster_action_id("boss-mic"))
            .is_err(),
        "a co-host was offered a per-peer action on the host"
    );
    drop(ui);

    app.roster = vec![
        peer("me", "An", "cohost", false),
        peer("bob", "Bob", "guest", false),
    ];
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::roster_action_id("bob-mic"))
            .is_ok(),
        "a co-host was not offered a per-peer action on a guest"
    );
}

#[test]
fn a_refused_moderation_is_shown_and_dismissible() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());

    let _ = app::update(
        &mut app,
        app::Message::Net(crate::net::Event::Moderated(Err(
            openroom_client_core::http::ApiError::Refused(
                openroom_client_core::join::JoinFailure::Refused {
                    server_says: "not permitted".into(),
                },
            ),
        ))),
    );
    assert!(
        app.moderation_notice
            .as_deref()
            .is_some_and(|sentence| sentence.contains("not permitted")),
        "a refused moderation call was swallowed: {:?}",
        app.moderation_notice
    );

    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::moderation_notice_id())
            .is_ok(),
        "the refusal line was not drawn on the meeting screen"
    );
    ui.click(crate::screens::meeting::moderation_dismiss_id())
        .expect("the refusal line's Dismiss was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::DismissModeration]),
        "Dismiss must emit DismissModeration: {messages:?}"
    );

    let _ = app::update(&mut app, app::Message::DismissModeration);
    assert!(
        app.moderation_notice.is_none(),
        "Dismiss did not clear the refusal line"
    );
}

#[test]
fn a_moderator_arms_and_confirms_a_removal() {
    use openroom_client_core::join::Role;

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.phase = seated("me", Role::Host);
    app.roster = vec![
        peer("me", "An", "host", false),
        peer("bob", "Bob", "guest", false),
    ];
    app.panel = Some(crate::screens::PanelTab::People);

    // The Remove action only arms the confirmation; it sends nothing yet.
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    ui.click(crate::screens::meeting::roster_action_id("bob-remove"))
        .expect("the Remove action was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::ArmRemove(id)] if id.as_str() == "bob"),
        "Remove must arm the confirmation: {messages:?}"
    );

    // Armed: the confirmation draws and confirming emits the removal.
    app.remove_pending = Some("bob".into());
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::remove_confirm_id("bob"))
            .is_ok(),
        "the armed row drew no confirmation"
    );
    ui.click(crate::screens::meeting::remove_confirm_id("bob"))
        .expect("the confirmation was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(
            messages.as_slice(),
            [app::Message::Moderate(crate::net::ModAction::Remove(id))] if id.as_str() == "bob"
        ),
        "confirming must emit the removal: {messages:?}"
    );
}

#[test]
fn the_picker_offers_a_system_audio_checkbox_that_sets_the_preference() {
    use crate::media::{ScreenReply, ShareAudioReply};
    use openroom_client_media::screen_source::{CaptureTarget, TargetLabel};

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    app.share_targets = vec![(
        CaptureTarget::Primary,
        TargetLabel::Monitor {
            number: 1,
            size: Some((1920, 1080)),
            primary: true,
        },
    )];
    app.share_picker_open = true;
    assert!(
        !app.share_audio_enabled,
        "the fixture must start with system audio off"
    );

    let window = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 980.0,
        height: 640.0,
    };

    // The thread reported a capture backend: the checkbox is offered enabled,
    // and a press sets the preference. The capability comes from the reply, not
    // from a build-wide global, so this fixture drives the enabled branch even
    // on the test build with no `audio-device`.
    app.share_audio = Some(ShareAudioReply {
        available: true,
        active: false,
        error: None,
    });
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (980.0_f32, 640.0_f32),
            app::view(&app),
        );
        let row = ui
            .find(i18n::t(Lang::Vi, K::RoomShareSystemAudio))
            .expect("the picker drew no system-audio row")
            .bounds();
        assert!(
            row.is_within(&window),
            "the system-audio row is outside the 980x640 window: {row:?}"
        );
        assert!(
            ui.find(i18n::t(Lang::Vi, K::RoomShareSystemAudioUnavailable))
                .is_err(),
            "an available system-audio row still said it is unavailable"
        );
        ui.click(crate::screens::meeting::share_picker_audio_id())
            .expect("the system-audio checkbox was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::SetShareAudio(true)]),
            "the checkbox must emit SetShareAudio(true): {messages:?}"
        );
    }

    // The message must actually flip the model, or the checkbox would draw off
    // after every press; the enabled branch and the wire are asserted together.
    let _ = app::update(&mut app, app::Message::SetShareAudio(true));
    assert!(
        app.share_audio_enabled,
        "SetShareAudio(true) did not enable the preference"
    );
    app.share_audio_enabled = false;

    // No capture backend: the checkbox is drawn disabled with the localized
    // notice instead of a control that cannot be backed.
    app.share_audio = Some(ShareAudioReply {
        available: false,
        active: false,
        error: None,
    });
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomShareSystemAudioUnavailable))
            .is_ok(),
        "a build without system audio did not say it is unavailable"
    );
    // The disabled checkbox carries no message: pressing it must dispatch
    // nothing, not a preference no backend can honour.
    let _ = ui.click(crate::screens::meeting::share_picker_audio_id());
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        messages.is_empty(),
        "an unavailable system-audio checkbox dispatched a message: {messages:?}"
    );
}

#[test]
fn a_live_share_draws_a_system_audio_cue_that_toggles_the_preference() {
    use crate::media::{ScreenReply, ShareAudioReply};

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(plain_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: true,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    app.share_audio = Some(ShareAudioReply {
        available: true,
        active: false,
        error: None,
    });

    let window = iced::Rectangle {
        x: 0.0,
        y: 0.0,
        width: 980.0,
        height: 640.0,
    };
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    let cue = ui
        .find(crate::screens::meeting::dock_share_audio_id())
        .expect("a live share drew no system-audio cue")
        .bounds();
    assert!(
        cue.is_within(&window),
        "the system-audio cue is outside the 980x640 window: {cue:?}"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomShareSystemAudioOff))
            .is_ok(),
        "an inactive system-audio cue did not read as off"
    );
    ui.click(crate::screens::meeting::dock_share_audio_id())
        .expect("the system-audio cue was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::ToggleShareAudio]),
        "the cue must emit ToggleShareAudio: {messages:?}"
    );

    // No capture backend: a cue would be an enabled control that cannot work, so
    // the dock draws the localized sentence the picker draws and no cue at all.
    app.share_audio = Some(ShareAudioReply {
        available: false,
        active: false,
        error: None,
    });
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (980.0_f32, 640.0_f32),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::dock_share_audio_id())
            .is_err(),
        "an unavailable build drew a system-audio cue that cannot work"
    );
    assert!(
        ui.find(i18n::t(Lang::Vi, K::RoomShareSystemAudioUnavailable))
            .is_ok(),
        "an unavailable live share did not say system audio is unavailable"
    );
}

#[test]
fn starting_a_share_tells_the_thread_the_system_audio_preference_first() {
    use crate::media::{Command, ScreenReply};
    use openroom_client_media::screen_source::CaptureTarget;

    // The preference starts off; the model must say so.
    let mut app = app::test_model(Screen::Meeting);
    assert!(!app.share_audio_enabled, "system audio must start off");

    // A live meeting whose handle records what it is sent, a share that can
    // start, and the picker open, so the chosen row really dispatches.
    app.meeting = Some(local_share_meeting());
    app.screen_share = Some(ScreenReply {
        sharing: false,
        claiming: false,
        control: true,
        error: None,
        target_closed: false,
        tab_paused: false,
        tab_closed: false,
    });
    app.share_picker_open = true;

    let chosen = CaptureTarget::Window {
        hwnd: 0x4321,
        process_name: String::new(),
        class_name: String::new(),
        minimized: false,
        width: 0,
        height: 0,
    };
    // A window start is a chain: drive the replies the runtime delivers
    // (maximized query, foreground hand-over, affinity reply) and only
    // then is anything dispatched, audio preference still first.
    let _ = app::update(&mut app, app::Message::StartShare(chosen.clone()));
    let share_id = app
        .active_share_start_id
        .expect("the share start is in flight");
    let _ = app::update(&mut app, app::Message::SelfMaximized(share_id, false));
    let _ = app::update(
        &mut app,
        app::Message::BeginCapture(share_id, chosen.clone(), None),
    );
    let _ = app::update(&mut app, app::Message::CaptureExcluded(share_id, true));

    let sent = app
        .meeting
        .as_ref()
        .and_then(|meeting| meeting.live.as_ref())
        .expect("the live meeting")
        .handle
        .sent_commands();
    assert!(
        matches!(
            sent.as_slice(),
            [
                Command::SetShareAudio(false),
                Command::SetScreen { on: true, target }
            ] if *target == chosen
        ),
        "the start must send SetShareAudio(false) before the screen start: {sent:?}"
    );
}

/// The reaction picker: absent while closed, and when open it draws one named
/// button per gesture. No live session is needed - the picker is an overlay
/// on the meeting screen - so this pins the view's wiring without a socket.
#[test]
fn the_reaction_picker_draws_its_four_gestures_only_when_open() {
    use openroom_proto::datachannel::ReactionKind;

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(Meeting {
        grid: Grid::new(30),
        fps: 30,
        name: "An".into(),
        live: None,
        mic: None,
        camera: None,
        stats: None,
        aec: Default::default(),
        render: Default::default(),
    });

    let gestures = [
        ReactionKind::ThumbsUp,
        ReactionKind::Clap,
        ReactionKind::Heart,
        ReactionKind::Laugh,
    ];

    // Closed: no picker, no gesture buttons anywhere on the screen.
    {
        let mut ui = simulator(app::view(&app));
        for kind in gestures {
            assert!(
                ui.find(crate::screens::meeting::reaction_button_id(kind))
                    .is_err(),
                "a closed picker drew {kind:?}"
            );
        }
    }

    // Open: every gesture is drawn (its Fluffy glyph in the button, its name in
    // the tooltip, which the headless tree does not hold - so the button's id
    // is what is found).
    app.reactions_picker_open = true;
    let mut ui = simulator(app::view(&app));
    for kind in gestures {
        assert!(
            ui.find(crate::screens::meeting::reaction_button_id(kind))
                .is_ok(),
            "the open picker misses {kind:?}"
        );
    }
}

// -- the final desktop polish ------------------------------------------------
//
// Four defects, each pinned by the test that would go red if it came back:
// a fullscreen Stage that cropped, a Pre-Join Join that did nothing at the
// default window, an annotation bar with the wrong face and no grip, and a
// notice that took a row from the screen it was reporting on.

/// The operator's P0: at the default 1180x820 window (no maximize) the
/// Pre-Join Join button did nothing, while it worked maximized. The action bar
/// used to be a row of the same column as the Fill scrollable; it is its own
/// bottom-anchored Stack layer now, so its hit box is its own at every window
/// size. This presses it by id at the shipped default and at the minimum
/// window and asserts the Join message is actually emitted - the click, not
/// merely the box.
#[test]
fn the_prejoin_join_action_is_live_at_the_default_and_minimum_window() {
    for (w, h) in [(1180.0_f32, 820.0_f32), (760.0, 520.0)] {
        let mut app = app::test_model(Screen::Prejoin);
        app.prejoin = Prejoin {
            room: "HOP-1234".into(),
            passcode: String::new(),
            mic: true,
            cam: false,
        };
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        let join = ui
            .find(crate::screens::prejoin::join_button_id())
            .unwrap_or_else(|_| panic!("no Join action at {w}x{h}"))
            .bounds();
        assert!(
            inside_window(join, w, h),
            "the Join action is not inside the {w}x{h} window: {join:?}"
        );
        ui.click(crate::screens::prejoin::join_button_id())
            .expect("the Join action is not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            matches!(messages.as_slice(), [app::Message::PrejoinJoin]),
            "the Join action sent {messages:?} at {w}x{h}"
        );
    }
}

/// Zero-crop fullscreen: the picture keeps the room's `Contain` (whole content,
/// exact aspect - the pure pin is `fullscreen_never_crops_the_shared_picture`
/// in meeting.rs) and the field behind its letterbox bars is pure #000, the
/// whole window. The picture's own box is the window, so nothing is clipped
/// before the fit even runs.
#[test]
fn a_fullscreen_stage_is_a_black_window_with_the_whole_picture_in_it() {
    for (w, h) in [(1180.0_f32, 820.0_f32), (760.0, 520.0)] {
        let mut app = app::test_model(Screen::Meeting);
        app.meeting = Some(presenting_meeting());
        app.window_fullscreen = true;
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        for (what, id) in [
            (
                "the fullscreen field",
                crate::screens::meeting::fullscreen_field_id(),
            ),
            (
                "the Stage picture",
                crate::screens::meeting::stage_picture_id(),
            ),
        ] {
            let b = ui
                .find(id)
                .unwrap_or_else(|_| panic!("{what} is missing at {w}x{h}"))
                .bounds();
            assert!(
                b.x.abs() < 0.5
                    && b.y.abs() < 0.5
                    && (b.width - w).abs() < 0.5
                    && (b.height - h).abs() < 0.5,
                "{what} is not the window at {w}x{h}: {b:?}"
            );
        }
    }
}

/// In Fit (not fullscreen) the picture takes the whole Stage above the camera
/// strip: the Stage bar floats over it instead of taking a row, so the
/// picture's box is the Stage minus the strip - the constraining axis is
/// fully used, well past the 96% floor.
#[test]
fn the_windowed_stage_picture_fills_the_stage_above_the_camera_strip() {
    use crate::screens::meeting::THUMB_H;
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    for (w, h) in [(1180.0_f32, 820.0_f32), (760.0, 520.0)] {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        let area = ui
            .find(crate::screens::meeting::stage_area_id())
            .unwrap_or_else(|_| panic!("no Stage area at {w}x{h}"))
            .bounds();
        let picture = ui
            .find(crate::screens::meeting::stage_picture_id())
            .unwrap_or_else(|_| panic!("no Stage picture at {w}x{h}"))
            .bounds();
        // The bar floats: no row sits between the Stage's top and the picture.
        assert!(
            (picture.y - area.y).abs() < 0.5,
            "a row sits above the picture at {w}x{h}: {picture:?} in {area:?}"
        );
        assert!(
            (picture.width - area.width).abs() < 0.5,
            "the picture does not span the Stage at {w}x{h}: {picture:?} in {area:?}"
        );
        // The strip is the only thing under it, so the picture takes the whole
        // Stage minus the strip and its gap.
        let boxed = area.height - THUMB_H - crate::theme::size::S2;
        assert!(
            picture.height >= 0.96 * boxed,
            "the picture is {} px of a {boxed} px Stage at {w}x{h}",
            picture.height
        );
        assert!(
            picture.height <= boxed + 0.5,
            "the picture overflows the Stage at {w}x{h}: {picture:?} in {area:?}"
        );
    }
}

/// The annotation bar's face and grip: the card draws at a real box and its
/// top band anchors a drag at the pointer's window position
/// (`StageMsg::AnnBarDragStart`) for the app to follow globally. The indigo
/// face itself is a style unit test
/// (`the_annotation_bar_is_the_flat_indigo_with_white_ink`).
#[test]
fn the_annotation_bar_draws_and_drags_by_its_grip() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.ann.active = true;
    // A viewer with drawing rights: not the presenter, but allowed to annotate.
    app.ann.presenter_id = 7;
    app.ann.local_author = 3;
    app.ann.allow_viewers = true;
    let (w, h) = (1180.0_f32, 820.0_f32);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    let bar = ui
        .find(crate::screens::meeting::ann_bar_id())
        .expect("no annotation bar")
        .bounds();
    assert!(
        inside_window(bar, w, h),
        "the annotation bar starts outside the window: {bar:?}"
    );

    // Press the grip band (the bar's empty top strip): the grip anchors the
    // drag at the pointer's window position and hands it to the app, which
    // follows the pointer globally from then on - the canvas publishes no
    // per-move position itself.
    let from = iced::Point::new(bar.x + 10.0, bar.y + 4.0);
    ui.point_at(from);
    ui.simulate([iced::Event::Mouse(iced::mouse::Event::ButtonPressed(
        iced::mouse::Button::Left,
    ))]);
    let moved_to = iced::Point::new(from.x - 60.0, from.y - 40.0);
    ui.point_at(moved_to);
    ui.simulate([iced::Event::Mouse(iced::mouse::Event::CursorMoved {
        position: moved_to,
    })]);
    let messages: Vec<app::Message> = ui.into_messages().collect();
    let (started, avails): (Vec<iced::Point>, Vec<iced::Size>) = messages
        .iter()
        .filter_map(|message| match message {
            app::Message::Stage(crate::screens::meeting::StageMsg::AnnBarDragStart(at, avail)) => {
                Some((*at, *avail))
            }
            _ => None,
        })
        .unzip();
    assert_eq!(
        started,
        vec![from],
        "the grip did not anchor the drag at the pointer's window position: {messages:?}"
    );
    assert_eq!(
        avails.len(),
        1,
        "the drag start did not carry the Stage size: {messages:?}"
    );
    assert!(
        avails[0].width > 0.0 && avails[0].height > 0.0,
        "the drag start carried an empty Stage size: {avails:?}"
    );
    assert_eq!(
        messages.len(),
        1,
        "the canvas published more than the drag anchor: {messages:?}"
    );
}

/// In true fullscreen idle the annotation toolbar is chrome too: it fades
/// with the HUD so the shared content is alone, and returns when the pointer
/// wakes the HUD. Windowed or awake it stays mounted.
#[test]
fn the_annotation_bar_hides_in_fullscreen_idle() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.ann.active = true;
    app.ann.presenter_id = 7;
    app.ann.local_author = 3;
    app.ann.allow_viewers = true;
    app.window_fullscreen = true;

    app.stage_hud.idle = false;
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::ann_bar_id()).is_ok(),
            "the annotation bar disappeared in fullscreen while the HUD is awake"
        );
    }

    app.stage_hud.idle = true;
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::ann_bar_id()).is_err(),
            "the annotation bar stayed over the content in fullscreen idle"
        );
    }

    app.window_fullscreen = false;
    app.stage_hud.idle = false;
    {
        let mut ui = simulator(app::view(&app));
        assert!(
            ui.find(crate::screens::meeting::ann_bar_id()).is_ok(),
            "the annotation bar disappeared in the windowed Stage"
        );
    }
}

/// The notice is a floating card now, not a row: the Close `x` floats at the
/// top right and sends the existing `DismissError`, and the Join action under
/// it is exactly where it was without a notice - zero layout push.
#[test]
fn the_error_notice_floats_over_the_page_and_its_close_dismisses() {
    let mut app = app::test_model(Screen::Prejoin);
    app.prejoin = Prejoin {
        room: "HOP-1234".into(),
        passcode: String::new(),
        mic: true,
        cam: false,
    };
    let (w, h) = (1180.0_f32, 820.0_f32);

    // The same screen without a notice: the Join action's box is the baseline.
    let plain_join = {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        ui.find(crate::screens::prejoin::join_button_id())
            .expect("no Join action")
            .bounds()
    };

    app.notice = Some(app::Notice {
        heading: "Phòng đã bị khoá".into(),
        detail: Some("Chủ phòng đã khoá phòng này. Hãy thử lại sau.".into()),
        retryable: false,
    });
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    let with_notice = ui
        .find(crate::screens::prejoin::join_button_id())
        .expect("no Join action with a notice")
        .bounds();
    assert_eq!(
        plain_join, with_notice,
        "the notice moved the Pre-Join actions"
    );

    let close = ui
        .find(crate::screens::notice_close_id())
        .expect("the notice has no Close")
        .bounds();
    assert!(
        close.x > w / 2.0 && close.y < h / 2.0,
        "the notice is not floating at the top right: {close:?}"
    );
    ui.click(crate::screens::notice_close_id())
        .expect("the notice Close is not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        matches!(messages.as_slice(), [app::Message::DismissError]),
        "the Close sent {messages:?}"
    );
}

/// A notice over a live meeting takes no row from the Stage: the picture's box
/// is identical with and without it, and the card really is drawn.
#[test]
fn a_meeting_notice_floats_without_shrinking_the_stage() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    let (w, h) = (1180.0_f32, 820.0_f32);
    let plain = {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        ui.find(crate::screens::meeting::stage_picture_id())
            .expect("no Stage picture")
            .bounds()
    };

    app.notice = Some(app::Notice {
        heading: "Cuộc họp đã kết thúc".into(),
        detail: None,
        retryable: false,
    });
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    let with_notice = ui
        .find(crate::screens::meeting::stage_picture_id())
        .expect("no Stage picture with a notice")
        .bounds();
    assert_eq!(plain, with_notice, "the notice shrank the Stage");
    assert!(
        ui.find(crate::screens::notice_close_id()).is_ok(),
        "the notice is not drawn over the meeting"
    );
}

// -- Sprint 3 pillars: layout centring, whiteboard, fullscreen HUD and modals --

#[test]
fn welcome_columns_are_centred_and_above_the_fold_at_shipped_sizes() {
    for (w, h) in [(1180.0_f32, 820.0_f32), (1280.0, 800.0)] {
        let app = app::test_model(Screen::Welcome);
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        let viewport = ui
            .find(crate::screens::welcome::welcome_body_id())
            .expect("no welcome viewport")
            .bounds();
        let content = ui
            .find(crate::screens::welcome::welcome_content_id())
            .expect("no welcome content")
            .bounds();
        let content_center = content.x + content.width / 2.0;
        let viewport_center = viewport.x + viewport.width / 2.0;
        assert!(
            (content_center - viewport_center).abs() <= 8.0,
            "the welcome column is not centred at {w}x{h}: content {content:?} viewport {viewport:?}"
        );
        for key in [K::WelcomeCreateButton, K::WelcomeJoinButton] {
            let b = ui
                .find(i18n::t(Lang::Vi, key))
                .unwrap_or_else(|_| panic!("{key:?} missing at {w}x{h}"))
                .bounds();
            assert!(
                b.width > 1.0 && b.y + b.height <= h + 0.5,
                "{key:?} is below the fold at {w}x{h}: {b:?}"
            );
        }
    }

    // The pre-join action bar is centred too: Back + Join straddle the middle.
    let mut app = app::test_model(Screen::Prejoin);
    app.prejoin = Prejoin {
        room: "HOP-1234".into(),
        passcode: String::new(),
        mic: true,
        cam: false,
    };
    let (w, h) = (1180.0_f32, 820.0_f32);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    let back = ui
        .find(crate::screens::prejoin::back_button_id())
        .expect("no prejoin Back")
        .bounds();
    let join = ui
        .find(crate::screens::prejoin::join_button_id())
        .expect("no prejoin Join")
        .bounds();
    let mid = (back.x + (join.x + join.width)) / 2.0;
    assert!(
        (mid - w / 2.0).abs() <= 2.0,
        "the pre-join action bar is not centred: back {back:?} join {join:?}"
    );
}

#[test]
fn settings_and_breakout_modals_clamp_to_narrow_windows_and_stay_centred() {
    let app = app::test_model(Screen::Meeting);
    let tokens = crate::theme::tokens(app.dark);
    for (w, h) in [(320.0_f32, 640.0_f32), (390.0, 640.0), (1180.0, 820.0)] {
        // Settings: 460 target, clamped to avail.width - 32.
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            crate::screens::settings::view(&app, tokens),
        );
        let b = ui
            .find(crate::screens::settings::settings_id())
            .expect("no settings panel")
            .bounds();
        let expected = 460.0_f32.min(w - 32.0);
        assert!(
            b.width <= expected + 1.0 && b.width >= expected - 1.0,
            "settings width {} != clamped {expected} at {w}x{h}",
            b.width
        );
        assert!(
            b.x >= 0.0 && b.x + b.width <= w + 0.5,
            "settings panel escapes {w}x{h}: {b:?}"
        );
        assert!(
            (b.x - (w - b.width) / 2.0).abs() <= 1.5,
            "settings panel is not centred at {w}x{h}: {b:?}"
        );

        // Breakout manager: 560 target, clamped to avail.width - 32.
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, 900.0),
            crate::screens::meeting::breakout_manager(tokens, app.lang, &app),
        );
        let b = ui
            .find(crate::screens::meeting::breakout_panel_id())
            .expect("no breakout panel")
            .bounds();
        let expected = 560.0_f32.min(w - 32.0);
        assert!(
            b.width <= expected + 1.0 && b.width >= expected - 1.0,
            "breakout width {} != clamped {expected} at {w}",
            b.width
        );
        assert!(
            b.x >= 0.0 && b.x + b.width <= w + 0.5,
            "breakout panel escapes {w}: {b:?}"
        );
        assert!(
            (b.x - (w - b.width) / 2.0).abs() <= 1.5,
            "breakout panel is not centred at {w}: {b:?}"
        );
    }
}

#[test]
fn the_open_whiteboard_has_one_toolbar_and_hides_the_floating_pen_dock() {
    use crate::pen::{PenMsg, PenTool};
    use crate::whiteboard::WbTool;

    // The single toolbar must exist, contain every drawing tool/colour/width
    // and action, hide the floating pen dock even while the pen is armed, and
    // press through to the whiteboard state.
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.pen.armed = true;
    app.wb.open = true;
    let (w, h) = (1180.0_f32, 820.0_f32);
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        assert!(
            ui.find(crate::screens::meeting::pen_dock_id()).is_err(),
            "the floating pen dock drew over the open whiteboard"
        );
        for tool in PenTool::ALL {
            assert!(
                ui.find(crate::screens::meeting::whiteboard_tool_id(tool))
                    .is_ok(),
                "the whiteboard toolbar misses {tool:?}"
            );
        }
        for index in 0..6 {
            assert!(
                ui.find(crate::screens::meeting::whiteboard_color_id(index))
                    .is_ok(),
                "the whiteboard toolbar misses colour {index}"
            );
        }
        for label in ["S", "M", "L"] {
            assert!(
                ui.find(crate::screens::meeting::whiteboard_size_id(label))
                    .is_ok(),
                "the whiteboard toolbar misses width {label}"
            );
        }
        for name in ["undo", "redo", "clear-mine", "export", "close"] {
            assert!(
                ui.find(crate::screens::meeting::whiteboard_id(name))
                    .is_ok(),
                "the whiteboard toolbar misses action {name}"
            );
        }
        ui.click(crate::screens::meeting::whiteboard_tool_id(PenTool::Arrow))
            .expect("the whiteboard Arrow tool was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, app::Message::Pen(PenMsg::Tool(PenTool::Arrow)))),
            "the whiteboard tool button emitted {messages:?}"
        );
    }
    // The real handler mirrors the press into the whiteboard without arming
    // or disarming the Stage pen.
    let _ = app::update(&mut app, app::Message::Pen(PenMsg::Tool(PenTool::Arrow)));
    assert_eq!(app.wb.tool, WbTool::Arrow);
    assert!(app.pen.armed, "a whiteboard tool press disarmed the pen");
}

#[test]
fn the_whiteboard_toolbar_fits_the_sheet_at_three_window_sizes() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.wb.open = true;
    for (w, h) in [(1096.0_f32, 988.0_f32), (1180.0, 820.0), (1280.0, 800.0)] {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        let toolbar = ui
            .find(crate::screens::meeting::whiteboard_id("toolbar"))
            .unwrap_or_else(|_| panic!("no whiteboard toolbar at {w}x{h}"))
            .bounds();
        let sheet = ui
            .find(crate::screens::meeting::whiteboard_sheet_id())
            .unwrap_or_else(|_| panic!("no whiteboard sheet at {w}x{h}"))
            .bounds();
        assert!(
            toolbar.width > 1.0 && toolbar.height < 60.0,
            "the whiteboard toolbar is not a compact single row at {w}x{h}: {toolbar:?}"
        );
        assert!(
            toolbar.x >= sheet.x - 0.5
                && toolbar.x + toolbar.width <= sheet.x + sheet.width + 0.5
                && toolbar.y >= sheet.y - 0.5
                && toolbar.y + toolbar.height <= sheet.y + sheet.height + 0.5,
            "the whiteboard toolbar overflows the sheet at {w}x{h}: toolbar {toolbar:?} sheet {sheet:?}"
        );
    }
}

#[test]
fn the_pen_dock_clamps_clear_of_an_open_drawer_and_stays_in_the_window() {
    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.pen.armed = true;
    // A position persisted from a huge window must not strand the dock over
    // the open drawer when the window is smaller.
    app.pen.pos = iced::Point::new(9999.0, 9999.0);
    app.panel = Some(crate::screens::PanelTab::Chat);
    let (w, h) = (980.0_f32, 640.0_f32);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    let dock = ui
        .find(crate::screens::meeting::pen_dock_id())
        .expect("no pen dock")
        .bounds();
    let panel = ui
        .find(crate::screens::meeting::panel_id())
        .expect("no drawer")
        .bounds();
    assert!(
        inside_window(dock, w, h),
        "the pen dock escaped the {w}x{h} window: {dock:?}"
    );
    assert!(
        dock.x + dock.width <= panel.x + 0.5,
        "the pen dock {dock:?} entered the open drawer {panel:?}"
    );
}

#[test]
fn fullscreen_pen_armed_draws_the_inline_hud_pen_strip_and_no_floating_dock() {
    use crate::pen::{PenMsg, PenTool};

    let mut app = app::test_model(Screen::Meeting);
    app.meeting = Some(presenting_meeting());
    app.window_fullscreen = true;
    app.pen.armed = true;
    let (w, h) = (1180.0_f32, 820.0_f32);
    {
        let mut ui = iced_test::Simulator::with_size(
            iced_test::core::Settings::default(),
            (w, h),
            app::view(&app),
        );
        assert!(
            ui.find(crate::screens::meeting::pen_dock_id()).is_err(),
            "the floating pen dock drew in fullscreen beside the HUD"
        );
        let strip = ui
            .find(crate::screens::meeting::fullscreen_pen_strip_id())
            .expect("no inline pen strip in the fullscreen HUD")
            .bounds();
        assert!(
            inside_window(strip, w, h),
            "the fullscreen pen strip escaped the window: {strip:?}"
        );
        assert!(
            strip.height < 64.0 && strip.width <= 960.5,
            "the fullscreen pen strip is not compact: {strip:?}"
        );
        for name in ["pen-undo", "pen-redo", "pen-clear"] {
            assert!(
                ui.find(crate::screens::meeting::pen_action_id(name))
                    .is_ok(),
                "the fullscreen pen strip misses {name}"
            );
        }
        ui.click(crate::screens::meeting::pen_tool_id(PenTool::Arrow))
            .expect("a fullscreen pen tool was not clickable");
        let messages: Vec<app::Message> = ui.into_messages().collect();
        assert!(
            messages
                .iter()
                .any(|message| matches!(message, app::Message::Pen(PenMsg::Tool(PenTool::Arrow)))),
            "the fullscreen pen tool emitted {messages:?}"
        );
    }
    // Not armed: no strip, and the HUD bar remains.
    app.pen.armed = false;
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::fullscreen_pen_strip_id())
            .is_err(),
        "the fullscreen pen strip drew while the pen was disarmed"
    );
    assert!(
        ui.find(crate::screens::meeting::stage_hud_pen_id()).is_ok(),
        "the HUD's own Pen toggle disappeared"
    );
}

#[test]
fn fullscreen_grid_with_the_pen_armed_keeps_the_floating_dock_and_its_tools() {
    // Fullscreen with no share draws the windowed grid layout (the view only
    // takes the fullscreen Stage branch when a Stage is up). Suppressing the
    // floating dock on `window_fullscreen` alone left an armed pen with an ink
    // canvas and no tools anywhere; it must stay present with usable controls.
    use crate::pen::{PenMsg, PenTool};

    let mut app = app::test_model(Screen::Meeting);
    let mut meeting = presenting_meeting();
    meeting.live.as_mut().expect("live session").share.presenter = None;
    app.meeting = Some(meeting);
    app.window_fullscreen = true;
    app.pen.armed = true;

    let (w, h) = (1180.0_f32, 820.0_f32);
    let mut ui = iced_test::Simulator::with_size(
        iced_test::core::Settings::default(),
        (w, h),
        app::view(&app),
    );
    assert!(
        ui.find(crate::screens::meeting::fullscreen_pen_strip_id())
            .is_err(),
        "the Stage-only fullscreen pen strip drew over the fullscreen grid"
    );
    let dock = ui
        .find(crate::screens::meeting::pen_dock_id())
        .expect("fullscreen grid with the pen armed had no pen controls")
        .bounds();
    assert!(
        inside_window(dock, w, h) && dock.width > 1.0 && dock.height > 1.0,
        "the fullscreen-grid pen dock is not usable: {dock:?}"
    );
    ui.click(crate::screens::meeting::pen_tool_id(PenTool::Arrow))
        .expect("a fullscreen-grid pen tool was not clickable");
    let messages: Vec<app::Message> = ui.into_messages().collect();
    assert!(
        messages
            .iter()
            .any(|message| matches!(message, app::Message::Pen(PenMsg::Tool(PenTool::Arrow)))),
        "the fullscreen-grid pen tool emitted {messages:?}"
    );
}

#[test]
fn a_build_without_a_camera_backend_shows_the_unavailable_preview_and_off_toggle() {
    // Only the no-backend build can exercise the gating; a real camera build
    // legitimately starts the toggle on.
    if crate::camera::backend_available() {
        return;
    }
    let mut app = app::test_model(Screen::Prejoin);
    app.prejoin = Prejoin {
        room: "HOP-1234".into(),
        passcode: String::new(),
        mic: true,
        cam: true,
    };
    let mut ui = simulator(app::view(&app));
    assert!(
        ui.find(i18n::t(Lang::Vi, K::PrejoinCamUnavailable)).is_ok(),
        "a build with no camera did not show the unavailable placeholder"
    );
    let cam_on = format!(
        "{}: {}",
        i18n::t(Lang::Vi, K::PrejoinCamera),
        i18n::t(Lang::Vi, K::CommonOn)
    );
    let cam_off = format!(
        "{}: {}",
        i18n::t(Lang::Vi, K::PrejoinCamera),
        i18n::t(Lang::Vi, K::CommonOff)
    );
    assert!(
        ui.find(cam_on).is_err(),
        "the camera toggle claimed the camera is on in a build with no camera"
    );
    assert!(
        ui.find(cam_off).is_ok(),
        "the camera toggle did not show Off in a build with no camera"
    );
}
