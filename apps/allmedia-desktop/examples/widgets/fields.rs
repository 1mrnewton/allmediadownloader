//! The fields of the gallery. Like the owner of a field in the app, they look
//! at what was typed when the user is done with it.

use std::path::Path;

use gpui::{Context, Div, Entity, Window, prelude::*, px};

use crate::{
    Gallery,
    drive::named,
    group, line,
    theme::{BUTTON_MIN_W, NUMBER_FIELD_W, Theme},
    ui::{Button, Field, FieldEvent, FieldLook, path_field},
};

const NUMBER: FieldLook = FieldLook {
    width: Some(NUMBER_FIELD_W),
    unit: Some("KB/s"),
    steps: true,
    data: false,
};
const COMMAND: FieldLook = FieldLook {
    width: None,
    unit: None,
    steps: false,
    data: true,
};
const LEAST: u32 = 1;
const MOST: u32 = 99_999;
const BIG_STEP: u32 = 10;

const FOLDER: &str = "/Volumes/Media Archive/Conference recordings/2026/Keynotes";

pub(crate) struct Fields {
    number: Entity<Field>,
    /// It begins with something that is no value.
    wrong: Entity<Field>,
    off: Entity<Field>,
    command: Entity<Field>,
}

impl Fields {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Gallery>) -> Self {
        let mut field = |name, look, text| {
            cx.new(|cx| Field::new(name, look, "A command (optional)", text, window, cx))
        };
        let fields = Self {
            number: field("number", NUMBER, "512"),
            wrong: field("wrong number", NUMBER, "0"),
            off: field("number off", NUMBER, "1024"),
            command: field("command", COMMAND, ""),
        };
        fields
            .wrong
            .update(cx, |field, cx| field.set_error("Not a speed", cx));
        fields
            .off
            .update(cx, |field, cx| field.set_disabled(true, cx));
        for number in [&fields.number, &fields.wrong] {
            cx.subscribe_in(number, window, |this, field, event, window, cx| {
                read_number(field, *event, window, cx);
                if *event != FieldEvent::Left {
                    this.say(format!("Number: {}", field.read(cx).text(cx)), cx);
                }
            })
            .detach();
        }
        cx.subscribe_in(&fields.command, window, |this, field, event, window, cx| {
            let text = field.read(cx).text(cx).to_owned();
            field.update(cx, |field, cx| field.set_text(&text, window, cx));
            if *event == FieldEvent::Entered {
                this.say(format!("Command: {text}"), cx);
            }
        })
        .detach();
        fields
    }

    pub(crate) fn draw(&self, t: &Theme, cx: &mut Context<Gallery>) -> Div {
        let choose = Button::new("choose path", "Choose…")
            .on_press(cx.listener(|this, _, _, cx| this.say("Choose a path", cx)));
        let path = path_field(Some(Path::new(FOLDER)), "", choose, t);
        group(
            "Fields: a number, one that is wrong, disabled, a command, a path",
            t,
        )
        .child(
            line()
                .child(named("number", 1, self.number.clone(), cx).flex_none())
                .child(named("wrong number", 1, self.wrong.clone(), cx).flex_none())
                .child(named("number off", 0, self.off.clone(), cx).flex_none())
                .child(named("command", 1, self.command.clone(), cx).w(px(2. * BUTTON_MIN_W)))
                .child(named("path", 1, path, cx).flex_1()),
        )
    }
}

fn read_number(
    field: &Entity<Field>,
    event: FieldEvent,
    window: &mut Window,
    cx: &mut Context<Gallery>,
) {
    let typed = field.read(cx).text(cx).trim().parse::<u32>().ok();
    let value = match event {
        FieldEvent::Left | FieldEvent::Entered => {
            typed.filter(|value| (LEAST..=MOST).contains(value))
        }
        FieldEvent::Step { up, big } => {
            let (value, by) = (typed.unwrap_or(LEAST), if big { BIG_STEP } else { 1 });
            let value = if up {
                value.saturating_add(by)
            } else {
                value.saturating_sub(by)
            };
            Some(value.clamp(LEAST, MOST))
        }
    };
    field.update(cx, |field, cx| match value {
        Some(value) => field.set_text(&value.to_string(), window, cx),
        None => field.set_error("Not a speed", cx),
    });
}
