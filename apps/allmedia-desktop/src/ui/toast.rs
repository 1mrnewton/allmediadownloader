//! Toasts (§5.14): a few words in the corner about an action that has
//! finished and that nothing else on screen shows.
//!
//! [`ToastQueue`] holds the rules: which toasts show, and how long. It is
//! told the time and never asks for it, so it can be tested. [`Toasts`] is the
//! view that draws the queue and wakes it.

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationExt, App, ClickEvent, Context, DispatchPhase, Div, HitboxBehavior, Hsla,
    IntoElement, MouseExitEvent, MouseMoveEvent, Render, SharedString, Subscription, Task,
    WeakEntity, Window, canvas, div, ease_out_quint, prelude::*, px, quadratic,
};

use super::{
    button::{Button, ButtonKind, IconButton},
    icon,
    surface::floating,
    tooltip::cut_text,
};
use crate::theme::{
    BORDER, FeaturesExt, MS_TOAST, MS_TOAST_ACTION, MS_TOAST_IN, MS_TOAST_OUT, PANEL_RISE, R_LG,
    ReduceMotion, SP_8, SP_12, SP_16, STATUS_BAR_H, TEXT_MD, TOAST_MAX_LINES, TOAST_W, TOASTS_MAX,
    TextExt, Theme, features_name,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToastKind {
    Done,
    Info,
    Warning,
    /// Stays until it is closed.
    Error,
}

impl ToastKind {
    fn icon(self) -> &'static str {
        match self {
            Self::Done => "check",
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "failed",
        }
    }

    fn ink(self, t: &Theme) -> Hsla {
        match self {
            Self::Done => t.state_done,
            Self::Info => t.text_secondary,
            Self::Warning => t.state_warning,
            Self::Error => t.state_failed,
        }
    }
}

type Action = Rc<dyn Fn(&mut Window, &mut App)>;

/// A message for the corner.
#[derive(Clone)]
pub(crate) struct Toast {
    kind: ToastKind,
    text: SharedString,
    action: Option<(SharedString, Action)>,
}

impl Toast {
    pub(crate) fn new(kind: ToastKind, text: impl Into<SharedString>) -> Self {
        Self {
            kind,
            text: text.into(),
            action: None,
        }
    }

    /// One thing to do about it: "Undo", "Show". It closes the toast.
    pub(crate) fn action(
        mut self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Rc::new(run)));
        self
    }

    /// How long it shows, or `None` when it stays until it is closed.
    fn life(&self) -> Option<Duration> {
        let millis = match (self.kind, &self.action) {
            (ToastKind::Error, _) => return None,
            (_, Some(_)) => MS_TOAST_ACTION,
            (_, None) => MS_TOAST,
        };
        Some(Duration::from_millis(millis))
    }
}

/// The time a toast has left. It runs from the start and stops while the
/// pointer is over the toast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ToastTimer {
    left: Duration,
    /// When it last started to run, or `None` while it is stopped.
    running: Option<Instant>,
}

impl ToastTimer {
    fn new(life: Duration, now: Instant) -> Self {
        Self {
            left: life,
            running: Some(now),
        }
    }

    fn left(&self, now: Instant) -> Duration {
        let run = self
            .running
            .map_or(Duration::ZERO, |since| now.saturating_duration_since(since));
        self.left.saturating_sub(run)
    }

    fn stop(&mut self, now: Instant) {
        self.left = self.left(now);
        self.running = None;
    }

    fn start(&mut self, now: Instant) {
        self.running.get_or_insert(now);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    /// On screen until its timer ends, or until it is closed.
    Shown(Option<ToastTimer>),
    /// Fading out since then.
    Leaving(Instant),
}

struct Entry {
    id: u64,
    toast: Toast,
    stage: Stage,
}

/// The toasts on screen, the oldest first.
struct ToastQueue {
    entries: Vec<Entry>,
    next_id: u64,
    /// How long a toast fades out: no time at all when motion is reduced.
    fade: Duration,
}

impl Default for ToastQueue {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next_id: 0,
            fade: FADE,
        }
    }
}

