//! Every icon and state mark in one window, for checking the drawings.
//!
//! Each ground (light and dark) shows the icons at 16 px and the marks at
//! 12 px with their names, then the whole set again at double size.
//!
//! `cargo run -p allmedia-desktop --example icon_sheet`

use gpui::{
    App, Application, AssetSource, Bounds, Context, Div, Hsla, Render, Window, WindowBounds,
    WindowOptions, black, div, prelude::*, px, size, svg, white,
};

#[path = "../src/assets.rs"]
mod assets;

const PANEL_WIDTH: f32 = 600.;
const CELL_WIDTH: f32 = 140.;

struct IconSheet {
    /// 16 px drawings.
    icons: Vec<String>,
    /// 12 px drawings.
    marks: Vec<String>,
}

impl IconSheet {
    fn new() -> Self {
        let paths = assets::Assets.list("icons/").unwrap_or_default();
        let names = paths.iter().filter_map(|path| {
            let name = path.strip_prefix("icons/")?.strip_suffix(".svg")?;
            Some(name.to_owned())
        });
        let (marks, icons) = names.partition(|name| name.starts_with("mark-"));
        Self { icons, marks }
    }

    /// The whole set in `ink` on `ground`.
    fn panel(&self, ground: Hsla, ink: Hsla) -> Div {
        div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .w(px(PANEL_WIDTH))
            .h_full()
            .p(px(20.))
            .bg(ground)
            .text_color(ink)
            .text_size(px(12.))
            .child(named(&self.icons, 16., ink))
            .child(named(&self.marks, 12., ink))
            .child(row(&self.icons, 32., ink))
            .child(row(&self.marks, 24., ink))
    }
}

impl Render for IconSheet {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .size_full()
            .child(self.panel(white(), black()))
            .child(self.panel(black(), white()))
    }
}

fn drawing(name: &str, size: f32, ink: Hsla) -> impl IntoElement {
    svg()
        .path(assets::icon(name))
        .size(px(size))
        .flex_none()
        .text_color(ink)
}

/// Drawings with their names beside them, in columns.
fn named(names: &[String], size: f32, ink: Hsla) -> Div {
    div().flex().flex_wrap().children(names.iter().map(|name| {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .w(px(CELL_WIDTH))
            .h(px(24.))
            .child(drawing(name, size, ink))
            .child(name.clone())
    }))
}

/// Drawings alone, side by side.
fn row(names: &[String], size: f32, ink: Hsla) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap(px(12.))
        .children(names.iter().map(|name| drawing(name, size, ink)))
}

fn main() {
    Application::new()
        .with_assets(assets::Assets)
        .run(|cx: &mut App| {
            cx.on_window_closed(|cx| cx.quit()).detach();

            let bounds = Bounds::centered(None, size(px(PANEL_WIDTH * 2.), px(620.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            };
            if let Err(e) = cx.open_window(options, |_, cx| cx.new(|_| IconSheet::new())) {
                eprintln!("can't open the window: {e}");
                cx.quit();
            }
        });
}
