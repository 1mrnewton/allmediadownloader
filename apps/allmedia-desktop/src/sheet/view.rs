//! The sheet on screen: a header and a footer that stay, and between them a
//! body that scrolls.

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use allmedia_core::GoesTo;
use gpui::{
    Animation, AnimationExt, AnyElement, App, ClickEvent, Context, DismissEvent, Div, Entity,
    EventEmitter, FocusHandle, Focusable, IntoElement, KeyDownEvent, Pixels, Render, ScrollHandle,
    SharedString, Stateful, Window, canvas, div, ease_out_quint, point, prelude::*, px, quadratic,
};

use super::{
    choice::{Choice, Choosing, Row},
    names,
    offer::{Contents, FormatOffer, Offer, Preset, PresetOffer, Reason, Size, SubtitleOffer},
    parts, words,
};
use crate::{
    format,
    theme::{
        BORDER, BUTTON_MIN_W, BUTTON_PRIMARY_MIN_W, CHECKBOX, CONTROL_LG, CONTROL_SM,
        FMT_COL_BITRATE, FMT_COL_CONTAINS, FMT_COL_QUALITY, FMT_COL_SIZE, FeaturesExt,
        LIST_COL_DURATION, LIST_COL_NUMBER, MS_PANEL_IN, MS_PANEL_OUT, OneLine, PANEL_RISE,
        PRESET_ROW_H, R_LG, ReduceMotion, SHEET_LABEL_W, SHEET_TOP, SHEET_W, SHEET_WINDOW_MARGIN,
        SP_4, SP_8, SP_12, SP_16, TABLE_HEADER_H, TABLE_ROW_H, TEXT_MD, TEXT_MD_STRONG, TEXT_SM,
        TEXT_SM_STRONG, THUMB, TextExt, Theme, features_data, features_name,
    },
    ui::{
        Button, ButtonKind, ButtonSize, Check, Checkbox, DIALOG, FocusBack, Pictures, Scrollbar,
        Select, check_box, cut_text, cycle_focus, fitted_line, focus_keeper_in, in_menu, message,
        panel, path_line, picture, radio, row, rows, section, shows_ring, tab_direction,
    },
};

/// What stands in a table cell that has no value.
const NO_VALUE: &str = "–";
const TITLE_LINES: usize = 2;
const LEFT_OUT_LINES: usize = 2;
/// The button over the formats table, with room for its focus ring.
const TABLE_BUTTON_ROW_H: f32 = CONTROL_SM + 2. * SP_4;

/// How long a sheet takes no answer after it came up. What is pressed in that
/// time was meant for what stood there before: the second half of a double
/// click comes no later. Whoever asked for the sheet may have waited for it,
/// and has not seen it either.
const UNSEEN: Duration = Duration::from_millis(500);

/// What the user did.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SheetEvent {
    /// The sheet stays, with its button busy, until it is closed or told
    /// what went wrong.
    Download {
        choice: Choice,
        /// The preset is to be the default from now on.
        remember: bool,
        /// The folder that was picked while the sheet was open. Without one the
        /// downloads go where they would have gone.
        folder: Option<PathBuf>,
        /// The language of the sound, when the video offers a choice.
        sound: Option<String>,
        subtitles: Option<SubtitleOffer>,
    },
    /// The sheet is closing by itself.
    Cancel,
    ChangeFolder,
    /// The link has expired and the page is to be read again. The sheet
    /// waits for [`FormatSheet::set_offer`].
    ReadAgain,
    OpenSettings,
}

/// What went wrong while the sheet is open (§5.10.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// Nothing can be downloaded without ffmpeg, and it is not there.
    NeedsFfmpeg,
    Expired,
    /// The choice does not fit. Shown until another one is chosen that does,
    /// or that may: one of unknown size is let through, to be refused in its
    /// turn.
    #[allow(dead_code)] // For a core that looks at the disk before it starts.
    NoSpace {
        disk: SharedString,
        free: u64,
    },
    /// The choice can't be downloaded, in these words. Shown until another
    /// one is chosen. It comes from [`FormatSheet::refuse`].
    Refused(SharedString),
}

pub(crate) struct Options {
    /// Where the downloads go, unless another folder is picked. `None`: it is
    /// said as soon as it is known ([`FormatSheet::set_goes_to`]).
    pub(crate) goes_to: Option<GoesTo>,
    /// The default from the settings, chosen when the sheet opens.
    pub(crate) preset: Preset,
}

/// Where a key takes the keyboard in the list of videos.
#[derive(Clone, Copy)]
enum Move {
    Up,
    Down,
    First,
    Last,
}

/// The top of a group of rows in the body, as if the body were not scrolled.
type Place = Rc<Cell<Pixels>>;

pub(crate) struct FormatSheet {
    offer: Offer,
    default: Preset,
    chosen: Choosing,
    remember: bool,
    /// Where the downloads go by themselves with what is chosen now.
    goes_to: Option<GoesTo>,
    /// The folder that the user picked in this sheet. It stays, whatever is
    /// chosen next.
    picked: Option<PathBuf>,
    message: Option<Message>,
    /// The choice is the one the message was about, whatever is known of its
    /// size.
    refused: bool,
    busy: bool,
    closing: bool,
    /// When it came up, or what it offers was replaced.
    since: Instant,
    sound: Option<Entity<Select>>,
    subtitles: Option<Entity<Select>>,

    /// Holds the focus of everything in the sheet.
    panel: FocusHandle,
    /// The presets and the formats table: one radio group, one tab stop.
    quality: FocusHandle,
    table: FocusHandle,
    /// The box for all videos and the videos: one tab stop.
    list: FocusHandle,
    cancel: FocusHandle,
    /// The row of the list the keyboard is on. 0 is the box for all.
    cursor: usize,
    /// What had the focus before the sheet took it.
    back: FocusBack,

    scroll: ScrollHandle,
    scrollbar: Entity<Scrollbar>,
    presets_at: Place,
    table_button_at: Place,
    formats_at: Place,
    sound_at: Place,
    subtitles_at: Place,
    list_at: Place,
    /// Holds the one in the header.
    pictures: Entity<Pictures>,
    /// The choice is to come into sight once the rows have their places: they
    /// are new, or something over them has come or gone.
    to_reveal: bool,
}

impl EventEmitter<SheetEvent> for FormatSheet {}
/// The sheet has faded out and is to be dropped.
impl EventEmitter<DismissEvent> for FormatSheet {}

impl Focusable for FormatSheet {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.panel.clone()
    }
}

/// What the tests of the window look at.
#[cfg(test)]
impl FormatSheet {
    pub(crate) fn title(&self) -> Option<String> {
        self.offer.title.as_ref().map(ToString::to_string)
    }

    /// It came up at this time.
    pub(crate) fn came_up(&mut self, at: Instant) {
        self.since = at;
    }

    pub(crate) fn since(&self) -> Instant {
        self.since
    }