impl ToastQueue {
    /// Adds a toast. One too many takes the oldest away: first one that is
    /// fading out already, so that no toast goes unread for one that has been
    /// closed. "Undo" closes its toast and shows the next in the same moment.
    ///
    /// The same words never stand there twice: the new toast takes the place
    /// of the old one.
    fn push(&mut self, toast: Toast, now: Instant) -> u64 {
        self.entries.retain(|entry| entry.toast.text != toast.text);
        let id = self.next_id;
        self.next_id += 1;
        let timer = toast.life().map(|life| ToastTimer::new(life, now));
        self.entries.push(Entry {
            id,
            toast,
            stage: Stage::Shown(timer),
        });
        while self.entries.len() > TOASTS_MAX {
            let leaving = |entry: &Entry| matches!(entry.stage, Stage::Leaving(_));
            let goes = self.entries.iter().position(leaving).unwrap_or(0);
            self.entries.remove(goes);
        }
        id
    }

    /// The pointer is over a toast, or is not. Says whether that is news.
    fn pointer(&mut self, id: u64, over: bool, now: Instant) -> bool {
        match self.stage(id) {
            Some(Stage::Shown(Some(timer))) if timer.running.is_some() == over => {
                if over {
                    timer.stop(now);
                } else {
                    timer.start(now);
                }
                true
            }
            _ => false,
        }
    }

    /// The pointer is over none of the toasts. Says whether that is news.
    fn pointer_gone(&mut self, now: Instant) -> bool {
        let mut news = false;
        for entry in &mut self.entries {
            if let Stage::Shown(Some(timer)) = &mut entry.stage {
                news |= timer.running.is_none();
                timer.start(now);
            }
        }
        news
    }

    /// Starts to take a toast away. Says whether it did: one that is leaving
    /// already, or has left, is not closed again.
    fn close(&mut self, id: u64, now: Instant) -> bool {
        let Some(stage @ Stage::Shown(_)) = self.stage(id) else {
            return false;
        };
        *stage = Stage::Leaving(now);
        true
    }

    fn stage(&mut self, id: u64) -> Option<&mut Stage> {
        self.entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .map(|entry| &mut entry.stage)
    }

    /// Lets the toasts whose time is up leave, and drops those that have left.
    fn tick(&mut self, now: Instant) {
        self.entries.retain_mut(|entry| {
            let due = matches!(entry.stage, Stage::Shown(Some(timer))
                if timer.running.is_some() && timer.left(now).is_zero());
            if due {
                entry.stage = Stage::Leaving(now);
            }
            !matches!(entry.stage, Stage::Leaving(since)
                if now.saturating_duration_since(since) >= self.fade)
        });
    }

    /// How long until `tick` has something to do.
    fn next_change(&self, now: Instant) -> Option<Duration> {
        self.entries
            .iter()
            .filter_map(|entry| match entry.stage {
                Stage::Shown(timer) => timer
                    .filter(|timer| timer.running.is_some())
                    .map(|timer| timer.left(now)),
                Stage::Leaving(since) => {
                    let gone = now.saturating_duration_since(since);
                    Some(self.fade.saturating_sub(gone))
                }
            })
            .min()
    }
}

const FADE: Duration = Duration::from_millis(MS_TOAST_OUT);

/// The stack of toasts in the bottom right corner of the element it is in. The
/// window draws it last: toasts can be read and closed while a dialog is open.
pub(crate) struct Toasts {
    queue: ToastQueue,
    /// Wakes the queue at its next change.
    wake: Option<Task<()>>,
    _active: Subscription,
}

