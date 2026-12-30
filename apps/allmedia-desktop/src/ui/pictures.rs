//! Small pictures from files, cut to one shape. A picture is read and decoded
//! by gpui, off the main thread, and then cut and scaled down to the points
//! that are shown: a list full of them takes less than one of them did as it
//! was in its file.

use std::{path::Path, sync::Arc};

use gpui::{
    App, AppContext, Asset, Context, Entity, ImageAssetLoader, Img, ObjectFit, RenderImage,
    Resource, Task, Window, img, prelude::*, px,
};
use image::{Frame, ImageBuffer, Rgba, imageops};

use crate::theme::R_SM;

/// How many are read at the same time. One can take 64 MB until it is cut.
const AT_ONCE: usize = 4;
/// The points of a picture for one point of the layout, on any screen that is
/// no finer than this. A picture is not read anew when the window moves to
/// another screen.
const FINEST: f32 = 2.;

/// The pictures that are wanted at the moment, and no others.
pub(crate) struct Pictures {
    /// The width and height they are cut to.
    frame: (f32, f32),
    /// In the order in which they are read.
    wanted: Vec<Wanted>,
}

struct Wanted {
    file: Arc<Path>,
    state: State,
}

enum State {
    Waits,
    /// Whoever drops this calls it off.
    Reading {
        _task: Task<()>,
    },
    Ready(Arc<RenderImage>),
    /// It can't be read, or it is no picture.
    Broken,
}

impl Pictures {
    pub(crate) fn new(frame: (f32, f32), cx: &mut App) -> Entity<Self> {
        let pictures = cx.new(|_| Self {
            frame,
            wanted: Vec::new(),
        });
        cx.observe_release(&pictures, |pictures, cx| {
            for wanted in pictures.wanted.drain(..) {
                wanted.give_up(None, cx);
            }
        })
        .detach();
        pictures
    }

    /// Has these from now on, the first ones first, and lets go of all others.
    /// Whoever observes this hears of each that has come.
    pub(crate) fn want(
        &mut self,
        files: impl IntoIterator<Item = Arc<Path>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut before = std::mem::take(&mut self.wanted);
        for file in files {
            let is_file = |wanted: &Wanted| wanted.file == file;
            if self.wanted.iter().any(is_file) {
                continue;
            }
            let known = before.iter().position(is_file);
            let known = known.map(|at| before.swap_remove(at));
            self.wanted.push(known.unwrap_or(Wanted {
                file,
                state: State::Waits,
            }));
        }
        for unwanted in before {
            unwanted.give_up(Some(&mut *window), cx);
        }
        self.read_more(cx);
    }

    /// The picture in this file, if it is there by now.
    pub(crate) fn get(&self, file: &Path) -> Option<&Arc<RenderImage>> {
        self.wanted.iter().find_map(|wanted| match &wanted.state {
            State::Ready(image) if *wanted.file == *file => Some(image),
            _ => None,
        })
    }

    fn read_more(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame;
        let is_read = |wanted: &&Wanted| matches!(wanted.state, State::Reading { .. });
        let free = AT_ONCE.saturating_sub(self.wanted.iter().filter(is_read).count());
        let waiting = self.wanted.iter_mut();
        let waiting = waiting.filter(|wanted| matches!(wanted.state, State::Waits));
        for wanted in waiting.take(free) {
            let file = wanted.file.clone();
            let whole = ImageAssetLoader::load(Resource::Path(file.clone()), cx);
            let cut = cx.background_spawn(async move {
                let whole = whole.await.ok()?;
                cut(&whole, frame)
            });
            let task = cx.spawn(async move |this, cx| {
                let image = cut.await;
                let _ = this.update(cx, |this, cx| this.has_come(&file, image, cx));
            });
            wanted.state = State::Reading { _task: task };
        }
    }

    fn has_come(&mut self, file: &Path, image: Option<RenderImage>, cx: &mut Context<Self>) {
        let wanted = self.wanted.iter_mut().find(|wanted| *wanted.file == *file);
        if let Some(wanted) = wanted {
            wanted.state = match image {
                Some(image) => State::Ready(Arc::new(image)),
                None => State::Broken,
            };
            cx.notify();
        }
        self.read_more(cx);
    }

    /// How many pictures are held or about to be, and the bytes they take.
    #[cfg(test)]
    pub(crate) fn held(&self) -> (usize, usize) {
        let mut held = (0, 0);
        for wanted in &self.wanted {
            match &wanted.state {
                State::Ready(image) => {
                    held.0 += 1;
                    held.1 += image.as_bytes(0).map_or(0, <[u8]>::len);
                }
                State::Reading { .. } => held.0 += 1,
                State::Waits | State::Broken => {}
            }
        }
        held
    }