    /// The presets that can be chosen.
    pub(crate) fn offered(&self) -> Vec<Preset> {
        let presets = self.offer.presets.iter();
        let free = presets.filter(|preset| preset.reason.is_none());
        free.map(|preset| preset.preset).collect()
    }

    /// What the table says each format is.
    pub(crate) fn formats(&self) -> Vec<String> {
        let formats = self.offer.formats().iter();
        formats.map(|format| format.format.to_string()).collect()
    }

    /// What each preset gives, or why it can't be had.
    pub(crate) fn presets_said(&self) -> Vec<(String, Option<Reason>)> {
        let presets = self.offer.presets.iter();
        let said = |offered: &PresetOffer| (offered.facts.to_string(), offered.reason.clone());
        presets.map(said).collect()
    }

    /// Why each format can't be had, if it can't, by its id.
    pub(crate) fn formats_said(&self) -> Vec<(String, Option<Reason>)> {
        let formats = self.offer.formats().iter();
        let said = |format: &FormatOffer| (format.id.clone(), format.reason.clone());
        formats.map(said).collect()
    }

    /// Why each of several videos can't be ticked now.
    pub(crate) fn reasons(&self) -> Vec<Option<Reason>> {
        let videos = 0..self.offer.videos().len();
        videos.map(|ix| self.why_not(ix).cloned()).collect()
    }

    /// The names of several videos.
    pub(crate) fn videos_named(&self) -> Vec<String> {
        let videos = self.offer.videos().iter();
        videos.map(|video| video.title.to_string()).collect()
    }

    /// The two lines of the header.
    pub(crate) fn heading(&self) -> (String, String) {
        let title = words::heading(&self.offer);
        (title.to_string(), words::under_heading(&self.offer))
    }

    /// What each preset says it gives.
    pub(crate) fn facts(&self) -> Vec<String> {
        let presets = self.offer.presets.iter();
        presets.map(|preset| preset.facts.to_string()).collect()
    }

    /// What each preset has at its right.
    pub(crate) fn gives_each(&self) -> Vec<String> {
        let presets = self.offer.presets.iter().enumerate();
        presets.map(|(ix, preset)| self.gives(ix, preset)).collect()
    }
}

/// Where the focus goes when nothing else has it: the quality, or the list of
/// files, which have none, or Cancel when there is nothing to choose.
fn home<'a>(
    chosen: &Choosing,
    offer: &Offer,
    [quality, list, cancel]: [&'a FocusHandle; 3],
) -> &'a FocusHandle {
    if chosen.has_rows(offer) {
        quality
    } else if offer.is_of_files() && chosen.has_videos(offer) {
        list
    } else {
        cancel
    }
}

impl FormatSheet {
    /// A sheet that takes the focus. The window draws it as the last child of
    /// its root, which it covers, and drops it on [`DismissEvent`].
    pub(crate) fn new(
        offer: Offer,
        options: Options,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // The window that is not the active one draws no ring.
        cx.observe_window_activation(window, |_, _, cx| cx.notify())
            .detach();
        // The view that opened it may be dropped, and the sheet with it.
        cx.on_release_in(window, |sheet, window, cx| sheet.give_back(window, cx))
            .detach();
        let chosen = Choosing::new(&offer, options.preset);
        let [panel, quality, table, list, cancel] = [(); 5].map(|()| cx.focus_handle());
        let home = home(&chosen, &offer, [&quality, &list, &cancel]);
        let back = FocusBack::take(home, window, cx);
        let scroll = ScrollHandle::new();
        let pictures = Pictures::new(THUMB, cx);
        cx.observe(&pictures, |_, _, cx| cx.notify()).detach();
        let mut sheet = Self {
            chosen,
            default: options.preset,
            remember: false,
            goes_to: options.goes_to,
            picked: None,
            message: offer.lacks_ffmpeg().then_some(Message::NeedsFfmpeg),
            refused: false,
            busy: false,
            closing: false,
            since: Instant::now(),
            sound: None,
            subtitles: None,
            panel,
            quality,
            table,
            list,
            cancel,
            cursor: 0,
            back,
            scrollbar: cx.new(|_| Scrollbar::new(scroll.clone())),
            scroll,
            presets_at: Place::default(),
            table_button_at: Place::default(),
            formats_at: Place::default(),
            sound_at: Place::default(),
            subtitles_at: Place::default(),
            list_at: Place::default(),
            pictures,
            to_reveal: true,
            offer,
        };
        sheet.offer_languages(None, None, cx);
        sheet
    }

    /// Shows a fresh offer for the same link and keeps what was chosen, as
    /// far as it is still there. Whatever was wrong with the old one is over.
    pub(crate) fn set_offer(&mut self, offer: Offer, cx: &mut Context<Self>) {
        self.chosen = self.chosen.renewed(&self.offer, &offer, self.default);
        let (sound, subtitles) = self.languages(cx);
        let same_languages = self.offer.languages() == offer.languages();
        self.message = offer.lacks_ffmpeg().then_some(Message::NeedsFfmpeg);
        self.offer = offer;
        self.since = Instant::now();
        self.busy = false;
        self.cursor = 0;
        self.to_reveal = true;
        // The focus may be in one of the selects.
        if !same_languages {
            self.offer_languages(sound, subtitles, cx);
        }
        cx.notify();
    }

    /// More is known of what is offered: what a quality gives, or that it
    /// can't be had. Nothing that the user did is undone, unless it was to
    /// choose something that turns out not to be there.
    pub(crate) fn refine(&mut self, offer: Offer, cx: &mut Context<Self>) {
        let before = self.chosen.row();
        self.chosen = self.chosen.refined(&self.offer, &offer, self.default);
        self.offer = offer;
        if self.offer.lacks_ffmpeg() {
            if self.message != Some(Message::NeedsFfmpeg) {
                self.set_message(Some(Message::NeedsFfmpeg), cx);
            }
        } else if self.message == Some(Message::NeedsFfmpeg) {
            self.set_message(None, cx);
        }
        // What is chosen instead may be out of sight.
        self.to_reveal |= self.chosen.row() != before;
        cx.notify();
    }

    /// Whether it asks about several videos or files.
    pub(crate) fn is_for_several(&self) -> bool {
        self.offer.is_for_several()
    }

    /// The picture of the video has come, or is another one.
    pub(crate) fn set_picture(&mut self, file: Option<Arc<Path>>, cx: &mut Context<Self>) {
        if self.offer.picture != file {
            self.offer.picture = file;
            cx.notify();
        }
    }

    /// Whether the header shows a picture.
    #[cfg(test)]
    pub(crate) fn has_picture(&self, cx: &App) -> bool {
        let file = self.offer.picture.as_ref();
        file.is_some_and(|file| self.pictures.read(cx).get(file).is_some())
    }

