use super::*;
use crate::media::{self, Kind, Movie};

const CONTROLS_MS: u64 = 3000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target { Back, Toggle, Track, Surface, Cancelled }

struct Controls {
    back: Rect,
    toggle: Rect,
    track: Rect,
    time: Rect,
    strip: f32,
}

impl Controls {
    fn new(theme: &Theme) -> Self {
        let metrics = theme.m;
        let edge = metrics.dp(12.0);
        let strip = metrics.dp(60.0);
        let toggle = Rect::new(0.0, edge, strip, metrics.dp(48.0));
        let time_len = metrics.dp(142.0).min(metrics.h as f32 * 0.32);
        let time = Rect::new(0.0, metrics.h as f32 - edge - time_len, strip, time_len);
        let track_y = toggle.y + toggle.h + edge;
        let track = Rect::new(0.0, track_y, strip, (time.y - edge - track_y).max(1.0));
        Self { back: media::movie_back(theme), toggle, track, time, strip }
    }

    fn hit(&self, x: f32, y: f32, seekable: bool) -> Target {
        if self.back.contains(x, y) { Target::Back }
        else if self.toggle.contains(x, y) { Target::Toggle }
        else if seekable && self.track.contains(x, y) { Target::Track }
        else { Target::Surface }
    }

    fn position(&self, y: f32, duration: u32) -> u32 {
        let fraction = ((y - self.track.y) / self.track.h).clamp(0.0, 1.0);
        (f64::from(fraction) * f64::from(duration)).round() as u32
    }
}

fn show(movie: &mut Movie, now: u64) {
    movie.visible = true;
    movie.hide_at = (!movie.paused && !movie.ended && !movie.pending).then_some(now + CONTROLS_MS);
}

fn seek(movie: &mut Movie, position: u32) -> Effect {
    movie.position = position;
    movie.ended = false;
    movie.pending = true;
    movie.hide_at = None;
    movie.generation = movie.generation.wrapping_add(1);
    Effect::SeekVideo { position, generation: movie.generation }
}

impl App {
    fn movie_mut(&mut self) -> Option<&mut crate::media::View> {
        if self.screen() != Screen::Media { return None }
        self.state.media.as_mut().filter(|view| view.kind == Kind::Video)
    }

    pub fn video_duration(&mut self, duration: Option<u32>) {
        if let Some(view) = self.movie_mut() {
            view.movie.duration = duration;
            self.redraw();
        }
    }

    pub fn video_frame(&mut self, frame: media::Frame, position: u32, generation: u32, now: u64) {
        let Some(view) = self.movie_mut() else { return };
        let movie = &mut view.movie;
        let first = view.frame.is_none();
        if movie.generation != generation || (movie.paused && !movie.pending && !first) { return }
        movie.position = position;
        if first || movie.pending {
            movie.pending = false;
            show(movie, now);
        }
        let playing = !movie.paused;
        view.frame = Some(frame);
        self.end_turn();
        if playing && self.display_on { self.stir(now); }
        self.redraw();
    }

    pub fn video_ended(&mut self, position: u32, generation: u32, now: u64) {
        let Some(view) = self.movie_mut() else { return };
        let movie = &mut view.movie;
        if generation != movie.generation { return }
        movie.position = movie.duration.unwrap_or(position);
        movie.pending = false;
        movie.ended = true;
        show(movie, now);
        self.redraw();
    }

    pub fn video_failed(&mut self) {
        if let Some(view) = self.movie_mut() {
            view.frame = None;
            view.movie = Movie::default();
        }
        self.drag = Drag::Idle;
    }

    pub(super) fn movie_deadline(&self) -> Option<u64> {
        (self.screen() == Screen::Media).then_some(())?;
        self.state.media.as_ref()?.movie.hide_at
    }

    pub(super) fn tick_movie(&mut self, now: u64) {
        if self.movie_deadline().is_some_and(|until| now >= until) && let Some(view) = self.movie_mut() {
            view.movie.hide_at = None;
            view.movie.visible = false;
            self.redraw();
        }
    }

