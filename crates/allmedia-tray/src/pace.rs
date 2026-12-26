//! When the system is told, and what: at most one change a second, and only
//! what differs from what is on the screen.
//!
//! The state of a running download changes many times a second. Passed on as it
//! comes, the menu would be busy under the user's hands and, on Linux, so would
//! the bus.

use std::time::{Duration, Instant};

use crate::icon::{Look, Picture};
use crate::menu::{IconKind, ItemId, Menu, Step, TrayState};

/// The shortest time between two changes.
pub(crate) const BETWEEN: Duration = Duration::from_secs(1);

/// A system's icon and menu.
pub(crate) trait System {
    /// How the icon has to be drawn at the moment.
    fn look(&self) -> Look;

    /// Does all of `change`. When the icon cannot be changed the menu has been
    /// all the same, and the error says why.
    fn apply(&mut self, change: &Change<'_>) -> Result<(), String>;

    /// The items whose tick the system has turned by itself since this was
    /// last asked.
    fn take_toggled(&mut self) -> Vec<ItemId>;
}

/// What a system is told at once.
#[derive(Debug)]
#[allow(dead_code, reason = "a system reads either the steps or the menu")]
pub(crate) struct Change<'a> {
    /// From the menu on the screen to `menu`.
    pub(crate) steps: Vec<Step>,
    /// The whole menu, for a system that finds the difference itself.
    pub(crate) menu: &'a Menu,
    /// The icon in the sizes of [`Look`], if it is another one now.
    pub(crate) icon: Option<Vec<Picture>>,
}

/// Stands between the app's states and the system.
#[derive(Debug)]
pub(crate) struct Pace<S> {
    pub(crate) system: S,
    shown_menu: Menu,
    shown_icon: (IconKind, Look),
    wanted_menu: Menu,
    wanted_icon: IconKind,
    last: Instant,
    /// The last change of the icon did not work. Said once in the log, not
    /// once a second.
    failing: bool,
}

impl<S: System> Pace<S> {
    /// For a system that shows `state` already, since `now`.
    pub(crate) fn new(system: S, state: &TrayState, look: Look, now: Instant) -> Self {
        let (menu, icon) = (state.menu(), state.icon());
        Self {
            system,
            shown_menu: menu.clone(),
            shown_icon: (icon, look),
            wanted_menu: menu,
            wanted_icon: icon,
            last: now,
            failing: false,
        }
    }

    /// The state to show from now on. Returns what [`flush`](Self::flush) does.
    pub(crate) fn set(&mut self, state: &TrayState, now: Instant) -> Option<Duration> {
        self.wanted_menu = state.menu();
        self.wanted_icon = state.icon();
        self.flush(now)
    }

