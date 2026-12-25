//! The design tokens: every colour, size, type style, opacity and duration
//! the app draws with. Views and widgets read from here and hold no values of
//! their own; outside this file the only literal size is 0.
//!
//! Colours are the fields of [`Theme`], which has a dark and a light
//! constructor. The theme in force is a gpui global, so swapping it re-themes
//! every surface on the next frame. Everything else is a constant.

// The list is complete on purpose: it also names the values of surfaces that
// are not built yet (sheets, settings, the details pane), so they are added
// with tokens that already exist.
#![allow(dead_code)]

use std::sync::Arc;

use gpui::{
    AnyElement, App, BoxShadow, Div, ElementId, FontFeatures, FontWeight, Global, Hsla, Rgba,
    SharedString, Stateful, Svg, WindowAppearance, div, linear_color_stop, linear_gradient, point,
    prelude::*, px, relative, rgb, rgba, svg,
};

use crate::assets::icon as icon_path;

// ---- colour -----------------------------------------------------------------

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}
/// With alpha: 0xRRGGBBAA.
fn ca(hex: u32) -> Hsla {
    rgba(hex).into()
}

/// Every colour of one theme. Each field has one job; the jobs are listed in
/// the design system, sections 2.1 to 2.6.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Theme {
    // surfaces
    pub(crate) bg_chrome: Hsla,
    pub(crate) bg_sheet: Hsla,
    pub(crate) bg_raised: Hsla,
    pub(crate) bg_field: Hsla,
    pub(crate) bg_selected: Hsla,
    pub(crate) bg_selected_hover: Hsla,
    pub(crate) fill_hover: Hsla,
    pub(crate) fill_pressed: Hsla,
    pub(crate) scrim: Hsla,
    // borders
    pub(crate) border_hairline: Hsla,
    pub(crate) border_control: Hsla,
    pub(crate) border_strong: Hsla,
    pub(crate) border_raised: Hsla,
    // text
    pub(crate) text_primary: Hsla,
    pub(crate) text_secondary: Hsla,
    pub(crate) text_tertiary: Hsla,
    pub(crate) text_disabled: Hsla,
    pub(crate) text_on_accent: Hsla,
    pub(crate) text_on_danger: Hsla,
    pub(crate) text_selection: Hsla,
    // accent
    pub(crate) accent: Hsla,
    pub(crate) accent_hover: Hsla,
    pub(crate) accent_pressed: Hsla,
    pub(crate) accent_text: Hsla,
    pub(crate) focus_ring: Hsla,
    // states
    pub(crate) state_downloading: Hsla,
    pub(crate) state_paused: Hsla,
    pub(crate) state_queued: Hsla,
    pub(crate) state_done: Hsla,
    pub(crate) state_failed: Hsla,
    pub(crate) state_warning: Hsla,
    pub(crate) danger_fill: Hsla,
    pub(crate) danger_fill_hover: Hsla,
    pub(crate) danger_fill_pressed: Hsla,
    pub(crate) danger_subtle: Hsla,
    pub(crate) warning_subtle: Hsla,
    pub(crate) info_subtle: Hsla,
    // file types
    pub(crate) type_video: Hsla,
    pub(crate) type_audio: Hsla,
    pub(crate) type_image: Hsla,
    pub(crate) type_archive: Hsla,
    pub(crate) type_document: Hsla,
    pub(crate) type_app: Hsla,
    pub(crate) type_other: Hsla,
    // charts and bars
    pub(crate) chart_down: Hsla,
    pub(crate) chart_down_area: Hsla,
    pub(crate) chart_up: Hsla,
    pub(crate) chart_grid: Hsla,
    pub(crate) chart_limit: Hsla,
    pub(crate) seg_empty: Hsla,
    pub(crate) seg_empty_selected: Hsla,
    pub(crate) seg_done: Hsla,
    pub(crate) seg_paused: Hsla,
    pub(crate) seg_retry: Hsla,
    pub(crate) seg_done_ok: Hsla,
    pub(crate) seg_head: Hsla,
    // misc (the scrollbar thumb uses border_control and border_strong)
    pub(crate) shadow_menu: Hsla,
    pub(crate) shadow_dialog: Hsla,
}

impl Global for Theme {}

impl Theme {
    /// The theme in force. It is `Copy`, so a render can hold it while it
    /// borrows the context again.
    pub(crate) fn of(cx: &App) -> Self {
        *cx.global::<Self>()
    }