    /// Whether no more will come.
    #[cfg(test)]
    pub(crate) fn is_settled(&self) -> bool {
        let is_settled = |wanted: &Wanted| matches!(wanted.state, State::Ready(_) | State::Broken);
        self.wanted.iter().all(is_settled)
    }
}

impl Wanted {
    /// gpui keeps what it has drawn until it is told that it won't be drawn
    /// again.
    fn give_up(self, window: Option<&mut Window>, cx: &mut App) {
        if let State::Ready(image) = self.state {
            cx.drop_image(image, window);
        }
    }
}

/// Draws a picture that has been cut to this frame.
pub(crate) fn picture(image: &Arc<RenderImage>, (width, height): (f32, f32)) -> Img {
    img(image.clone())
        .flex_none()
        .w(px(width))
        .h(px(height))
        .object_fit(ObjectFit::Fill)
        .rounded(px(R_SM))
}

/// The middle of a picture in the shape of the frame, with no more points than
/// a fine screen shows. Of one that moves it is the first frame.
fn cut(whole: &RenderImage, frame: (f32, f32)) -> Option<RenderImage> {
    let size = whole.size(0);
    let width = u32::try_from(size.width.0).ok()?;
    let height = u32::try_from(size.height.0).ok()?;
    let points: ImageBuffer<Rgba<u8>, _> =
        ImageBuffer::from_raw(width, height, whole.as_bytes(0)?)?;
    let [x, y, width, height] = middle((width, height), frame)?;
    let shown = [frame.0, frame.1].map(|side| (side * FINEST).round() as u32);
    let image = if width > shown[0] {
        let part = imageops::crop_imm(&points, x, y, width, height);
        imageops::resize(&*part, shown[0], shown[1], imageops::FilterType::Triangle)
    } else {
        ImageBuffer::from_fn(width, height, |right, down| {
            *points.get_pixel(x + right, y + down)
        })
    };
    Some(RenderImage::new([Frame::new(image)]))
}

/// The largest part of this shape in the middle of a picture: where it begins
/// and its size. `None` if the picture has no points.
fn middle((width, height): (u32, u32), frame: (f32, f32)) -> Option<[u32; 4]> {
    if width == 0 || height == 0 {
        return None;
    }
    let shape = f64::from(frame.0) / f64::from(frame.1);
    let wide = (f64::from(height) * shape).round() as u32;
    let high = (f64::from(width) / shape).round() as u32;
    let (wide, high) = (wide.clamp(1, width), high.clamp(1, height));
    Some([(width - wide) / 2, (height - high) / 2, wide, high])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{SLOT, THUMB};

    #[test]
    fn the_middle_of_a_picture_is_shown() {
        for (picture, part) in [
            // As wide as it is high: a strip from the middle.
            ((560, 560), [0, 120, 560, 320]),
            // A phone's.
            ((320, 700), [0, 258, 320, 183]),
            ((1120, 320), [280, 0, 560, 320]),
            ((56, 32), [0, 0, 56, 32]),
            ((1, 1), [0, 0, 1, 1]),
            ((4096, 1), [2047, 0, 2, 1]),
        ] {
            assert_eq!(middle(picture, SLOT), Some(part), "{picture:?}");
        }
        assert_eq!(middle((0, 4), SLOT), None);
    }

    /// A picture that is black at its left and right end, and grey between.
    fn striped(width: u32, height: u32, edge: u32) -> RenderImage {
        let points = ImageBuffer::from_fn(width, height, |x, _| {
            let is_edge = x < edge || x >= width - edge;
            Rgba(if is_edge {
                [0, 0, 0, 255]
            } else {
                [90, 120, 150, 255]
            })
        });
        RenderImage::new([Frame::new(points)])
    }

    #[test]
    fn a_large_picture_is_cut_and_made_as_small_as_it_shows() {
        // 1920 x 1080 has a strip of 15 at each side that the slot has not.
        let cut = cut(&striped(1920, 1080, 15), SLOT).unwrap();
        let size = cut.size(0);
        assert_eq!((size.width.0, size.height.0), (112, 64));
        let points = cut.as_bytes(0).unwrap();
        assert_eq!(points.len(), 112 * 64 * 4);
        assert!(
            points
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [90, 120, 150, 255])
        );
    }

    #[test]
    fn a_small_picture_is_not_blown_up() {
        let cut = cut(&striped(96, 72, 0), THUMB).unwrap();
        let size = cut.size(0);
        assert_eq!((size.width.0, size.height.0), (96, 54));
    }
}
