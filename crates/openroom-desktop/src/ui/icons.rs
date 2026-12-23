//! The desktop client's vector icon set, embedded at build time.
//!
//! Every `.svg` under `crates/openroom-desktop/assets/icons/` is compiled into
//! the binary with [`include_bytes!`], so an icon is a `&'static [u8]` and the
//! [`Svg`] widget can be handed a [`Handle::from_memory`] with no file-system
//! lookup at runtime.
//!
//! The files were extracted from the design prototype
//! (`.ui-out/ui-web-desktop/desktop-ui-redesign.html`): the 24x24 stroked line
//! icons come verbatim from its `ICONS` map, `room-logo.svg` is the `#icon-room`
//! symbol with its gradients, filter and clip path inlined, and the
//! `fluffy-*.svg` reaction glyphs are the prototype's 40x40 clay reactions. The
//! prototype paints the reaction glyphs (and the sliders knobs) with CSS custom
//! properties, which a standalone SVG cannot inherit, so those references were
//! resolved to the prototype's light palette (`--clay-ink: #111114`,
//! `--clay-rim: rgba(9,9,11,.12)`, `--surface: #ffffff`) - the app's preferred
//! mode (`theme::PREFERRED_MODE`). Geometry, classes and attributes are
//! otherwise untouched.
//!
//! The screens adopt the set incrementally; the unit tests below exercise every
//! entry until then.
#![allow(dead_code)]

use iced::widget::svg::{Handle, Svg};

/// One embedded icon, named after its file (without the `.svg`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    /// The OpenRoom mark: 64x64, with its body/leaf/door gradients.
    RoomLogo,
    // 24x24 line icons.
    Arrow,
    Attach,
    Back,
    Breakout,
    Cam,
    CamOff,
    Chat,
    Check,
    Chevron,
    ClockPlus,
    Close,
    Copy,
    Download,
    EnterRoom,
    Eraser,
    ExportPng,
    Eye,
    FileDoc,
    Fit,
    Folder,
    Fullscreen,
    Hand,
    Help,
    Highlighter,
    Laser,
    Layout,
    Leave,
    Link,
    Lock,
    Megaphone,
    Mic,
    MicOff,
    Minus,
    Moon,
    Mouse,
    Next,
    Pen,
    People,
    Plus,
    Prev,
    React,
    Rect,
    Redo,
    Refresh,
    ReturnMain,
    Scale11,
    Send,
    Settings,
    Share,
    ShieldAlert,
    Sliders,
    Speaker,
    Sun,
    TextTool,
    Trash,
    Undo,
    Wb,
    // 40x40 Fluffy reaction clay glyphs.
    FluffyClap,
    FluffyHeart,
    FluffyLaugh,
    FluffyThumbsUp,
}

impl Icon {
    /// Every embedded icon.
    pub const ALL: &[Icon] = &[
        Icon::RoomLogo,
        Icon::Arrow,
        Icon::Attach,
        Icon::Back,
        Icon::Breakout,
        Icon::Cam,
        Icon::CamOff,
        Icon::Chat,
        Icon::Check,
        Icon::Chevron,
        Icon::ClockPlus,
        Icon::Close,
        Icon::Copy,
        Icon::Download,
        Icon::EnterRoom,
        Icon::Eraser,
        Icon::ExportPng,
        Icon::Eye,
        Icon::FileDoc,
        Icon::Fit,
        Icon::Folder,
        Icon::Fullscreen,
        Icon::Hand,
        Icon::Help,
        Icon::Highlighter,
        Icon::Laser,
        Icon::Layout,
        Icon::Leave,
        Icon::Link,
        Icon::Lock,
        Icon::Megaphone,
        Icon::Mic,
        Icon::MicOff,
        Icon::Minus,
        Icon::Moon,
        Icon::Mouse,
        Icon::Next,
        Icon::Pen,
        Icon::People,
        Icon::Plus,
        Icon::Prev,
        Icon::React,
        Icon::Rect,
        Icon::Redo,
        Icon::Refresh,
        Icon::ReturnMain,
        Icon::Scale11,
        Icon::Send,
        Icon::Settings,
        Icon::Share,
        Icon::ShieldAlert,
        Icon::Sliders,
        Icon::Speaker,
        Icon::Sun,
        Icon::TextTool,
        Icon::Trash,
        Icon::Undo,
        Icon::Wb,
        Icon::FluffyClap,
        Icon::FluffyHeart,
        Icon::FluffyLaugh,
        Icon::FluffyThumbsUp,
    ];

