//! What the player's overlay looks like (Osd.java / Hud.java of the box): one ASS picture per state.
use super::*;

impl St {
    pub(super) fn draw(&self) -> String {
        let (gw, gh) = (self.gw(), self.gh());
        let a3 = self.accent();
        let acc = bgr(a3);
        let eyebrow_c = bgr(mix(a3, [0xDD, 0xE5, 0xEE], 0.3));
        let line_c = bgr(mix(a3, [255, 255, 255], 0.5));
        let mut o: Vec<String> = vec![];
        // ---------------------------------------------------------------- loader / error card (Hud.drawLoader)
        if self.fade.load > 0.0 {
            FADE.set(self.fade.load);
            // the picture comes up out of black as the loader goes
            if self.loaded { o.push(shape(&rect(-20.0, -20.0, gw + 40.0, gh + 40.0), "000000", 1.0, 0.0)); }
            // the picture before this one may stand behind the words until the new one comes (mpv keeps its last frame)
            else if !self.still { o.push(shape(&rect(-20.0, -20.0, gw + 40.0, gh + 40.0), "000000", 0.82, 0.0)); }
            let k = self.play.eyebrow.to_uppercase();
            if !k.is_empty() { o.push(text(500.0, 306.0, 'l', 24.0, SEMI, &eyebrow_c, 1.0, 0.12, &k)); }
            let lines = wrap(&self.play.title, 62.0 * 0.6, 1300.0_f64.min(gw - 740.0), 2);
            let mut y = 380.0;
            for (i, l) in lines.iter().enumerate() { if i > 0 { y += 72.0; } o.push(text(496.0, y, 'l', 62.0, BOLD, W1, 1.0, 0.0, l)); }
            o.push(text(500.0, (y + 72.0).max(528.0), 'l', 26.0, REG, T2, 1.0, 0.0, &self.play.meta));
            if let Some(e) = &self.error {
                o.push(text(500.0, 680.0, 'l', 44.0, BOLD, W1, 1.0, 0.0, "Couldn\u{2019}t play this"));
                for (i, l) in wrap(e, 28.0 * 0.52, (gw - 740.0).min(1100.0), 2).iter().enumerate() { o.push(text(500.0, 728.0 + i as f64 * 36.0, 'l', 28.0, REG, T2, 1.0, 0.0, l)); }
                let hit = self.hit();
                let mut x = 500.0;
                for (n, i) in self.errs().into_iter().enumerate() {
                    let b = self.err_label(i); let w = width(b, 26.0) + 64.0; let f = self.err_focus == n || hit == Hit::Err(n);
                    o.push(shape(&pill(x, 784.0, w, 64.0), if f { W1 } else { "201610" }, if f { 1.0 } else { 0.6 }, 0.0));
                    if !f { o.push(ring(&pill(x, 784.0, w, 64.0), "FFFFFF", 0.14, 1.5)); }
                    o.push(text(x + w / 2.0, 825.0, 'c', 26.0, if f { SEMI } else { MED }, if f { INK } else { W1 }, 1.0, 0.0, b));
                    x += w + 16.0;
                }
                FADE.set(1.0);
                return o.join("\n");
            }
            star(&mut o, &acc, 513.0, 636.0, 5.0, 1.0, true);
            o.push(text(544.0, 645.0, 'l', 28.0, MED, W1, 1.0, 0.0, if self.stage.is_empty() { "Finding the best stream" } else { &self.stage }));
            for i in 0..3 {
                let x = 506.0 + i as f64 * 160.0;
                if i > 0 { glow(&mut o, &acc, if i <= self.step { &line_c } else { "FFFFFF" }, x - 148.0, 712.0, x - 12.0, 712.0, if i <= self.step { 0.25 } else { 0.0 }, if i <= self.step { 0.9 } else { 0.25 }, 1.3, 6.0); }
                if i <= self.step { star(&mut o, &acc, x, 712.0, 4.2, 1.0, i == self.step); } else { o.push(shape(&circle(x, 712.0, 3.0), "FFFFFF", 0.33, 0.0)); }
            }
            o.push(text(500.0, 864.0, 'l', 24.0, REG, T3, 1.0, 0.0, "Back  cancels"));
            FADE.set(1.0);
            if !self.loaded { return o.join("\n"); }
        }
        // ---------------------------------------------------------------- Audio & Subtitles (Hud.drawMenu): a sky on the right
        if self.fade.menu > 0.0 {
            FADE.set(self.fade.menu);
            let row = self.menu_row; let rows = self.menu_rows(); let rh = self.menu_h(rows.len()); let (x0, top, x1) = self.menu_box(rows.len()); let mx = x0 - 44.0;
            for k in 1..=24 { let w = (gw * 0.55) * k as f64 / 24.0; o.push(shape(&rect(gw - w, -20.0, w + 20.0, gh + 40.0), BG, 0.12, 6.0)); }
            o.push(text(x0 + 24.0, top - 52.0, 'l', 24.0, SEMI, &eyebrow_c, 1.0, 0.12, "PLAYBACK"));
            glow(&mut o, &acc, &line_c, mx, top - 30.0, mx, top + rows.len() as f64 * rh - 10.0, 0.12, 0.45, 1.2, 6.0);
            for (i, (label, vals, at)) in rows.iter().enumerate() {
                let y = top + i as f64 * rh; let f = i == row;
                if f { o.push(shape(&pill(x0, y, x1 - x0, 64.0), W1, 1.0, 0.0)); star(&mut o, &acc, mx, y + 32.0, 5.5, 1.0, true); } else { o.push(shape(&circle(mx, y + 32.0, 3.2), "FFFFFF", 0.4, 0.0)); }
                o.push(text(x0 + 30.0, y + 42.0, 'l', 26.0, if f { SEMI } else { MED }, if f { INK } else { W1 }, 1.0, 0.0, label));
                let v = if f && *label == "What is playing" { "OK".into() } else if f && vals.len() > 1 { format!("\u{2039}  {}  \u{203a}", vals[*at]) } else { vals[*at].clone() };
                o.push(text(x1 - 30.0, y + 42.0, 'r', 24.0, REG, if f { INK } else { T2 }, 1.0, 0.0, &v));
            }
            o.push(text(x0 + 30.0, top + rows.len() as f64 * rh + 34.0, 'l', 24.0, REG, T3, 1.0, 0.0, "Left / Right  changes   \u{b7}   OK  closes"));
        }
        // ---------------------------------------------------------------- what is playing: the stream's own numbers
        if self.fade.info > 0.0 {
            FADE.set(self.fade.info);
            for k in 1..=24 { let w = (gw * 0.7) * k as f64 / 24.0; o.push(shape(&rect(gw - w, -20.0, w + 20.0, gh + 40.0), BG, 0.12, 6.0)); }
            let rows = self.info_rows(); let x0 = gw - 960.0; let top = gh / 2.0 - rows.len() as f64 * 29.0 + 30.0;
            o.push(text(x0, top - 62.0, 'l', 24.0, SEMI, &eyebrow_c, 1.0, 0.12, "WHAT IS PLAYING"));
            for (i, (k, v)) in rows.iter().enumerate() {
                let y = top + i as f64 * 58.0;
                o.push(text(x0, y, 'l', 26.0, REG, T3, 1.0, 0.0, k));
                o.push(text(x0 + 230.0, y, 'l', 28.0, MED, W1, 1.0, 0.0, &ellip(v, 12.5, 626.0)));
            }
            o.push(text(x0, top + rows.len() as f64 * 58.0 + 24.0, 'l', 24.0, REG, T3, 1.0, 0.0, "Back  closes"));
        }
        // ---------------------------------------------------------------- the OSD (Osd.drawOsd)
        if self.fade.osd > 0.0 {
            FADE.set(self.fade.osd);
            scrim(&mut o, 0.0, 420.0, true, gw, 0.88);
            scrim(&mut o, gh - 580.0, 580.0, false, gw, 0.93);
            let paused_long = self.paused && self.paused_at.is_some_and(|t| t.elapsed() > Duration::from_millis(1200));
            if paused_long && !self.play.plot.is_empty() { scrim(&mut o, 0.0, 640.0, true, gw, 0.5); }
            let mut y = 116.0;
            if !self.play.eyebrow.is_empty() { o.push(text(120.0, y, 'l', 24.0, SEMI, &eyebrow_c, 1.0, 0.12, &self.play.eyebrow.to_uppercase())); y += 70.0; } else { y += 52.0; }
            o.push(text(120.0, y, 'l', 60.0, BOLD, W1, 1.0, 0.0, &ellip(&self.play.title, 60.0 * 0.6, 1300.0_f64.min(gw - 440.0))));
            o.push(text(120.0, y + 45.0, 'l', 26.0, REG, T2, 1.0, 0.0, &self.play.detail));
            let hit = self.hit();
            let pl = self.pills();
            for (i, l) in pl.iter().enumerate() {
                let (x, py, w) = self.pill_box(i);
                let f = (self.band == Some(Band::Pills) && self.focus == i) || hit == Hit::Pill(i);
                let on = self.pill_on[i];
                o.push(shape(&pill(x, py, w, PILL_H), if f { W1 } else if on { "FFFFFF" } else { "201610" }, if f { 1.0 } else if on { 0.25 } else { 0.6 }, 0.0));
                if !f { o.push(ring(&pill(x, py, w, PILL_H), "FFFFFF", if on { 0.3 } else { 0.14 }, 1.5)); }
                o.push(text(x + w / 2.0, py + 37.0, 'c', 24.0, if on || f { SEMI } else { MED }, if f { INK } else if on { W1 } else { T2 }, 1.0, 0.0, l));
            }
            if paused_long && !self.play.plot.is_empty() {
                let sy = 262.0 + if pl.is_empty() { 10.0 } else { PILL_H + 54.0 };
                let left = if self.dur > 0.0 { format!("PAUSED  \u{b7}  {} LEFT", hms(self.dur - self.pos)) } else { "PAUSED".into() };
                o.push(text(120.0, sy, 'l', 24.0, SEMI, T2, 1.0, 0.1, &left));
                for (i, l) in wrap(&self.play.plot, 26.0 * 0.55, 860.0_f64.min(gw - 240.0), 2).iter().enumerate() { o.push(text(120.0, sy + 44.0 + i as f64 * 38.0, 'l', 26.0, REG, W1, 1.0, 0.0, l)); }
            }
            let now = chrono::Local::now();
            let xr = gw - 120.0;
            o.push(text(xr, 118.0, 'r', 34.0, MED, W1, 1.0, 0.0, &now.format("%-I:%M %p").to_string()));
            if self.dur > 0.0 && !self.play.live { o.push(text(xr, 158.0, 'r', 24.0, REG, T2, 1.0, 0.0, &format!("Ends {}", (now + chrono::Duration::seconds(((self.dur - self.at()) / SPEEDS[self.speed]) as i64)).format("%-I:%M %p")))); }
            // timeline
            let tl = gh - 290.0;
            let kx = 120.0 + (xr - 120.0) * self.frac();
            let sf = if self.band == Some(Band::Timeline) { 1.0 } else { 0.0 };
            o.push(shape(&rect(120.0, tl - 1.0, xr - 120.0, 2.0), "FFFFFF", 0.2, 0.0));
            glow(&mut o, &acc, &line_c, 120.0, tl, kx, tl, 0.3, 1.0, 2.4 + 0.8 * sf, 10.0);
            for (a, _) in self.chapters.iter().filter(|c| self.dur > 0.0 && !self.play.live && c.0 > 1.0 && c.0 < self.dur) {
                let x = 120.0 + (xr - 120.0) * a / self.dur; o.push(shape(&rect(x - 1.0, tl - 6.0, 2.0, 12.0), "FFFFFF", 0.45, 0.0));
            }
            let mut rw = 0.0;
            if self.play.live {
                o.push(shape(&pill(xr - 92.0, tl - 58.0, 92.0, 32.0), RED, 1.0, 0.0));
                o.push(shape(&circle(xr - 77.0, tl - 42.0, 5.0), "FFFFFF", 1.0, 0.0));
                o.push(text(xr - 64.0, tl - 36.0, 'l', 17.0, BOLD, "FFFFFF", 1.0, 0.06, "LIVE"));
                rw = 92.0;
            } else if self.dur > 0.0 {
                let r = format!("\u{2212}{}", hms(self.dur - self.at())); rw = width(&r, 24.0);
                o.push(text(xr, tl - 30.0, 'r', 24.0, MED, T2, 1.0, 0.0, &r));
            }
            if let Hit::Seek(f) = hit {
                let px = 120.0 + (xr - 120.0) * f;
                glow(&mut o, &acc, "FFFFFF", kx, tl, px, tl, 0.55, 1.0, 3.0, 12.0);
                star(&mut o, &acc, px, tl, 7.5, 1.0, true);
                let pt = hms(self.dur * f); let tw = width(&pt, 30.0);
                o.push(text(px.clamp(120.0 + tw / 2.0, xr - rw - 28.0 - tw / 2.0), tl - 30.0, 'c', 30.0, SEMI, W1, 1.0, 0.0, &pt));
            } else if !self.play.live && self.dur > 0.0 {
                // seeking: the time large, the chapter over it
                let sz = if self.scrub.is_some() { 44.0 } else { 30.0 };
                let el = hms(self.at()); let w = width(&el, sz);
                o.push(text(kx.clamp(120.0 + w / 2.0, xr - rw - 28.0 - w / 2.0), tl - 30.0, 'c', sz, SEMI, W1, 1.0, 0.0, &el));
                if let Some(c) = self.scrub.and_then(|s| self.chapter(s.to)) {
                    let c = ellip(c, 13.5, 560.0); let w = width(&c, 26.0);
                    o.push(text(kx.clamp(120.0 + w / 2.0, xr - w / 2.0), tl - 84.0, 'c', 26.0, MED, T2, 1.0, 0.0, &c));
                }
            }
            if sf > 0.0 { o.push(ring(&circle(kx, tl, 18.0), &acc, 0.75, 2.0)); }
            star(&mut o, &acc, kx, tl, 6.5 + 2.0 * sf, 1.0, true);
            // the necklace
            let d: Vec<_> = (0..5).map(|i| self.disc(i)).collect();
            for i in 1..5 {
                let ((lx, ly, lr), (x, y, r)) = (d[i - 1], d[i]);
                let (dx, dy) = (x - lx, y - ly); let len = dx.hypot(dy); let (ux, uy) = (dx / len, dy / len);
                o.push(shape(&line(lx + ux * (lr + 8.0), ly + uy * (lr + 8.0), x - ux * (r + 8.0), y - uy * (r + 8.0), 1.2), &line_c, 0.34, 0.0));
            }
            glow(&mut o, &acc, &line_c, kx, tl + 9.0, d[2].0, d[2].1 - HERO - 9.0, 0.2, 0.85, 1.3, 6.0);
            for (i, (x, y, r)) in d.iter().copied().enumerate() {
                let f = (self.band == Some(Band::Chain) && self.focus == i) || hit == Hit::Disc(i);
                let s = if f { 1.1 } else { 1.0 };
                if f { star(&mut o, &acc, x, y, r * 0.36 * s, 0.9, false); o.push(ring(&circle(x, y, r * s + 7.0), &acc, 0.7, 2.0)); }
                o.push(shape(&circle(x, y, r * s), if f { &acc } else { GLASS }, if f { 1.0 } else if i == 2 { 0.9 } else { 0.72 }, 0.0));
                o.push(ring(&circle(x, y, r * s), if f { &line_c } else { "FFFFFF" }, if f { 1.0 } else if i == 2 { 0.3 } else { 0.16 }, 2.0));
                let id = CHAIN[i].0;
                let g = match id { "play" if self.paused => PLAY_G, "play" => PAUSE_G, "back" => BACK10_G, "fwd" => FWD10_G, "menu" => SUBS_G, _ if self.has_next() => NEXT_G, _ => RESTART_G };
                o.push(glyph(x, y, if i == 2 { 42.0 } else { r * 0.8 } * s, if f { INK } else { W1 }, 1.0, g));
                if f {
                    let cap = match (id, self.has_next()) { ("play", _) => if self.paused { "Play" } else { "Pause" }, ("next", true) => if self.play.ytdl { "Next Video" } else { "Next Episode" }, ("next", false) => "Start Over", _ => CHAIN[i].1 };
                    o.push(text(x, y + r * s + 40.0, 'c', 24.0, MED, W1, 1.0, 0.0, cap));
                }
            }
        }
        // ---------------------------------------------------------------- quality badge: top left (clear of the subtitles), the first 4 s
        FADE.set(1.0 - self.fade.load);
        if self.fade.osd == 0.0 && self.badge_at.is_some_and(|t| t.elapsed() < Duration::from_secs(4)) && !self.play.detail.is_empty() {
            let w = width(&self.play.detail, 24.0) + 72.0; let y = 60.0;
            o.push(shape(&pill(120.0, y, w, 46.0), "201610", 0.8, 0.0));
            o.push(ring(&pill(120.0, y, w, 46.0), "FFFFFF", 0.2, 1.5));
            star(&mut o, &acc, 146.0, y + 23.0, 3.6, 1.0, false);
            o.push(text(166.0, y + 31.0, 'l', 24.0, MED, W1, 1.0, 0.0, &self.play.detail));
        }
        // ---------------------------------------------------------------- waiting for the network: says so in the middle
        if self.loaded && self.waiting && self.moved.is_some_and(|t| t.elapsed() > Duration::from_millis(700)) {
            FADE.set(1.0);
            let t = if self.waited > 0 { format!("Loading  {}%", self.waited) } else { "Loading".into() };
            let w = width(&t, 28.0) + 92.0; let (x, y) = (gw / 2.0 - w / 2.0, gh / 2.0 - 34.0);
            o.push(shape(&pill(x, y, w, 68.0), "201610", 0.85, 0.0));
            star(&mut o, &acc, x + 36.0, y + 34.0, 5.0, 1.0, true);
            o.push(text(x + 62.0, y + 44.0, 'l', 28.0, MED, W1, 1.0, 0.0, &t));
        }
        // ---------------------------------------------------------------- Up Next (Hud.drawUpNext)
        FADE.set(self.fade.next);
        if let Some(n) = self.upnext().filter(|_| self.fade.next > 0.0) {
            // bold runs wider than the advances measured; the title stops well short of the countdown ring
            let bold = |t: &str| width(t, 36.0) * 1.08;
            let w = (36.0 + bold(&self.play.next) + 172.0).clamp(560.0, 900.0);
            let mut title = self.play.next.clone();
            if bold(&title) > w - 36.0 - 172.0 {
                while bold(&format!("{title}\u{2026}")) > w - 36.0 - 172.0 && title.pop().is_some() {}
                title = format!("{}\u{2026}", title.trim_end());
            }
            let h = 164.0; let x = gw - 120.0 - w; let y = gh - 274.0;
            o.push(shape(&rrect(x, y, w, h, 24.0), "201610", 0.95, 0.0));
            o.push(ring(&rrect(x, y, w, h, 24.0), &line_c, 0.35, 1.5));
            star(&mut o, &acc, x + 4.0, y + 4.0, 4.5, 1.0, true);
            o.push(text(x + 36.0, y + 48.0, 'l', 24.0, SEMI, &eyebrow_c, 1.0, 0.12, "UP NEXT"));
            o.push(text(x + 36.0, y + 96.0, 'l', 36.0, BOLD, W1, 1.0, 0.0, &title));
            o.push(text(x + 36.0, y + 138.0, 'l', 24.0, REG, T3, 1.0, 0.0, "OK  plays now   \u{b7}   Back  cancels"));
            let (cx, cy) = (x + w - 84.0, y + h / 2.0);
            o.push(ring(&circle(cx, cy, 40.0), "FFFFFF", 0.2, 2.0));
            let sweep = (n as f64 / 10.0).min(1.0) * std::f64::consts::TAU;
            let pts: Vec<String> = (0..=48).map(|i| { let t = -std::f64::consts::FRAC_PI_2 + sweep * i as f64 / 48.0; format!("{:.1} {:.1}", cx + 40.0 * t.cos(), cy + 40.0 * t.sin()) }).collect();
            if sweep > 0.0 { for w2 in pts.windows(2) { let p: Vec<f64> = w2.iter().flat_map(|s| s.split(' ').map(|v| v.parse::<f64>().unwrap_or(0.0))).collect(); o.push(shape(&line(p[0], p[1], p[2], p[3], 2.6), &line_c, 1.0, 0.0)); } }
            let end = -std::f64::consts::FRAC_PI_2 + sweep;
            star(&mut o, &acc, cx + 40.0 * end.cos(), cy + 40.0 * end.sin(), 4.5, 1.0, true);
            o.push(text(cx, cy + 12.0, 'c', 32.0, SEMI, W1, 1.0, 0.0, &n.to_string()));
        }
        // ---------------------------------------------------------------- toast: capsule top right
        FADE.set(self.fade.note);
        if let Some((t, _)) = &self.toast { if self.fade.note > 0.0 {
            let w = width(t, 24.0) + 72.0; let x = gw - 120.0 - w; let y = if self.fade.osd > 0.0 { 190.0 } else { 60.0 };
            o.push(shape(&pill(x, y, w, 46.0), "201610", 0.9, 0.0));
            star(&mut o, &acc, x + 26.0, y + 23.0, 3.6, 1.0, false);
            o.push(text(x + 46.0, y + 31.0, 'l', 24.0, MED, W1, 1.0, 0.0, t));
        } }
        FADE.set(1.0);
        o.join("\n")
    }