    /// Tells the system what differs, if it is time. Returns how long to wait
    /// before the next call when something is left to tell.
    pub(crate) fn flush(&mut self, now: Instant) -> Option<Duration> {
        for item in self.system.take_toggled() {
            self.shown_menu.toggle(&item);
        }
        let icon = (self.wanted_icon, self.system.look());
        if self.shown_menu == self.wanted_menu && self.shown_icon == icon {
            // What did not work is not wanted any more. The next failure is
            // another one.
            self.failing = false;
            return None;
        }
        let waited = now.saturating_duration_since(self.last);
        if waited < BETWEEN {
            return Some(BETWEEN - waited);
        }
        self.last = now;

        let (kind, look) = icon;
        let change = Change {
            steps: self.shown_menu.steps_to(&self.wanted_menu),
            menu: &self.wanted_menu,
            icon: (self.shown_icon != icon).then(|| look.draw(kind)),
        };
        let done = self.system.apply(&change);
        self.shown_menu.clone_from(&self.wanted_menu);
        match done {
            Ok(()) => {
                self.shown_icon = icon;
                self.failing = false;
                None
            }
            Err(why) => {
                if !self.failing {
                    tracing::warn!(why, "couldn't change the tray icon, trying again");
                }
                self.failing = true;
                Some(BETWEEN)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::LimitChoice;
    use crate::icon::Ink;
    use crate::menu::Recent;
    use crate::menu::tests::follow;

    const LOOK: Look = Look {
        ink: Ink::Template,
        sizes: &[36],
    };

    /// Keeps a menu by the steps alone, as a real one is kept.
    struct Recorder {
        menu: Menu,
        icons: Vec<Picture>,
        calls: usize,
        steps: usize,
        toggled: Vec<ItemId>,
        look: Look,
        broken: bool,
    }

    impl System for Recorder {
        fn look(&self) -> Look {
            self.look
        }

        fn apply(&mut self, change: &Change<'_>) -> Result<(), String> {
            self.calls += 1;
            self.steps += change.steps.len();
            follow(&mut self.menu, &change.steps);
            assert_eq!(self.menu, *change.menu);
            if self.broken {
                return Err("no taskbar".to_owned());
            }
            if let Some(icon) = &change.icon {
                self.icons.clone_from(icon);
            }
            Ok(())
        }

        fn take_toggled(&mut self) -> Vec<ItemId> {
            std::mem::take(&mut self.toggled)
        }
    }

    fn started(state: &TrayState) -> (Pace<Recorder>, Instant) {
        let now = Instant::now();
        let system = Recorder {
            menu: state.menu(),
            icons: LOOK.draw(state.icon()),
            calls: 0,
            steps: 0,
            toggled: Vec::new(),
            look: LOOK,
            broken: false,
        };
        (Pace::new(system, state, LOOK, now), now)
    }

    fn assert_shows(pace: &Pace<Recorder>, state: &TrayState) {
        assert_eq!(pace.system.menu, state.menu());
        assert_eq!(pace.system.icons, LOOK.draw(state.icon()));
    }

    /// 100 states a second for a minute, on a fed clock, with a timer that
    /// calls when it was told to.
    #[test]
    fn a_flood_of_states_is_at_most_one_change_a_second() {
        let state = |n: u64| TrayState {
            downloading: (n % 7) as usize,
            speed: n * 1000,
            paused_all: n.is_multiple_of(5),
            limit: Some(crate::LIMITS[(n % 5) as usize]),
            needs_attention: n % 3 == 1,
            recent: (n / 50..n / 50 + 3)
                .rev()
                .map(|file| Recent {
                    id: file.to_string(),
                    name: format!("{file}.mp4"),
                })
                .collect(),
        };
        let (mut pace, start) = started(&TrayState::default());
        let mut changes: Vec<Instant> = Vec::new();
        let mut timer: Option<Instant> = None;
        let mut note = |pace: &Pace<Recorder>, at: Instant| {
            if pace.system.calls > changes.len() {
                assert_eq!(pace.system.calls, changes.len() + 1, "two changes at once");
                changes.push(at);
            }
        };
        const STATES: u64 = 6000;
        for n in 0..STATES {
            let now = start + Duration::from_millis(n * 10 + 3);
            if let Some(due) = timer.take_if(|due| *due <= now) {
                assert_eq!(pace.flush(due), None, "its time had come");
                note(&pace, due);
            }
            timer = pace.set(&state(n), now).map(|wait| now + wait);
            note(&pace, now);
        }
        // The states stop coming. The last one still arrives, within a second.
        let end = start + Duration::from_millis((STATES - 1) * 10 + 3);
        if let Some(due) = timer {
            assert!(due <= end + BETWEEN);
            assert_eq!(pace.flush(due), None);
            note(&pace, due);
        }
        assert_shows(&pace, &state(STATES - 1));

        assert!(changes.windows(2).all(|pair| pair[1] - pair[0] >= BETWEEN));
        assert!(
            (58..=61).contains(&changes.len()),
            "{} changes in a minute",
            changes.len()
        );
    }

    #[test]
    fn the_first_change_after_a_quiet_time_is_at_once() {
        let (mut pace, start) = started(&TrayState::default());
        let state = TrayState {
            downloading: 1,
            ..TrayState::default()
        };
        let later = start + BETWEEN * 5;
        assert_eq!(pace.set(&state, later), None);
        assert_shows(&pace, &state);
        // The same again is nothing to tell.
        assert_eq!(pace.set(&state, later + BETWEEN * 5), None);
        assert_eq!(pace.system.calls, 1);
    }

    #[test]
    fn a_state_that_comes_and_goes_is_never_told() {
        let (mut pace, start) = started(&TrayState::default());
        let half = Duration::from_millis(500);
        let state = TrayState {
            downloading: 1,
            ..TrayState::default()
        };
        assert_eq!(pace.set(&state, start + half), Some(half));
        assert_eq!(pace.set(&TrayState::default(), start + half), None);
        assert_eq!(pace.flush(start + BETWEEN), None);
        assert_eq!(pace.system.calls, 0);
    }

    #[test]
    fn a_tick_the_system_turned_is_put_back() {
        let limit = crate::LIMITS[1];
        let state = TrayState {
            limit: Some(limit),
            ..TrayState::default()
        };
        let (mut pace, start) = started(&state);
        let clicked = ItemId::Limit(LimitChoice::To(limit));
        pace.system.menu.toggle(&clicked);
        pace.system.toggled.push(clicked);
        // The app sets the limit it has already, so its state is the same.
        assert_eq!(pace.set(&state, start + BETWEEN), None);
        assert_shows(&pace, &state);
        assert_eq!(pace.system.steps, 1);
    }

    #[test]
    fn an_icon_that_cannot_be_changed_is_tried_again() {
        let (mut pace, start) = started(&TrayState::default());
        let state = TrayState {
            downloading: 1,
            ..TrayState::default()
        };
        pace.system.broken = true;
        assert_eq!(pace.set(&state, start + BETWEEN), Some(BETWEEN));
        assert_eq!(
            pace.system.menu,
            state.menu(),
            "the menu does not wait for the icon"
        );
        pace.system.broken = false;
        assert_eq!(pace.flush(start + BETWEEN * 2), None);
        assert_shows(&pace, &state);
    }

    #[test]
    fn a_failure_that_is_not_wanted_any_more_is_over() {
        let (mut pace, start) = started(&TrayState::default());
        // The dot is on the icon alone, so nothing else is told with it.
        let attention = TrayState {
            needs_attention: true,
            ..TrayState::default()
        };
        pace.system.broken = true;
        assert_eq!(pace.set(&attention, start + BETWEEN), Some(BETWEEN));
        assert!(pace.failing, "said, and not again while it lasts");
        assert_eq!(pace.set(&TrayState::default(), start + BETWEEN * 2), None);
        assert_eq!(pace.system.calls, 1);
        assert!(!pace.failing, "the next failure is said again");
    }

    #[test]
    fn another_ground_redraws_the_icon_alone() {
        let state = TrayState {
            downloading: 1,
            ..TrayState::default()
        };
        let (mut pace, start) = started(&state);
        let look = Look {
            ink: Ink::OnLight,
            sizes: &[16, 32],
        };
        pace.system.look = look;
        assert_eq!(pace.flush(start + BETWEEN), None);
        assert_eq!(pace.system.icons, look.draw(state.icon()));
        assert_eq!(pace.system.steps, 0);
    }
}