    /// The icon's file stem (`mic` for `mic.svg`).
    pub const fn name(self) -> &'static str {
        match self {
            Icon::RoomLogo => "room-logo",
            Icon::Arrow => "arrow",
            Icon::Attach => "attach",
            Icon::Back => "back",
            Icon::Breakout => "breakout",
            Icon::Cam => "cam",
            Icon::CamOff => "camOff",
            Icon::Chat => "chat",
            Icon::Check => "check",
            Icon::Chevron => "chevron",
            Icon::ClockPlus => "clockPlus",
            Icon::Close => "close",
            Icon::Copy => "copy",
            Icon::Download => "download",
            Icon::EnterRoom => "enterRoom",
            Icon::Eraser => "eraser",
            Icon::ExportPng => "exportPng",
            Icon::Eye => "eye",
            Icon::FileDoc => "fileDoc",
            Icon::Fit => "fit",
            Icon::Folder => "folder",
            Icon::Fullscreen => "fullscreen",
            Icon::Hand => "hand",
            Icon::Help => "help",
            Icon::Highlighter => "highlighter",
            Icon::Laser => "laser",
            Icon::Layout => "layout",
            Icon::Leave => "leave",
            Icon::Link => "link",
            Icon::Lock => "lock",
            Icon::Megaphone => "megaphone",
            Icon::Mic => "mic",
            Icon::MicOff => "micOff",
            Icon::Minus => "minus",
            Icon::Moon => "moon",
            Icon::Mouse => "mouse",
            Icon::Next => "next",
            Icon::Pen => "pen",
            Icon::People => "people",
            Icon::Plus => "plus",
            Icon::Prev => "prev",
            Icon::React => "react",
            Icon::Rect => "rect",
            Icon::Redo => "redo",
            Icon::Refresh => "refresh",
            Icon::ReturnMain => "returnMain",
            Icon::Scale11 => "scale11",
            Icon::Send => "send",
            Icon::Settings => "settings",
            Icon::Share => "share",
            Icon::ShieldAlert => "shieldAlert",
            Icon::Sliders => "sliders",
            Icon::Speaker => "speaker",
            Icon::Sun => "sun",
            Icon::TextTool => "textTool",
            Icon::Trash => "trash",
            Icon::Undo => "undo",
            Icon::Wb => "wb",
            Icon::FluffyClap => "fluffy-clap",
            Icon::FluffyHeart => "fluffy-heart",
            Icon::FluffyLaugh => "fluffy-laugh",
            Icon::FluffyThumbsUp => "fluffy-thumbsUp",
        }
    }
}

/// The icon's SVG source, embedded in the binary.
pub fn svg_bytes(name: Icon) -> &'static [u8] {
    match name {
        Icon::RoomLogo => include_bytes!("../../assets/icons/room-logo.svg"),
        Icon::Arrow => include_bytes!("../../assets/icons/arrow.svg"),
        Icon::Attach => include_bytes!("../../assets/icons/attach.svg"),
        Icon::Back => include_bytes!("../../assets/icons/back.svg"),
        Icon::Breakout => include_bytes!("../../assets/icons/breakout.svg"),
        Icon::Cam => include_bytes!("../../assets/icons/cam.svg"),
        Icon::CamOff => include_bytes!("../../assets/icons/camOff.svg"),
        Icon::Chat => include_bytes!("../../assets/icons/chat.svg"),
        Icon::Check => include_bytes!("../../assets/icons/check.svg"),
        Icon::Chevron => include_bytes!("../../assets/icons/chevron.svg"),
        Icon::ClockPlus => include_bytes!("../../assets/icons/clockPlus.svg"),
        Icon::Close => include_bytes!("../../assets/icons/close.svg"),
        Icon::Copy => include_bytes!("../../assets/icons/copy.svg"),
        Icon::Download => include_bytes!("../../assets/icons/download.svg"),
        Icon::EnterRoom => include_bytes!("../../assets/icons/enterRoom.svg"),
        Icon::Eraser => include_bytes!("../../assets/icons/eraser.svg"),
        Icon::ExportPng => include_bytes!("../../assets/icons/exportPng.svg"),
        Icon::Eye => include_bytes!("../../assets/icons/eye.svg"),
        Icon::FileDoc => include_bytes!("../../assets/icons/fileDoc.svg"),
        Icon::Fit => include_bytes!("../../assets/icons/fit.svg"),
        Icon::Folder => include_bytes!("../../assets/icons/folder.svg"),
        Icon::Fullscreen => include_bytes!("../../assets/icons/fullscreen.svg"),
        Icon::Hand => include_bytes!("../../assets/icons/hand.svg"),
        Icon::Help => include_bytes!("../../assets/icons/help.svg"),
        Icon::Highlighter => include_bytes!("../../assets/icons/highlighter.svg"),
        Icon::Laser => include_bytes!("../../assets/icons/laser.svg"),
        Icon::Layout => include_bytes!("../../assets/icons/layout.svg"),
        Icon::Leave => include_bytes!("../../assets/icons/leave.svg"),
        Icon::Link => include_bytes!("../../assets/icons/link.svg"),
        Icon::Lock => include_bytes!("../../assets/icons/lock.svg"),
        Icon::Megaphone => include_bytes!("../../assets/icons/megaphone.svg"),
        Icon::Mic => include_bytes!("../../assets/icons/mic.svg"),
        Icon::MicOff => include_bytes!("../../assets/icons/micOff.svg"),
        Icon::Minus => include_bytes!("../../assets/icons/minus.svg"),
        Icon::Moon => include_bytes!("../../assets/icons/moon.svg"),
        Icon::Mouse => include_bytes!("../../assets/icons/mouse.svg"),
        Icon::Next => include_bytes!("../../assets/icons/next.svg"),
        Icon::Pen => include_bytes!("../../assets/icons/pen.svg"),
        Icon::People => include_bytes!("../../assets/icons/people.svg"),
        Icon::Plus => include_bytes!("../../assets/icons/plus.svg"),
        Icon::Prev => include_bytes!("../../assets/icons/prev.svg"),
        Icon::React => include_bytes!("../../assets/icons/react.svg"),
        Icon::Rect => include_bytes!("../../assets/icons/rect.svg"),
        Icon::Redo => include_bytes!("../../assets/icons/redo.svg"),
        Icon::Refresh => include_bytes!("../../assets/icons/refresh.svg"),
        Icon::ReturnMain => include_bytes!("../../assets/icons/returnMain.svg"),
        Icon::Scale11 => include_bytes!("../../assets/icons/scale11.svg"),
        Icon::Send => include_bytes!("../../assets/icons/send.svg"),
        Icon::Settings => include_bytes!("../../assets/icons/settings.svg"),
        Icon::Share => include_bytes!("../../assets/icons/share.svg"),
        Icon::ShieldAlert => include_bytes!("../../assets/icons/shieldAlert.svg"),
        Icon::Sliders => include_bytes!("../../assets/icons/sliders.svg"),
        Icon::Speaker => include_bytes!("../../assets/icons/speaker.svg"),
        Icon::Sun => include_bytes!("../../assets/icons/sun.svg"),
        Icon::TextTool => include_bytes!("../../assets/icons/textTool.svg"),
        Icon::Trash => include_bytes!("../../assets/icons/trash.svg"),
        Icon::Undo => include_bytes!("../../assets/icons/undo.svg"),
        Icon::Wb => include_bytes!("../../assets/icons/wb.svg"),
        Icon::FluffyClap => include_bytes!("../../assets/icons/fluffy-clap.svg"),
        Icon::FluffyHeart => include_bytes!("../../assets/icons/fluffy-heart.svg"),
        Icon::FluffyLaugh => include_bytes!("../../assets/icons/fluffy-laugh.svg"),
        Icon::FluffyThumbsUp => include_bytes!("../../assets/icons/fluffy-thumbsUp.svg"),
    }
}