    /// Says what is wrong, or that it no longer is. The user can act again.
    pub(crate) fn set_message(&mut self, message: Option<Message>, cx: &mut Context<Self>) {
        let had_one = self.message.is_some();
        self.message = message;
        self.refused = self.message.is_some();
        self.busy = false;
        if self.message.is_some() {
            // It stands at the top of the body.
            self.scroll.set_offset(point(px(0.), px(0.)));
            self.to_reveal = false;
        } else if had_one {
            self.to_reveal = true;
        }
        cx.notify();
    }

    /// What was chosen can't be had: its row says why from now on, and `text`
    /// says it at the top. The user picks another.
    pub(crate) fn refuse(
        &mut self,
        choice: &Choice,
        reason: Reason,
        text: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let has_moved_on = self.chosen.choice(&self.offer).as_ref() != Some(choice);
        self.refuse_sent(choice, reason, text, has_moved_on, cx);
    }

    /// The same, where the sheet itself can't tell whether the user has chosen
    /// something else since: it was for several videos then.
    pub(crate) fn refuse_sent(
        &mut self,
        choice: &Choice,
        reason: Reason,
        text: impl Into<SharedString>,
        has_moved_on: bool,
        cx: &mut Context<Self>,
    ) {
        if self.offer.bar(choice, reason) && !has_moved_on {
            self.chosen.choose_nothing();
        }
        if self.offer.lacks_ffmpeg() {
            // Another one is of no use.
            self.set_message(Some(Message::NeedsFfmpeg), cx);
        } else if has_moved_on {
            // The words are about the choice before. Its row has them.
            self.set_busy(false, cx);
        } else {
            self.set_message(Some(Message::Refused(text.into())), cx);
        }
    }

    /// Whether there would be more to choose from with ffmpeg. Not while it
    /// waits for an answer: that comes first.
    pub(crate) fn wants_ffmpeg(&self) -> bool {
        !self.busy && self.offer.wants_ffmpeg()
    }

    /// Only these of several videos are left to be asked about, by their
    /// items. What is chosen for them stays.
    pub(crate) fn keep(&mut self, items: &[usize], cx: &mut Context<Self>) {
        let mut left = self.offer.clone();
        left.keep(items);
        self.chosen = self.chosen.renewed(&self.offer, &left, self.default);
        self.offer = left;
        self.since = Instant::now();
        self.cursor = 0;
        cx.notify();
    }

    /// Those of several videos that the user has unticked, by their items.
    /// One that can't be had with what is chosen is not among them.
    pub(crate) fn unwanted(&self) -> Vec<usize> {
        self.chosen.unwanted(&self.offer)
    }

    /// The videos that are wanted and can't be had with this preset, but with
    /// another one, by their items.
    pub(crate) fn lacking(&self, preset: Preset) -> Vec<(usize, Reason)> {
        self.chosen.lacking(&self.offer, preset)
    }

    /// The preset that is chosen now.
    pub(crate) fn preset_chosen(&self) -> Option<Preset> {
        let at = self.chosen.preset()?;
        Some(self.offer.presets.get(at)?.preset)
    }

    /// These of several videos can't be had with this preset, each for its
    /// own reason. Their rows say so for as long as it is chosen, and `text`
    /// says it at the top. With another preset they are what they were.
    pub(crate) fn refuse_some(
        &mut self,
        preset: Preset,
        refused: Vec<(usize, Reason)>,
        text: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let mut presets = self.offer.presets.iter();
        let Some(at) = presets.position(|offered| offered.preset == preset) else {
            return;
        };
        for (item, reason) in refused {
            self.offer.bar_video(item, at, reason);
        }
        if self.offer.lacks_ffmpeg() {
            // Another one is of no use.
            self.set_message(Some(Message::NeedsFfmpeg), cx);
        } else if self.chosen.preset() == Some(at) {
            self.set_message(Some(Message::Refused(text.into())), cx);
        } else {
            // The words are about the preset before.
            self.set_busy(false, cx);
        }
    }

