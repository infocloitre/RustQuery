//! Diagrammes, modèles (STR-05, STR-08) et dictionnaire de données (STR-07).

use super::place::{place, Place};
use crate::cmd::Cmd;
use crate::prelude::*;
use crate::workspace::open_page;
use gpui::{canvas, point, Bounds, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PathBuilder, Point, ScrollEvent};
use rustquery_core::model::{self, Model, HEAD, ROW};
use rustquery_core::sync;
use std::{cell::Cell, rc::Rc};

struct Diagram {
    m: Model,
    /// Base d'origine, pour produire le script de mise à jour.
    conn: String,
    db: String,
    saved: bool,
    zoom: f32,
    pan: (f32, f32),
    drag: Option<(Option<String>, Point<Pixels>, f32, f32)>,
    selected: Option<String>,
    /// Tables placées à la main : ne pas les ranger sans qu'on le demande.
    moved: bool,
    /// Place du plan dans la fenêtre, pour zoomer autour du pointeur.
    area: Rc<Cell<Bounds<Pixels>>>,
}

fn show(m: Model, conn: &str, db: &str, saved: bool, window: &mut Window, cx: &mut App) {
    let (conn, db) = (conn.to_string(), db.to_string());
    let p = cx.new(|_| Diagram { m, conn, db, saved, zoom: 1., pan: (0., 0.), drag: None, selected: None, moved: saved, area: Default::default() });
    open_page(p, window, cx);
}

/// Diagramme d'un schéma existant.
pub fn from_db(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) {
    let (c, d, sc) = (conn.to_string(), db.to_string(), schema.to_string());
    with_session(conn, window, cx, move |s, window, cx| {
        let e = s.engine();
        let sc = if sc.is_empty() { e.default_schema().to_string() } else { sc };
        let (d2, sc2) = (d.clone(), sc.clone());
        bg_app(window, cx, async move { s.tables(&d2, &sc2).await }, move |r, window, cx| match r {
            Ok(v) => {
                let v = v.iter().filter(|t| !t.view).cloned().collect();
                let name = if sc.is_empty() { d.clone() } else { format!("{d}.{sc}") };
                show(Model::from_tables(&name, e, &sc, v), &c, &d, false, window, cx);
            }
            Err(e) => show_error(tr("Diagramme", "Diagram"), &e, window, cx),
        });
    });
}

impl Diagram {
    fn edit(&mut self, name: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let e = self.m.engine;
        let old = name.as_ref().and_then(|n| self.m.tables.iter().find(|t| &t.name == n)).cloned();
        let fresh = old.is_none();
        let def = old.unwrap_or(TableDef { schema: self.m.schema.clone(), name: tr("nouvelle_table", "new_table").into(), columns: vec![ColumnDef { name: "id".into(), type_name: crate::structure::types(e)[0].into(), auto_increment: true, ..Default::default() }], primary_key: vec!["id".into()], ..Default::default() });
        let this = cx.entity();
        // Le nom peut changer d'un enregistrement à l'autre.
        let was = std::rc::Rc::new(std::cell::RefCell::new(name));
        let save: crate::structure::SaveTo = std::rc::Rc::new(move |d, _, cx| {
            let was = was.clone();
            this.update(cx, |t, cx| {
                let old = was.replace(Some(d.name.clone()));
                match old.and_then(|o| t.m.tables.iter().position(|x| x.name == o).map(|i| (i, o))) {
                    Some((i, o)) => {
                        if o != d.name {
                            if let Some(p) = t.m.positions.remove(&o) {
                                t.m.positions.insert(d.name.clone(), p);
                            }
                            if let Some(f) = t.m.fields.remove(&o) {
                                t.m.fields.insert(d.name.clone(), f);
                            }
                            for k in t.m.tables.iter_mut().flat_map(|t| t.foreign_keys.iter_mut()).filter(|k| k.ref_table == o) {
                                k.ref_table = d.name.clone();
                            }
                        }
                        t.follow_columns(i, &d);
                        t.m.tables[i] = d;
                    }
                    None => {
                        let (_, h) = t.m.extent();
                        t.m.positions.insert(d.name.clone(), (40., h));
                        t.m.tables.push(d);
                    }
                }
                t.keep(cx);
                cx.notify();
            })
        });
        let (c, d) = (self.conn.clone(), self.db.clone());
        window.defer(cx, move |w, cx| crate::structure::open_model(&c, &d, def, fresh, Some(save), w, cx));
    }