    pub(super) fn movie_touch(&mut self, event: Touch, theme: &Theme, now: u64) -> Vec<Effect> {
        let controls = Controls::new(theme);
        let active = match self.drag { Drag::Movie(target) => target, _ => Target::Cancelled };
        let Some(view) = self.movie_mut() else { return Vec::new() };
        let movie = &mut view.movie;
        let mut effects = Vec::new();
        match event {
            Touch::Down(x, y) => {
                let target = if movie.visible { controls.hit(x, y, movie.duration.is_some()) } else { Target::Surface };
                if target == Target::Track { movie.scrub = movie.duration.map(|duration| controls.position(y, duration)); }
                movie.hide_at = None;
                self.drag = Drag::Movie(target);
            }
            Touch::Move(_, y) if active == Target::Track => {
                movie.scrub = movie.duration.map(|duration| controls.position(y, duration));
            }
            Touch::Move(x, y) if matches!(active, Target::Toggle | Target::Back) && controls.hit(x, y, false) != active => {
                self.drag = Drag::Movie(Target::Cancelled);
            }
            Touch::Up => {
                match active {
                    Target::Back => {
                        self.drag = Drag::Idle;
                        return self.back(now);
                    }
                    Target::Toggle if movie.ended => {
                        movie.paused = false;
                        effects.extend([Effect::PauseVideo(false), seek(movie, 0)]);
                    }
                    Target::Toggle => {
                        movie.paused = !movie.paused;
                        effects.push(Effect::PauseVideo(movie.paused));
                    }
                    Target::Track => if let (Some(position), Some(duration)) = (movie.scrub.take(), movie.duration) {
                        effects.push(seek(movie, position.min(duration.saturating_sub(32))));
                    },
                    Target::Surface if movie.visible && !movie.paused && !movie.ended => {
                        movie.visible = false;
                    }
                    _ => movie.visible = true,
                }
                if movie.visible { show(movie, now); }
                self.drag = Drag::Idle;
            }
            _ => return effects,
        }
        self.redraw();
        effects
    }

    pub(super) fn draw_movie_controls(&self, canvas: &mut Canvas, fonts: &Fonts) {
        let Some(movie) = self.state.media.as_ref().map(|view| &view.movie).filter(|movie| movie.visible) else { return };
        let theme = self.theme();
        let metrics = theme.m;
        let controls = Controls::new(&theme);
        let white = Rgba::rgb(255, 255, 255);
        let black = Rgba::rgb(0, 0, 0).with_alpha(150);
        let stroke = metrics.dp(2.0);
        let arm = metrics.dp(6.0);
        let (back_x, back_y) = controls.back.centre();
        canvas.fill_circle(back_x, back_y, metrics.dp(16.0), black);
        canvas.line(back_x - arm, back_y + arm * 0.5, back_x, back_y - arm * 0.5, stroke, white);
        canvas.line(back_x, back_y - arm * 0.5, back_x + arm, back_y + arm * 0.5, stroke, white);
        canvas.fill_rect(0.0, 0.0, controls.strip, metrics.h as f32, black);
        let (toggle_x, toggle_y) = controls.toggle.centre();
        let icon = metrics.dp(7.0);
        if movie.paused || movie.ended {
            canvas.fill_convex(&[(toggle_x - icon, toggle_y - icon), (toggle_x + icon, toggle_y - icon), (toggle_x, toggle_y + icon)], white);
        } else {
            for offset in [-1.0, 1.0] {
                let row = toggle_y + offset * icon * 0.55;
                canvas.line(toggle_x - icon, row, toggle_x + icon, row, stroke * 1.6, white);
            }
        }
        let position = movie.scrub.unwrap_or(movie.position);
        let track_x = controls.track.centre().0;
        let track_h = controls.track.h;
        let top = controls.track.y;
        canvas.line(track_x, top, track_x, top + track_h, stroke, white.with_alpha(95));
        if let Some(duration) = movie.duration {
            let end = top + track_h * ((position as f32 / duration as f32).min(1.0));
            canvas.line(track_x, top, track_x, end, stroke, white);
            canvas.fill_circle(track_x, end, metrics.dp(5.0), white);
        }
        let label = match movie.duration {
            Some(duration) => format!("{} / {}", stamp(position.min(duration)), stamp(duration)),
            None => stamp(position),
        };
        let label_width = controls.time.h as u32;
        let label_height = metrics.dp(25.0) as u32;
        if label_width == 0 || label_height == 0 { return }
        let mut text = Canvas::new(label_width, label_height);
        text.text_center_in(&fonts.body, &label, label_width as f32 * 0.5, label_height as f32 * 0.5,
            metrics.dp(13.0), white, label_width as f32);
        let start_x = (controls.strip as i32 - label_height as i32) / 2;
        for (row, pixels) in text.data.chunks_exact(label_width as usize * 4).enumerate() {
            for (column, pixel) in pixels.as_chunks::<4>().0.iter().enumerate().filter(|(_, pixel)| pixel[3] != 0) {
                canvas.blend(start_x + label_height as i32 - 1 - row as i32, controls.time.y as i32 + column as i32,
                    white.with_alpha(pixel[3]), 1.0);
            }
        }
    }
}