    /// The theme for a window appearance: the two dark appearances give the
    /// dark theme, everything else the light one.
    pub(crate) fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
        }
    }

    /// Graphite.
    pub(crate) fn dark() -> Self {
        Self {
            bg_chrome: c(0x151413),
            bg_sheet: c(0x1C1B19),
            bg_raised: c(0x262422),
            bg_field: c(0x121110),
            bg_selected: c(0x15343A),
            bg_selected_hover: c(0x183C43),
            fill_hover: ca(0xF4EFE60F),
            fill_pressed: ca(0xF4EFE61A),
            scrim: ca(0x00000080),
            border_hairline: c(0x2D2B28),
            border_control: c(0x87837C),
            border_strong: c(0xA5A199),
            border_raised: c(0x3F3C38),
            text_primary: c(0xEDEAE4),
            text_secondary: c(0xBDB9B1),
            text_tertiary: c(0xA5A199),
            text_disabled: c(0x6F6B65),
            text_on_accent: c(0x06262B),
            text_on_danger: c(0x2B0B08),
            text_selection: c(0x1F5560),
            accent: c(0x35C2D6),
            accent_hover: c(0x5CCFE0),
            accent_pressed: c(0x27A8BA),
            accent_text: c(0x5CCFE0),
            focus_ring: c(0x35C2D6),
            state_downloading: c(0x5CCFE0),
            state_paused: c(0xBDB9B1),
            state_queued: c(0xA5A199),
            state_done: c(0x6FCB8B),
            state_failed: c(0xF5857D),
            state_warning: c(0xE3B341),
            danger_fill: c(0xF5857D),
            danger_fill_hover: c(0xF89D96),
            danger_fill_pressed: c(0xE26D65),
            danger_subtle: c(0x3B1F1C),
            warning_subtle: c(0x382C12),
            info_subtle: c(0x15343A),
            type_video: c(0xD49A80),
            type_audio: c(0xD494B4),
            type_image: c(0x7FBDA6),
            type_archive: c(0xC9B072),
            type_document: c(0x8FAEDB),
            type_app: c(0xA9BA72),
            type_other: c(0xA5A199),
            chart_down: c(0x35C2D6),
            chart_down_area: ca(0x35C2D629),
            chart_up: c(0xA5A199),
            chart_grid: c(0x2D2B28),
            chart_limit: c(0xE3B341),
            seg_empty: c(0x3A3835),
            seg_empty_selected: c(0x0A1D21),
            seg_done: c(0x35C2D6),
            seg_paused: c(0x8E8A82),
            seg_retry: c(0xE3B341),
            seg_done_ok: c(0x6FCB8B),
            seg_head: c(0xEDEAE4),
            shadow_menu: ca(0x00000052),
            shadow_dialog: ca(0x00000073),
        }
    }

    /// Paper.
    pub(crate) fn light() -> Self {
        Self {
            bg_chrome: c(0xF1EFEA),
            bg_sheet: c(0xFBFAF8),
            bg_raised: c(0xFFFFFF),
            bg_field: c(0xFFFFFF),
            bg_selected: c(0xDCEFF2),
            bg_selected_hover: c(0xD0E9EE),
            fill_hover: ca(0x1C1A170D),
            fill_pressed: ca(0x1C1A1717),
            scrim: ca(0x1C1A1747),
            border_hairline: c(0xE4E1DB),
            border_control: c(0x858077),
            border_strong: c(0x5F5A53),
            border_raised: c(0xD2CEC6),
            text_primary: c(0x1C1A17),
            text_secondary: c(0x4D4942),
            text_tertiary: c(0x5F5A53),
            text_disabled: c(0x99948C),
            text_on_accent: c(0xFFFFFF),
            text_on_danger: c(0xFFFFFF),
            text_selection: c(0xB9E0E8),
            accent: c(0x0B7285),
            accent_hover: c(0x095F70),
            accent_pressed: c(0x074F5D),
            accent_text: c(0x0A6779),
            focus_ring: c(0x0B7285),
            state_downloading: c(0x0A6779),
            state_paused: c(0x4D4942),
            state_queued: c(0x5F5A53),
            state_done: c(0x1A6E36),
            state_failed: c(0xB32D24),
            state_warning: c(0x855600),
            danger_fill: c(0xB32D24),
            danger_fill_hover: c(0xA02A21),
            danger_fill_pressed: c(0x88231B),
            danger_subtle: c(0xFBE3E0),
            warning_subtle: c(0xF8EBCB),
            info_subtle: c(0xDCEFF2),
            type_video: c(0xA65B3E),
            type_audio: c(0xA3507E),
            type_image: c(0x2C7A62),
            type_archive: c(0x836812),
            type_document: c(0x3D68A8),
            type_app: c(0x5F7320),
            type_other: c(0x5F5A53),
            chart_down: c(0x0B7285),
            chart_down_area: ca(0x0B728529),
            chart_up: c(0x6E6961),
            chart_grid: c(0xE4E1DB),
            chart_limit: c(0x855600),
            seg_empty: c(0xD8D5CE),
            seg_empty_selected: c(0xC4D8DC),
            seg_done: c(0x0B7285),
            seg_paused: c(0x7B766E),
            seg_retry: c(0x855600),
            seg_done_ok: c(0x1A6E36),
            seg_head: c(0x1C1A17),
            shadow_menu: ca(0x1C1A1724),
            shadow_dialog: ca(0x1C1A1733),
        }
    }
}

/// Which theme the app uses: the system's, or one that is forced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemeChoice {
    /// Follow the window's appearance, and follow it when it changes.
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeChoice {
    /// The environment variable that forces a theme: `light` or `dark`.
    /// Anything else, or nothing, follows the system. It lets both themes be
    /// looked at without touching the system's setting.
    pub(crate) const ENV: &str = "ALLMEDIA_THEME";

    pub(crate) fn from_env() -> Self {
        Self::parse(std::env::var(Self::ENV).ok().as_deref())
    }

    fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("light") => Self::Light,
            Some("dark") => Self::Dark,
            _ => Self::System,
        }
    }

    /// The theme this choice gives in a window with `appearance`.
    pub(crate) fn theme(self, appearance: WindowAppearance) -> Theme {
        match self {
            Self::System => Theme::for_appearance(appearance),
            Self::Light => Theme::light(),
            Self::Dark => Theme::dark(),
        }
    }
}

// ---- type -------------------------------------------------------------------
pub(crate) const FONT_UI: &str = "Inter";
pub(crate) const FONT_FALLBACK: &str = ".SystemUIFont";

/// A type token carries size, line height (both px) and weight (§3.3).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TextToken {
    pub(crate) size: f32,
    pub(crate) line: f32,
    pub(crate) weight: FontWeight,
}
const fn t(size: f32, line: f32, weight: FontWeight) -> TextToken {
    TextToken { size, line, weight }
}
pub(crate) const TEXT_XS: TextToken = t(11., 14., FontWeight::MEDIUM);
pub(crate) const TEXT_SM: TextToken = t(12., 16., FontWeight::NORMAL);
pub(crate) const TEXT_SM_STRONG: TextToken = t(12., 16., FontWeight::MEDIUM);
pub(crate) const TEXT_MD: TextToken = t(13., 20., FontWeight::NORMAL);
pub(crate) const TEXT_MD_STRONG: TextToken = t(13., 20., FontWeight::MEDIUM);
pub(crate) const TEXT_MD_HEAVY: TextToken = t(13., 20., FontWeight::SEMIBOLD);
pub(crate) const TEXT_LG: TextToken = t(15., 22., FontWeight::SEMIBOLD);
pub(crate) const TEXT_XL: TextToken = t(22., 28., FontWeight::SEMIBOLD);