    /// Le choix des champs d'une table suit ses colonnes renommées ou ajoutées.
    fn follow_columns(&mut self, i: usize, new: &TableDef) {
        let old = &self.m.tables[i];
        let Some(f) = self.m.fields.get_mut(&new.name) else { return };
        for (j, c) in new.columns.iter().enumerate() {
            if old.columns.iter().any(|o| o.name == c.name) {
                continue;
            }
            match old.columns.get(j).filter(|o| old.columns.len() == new.columns.len() && !new.columns.iter().any(|n| n.name == o.name)) {
                Some(o) => f.iter_mut().filter(|x| **x == o.name).for_each(|x| *x = c.name.clone()),
                None => f.push(c.name.clone()),
            }
        }
    }

    /// Change l'échelle sans déplacer le point `at` du plan.
    fn zoom_at(&mut self, f: f32, at: (f32, f32)) {
        let z = (self.zoom * f).clamp(0.2, 3.);
        let k = z / self.zoom;
        self.pan = (at.0 - (at.0 - self.pan.0) * k, at.1 - (at.1 - self.pan.1) * k);
        self.zoom = z;
    }

    /// Les tables changent de hauteur : on les resserre, sauf si elles ont été placées à la main.
    fn resized(&mut self, cx: &mut Context<Self>) {
        if !self.moved {
            self.m.positions.clear();
            self.m.arrange();
        }
        self.keep(cx);
        cx.notify();
    }

    /// Champs de la table choisie, à cocher pour les voir dans le diagramme.
    fn fields(&self, t: &TableDef, cx: &Context<Self>) -> impl IntoElement {
        let shown: HashSet<String> = self.m.visible(t).iter().map(|c| c.name.clone()).collect();
        let set = |id: &'static str, label: &'static str, tip: &'static str, f: fn(&TableDef) -> Option<Vec<String>>| {
            let n = t.name.clone();
            Button::new(id).xsmall().outline().label(label).tooltip(tip).on_click(cx.listener(move |t, _, _, cx| {
                let v = t.m.tables.iter().find(|x| x.name == n).and_then(f);
                match v {
                    Some(v) => drop(t.m.fields.insert(n.clone(), v)),
                    None => drop(t.m.fields.remove(&n)),
                }
                t.resized(cx);
            }))
        };
        let own = self.m.fields.contains_key(&t.name);
        v_flex()
            .w(px(250.))
            .flex_none()
            .h_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(
                v_flex()
                    .p_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().truncate().font_semibold().child(t.name.clone()))
                    .child(note(format!("{} {} / {}", tr("Champs visibles :", "Visible fields:"), shown.len(), t.columns.len()), cx))
                    .child(
                        h_flex()
                            .gap_1()
                            .child(set("fa", tr("Tous", "All"), tr("Montrer tous les champs", "Show all fields"), |t| Some(t.columns.iter().map(|c| c.name.clone()).collect())))
                            .child(set("fk", tr("Clés", "Keys"), tr("Montrer seulement les clés primaires et étrangères", "Show only primary and foreign keys"), |t| Some(t.columns.iter().filter(|c| model::is_key(t, &c.name)).map(|c| c.name.clone()).collect())))
                            .child(set("fd", tr("Par défaut", "Default"), tr("Suivre l'option du diagramme", "Follow the diagram option"), |_| None).disabled(!own)),
                    ),
            )
            .child(div().id("fields").flex_1().min_h_0().overflow_y_scroll().p_2().children(t.columns.iter().enumerate().map(|(i, c)| {
                let (n, col) = (t.name.clone(), c.name.clone());
                h_flex()
                    .h(px(26.))
                    .gap_2()
                    .child(Checkbox::new(("f", i)).label(c.name.clone()).checked(shown.contains(&c.name)).on_click(cx.listener(move |t, _: &bool, _, cx| {
                        t.m.toggle_field(&n, &col);
                        t.resized(cx);
                    })))
                    .child(div().flex_1())
                    .children(mark(t, &c.name, cx).map(|(m, color)| div().text_xs().text_color(color).child(m)))
            })))
    }

    /// Un modèle enregistré suit chaque changement.
    fn keep(&self, cx: &App) {
        if self.saved {
            core(cx).store.save_model(&self.m).ok();
        }
    }

    fn update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let m = self.m.clone();
        let pl = place(&self.conn, &self.db, &m.schema, window, cx);
        window.defer(cx, move |w, cx| {
            dialog(w, cx, move |d, _, cx| {
                let (pl2, m) = (pl.clone(), m.clone());
                d.title(tr("Mettre une base à jour depuis le modèle", "Update a database from the model")).w(px(620.)).child(v_flex().gap_3().child(field(tr("Base à aligner", "Database to align"), pl.clone())).child(note(tr("Les tables absentes du modèle ne sont pas touchées.", "Tables missing from the model are left alone."), cx)).child(h_flex().justify_end().child(Button::new("go").small().primary().label(tr("Préparer le script", "Prepare script")).on_click(move |_, w, cx| {
                    let p = pl2.read(cx);
                    let (Some(s), c, d, sc) = (p.session(cx), p.conn.clone(), p.db.clone(), p.schema.clone()) else { return };
                    let m = m.clone();
                    let d2 = d.clone();
                    w.close_dialog(cx);
                    bg_app(w, cx, async move {
                        let snap = sync::snapshot(&s, &d2, &sc).await?;
                        Ok::<_, Error>(m.update_script(&snap))
                    }, move |r, w, cx| match r {
                        Ok(v) if v.is_empty() => toast(tr("La base correspond déjà au modèle", "The database already matches the model"), w, cx),
                        Ok(v) => super::apply_script(tr("Aligner la base sur le modèle", "Align database with model"), &c, &d, v, w, cx, |_, _| {}),
                        Err(e) => show_error(tr("Modèle", "Model"), &e, w, cx),
                    });
                }))))
            });
        });
    }
}

