use super::*;
use crate::media::Kind;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Audio {
    tracks: Vec<(String, String)>,
    current: usize,
    duration: Option<u32>,
    position: u32,
    generation: u32,
    scrub: Option<u32>,
    paused: bool,
    ended: bool,
    failed: bool,
    ready: bool,
}

impl Audio {
    pub(super) fn new(folder: &Folder, name: &str) -> Self {
        let mut tracks: Vec<_> = folder.entries.iter().flatten()
            .filter(|row| matches!(row.kind, FileKind::File) && Kind::from_name(&row.name) == Some(Kind::Audio))
            .map(|row| (row.name.clone(), folder.inside(&row.name))).collect();
        let current = tracks.iter().position(|(entry, _)| entry == name).unwrap_or_else(|| {
            tracks.push((name.to_owned(), folder.inside(name)));
            tracks.len() - 1
        });
        Self { tracks, current, duration: None, position: 0, generation: 0, scrub: None, paused: false, ended: false, failed: false, ready: false }
    }

    fn neighbor(&self, next: bool) -> Option<usize> {
        if next { (self.current + 1 < self.tracks.len()).then_some(self.current + 1) }
        else { self.current.checked_sub(1) }
    }

    fn open(&mut self) -> Effect {
        self.duration = None;
        self.position = 0;
        self.generation = 0;
        self.scrub = None;
        self.paused = false;
        self.ended = false;
        self.failed = false;
        self.ready = false;
        Effect::OpenMedia { path: self.tracks[self.current].1.clone(), kind: Kind::Audio }
    }

    fn seek(&mut self, position: u32) -> Effect {
        self.position = position;
        self.generation = self.generation.wrapping_add(1);
        self.ended = false;
        Effect::SeekAudio { position, generation: self.generation }
    }
}

impl App {
    pub fn audio_duration(&mut self, duration: Option<u32>) {
        if let Some(audio) = &mut self.state.audio {
            audio.duration = duration;
            audio.ready = true;
            self.refresh();
        }
    }

    pub fn audio_progress(&mut self, position: u32, generation: u32, ended: bool) {
        if let Some(audio) = &mut self.state.audio && audio.generation == generation {
            audio.ended = ended;
            audio.position = audio.duration.map_or(position, |duration| if ended { duration } else { position.min(duration) });
            self.refresh();
        }
    }

    pub fn audio_failed(&mut self, status: String) {
        if let Some(audio) = &mut self.state.audio {
            audio.failed = true;
            audio.scrub = None;
        }
        self.media_status(status);
    }

    pub(super) fn audio_skip(&mut self, next: bool) -> Vec<Effect> {
        let Some(audio) = &mut self.state.audio else { return Vec::new() };
        let Some(current) = audio.neighbor(next) else { return Vec::new() };
        audio.current = current;
        if let Some(view) = &mut self.state.media {
            view.name.clone_from(&audio.tracks[current].0);
            view.frame = None;
            view.status = None;
        }
        let effect = audio.open();
        self.refresh();
        vec![effect]
    }

    pub(super) fn audio_toggle(&mut self) -> Vec<Effect> {
        let Some(audio) = &mut self.state.audio else { return Vec::new() };
        let effects = if audio.failed {
            if let Some(view) = &mut self.state.media { view.status = None; }
            vec![audio.open()]
        } else if !audio.ready {
            return Vec::new();
        } else if audio.ended {
            audio.paused = false;
            vec![audio.seek(0), Effect::PauseAudio(false)]
        } else {
            audio.paused = !audio.paused;
            vec![Effect::PauseAudio(audio.paused)]
        };
        self.refresh();
        effects
    }

    pub(super) fn audio_touch(&mut self, touch: Touch, theme: &Theme) -> Option<Vec<Effect>> {
        if self.screen() != Screen::Media { return None }
        let audio = self.state.audio.as_mut()?;
        let duration = audio.duration.filter(|_| !audio.failed)?;
        let track = track(theme);
        let position = |x: f32| (((x - track.x) / track.w).clamp(0.0, 1.0) * duration as f32).round() as u32;
        let mut effects = Vec::new();
        match touch {
            Touch::Down(x, y) if track.contains(x, y) => {
                audio.scrub = Some(position(x));
                self.drag = Drag::AudioSeek;
            }
            Touch::Move(x, _) if matches!(self.drag, Drag::AudioSeek) => audio.scrub = Some(position(x)),
            Touch::Up if matches!(self.drag, Drag::AudioSeek) => {
                if let Some(target) = audio.scrub.take() {
                    effects.push(audio.seek(target.min(duration.saturating_sub(1))));
                }
                self.drag = Drag::Idle;
            }
            _ => return None,
        }
        self.refresh();
        Some(effects)
    }
}