/// The only way text is sized: `.text(TEXT_MD)` sets size, line height and weight.
pub(crate) trait TextExt: Styled + Sized {
    fn text(self, t: TextToken) -> Self {
        self.text_size(px(t.size))
            .line_height(px(t.line))
            .font_weight(t.weight)
    }
}
impl<T: Styled> TextExt for T {}

/// Sets an OpenType feature set on an element and its children. gpui has no
/// styling method for it.
pub(crate) trait FeaturesExt: Styled + Sized {
    fn features(mut self, features: FontFeatures) -> Self {
        self.text_style()
            .get_or_insert_with(Default::default)
            .font_features = Some(features);
        self
    }
}
impl<T: Styled> FeaturesExt for T {}

/// All interface text: tabular figures and the lowercase l with a tail.
pub(crate) fn features_ui() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1), ("cv05".into(), 1)]))
}
/// Machine strings (links, paths, hashes): tabular figures and the
/// disambiguation set with the slashed zero.
pub(crate) fn features_data() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1), ("ss02".into(), 1)]))
}

// ---- space (§4.1) -----------------------------------------------------------
pub(crate) const SP_2: f32 = 2.;
pub(crate) const SP_4: f32 = 4.;
pub(crate) const SP_6: f32 = 6.;
pub(crate) const SP_8: f32 = 8.;
pub(crate) const SP_12: f32 = 12.;
pub(crate) const SP_16: f32 = 16.;
pub(crate) const SP_20: f32 = 20.;
pub(crate) const SP_24: f32 = 24.;
pub(crate) const SP_32: f32 = 32.;
pub(crate) const SP_48: f32 = 48.;

// ---- shape (§4.2, §4.3) -----------------------------------------------------
pub(crate) const R_BAR: f32 = 1.;
pub(crate) const R_SM: f32 = 2.;
pub(crate) const R_MD: f32 = 4.;
pub(crate) const R_LG: f32 = 8.;
pub(crate) const BORDER: f32 = 1.;
/// Selected-row and nav markers, the tab underline, the drop target's edge.
pub(crate) const MARKER: f32 = 2.;

// ---- focus ring (§5.0) ------------------------------------------------------
pub(crate) const FOCUS_RING: f32 = 2.;
pub(crate) const FOCUS_GAP: f32 = 2.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Ring {
    /// Around the control with a gap: buttons, selects, checkbox and radio boxes, tabs.
    Outside,
    /// Touching the control: text fields.
    Flush,
    /// Inside the control's bounds: rows, menu items, nav items.
    Inside,
}

/// The one focus ring. The control is `relative()` and adds this child only
/// while it has keyboard focus. No fill, no mouse handling. Never a box shadow:
/// gpui paints shadows as filled shapes.
pub(crate) fn focus_ring(placement: Ring, control_radius: f32, cx: &App) -> Div {
    let out = match placement {
        Ring::Outside => FOCUS_GAP + FOCUS_RING,
        Ring::Flush => FOCUS_RING,
        Ring::Inside => 0.,
    };
    div()
        .absolute()
        .top(px(-out))
        .right(px(-out))
        .bottom(px(-out))
        .left(px(-out))
        .rounded(px(control_radius + out))
        .border(px(FOCUS_RING))
        .border_color(cx.global::<Theme>().focus_ring)
}

/// True while the user is moving with the keyboard (set on Tab, Shift-Tab and
/// arrow keys, cleared on any mouse press). The ring is drawn only while true.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct KeyboardNav(pub(crate) bool);
impl Global for KeyboardNav {}

// ---- opacity ----------------------------------------------------------------
pub(crate) const OPACITY_DRAGGED: f32 = 0.6; // a row being dragged
pub(crate) const OPACITY_UNDER_DROP: f32 = 0.4; // rows under the drop target

// ---- windows (§4.6, §5.19, §5.22) -------------------------------------------
pub(crate) const WINDOW_DEFAULT: (f32, f32) = (1120., 720.);
pub(crate) const WINDOW_MIN: (f32, f32) = (720., 480.);
pub(crate) const SETTINGS_DEFAULT: (f32, f32) = (760., 560.);
pub(crate) const SETTINGS_MIN: (f32, f32) = (680., 480.);
pub(crate) const TRAFFIC_LIGHTS: (f32, f32) = (18., 20.); // macOS
pub(crate) const CLIENT_TITLEBAR_H: f32 = 32.; // Linux without system decorations

// ---- regions ----------------------------------------------------------------
pub(crate) const SIDEBAR_W: f32 = 200.;
pub(crate) const SIDEBAR_TOP_MAC: f32 = 52.;
pub(crate) const SIDEBAR_TOP: f32 = 12.;
pub(crate) const TOOLBAR_H: f32 = 52.;
pub(crate) const LIST_HEADER_H: f32 = 28.;
pub(crate) const STATUS_BAR_H: f32 = 28.;
pub(crate) const BANNER_H: f32 = 36.;
pub(crate) const METER_H: f32 = 132.;
pub(crate) const METER_GRAPH_H: f32 = 48.;
pub(crate) const DETAILS_H: f32 = 220.;
pub(crate) const DETAILS_MIN_H: f32 = 160.;
pub(crate) const DETAILS_TAB_BAR_H: f32 = 32.;
pub(crate) const SPLITTER_HIT: f32 = 5.;
/// Main-column width under which the facts grid has two columns, not four.
pub(crate) const DETAILS_BREAK_FACTS: f32 = 648.;
pub(crate) const FACT_VALUE_H: f32 = 24.;