    pub(crate) fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.busy = busy;
        cx.notify();
    }

    /// What is chosen now, whether or not it can be downloaded.
    pub(crate) fn chosen(&self) -> Option<Choice> {
        self.chosen.choice(&self.offer)
    }

    /// Where the downloads go. `None`: that is not known yet.
    pub(crate) fn goes_to(&self) -> Option<GoesTo> {
        let picked = self.picked.clone().map(GoesTo::Folder);
        picked.or_else(|| self.goes_to.clone())
    }

    /// Where the downloads go with what is chosen now, unless the user has
    /// picked a folder.
    pub(crate) fn set_goes_to(&mut self, goes_to: GoesTo, cx: &mut Context<Self>) {
        let goes_to = Some(goes_to);
        if self.goes_to != goes_to {
            self.goes_to = goes_to;
            cx.notify();
        }
    }

    /// The user has picked this folder.
    pub(crate) fn set_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        self.picked = Some(folder);
        cx.notify();
    }

    /// The quality is the default now. The box is not ticked any more, so that
    /// what is chosen for the downloads that are left stays theirs.
    pub(crate) fn set_remembered(&mut self, cx: &mut Context<Self>) {
        self.remember = false;
        cx.notify();
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.closing
    }

    /// Fades out and gives the focus back.
    pub(crate) fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.give_back(window, cx);
        if ReduceMotion::is_on(cx) {
            cx.emit(DismissEvent);
            return;
        }
        cx.spawn(async move |sheet, cx| {
            let fade = Duration::from_millis(MS_PANEL_OUT);
            cx.background_executor().timer(fade).await;
            // The window may be gone by now.
            let _ = sheet.update(cx, |_, cx| cx.emit(DismissEvent));
        })
        .detach();
        cx.notify();
    }

    // ---- state ------------------------------------------------------------------

    /// The selects for the languages. `sound` and `subtitles` were chosen
    /// before and stay when they are still offered.
    fn offer_languages(
        &mut self,
        sound: Option<String>,
        subtitles: Option<SubtitleOffer>,
        cx: &mut Context<Self>,
    ) {
        (self.sound, self.subtitles) = (None, None);
        let (sounds, offered) = self.offer.languages();
        if sounds.len() > 1 {
            let at = |lang| sounds.iter().position(|s| Some(&s.lang) == lang);
            let chosen = at(sound.as_ref())
                .or_else(|| sounds.iter().position(|s| s.original))
                .unwrap_or(0);
            let names: Vec<_> = sounds.iter().map(words::sound_name).collect();
            self.sound = Some(cx.new(|cx| Select::new(names, chosen, cx)));
        }
        if !offered.is_empty() {
            let at = subtitles.and_then(|was| offered.iter().position(|s| *s == was));
            let names = std::iter::once(SharedString::from("None"))
                .chain(offered.iter().map(words::subtitle_name));
            // The first is None.
            let chosen = at.map_or(0, |at| at + 1);
            self.subtitles = Some(cx.new(|cx| Select::new(names, chosen, cx)));
        }
    }

    fn languages(&self, cx: &App) -> (Option<String>, Option<SubtitleOffer>) {
        let (sounds, subtitles) = self.offer.languages();
        let chosen = |select: &Option<Entity<Select>>| Some(select.as_ref()?.read(cx).chosen());
        let sound = chosen(&self.sound).and_then(|ix| sounds.get(ix));
        let subtitle = chosen(&self.subtitles)
            .and_then(|ix| ix.checked_sub(1))
            .and_then(|ix| subtitles.get(ix));
        (sound.map(|s| s.lang.clone()), subtitle.cloned())
    }

    /// Whether there is too little room for the choice, as far as is known.
    fn lacks_space(&self) -> bool {
        let Some(Message::NoSpace { free, .. }) = &self.message else {
            return false;
        };
        self.refused || self.chosen.known_bytes(&self.offer) > *free
    }

    /// Changes the choice. What was refused before says nothing about a new
    /// one.
    fn change(&mut self, change: impl FnOnce(&mut Choosing, &Offer)) {
        let before = self.chosen.choice(&self.offer);
        change(&mut self.chosen, &self.offer);
        if self.chosen.choice(&self.offer) != before {
            self.refused = false;
        }
    }

    /// Changes the row of the radio group.
    fn change_row(&mut self, change: impl FnOnce(&mut Choosing, &Offer)) {
        let said = |sheet: &Self| sheet.message_text().is_some();
        let before = said(self);
        self.change(change);
        // The message comes and goes above the rows and moves them.
        self.to_reveal |= said(self) != before;
        // With another preset the row that the keyboard is on may not be there
        // to be ticked.
        if self.cursor > 0 && self.why_not(self.cursor - 1).is_some() {
            self.cursor = 0;
        }
    }

    /// The choice, if it can be downloaded now.
    fn ready(&self) -> Option<Choice> {
        let stopped = matches!(self.message, Some(Message::NeedsFfmpeg | Message::Expired))
            || self.lacks_space();
        self.chosen.choice(&self.offer).filter(|_| !stopped)
    }

    /// Presses the primary button, whichever it is.
    fn act(&mut self, cx: &mut Context<Self>) {
        if self.busy || self.closing {
            return;
        }
        let event = if self.message == Some(Message::Expired) {
            SheetEvent::ReadAgain
        } else {
            let Some(choice) = self.ready() else {
                return;
            };
            let (sound, subtitles) = self.languages(cx);
            SheetEvent::Download {
                choice,
                remember: self.remembers(),
                folder: self.picked.clone(),
                sound,
                subtitles,
            }
        };
        self.busy = true;
        cx.emit(event);
        cx.notify();
    }

    /// Whether an answer can be about this sheet: somebody has had the time to
    /// see it.
    pub(crate) fn is_seen(&self) -> bool {
        self.since.elapsed() >= UNSEEN
    }

    /// Whether a press of Download or Cancel was meant for this sheet. Both
    /// stand where those of the sheet before stood.
    fn is_meant(&self, click: &ClickEvent) -> bool {
        self.is_seen() && click.click_count() < 2
    }

    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.closing {
            cx.emit(SheetEvent::Cancel);
            self.close(window, cx);
        }
    }

    /// Only a preset can become the default. A format of the table belongs to
    /// this one video, so the box is off and out of use while one is chosen,
    /// and comes back as it was.
    fn may_remember(&self) -> bool {
        matches!(self.chosen.row(), Some(Row::Preset(_)))
    }

    fn remembers(&self) -> bool {
        self.remember && self.may_remember()
    }

    fn choose(&mut self, row: Row, window: &mut Window, cx: &mut Context<Self>) {
        self.change_row(|chosen, offer| chosen.choose(offer, row));
        window.focus(&self.quality);
        cx.notify();
    }

    fn toggle_table(&mut self, cx: &mut Context<Self>) {
        let default = self.default;
        self.change_row(|chosen, offer| chosen.toggle_table(offer, default));
        if self.chosen.table_open() {
            // In a small window the table opens below the edge of the body.
            let rows = TABLE_ROW_H * self.offer.formats().len() as f32;
            let table = TABLE_BUTTON_ROW_H + TABLE_HEADER_H + rows;
            self.reveal_row(&self.table_button_at, 0, table, cx);
            // It may be far down in the table.
            self.to_reveal |= matches!(self.chosen.row(), Some(Row::Format(_)));
        }
        cx.notify();
    }

    fn tick(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.cursor = row;
        self.change(|chosen, offer| match row.checked_sub(1) {
            None => chosen.tick_all(offer),
            Some(video) => chosen.tick(offer, video),
        });
        window.focus(&self.list);
        cx.notify();
    }

    // ---- keyboard ---------------------------------------------------------------

    fn home(&self) -> &FocusHandle {
        let places = [&self.quality, &self.list, &self.cancel];
        home(&self.chosen, &self.offer, places)
    }

    fn has_quality(&self) -> bool {
        self.chosen.has_rows(&self.offer)
    }

    fn has_videos(&self) -> bool {
        self.chosen.has_videos(&self.offer)
    }

    fn why_not(&self, video: usize) -> Option<&Reason> {
        self.chosen.why_not(&self.offer, video)
    }

    fn give_back(&mut self, window: &mut Window, cx: &mut App) {
        // The controls are inside the panel, but it may not have been drawn
        // yet.
        if self.panel.contains_focused(window, cx) || self.home().is_focused(window) {
            self.back.give_back(window);
        }
    }

    /// Return and Escape belong to the sheet, wherever the focus is in it.
    /// Space presses the control that has the focus.
    fn on_key_first(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The menu of a select is over the sheet and answers first.
        if event.keystroke.modifiers.modified() || in_menu(window) {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                // Held down since before the sheet opened, it is no answer.
                if !event.is_held && self.is_seen() {
                    self.act(cx);
                }
            }
            "escape" => {
                cx.stop_propagation();
                if !event.is_held && self.is_seen() {
                    self.cancel(window, cx);
                }
            }
            _ => {}
        }
    }

    /// Tab goes round inside, the arrows move the choice, and no other key
    /// gets out.
    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(back) = tab_direction(&event.keystroke) {
            cycle_focus(&self.panel, back, window, cx);
            self.reveal_focused(window, cx);
            cx.notify();
            return;
        }
        if event.keystroke.modifiers.modified() {
            return;
        }
        // Where nothing can be ticked, another quality is what is left to do.
        let in_list = self.list.is_focused(window) && self.has_videos();
        match event.keystroke.key.as_str() {
            "up" if in_list => self.move_cursor(Move::Up, cx),
            "down" if in_list => self.move_cursor(Move::Down, cx),
            "home" if in_list => self.move_cursor(Move::First, cx),
            "end" if in_list => self.move_cursor(Move::Last, cx),
            "up" => self.step(false, window, cx),
            "down" => self.step(true, window, cx),
            "space" if in_list && !event.is_held => self.tick(self.cursor, window, cx),
            // With nothing chosen yet, the first there is.
            "space" if self.chosen.row().is_none() => self.step(true, window, cx),
            _ => {}
        }
    }

    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_quality() {
            // Of files the list is all there is to choose from.
            if self.offer.is_of_files() && self.has_videos() {
                window.focus(&self.list);
                self.reveal_row(&self.list_at, self.cursor, TABLE_ROW_H, cx);
                cx.notify();
            }
            return;
        }
        self.change_row(|chosen, offer| chosen.step(offer, forward));
        window.focus(&self.quality);
        self.reveal_chosen(cx);
        cx.notify();
    }

    fn move_cursor(&mut self, to: Move, cx: &mut Context<Self>) {
        let videos = self.offer.videos();
        let can = |row: &usize| *row == 0 || self.why_not(*row - 1).is_none();
        let next = match to {
            Move::Up => (0..self.cursor).rev().find(can),
            Move::Down => (self.cursor + 1..=videos.len()).find(can),
            Move::First => Some(0),
            Move::Last => (0..=videos.len()).rev().find(can),
        };
        if let Some(next) = next {
            self.cursor = next;
            self.reveal_row(&self.list_at, next, TABLE_ROW_H, cx);
            cx.notify();
        }
    }

    /// Runs after a layout, which says where the choice is.
    fn reveal_if_due(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.to_reveal) {
            self.reveal_chosen(cx);
            cx.notify();
        }
    }

    fn reveal_chosen(&self, cx: &mut Context<Self>) {
        match self.chosen.row() {
            // The first row brings the label over it and a message back.
            Some(Row::Preset(0)) => self.reveal(px(0.), px(0.), cx),
            Some(Row::Preset(ix)) => self.reveal_row(&self.presets_at, ix, PRESET_ROW_H, cx),
            Some(Row::Format(ix)) => self.reveal_row(&self.formats_at, ix, TABLE_ROW_H, cx),
            None => {}
        }
    }

    /// Brings what Tab has reached into sight, when it is in the body.
    fn reveal_focused(&self, window: &Window, cx: &mut Context<Self>) {
        let holds = |select: &Option<Entity<Select>>| {
            let focus = select.as_ref().map(|select| select.focus_handle(cx));
            focus.is_some_and(|focus| focus.contains_focused(window, cx))
        };
        if self.quality.is_focused(window) {
            self.reveal_chosen(cx);
        } else if self.table.is_focused(window) {
            self.reveal_row(&self.table_button_at, 0, TABLE_BUTTON_ROW_H, cx);
        } else if holds(&self.sound) {
            self.reveal_row(&self.sound_at, 0, PRESET_ROW_H, cx);
        } else if holds(&self.subtitles) {
            self.reveal_row(&self.subtitles_at, 0, PRESET_ROW_H, cx);
        } else if self.list.is_focused(window) {
            self.reveal_row(&self.list_at, self.cursor, TABLE_ROW_H, cx);
        }
    }

    fn reveal_row(&self, group: &Place, ix: usize, height: f32, cx: &mut Context<Self>) {
        let top = group.get() + px(height) * ix as f32 - self.scroll.bounds().top();
        self.reveal(top, top + px(height), cx);
    }

    /// Scrolls the body as little as brings this part of it into sight, or
    /// the beginning of it when it is too long.
    fn reveal(&self, top: Pixels, bottom: Pixels, cx: &mut Context<Self>) {
        let (offset, view) = (self.scroll.offset(), self.scroll.bounds().size.height);
        let margin = px(SP_8);
        let y = if top + offset.y < margin {
            (margin - top).min(px(0.))
        } else if bottom + offset.y > view - margin {
            (view - margin - bottom).max(margin - top)
        } else {
            return;
        };
        if y == offset.y {
            return;
        }
        self.scroll.set_offset(point(offset.x, y));
        self.scrollbar.update(cx, Scrollbar::show);
    }

    #[cfg(test)]
    pub(super) fn scrolled(&self, _: &App) -> Pixels {
        self.scroll.offset().y
    }

    #[cfg(test)]
    pub(super) fn all_box(&self) -> Check {
        self.chosen.all(&self.offer)
    }

    // ---- drawing ----------------------------------------------------------------

    fn header(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        // A list has none, whatever its page shows.
        let file = self.offer.picture.clone();
        let file = file.filter(|_| !self.offer.is_for_several());
        self.pictures.update(cx, |pictures, cx| {
            pictures.want(file.clone(), window, cx);
        });
        // While it loads, and when it can't be read, it takes no room.
        let image = file.and_then(|file| self.pictures.read(cx).get(&file).cloned());
        let picture = image.map(|image| picture(&image, THUMB));
        let under = words::under_heading(&self.offer);
        div()
            .debug_selector(|| "header".into())
            .flex()
            .flex_none()
            .items_start()
            .gap(px(SP_12))
            .p(px(SP_16))
            .border_b(px(BORDER))
            .border_color(t.border_hairline)
            .children(picture)
            .child(
                div()
                    .debug_selector(|| "heading".into())
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        cut_text("title", words::heading(&self.offer), TITLE_LINES)
                            .text(TEXT_MD_STRONG)
                            .features(features_name())
                            .text_color(t.text_primary),
                    )
                    .when(!under.is_empty(), |text| {
                        text.child(
                            cut_text("facts", under, 1)
                                .text(TEXT_SM)
                                .text_color(t.text_secondary),
                        )
                    }),
            )
    }

    /// What the page has besides. It stays where it is while the rest scrolls.
    fn left_out(&self, t: &Theme) -> Option<Div> {
        let what = format!("{}.", self.offer.left_out.as_ref()?);
        let line = cut_text("left out", what.clone(), LEFT_OUT_LINES)
            .text(TEXT_SM)
            .features(features_name())
            .text_color(t.text_secondary)
            .debug_selector(|| format!("left out: {what}"));
        let line = div().debug_selector(|| "left out".into()).child(line);
        Some(line.flex_none().px(px(SP_16)).pt(px(SP_8)))
    }

    fn body(&self, t: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let scrollbar = self.scrollbar.clone();
        let content = div()
            .flex()
            .flex_col()
            .px(px(SP_16))
            .py(px(SP_8))
            .children(self.message(t))
            .when(!self.offer.is_of_files(), |body| {
                body.child(section("Quality", None, t).debug_selector(|| "quality".into()))
                    .child(self.presets(t, window, cx))
            })
            .map(|body| match &self.offer.contents {
                Contents::One { formats, .. } => body
                    .when(!formats.is_empty(), |body| {
                        body.child(self.table_button(formats.len(), window, cx))
                    })
                    .when(self.chosen.table_open(), |body| {
                        body.child(self.table(formats, t, window, cx))
                    })
                    .children(
                        self.sound.as_ref().map(|sound| {
                            language("Sound", sound, t).child(self.place(&self.sound_at))
                        }),
                    )
                    .children(self.subtitles.as_ref().map(|subtitles| {
                        language("Subtitles", subtitles, t).child(self.place(&self.subtitles_at))
                    }))
                    .when(self.subtitles.is_some(), |body| {
                        body.child(
                            div()
                                .pl(px(SP_8 + SHEET_LABEL_W))
                                .pr(px(SP_8))
                                .pb(px(SP_4))
                                .text(TEXT_SM)
                                .text_color(t.text_tertiary)
                                .child(SUBTITLES_HELP),
                        )
                    }),
                Contents::Several(_) => body
                    .child(
                        section(self.kind_of_list(), Some(self.selected().into()), t)
                            .debug_selector(|| "list label".into()),
                    )
                    .child(self.videos(t, window, cx)),
            });
        // The scrollbar lies over the edge of what scrolls and stays.
        div()
            .debug_selector(|| "body".into())
            .relative()
            .flex()
            .flex_col()
            .min_h_0()
            .child(
                div()
                    .id("body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_scroll_wheel(move |_, _, cx| scrollbar.update(cx, Scrollbar::show))
                    .child(content),
            )
            .child(self.scrollbar.clone())
    }

    fn message(&self, t: &Theme) -> Option<Div> {
        let danger = matches!(self.message, Some(Message::NoSpace { .. }));
        let message = message(danger, self.message_text()?, t).mb(px(SP_8));
        Some(message.debug_selector(|| "message".into()))
    }

    /// What the message says now, if it still applies.
    pub(crate) fn message_text(&self) -> Option<String> {
        Some(match self.message.as_ref()? {
            Message::NeedsFfmpeg if self.offer.is_for_several() => {
                "None of these videos can be downloaded without ffmpeg, and it isn’t installed."
                    .to_owned()
            }
            Message::NeedsFfmpeg => {
                "Every format of this video needs ffmpeg, and it isn’t installed.".to_owned()
            }
            Message::Expired if self.offer.is_batch() => {
                "Some links have expired. Their pages have to be read again.".to_owned()
            }
            Message::Expired => "This link has expired. The page has to be read again.".to_owned(),
            // Another one has been chosen.
            Message::Refused(_) if !self.refused => return None,
            Message::Refused(text) => text.to_string(),
            Message::NoSpace { .. } if !self.lacks_space() => return None,
            Message::NoSpace { disk, free } => {
                // Without the whole size nobody can say how much is missing.
                let needed = self.chosen.size(&self.offer).bytes();
                let missing = needed
                    .and_then(|needed| needed.checked_sub(*free))
                    .filter(|missing| *missing > 0)
                    .map_or_else(|| "some space".to_owned(), format::size);
                format!(
                    "Not enough space on {disk} for this. Free up {missing} or pick a smaller \
                     format."
                )
            }
        })
    }

    fn presets(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let focus = self.quality.clone().tab_stop(self.has_quality());
        let ringed = shows_ring(&self.quality, window, cx);
        let rows: Vec<_> = self
            .offer
            .presets
            .iter()
            .enumerate()
            .map(|(ix, preset)| self.preset(ix, preset, ringed, t, cx))
            .collect();
        div()
            .relative()
            .track_focus(&focus)
            .child(self.place(&self.presets_at))
            .children(rows)
    }

    /// What a preset gives, as far as it is known.
    fn gives(&self, ix: usize, offered: &PresetOffer) -> String {
        if self.offer.is_several() {
            // Without all the sizes there is no total worth showing.
            return match self.chosen.total(&self.offer, ix) {
                Size::Unknown => String::new(),
                size => size.text(),
            };
        }
        if offered.facts.is_empty() && offered.size == Size::Unknown {
            // An unknown size is worth a word beside what is known.
            return String::new();
        }
        let facts = [offered.facts.to_string(), offered.size.text()];
        words::joined(facts.iter().filter(|fact| !fact.is_empty()))
    }

    fn preset(
        &self,
        ix: usize,
        offered: &PresetOffer,
        ringed: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let chosen = self.chosen.row() == Some(Row::Preset(ix));
        let available = offered.reason.is_none();
        row(
            ("preset", ix),
            PRESET_ROW_H,
            available,
            ringed && chosen,
            t,
            cx,
        )
        .debug_selector(|| format!("preset {ix}"))
        .gap(px(SP_8))
        .child(radio(chosen, available, t).debug_selector(|| format!("radio preset {ix}")))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .one_line()
                .text(if chosen { TEXT_MD_STRONG } else { TEXT_MD })
                .text_color(if available {
                    t.text_primary
                } else {
                    t.text_disabled
                })
                .child(offered.preset.name()),
        )
        .child(match &offered.reason {
            Some(reason) => parts::reason(reason, t),
            None => div()
                .flex_none()
                .text(TEXT_SM)
                .text_color(t.text_secondary)
                .whitespace_nowrap()
                .child(self.gives(ix, offered)),
        })
        .when(available, |row| {
            row.on_click(cx.listener(move |sheet, _, window, cx| {
                sheet.choose(Row::Preset(ix), window, cx);
            }))
        })
    }

    fn table_button(&self, formats: usize, window: &Window, cx: &mut Context<Self>) -> Div {
        let sheet = cx.weak_entity();
        let label = format!("All formats ({})", format::count(formats));
        let row = div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .h(px(TABLE_BUTTON_ROW_H))
            .child(self.place(&self.table_button_at));
        row.child(
            parts::disclosure(
                "all-formats",
                label.into(),
                self.chosen.table_open(),
                &self.table.clone().tab_stop(true),
                move |_, cx| {
                    let _ = sheet.update(cx, |sheet, cx| sheet.toggle_table(cx));
                },
                window,
                cx,
            )
            .debug_selector(|| "all formats".into()),
        )
    }

    fn table(
        &self,
        formats: &[FormatOffer],
        t: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let ringed = shows_ring(&self.quality, window, cx);
        let rows: Vec<_> = formats
            .iter()
            .enumerate()
            .map(|(ix, format)| self.format(ix, format, ringed, t, cx))
            .collect();
        let head = columns(div())
            .h(px(TABLE_HEADER_H))
            .px(px(SP_8))
            .text(TEXT_SM)
            .text_color(t.text_tertiary)
            .child(div().flex_none().w(px(CHECKBOX)))
            .child(cell(FMT_COL_QUALITY).child("Quality"))
            .child(cell(FMT_COL_CONTAINS).child("Contains"))
            .child(div().flex_1().min_w_0().child("Format"))
            .child(cell(FMT_COL_BITRATE).justify_end().child("Bitrate"))
            .child(cell(FMT_COL_SIZE).justify_end().child("Size"));
        div().child(head).child(
            div()
                .relative()
                .child(self.place(&self.formats_at))
                .children(rows),
        )
    }

    fn format(
        &self,
        ix: usize,
        format: &FormatOffer,
        ringed: bool,
        t: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let chosen = self.chosen.row() == Some(Row::Format(ix));
        let available = format.reason.is_none();
        let (first, rest) = if available {
            (t.text_primary, t.text_secondary)
        } else {
            (t.text_disabled, t.text_disabled)
        };
        let bitrate = format.bitrate_kbps.map(words::bitrate);
        let row = row(
            ("format", ix),
            TABLE_ROW_H,
            available,
            ringed && chosen,
            t,
            cx,
        );
        columns(row)
            .debug_selector(|| format!("format {ix}"))
            .text(TEXT_SM)
            .text_color(rest)
            .child(radio(chosen, available, t).debug_selector(|| format!("radio format {ix}")))
            .child(
                cell(FMT_COL_QUALITY)
                    .text_color(first)
                    .when(chosen, |cell| cell.text(TEXT_SM_STRONG))
                    .child(format.quality.clone().unwrap_or_else(|| NO_VALUE.into())),
            )
            .child(cell(FMT_COL_CONTAINS).child(words::contains(format.kind)))
            .child(match format.names.clone() {
                None => cut_text("format", format.format.clone(), 1)
                    .flex_1()
                    .into_any_element(),
                // The tooltip has all of a name that is too long.
                Some(names) => {
                    let name = format.format.clone();
                    let line = fitted_line("format", name.clone(), name.clone(), move |fits| {
                        names.short(&name, fits)
                    });
                    div()
                        .flex_1()
                        .min_w_0()
                        .features(features_name())
                        .child(line)
                        .into_any_element()
                }
            })
            .map(|row| match &format.reason {
                Some(reason) => row.child(
                    cell(FMT_COL_BITRATE + SP_12 + FMT_COL_SIZE)
                        .justify_end()
                        .child(parts::reason(reason, t)),
                ),
                None => row
                    .child(
                        cell(FMT_COL_BITRATE)
                            .justify_end()
                            .child(bitrate.unwrap_or_else(|| NO_VALUE.to_owned())),
                    )
                    .child(cell(FMT_COL_SIZE).justify_end().child(format.size.text())),
            })
            .when(available, |row| {
                row.on_click(cx.listener(move |sheet, _, window, cx| {
                    sheet.choose(Row::Format(ix), window, cx);
                }))
            })
    }

    /// What stands over the list.
    pub(crate) fn kind_of_list(&self) -> &'static str {
        if self.offer.is_of_files() {
            "Files"
        } else {
            "Videos"
        }
    }

    /// "12 of 40 selected".
    pub(crate) fn selected(&self) -> String {
        format!(
            "{} of {} selected",
            format::count(self.chosen.ticked(&self.offer)),
            format::count(self.offer.videos().len()),
        )
    }

    /// The box for all of them, then the videos. Only those in sight are
    /// drawn: a playlist can have thousands.
    fn videos(&self, t: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        let available = self.has_videos();
        let ringed = self.cursor == 0 && shows_ring(&self.list, window, cx);
        let all = row("all", TABLE_ROW_H, available, ringed, t, cx)
            .debug_selector(|| "all".into())
            .gap(px(SP_12))
            .child(
                check_box(self.chosen.all(&self.offer), available, t)
                    .debug_selector(|| "check all".into()),
            )
            .child(
                div()
                    .text(TEXT_MD)
                    .text_color(if available {
                        t.text_primary
                    } else {
                        t.text_disabled
                    })
                    .child("All"),
            )
            .when(available, |row| {
                row.on_click(cx.listener(|sheet, _, window, cx| sheet.tick(0, window, cx)))
            });
        let draw = cx.processor(|sheet, range: std::ops::Range<usize>, window, cx| {
            let t = Theme::of(cx);
            let ringed = shows_ring(&sheet.list, window, cx);
            range
                .map(|ix| sheet.video(ix, ringed, &t, cx).into_any_element())
                .collect::<Vec<AnyElement>>()
        });
        div()
            .relative()
            .track_focus(&self.list.clone().tab_stop(available))
            .child(self.place(&self.list_at))
            .child(all)
            .child(rows(self.offer.videos().len(), TABLE_ROW_H, draw))
    }

    fn video(&self, ix: usize, ringed: bool, t: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let video = &self.offer.videos()[ix];
        let why_not = self.why_not(ix);
        let available = why_not.is_none();
        let ink = |ink| if available { ink } else { t.text_disabled };
        let ticked = Check::from(self.chosen.is_ticked(&self.offer, ix));
        // Who can't have the video is told why, and has no use for more.
        let beside = video.left_out.clone().filter(|_| available);
        // The box for all is row 0.
        let place = ix + 1;
        row(
            ("video", ix),
            TABLE_ROW_H,
            available,
            ringed && self.cursor == place,
            t,
            cx,
        )
        .debug_selector(|| format!("video {ix}"))
        .gap(px(SP_12))
        .text(TEXT_SM)
        .child(check_box(ticked, available, t).debug_selector(|| format!("check {ix}")))
        .child(
            cell(LIST_COL_NUMBER)
                .justify_end()
                .text_color(ink(t.text_tertiary))
                .child(place.to_string()),
        )
        .child(
            match &video.link {
                None => cut_text("title", video.title.clone(), 1),
                Some(link) => link_title(&video.title, link.clone()),
            }
            .flex_1()
            .debug_selector(|| format!("title {ix}"))
            .text(TEXT_MD)
            .features(features_name())
            .text_color(ink(t.text_primary)),
        )
        // As wide as the title, whose words would else leave it no room.
        .children(beside.map(|what| {
            cut_text("left out", what, 1)
                .flex_1()
                .debug_selector(|| format!("left out {ix}"))
                .features(features_name())
                .text_color(t.text_secondary)
        }))
        .child(match why_not {
            Some(reason) => parts::reason(reason, t),
            None => cell(LIST_COL_DURATION)
                .justify_end()
                .debug_selector(|| format!("length {ix}"))
                .text_color(t.text_secondary)
                .children(video.duration.map(words::media_length)),
        })
        .when(available, |line| {
            line.on_click(cx.listener(move |sheet, _, window, cx| sheet.tick(place, window, cx)))
        })
    }

    fn footer(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let remember = (!self.offer.is_of_files()).then(|| {
            let label = "Use this quality from now on";
            let remember = Checkbox::new("remember", label, self.remembers())
                .disabled(!self.may_remember())
                .on_change(cx.listener(|sheet, on: &bool, _, cx| {
                    sheet.remember = *on;
                    cx.notify();
                }));
            div().flex().h(px(CONTROL_SM)).child(
                div()
                    .debug_selector(|| "remember box".into())
                    .child(remember),
            )
        });
        let cancel = Button::new("cancel", "Cancel")
            .size(ButtonSize::Large)
            .min_width(BUTTON_MIN_W)
            .focus_handle(&self.cancel)
            .on_press(cx.listener(|sheet, click, window, cx| {
                if sheet.is_meant(click) {
                    sheet.cancel(window, cx);
                }
            }));
        let settings = (self.message == Some(Message::NeedsFfmpeg)).then(|| {
            Button::new("settings", "Settings…")
                .size(ButtonSize::Large)
                .on_press(cx.listener(|_, _, _, cx| cx.emit(SheetEvent::OpenSettings)))
        });
        div()
            .debug_selector(|| "footer".into())
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(SP_8))
            .px(px(SP_16))
            .py(px(SP_12))
            .border_t(px(BORDER))
            .border_color(t.border_hairline)
            .children(remember)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(SP_16))
                    .h(px(CONTROL_LG))
                    .child(self.save_to(t, cx))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(SP_8))
                            .child(cancel)
                            .children(settings)
                            .child(self.primary(cx)),
                    ),
            )
    }

    fn save_to(&self, t: &Theme, cx: &mut Context<Self>) -> Div {
        let said = |text: &'static str| {
            div()
                .debug_selector(move || text.into())
                .flex_none()
                .text(TEXT_SM)
                .text_color(t.text_tertiary)
                .child(text)
        };
        let goes_to = self.goes_to();
        let is_sorted = matches!(goes_to, Some(GoesTo::Sorted(_)));
        let folder = goes_to.map(|goes_to| match goes_to {
            GoesTo::Folder(folder) | GoesTo::Sorted(folder) => {
                path_line("folder", &folder).into_any_element()
            }
            _ => div()
                .debug_selector(|| SEVERAL_FOLDERS.into())
                .one_line()
                .child(SEVERAL_FOLDERS)
                .into_any_element(),
        });
        div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(SP_8))
            .child(said("Save to"))
            .children(folder.map(|folder| {
                div()
                    .debug_selector(|| "save to".into())
                    .min_w_0()
                    .text(TEXT_MD)
                    .text_color(t.text_secondary)
                    .features(features_data())
                    .child(folder)
            }))
            .children(is_sorted.then(|| said(BY_CATEGORY)))
            .child(
                Button::new("change-folder", "Change…")
                    .kind(ButtonKind::Quiet)
                    .size(ButtonSize::Small)
                    .on_press(cx.listener(|_, _, _, cx| cx.emit(SheetEvent::ChangeFolder))),
            )
    }

    pub(crate) fn primary_label(&self) -> String {
        match self.chosen.ticked(&self.offer) {
            _ if self.message == Some(Message::Expired) => "Read again".to_owned(),
            0 => "Download".to_owned(),
            ticked => format!("Download {}", format::count(ticked)),
        }
    }

    fn primary(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let expired = self.message == Some(Message::Expired);
        let button = Button::new("primary", self.primary_label())
            .kind(ButtonKind::Primary)
            .size(ButtonSize::Large)
            .min_width(BUTTON_PRIMARY_MIN_W)
            .disabled(!expired && self.ready().is_none())
            // While it fades out it looks as it was pressed.
            .busy(self.busy && !self.closing)
            .on_press(cx.listener(|sheet, click, _, cx| {
                if sheet.is_meant(click) {
                    sheet.act(cx);
                }
            }));
        div().debug_selector(|| "primary".into()).child(button)
    }

    /// An unseen child that notes where the group it stands in begins.
    fn place(&self, group: &Place) -> impl IntoElement + use<> {
        let (group, scroll) = (group.clone(), self.scroll.clone());
        canvas(
            move |bounds, _, _| group.set(bounds.top() - scroll.offset().y),
            |_, (), _, _| (),
        )
        .absolute()
        .inset_0()
    }
}