impl Toasts {
    /// The toasts of a window.
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            queue: ToastQueue::default(),
            wake: None,
            _active: Self::watch(window, cx),
        }
    }

    /// A window that is not the active one may not hear where the pointer
    /// goes. A toast that was held then must not stay for good.
    fn watch(window: &mut Window, cx: &mut Context<Self>) -> Subscription {
        cx.observe_window_activation(window, |toasts, window, cx| {
            if !window.is_window_active() {
                toasts.let_go(cx);
            }
        })
    }

    /// The window goes, and the pointer with it.
    pub(crate) fn let_go(&mut self, cx: &mut Context<Self>) {
        if self.queue.pointer_gone(Instant::now()) {
            self.changed(cx);
        }
    }

    /// They are in this window from now on.
    pub(crate) fn enter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._active = Self::watch(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn texts(&self) -> Vec<SharedString> {
        let entries = self.queue.entries.iter();
        entries.map(|entry| entry.toast.text.clone()).collect()
    }

    pub(crate) fn show(&mut self, toast: Toast, cx: &mut Context<Self>) {
        self.queue.push(toast, Instant::now());
        self.changed(cx);
    }

    /// Says whether this is what closed it.
    fn close(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let closed = self.queue.close(id, Instant::now());
        if closed {
            self.changed(cx);
        }
        closed
    }

    fn pointer(&mut self, id: u64, over: bool, cx: &mut Context<Self>) {
        if self.queue.pointer(id, over, Instant::now()) {
            self.changed(cx);
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.queue.fade = if ReduceMotion::is_on(cx) {
            Duration::ZERO
        } else {
            FADE
        };
        self.queue.tick(now);
        self.wake = self.queue.next_change(now).map(|wait| {
            cx.spawn(async move |toasts, cx| {
                cx.background_executor().timer(wait).await;
                // The window may be gone by now.
                let _ = toasts.update(cx, Self::changed);
            })
        });
        cx.notify();
    }

    fn card(&self, entry: &Entry, t: &Theme, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = entry.id;
        let toast = &entry.toast;
        let action = toast.action.clone().map(|(label, run)| {
            Button::new("action", label)
                .kind(ButtonKind::Link)
                .on_press(cx.listener(move |toasts, _, window, cx| {
                    // The button is still there while the toast fades out: a
                    // double click must not undo twice.
                    if toasts.close(id, cx) {
                        let run = run.clone();
                        window.defer(cx, move |window, cx| run(window, cx));
                    }
                }))
        });
        let card = toast_card(toast.kind, toast.text.clone(), action, t, {
            cx.listener(move |toasts, _: &ClickEvent, _, cx| {
                toasts.close(id, cx);
            })
        })
        .child(watch_pointer(id, cx.weak_entity()));
        // The id keeps the parts of one toast apart from those of the next.
        let holder = div().id(("toast", id));
        if ReduceMotion::is_on(cx) {
            return holder.child(card);
        }
        match entry.stage {
            Stage::Shown(_) => holder.child(card.with_animation(
                "in",
                Animation::new(Duration::from_millis(MS_TOAST_IN)).with_easing(ease_out_quint()),
                |card, shown| card.opacity(shown).top(px(PANEL_RISE * (1. - shown))),
            )),
            Stage::Leaving(_) => holder.child(card.with_animation(
                "out",
                Animation::new(FADE).with_easing(quadratic),
                |card, gone| card.opacity(1. - gone),
            )),
        }
    }
}

/// An unseen child of a toast that tells `toasts` whether the pointer is over
/// it. gpui's `on_hover` is not used: it only listens to moves, and a toast
/// stands so close to the window's edge that the pointer often leaves both at
/// once.
///
/// On macOS gpui 0.2.2 asks for [`MouseExitEvent`] in pop-up windows alone. It
/// is not known whether a normal window hears of a pointer that goes straight
/// out of it. If not, the toast stays until the pointer is back in the window
/// or the window is no longer the active one: see [`Toasts::new`].
fn watch_pointer(id: u64, toasts: WeakEntity<Toasts>) -> impl IntoElement {
    canvas(
        |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            let gone = toasts.clone();
            window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    // Something that is dragged across does not hold it.
                    let over = hitbox.is_hovered(window) && !cx.has_active_drag();
                    let _ = toasts.update(cx, |toasts, cx| toasts.pointer(id, over, cx));
                }
            });
            window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    let _ = gone.update(cx, |toasts, cx| toasts.pointer(id, false, cx));
                }
            });
        },
    )
    .absolute()
    // To the outside of the toast's border.
    .inset(px(-BORDER))
}

impl Render for Toasts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let cards: Vec<_> = self
            .queue
            .entries
            .iter()
            .map(|entry| self.card(entry, &t, cx))
            .collect();
        div()
            .absolute()
            .right(px(SP_16))
            .bottom(px(STATUS_BAR_H + SP_16))
            .flex()
            .flex_col()
            .gap(px(SP_8))
            // The last stops of the window.
            .tab_group()
            .tab_index(isize::MAX)
            .tab_stop(false)
            .children(cards)
    }
}