fn track(theme: &Theme) -> Rect {
    let metrics = theme.m;
    let left = metrics.margin + metrics.dp(12.0);
    Rect::new(left, metrics.h as f32 - metrics.dp(176.0), metrics.w as f32 - left * 2.0, metrics.slider_h)
}

fn cover_area(theme: &Theme, track: Rect) -> Rect {
    let metrics = theme.m;
    let top = widgets::bar_bottom(theme) + metrics.dp(50.0);
    let bottom = track.y - metrics.dp(72.0);
    let edge = (bottom - top).min(track.w).min(metrics.dp(300.0)).max(0.0);
    Rect::new((metrics.w as f32 - edge) * 0.5, (top + bottom - edge) * 0.5, edge, edge)
}

fn draw_cover(canvas: &mut Canvas, theme: &Theme, area: Rect, cover: Option<&crate::media::Frame>) {
    if area.w < 1.0 { return }
    let (center_x, center_y) = area.centre();
    if let Some(cover) = cover {
        let (width, height) = cover.size();
        let scale = area.w / width.max(height) as f32;
        let (width, height) = (width as f32 * scale, height as f32 * scale);
        let picture = Rect::new(center_x - width * 0.5, center_y - height * 0.5, width, height);
        cover.draw_scaled(canvas, picture, area);
    } else {
        let ink = theme.pal.text.with_alpha(109);
        let unit = area.w * 0.08;
        canvas.fill_round_rect(area.x, area.y, area.w, area.h, theme.m.dp(16.0), theme.pal.text.with_alpha(16));
        let stem = center_x - unit * 0.15;
        let note_top = center_y - unit * 0.9;
        let note_bottom = center_y + unit * 0.7;
        canvas.fill_circle(center_x - unit * 0.45, note_bottom, unit * 0.32, ink);
        canvas.line(stem, note_bottom, stem, note_top, unit * 0.15, ink);
        canvas.line(stem, note_top, center_x + unit * 0.6, center_y - unit * 0.53, unit * 0.15, ink);
    }
}

