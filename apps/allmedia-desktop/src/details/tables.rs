//! The tabs that are tables: Files, Peers and Trackers. They have the look
//! of a compact row, and only the rows in view are drawn.

use std::ops::Range;

use gpui::{
    AnyElement, Context, Div, FontFeatures, IntoElement, KeyDownEvent, SharedString, Stateful,
    Window, div, prelude::*, px, uniform_list,
};

use super::{
    DetailsEvent, DetailsPane, Download, File, Peer, Torrent, Tracker, TrackerStatus,
    parts::nothing,
    words::{self, NO_VALUE},
};
use crate::{
    format,
    theme::{
        BORDER, CHECKBOX, COMPACT_BAR_W, COMPACT_PERCENT_W, FILE_COL_SIZE, FeaturesExt,
        PEER_COL_CLIENT, PEER_COL_PROGRESS, PEER_COL_SPEED, R_SM, Ring, SP_6, SP_8, SP_12, SP_16,
        TABLE_HEADER_H, TABLE_ROW_H, TEXT_MD, TEXT_SM, TRACKER_COL_NEXT, TRACKER_COL_PEERS,
        TRACKER_COL_STATUS, TextExt, Theme, features_columns, features_data, features_name,
        focus_ring,
    },
    ui::{BarFill, TooltipExt, cut_text, mark, segment_bar, shows_ring},
};

/// Draws the row at this place, if the download has one there.
type DrawRow = fn(
    &DetailsPane,
    usize,
    &Download,
    &Theme,
    &Window,
    &Context<DetailsPane>,
) -> Option<AnyElement>;

/// A row and its checkbox: the pointer on the one changes the other.
const FILE_ROW: &str = "file-row";

impl DetailsPane {
    // ---- files ------------------------------------------------------------------

    pub(super) fn render_files(&self, files: &[File], t: &Theme, cx: &Context<Self>) -> AnyElement {
        if files.is_empty() {
            // Which ones is being asked for.
            return div().into_any_element();
        }
        let header = header(t)
            .child(div().flex_1().pl(px(CHECKBOX + SP_8)).child("Name"))
            .child(right(FILE_COL_SIZE).child("Size"))
            .child(cell(COMPACT_BAR_W + SP_8 + COMPACT_PERCENT_W).child("Progress"));
        let table = self.table(header, files.len(), Self::file_row, cx);
        // One stop of Tab for the whole table: a torrent may have thousands
        // of files.
        div()
            .size_full()
            .track_focus(&self.files_focus)
            .on_key_down(cx.listener(Self::file_key))
            .child(table)
            .into_any_element()
    }