// ---- rows (§5.4) ------------------------------------------------------------
pub(crate) const ROW_H: f32 = 52.;
pub(crate) const ROW_H_COMPACT: f32 = 30.;
pub(crate) const SLOT: (f32, f32) = (56., 32.); // picture slot
pub(crate) const COL_PROGRESS_W: f32 = 200.;
pub(crate) const COL_PROGRESS_NARROW_W: f32 = 120.;
pub(crate) const COL_RATE_W: f32 = 96.;
pub(crate) const COL_ACTIONS_W: f32 = 64.;
pub(crate) const NAME_MIN_W: f32 = 160.;
/// Main-column widths at which comfortable rows change layout (§5.4.4).
pub(crate) const ROW_BREAK_ACTIONS: f32 = 728.;
pub(crate) const ROW_BREAK_PROGRESS: f32 = 648.;
pub(crate) const COMPACT_STATE_W: f32 = 112.;
pub(crate) const COMPACT_PROGRESS_W: f32 = 120.;
pub(crate) const COMPACT_BAR_W: f32 = 76.;
pub(crate) const COMPACT_PERCENT_W: f32 = 36.;
pub(crate) const COMPACT_SIZE_W: f32 = 76.;
pub(crate) const COMPACT_SPEED_W: f32 = 84.;
pub(crate) const COMPACT_TIME_W: f32 = 76.;
/// The same for compact rows: Time left, Size, State label.
pub(crate) const COMPACT_BREAK_TIME: f32 = 784.;
pub(crate) const COMPACT_BREAK_SIZE: f32 = 696.;
pub(crate) const COMPACT_BREAK_STATE: f32 = 608.;
/// Longest hint in a Needs action row, in characters (§5.4.1).
pub(crate) const ROW_HINT_MAX_CHARS: usize = 45;

// ---- controls ---------------------------------------------------------------
pub(crate) const CONTROL_SM: f32 = 24.;
pub(crate) const CONTROL_MD: f32 = 28.;
pub(crate) const CONTROL_LG: f32 = 32.;
pub(crate) const BUTTON_MIN_W: f32 = 80.; // large buttons in dialogs
pub(crate) const BUTTON_PRIMARY_MIN_W: f32 = 96.; // Download
pub(crate) const SELECT_MIN_W: f32 = 160.;
pub(crate) const NUMBER_FIELD_W: f32 = 120.;
pub(crate) const TIME_FIELD_W: f32 = 72.;
pub(crate) const CHECKBOX: f32 = 16.; // also the radio
pub(crate) const CHECK_DASH: (f32, f32) = (8., 2.);
pub(crate) const RADIO_DOT: f32 = 6.;
pub(crate) const STATE_DOT: f32 = 6.;
pub(crate) const ICON: f32 = 16.;
pub(crate) const MARK: f32 = 12.; // state marks, chevrons, sort arrows, ticks
pub(crate) const CARET_W: f32 = 1.5;
pub(crate) const TAG_H: f32 = 18.;
pub(crate) const GROUP_LABEL_H: f32 = 24.;
pub(crate) const NAV_ITEM_H: f32 = 28.;
pub(crate) const NAV_MARKER: (f32, f32) = (2., 16.);
pub(crate) const MENU_ITEM_H: f32 = 28.;
pub(crate) const MENU_GUTTER: f32 = 20.;
pub(crate) const MENU_MIN_W: f32 = 180.;
pub(crate) const MENU_MAX_W: f32 = 320.;
pub(crate) const TOOLTIP_MAX_W: f32 = 280.;
pub(crate) const SCROLLBAR_LANE: f32 = 10.;
pub(crate) const SCROLLBAR_THUMB_W: f32 = 6.;
pub(crate) const SCROLLBAR_THUMB_MIN: f32 = 24.;

// ---- bars and charts (§5.5, §5.6) -------------------------------------------
pub(crate) const BAR_H: f32 = 4.;
pub(crate) const BAR_HEAD: (f32, f32) = (2., 8.);
pub(crate) const DETAILS_BAR_H: f32 = 12.;
pub(crate) const DETAILS_BAR_HEAD: (f32, f32) = (2., 18.);
pub(crate) const BAR_TICK_H: f32 = 4.;
pub(crate) const BAR_RETRY_H: f32 = 6.; // a retrying range, lower half of the details bar
/// Width of the moving block of an indeterminate bar, as a share of the track.
pub(crate) const BAR_INDETERMINATE: f32 = 0.28;
pub(crate) const CHART_LINE: f32 = 1.5; // download line
pub(crate) const CHART_LINE_THIN: f32 = 1.; // upload, limit, grid
pub(crate) const CHART_DASH: (f32, f32) = (4., 4.);
/// The empty state's mark: its two ranges as shares of the track (§6.5).
pub(crate) const MARK_RANGES: [(f32, f32); 2] = [(0., 0.36), (0.60, 0.78)];

// ---- sheets, dialogs, tables (§5.10 to §5.12, §5.20, §5.23) ------------------
pub(crate) const SHEET_W: f32 = 560.;
pub(crate) const SHEET_TOP: f32 = 48.; // below the window's top edge
/// A sheet is at most the window's height minus this.
pub(crate) const SHEET_WINDOW_MARGIN: f32 = 96.;
pub(crate) const DIALOG_W: f32 = 420.; // also the failed-start window
pub(crate) const TOAST_W: f32 = 360.;
pub(crate) const THUMB: (f32, f32) = (96., 54.);
pub(crate) const PRESET_ROW_H: f32 = 36.; // also Sound, Subtitles and editor table rows
pub(crate) const TABLE_HEADER_H: f32 = 24.;
pub(crate) const TABLE_ROW_H: f32 = 28.;
pub(crate) const SHEET_LABEL_W: f32 = 88.; // "Sound", "Subtitles"
pub(crate) const FMT_COL_QUALITY: f32 = 64.;
pub(crate) const FMT_COL_CONTAINS: f32 = 88.;
pub(crate) const FMT_COL_BITRATE: f32 = 64.;
pub(crate) const FMT_COL_SIZE: f32 = 88.;
pub(crate) const LIST_COL_NUMBER: f32 = 32.;
pub(crate) const LIST_COL_DURATION: f32 = 56.;
pub(crate) const TREE_INDENT: f32 = 16.;
pub(crate) const FILE_COL_SIZE: f32 = 76.;
pub(crate) const PEER_COL_CLIENT: f32 = 120.;
pub(crate) const PEER_COL_PROGRESS: f32 = 48.;
pub(crate) const PEER_COL_SPEED: f32 = 84.;
pub(crate) const TRACKER_COL_STATUS: f32 = 120.;
pub(crate) const TRACKER_COL_PEERS: f32 = 56.;
pub(crate) const TRACKER_COL_NEXT: f32 = 84.;
pub(crate) const LOG_COL_TIME: f32 = 64.;
pub(crate) const REPORT_BOX_H: f32 = 160.;
pub(crate) const EMPTY_TEXT_W: f32 = 360.;

