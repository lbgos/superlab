use super::{
    view::{Page, heading, recipe_mark},
    *,
};
use crate::{paint::*, shell::identity, storage::shared::display};
use tiny_skia::{Paint, PathBuilder, Stroke, Transform};

fn stroke(c: &mut Canvas, builder: PathBuilder, ink: u32, alpha: u8, width: f32) {
    let mut paint = Paint::default();
    paint.set_color_rgba8((ink >> 16) as u8, (ink >> 8) as u8, ink as u8, alpha);
    let style = Stroke { width, ..Default::default() };
    if let Some(path) = builder.finish() {
        c.frame.stroke_path(&path, &paint, &style, Transform::from_scale(c.scale, c.scale), None);
    }
}

fn wire(c: &mut Canvas, from: (i32, i32), to: (i32, i32), selected: bool, ink: u32) {
    if selected {
        c.strands(from, to, ink, 1, false);
    } else {
        let mut path = PathBuilder::new();
        let mid = (from.0 + to.0) as f32 / 2.;
        path.move_to(from.0 as f32, from.1 as f32);
        path.cubic_to(mid, from.1 as f32, mid, to.1 as f32, to.0 as f32, to.1 as f32);
        stroke(c, path, DIM, 67, 0.9);
    }
}

impl Page<'_> {
    pub fn workers(&mut self, f: &Forge, x: i32, y: i32, w: i32) -> i32 {
        let Some(pool) = f.opts.workers.as_deref() else {
            let id = &f.opts.worker;
            let at = locate(&f.fleet, id);
            if let Some(url) = at.href {
                self.control(Area { x, y, w, h: 88 }, 4, Action::Navigate(url));
            }
            identity::face(id).draw(self.c, x, y + 44, 54);
            self.c.text(x + 68, y + 40, 17, WHITE, &at.title, w - 74);
            self.c.text(x + 68, y + 62, BODY, SUB, &at.sub, w - 74);
            return y + 88;
        };
        let small = w < 540;
        let right = x + w;
        let gap = (w / 5).clamp(100, 180);
        let mut pos = y + 48;
        self.c.text(x, y + 32, 20, WHITE, "Workers", w);
        if !small {
            for (i, label) in ["Free memory", "Free CPU", "Active"].into_iter().enumerate() {
                crate::storage::shared::right(self.c, right - i as i32 * gap, y + 32, 13, DIM, label, 96);
            }
        }
        self.c.rect(x, pos, w, 1, EDGE);
        if pool.is_empty() {
            self.c.text(x, pos + 32, 14, DIM, "No workers", w);
            return pos + 52;
        }
        for a in pool {
            let height = if small { 78 } else { 96 };
            self.control(Area { x, y: pos, w, h: height }, 4, Action::Inspect(a.id.clone()));
            let face = identity::face(&a.id);
            let ink = if a.online { face.hue } else { DIM };
            let mid = pos + height / 2;
            let tx = x + if small { 68 } else { 92 };
            face.draw(self.c, x, mid, if small { 54 } else { 74 });
            let limit = if small { right } else { right - gap * 2 - 66 };
            let end = self.c.text(tx, mid - 3, 20, WHITE, &display(&a.id), limit - tx - 22);
            self.c.dot(end + 12, mid - 10, if a.online { MINT } else { DIM });
            let choices = a
                .recipes
                .iter()
                .filter(|r| r.eligible)
                .map(|r| r.recipe.as_str())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            let desc = if !a.online {
                "Offline"
            } else if choices.is_empty() {
                "No eligible recipes"
            } else {
                &choices
            };
            crate::storage::shared::ellipsis(self.c, tx, mid + 19, SUB, desc, limit - tx);
            if !small && a.online {
                let active = a.active.map_or("—".into(), |v| v.to_string());
                let cpu = a.cpu_free.map_or("—".into(), |v| format!("{v:.2}"));
                let ram = a.ram_free_bytes.map_or("—".into(), |v| format!("{:.1} GiB", v as f64 / 1073741824.));
                for (i, text) in [ram, cpu, active].iter().enumerate() {
                    let dx = right - i as i32 * gap;
                    let (number, unit) = text.split_once(' ').unwrap_or((text, ""));
                    let uw = self.c.measure(14, unit);
                    crate::storage::shared::right(
                        self.c,
                        dx - uw - if uw > 0 { 5 } else { 0 },
                        mid + 7,
                        22,
                        if i == 2 && a.active.is_some_and(|n| n > 0) {
                            ink
                        } else if i == 2 {
                            DIM
                        } else {
                            WHITE
                        },
                        number,
                        gap - uw - 12,
                    );
                    self.c.text(dx - uw, mid + 7, 14, DIM, unit, uw);
                }
            }
            pos += height;
            self.c.rect(x, pos, w, 1, EDGE);
        }
        pos
    }

    pub fn graph(&mut self, f: &Forge, x: i32, y: i32, w: i32) -> i32 {
        // Recipe names are global in Forge configuration. Share the node across
        // repositories but bind selection to the currently chosen repository.
        let repos = &f.opts.repos;
        let mut names = vec![];
        for repo in repos {
            for recipe in &repo.recipes {
                if !names.contains(&recipe) {
                    names.push(recipe);
                }
            }
        }
        let n = repos.len() as i32;
        let m = names.len() as i32;
        let pool = f.opts.workers.as_deref();
        let rw = w * 22 / 100;
        let cw = (w * 24 / 100).max(152);
        let ww = (w * 32 / 100).max(224);
        let wx = x + w - ww;
        let cx = x + rw + (w - rw - cw - ww) / 2;
        let rh = 72;
        let gap = 12;
        let ch = 44;
        let wh = 72;
        let workers_h = pool.map_or(wh, |p| ((wh + gap) * p.len() as i32 - gap).max(ROW));
        let h = (n * (rh + gap) - gap).max(m * ch).max(workers_h);
        let top = y + 54;
        let cy = top + (h - m * ch) / 2;
        let wy = top + (h - workers_h) / 2;
        let hy = top - 22;
        heading(self.c, x, hy, rw, 17, "Repositories", repos.len());
        heading(self.c, cx, hy, cw, 17, "Recipes", names.len());
        self.c.text(wx, hy, 17, WHITE, if pool.is_some() { "Workers" } else { "Trusted worker" }, ww);
        for (i, repo) in repos.iter().enumerate() {
            let ry = top + (h - (n * (rh + gap) - gap)) / 2 + i as i32 * (rh + gap);
            let mid = ry + rh / 2;
            let ink = identity::hue(&repo.name);
            self.control(Area { x, y: ry, w: rw, h: rh }, 6, Action::SelectRepo(repo.name.clone()));
            self.c.ring(x + 21, mid, ink);
            self.c.text(x + 42, mid + 6, 17, WHITE, &repo.name, rw - 48);
            for (index, recipe) in names.iter().enumerate() {
                if repo.recipes.contains(recipe) {
                    let center = cy + index as i32 * ch + ch / 2;
                    let selected = f.run.repo == repo.name && f.run.recipes.contains(recipe);
                    wire(self.c, (x + rw + 1, mid), (cx - 1, center), selected, ink);
                }
            }
        }
        let mut edges = vec![];
        for (i, &recipe) in names.iter().enumerate() {
            let row = cy + i as i32 * ch;
            let center = row + ch / 2;
            let Some(repo) = repos.iter().filter(|r| r.recipes.contains(recipe)).max_by_key(|r| r.name == f.run.repo)
            else {
                continue;
            };
            let selected = f.run.repo == repo.name && f.run.recipes.contains(recipe);
            edges.push((&repo.name, recipe, center, selected));
            if selected {
                self.c.rounded(cx, row + 1, cw, ch - 2, 4, mix(BG, MINT, 0.13));
            }
            if f.submitting.is_none() {
                self.control(Area { x: cx, y: row, w: cw, h: ch }, 4, Action::Pick(repo.name.clone(), recipe.clone()));
            }
            recipe_mark(self.c, cx + 18, center, recipe);
            self.c.text(cx + 38, center + 5, BODY, if selected { WHITE } else { SUB }, recipe, cw - 42);
            if i + 1 < names.len() {
                self.c.rect(cx, row + ch - 1, cw, 1, EDGE);
            }
        }

        if pool.is_some_and(|p| p.is_empty()) {
            self.c.text(wx, wy + 19, BODY, SUB, "No workers configured.", ww);
        }
        for k in 0..pool.map_or(1, |p| p.len()) {
            let machine = pool.map(|p| &p[k]);
            let id = machine.map_or(f.opts.worker.as_str(), |a| &a.id);
            let at = locate(&f.fleet, id);
            let y = wy + k as i32 * (wh + gap);
            let links: Vec<_> = edges
                .iter()
                .filter(|(repo, recipe, ..)| machine.is_none_or(|a| a.issue(repo, recipe).is_none()))
                .collect();
            let last = links.len() as i32 - 1;
            for (i, &(repo, _, center, selected)) in links.into_iter().enumerate() {
                let dy = (i as i32 * 2 - last) * 4.min(20 / last.max(1));
                wire(self.c, (cx + cw + 1, center), (wx - 1, y + wh / 2 + dy), selected, identity::hue(repo));
            }

            let left = wx + 9;
            let right = wx + ww - 8;
            let body = Area { x: wx, y, w: ww, h: wh };
            if let Some(a) = machine {
                self.control(body, 5, Action::Inspect(a.id.clone()));
                identity::face(id).draw(self.c, left, y + 36, 54);
                let text = if !a.online {
                    "Offline".into()
                } else if let Some(n) = a.active.filter(|n| *n > 0) {
                    format!("{n} active")
                } else {
                    String::new()
                };
                self.c.text(left + 64, y + if text.is_empty() { 42 } else { 32 }, 17, WHITE, &display(id), ww - 88);
                self.c.text(left + 64, y + 52, 13, if a.online { SUB } else { WARN }, &text, ww - 88);
            } else {
                if let Some(url) = at.href {
                    self.control(body, 5, Action::Navigate(url));
                }
                self.c.text(
                    left,
                    y + 17,
                    BODY,
                    WHITE,
                    if at.title.is_empty() { "No worker named" } else { &at.title },
                    right - left - 18,
                );
                self.c.text(left, y + 34, 12, if at.warn { WARN } else { SUB }, &at.sub, right - left);
            }
        }
        top + h + 8
    }
}