    fn file_row(
        &self,
        ix: usize,
        download: &Download,
        t: &Theme,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let file = download.files.get(ix)?;
        let has_ring = ix == self.file_row && shows_ring(&self.files_focus, window, cx);
        let ink = if file.ticked {
            t.text_primary
        } else {
            t.text_secondary
        };
        let fraction = if file.size == 0 {
            1.
        } else {
            (file.done as f64 / file.size as f64) as f32
        };
        let fill = BarFill::Range {
            fraction,
            live: download.state.is_live() || download.state.is_complete(),
            head: false,
        };
        let row = row(ix, t)
            .group(FILE_ROW)
            .debug_selector(move || format!("file {ix}"))
            .on_click(cx.listener(move |pane, _, _, cx| {
                pane.file_row = ix;
                pane.tick(cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(SP_8))
                    .child(tick_box(file.ticked, self.last_ticked == Some(ix), t))
                    .child(
                        cut_text("name", file.name.clone(), 1)
                            .flex_1()
                            .text(TEXT_MD)
                            .features(features_name())
                            .text_color(ink),
                    ),
            )
            .child(right(FILE_COL_SIZE).child(format::size(file.size)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(SP_8))
                    .child(
                        div()
                            .flex_none()
                            .w(px(COMPACT_BAR_W))
                            .child(segment_bar("bar", fill, t)),
                    )
                    .child(right(COMPACT_PERCENT_W).child(words::percent(file.done, file.size))),
            )
            .when(has_ring, |row| {
                let ring = focus_ring(Ring::Inside, 0., cx);
                row.child(ring.debug_selector(|| "ring file".into()))
            });
        Some(row.into_any_element())
    }

    fn files(&self) -> &[File] {
        self.details.download().map_or(&[], |it| &it.files)
    }

    /// Asks for the other state of the file the keyboard or the pointer is on.
    fn tick(&mut self, cx: &mut Context<Self>) {
        if let Some(file) = self.files().get(self.file_row) {
            let on = !file.ticked;
            cx.emit(DetailsEvent::TickFile {
                file: self.file_row,
                on,
            });
            cx.notify();
        }
    }

    fn file_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if stroke.modifiers.modified() {
            return;
        }
        let last = self.files().len().saturating_sub(1);
        match stroke.key.as_str() {
            "up" => self.file_row = self.file_row.saturating_sub(1),
            "down" => self.file_row = (self.file_row + 1).min(last),
            "home" => self.file_row = 0,
            "end" => self.file_row = last,
            // Held down it would only flicker.
            "space" if event.is_held => {}
            "space" => self.tick(cx),
            _ => return,
        }
        self.reveal_file();
        cx.stop_propagation();
        cx.notify();
    }

    /// Scrolls no further than it takes to see the row with the ring.
    pub(super) fn reveal_file(&self) {
        let list = self.list.0.borrow().base_handle.clone();
        let mut offset = list.offset();
        let height = list.bounds().size.height;
        let top = px(self.file_row as f32 * TABLE_ROW_H);
        let bottom = top + px(TABLE_ROW_H);
        // The offset is how far the rows are moved up, as a negative number.
        if height <= px(0.) || top < -offset.y {
            offset.y = -top;
        } else if bottom > height - offset.y {
            offset.y = height - bottom;
        }
        list.set_offset(offset);
    }

    // ---- peers ------------------------------------------------------------------

    pub(super) fn render_peers(&self, peers: &[Peer], t: &Theme, cx: &Context<Self>) -> AnyElement {
        if peers.is_empty() {
            return nothing(words::NO_PEERS, t).into_any_element();
        }
        // Where it is narrow, the address needs the room of the client.
        let header = header(t)
            .child(div().flex_1().child("Address"))
            .when(!self.is_narrow(), |header| {
                header.child(cell(PEER_COL_CLIENT).child("Client"))
            })
            .child(right(PEER_COL_PROGRESS).child("Has"))
            .child(right(PEER_COL_SPEED).child("Down"))
            .child(right(PEER_COL_SPEED).child("Up"));
        self.table(header, peers.len(), Self::peer_row, cx)
            .into_any_element()
    }

    fn peer_row(
        &self,
        ix: usize,
        download: &Download,
        t: &Theme,
        _: &Window,
        _: &Context<Self>,
    ) -> Option<AnyElement> {
        let peer = download.torrent.as_ref()?.peers.get(ix)?;
        let client = peer.client.clone().unwrap_or_else(|| NO_VALUE.into());
        let row = row(ix, t)
            .child(address(peer.address.clone(), features_columns(), t))
            .when(!self.is_narrow(), |row| {
                row.child(cell(PEER_COL_CLIENT).child(cut_text("client", client, 1)))
            })
            .child(right(PEER_COL_PROGRESS).child(words::share(peer.progress)))
            .child(right(PEER_COL_SPEED).child(format::speed(peer.down)))
            .child(right(PEER_COL_SPEED).child(format::speed(peer.up)));
        Some(row.into_any_element())
    }

    // ---- trackers ---------------------------------------------------------------

    pub(super) fn render_trackers(
        &self,
        torrent: &Torrent,
        t: &Theme,
        cx: &Context<Self>,
    ) -> AnyElement {
        if torrent.trackers.is_empty() && !torrent.is_private {
            let words = match torrent.dht {
                Some(_) => words::NO_TRACKERS,
                None => words::NO_TRACKERS_AND_NO_DHT,
            };
            return nothing(words, t).into_any_element();
        }
        let header = header(t)
            .child(div().flex_1().child("Address"))
            .child(cell(TRACKER_COL_STATUS).child("Status"))
            .child(right(TRACKER_COL_PEERS).child("Peers"))
            .child(right(TRACKER_COL_NEXT).child("Next check"));
        let others = [
            torrent.dht.is_some(),
            torrent.exchange.is_some(),
            torrent.is_private,
        ];
        let others = others.into_iter().filter(|is_there| *is_there).count();
        self.table(
            header,
            torrent.trackers.len() + others,
            Self::tracker_row,
            cx,
        )
        .into_any_element()
    }

    /// The trackers come first, then what finds peers without one.
    fn tracker_row(
        &self,
        ix: usize,
        download: &Download,
        t: &Theme,
        _: &Window,
        _: &Context<Self>,
    ) -> Option<AnyElement> {
        let torrent = download.torrent.as_ref()?;
        let Some(tracker) = torrent.trackers.get(ix) else {
            let named = |name: &'static str| {
                div()
                    .flex_1()
                    .text_color(t.text_primary)
                    .debug_selector(move || name.into())
                    .child(name)
            };
            let dht = torrent
                .dht
                .as_ref()
                .map(|dht| tracker_line(ix, named("DHT").into_any_element(), dht, t));
            let exchange = torrent.exchange.map(|peers| {
                row(ix, t)
                    .child(named("Peer exchange"))
                    .child(cell(TRACKER_COL_STATUS))
                    .child(right(TRACKER_COL_PEERS).child(format::count(peers)))
                    .child(right(TRACKER_COL_NEXT))
            });
            let private = torrent.is_private.then(|| {
                row(ix, t)
                    .debug_selector(|| "only trackers".into())
                    .child(words::ONLY_TRACKERS)
            });
            let mut others = [dht, exchange, private].into_iter().flatten();
            return others
                .nth(ix - torrent.trackers.len())
                .map(|row| row.into_any_element());
        };
        let name = address(tracker.address.clone(), features_data(), t);
        Some(tracker_line(ix, name.into_any_element(), tracker, t).into_any_element())
    }