/// Marque d'une clé, et sa couleur.
fn mark(t: &TableDef, c: &str, cx: &App) -> Option<(&'static str, Hsla)> {
    if t.primary_key.iter().any(|k| k == c) {
        return Some(("PK", crate::colors::primary_key(cx)));
    }
    model::is_key(t, c).then(|| ("FK", crate::colors::foreign_key(cx)))
}

impl Page for Diagram {
    fn title(&self, _: &App) -> Str {
        self.m.name.clone().into()
    }
    fn icon(&self) -> I {
        I::Workflow
    }
    fn conn(&self) -> Option<String> {
        Some(self.conn.clone()).filter(|c| !c.is_empty())
    }
    fn on(&mut self, c: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(c, Cmd::Save) {
            self.saved = true;
            self.keep(cx);
            toast(tr("Modèle enregistré", "Model saved"), window, cx);
        }
    }
}

impl Render for Diagram {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let z = self.zoom;
        let (ox, oy) = self.pan;
        let at = move |x: f32, y: f32| (x * z + ox, y * z + oy);
        let links: Vec<([(f32, f32); 4], bool)> = self
            .m
            .tables
            .iter()
            .flat_map(|t| t.foreign_keys.iter().filter_map(|f| self.m.link(t, f).map(|l| (l.map(|(x, y)| at(x, y)), self.selected.as_ref().is_some_and(|s| *s == t.name || *s == f.ref_table)))))
            .collect();
        let (line, hot) = (cx.theme().muted_foreground, cx.theme().primary);
        let m = self.m.clone();
        let tables: Vec<_> = self
            .m
            .tables
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let ((x, y), (w, _)) = (self.m.position(&t.name), self.m.size(t));
                let (x, y) = at(x, y);
                let (n, n2) = (t.name.clone(), t.name.clone());
                let on = self.selected.as_ref() == Some(&t.name);
                v_flex()
                    .id(("t", i))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(w * z))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(if on { cx.theme().primary } else { cx.theme().border })
                    .bg(cx.theme().background)
                    .overflow_hidden()
                    .text_size(px(12. * z))
                    .child(h_flex().h(px(HEAD * z)).px(px(8. * z)).bg(cx.theme().muted).font_semibold().child(div().truncate().child(t.name.clone())))
                    .children(self.m.visible(t).into_iter().map(|c| {
                        let mark = mark(t, &c.name, cx);
                        let tint = crate::colors::type_color(c.kind, cx).unwrap_or(cx.theme().muted_foreground);
                        h_flex().h(px(ROW * z)).px(px(8. * z)).gap(px(4. * z)).child(div().w(px(18. * z)).text_size(px(9. * z)).when_some(mark, |d, (m, c)| d.text_color(c).child(m))).child(div().flex_1().truncate().when(mark.is_some(), |d| d.font_semibold()).child(c.name.clone())).child(div().text_color(tint).text_size(px(10. * z)).truncate().child(c.type_name.chars().take(24).collect::<String>()))
                    }))
                    .on_mouse_down(MouseButton::Left, cx.listener(move |t, e: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let p = t.m.position(&n);
                        t.selected = Some(n.clone());
                        t.drag = Some((Some(n.clone()), e.position, p.0, p.1));
                        cx.notify();
                    }))
                    .on_click(cx.listener(move |t, e: &ClickEvent, w, cx| {
                        if e.click_count() > 1 {
                            t.drag = None;
                            t.edit(Some(n2.clone()), w, cx);
                        }
                    }))
            })
            .collect();
        let zoom = |f: f32| {
            cx.listener(move |t: &mut Self, _: &ClickEvent, _, cx| {
                let s = t.area.get().size;
                t.zoom_at(f, (f32::from(s.width) / 2., f32::from(s.height) / 2.));
                cx.notify();
            })
        };
        let area = self.area.clone();
        let panel = self.selected.as_ref().and_then(|s| self.m.tables.iter().find(|t| &t.name == s)).map(|t| self.fields(t, cx).into_any_element());
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(Button::new("nt").small().ghost().label(tr("+ Table", "+ Table")).on_click(cx.listener(|t, _, w, cx| t.edit(None, w, cx))))
                    .child(Button::new("et").small().ghost().label(tr("Modifier la table", "Edit table")).disabled(self.selected.is_none()).on_click(cx.listener(|t, _, w, cx| {
                        let s = t.selected.clone();
                        t.edit(s, w, cx)
                    })))
                    .child(Button::new("rt").small().ghost().label(tr("Retirer du modèle", "Remove from model")).disabled(self.selected.is_none()).on_click(cx.listener(|t, _, _, cx| {
                        if let Some(s) = t.selected.take() {
                            t.m.tables.retain(|x| x.name != s);
                            t.m.fields.remove(&s);
                            t.keep(cx);
                        }
                        cx.notify();
                    })))
                    .child(Button::new("ar").small().ghost().label(tr("Ranger", "Arrange")).on_click(cx.listener(|t, _, _, cx| {
                        t.m.positions.clear();
                        t.m.arrange();
                        t.pan = (0., 0.);
                        t.moved = false;
                        t.keep(cx);
                        cx.notify();
                    })))
                    .child(icon_btn("z-", I::ZoomOut, tr("Réduire", "Zoom out")).on_click(zoom(1. / 1.2)))
                    .child(div().w(px(48.)).flex_none().text_center().child(note(format!("{:.0} %", z * 100.), cx)))
                    .child(icon_btn("z+", I::ZoomIn, tr("Agrandir", "Zoom in")).on_click(zoom(1.2)))
                    .child(Checkbox::new("keys").label(tr("Masquer les champs secondaires", "Hide secondary fields")).checked(self.m.compact).on_click(cx.listener(|t, v: &bool, _, cx| {
                        t.m.compact = *v;
                        t.pan = (0., 0.);
                        t.resized(cx);
                    })))
                    .when(!self.m.fields.is_empty(), |d| {
                        d.child(icon_btn("forget", I::RotateCcw, tr("Oublier les champs choisis table par table", "Forget fields chosen table by table")).on_click(cx.listener(|t, _, _, cx| {
                            t.m.fields.clear();
                            t.resized(cx);
                        })))
                    })
                    .child(div().flex_1())
                    .child(Button::new("sv").small().label(if self.saved { tr("Modèle enregistré", "Model saved") } else { tr("Enregistrer comme modèle", "Save as model") }).disabled(self.saved).on_click(cx.listener(|t, _, w, cx| t.on(Cmd::Save, w, cx))))
                    .child(Button::new("sq").small().label(tr("SQL de création", "Creation SQL")).disabled(self.conn.is_empty()).on_click(cx.listener(|t, _, w, cx| {
                        let (c, d, s, q) = (t.conn.clone(), t.db.clone(), t.m.schema.clone(), sync::text(t.m.engine, &t.m.create_script()));
                        w.defer(cx, move |w, cx| drop(crate::query::open(&c, &d, &s, &q, false, w, cx)));
                    })))
                    .child(Button::new("up").small().label(tr("Mettre à jour une base…", "Update a database…")).on_click(cx.listener(|t, _, w, cx| t.update(w, cx))))
                    .child(tool("ex", I::Download, tr("Exporter", "Export")).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
                        ["pdf", "svg", "png"].into_iter().fold(menu, |menu, e| {
                            let m = m.clone();
                            menu.item(PopupMenuItem::new(e.to_uppercase()).on_click(move |_, w, cx| {
                                let m = m.clone();
                                pick_save(&format!("{}.{e}", m.name), w, cx, move |p, w, cx| {
                                    super::job(tr("Export du diagramme", "Diagram export"), w, cx, |_, _| async move {
                                        let q = p.clone();
                                        tokio::task::spawn_blocking(move || m.save(&q)).await.map_err(|e| Error::invalid(e.to_string()))??;
                                        Ok(p.display().to_string())
                                    }, |_, _, _| {});
                                });
                            }))
                        })
                    })),
            )
            .child(h_flex().flex_1().min_h_0().w_full().items_stretch().child(
                div()
                    .id("plan")
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(cx.theme().muted.opacity(0.3))
                    .on_mouse_down(MouseButton::Left, cx.listener(|t, e: &MouseDownEvent, _, cx| {
                        t.selected = None;
                        t.drag = Some((None, e.position, t.pan.0, t.pan.1));
                        cx.notify();
                    }))
                    .on_mouse_move(cx.listener(|t, e: &MouseMoveEvent, _, cx| {
                        if let Some((n, from, x, y)) = &t.drag {
                            let (dx, dy) = (f32::from(e.position.x - from.x), f32::from(e.position.y - from.y));
                            match n {
                                Some(n) => {
                                    t.moved |= dx != 0. || dy != 0.;
                                    t.m.positions.insert(n.clone(), ((x + dx / t.zoom).max(0.), (y + dy / t.zoom).max(0.)));
                                }
                                None => t.pan = (x + dx, y + dy),
                            }
                            cx.notify();
                        }
                    }))
                    .on_mouse_up(MouseButton::Left, cx.listener(|t, _: &MouseUpEvent, _, cx| {
                        if matches!(t.drag.take(), Some((Some(_), ..))) {
                            t.keep(cx);
                        }
                    }))
                    .on_scroll(cx.listener(|t, e: &ScrollEvent, _, cx| {
                        let d = e.delta.pixel_delta(px(30.));
                        if e.modifiers.control {
                            let o = t.area.get().origin;
                            let at = (f32::from(e.position.x - o.x), f32::from(e.position.y - o.y));
                            t.zoom_at(1.1f32.powf((f32::from(d.y) / 30.).clamp(-1.5, 1.5)), at);
                        } else {
                            t.pan = (t.pan.0 + f32::from(d.x), t.pan.1 + f32::from(d.y));
                        }
                        cx.notify();
                    }))
                    .child(
                        canvas(move |b, _, _| area.set(b), move |b, _, window, _| {
                            for (l, on) in &links {
                                let mut p = PathBuilder::stroke(px(if *on { 2. } else { 1.3 }));
                                let q = |i: usize| point(b.origin.x + px(l[i].0), b.origin.y + px(l[i].1));
                                p.move_to(q(0));
                                (1..4).for_each(|i| p.line_to(q(i)));
                                if let Ok(p) = p.build() {
                                    window.paint_path(p, if *on { hot } else { line });
                                }
                            }
                        })
                        .absolute()
                        .size_full(),
                    )
                    .children(tables),
            ).children(panel))
    }
}