// ---- browser extension (§5.24); exported to its CSS with the rest ------------
pub(crate) const EXT_POPUP_W: f32 = 320.;
pub(crate) const EXT_ROW_H: f32 = 44.;
pub(crate) const EXT_PLAYER_MIN: (f32, f32) = (200., 120.);

// ---- settings (§5.13) -------------------------------------------------------
pub(crate) const SETTINGS_NAV_W: f32 = 180.;
pub(crate) const SETTINGS_LABEL_W: f32 = 180.;
pub(crate) const SETTINGS_CONTENT_W: f32 = 520.;
pub(crate) const SETTINGS_HELP_W: f32 = 340.;
pub(crate) const SCHED_COL_DAYS: f32 = 140.;
pub(crate) const SCHED_COL_LIMIT: f32 = 132.;
pub(crate) const CAT_COL_NAME: f32 = 120.;
pub(crate) const CAT_COL_FOLDER: f32 = 160.;

// ---- elevation: (offset y, blur) in px; spread 0; colour from the theme ------
pub(crate) const SHADOW_MENU: (f32, f32) = (4., 12.);
pub(crate) const SHADOW_DIALOG: (f32, f32) = (12., 32.);

// ---- motion, milliseconds (§7) ----------------------------------------------
pub(crate) const MS_INDETERMINATE: u64 = 1400;
pub(crate) const MS_SPINNER: u64 = 900;
pub(crate) const MS_DONE_HOLD: u64 = 600;
pub(crate) const MS_DONE_FADE: u64 = 200;
pub(crate) const MS_PANEL_IN: u64 = 140;
pub(crate) const MS_PANEL_OUT: u64 = 100;
pub(crate) const MS_TOAST_IN: u64 = 160;
pub(crate) const MS_TOAST_OUT: u64 = 120;
pub(crate) const MS_TOOLTIP_DELAY: u64 = 500;
pub(crate) const MS_SCROLLBAR_HIDE: u64 = 800;
pub(crate) const MS_TOAST: u64 = 4000;
pub(crate) const MS_TOAST_ACTION: u64 = 8000;
/// How far a sheet, dialog or toast rises as it appears, in px.
pub(crate) const PANEL_RISE: f32 = 8.;
pub(crate) const SPEED_SAMPLES_METER: usize = 60;
pub(crate) const SPEED_SAMPLES_GRAPH: usize = 300;

// ---- the old look: goes once the views are restyled -------------------------

/// The main content area.
pub(crate) fn bg() -> Rgba {
    rgb(0x0c0d10)
}
/// The sidebar. On macOS it's translucent over the window's blur.
pub(crate) fn sidebar() -> Rgba {
    if cfg!(target_os = "macos") {
        rgba(0x121318d0)
    } else {
        rgb(0x121318)
    }
}
/// Cards, fields, hovered rows.
pub(crate) fn surface() -> Rgba {
    rgb(0x15171c)
}
pub(crate) fn surface_hover() -> Rgba {
    rgb(0x1b1e24)
}
pub(crate) fn border() -> Rgba {
    rgba(0xffffff12)
}
pub(crate) fn border_strong() -> Rgba {
    rgba(0xffffff1f)
}
pub(crate) fn text() -> Rgba {
    rgb(0xf2f3f5)
}
pub(crate) fn text_secondary() -> Rgba {
    rgb(0xa3a7b1)
}
pub(crate) fn text_tertiary() -> Rgba {
    rgb(0x6c717d)
}
pub(crate) fn accent() -> Rgba {
    rgb(0x7a6cff)
}
pub(crate) fn accent_from() -> Rgba {
    rgb(0x8b5cff)
}
pub(crate) fn accent_to() -> Rgba {
    rgb(0x4f8cff)
}
pub(crate) fn success() -> Rgba {
    rgb(0x34d399)
}
pub(crate) fn warning() -> Rgba {
    rgb(0xf5b83d)
}
pub(crate) fn danger() -> Rgba {
    rgb(0xf87171)
}

pub(crate) fn placeholder() -> Hsla {
    Hsla::from(text_tertiary())
}
pub(crate) fn selection() -> Hsla {
    Hsla::from(accent()).opacity(0.35)
}

/// A colour at a lower opacity (tinted backgrounds, glows).
pub(crate) fn alpha(color: Rgba, opacity: f32) -> Hsla {
    Hsla::from(color).opacity(opacity)
}

pub(crate) fn accent_gradient() -> gpui::Background {
    linear_gradient(
        135.,
        linear_color_stop(accent_from(), 0.),
        linear_color_stop(accent_to(), 1.),
    )
}

/// A soft coloured glow under accent elements.
pub(crate) fn glow(color: Rgba, strength: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: alpha(color, strength),
        offset: point(px(0.), px(4.)),
        blur_radius: px(18.),
        spread_radius: px(-4.),
    }]
}

// ---- widgets ---------------------------------------------------------------

/// An icon from `assets/icons`, tinted with `color`.
pub(crate) fn icon(name: &str, size: f32, color: impl Into<Hsla>) -> Svg {
    svg()
        .path(icon_path(name))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// The prominent gradient button.
pub(crate) fn primary_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .h(px(44.))
        .px_5()
        .rounded_xl()
        .bg(accent_gradient())
        .shadow(glow(accent(), 0.55))
        .text_color(gpui::white())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|s| s.opacity(0.92))
        .active(|s| s.opacity(0.8))
        .child(icon(icon_name, 16., gpui::white()))
        .child(label.into())
}

