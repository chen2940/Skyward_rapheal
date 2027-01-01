//! Drawing: the page rendered a band at a time, and what the panel shows
//! composed from it, with the bar, the titles and what slides or fades
//! over the page.

use super::*;

fn track_rows(track: Rect) -> (u32, u32) {
    // Include the antialiased edge outside the nominal rounded track.
    ((track.y - 1.0).floor() as u32, (track.y + track.h + 1.0).ceil() as u32)
}

impl App {
    fn paint_clock_badges(&self, out: &mut Canvas, theme: &Theme, fonts: &Fonts) {
        let metrics = &theme.m;
        for (tab, rect) in self.clock_badges(theme) {
            let cy = rect.y + rect.h / 2.0;
            let text = duration_text(self.state.clock_tools.seconds(tab));
            let prefix = if tab == ClockTab::Stopwatch { "+" } else { "−" };
            out.fill_round_rect(rect.x, cy - metrics.dp(9.0), rect.w, metrics.dp(18.0), metrics.dp(9.0), theme.pal.card);
            out.text_center_in(&fonts.heading, &format!("{prefix} {text}"), rect.x + rect.w / 2.0, cy, metrics.dp(11.0), theme.pal.accent, rect.w - metrics.dp(4.0));
        }
    }

    /// What the status bar shows, its clock reading `clock`: the battery,
    /// the network joined, the data partition's lock, the partition layout,
    /// and the battery's temperature.
    pub fn bar<'a>(&self, clock: &'a str, info: &DeviceInfo) -> Bar<'a> {
        let battery = info.battery.as_ref();
        Bar {
            clock,
            battery: battery.map(|b| (b.level, b.charging().then_some(if b.quick { Bolt::Quick } else { Bolt::Charging }))),
            wlan: self.wlan_mark(),
            data: match self.state.data {
                Data::Erased => None,
                Data::Open | Data::Mounted => Some(true),
                Data::Closed | Data::Opening | Data::Failed(_) | Data::Locked { .. } => Some(false),
            },
            layout: self.state.raphael_layout.map(|dynamic| if dynamic { "D" } else { "S" }),
            temp: battery.and_then(|b| b.temp),
        }
    }

    /// Render the current page if what it shows has changed: the rows of
    /// it on screen, the rest as they come into view; or, where only some
    /// rows changed, those rows.
    pub fn frame(&mut self, f: &Fonts, info: &DeviceInfo) -> &Frame {
        self.render(f, info, self.w)
    }

    /// [`App::frame`], drawing of a page rendered anew only its columns
    /// from the left edge to `wide`.
    fn render(&mut self, f: &Fonts, info: &DeviceInfo, wide: u32) -> &Frame {
        if std::mem::take(&mut self.popup_stale) && self.frame.is_some() {
            let theme = self.theme();
            let cx = Ctx { t: &theme, f, info, state: &self.state, term: self.term.as_ref(), band: None };
            let popup = pages::popup(self.screen(), &cx);
            self.frame.as_mut().unwrap().popup = popup;
        }
        if self.frame.is_some() && !self.stale.is_empty() {
            let t = self.theme();
            let screen = self.screen();
            for rows in std::mem::take(&mut self.stale) {
                let band = Band { rows, cols: (0, self.cols) };
                let cx = Ctx { t: &t, f, info, state: &self.state, term: self.term.as_ref(), band: Some(band) };
                let fresh = pages::render(screen, &cx);
                let mut canvas = self.frame.take().expect("checked above").canvas;
                assert_eq!(canvas.h, fresh.canvas.h, "a page drawn again in part is as tall as it was");
                canvas.replace(&fresh.canvas);
                self.frame = Some(Frame { canvas, ..fresh });
            }
        }
        if self.frame.is_none() {
            let t = self.theme();
            let screen = self.screen();
            let first = self.top().1.max(0.0) as u32;
            let band = Band { rows: (first, first + self.h), cols: (0, wide.min(self.w)) };
            let cx = Ctx { t: &t, f, info, state: &self.state, term: self.term.as_ref(), band: Some(band) };
            let mut frame = pages::render(screen, &cx);
            // A page drawn in part across holds its rows whole, the columns
            // of them drawn on as they are needed.
            self.cols = frame.canvas.cols().end;
            if self.cols < self.w {
                let mut whole = Canvas::unfilled(self.w, frame.canvas.h, frame.canvas.held());
                whole.replace(&frame.canvas);
                frame.canvas = whole;
            }
            self.height = frame.height(&t);
            self.frame = Some(frame);
            self.clamp_scroll();
            if std::mem::take(&mut self.snap) {
                let (title, bar) = self.bar_wanted().expect("rendered above");
                self.title.jump(title);
                self.bar.jump(bar);
            }
        }
        self.frame.as_ref().expect("rendered above")
    }

    /// The current page rendered, all of it drawn.
    pub fn whole_frame(&mut self, f: &Fonts, info: &DeviceInfo) -> &Frame {
        let h = self.frame(f, info).canvas.h;
        self.draw_cols(f, info, self.w);
        self.draw_rows(f, info, 0.0, h as f32);
        self.frame.as_ref().expect("rendered above")
    }

    /// Draw a part of the current page not drawn yet: the rest of the
    /// columns of its rows drawn, then a band of rows below those or else
    /// above them, for a page at rest to have all of it drawn by the time
    /// it scrolls into view; that done, make the About page field's dither,
    /// for that page to open without making it. Whether any is left to do.
    pub fn draw_ahead(&mut self, f: &Fonts, info: &DeviceInfo) -> bool {
        let Some(frame) = &self.frame else { return false };
        let (held, h) = (frame.canvas.held(), frame.canvas.h);
        if self.cols < self.w {
            self.draw_cols(f, info, self.w);
        } else if held.end < h {
            self.draw_rows(f, info, held.end as f32, (held.end + 1) as f32);
        } else if held.start > 0 {
            self.draw_rows(f, info, (held.start - 1) as f32, held.start as f32);
        } else if self.dither.is_none() {
            self.dither = Some(glow::Dither::new(self.w as usize, self.h as usize));
        }
        self.cols < self.w || self.frame.as_ref().is_some_and(|fr| !fr.canvas.whole()) || self.dither.is_none()
    }

    /// Draw the columns of the current page's rows drawn from where they
    /// were drawn to, on to `wide`.
    fn draw_cols(&mut self, f: &Fonts, info: &DeviceInfo, wide: u32) {
        let wide = wide.min(self.w);
        let Some(frame) = &self.frame else { return };
        if self.cols >= wide {
            return;
        }
        let held = frame.canvas.held();
        let t = self.theme();
        let band = Band { rows: (held.start, held.end), cols: (self.cols, wide) };
        let cx = Ctx { t: &t, f, info, state: &self.state, term: self.term.as_ref(), band: Some(band) };
        let part = pages::render(self.screen(), &cx).canvas;
        self.frame.as_mut().expect("drawn above").canvas.replace(&part);
        self.cols = wide;
        self.layer = None;
    }

    /// Draw the rows `from..to` of the current page it has not drawn yet,
    /// a band at least a quarter of a screen tall at a time; the rows drawn
    /// are drawn across first.
    fn draw_rows(&mut self, f: &Fonts, info: &DeviceInfo, from: f32, to: f32) {
        let Some(frame) = &self.frame else { return };
        let h = frame.canvas.h;
        let (from, to) = ((from.max(0.0) as u32).min(h), (to.max(0.0).ceil() as u32).min(h));
        let held = frame.canvas.held();
        let least = self.h / 4;
        let mut bands = Vec::new();
        if from < held.start {
            bands.push((from.min(held.start.saturating_sub(least)), held.start));
        }
        if to > held.end {
            bands.push((held.end, to.max(held.end + least).min(h)));
        }
        if bands.is_empty() {
            return;
        }
        self.draw_cols(f, info, self.w);
        let t = self.theme();
        let screen = self.screen();
        for rows in bands {
            let band = Band { rows, cols: (0, self.w) };
            let cx = Ctx { t: &t, f, info, state: &self.state, term: self.term.as_ref(), band: Some(band) };
            let part = pages::render(screen, &cx).canvas;
            self.frame.as_mut().expect("drawn above").canvas.join(&part);
        }
        self.layer = None;
    }

    pub(super) fn max_scroll(&self) -> f32 {
        (self.height - self.h as f32).max(0.0)
    }

    fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        let top = self.top_mut();
        top.1 = top.1.clamp(0.0, max);
    }

    /// Draw what the panel shows now: the page, the charging screen over it
    /// while a cable has just gone in, both as dark as the content stands
    /// as the panel goes off or comes up.
    pub fn compose(&mut self, out: &mut Canvas, f: &Fonts, info: &DeviceInfo, clock: &str, now: u64) {
        self.track_base = false;
        let charge = self.charging.as_ref().map_or(0.0, |c| c.shown.level(now));
        if charge < 1.0 {
            if self.wake_locked {
                let theme = self.theme();
                let lang = self.state.lang;
                let center = out.w as f32 * 0.5;
                let height = out.h as f32;
                if let Some((_, wallpaper)) = &self.state.wallpaper {
                    crate::wallpaper::Backdrop::get(&mut self.wallpaper_backdrop, wallpaper, out, theme.pal.bg, theme.dark).copy_to(out);
                } else {
                    out.clear(theme.pal.bg);
                }
                widgets::status_marks(out, &theme, f, &self.bar(clock, info), theme.pal.status);
                let room = (out.w as f32 - theme.m.dp(40.0)).max(1.0);
                let size = out.fitting(&f.lock_clock, clock, theme.m.dp(90.0).min(height * 0.18), room);
                let clock_y = (height * 0.24).max(widgets::bar_bottom(&theme) + size * 0.5);
                out.text_center(&f.lock_clock, clock, center, clock_y, size, theme.pal.text);
                let date = fmt::lock_date(lang, self.state.now, self.state.zone());
                out.text_center_in(&f.heading, &date, center, clock_y + size * 0.5 + theme.m.dp(12.0),
                    theme.m.dp(18.0), theme.pal.text, room);
                out.text_center_in(&f.body, lang.pick(crate::texts::date::SWIPE_TO_UNLOCK), center,
                    height * 0.90 - self.unlock_hint_rise(now), theme.m.dp(16.0), theme.pal.text, room);
            } else if let Some(duration_ms) = self.state.clock_tools.completed_countdown {
                let theme = self.theme();
                let pressed = matches!(self.drag, Drag::CountdownDone);
                pages::countdown_done(out, &theme, f, self.state.lang, duration_ms, pressed);
                widgets::status_bar(out, &theme, f, &self.bar(clock, info), theme.pal.status);
            } else if let Some(frame) = self.movie_frame() {
                frame.fill_video(out);
                self.draw_movie_controls(out, f);
            } else {
                self.compose_page(out, f, info, clock, now);
                self.track_base = self.track_page_at_rest(now);
            }
        }
        if charge > 0.0 {
            self.compose_charging(out, f, info, charge, now);
        }
        out.dim(self.curtain.level(now));
    }

    fn track_page_at_rest(&self, now: u64) -> bool {
        !self.wake_locked && self.charging.is_none() && self.curtain.level(now) >= 1.0
            && self.turn.is_none() && self.morph.is_none() && self.toast.is_none()
            && self.cue.is_none() && !matches!(self.drag, Drag::Edge { .. })
            && self.row_press.is_none() && !self.keys && self.pressing().is_none()
            && !self.bar.moving(now) && !self.title.moving(now)
    }

    /// Rows of the retained panel canvas that can be replaced straight from
    /// the page, without overwriting anything drawn on top of it.
    pub fn track_damage(&self, now: u64) -> Option<Rect> {
        if self.dirty || self.aera_pixels_dirty || !self.track_base || !self.track_page_at_rest(now) {
            return None;
        }
        let (action, track) = match (self.knob, self.slider) {
            (Some((which, track)), None) => (Action::Confirm(which), track),
            (None, Some((which, track))) => (Action::Slider(which), track),
            _ => return None,
        };
        let frame = self.frame.as_ref()?;
        let shown = self.shown?;
        let theme = self.theme();
        if self.state.wallpaper.as_ref().is_some_and(|(_, wallpaper)| {
            self.wallpaper_backdrop.as_ref().is_none_or(|backdrop| !backdrop.matches(wallpaper, (self.w, self.h), frame.bg, theme.dark))
        })
            || shown.scroll != self.top().1 || shown.offset != (shown.scroll + self.overscroll(now)).round()
            || self.cols != self.w || frame.hero.is_some() || frame.pinned.is_some() || frame.fold.is_some()
            || frame.rows.is_some() || frame.caret.is_some() || frame.decrypt_progress.is_some() || self.screen() == Screen::Aera
            || frame.hits.iter().all(|hit| hit.action != action || hit.rect != track)
        {
            return None;
        }
        let (first, end) = track_rows(track);
        let top = first as f32 - shown.offset;
        let bottom = end as f32 - shown.offset;
        let dock_top = self.h - frame.dock.as_ref().map_or(0, |d| d.canvas.h);
        let held = frame.canvas.held();
        // Keep clear of the fixed header/mask and the scrolling title's ink.
        let header = widgets::bar_bottom(&theme) + theme.m.dp(20.0);
        let big_title = theme.m.title_top + theme.m.title_px * 1.4 + theme.m.dp(14.0) + 2.0 - shown.offset;
        if first < held.start || end > held.end || top < header.max(big_title) || bottom > dock_top as f32 {
            return None;
        }
        Some(Rect::new(0.0, top, self.w as f32, bottom - top))
    }

    /// Apply damage computed against this same canvas before `take_dirty`.
    pub fn paint_track_damage(&mut self, out: &mut Canvas, f: &Fonts, damage: Rect) {
        let track = self.knob.map(|(_, track)| track).or_else(|| self.slider.map(|(_, track)| track))
            .expect("pending track update");
        self.paint_tracks(&self.theme(), f);
        let frame = self.frame.as_ref().expect("the track's page");
        let (first, end) = track_rows(track);
        if self.state.wallpaper.is_some() {
            self.wallpaper_backdrop
                .as_ref()
                .expect("a composed wallpaper page")
                .compose_rows(out, &frame.canvas, first as i32, end as i32, damage.y as i32);
        } else {
            out.put_rows(&frame.canvas, first as i32, end as i32, damage.y as i32);
        }
    }

    fn paint_tracks(&mut self, t: &Theme, f: &Fonts) {
        if let Some((which, track)) = self.knob.take() {
            self.paint_knob(t, f, which, track);
        }
        if let Some((which, track)) = self.slider.take() {
            self.paint_slider(t, which, track);
        }
    }

    pub fn draw_startup(out: &mut Canvas, fonts: &Fonts, density: f32) {
        Self::draw_startup_with(out, fonts, density, None);
    }

    pub fn draw_startup_with(out: &mut Canvas, _fonts: &Fonts, _density: f32, custom: Option<&crate::wallpaper::Wallpaper>) {
        if let Some(wallpaper) = custom {
            wallpaper.draw_cover(out);
            return;
        }
        crate::media::Frame::decode(include_bytes!("../../../../assets/startup-r6.jpg"), (out.w, out.h))
            .expect("decode the embedded startup poster")
            .fill_video(out);
    }

    /// The charging screen, `level` of the way over the page drawn on `out`.
    fn compose_charging(&mut self, out: &mut Canvas, f: &Fonts, info: &DeviceInfo, level: f32, now: u64) {
        let battery = info.battery.as_ref().expect("a cable went in on a phone whose battery is read");
        let (t, lang) = (self.theme(), self.state.lang);
        if !self.charge_art.as_ref().is_some_and(|a| a.shows(lang, battery)) {
            self.charge_art = Some(charge::Art::new(f, &t.m, lang, battery).expect("the screens' face takes the charging screen's weight"));
        }
        let since = self.charging.as_ref().map_or(now, |c| c.since);
        let dither = self.dither.get_or_insert_with(|| glow::Dither::new(out.w as usize, out.h as usize));
        let art = self.charge_art.as_ref().expect("drawn above");
        if level >= 1.0 {
            charge::draw(out, art, &t.m, battery.level, now.saturating_sub(since), dither);
        } else {
            let screen = self.charge_canvas.get_or_insert_with(|| Canvas::new(out.w, out.h));
            charge::draw(screen, art, &t.m, battery.level, now.saturating_sub(since), dither);
            out.lay(screen, 0, 0, level);
        }
    }

    /// The visible part of the page, pulled past an end if it is, its large
    /// title fading as it scrolls, the bar and its title over a scrolled
    /// page, the `<`, the page sliding in or out over or under the page
    /// left, the status bar, any message, and the back cue while a swipe
    /// from an edge is under way.
    fn compose_page(&mut self, out: &mut Canvas, f: &Fonts, info: &DeviceInfo, clock: &str, now: u64) {
        // A page opened is drawn from its left edge as it slides in.
        let opening = self.turn.as_ref().is_some_and(|t| !t.back);
        let row_press = self.row_press;
        let frame = self.render(f, info, if opening { 0 } else { self.w });
        if row_press.is_some_and(|press| !frame.hits.contains(&press.hit)) {
            self.row_press = None;
            self.row_art = None;
        }
        let screen = self.screen();
        let scroll = self.top().1;
        let offset = (scroll + self.overscroll(now)).round();
        let caret_on = match self.frame.as_ref().is_some_and(|fr| fr.caret.is_some()) {
            true => self.caret_up(screen, now),
            false => {
                self.blink = None;
                self.caret_shown = false;
                false
            }
        };
        if let Some(m) = &self.morph {
            if !m.at(now).1 {
                return self.compose_morph(out, f, info, clock, now, caret_on);
            }
            self.morph = None;
        }
        let t = self.theme();
        if self.toast.as_ref().is_some_and(|m| now >= m.1) {
            self.toast = None;
        }
        let title = &self.frame.as_ref().expect("rendered above").title;
        if self.titles.as_ref().is_none_or(|((name, dark), _, _)| name != title || *dark != self.state.dark) {
            self.titles = Some(((title.clone(), self.state.dark), Blurs::new(widgets::big_title(&t, f, title)), Blurs::new(widgets::small_title(&t, f, title))));
        }
        if let Some(fold) = self.frame.as_ref().and_then(|fr| fr.fold) {
            let key = (fold.hint, self.state.dark);
            if self.search_words.as_ref().is_none_or(|(k, _)| *k != key) {
                self.search_words = Some((key, widgets::search_words(&t, f, fold.bar, fold.hint)));
            }
        }
        if self.chip.as_ref().is_none_or(|c| c.0 != t.dark) {
            let (art, x, y) = widgets::back_chip(&t);
            self.chip = Some((t.dark, art, x, y));
        }
        let button = self.frame.as_ref().is_some_and(|fr| fr.button.is_some());
        if button && self.button_chip.as_ref().is_none_or(|c| c.0 != t.dark) {
            let (art, x, y) = widgets::button_chip(&t);
            self.button_chip = Some((t.dark, art, x, y));
        }
        let slide = self.slid(now);
        let hidden = matches!((slide, &self.turn), (Some((at, _, _)), Some(turn)) if !turn.back && at >= self.w as i32);
        if !hidden && self.frame.as_ref().is_some_and(|fr| fr.hero.is_none()) {
            // What of the page is on screen, drawn if it has not been yet.
            // While it slides in, that is its columns come in, and a
            // quarter of the screen more each frame, so it is drawn across
            // early in the slide; all of it once a row of it is held.
            let wide = match (slide, &self.turn) {
                // The wallpaper compositor works across the viewport. Once
                // the page is visible, finish its columns so the composed
                // layer can be reused for the rest of the transition.
                (Some((at, _, _)), Some(turn)) if !turn.back && self.row_press.is_none() && self.state.wallpaper.is_none() => {
                    (self.w - at.clamp(0, self.w as i32) as u32).max(self.cols + self.w / 4)
                }
                _ => self.w,
            };
            self.draw_cols(f, info, wide);
            self.draw_rows(f, info, offset, offset + self.h as f32);
        }
        self.paint_tracks(&t, f);
        // The row a finger holds, drawn once more as held down when it
        // starts darkening, and only that row: a finger that moves on
        // before then never waits for it.
        if !hidden && let (Some(press), None) = (self.row_press.filter(|p| now >= p.rise), &self.row_art) {
            let page = &self.frame.as_ref().expect("rendered above").canvas;
            let (x, y, w, h) = row_part(press.hit.rect, page);
            let pressed = t.pressed();
            let band = Band { rows: (y, y + h), cols: (x, x + w) };
            let cx = Ctx { t: &pressed, f, info, state: &self.state, term: self.term.as_ref(), band: Some(band) };
            let down = pages::render(screen, &cx).canvas;
            assert_eq!((down.w, down.h), (page.w, page.h), "a page held down is laid out as it was");
            self.row_art = Some((page.crop(x, y, w, h), down.crop(x, y, w, h)));
        }
        let view = View {
            scroll,
            offset,
            bar: self.bar.level(now),
            title: self.title.level(now),
            light: self.light(offset),
            caret: caret_on,
            row: self.row_press.map_or(0.0, |p| p.level(now)),
            pressing: self.pressing(),
        };
        let still = self.frame.as_ref().is_some_and(|fr| fr.hero.is_none() || scroll >= t.m.dp(ABOUT_FIELD_DP));
        match slide {
            Some((at, shift, dim)) => {
                // The page shown is drawn on its own canvas, once for as
                // long as it shows the same, and slid from there with the
                // page left.
                // A page opened shows nothing of itself until its edge comes
                // in from the right: the page left alone shows.
                let back = self.turn.as_ref().expect("sliding").back;
                if hidden {
                    let left = &self.turn.as_ref().expect("sliding").left;
                    out.slide(left, left, at, shift, dim, self.corners);
                } else {
                    let page = match self.layer.take() {
                        Some((shown, c)) if still && shown == view => c,
                        kept => {
                            let mut c = kept.map(|(_, c)| c).unwrap_or_else(|| Canvas::new(out.w, out.h));
                            self.paint_page(&mut c, &t, Some((f, info)), &view);
                            c
                        }
                    };
                    let turn = self.turn.as_ref().expect("sliding");
                    let (front, behind) = if back { (&turn.left, &page) } else { (&page, &turn.left) };
                    out.slide(front, behind, at, shift, dim, self.corners);
                    self.layer = Some((view, page));
                }
            }
            None => {
                match self.layer.take() {
                    Some((shown, page)) if still && shown == view => out.put(&page, 0),
                    _ => self.paint_page(out, &t, Some((f, info)), &view),
                }
            }
        }
        self.shown = (!hidden).then_some(view);

        if slide.is_none() && let Some(track) = self.frame.as_ref().and_then(|frame| frame.decrypt_progress) {
            let y = track.y - offset;
            if y >= t.m.status_cy + t.m.status_px && y + track.h <= out.h as f32 {
                widgets::indeterminate_bar(out, &t, Rect { y, ..track }, now);
            }
        }
        if !self.retro_fullscreen() {
            widgets::status_bar(out, &t, f, &self.bar(clock, info), t.pal.status);
            self.paint_clock_badges(out, &t, f);
        }
        if let Some((text, _)) = &self.toast {
            widgets::toast(out, &t, f, text);
        }
        match self.drag {
            Drag::Edge { start, from_left, armed, x, cy } => {
                let travel = if from_left { x - start } else { start - x };
                widgets::back_cue(out, &t, from_left, cy, widgets::back_cue_depth(&t, travel), armed);
            }
            _ => {
                if let Some((from_left, cy, s)) = self.cue {
                    widgets::back_cue(out, &t, from_left, cy, s.at(now).0.max(0.0), false);
                }
            }
        }
    }

    /// Draw the page shown as `view` has it: all of it but the status bar,
    /// any message and the back cue, which lie over every page. Rows of its
    /// long list come into view are drawn with `fresh`; a page drawn again
    /// as it last showed has them drawn already.
    pub(super) fn paint_page(&mut self, out: &mut Canvas, t: &Theme, fresh: Option<(&Fonts, &DeviceInfo)>, view: &View) {
        let m = t.m;
        let screen = self.screen();
        let (scroll, offset, pressing) = (view.scroll, view.offset, view.pressing);
        // The light goes over its control, in the part of the screen the
        // control is drawn in, under whatever is laid over that part.
        let shine = |out: &mut Canvas, part: Group| {
            if let Some((g, r, radius, tint)) = view.light
                && g == part
            {
                out.fill_round_rect(r.x, r.y, r.w, r.h, radius, tint);
            }
        };
        let frame = self.frame.as_ref().expect("a page is drawn from its frame");
        let backdrop = self.state.wallpaper.as_ref().filter(|_| frame.hero.is_none() && !self.retro_fullscreen()).map(|(_, wallpaper)| {
            crate::wallpaper::Backdrop::get(&mut self.wallpaper_backdrop, wallpaper, out, frame.bg, t.dark)
        });
        let strip = frame.pinned.as_ref().map(|pinned| (pinned, pinned_top(t, pinned, offset).round()));
        let wallpaper_strip = strip.filter(|_| backdrop.is_some());
        let (_, big, small) = self.titles.as_mut().expect("a page's titles are drawn with it");
        // The row a finger holds darkens as part of the page, under what is
        // laid over the page.
        let press_row = |out: &mut Canvas| {
            if let (Some(press), Some((was, is))) = (self.row_press, &self.row_art) {
                let (x, y, _, _) = row_part(press.hit.rect, &frame.canvas);
                out.relay(was, is, x as i32, y as i32 - offset as i32, view.row);
            }
        };

        if let Some(art) = &frame.hero {
            // The field fills the screen and fades as the page scrolls; the
            // cards scroll over it. The version and the author's line fade
            // and shrink away first, then the wordmark.
            let glow = self.glow.get_or_insert_with(|| GlowClock::new(t.hero.glow, 0));
            let fade = (1.0 - scroll / m.dp(ABOUT_FIELD_DP)).clamp(0.0, 1.0);
            let top = (widgets::bar_bottom(t) + m.dp(ABOUT_FIELD_DP)) / m.h as f32;
            let layer = glow::Layer { canvas: &frame.canvas, runs: &art.runs, offset: offset as isize };
            let field = (fade > 0.0).then(|| glow::sample(glow, out.w as usize, out.h as usize, FIELD_CELL, top, t.pal.bg, fade));
            if let Some(field) = &field {
                let dither = self.dither.get_or_insert_with(|| glow::Dither::new(out.w as usize, out.h as usize));
                glow::paint(out, field, fade, &layer, dither);
            } else {
                glow::paint_flat(out, t.pal.bg, &layer);
            }
            press_row(out);
            let range = m.dp(ABOUT_LOGO_DP) - widgets::bar_bottom(t);
            let v = (scroll / range).clamp(0.0, 1.0);
            art.version.draw_scaled(out, 0.0, 0.0, 1.0 - 0.1 * v, t.hero.version, 1.0 - v);
            art.author.draw_scaled(out, 0.0, 0.0, 1.0 - 0.1 * v, t.hero.version, 1.0 - v);
            if let Some(contributor) = &art.contributor {
                contributor.draw_scaled(out, 0.0, 0.0, 1.0 - 0.1 * v, t.hero.version, 1.0 - v);
            }
            let l = ((scroll - range) / m.dp(ABOUT_LOGO_FADE_DP)).clamp(0.0, 1.0);
            if let Some(field) = &field {
                let dither = self.dither.as_ref().expect("the field was dithered above");
                glow::ink_wordmark(out, field, &glow.look().ink, &art.wordmark, 1.0 - 0.1 * l, 1.0 - l, fade, dither);
            }
        } else {
            // The page rows on screen above a long list's rows, those rows,
            // and the page colour past the ends; every pixel is written
            // once.
            let h = out.h as f32;
            let clip_top = wallpaper_strip.map_or(0.0, |(pinned, top)| (top + pinned.canvas.h as f32).clamp(0.0, h));
            let span = frame.rows.as_ref().map(|rows| ((rows.edges[0] - offset).clamp(clip_top, h), (rows.bottom() - offset).clamp(clip_top, h)));
            let (list_top, list_end) = span.unwrap_or((h, h));
            let first = (-offset).clamp(clip_top, h) as usize;
            let last = (frame.canvas.h as f32 - offset).clamp(first as f32, list_top) as usize;
            let fused = backdrop.filter(|_| self.row_press.is_none());
            if let Some(backdrop) = fused {
                if first < last {
                    let from = offset as i32 + first as i32;
                    backdrop.compose_rows(out, &frame.canvas, from, from + (last - first) as i32, first as i32);
                }
                backdrop.fill_rect_rows(out, 0.0, first as f32, frame.bg);
                backdrop.fill_rect_rows(out, last as f32, list_top - last as f32, frame.bg);
                let below = list_end.max(last as f32);
                backdrop.fill_rect_rows(out, below, h - below, frame.bg);
            } else {
                if first < last {
                    let from = offset as i32 + first as i32;
                    out.put_rows(&frame.canvas, from, from + (last - first) as i32, first as i32);
                }
                out.fill_rect(0.0, 0.0, out.w as f32, first as f32, frame.bg);
                out.fill_rect(0.0, last as f32, out.w as f32, list_top - last as f32, frame.bg);
                let below = list_end.max(last as f32);
                out.fill_rect(0.0, below, out.w as f32, h - below, frame.bg);
            }
            if let Some(rows) = &frame.rows {
                // A long list's rows on screen, each drawn when it first
                // shows. Those more than half a screen away are let go, and
                // their canvases drawn over again for the rows coming in, as
                // a list view recycles its rows.
                let near = rows.within(offset - h * NEAR_SCREENS, offset + h * (1.0 + NEAR_SCREENS));
                self.spare.extend(self.drawn.extract_if(.., |(i, _)| !near.contains(i)).map(|(_, c)| c));
                for i in rows.within(offset + clip_top, offset + h) {
                    let k = match self.drawn.iter().position(|(j, _)| *j == i) {
                        Some(k) => k,
                        None => {
                            let (f, info) = fresh.expect("a page drawn again as it last showed has its rows in view drawn");
                            let mut c = self.spare.pop().unwrap_or_else(|| Canvas::new(out.w, 0));
                            c.resize((rows.edges[i + 1] - rows.edges[i]) as u32);
                            let cx = Ctx { t, f, info, state: &self.state, term: self.term.as_ref(), band: None };
                            pages::row(screen, &cx, i, &mut c);
                            self.drawn.push((i, c));
                            self.drawn.len() - 1
                        }
                    };
                    let row = &self.drawn[k].1;
                    let top = (rows.edges[i] - offset) as i32;
                    let from = (clip_top as i32 - top).max(0);
                    if let Some(backdrop) = fused {
                        backdrop.compose_rows(out, row, from, row.h as i32, top + from);
                    } else {
                        out.put_rows(row, from, row.h as i32, top + from);
                    }
                }
            } else {
                // Off a long list, its rows' canvases are not kept.
                self.spare.clear();
            }
            if fused.is_none() {
                press_row(out);
                if let Some(backdrop) = backdrop {
                    backdrop.paint(out);
                }
            }
            if screen == Screen::Aera
                && let Some(browser) = &self.state.aera_browser
                && !browser.manager
                && let Some(pixels) = &browser.frame
            {
                let bounds = browser.viewport(t);
                let clip = browser.visible_viewport(t);
                pixels.draw(out, Rect { y: bounds.y - offset, ..bounds }, Rect { y: clip.y - offset, ..clip });
            }
            if let Some(fold) = &frame.fold {
                let (_, words) = self.search_words.as_ref().expect("a folding search bar's words are made with its page");
                fold.draw(out, t, words, offset);
            }
            if frame.header {
                let level = (1.0 - frame.title_lift(scroll) / m.dp(TITLE_FADE_DP)).clamp(0.0, 1.0);
                draw_faded(out, big, 0.0, -frame.title_lift(offset), t.pal.text, level, (1.0 - level) * m.dp(TITLE_BLUR_DP));
            }
        }
        // The search page's round button and the home page's search bar
        // darken at once under a finger.
        if let Some(a) = pressing.filter(|a| matches!(a, Action::CloseSearch | Action::Open(Screen::Search))) {
            let r = frame.hits.iter().find(|h| h.action == a).expect("a button held down is on its page").rect;
            match frame.shown(r, offset) {
                Some(r) if a == Action::CloseSearch => widgets::cancel_held(out, t, r),
                Some(r) => widgets::search_bar_held(out, t, r),
                None => {}
            }
        }
        if let Some(caret) = frame.caret.as_ref().filter(|_| view.caret) {
            out.lay(&caret.art, caret.x, caret.y - offset as i32, 1.0);
        }
        let bar = if screen == Screen::Aera && self.state.aera_browser.is_some() { 0.0 } else { view.bar };
        shine(out, Group::Page);
        if bar > 0.0 {
            match (strip, wallpaper_strip) {
                (_, Some((_, top))) if matches!(screen, Screen::Files | Screen::Choose(_)) => {
                    widgets::file_title_mask(out, t, frame.bg, bar, top);
                }
                (_, Some(_)) => {}
                // The strip under the bar is veiled with it, and the list
                // thins out below the strip.
                (Some((p, top)), None) => widgets::strip_mask(out, t, frame.bg, bar, top, top + p.canvas.h as f32),
                (None, None) => {
                    let stops = if frame.hero.is_some() { &widgets::ABOUT_BAR_MASK[..] } else { &widgets::BAR_MASK[..] };
                    widgets::bar_mask(out, t, stops, frame.bg, bar);
                }
            }
        }
        if let Some((p, top)) = strip {
            if let Some(backdrop) = backdrop {
                backdrop.compose_at(out, &p.canvas, top as i32);
            } else {
                out.put(&p.canvas, top as i32);
            }
            shine(out, Group::Strip);
        }
        if let Some(d) = &frame.dock {
            if let Some(backdrop) = backdrop {
                backdrop.compose_at(out, &d.canvas, (out.h - d.canvas.h) as i32);
            } else {
                out.put(&d.canvas, (out.h - d.canvas.h) as i32);
            }
            shine(out, Group::Dock);
        }
        if frame.back {
            let (_, chip, x, y) = self.chip.as_ref().expect("a page's `<` is drawn with it");
            out.lay(chip, *x, *y, bar);
            if pressing == Some(Action::Back) {
                widgets::back_held(out, t);
            } else {
                widgets::back_arrow(out, t, t.pal.text);
            }
        }
        if let Some((glyph, action)) = frame.button {
            let (_, chip, x, y) = self.button_chip.as_ref().expect("a page's round button is drawn with its chip");
            out.lay(chip, *x, *y, bar);
            if pressing == Some(action) {
                widgets::button_held(out, t, glyph);
            } else {
                widgets::button_glyph(out, t, glyph, t.pal.text);
            }
        }
        if frame.back || frame.button.is_some() {
            shine(out, Group::Fixed);
        }
        if screen == Screen::Media && let Some(media) = &self.state.media
            && media.kind == crate::media::Kind::Image && let Some(frame) = &media.frame
        {
            media.photo.draw(frame, out, crate::media::Photo::viewport(t));
        }
        let level = view.title;
        let blur = if frame.hero.is_some() { 0.0 } else { (1.0 - level) * m.dp(TITLE_BLUR_DP) };
        draw_faded(out, small, 0.0, 0.0, t.pal.text, level, blur);
        if let Some(popup) = &frame.popup {
            out.lay(&popup.canvas, popup.x, popup.y, 1.0);
            shine(out, Group::Popup);
        }
    }

    /// Where a page sliding in over the page left, or the page left
    /// sliding off, stands at `now`: how many pixels from the left edge the
    /// page in front stands, how many left of where it rests the page
    /// behind, and how dark that is; nothing once the slide is over. See
    /// [`Turn`].
    fn slid(&mut self, now: u64) -> Option<(i32, i32, f32)> {
        let turn = self.turn.as_mut()?;
        let spring = *turn.spring.get_or_insert_with(|| {
            if turn.back {
                Spring::new(now, -1000.0, 0.0, BACK_PERIOD)
            } else {
                Spring::new(now, 1000.0, -OPEN_SPEED * 1000.0, OPEN_PERIOD)
            }
        });
        let (x, done) = spring.at(now);
        if done {
            self.backdrop = self.turn.take().map(|t| t.left);
            return None;
        }
        // Where the page in front stands, in screen widths from the left
        // edge.
        let along = if turn.back { 1.0 + x / 1000.0 } else { x / 1000.0 };
        let w = self.w as f32;
        Some(((along * w).round() as i32, (BEHIND_SHIFT * w * (1.0 - along)).round() as i32, BEHIND_DIM * (1.0 - along)))
    }

    /// Whether the cursor of the text field on `screen` shows at `now`: it
    /// comes up whole on each page it shows on and at each edit, then
    /// blinks.
    fn caret_up(&mut self, screen: Screen, now: u64) -> bool {
        let key = (screen, self.edits);
        if self.blink.is_none_or(|(s, e, _)| (s, e) != key) {
            self.blink = Some((screen, self.edits, now));
        }
        self.caret_shown = self.blink_at(now).is_some_and(|(on, _)| on);
        self.caret_shown
    }

    /// Draw the search bar on its way between the home page and the search
    /// page; see [`Morph`].
    fn compose_morph(&mut self, out: &mut Canvas, f: &Fonts, info: &DeviceInfo, clock: &str, now: u64, caret_on: bool) {
        let t = self.theme();
        let m = t.m;
        let mut morph = self.morph.take().expect("composing it");
        let (q, _) = morph.at(now);
        let (field, _) = widgets::search_layout(&t);
        let home = Rect::new(m.margin, m.content_top - morph.scroll, m.w as f32 - m.margin * 2.0, m.search_h);
        let along = |a: f32, b: f32| a + (b - a) * q;
        let bar = Rect::new(m.margin, along(home.y, field.y), along(home.w, field.w), m.search_h);
        let rise = bar.y - home.y;
        if !morph.into {
            // The home page's rows coming down with its bar.
            self.draw_rows(f, info, morph.scroll - rise, morph.scroll - rise + m.h as f32);
        }
        let frame = self.frame.as_ref().expect("rendered above");
        out.fill_rect(0.0, 0.0, out.w as f32, out.h as f32, frame.bg);
        if morph.into {
            // The search page's keyboard and what it shows under its
            // field, from its frame; that comes in once the bar is nearly
            // there.
            let (_, keys_top) = *morph.keyboard.get_or_insert_with(|| keyboard_strip(&t, frame));
            let (body, top) = morph.body.get_or_insert_with(|| {
                let top = (field.y + field.h).ceil() as i32;
                let mut body = Canvas::new(frame.canvas.w, (keys_top - top).max(0) as u32);
                body.put_rows(&frame.canvas, top, keys_top, 0);
                (body, top)
            });
            let (delay, span) = MORPH_BODY_MS;
            out.lay(body, 0, *top, (now.saturating_sub(morph.start + delay) as f32 / span as f32).min(1.0));
        } else {
            // The home page under its bar comes down with it.
            let below = m.content_top + m.search_h;
            out.put_rows(&frame.canvas, below.floor() as i32, frame.canvas.h as i32, (below - morph.scroll + rise).floor() as i32);
        }
        if let Some((_, wallpaper)) = &self.state.wallpaper {
            crate::wallpaper::Backdrop::get(&mut self.wallpaper_backdrop, wallpaper, out, frame.bg, t.dark).paint(out);
        }
        let title = morph.title.get_or_insert_with(|| Blurs::new(widgets::big_title(&t, f, pages::HOME_TITLE)));
        let level = (1.0 - q / MORPH_TITLE_GONE).clamp(0.0, 1.0);
        draw_faded(out, title, 0.0, rise - morph.scroll, t.pal.text, level, (1.0 - level) * m.dp(TITLE_BLUR_DP));
        if let Some((keys, top)) = &morph.keyboard {
            out.put(keys, (*top as f32 + (1.0 - q) * keys.h as f32).round() as i32);
        }
        widgets::search_capsule(out, &t, f, bar, self.state.lang.pick(texts::search::HINT));
        // The cursor shows from the start, going up with the field.
        if let Some(caret) = frame.caret.as_ref().filter(|_| morph.into && caret_on) {
            out.lay(&caret.art, caret.x, caret.y + (bar.y - field.y).round() as i32, 1.0);
        }
        let (disc, cross) = morph.cancel.get_or_insert_with(|| {
            let (disc, cross) = widgets::cancel_art(&t);
            (Blurs::new(disc), Blurs::new(cross))
        });
        let shown = ((q - MORPH_CANCEL.0) / (MORPH_CANCEL.1 - MORPH_CANCEL.0)).clamp(0.0, 1.0);
        let blur = (1.0 - shown) * m.dp(MORPH_CANCEL_BLUR_DP);
        draw_faded(out, disc, 0.0, 0.0, t.pal.search, shown, blur);
        draw_faded(out, cross, 0.0, 0.0, t.pal.text, shown, blur);
        self.morph = Some(morph);
        widgets::status_bar(out, &t, f, &self.bar(clock, info), t.pal.status);
        self.paint_clock_badges(out, &t, f);
        if let Some((text, _)) = &self.toast {
            widgets::toast(out, &t, f, text);
        }
    }

    /// Put the page back where it rests, for a page just opened or returned
    /// to; its first frame shows the bar as its scroll has it.
    pub(super) fn settle_page(&mut self) {
        self.height = 0.0;
        self.fling = None;
        self.glide = None;
        self.pull = 0.0;
        self.bounce = None;
        self.seek = None;
        self.adjusting = false;
        self.titles = None;
        self.glow = None;
        self.glow_next = None;
        self.row_press = None;
        self.row_art = None;
        let hero = self.screen() == Screen::About;
        self.title = title_fade(hero);
        self.bar = bar_fade(hero);
        self.snap = true;
    }

    /// Show the user what the runtime has to say about work it was asked
    /// to do.
    pub fn report(&mut self, text: &str, now: u64) {
        self.say(text, now);
    }

    /// The screenshot [`Effect::Screenshot`] asked for went where `saved`
    /// says, or did not, as the system says why.
    pub fn screenshot_saved(&mut self, saved: Result<Shot, String>, now: u64) {
        let l = self.state.lang;
        let text = match saved {
            Ok(Shot::Album) => l.pick(fmt::SCREENSHOT_SAVED).to_string(),
            Ok(Shot::Held) => l.pick(fmt::SCREENSHOT_HELD).to_string(),
            Err(why) => fmt::screenshot_failed(l, &why),
        };
        self.say(&text, now);
    }

    /// The screenshots held while the owner's storage was closed did not go
    /// into the gallery's once it opened, as the system says why.
    pub fn screenshots_not_kept(&mut self, why: &str, now: u64) {
        self.say(&fmt::screenshots_not_kept(self.state.lang, why), now);
    }

    /// File transfer could not be turned on or off as the switch says: it
    /// shows how it stands, and why.
    pub fn file_transfer_failed(&mut self, on: bool, why: &str, now: u64) {
        self.state.file_transfer = on;
        self.refresh();
        self.say(why, now);
    }

    pub fn wifi_transfer_started(&mut self, port: u16) {
        if self.state.wifi_transfer_port != port {
            self.state.wifi_transfer_port = port;
            self.refresh();
        }
    }

    pub fn wifi_transfer_failed(&mut self, on: bool, why: &str, now: u64) {
        self.state.wifi_transfer = on;
        self.refresh();
        self.say(why, now);
    }

    fn finish_picture_selection(&mut self, target: PictureTarget) {
        if self.screen() == Screen::Media && self.state.picture_target == Some(target)
            && let Some(index) = self.stack.iter().rposition(|&(screen, ..)| screen == Screen::Wallpaper)
        {
            self.leave(true);
            self.stack.truncate(index + 1);
            self.state.picture_target = None;
            self.state.media = None;
            self.settle_page();
        }
    }

    pub fn wallpaper_applied(&mut self, result: Result<Option<(String, crate::wallpaper::Wallpaper)>, String>, now: u64) {
        match result {
            Ok(wallpaper) => {
                self.finish_picture_selection(PictureTarget::Wallpaper);
                self.state.wallpaper = wallpaper;
                self.wallpaper_backdrop = None;
                self.refresh();
            }
            Err(why) => self.say(&format!("{}: {why}", self.state.lang.pick(crate::texts::ext::WALLPAPER_FAILED)), now),
        }
    }

    pub fn splash_applied(&mut self, result: Result<Option<String>, String>, now: u64) {
        match result {
            Ok(splash) => {
                self.finish_picture_selection(PictureTarget::Splash);
                let set = splash.is_some();
                self.state.splash = splash;
                self.refresh();
                self.say(self.state.lang.pick(if set { crate::texts::ext::SPLASH_SET_OK } else { crate::texts::ext::SPLASH_RESTORED }), now);
            }
            Err(why) => self.say(&format!("{}: {why}", self.state.lang.pick(crate::texts::ext::SPLASH_FAILED)), now),
        }
    }

    pub(super) fn say(&mut self, text: &str, now: u64) {
        self.toast = Some((text.to_string(), now + TOAST_MS));
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::testing::*;
    use skyward_info::Charge;

    #[test]
    fn brightness_track_damage_matches_a_fresh_page() {
        let (f, i) = (fonts(), info());
        let (w, h, ppd) = (480, 1040, 1.25);
        let wallpaper = crate::wallpaper::Wallpaper::decode(include_bytes!("../../../../assets/hero.jpg"), (w, h)).unwrap();
        for (dark, photo) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut app = App::new(Screen::Settings, w, h, ppd);
            app.state.dark = dark;
            if photo {
                app.wallpaper_applied(Ok(Some(("photo.jpg".into(), wallpaper.clone()))), 0);
            }
            let action = Action::Slider(Slider::Brightness);
            let track = app.frame(&f, &i).hits.iter().find(|hit| hit.action == action).unwrap().rect;
            let mut panel = Canvas::new(w, h);
            app.take_dirty();
            app.compose(&mut panel, &f, &i, "12:00", 1000);
            let y = track.centre().1;
            app.touch(Touch::Down(track.centre().0, y), &f, 1001);
            app.touch(Touch::Move(track.x + track.w * 0.8, y), &f, 1002);
            app.touch(Touch::Move(track.x + track.w * 0.3, y), &f, 1003);
            assert!((app.state.brightness - 0.3).abs() < 0.001);
            let band = app.track_damage(1004).expect("only brightness changed");
            assert!(band.h < h as f32 / 10.0);
            assert!(app.take_dirty());
            app.paint_track_damage(&mut panel, &f, band);
            assert!(!app.take_dirty());

            app.refresh();
            let mut full = Canvas::new(w, h);
            app.compose(&mut full, &f, &i, "12:00", 1004);
            assert!(panel.data == full.data, "partial draw differs (dark={dark}, photo={photo})");
        }
    }

    #[test]
    fn about_field_repaints_only_at_its_frame_deadline_while_visible() {
        let mut app = App::new(Screen::About, 480, 1040, 1.25);
        app.tick(100);
        assert!(app.take_dirty());
        assert_eq!(app.deadline(101), Some(100 + ABOUT_FIELD_FRAME_MS));
        app.tick(101);
        assert!(!app.take_dirty());
        app.tick(100 + ABOUT_FIELD_FRAME_MS);
        assert!(app.take_dirty());
        app.top_mut().1 = app.theme().m.dp(ABOUT_FIELD_DP);
        app.tick(200);
        assert!(!app.take_dirty());
        assert!(app.glow_next.is_none());
        app.top_mut().1 = 0.0;
        app.wake_locked = true;
        app.tick(210);
        assert!(app.glow_next.is_none());
    }

    #[test]
    fn wallpaper_module_slider_damage_matches_full_composition_and_preserves_confirmation() {
        let (f, i) = (fonts(), info());
        let (w, h, ppd) = (480, 1040, 1.25);
        let wallpaper = crate::wallpaper::Wallpaper::decode(include_bytes!("../../../../assets/hero.jpg"), (w, h)).unwrap();
        let which = Confirm::RemoveRootModule;
        for dark in [false, true] {
            let mut app = App::new(Screen::RootModule, w, h, ppd);
            app.state.dark = dark;
            app.state.raphael_boot_switch = true;
            app.state.data = Data::Open;
            app.state.root.modules = Some(vec![RootModule {
                id: "sample".into(), title: "Sample module".into(),
                version: String::new(), author: String::new(),
                description: "Status: running.  ".repeat(220),
                disabled: false, pending_removal: false, invalid_markers: false, staged: false, skip_mount: false,
            }]);
            app.state.root.selected_module = Some("sample".into());
            app.wallpaper_applied(Ok(Some(("photo.jpg".into(), wallpaper.clone()))), 0);
            let track = app.frame(&f, &i).hits.iter().find(|hit| hit.action == Action::Confirm(which)).unwrap().rect;
            let scroll = app.max_scroll();
            assert!(scroll > 0.0);
            app.top_mut().1 = scroll;
            app.follow_scroll(0);
            let mut panel = Canvas::new(w, h);
            assert!(app.take_dirty());
            app.compose(&mut panel, &f, &i, "12:00", 1000);
            let start = panel.data.clone();
            let x = track.x + track.h / 2.0;
            let y = track.y + track.h / 2.0 - scroll;
            let travel = track.w - track.h;
            app.touch(Touch::Down(x, y), &f, 1001);
            app.touch(Touch::Move(x + travel * 0.15, y), &f, 1002);
            app.touch(Touch::Move(x + travel * 0.63, y), &f, 1003);
            assert!((app.state.confirm - 0.63).abs() < 0.001);
            let damage = app.track_damage(1004).expect("only the slider moved");
            assert!(damage.h < h as f32 / 10.0);
            assert!(app.take_dirty());
            app.paint_track_damage(&mut panel, &f, damage);
            assert!(!app.take_dirty());

            let mut full = Canvas::new(w, h);
            app.compose(&mut full, &f, &i, "12:00", 1004);
            assert!(panel.data == full.data, "drag frame differs (dark={dark})");
            assert!(panel.data != start);
            assert!(app.touch(Touch::Up, &f, 1005).is_empty());
            let damage = app.track_damage(1006).expect("reset after a short drag");
            assert!(app.take_dirty());
            app.paint_track_damage(&mut panel, &f, damage);
            assert!(panel.data == start, "slider left a mark (dark={dark})");

            app.touch(Touch::Down(x, y), &f, 1007);
            app.touch(Touch::Move(x + travel, y), &f, 1008);
            // A concurrent overlay requires a full frame, but does not
            // interfere with the existing confirmation action.
            app.say("Status changed", 1009);
            assert!(app.track_damage(1009).is_none());
            assert_eq!(app.touch(Touch::Up, &f, 1010), vec![Effect::ChangeRootModule {
                id: "sample".into(), action: ModuleAction::Remove,
            }]);
        }
    }

    #[test]
    fn a_page_drawn_a_band_at_a_time_is_the_page_drawn_whole() {
        let (f, i) = (fonts(), info());
        let state = State::default();
        // The About page lies over its field and is drawn whole.
        let screens = [
            Screen::Decrypt,
            Screen::Home,
            Screen::Settings,
            Screen::Reboot,
            Screen::Wipe,
            Screen::OtherWipe,
            Screen::Mount,
            Screen::Install,
            Screen::Choose(Place::Storage),
            Screen::Specs,
            Screen::Search,
            Screen::Backup,
            Screen::Restore,
            Screen::Advanced,
            Screen::Tools,
            Screen::Clock,
            Screen::Calculator,
            Screen::FilePlaces,
            Screen::Files,
            Screen::Terminal,
            Screen::TimeZone,
            Screen::Logs,
            Screen::SkywardUpdate,
            Screen::License,
            Screen::FontLicense,
            Screen::Fastboot,
            Screen::Erase,
            Screen::CantStart,
            Screen::Unhandled,
        ];
        for t in [Theme::light(W, H, PPD), Theme::dark(W, H, PPD).pressed()] {
            for screen in screens {
                let cx = |band| Ctx { t: &t, f: &f, info: &i, state: &state, term: None, band };
                let whole = pages::render(screen, &cx(None)).canvas;
                let row = whole.w as usize * 4;
                let differs = |c: &Canvas| c.data.chunks(row).zip(whole.data.chunks(row)).position(|(a, b)| a != b);
                // Cuts through cards, text and icons, and a band one row
                // tall, the bands joined one under another.
                let mut cuts: Vec<u32> = [0, 1, 377, 1201, 3000, 3001, 4444, u32::MAX].map(|k| k.min(whole.h)).to_vec();
                cuts.dedup();
                let mut joined: Option<Canvas> = None;
                for rows in cuts.windows(2) {
                    let part = pages::render(screen, &cx(Some(Band { rows: (rows[0], rows[1]), cols: (0, W) }))).canvas;
                    assert_eq!((part.h, part.held()), (whole.h, rows[0]..rows[1]), "{screen:?}: a band is laid out as the whole");
                    match &mut joined {
                        Some(c) => c.join(&part),
                        None => joined = Some(part),
                    }
                }
                let joined = joined.expect("a page has rows");
                assert!(joined.whole(), "{screen:?}: the bands make the whole");
                assert_eq!(differs(&joined), None, "{screen:?}: the first row drawn otherwise in bands");
                // The page drawn across a part at a time, as one sliding
                // in, into a canvas holding all of it: cuts through cards
                // and text, and a part one column wide.
                let mut across = Canvas::unfilled(W, whole.h, 0..whole.h);
                for cols in [0, 1, 333, 720, W - 1, W].windows(2) {
                    let part = pages::render(screen, &cx(Some(Band { rows: (0, whole.h), cols: (cols[0], cols[1]) }))).canvas;
                    assert_eq!(part.cols(), cols[0]..cols[1], "{screen:?}: a part across holds its columns");
                    across.replace(&part);
                }
                assert_eq!(differs(&across), None, "{screen:?}: the first row drawn otherwise across");
            }
        }
    }

    #[test]
    fn a_page_at_rest_draws_the_rows_below_the_screen_a_band_at_a_time() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Settings, W, H, PPD);
        app.compose(&mut Canvas::new(W, H), &f, &i, "12:00", 0);
        assert_eq!(app.frame.as_ref().unwrap().canvas.held(), 0..H, "the page shown has the rows on screen drawn");
        let mut bands = 1;
        while app.draw_ahead(&f, &i) {
            bands += 1;
        }
        let t = app.theme();
        let whole = pages::render(Screen::Settings, &Ctx { t: &t, f: &f, info: &i, state: &app.state, term: None, band: None }).canvas;
        let page = &app.frame.as_ref().unwrap().canvas;
        assert!(whole.h > H + H / 4, "a page well over a screen long, drawn in {bands} more bands");
        assert!(page.whole() && page.data == whole.data, "the page drawn a band at a time is the page drawn whole");
    }

    #[test]
    fn a_page_typed_on_draws_again_only_what_changed_and_shows_what_it_would_drawn_anew() {
        let (f, i) = (fonts(), info());
        let mut app = App::new(Screen::Search, W, H, PPD);
        let mut out = Canvas::new(W, H);
        app.compose(&mut out, &f, &i, "12:00", 0);
        let anew = |app: &App| {
            let t = app.theme();
            pages::render(Screen::Search, &Ctx { t: &t, f: &f, info: &i, state: &app.state, term: None, band: None })
        };
        for cap in [Cap::Char('b'), Cap::Char('f'), Cap::Space, Cap::Backspace, Cap::Shift, Cap::Char('q')] {
            let (x, y) = spot(&mut app, &f, &i, Action::Type(cap));
            app.touch(Touch::Down(x, y), &f, 0);
            assert!(app.frame.is_some() && !app.stale.is_empty() || cap == Cap::Shift, "{cap:?}: the key held is drawn again on its own");
            app.compose(&mut out, &f, &i, "12:00", 0);
            assert!(app.frame.as_ref().unwrap().canvas.data == anew(&app).canvas.data, "{cap:?} held down");
            app.touch(Touch::Up, &f, 0);
            app.compose(&mut out, &f, &i, "12:00", 0);
            let (drawn, fresh) = (app.frame.as_ref().unwrap(), anew(&app));
            assert!(drawn.canvas.data == fresh.canvas.data, "{cap:?} typed");
            assert_eq!(drawn.hits.iter().map(|h| h.action).collect::<Vec<_>>(), fresh.hits.iter().map(|h| h.action).collect::<Vec<_>>(), "{cap:?} typed");
        }
        assert_eq!(app.state.search, "bfQ");
    }

    #[test]
    fn the_home_card_tells_of_a_battery_too_low_to_install_on() {
        let f = fonts();
        // Where the first row under the card starts: the card is that much
        // taller with a notice in it.
        let under = |i: &DeviceInfo| {
            let mut app = App::new(Screen::Home, W, H, PPD);
            app.frame(&f, i).hits.iter().find(|h| h.action == Action::Open(Screen::Install)).expect("an install row").rect.y
        };
        let plain = under(&info());
        assert!(under(&DeviceInfo { battery: Some(battery_at(19, Charge::Discharging)), ..info() }) > plain, "short of 20% unplugged");
        assert_eq!(under(&DeviceInfo { battery: Some(battery_at(20, Charge::Discharging)), ..info() }), plain);
        assert!(under(&DeviceInfo { battery: Some(battery_at(14, Charge::Charging)), ..info() }) > plain, "short of 15% charging");
        assert_eq!(under(&DeviceInfo { battery: Some(battery_at(16, Charge::Charging)), ..info() }), plain);
        let (title, note) = fmt::battery_low(Lang::Hans, 14, true);
        assert_eq!((title.as_str(), note.as_str()), ("电量仅剩 14%", "充电至 15% 以上才能安装"));
    }

    #[test]
    fn the_status_bar_carries_the_data_partitions_lock_and_the_temperature() {
        let i = DeviceInfo { battery: Some(battery_at(64, Charge::Charging)), ..info() };
        let mut app = App::new(Screen::Home, W, H, PPD);
        let bar = app.bar("12:00", &i);
        assert_eq!(bar.temp, Some(352));

        let quick = DeviceInfo { battery: Some(skyward_info::Battery { quick: true, ..battery_at(64, Charge::Charging) }), ..info() };
        assert_eq!(app.bar("12:00", &quick).battery, Some((64, Some(Bolt::Quick))), "a quick charger draws the stock bar's quick bolt");
        let out = DeviceInfo { battery: Some(battery_at(64, Charge::Discharging)), ..info() };
        assert_eq!(app.bar("12:00", &out).battery, Some((64, None)), "no bolt with the cable out");
        let lock = |app: &mut App, data: Data| {
            app.state.data = data;
            app.bar("12:00", &i).data
        };
        assert_eq!(lock(&mut app, Data::Locked { user: 0, keys: Keys::Digits, checking: false }), Some(false), "shut while its files are out of reach");
        assert_eq!(lock(&mut app, Data::Open), Some(true));
        assert_eq!(lock(&mut app, Data::Erased), None, "nothing to open once wiped");
        let none = app.bar("12:00", &info());
        assert_eq!(none.temp, None, "a phone without a fuel gauge");
    }

    #[test]
    fn the_status_bar_shows_the_current_partition_layout() {
        let mut app = App::new(Screen::PartitionLayout, W, H, PPD);
        let info = info();
        assert_eq!(app.bar("12:00", &info).layout, None);
        for (dynamic, letter) in [(false, "S"), (true, "D")] {
            app.state.raphael_layout = Some(dynamic);
            app.state.layout_target = Some(!dynamic);
            assert_eq!(app.bar("12:00", &info).layout, Some(letter));
        }
    }

    #[test]
    fn appearance_settings_pick_each_picture_through_the_file_preview() {
        use crate::media::{Frame, Kind};

        let (fonts, info) = (fonts(), info());
        let mut app = App::new(Screen::Settings, W, H, PPD);
        assert!(tap(&mut app, &fonts, &info, Action::Open(Screen::Wallpaper)).is_empty());
        assert!(app.frame(&fonts, &info).button.is_none());
        app.data_waiting(None);

        for (target, name) in [(PictureTarget::Wallpaper, "wallpaper.png"), (PictureTarget::Splash, "splash.webp")] {
            assert!(tap(&mut app, &fonts, &info, Action::SelectPicture(target)).is_empty());
            assert_eq!(app.screen(), Screen::FilePlaces);
            assert_eq!(tap(&mut app, &fonts, &info, Action::BrowseFiles(FileLocation::Storage)),
                vec![Effect::ReadDir("/sdcard".into())]);
            app.set_files("/sdcard".into(), Ok(vec![
                entry("DCIM", FileKind::Folder { items: None }),
                entry("video.mp4", FileKind::File),
                entry("note.txt", FileKind::File),
            ]), 0);
            let files = app.frame(&fonts, &info);
            assert!(files.button.is_none());
            assert_eq!(files.rows.as_ref().unwrap().count(), 1);
            assert_eq!(tap(&mut app, &fonts, &info, Action::OpenEntry(0)),
                vec![Effect::ReadDir("/sdcard/DCIM".into())]);
            app.set_files("/sdcard/DCIM".into(), Ok(vec![entry(name, FileKind::File)]), 0);
            assert_eq!(tap(&mut app, &fonts, &info, Action::OpenEntry(0)),
                vec![Effect::OpenMedia { path: format!("/sdcard/DCIM/{name}"), kind: Kind::Image }]);
            assert_eq!(app.screen(), Screen::Media);
            assert!(app.frame(&fonts, &info).button.is_none());
            assert!(app.act(Action::ConfirmPicture, 0).is_empty());

            let image = Frame::rgba((1, 1), vec![10, 20, 30, 255]).unwrap();
            let expected = crate::wallpaper::Wallpaper::from_frame(&image, (W, H));
            app.media_frame(image);
            assert_eq!(app.frame(&fonts, &info).button, Some((widgets::Glyph::Done, Action::ConfirmPicture)));
            let mut effects = tap_button(&mut app, &fonts, &info, 1000);
            let Some(Effect::SavePicture { target: destination, picture: Some((selected, pixels)) }) = effects.pop() else {
                panic!("the preview checkmark must save the selected picture");
            };
            assert!(effects.is_empty());
            assert_eq!((destination, selected.as_str(), &pixels), (target, name, &expected));
            match target {
                PictureTarget::Wallpaper => app.wallpaper_applied(Ok(Some((selected, pixels))), 1000),
                PictureTarget::Splash => app.splash_applied(Ok(Some(selected)), 1000),
            }
            assert_eq!(app.screen(), Screen::Wallpaper);
            assert!(app.state.picture_target.is_none());
            assert!(app.state.media.is_none());
        }
        assert_eq!(app.state.wallpaper.as_ref().unwrap().0, "wallpaper.png");
        assert_eq!(app.state.splash.as_deref(), Some("splash.webp"));
    }

    #[test]
    fn cancelling_or_failing_a_picture_change_keeps_each_current_selection() {
        use crate::media::Frame;

        let (fonts, info) = (fonts(), info());
        let mut app = App::new(Screen::Wallpaper, W, H, PPD);
        app.data_waiting(None);
        let paper = crate::wallpaper::Wallpaper::decode(include_bytes!("../../../../assets/hero.jpg"), (W, H)).unwrap();
        app.wallpaper_applied(Ok(Some(("wallpaper.jpg".into(), paper.clone()))), 0);
        app.splash_applied(Ok(Some("startup.jpg".into())), 0);

        tap(&mut app, &fonts, &info, Action::SelectPicture(PictureTarget::Wallpaper));
        tap(&mut app, &fonts, &info, Action::BrowseFiles(FileLocation::Storage));
        app.set_files("/sdcard".into(), Ok(vec![entry("new.png", FileKind::File)]), 0);
        tap(&mut app, &fonts, &info, Action::OpenEntry(0));
        app.media_status("failed to load".into());
        assert!(app.frame(&fonts, &info).button.is_none());
        app.key(Key::Back, 1);
        tap(&mut app, &fonts, &info, Action::OpenEntry(0));
        app.media_frame(Frame::rgba((1, 1), vec![10, 20, 30, 255]).unwrap());
        assert!(matches!(tap_button(&mut app, &fonts, &info, 1000).as_slice(),
            [Effect::SavePicture { target: PictureTarget::Wallpaper, picture: Some(_) }]));
        app.wallpaper_applied(Err("failed to save".into()), 1000);
        assert_eq!(app.screen(), Screen::Media);
        for expected in [Screen::Files, Screen::FilePlaces, Screen::Wallpaper] {
            assert!(app.key(Key::Back, 1001).is_empty());
            assert_eq!(app.screen(), expected);
        }
        assert!(app.state.picture_target.is_none());
        assert_eq!(app.state.wallpaper.as_ref().unwrap().0, "wallpaper.jpg");
        assert_eq!(app.state.splash.as_deref(), Some("startup.jpg"));

        for target in [PictureTarget::Splash, PictureTarget::Wallpaper] {
            assert_eq!(tap(&mut app, &fonts, &info, Action::ResetPicture(target)),
                vec![Effect::SavePicture { target, picture: None }]);
            match target {
                PictureTarget::Splash => {
                    app.splash_applied(Ok(None), 1002);
                    assert_eq!(app.state.wallpaper.as_ref().unwrap().0, "wallpaper.jpg");
                }
                PictureTarget::Wallpaper => app.wallpaper_applied(Ok(None), 1003),
            }
        }
        assert!(app.state.wallpaper.is_none());
        assert!(app.state.splash.is_none());

        let mut fallback = Canvas::new(W, H);
        let mut custom = Canvas::new(W, H);
        App::draw_startup_with(&mut fallback, &fonts, PPD, None);
        App::draw_startup_with(&mut custom, &fonts, PPD, Some(&paper));
        assert!(fallback.data.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        assert!(custom.data.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
        assert_ne!(fallback.data, custom.data);
    }

    #[test]
    fn wallpaper_pages_and_search_transitions_composite_to_an_opaque_screen() {
        let (fonts, info) = (fonts(), info());
        let wallpaper = crate::wallpaper::Wallpaper::decode(include_bytes!("../../../../assets/hero.jpg"), (W, H)).unwrap();
        for dark in [false, true] {
            let mut app = App::new(Screen::Home, W, H, PPD);
            app.state.dark = dark;
            let mut canvas = Canvas::new(W, H);
            app.compose(&mut canvas, &fonts, &info, "12:00", 0);
            let original = canvas.data.clone();
            app.wallpaper_applied(Ok(Some(("photo.jpg".into(), wallpaper.clone()))), 1);
            for now in [100, 400] {
                app.compose(&mut canvas, &fonts, &info, "12:00", now);
                assert!(canvas.data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
                assert_ne!(canvas.data, original);
            }
            tap_at(&mut app, &fonts, &info, Action::Open(Screen::Search), 1000);
            for now in [1067, 2500] {
                app.compose(&mut canvas, &fonts, &info, "12:00", now);
                assert!(canvas.data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
            }
            tap_at(&mut app, &fonts, &info, Action::CloseSearch, 3000);
            for now in [3067, 5000] {
                app.compose(&mut canvas, &fonts, &info, "12:00", now);
                assert!(canvas.data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
            }
            app.wallpaper_applied(Ok(None), 6000);
            app.compose(&mut canvas, &fonts, &info, "12:00", 6000);
            assert_eq!(canvas.data, original);
        }
    }

    #[test]
    fn wallpaper_slide_reuses_the_composed_page_after_first_reveal() {
        let (fonts, info) = (fonts(), info());
        let (w, h) = (480, 1040);
        let mut app = App::new(Screen::Home, w, h, 1.25);
        app.set_screen_corners(25.0);
        let wallpaper = crate::wallpaper::Wallpaper::decode(include_bytes!("../../../../assets/hero.jpg"), (w, h)).unwrap();
        app.state.wallpaper = Some(("photo.jpg".into(), wallpaper));
        let mut canvas = Canvas::new(w, h);
        app.compose(&mut canvas, &fonts, &info, "12:00", 0);
        let home = canvas.data.clone();
        app.open(Screen::Settings);
        app.compose(&mut canvas, &fonts, &info, "12:00", 1000);
        assert_eq!(app.cols, 0, "the hidden page has not drawn its pixels");
        assert!(canvas.data == home, "the first frame still shows Home");

        app.compose(&mut canvas, &fonts, &info, "12:00", 1050);
        assert_eq!(app.cols, w);
        let layer = app.layer.as_mut().expect("visible slide layer");
        // Mark one pixel in the cached layer. The next animated frame
        // must keep it, and must not paint the page over it again.
        let pixel = (w * h * 2) as usize;
        layer.1.data[pixel..pixel + 4].copy_from_slice(&[10, 20, 30, 255]);
        app.compose(&mut canvas, &fonts, &info, "12:00", 1070);
        let layer = app.layer.as_ref().expect("the page is still sliding");
        assert_eq!(&layer.1.data[pixel..pixel + 4], &[10, 20, 30, 255]);
        app.compose(&mut canvas, &fonts, &info, "12:00", 2000);
        assert!(app.turn.is_none());
        assert_eq!(&canvas.data[pixel..pixel + 4], &[10, 20, 30, 255], "the last frame reuses the composed page");
        app.back(2100);
        app.compose(&mut canvas, &fonts, &info, "12:00", 2100);
        app.compose(&mut canvas, &fonts, &info, "12:00", 2150);
        assert!(canvas.data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
        app.compose(&mut canvas, &fonts, &info, "12:00", 3000);
        assert!(canvas.data == home, "the returned page matches the original");
    }

    #[test]
    fn file_list_stays_out_of_wallpaper_header_when_scrolled() {
        for screen in [Screen::Files, Screen::Choose(Place::Storage), Screen::Choose(Place::UsbDrive)] {
            check_wallpaper_file_header(screen);
        }
    }

    fn check_wallpaper_file_header(screen: Screen) {
        let (fonts, info) = (fonts(), info());
        let (width, height, density) = (480, 1040, 1.25);
        let wallpaper = crate::wallpaper::Wallpaper::decode(include_bytes!("../../../../assets/hero.jpg"), (width, height)).unwrap();
        for dark in [false, true] {
            let mut app = App::new(screen, width, height, density);
            app.state.dark = dark;
            let entries = Ok((0..40).map(|index| entry(&format!("file-{index}.zip"), FileKind::File)).collect());
            match screen {
                Screen::Files => {
                    app.state.file_location = FileLocation::Root;
                    app.set_files("/".into(), entries, 0);
                }
                Screen::Choose(place) => {
                    if place == Place::UsbDrive {
                        app.set_usb_drive(Some(UsbDrive::Shown));
                    }
                    app.set_place(place, "/".into(), entries, 0);
                }
                _ => unreachable!("a folder listing is required"),
            }
            app.wallpaper_applied(Ok(Some(("photo.jpg".into(), wallpaper.clone()))), 0);
            let theme = app.theme();
            let mut bare = Canvas::filled(width, height, theme.pal.bg);
            let backdrop = crate::wallpaper::Backdrop::get(&mut app.wallpaper_backdrop, &wallpaper, &bare, theme.pal.bg, dark);
            backdrop.paint(&mut bare);
            let mut canvas = Canvas::new(width, height);
            app.compose(&mut canvas, &fonts, &info, "12:00", 1);
            let strip = app.frame.as_ref().unwrap().pinned.as_ref().unwrap();
            let at_rest = strip.top.round() as u32..strip.top.round() as u32 + strip.canvas.h;
            let pinned_bottom = widgets::bar_bottom(&theme).round() as u32 + strip.canvas.h;

            app.top_mut().1 = 400.0;
            app.follow_scroll(100);
            let mut scrolled = Canvas::new(width, height);
            app.compose(&mut scrolled, &fonts, &info, "12:00", 500);
            assert_eq!(app.bar.level(500), 1.0);
            app.top_mut().1 = 428.0;
            let mut further = Canvas::new(width, height);
            app.compose(&mut further, &fonts, &info, "12:00", 500);
            let boundary = (pinned_bottom * width * 4) as usize;
            assert!(scrolled.data[..boundary] == further.data[..boundary], "file rows moved through the header ({screen:?}, dark={dark})");
            assert!(scrolled.data[boundary..] != further.data[boundary..], "the visible file rows should still scroll");

            app.bar.jump(false);
            let mut unmasked = Canvas::new(width, height);
            app.compose(&mut unmasked, &fonts, &info, "12:00", 500);
            let title_end = widgets::bar_bottom(&theme).round() as usize * width as usize * 4;
            assert!(further.data[..title_end] != unmasked.data[..title_end], "title gradient is missing ({screen:?}, dark={dark})");
            assert!(further.data[title_end..] == unmasked.data[title_end..], "the gradient must leave the path and file list unchanged");

            let index = |row: u32| (row * width + width - 1) as usize;
            for row in at_rest {
                assert_eq!(canvas.data.as_chunks::<4>().0[index(row)], bare.data.as_chunks::<4>().0[index(row)], "strip seam at row {row} (dark={dark})");
            }
            assert!(scrolled.data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
            assert!(canvas.data.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
        }
    }

    #[test]
    fn the_wake_lock_shows_a_live_clock_and_the_regular_status_marks() {
        let (width, height, density) = (480, 1040, 1.25);
        let fonts = fonts();
        let mut info = DeviceInfo { battery: Some(battery_at(64, Charge::Charging)), ..info() };
        let mut app = App::new(Screen::Home, width, height, density);
        app.state.raphael_layout = Some(true);
        app.wake_locked = true;
        app.set_now(1_800_000_000);
        let theme = app.theme();
        let split = (width * 4) as usize;
        let half = split / 2;
        let bar_rows = widgets::bar_bottom(&theme).ceil() as usize;
        let mut first = Canvas::new(width, height);
        app.compose(&mut first, &fonts, &info, "12:00", 0);

        let mut normal = Canvas::new(width, height);
        normal.clear(theme.pal.bg);
        widgets::status_bar(&mut normal, &theme, &fonts, &app.bar("12:00", &info), theme.pal.status);
        for (locked, normal) in first.data.chunks_exact(split).zip(normal.data.chunks_exact(split)).take(bar_rows) {
            assert_eq!(&locked[half..], &normal[half..]);
            assert!(locked[..half].chunks_exact(4).all(|pixel| pixel == [theme.pal.bg.r, theme.pal.bg.g, theme.pal.bg.b, theme.pal.bg.a]));
        }

        let mut next = Canvas::new(width, height);
        app.compose(&mut next, &fonts, &info, "12:01", 60_000);
        let changed_rows: Vec<_> = first.data.chunks_exact(split).zip(next.data.chunks_exact(split)).enumerate()
            .filter_map(|(row, (first, next))| (first != next).then_some(row)).collect();
        assert!(!changed_rows.is_empty());
        assert!(changed_rows.iter().all(|&row| row > bar_rows && row < (height as f32 * 0.29) as usize));
        let bg = [theme.pal.bg.r, theme.pal.bg.g, theme.pal.bg.b, theme.pal.bg.a];
        let ink_near = |fraction: f32| {
            let center = (height as f32 * fraction) as usize;
            first.data[(center - 18) * split..(center + 18) * split].chunks_exact(4).any(|pixel| pixel != bg)
        };
        assert!(ink_near(0.31), "the date is below the clock");
        assert!(ink_near(0.90), "the unlock hint is near the bottom");

        app.set_now(1_800_000_000 + 86_400);
        app.compose(&mut next, &fonts, &info, "12:00", 60_000);
        let rows = |a: f32, b: f32| (height as f32 * a) as usize * split..(height as f32 * b) as usize * split;
        assert_ne!(&first.data[rows(0.29, 0.36)], &next.data[rows(0.29, 0.36)]);
        assert_eq!(&first.data[rows(0.07, 0.29)], &next.data[rows(0.07, 0.29)]);

        app.set_now(1_800_000_000);
        info.battery.as_mut().unwrap().level = 63;
        app.state.data = Data::Open;
        app.compose(&mut next, &fonts, &info, "12:00", 60_000);
        assert_ne!(&first.data[..split * bar_rows], &next.data[..split * bar_rows]);
        assert_eq!(&first.data[split * bar_rows..], &next.data[split * bar_rows..]);
    }

    #[test]
    fn only_the_unlock_hint_moves_during_a_lock_screen_swipe() {
        let (f, i) = (fonts(), info());
        let (w, h, density) = (480, 1040, 1.25);
        let mut app = App::new(Screen::Home, w, h, density);
        app.wake_locked = true;
        let mut resting = Canvas::new(w, h);
        let mut dragged = Canvas::new(w, h);
        app.compose(&mut resting, &f, &i, "12:00", 1000);

        let (x, y) = (w as f32 * 0.5, h as f32 * 0.90);
        let rise = (h / 5) as usize;
        app.touch(Touch::Down(x, y), &f, 1000);
        app.touch(Touch::Move(x, y - rise as f32), &f, 1010);
        app.compose(&mut dragged, &f, &i, "12:00", 1010);

        let row = w as usize * 4;
        let rows = |from: usize, to: usize| from * row..to * row;
        let y = y as usize;
        let band = 24;
        let old_hint = y - band..y + band;
        let new_hint = y - rise - band..y - rise + band;
        let changed: Vec<_> = resting.data.chunks_exact(row).zip(dragged.data.chunks_exact(row)).enumerate()
            .filter_map(|(y, (a, b))| (a != b).then_some(y)).collect();
        assert!(changed.iter().all(|y| old_hint.contains(y) || new_hint.contains(y)));
        assert!(changed.iter().any(|y| old_hint.contains(y)) && changed.iter().any(|y| new_hint.contains(y)));
        assert!(resting.data[rows(old_hint.start, old_hint.end)] == dragged.data[rows(new_hint.start, new_hint.end)]);
    }

    #[test]
    fn the_cursor_blinks_and_comes_up_whole_at_each_edit() {
        let (f, i) = (fonts(), info());
        let mut app = opened(Screen::Search, &f, &i);
        let mut screen = Canvas::new(W, H);
        let mut shows = |app: &mut App, now: u64| {
            app.compose(&mut screen, &f, &i, "12:00", now);
            app.caret_shown
        };
        assert!(shows(&mut app, 1000), "it comes up whole on the page");
        assert_eq!(app.deadline(1200), Some(1500), "the loop wakes when it turns");
        assert!(!shows(&mut app, 1500), "half a second on it hides");
        assert!(shows(&mut app, 2000));
        assert!(!shows(&mut app, 2600));
        tap(&mut app, &f, &i, Action::Type(Cap::Char('b')));
        assert!(shows(&mut app, 2700), "an edit brings it back whole at once");
        assert!(!shows(&mut app, 3200));
        tap(&mut app, &f, &i, Action::CloseSearch);
        assert_eq!(app.screen(), Screen::Home, "the round button leaves the search");
        assert!(!shows(&mut app, 3300), "no cursor off the page");
        assert!(app.deadline(3300).is_none_or(|d| d > 10_000), "nor a wake for it, only for the screen going off");
    }

    #[test]
    fn the_search_bar_moves_up_into_the_search_page_and_back_down() {
        let (f, i) = (fonts(), info());
        let t = Theme::light(W, H, PPD);
        let m = t.m;
        let mut app = App::new(Screen::Home, W, H, PPD);
        let mut screen = Canvas::new(W, H);
        // The bar's top along a column through it, clear of the title and
        // the placeholder: the first row in the field's grey.
        let x = m.dp(300.0) as u32;
        let top = |screen: &Canvas| {
            (m.dp(40.0) as u32..H).find(|&y| screen.data[((y * W + x) * 4) as usize] == t.pal.search.r).map(|y| y as f32)
        };
        let grey = |screen: &Canvas, y: f32| screen.data[((y as u32 * W + W / 2) * 4) as usize];
        let (home, field) = (m.content_top, widgets::search_layout(&t).0.y);
        // The device card under the home page's bar.
        let card = m.content_top + m.search_h + m.after_search + m.dp(20.0);
        app.compose(&mut screen, &f, &i, "12:00", 0);
        assert_eq!(grey(&screen, card), t.pal.card.r);

        tap_at(&mut app, &f, &i, Action::Open(Screen::Search), 1000);
        assert_eq!(app.screen(), Screen::Search);
        assert_eq!(app.deadline(1000), Some(0), "it moves frame by frame");
        app.compose(&mut screen, &f, &i, "12:00", 1067);
        let along = crate::motion::settle(67, MORPH_PERIOD);
        let expected = home + (field - home) * along;
        let at = top(&screen).expect("the bar is on screen");
        assert!((at - expected).abs() <= 2.0, "up {along} of the way after 67 ms: at {at}, not {expected}");
        assert_eq!(grey(&screen, card), t.pal.bg.r, "the home page's cards go at once");
        app.compose(&mut screen, &f, &i, "12:00", 2500);
        assert!(app.morph.is_none(), "settled, the search page shows as itself");
        assert_eq!(top(&screen), Some(field.ceil()));

        tap_at(&mut app, &f, &i, Action::CloseSearch, 3000);
        assert_eq!(app.screen(), Screen::Home);
        app.compose(&mut screen, &f, &i, "12:00", 3067);
        let expected = field + (home - field) * along;
        let at = top(&screen).expect("the bar is on screen");
        assert!((at - expected).abs() <= 2.0, "down {along} of the way after 67 ms: at {at}, not {expected}");
        assert_eq!(grey(&screen, card + (at - home)), t.pal.card.r, "the cards come down under the bar");
        app.compose(&mut screen, &f, &i, "12:00", 4500);
        assert!(app.morph.is_none());
        assert_eq!(top(&screen), Some(home.ceil()));
    }
}