/// One toast, without its place on screen and its time.
pub(crate) fn toast_card(
    kind: ToastKind,
    text: SharedString,
    action: Option<Button>,
    t: &Theme,
    close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    // The glyph and the buttons stand on the first line of the text.
    let on_first_line = || div().flex().flex_none().items_center().h(px(TEXT_MD.line));
    floating(R_LG, t)
        .occlude()
        // A press leaves the focus where it is: the toast will be gone in a
        // moment.
        .capture_any_mouse_down(|_, window, _| window.prevent_default())
        .relative()
        .flex()
        .items_start()
        .gap(px(SP_8))
        .w(px(TOAST_W))
        .p(px(SP_12))
        // Many name a file or a host.
        .features(features_name())
        .child(on_first_line().child(icon(kind.icon(), kind.ink(t))))
        .child(
            cut_text("text", text, TOAST_MAX_LINES)
                .flex_1()
                .text(TEXT_MD)
                .text_color(t.text_primary),
        )
        .children(action.map(|action| {
            on_first_line()
                .debug_selector(|| "toast action".into())
                .child(action)
        }))
        .child(
            on_first_line()
                .debug_selector(|| "toast close".into())
                .child(
                    IconButton::new("close", "close", "Close")
                        .small()
                        .on_press(close),
                ),
        )
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    /// Each says something of its own.
    fn plain() -> Toast {
        static MADE: AtomicUsize = AtomicUsize::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        Toast::new(ToastKind::Done, format!("Removed {n} downloads."))
    }

    fn ids(queue: &ToastQueue) -> Vec<u64> {
        queue.entries.iter().map(|entry| entry.id).collect()
    }

    fn leaving(queue: &ToastQueue, id: u64) -> bool {
        queue
            .entries
            .iter()
            .any(|entry| entry.id == id && matches!(entry.stage, Stage::Leaving(_)))
    }

    #[test]
    fn a_plain_toast_leaves_after_four_seconds() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let id = queue.push(plain(), start);
        assert_eq!(queue.next_change(start), Some(ms(4000)));
        queue.tick(start + ms(3999));
        assert!(!leaving(&queue, id));
        queue.tick(start + ms(4000));
        assert!(leaving(&queue, id));
        // It fades, and is then gone.
        assert_eq!(queue.next_change(start + ms(4000)), Some(FADE));
        queue.tick(start + ms(4000) + FADE);
        assert!(ids(&queue).is_empty());
        assert_eq!(queue.next_change(start + ms(5000)), None);
    }

    #[test]
    fn a_toast_with_an_action_leaves_after_eight_seconds() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let id = queue.push(plain().action("Undo", |_, _| {}), start);
        queue.tick(start + ms(7999));
        assert!(!leaving(&queue, id));
        queue.tick(start + ms(8000));
        assert!(leaving(&queue, id));
    }

    #[test]
    fn an_error_stays_until_it_is_closed() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let toast = Toast::new(ToastKind::Error, "Can’t open the file.");
        let id = queue.push(toast.action("Show", |_, _| {}), start);
        assert_eq!(queue.next_change(start), None);
        // The pointer does not give it a timer.
        queue.pointer(id, true, start);
        queue.pointer(id, false, start + ms(10));
        queue.tick(start + ms(3_600_000));
        assert!(!leaving(&queue, id));
        queue.close(id, start + ms(3_600_000));
        assert!(leaving(&queue, id));
    }

    #[test]
    fn the_timer_stops_under_the_pointer() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let id = queue.push(plain(), start);
        queue.pointer(id, true, start + ms(3000));
        assert_eq!(queue.next_change(start + ms(3000)), None);
        queue.tick(start + ms(60_000));
        assert!(!leaving(&queue, id));
        // It goes on with the second that was left.
        queue.pointer(id, false, start + ms(60_000));
        assert_eq!(queue.next_change(start + ms(60_000)), Some(ms(1000)));
        queue.tick(start + ms(60_999));
        assert!(!leaving(&queue, id));
        queue.tick(start + ms(61_000));
        assert!(leaving(&queue, id));
    }

    #[test]
    fn a_window_left_alone_holds_no_toast() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let held = queue.push(plain(), start);
        let error = queue.push(Toast::new(ToastKind::Error, "Can’t open the file."), start);
        let undo = queue.push(plain().action("Undo", |_, _| {}), start);
        queue.pointer(held, true, start + ms(3000));
        assert!(queue.pointer_gone(start + ms(5000)));
        // The one under the pointer has the second left that it had, and the
        // other one was running all the time.
        assert_eq!(queue.next_change(start + ms(5000)), Some(ms(1000)));
        assert!(!queue.pointer_gone(start + ms(5500)));
        queue.tick(start + ms(6000));
        assert!(leaving(&queue, held) && !leaving(&queue, undo));
        queue.tick(start + ms(8000));
        assert!(leaving(&queue, undo) && !leaving(&queue, error));
    }

    #[test]
    fn hearing_twice_where_the_pointer_is_changes_nothing() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let id = queue.push(plain(), start);
        assert!(!queue.pointer(id, false, start + ms(2000)));
        assert_eq!(queue.next_change(start + ms(2000)), Some(ms(2000)));
        // The same for a pointer that moves about over it.
        assert!(queue.pointer(id, true, start + ms(3000)));
        assert!(!queue.pointer(id, true, start + ms(9000)));
        assert!(queue.pointer(id, false, start + ms(9000)));
        assert_eq!(queue.next_change(start + ms(9000)), Some(ms(1000)));
    }

    #[test]
    fn without_motion_a_toast_is_gone_at_once() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        queue.fade = Duration::ZERO;
        let id = queue.push(plain(), start);
        queue.tick(start + ms(3999));
        assert_eq!(ids(&queue), [id]);
        queue.close(id, start + ms(3999));
        queue.tick(start + ms(3999));
        assert!(ids(&queue).is_empty());
        // The same when its time is up.
        queue.push(plain(), start);
        queue.tick(start + ms(4000));
        assert!(ids(&queue).is_empty());
    }

    #[test]
    fn a_fourth_toast_takes_the_oldest_away() {
        let (mut queue, now) = (ToastQueue::default(), Instant::now());
        let all: Vec<_> = (0..4).map(|_| queue.push(plain(), now)).collect();
        assert_eq!(ids(&queue), all[1..]);
    }

    #[test]
    fn a_toast_that_is_leaving_makes_room_before_one_that_is_not() {
        let (mut queue, now) = (ToastQueue::default(), Instant::now());
        let error = queue.push(Toast::new(ToastKind::Error, "Can’t open the file."), now);
        let done = queue.push(plain(), now);
        let undo = queue.push(plain().action("Undo", |_, _| {}), now);
        queue.close(undo, now);
        let restored = queue.push(plain(), now);
        assert_eq!(ids(&queue), [error, done, restored]);
        // With nothing on its way out, the oldest goes, whatever it is.
        let last = queue.push(plain(), now);
        assert_eq!(ids(&queue), [done, restored, last]);
    }

    #[test]
    fn closing_twice_does_not_start_the_fade_again() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let id = queue.push(plain(), start);
        queue.close(id, start);
        queue.close(id, start + ms(100));
        queue.tick(start + FADE);
        assert!(ids(&queue).is_empty());
    }

    /// The action runs only for the press that closes the toast.
    #[test]
    fn only_the_first_press_closes_a_toast() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let undo = || plain().action("Undo", |_, _| {});
        let id = queue.push(undo(), start);
        assert!(queue.close(id, start));
        assert!(!queue.close(id, start + ms(80)));
        queue.tick(start + FADE);
        assert!(!queue.close(id, start + FADE));
        // Nor does a press on one whose time is up.
        let late = queue.push(undo(), start);
        queue.tick(start + ms(MS_TOAST_ACTION));
        assert!(!queue.close(late, start + ms(MS_TOAST_ACTION + 80)));
    }

    #[test]
    fn the_same_words_do_not_stand_there_twice() {
        let (mut queue, start) = (ToastQueue::default(), Instant::now());
        let copied = || Toast::new(ToastKind::Done, "Link copied.");
        let first = queue.push(copied(), start);
        let other = queue.push(plain(), start);
        let again = queue.push(copied(), start + ms(3000));
        assert_eq!(ids(&queue), [other, again]);
        // It has its four seconds anew.
        queue.tick(start + ms(4000));
        queue.tick(start + ms(4000) + FADE);
        assert_eq!(ids(&queue), [again]);
        assert!(!leaving(&queue, again));
        assert_ne!(first, again);
    }

    #[test]
    fn the_hyphen_in_a_toast_is_no_wider_than_a_hyphen() {
        let text = "Couldn’t open “a-b.zip”.".into();
        let mut card = toast_card(ToastKind::Error, text, None, &Theme::dark(), |_, _, _| {});
        let style = card.text_style().clone().expect("a text style");
        assert_eq!(style.font_features, Some(features_name()));
    }
}