pub(crate) fn draw(canvas: &mut Canvas, theme: &Theme, fonts: &Fonts, lang: Lang, audio: &Audio, view: &crate::media::View) -> Vec<Hit> {
    let metrics = theme.m;
    let track = track(theme);
    draw_cover(canvas, theme, cover_area(theme, track), view.frame.as_ref());
    let position = audio.scrub.unwrap_or(audio.position);
    widgets::slider(canvas, theme, track.x, track.y, track.w, audio.duration.map_or(0.0, |duration| position as f32 / duration as f32));
    let total = audio.duration.map_or_else(|| "–:––".to_owned(), super::movie::stamp);
    canvas.text_center(&fonts.body, &format!("{} / {total}", super::movie::stamp(position)), track.centre().0,
        track.y + track.h + metrics.dp(16.0), metrics.dp(13.0), theme.pal.info);
    if let Some(status) = view.status.as_deref().or_else(|| (!audio.ready).then(|| lang.among("正在打开…", "正在開啟…", "Opening…"))) {
        widgets::footnote(canvas, theme, fonts, track.y - metrics.dp(55.0), status);
    }
    let mut hits = Vec::new();
    let width = (track.w - metrics.dp(16.0)) / 3.0;
    let height = metrics.dp(46.0);
    let play = audio.paused || audio.ended || audio.failed;
    let labels = [
        (Action::AudioSkip(false), lang.among("上一首", "上一首", "Previous"), audio.neighbor(false).is_some()),
        (Action::AudioToggle, if play { lang.among("播放", "播放", "Play") } else { lang.among("暂停", "暫停", "Pause") }, audio.ready || audio.failed),
        (Action::AudioSkip(true), lang.among("下一首", "下一首", "Next"), audio.neighbor(true).is_some()),
    ];
    for (index, (action, label, enabled)) in labels.into_iter().enumerate() {
        let rect = Rect::new(track.x + index as f32 * (width + metrics.dp(8.0)), metrics.h as f32 - metrics.dp(85.0), width, height);
        let (x, y) = rect.centre();
        canvas.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h * 0.5, theme.pal.text.with_alpha(20));
        canvas.text_center_in(&fonts.heading, label, x, y, metrics.dp(14.0), theme.pal.text.with_alpha(if enabled {255} else {100}), rect.w);
        if enabled { hits.push(Hit { rect, action }); }
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;

    #[test]
    fn audio_pauses_scrubs_and_restarts_after_ending() {
        let fonts = fonts();
        let mut app = App::new(Screen::Files, W, H, PPD);
        app.start_media(entry("song.mp3", FileKind::File), Kind::Audio);
        assert!(app.audio_toggle().is_empty());
        app.audio_duration(Some(10_000));
        assert_eq!(app.audio_toggle(), vec![Effect::PauseAudio(true)]);
        let seekbar = track(&app.theme());
        let (x, y) = seekbar.centre();
        app.touch(Touch::Down(seekbar.x, y), &fonts, 1000);
        app.touch(Touch::Move(x, y), &fonts, 1100);
        assert_eq!(app.touch(Touch::Up, &fonts, 1200), vec![Effect::SeekAudio { position: 5000, generation: 1 }]);
        app.audio_progress(1200, 0, false);
        assert_eq!(app.state.audio.as_ref().unwrap().position, 5000);
        assert_eq!(app.audio_toggle(), vec![Effect::PauseAudio(false)]);
        app.audio_progress(9990, 1, true);
        assert_eq!(app.state.audio.as_ref().unwrap().position, 10_000);
        assert_eq!(app.audio_toggle(), vec![Effect::SeekAudio { position: 0, generation: 2 }, Effect::PauseAudio(false)]);
    }

    #[test]
    fn audio_skips_only_to_regular_audio_files_in_folder_order() {
        let mut app = App::new(Screen::Files, W, H, PPD);
        app.state.files.path = "/sdcard/Music".into();
        app.state.files.entries = Ok(vec![entry("first.WAV", FileKind::File), entry("cover.jpg", FileKind::File),
            entry("folder.mp3", FileKind::Folder { items: None }), entry("last.flac", FileKind::File)]);
        app.start_media(entry("first.WAV", FileKind::File), Kind::Audio);
        app.media_frame(crate::media::Frame::rgba((2, 1), [255, 0, 0, 255].repeat(2)).unwrap());
        assert!(app.state.media.as_ref().unwrap().frame.is_some());
        assert!(app.audio_skip(false).is_empty());
        assert_eq!(app.audio_skip(true), vec![Effect::OpenMedia { path: "/sdcard/Music/last.flac".into(), kind: Kind::Audio }]);
        assert_eq!(app.state.media.as_ref().unwrap().name, "last.flac");
        assert!(app.state.media.as_ref().unwrap().frame.is_none());
        assert!(app.audio_skip(true).is_empty());
        assert_eq!(app.audio_skip(false), vec![Effect::OpenMedia { path: "/sdcard/Music/first.WAV".into(), kind: Kind::Audio }]);
    }

    #[test]
    fn artwork_is_centered_without_stretching_and_has_a_placeholder() {
        let app = App::new(Screen::Files, W, H, PPD);
        let theme = app.theme();
        let area = cover_area(&theme, track(&theme));
        let mut canvas = Canvas::new(W, H);
        let (center_x, center_y) = area.centre();
        let centre = (center_y as usize * W as usize + center_x as usize) * 4;
        let outside = ((center_y - area.h * 0.4) as usize * W as usize + center_x as usize) * 4;
        let picture = crate::media::Frame::rgba((2, 1), [255, 0, 0, 255].repeat(2)).unwrap();
        draw_cover(&mut canvas, &theme, area, Some(&picture));
        assert_eq!(&canvas.data[centre..centre + 4], &[255, 0, 0, 255]);
        assert_eq!(&canvas.data[outside..outside + 4], &[0; 4]);
        draw_cover(&mut canvas, &theme, area, None);
        assert_ne!(&canvas.data[outside..outside + 4], &[0; 4]);
    }
}