/// An `Svg` widget for `name`, drawn at `size` x `size` points.
///
/// The bytes are embedded, so the returned widget owns no file path and can be
/// rebuilt cheaply on every `view` call.
pub fn svg_icon(name: Icon, size: f32) -> Svg<'static> {
    Svg::new(Handle::from_memory(svg_bytes(name)))
        .width(size)
        .height(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A drawn element: every icon must paint at least one shape.
    const DRAWN: [&str; 7] = [
        "<path",
        "<rect",
        "<circle",
        "<ellipse",
        "<line",
        "<polyline",
        "<polygon",
    ];

    #[test]
    fn every_icon_is_a_non_empty_svg_that_draws() {
        for &icon in Icon::ALL {
            let bytes = svg_bytes(icon);
            assert!(!bytes.is_empty(), "{}: empty file", icon.name());
            let source =
                std::str::from_utf8(bytes).unwrap_or_else(|_| panic!("{}: not UTF-8", icon.name()));
            assert!(source.contains("<svg"), "{}: no <svg> root", icon.name());
            assert!(
                DRAWN.iter().any(|element| source.contains(element)),
                "{}: no drawn element",
                icon.name()
            );
            assert!(
                source.trim_end().ends_with("</svg>"),
                "{}: truncated",
                icon.name()
            );
        }
    }

    #[test]
    fn the_logo_keeps_its_gradients() {
        let source = std::str::from_utf8(svg_bytes(Icon::RoomLogo)).expect("utf-8");
        assert!(
            source.contains("<radialGradient"),
            "room logo lost its body/puff radial gradients"
        );
        assert!(
            source.contains("<linearGradient"),
            "room logo lost its leaf/door linear gradients"
        );
    }

    #[test]
    fn names_are_unique() {
        let mut names: Vec<&str> = Icon::ALL.iter().map(|icon| icon.name()).collect();
        let total = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), total, "two icons share a file name");
    }

    #[test]
    fn a_handle_is_identified_by_the_embedded_bytes() {
        let first = Handle::from_memory(svg_bytes(Icon::Mic));
        let same = Handle::from_memory(svg_bytes(Icon::Mic));
        let other = Handle::from_memory(svg_bytes(Icon::Cam));
        assert_eq!(first, same);
        assert_ne!(first, other);
    }
}