// ------------------------------------------------ liste des modèles

pub fn list(window: &mut Window, cx: &mut App) {
    dialog(window, cx, |d, _, cx| {
        let models = core(cx).store.models().unwrap_or_default();
        d.title(tr("Modèles et diagrammes", "Models and diagrams")).w(px(600.)).child(
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(Button::new("db").small().primary().label(tr("Depuis une base…", "From a database…")).on_click(|_, w, cx| {
                            w.close_dialog(cx);
                            let Some((c, d, s)) = ws(cx).read(cx).target(cx).or_else(|| core(cx).conns.first().map(|c| (c.id.clone(), String::new(), String::new()))) else { return };
                            let pl = place(&c, &d, &s, w, cx);
                            dialog(w, cx, move |d, _, _| {
                                let pl2 = pl.clone();
                                d.title(tr("Modèle depuis une base", "Model from a database")).w(px(560.)).child(v_flex().gap_3().child(pl.clone()).child(h_flex().justify_end().child(Button::new("go").small().primary().label(tr("Créer le modèle", "Create model")).on_click(move |_, w, cx| {
                                    let p = pl2.read(cx);
                                    let (c, d, s) = (p.conn.clone(), p.db.clone(), p.schema.clone());
                                    w.close_dialog(cx);
                                    from_db(&c, &d, &s, w, cx);
                                }))))
                            });
                        }))
                        .children(Engine::ALL.into_iter().filter(|e| e.is_sql()).map(|e| {
                            Button::new(e.label()).small().label(format!("{} {}…", tr("Fichier", "File"), e.label())).on_click(move |_, w, cx| {
                                w.close_dialog(cx);
                                pick_file(w, cx, false, move |p, w, cx| {
                                    let name = p.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                    let r = std::fs::read(&p).map_err(Error::from).and_then(|b| Model::from_sql(&name, e, e.default_schema(), &String::from_utf8_lossy(&b)));
                                    match r {
                                        Ok((m, notes)) => {
                                            if !notes.is_empty() {
                                                warn(notes.iter().take(5).cloned().collect::<Vec<_>>().join("\n"), w, cx);
                                            }
                                            let c = core(cx).conns.iter().find(|c| c.engine == e).map(|c| c.id.clone()).unwrap_or_default();
                                            show(m, &c, "", false, w, cx)
                                        }
                                        Err(e) => show_error(tr("Fichier SQL", "SQL file"), &e, w, cx),
                                    }
                                });
                            })
                        })),
                )
                .when(models.is_empty(), |d| d.child(note(tr("Aucun modèle enregistré.", "No saved model."), cx)))
                .child(div().id("m").max_h(px(320.)).overflow_y_scroll().children(models.into_iter().enumerate().map(|(i, m)| {
                    let id = m.id.clone();
                    h_flex()
                        .id(i)
                        .h(px(32.))
                        .px_2()
                        .gap_2()
                        .rounded(cx.theme().radius)
                        .hover(|d| d.bg(cx.theme().list_hover))
                        .child(Icon::new(I::Workflow).small())
                        .child(div().flex_1().truncate().child(m.name.clone()))
                        .child(note(format!("{} · {} table(s)", m.engine.label(), m.tables.len()), cx))
                        .child(Button::new(("rm", i)).xsmall().ghost().icon(Icon::new(I::Trash)).on_click(move |_, w, cx| {
                            cx.stop_propagation();
                            core(cx).store.delete_model(&id).ok();
                            w.refresh();
                        }))
                        .on_click(move |_, w, cx| {
                            w.close_dialog(cx);
                            let c = core(cx).conns.iter().find(|c| c.engine == m.engine).map(|c| c.id.clone()).unwrap_or_default();
                            show(m.clone(), &c, "", true, w, cx);
                        })
                }))),
        )
    });
}