/// Beside the download folder, when the downloads go to several in there.
const BY_CATEGORY: &str = "sorted by category";
/// In place of a folder, when they have none in common.
const SEVERAL_FOLDERS: &str = "Several folders";

const SUBTITLES_HELP: &str =
    "Saved inside the video when the format allows it, otherwise as a file beside it.";

/// Lays the cells of a table row side by side.
fn columns<E: Styled>(row: E) -> E {
    row.flex().flex_none().items_center().gap(px(SP_12))
}

/// The title of a video of which only the link is known. Both ends of it can
/// tell it from the next one, so it loses its middle where it is too long, and
/// the whole link is in the tooltip.
fn link_title(title: &SharedString, link: SharedString) -> Stateful<Div> {
    let chars: Vec<char> = title.chars().collect();
    let line = fitted_line("link", link, title.clone(), move |fits| {
        names::cut("", &chars, fits)
    });
    div().id("title").min_w_0().child(line)
}

/// A cell of a fixed width. What it holds is never cut.
fn cell(width: f32) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .w(px(width))
        .whitespace_nowrap()
}

/// A row with a language to choose.
fn language(name: &'static str, select: &Entity<Select>, t: &Theme) -> Div {
    div()
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(px(PRESET_ROW_H))
        .px(px(SP_8))
        .child(
            div()
                .flex_none()
                .w(px(SHEET_LABEL_W))
                .text(TEXT_MD)
                .text_color(t.text_secondary)
                .child(name),
        )
        .child(select.clone())
}