pub(super) fn stamp(ms: u32) -> String {
    let seconds = ms / 1000;
    if seconds < 3600 { format!("{}:{:02}", seconds / 60, seconds % 60) }
    else { format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    fn picture() -> media::Frame { media::Frame::rgba((1, 1), vec![100, 200, 60, 255]).unwrap() }

    #[test]
    fn movie_pauses_seeks_and_ignores_frames_from_the_previous_position() {
        let fonts = fonts();
        let mut app = App::new(Screen::Media, W, H, PPD);
        app.state.media = Some(media::View {
            name: "clip.mp4".into(), kind: Kind::Video, frame: None, status: None, photo: Default::default(), movie: Movie::default(),
        });
        app.video_duration(Some(10_000));
        app.video_frame(picture(), 0, 0, 100);
        let theme = app.theme();
        let controls = Controls::new(&theme);
        let (toggle_x, toggle_y) = controls.toggle.centre();
        app.touch(Touch::Down(toggle_x, toggle_y), &fonts, 200);
        assert_eq!(app.touch(Touch::Up, &fonts, 250), vec![Effect::PauseVideo(true)]);
        app.video_frame(picture(), 100, 0, 260);
        assert_eq!(app.state.media.as_ref().unwrap().movie.position, 0, "the paused picture does not advance");
        app.tick_movie(7000);
        assert!(app.state.media.as_ref().unwrap().movie.visible);
        let (track_x, midpoint) = controls.track.centre();
        app.touch(Touch::Down(track_x, controls.track.y + 1.0), &fonts, 7100);
        assert!(app.touch(Touch::Move(track_x, midpoint), &fonts, 7150).is_empty());
        assert_eq!(app.touch(Touch::Up, &fonts, 7200), vec![Effect::SeekVideo { position: 5000, generation: 1 }]);
        app.video_frame(picture(), 500, 0, 7250);
        assert!(app.state.media.as_ref().unwrap().movie.pending);
        app.video_frame(picture(), 5000, 1, 7300);
        assert!(!app.state.media.as_ref().unwrap().movie.pending);
        assert_eq!(app.state.media.as_ref().unwrap().movie.position, 5000);
        app.touch(Touch::Down(toggle_x, toggle_y), &fonts, 7400);
        assert_eq!(app.touch(Touch::Up, &fonts, 7450), vec![Effect::PauseVideo(false)]);
        app.video_ended(10_000, 1, 8000);
        app.touch(Touch::Down(toggle_x, toggle_y), &fonts, 8100);
        assert_eq!(app.touch(Touch::Up, &fonts, 8150), vec![Effect::PauseVideo(false), Effect::SeekVideo { position: 0, generation: 2 }]);
    }
}