/// A quiet button with an icon and a label (toolbar actions).
pub(crate) fn ghost_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .h(px(32.))
        .px_3()
        .rounded_lg()
        .border_1()
        .border_color(border())
        .text_sm()
        .text_color(text_secondary())
        .cursor_pointer()
        .hover(|s| s.bg(surface_hover()).text_color(text()))
        .active(|s| s.opacity(0.8))
        .child(icon(icon_name, 14., text_secondary()))
        .child(label.into())
}

/// A square icon-only button (row actions). `color` tints the icon.
pub(crate) fn icon_button(
    id: impl Into<ElementId>,
    icon_name: &str,
    color: impl Into<Hsla>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(30.))
        .rounded_lg()
        .cursor_pointer()
        .hover(|s| s.bg(border_strong()))
        .active(|s| s.opacity(0.7))
        .child(icon(icon_name, 15., color))
}

/// A thin rounded progress bar. `fraction` is 0.0..=1.0; `None` draws an
/// empty track (size unknown).
pub(crate) fn progress_bar(fraction: Option<f32>, fill: Option<Rgba>) -> Div {
    let track = div()
        .h(px(4.))
        .w_full()
        .rounded_full()
        .bg(rgba(0xffffff10))
        .overflow_hidden();
    let Some(f) = fraction else {
        return track;
    };
    let bar = div().h_full().w(relative(f.clamp(0.0, 1.0))).rounded_full();
    track.child(match fill {
        Some(color) => bar.bg(color),
        None => bar.bg(accent_gradient()),
    })
}

/// A small coloured dot (status, legend).
pub(crate) fn dot(color: Rgba) -> Div {
    div().size(px(6.)).flex_none().rounded_full().bg(color)
}

// ---- file kinds ------------------------------------------------------------

/// What a file is, from its extension; picks the tile's icon and colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileKind {
    Video,
    Audio,
    Image,
    Archive,
    Document,
    App,
    Other,
}

impl FileKind {
    pub(crate) fn from_name(name: &str) -> Self {
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "ts" | "flv" => Self::Video,
            "mp3" | "m4a" | "aac" | "opus" | "ogg" | "flac" | "wav" => Self::Audio,
            "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "avif" | "svg" => Self::Image,
            "zip" | "rar" | "7z" | "tar" | "gz" | "xz" | "bz2" | "zst" | "tgz" => Self::Archive,
            "pdf" | "doc" | "docx" | "txt" | "epub" | "xls" | "xlsx" | "ppt" | "pptx" | "md" => {
                Self::Document
            }
            "dmg" | "pkg" | "exe" | "msi" | "deb" | "rpm" | "appimage" | "apk" | "iso" => Self::App,
            _ => Self::Other,
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Image => "image",
            Self::Archive => "archive",
            Self::Document => "document",
            Self::App => "app",
            Self::Other => "file",
        }
    }

    fn color(self) -> Rgba {
        match self {
            Self::Video => rgb(0xa78bfa),
            Self::Audio => rgb(0xf472b6),
            Self::Image => rgb(0x2dd4bf),
            Self::Archive => rgb(0xfbbf24),
            Self::Document => rgb(0x60a5fa),
            Self::App => rgb(0x34d399),
            Self::Other => rgb(0x9ca3af),
        }
    }
}

/// The rounded, tinted square with a file-type icon at the start of a row.
pub(crate) fn file_tile(kind: FileKind) -> AnyElement {
    let color = kind.color();
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(40.))
        .rounded_xl()
        .bg(alpha(color, 0.12))
        .border_1()
        .border_color(alpha(color, 0.18))
        .child(icon(kind.icon(), 19., color))
        .into_any_element()
}

/// Single-line text that ends in "…" when it doesn't fit.
///
/// gpui 0.2.2's `truncate()` (no-wrap + ellipsis) caches the first, unbounded
/// measurement and never truncates. Wrapping text clamped to one line is
/// re-measured at the real width, so the ellipsis works.
pub(crate) trait OneLine: Styled + Sized {
    fn one_line(self) -> Self {
        self.text_ellipsis().line_clamp(1)
    }
}

impl<T: Styled> OneLine for T {}

#[cfg(test)]
mod tests {
    use gpui::{Hsla, Rgba, WindowAppearance};

    use super::{FileKind, Theme, ThemeChoice};

    #[test]
    fn dark_appearances_give_the_dark_theme() {
        assert_eq!(Theme::for_appearance(WindowAppearance::Dark), Theme::dark());
        assert_eq!(
            Theme::for_appearance(WindowAppearance::VibrantDark),
            Theme::dark()
        );
        assert_eq!(
            Theme::for_appearance(WindowAppearance::Light),
            Theme::light()
        );
        assert_eq!(
            Theme::for_appearance(WindowAppearance::VibrantLight),
            Theme::light()
        );
        assert_ne!(Theme::dark(), Theme::light());
    }

    #[test]
    fn the_variable_forces_a_theme() {
        assert_eq!(ThemeChoice::parse(Some("dark")), ThemeChoice::Dark);
        assert_eq!(ThemeChoice::parse(Some(" Light ")), ThemeChoice::Light);
        assert_eq!(ThemeChoice::parse(Some("")), ThemeChoice::System);
        assert_eq!(ThemeChoice::parse(Some("sepia")), ThemeChoice::System);
        assert_eq!(ThemeChoice::parse(None), ThemeChoice::System);
    }

    #[test]
    fn a_forced_theme_ignores_the_window() {
        let (light, dark) = (WindowAppearance::Light, WindowAppearance::Dark);
        assert_eq!(ThemeChoice::Dark.theme(light), Theme::dark());
        assert_eq!(ThemeChoice::Light.theme(dark), Theme::light());
        assert_eq!(ThemeChoice::System.theme(dark), Theme::dark());
        assert_eq!(ThemeChoice::System.theme(light), Theme::light());
    }

    // ---- contrast (design system, section 2.7) --------------------------------