    // ---- what they share --------------------------------------------------------

    /// The header, which stays, and the rows, which scroll.
    fn table(&self, header: Div, rows: usize, row: DrawRow, cx: &Context<Self>) -> Div {
        let list = uniform_list(
            "rows",
            rows,
            cx.processor(move |pane, range: Range<usize>, window, cx| {
                let t = Theme::of(cx);
                let Some(download) = pane.details.download() else {
                    return Vec::new();
                };
                range
                    .filter_map(|ix| row(pane, ix, download, &t, window, cx))
                    .collect()
            }),
        );
        let bar = self.list_bar.clone();
        div().flex().flex_col().size_full().child(header).child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .on_scroll_wheel(move |_, _, cx| bar.update(cx, |bar, cx| bar.show(cx)))
                .child(list.track_scroll(self.list.clone()).size_full())
                .child(self.list_bar.clone()),
        )
    }
}

fn header(t: &Theme) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(SP_12))
        .h(px(TABLE_HEADER_H))
        .px(px(SP_16))
        .border_b(px(BORDER))
        .border_color(t.border_hairline)
        .text(TEXT_SM)
        .text_color(t.text_tertiary)
}

fn row(ix: usize, t: &Theme) -> Stateful<Div> {
    let hover = t.fill_hover;
    div()
        .id(ix)
        .relative()
        .flex()
        .w_full()
        .items_center()
        .gap(px(SP_12))
        .h(px(TABLE_ROW_H))
        .px(px(SP_16))
        .text(TEXT_SM)
        .text_color(t.text_secondary)
        .hover(move |row| row.bg(hover))
        // It starts at the margin, as in the list.
        .child(
            div()
                .absolute()
                .left(px(SP_16))
                .right_0()
                .bottom_0()
                .h(px(BORDER))
                .bg(t.border_hairline),
        )
}

/// What one that is asked for peers has answered. Why it is of no use is in
/// its tooltip.
fn tracker_line(ix: usize, name: AnyElement, tracker: &Tracker, t: &Theme) -> Stateful<Div> {
    let sign = match tracker.status {
        Some(TrackerStatus::NotAnswering) => Some(mark("mark-warning", t.state_warning)),
        Some(TrackerStatus::Refused) => Some(mark("mark-failed", t.state_failed)),
        Some(TrackerStatus::Working) | None => None,
    };
    let status = tracker.status.map_or(NO_VALUE, words::tracker_status);
    let or_none = |value: Option<String>| value.unwrap_or_else(|| NO_VALUE.to_owned());
    let message = tracker.message.clone();
    row(ix, t)
        .child(name)
        .child(
            cell(TRACKER_COL_STATUS)
                .id("status")
                .flex()
                .items_center()
                .gap(px(SP_6))
                .children(sign)
                .child(status)
                .when_some(message, |cell, message| {
                    cell.tip_in(features_name(), message)
                }),
        )
        .child(right(TRACKER_COL_PEERS).child(or_none(tracker.peers.map(format::count))))
        .child(right(TRACKER_COL_NEXT).child(or_none(tracker.next_check.map(words::next_check))))
}

fn cell(width: f32) -> Div {
    div().flex_none().w(px(width)).whitespace_nowrap()
}

fn right(width: f32) -> Div {
    cell(width).flex().justify_end()
}

/// Peers stand one below the other, so the figures of one do under those of
/// the other. The name of a tracker is a link like any other.
fn address(address: SharedString, features: FontFeatures, t: &Theme) -> impl IntoElement + use<> {
    cut_text("address", address, 1)
        .flex_1()
        .features(features)
        .text_color(t.text_primary)
}

/// The box of a checkbox. The row is what is pressed, so it is only drawn. One
/// that has to stay ticked looks like one that is switched off.
fn tick_box(ticked: bool, has_to_stay: bool, t: &Theme) -> Div {
    let strong = t.border_strong;
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(CHECKBOX))
        .rounded(px(R_SM))
        .border(px(BORDER))
        .map(|square| match (ticked, has_to_stay) {
            (true, false) => square
                .bg(t.accent)
                .border_color(t.accent)
                .child(mark("mark-done", t.text_on_accent)),
            (true, true) => square
                .bg(t.bg_field)
                .border_color(t.border_hairline)
                .child(mark("mark-done", t.text_disabled)),
            (false, _) => square
                .bg(t.bg_field)
                .border_color(t.border_control)
                .group_hover(FILE_ROW, move |square| square.border_color(strong)),
        })
}