    /// The stream as mpv decodes and shows it.
    pub(super) fn info_rows(&self) -> Vec<(&'static str, String)> {
        let v = |k: &str| self.info.get(k).unwrap_or(&Value::Null);
        let n = |k: &str| v(k).as_f64().unwrap_or(0.0);
        let rate = |b: f64| if b >= 1e6 { format!("{:.1} Mbit/s", b / 1e6) } else if b > 0.0 { format!("{:.0} kbit/s", b / 1e3) } else { String::new() };
        let join = |p: Vec<String>| p.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join("  \u{b7}  ");
        let vp = v("video-params");
        let light = |g: &str| match g { "pq" => "HDR10", "hlg" => "HLG", _ => "SDR" };
        let fps = n("container-fps");
        let format = v("video-format").as_str().unwrap_or("").to_uppercase();
        let depth = if vp["average-bpp"].as_f64().is_some_and(|b| b > 12.0 && b < 16.0) || vp["hw-pixelformat"].as_str().or(vp["pixelformat"].as_str()).is_some_and(|p| p.contains("10")) { "10 bit" } else { "8 bit" };
        let ap = v("audio-params");
        let dropped = n("frame-drop-count") + n("decoder-frame-drop-count");
        let mut r = vec![
            ("Picture", join(vec![format!("{} \u{d7} {}", vp["w"].as_i64().unwrap_or(0), vp["h"].as_i64().unwrap_or(0)), if fps > 0.0 { format!("{} fps", (fps * 1000.0).round() / 1000.0) } else { String::new() }, light(vp["gamma"].as_str().unwrap_or("")).into()])),
            ("Video", join(vec![format, depth.into(), rate(n("video-bitrate")), match v("hwdec-current").as_str().unwrap_or("no") { "no" | "" => "software".into(), _ => "graphics card".into() }])),
            ("Sound", join(vec![v("audio-codec-name").as_str().unwrap_or("none").to_uppercase(), ap["hr-channels"].as_str().unwrap_or("").to_string(), ap["samplerate"].as_f64().map(|x| format!("{} kHz", x / 1000.0)).unwrap_or_default(), rate(n("audio-bitrate"))])),
            ("Screen", join(vec![format!("{:.0} \u{d7} {:.0}", self.w, self.h), format!("{:.0} Hz", self.fps), light(v("video-target-params")["gamma"].as_str().unwrap_or("")).into()])),
            ("Motion", join(vec![if v("display-sync-active").as_bool().unwrap_or(false) { "in step with the screen".into() } else { "by the sound's clock".into() }, format!("{dropped:.0} dropped"), format!("{:.0} late", n("vo-delayed-frame-count"))])),
            ("Loaded", join(vec![format!("{:.0} s ahead", n("demuxer-cache-duration")), match n("cache-speed") * 8.0 { x if x > 0.0 => rate(x), _ => String::new() }])),
        ];
        if !self.play.detail.is_empty() { r.insert(0, ("Source", self.play.detail.clone())); }
        if let Some(c) = self.chapter(self.pos) { r.push(("Chapter", c.into())); }
        r
    }
}