    /// A colour as 8 bits per channel, which is how it reaches the screen.
    fn rgb8(color: Hsla) -> [u8; 3] {
        let c = Rgba::from(color);
        [c.r, c.g, c.b].map(|channel| (channel * 255.).round() as u8)
    }

    /// A translucent fill laid over an opaque surface, rounded to 8 bits per
    /// channel: what a hovered or pressed surface really shows.
    fn over(fill: Hsla, surface: Hsla) -> [u8; 3] {
        let (top, under, alpha) = (rgb8(fill), rgb8(surface), f64::from(fill.a));
        [0, 1, 2]
            .map(|i| (f64::from(top[i]) * alpha + f64::from(under[i]) * (1. - alpha)).round() as u8)
    }

    /// WCAG 2.x relative luminance.
    fn luminance(color: [u8; 3]) -> f64 {
        let [r, g, b] = color.map(|channel| {
            let c = f64::from(channel) / 255.;
            if c <= 0.03928 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    }

    /// WCAG 2.x contrast ratio, 1 to 21.
    fn ratio(a: [u8; 3], b: [u8; 3]) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    const TEXT: f64 = 4.5;
    /// Control edges, glyphs and chart marks.
    const EDGE: f64 = 3.0;
    /// Disabled text: exempt from 4.5, kept readable.
    const DISABLED: f64 = 2.3;
    /// A bar track against the row fill behind it: seen, not informative.
    const TRACK: f64 = 1.15;

    /// A surface a foreground can sit on: a background at rest, or with the
    /// hover or the pressed fill over it.
    type Surface = (&'static str, [u8; 3]);

    fn rest(name: &'static str, bg: Hsla) -> Surface {
        (name, rgb8(bg))
    }

    /// `bg` at rest, hovered and pressed, in that order.
    fn three(t: &Theme, names: [&'static str; 3], bg: Hsla) -> [Surface; 3] {
        [
            (names[0], rgb8(bg)),
            (names[1], over(t.fill_hover, bg)),
            (names[2], over(t.fill_pressed, bg)),
        ]
    }

    fn chrome(t: &Theme) -> [Surface; 3] {
        let names = ["chrome", "chrome+hover", "chrome+pressed"];
        three(t, names, t.bg_chrome)
    }
    fn sheet(t: &Theme) -> [Surface; 3] {
        three(t, ["sheet", "sheet+hover", "sheet+pressed"], t.bg_sheet)
    }
    fn raised(t: &Theme) -> [Surface; 3] {
        let names = ["raised", "raised+hover", "raised+pressed"];
        three(t, names, t.bg_raised)
    }
    fn selected(t: &Theme) -> [Surface; 2] {
        [
            rest("selected", t.bg_selected),
            rest("selected_hover", t.bg_selected_hover),
        ]
    }

    /// Checks every foreground against every surface, apart from the pairs in
    /// `skip`, and adds what falls short to `gaps`.
    fn check(
        gaps: &mut Vec<String>,
        theme: &str,
        foregrounds: &[(&'static str, Hsla)],
        surfaces: &[Surface],
        needs: f64,
        skip: &[(&str, &str)],
    ) {
        for (fg_name, fg) in foregrounds {
            for (bg_name, bg) in surfaces {
                if skip.contains(&(fg_name, bg_name)) {
                    continue;
                }
                let got = ratio(rgb8(*fg), *bg);
                if got < needs {
                    gaps.push(format!(
                        "{theme}: {fg_name} on {bg_name} is {got:.2}, needs {needs}"
                    ));
                }
            }
        }
    }

    /// Every pair of the tables in section 2.7, in one theme.
    fn contrast_gaps(name: &str, t: &Theme) -> Vec<String> {
        let mut gaps = Vec::new();
        let [chrome, sheet, raised] = [chrome(t), sheet(t), raised(t)];
        let selected = selected(t);
        let field = rest("field", t.bg_field);

        // Text on every surface it can sit on.
        let surfaces = [&chrome[..], &sheet, &raised, &[field], &selected].concat();
        check(
            &mut gaps,
            name,
            &[
                ("text_primary", t.text_primary),
                ("text_secondary", t.text_secondary),
                ("text_tertiary", t.text_tertiary),
            ],
            &surfaces,
            TEXT,
            // The only tertiary text on a raised surface is a menu item's
            // shortcut, and that is text_secondary while the item is
            // highlighted or pressed.
            &[("text_tertiary", "raised+pressed")],
        );

        // State colours used as text. They are never in a field.
        let surfaces = [&chrome[..], &sheet, &raised, &selected].concat();
        check(
            &mut gaps,
            name,
            &[
                ("accent_text", t.accent_text),
                ("state_downloading", t.state_downloading),
                ("state_done", t.state_done),
                ("state_failed", t.state_failed),
                ("state_warning", t.state_warning),
                ("state_paused", t.state_paused),
                ("state_queued", t.state_queued),
            ],
            &surfaces,
            TEXT,
            // A queued state never sits on a raised surface.
            &[("state_queued", "raised+pressed")],
        );

        // File-type glyphs. On a raised surface they are never pressed.
        let surfaces = [&chrome[..], &sheet, &selected, &raised[..2]].concat();
        check(
            &mut gaps,
            name,
            &[
                ("type_video", t.type_video),
                ("type_audio", t.type_audio),
                ("type_image", t.type_image),
                ("type_archive", t.type_archive),
                ("type_document", t.type_document),
                ("type_app", t.type_app),
                ("type_other", t.type_other),
            ],
            &surfaces,
            EDGE,
            &[],
        );

        // Control edges and fills against every surface and fill they can meet.
        let surfaces = [&chrome[..], &sheet, &raised, &[field], &selected].concat();
        check(
            &mut gaps,
            name,
            &[
                ("border_control", t.border_control),
                ("border_strong", t.border_strong),
                ("focus_ring", t.focus_ring),
                ("accent", t.accent),
                ("danger_fill", t.danger_fill),
            ],
            &surfaces,
            EDGE,
            // A hovered or pressed control draws its own edge in
            // border_strong, and nothing with a border_control edge sits
            // inside a hovered or pressed thing on chrome.
            &[
                ("border_control", "chrome+hover"),
                ("border_control", "chrome+pressed"),
            ],
        );

        // Chart lines.
        check(
            &mut gaps,
            name,
            &[
                ("chart_down", t.chart_down),
                ("chart_up", t.chart_up),
                ("chart_limit", t.chart_limit),
            ],
            &[chrome[0], sheet[0]],
            EDGE,
            &[],
        );

        // Labels on the filled buttons, in all three states of the fill.
        check(
            &mut gaps,
            name,
            &[("text_on_accent", t.text_on_accent)],
            &[
                rest("accent", t.accent),
                rest("accent_hover", t.accent_hover),
                rest("accent_pressed", t.accent_pressed),
            ],
            TEXT,
            &[],
        );
        check(
            &mut gaps,
            name,
            &[("text_on_danger", t.text_on_danger)],
            &[
                rest("danger_fill", t.danger_fill),
                rest("danger_fill_hover", t.danger_fill_hover),
                rest("danger_fill_pressed", t.danger_fill_pressed),
            ],
            TEXT,
            &[],
        );

        // Banners and tags: text and the matching state colour on each tint.
        for (tint_name, tint, state_name, state) in [
            (
                "danger_subtle",
                t.danger_subtle,
                "state_failed",
                t.state_failed,
            ),
            (
                "warning_subtle",
                t.warning_subtle,
                "state_warning",
                t.state_warning,
            ),
            ("info_subtle", t.info_subtle, "accent_text", t.accent_text),
        ] {
            check(
                &mut gaps,
                name,
                &[
                    ("text_primary", t.text_primary),
                    ("text_secondary", t.text_secondary),
                    (state_name, state),
                ],
                &[rest(tint_name, tint)],
                TEXT,
                &[],
            );
        }

        // Selected text in a field.
        check(
            &mut gaps,
            name,
            &[("text_primary", t.text_primary)],
            &[rest("text_selection", t.text_selection)],
            TEXT,
            &[],
        );

        // The bar's colours on both tracks. A retrying range is only drawn in
        // the details bar, which is never in a selected row.
        let on_bar = [
            ("seg_done", t.seg_done),
            ("seg_paused", t.seg_paused),
            ("seg_done_ok", t.seg_done_ok),
            ("seg_head", t.seg_head),
            ("seg_retry", t.seg_retry),
        ];
        let track = rest("seg_empty", t.seg_empty);
        let track_selected = rest("seg_empty_selected", t.seg_empty_selected);
        check(&mut gaps, name, &on_bar, &[track], EDGE, &[]);
        check(&mut gaps, name, &on_bar[..4], &[track_selected], EDGE, &[]);

        // Disabled text only sits on these four surfaces.
        check(
            &mut gaps,
            name,
            &[("text_disabled", t.text_disabled)],
            &[chrome[0], sheet[0], raised[0], field],
            DISABLED,
            &[],
        );

        // Each track against the row fills it rests on: a row at rest, a
        // hovered row, a selected row and a selected row under the pointer.
        check(
            &mut gaps,
            name,
            &[("seg_empty", t.seg_empty)],
            &sheet[..2],
            TRACK,
            &[],
        );
        check(
            &mut gaps,
            name,
            &[("seg_empty_selected", t.seg_empty_selected)],
            &selected,
            TRACK,
            &[],
        );
        gaps
    }

    #[test]
    fn every_pair_of_the_dark_theme_has_enough_contrast() {
        let gaps = contrast_gaps("dark", &Theme::dark());
        assert!(gaps.is_empty(), "{}", gaps.join("\n"));
    }

    #[test]
    fn every_pair_of_the_light_theme_has_enough_contrast() {
        let gaps = contrast_gaps("light", &Theme::light());
        assert!(gaps.is_empty(), "{}", gaps.join("\n"));
    }

    /// The formula against figures printed in the design system, so a slip in
    /// the luminance or the compositing cannot make the two tests above pass.
    #[test]
    fn the_formula_gives_the_documented_figures() {
        let close = |got: f64, documented: f64| (got - documented).abs() < 0.006;
        let (dark, light) = (Theme::dark(), Theme::light());

        assert!(close(ratio([0, 0, 0], [255, 255, 255]), 21.0));
        assert!(close(
            ratio(rgb8(dark.text_primary), rgb8(dark.bg_chrome)),
            15.32
        ));
        assert!(close(
            ratio(rgb8(light.text_primary), rgb8(light.bg_sheet)),
            16.64
        ));
        // The composites printed in section 2.1.
        assert_eq!(over(dark.fill_hover, dark.bg_sheet), [0x29, 0x27, 0x25]);
        assert_eq!(over(dark.fill_pressed, dark.bg_raised), [0x3B, 0x39, 0x36]);
        assert_eq!(over(light.fill_hover, light.bg_chrome), [0xE6, 0xE4, 0xDF]);
        assert_eq!(over(light.fill_pressed, light.bg_sheet), [0xE7, 0xE6, 0xE4]);
        // The lowest figures of the edge tables, both on a composite.
        assert!(close(
            ratio(
                rgb8(dark.border_control),
                over(dark.fill_pressed, dark.bg_raised)
            ),
            3.05
        ));
        assert!(close(
            ratio(rgb8(light.border_control), rgb8(light.bg_selected_hover)),
            3.10
        ));
        // A pair the tables rule out really is below the line.
        assert!(
            ratio(
                rgb8(light.border_control),
                over(light.fill_pressed, light.bg_chrome)
            ) < EDGE
        );
    }

    #[test]
    fn kinds_from_names() {
        assert_eq!(FileKind::from_name("clip.MP4"), FileKind::Video);
        assert_eq!(FileKind::from_name("song.m4a"), FileKind::Audio);
        assert_eq!(FileKind::from_name("rustc-src.tar.xz"), FileKind::Archive);
        assert_eq!(FileKind::from_name("README"), FileKind::Other);
    }
}