impl Render for FormatSheet {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let tallest = window.viewport_size().height - px(SHEET_WINDOW_MARGIN);
        let panel = panel(R_LG, &t)
            .debug_selector(|| "sheet".into())
            .track_focus(&self.panel)
            .key_context(DIALOG)
            .capture_key_down(cx.listener(Self::on_key_first))
            .on_key_down(cx.listener(Self::on_key))
            .relative()
            .flex()
            .flex_col()
            .w(px(SHEET_W))
            .max_h(tallest)
            .child(self.header(&t, window, cx))
            .children(self.left_out(&t))
            .child(self.body(&t, window, cx))
            .child(self.footer(&t, cx))
            .child(
                canvas(|_, _, _| (), {
                    let sheet = cx.weak_entity();
                    move |_, (), _, cx| {
                        cx.defer(move |cx| {
                            let _ = sheet.update(cx, Self::reveal_if_due);
                        });
                    }
                })
                .absolute(),
            )
            // While it is open, nothing behind it gets the keys. A control
            // that had the focus may be gone.
            .child(focus_keeper_in(&self.panel, self.home(), {
                let sheet = cx.weak_entity();
                move |cx| sheet.upgrade().is_some_and(|s| !s.read(cx).closing)
            }));

        // The scrim takes every press, and a press on it does nothing.
        let scrim = div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_start()
            .justify_center()
            .pt(px(SHEET_TOP))
            .bg(t.scrim);
        if ReduceMotion::is_on(cx) {
            return scrim.child(panel).into_any_element();
        }
        if self.closing {
            let fade = Animation::new(Duration::from_millis(MS_PANEL_OUT)).with_easing(quadratic);
            return scrim
                .child(panel)
                .with_animation("out", fade, |all, gone| all.opacity(1. - gone))
                .into_any_element();
        }
        let rise = Animation::new(Duration::from_millis(MS_PANEL_IN)).with_easing(ease_out_quint());
        scrim
            .child(panel.with_animation("rise", rise.clone(), |panel, shown| {
                panel.top(px(PANEL_RISE * (1. - shown)))
            }))
            .with_animation("in", rise, |all, shown| all.opacity(shown))
            .into_any_element()
    }
}