pub fn dictionary(conn: &str, db: &str, schema: &str, window: &mut Window, cx: &mut App) {
    let pl: Entity<Place> = place(conn, db, schema, window, cx);
    dialog(window, cx, move |d, _, cx| {
        let pl2 = pl.clone();
        d.title(tr("Dictionnaire de données", "Data dictionary")).w(px(600.)).child(
            v_flex().gap_3().child(field(tr("Base", "Database"), pl.clone())).child(note(tr("Tables, colonnes, clés, index et commentaires dans un document.", "Tables, columns, keys, indexes and comments in one document."), cx)).child(h_flex().justify_end().gap_2().children(["html", "pdf"].map(|x| {
                let pl = pl2.clone();
                Button::new(x).small().primary().label(format!("{} {}…", tr("Créer en", "Create as"), x.to_uppercase())).on_click(move |_, w, cx| {
                    let p = pl.read(cx);
                    let (Some(s), db, sc) = (p.session(cx), p.db.clone(), p.schema.clone()) else { return };
                    w.close_dialog(cx);
                    pick_save(&format!("dictionnaire-{db}.{x}"), w, cx, move |path, w, cx| {
                        super::job(tr("Dictionnaire", "Dictionary"), w, cx, |p, _| async move {
                            p.text(tr("Lecture de la structure…", "Reading structure…"));
                            let snap = sync::snapshot(&s, &db, &sc).await?;
                            let (q, e) = (path.clone(), s.engine());
                            tokio::task::spawn_blocking(move || rustquery_core::dictionary::save(&q, &db, e, &snap)).await.map_err(|e| Error::invalid(e.to_string()))??;
                            Ok(path.display().to_string())
                        }, |_, _, _| {});
                    });
                })
            }))),
        )
    });
}
