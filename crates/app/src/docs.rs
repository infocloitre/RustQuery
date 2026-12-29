//! Documents en arbre ou en JSON (DON-06).

use crate::prelude::*;
use gpui::{uniform_list, UniformListScrollHandle};
use rustquery_core::result::ResultSet;
use serde_json::Value;

/// Documents affichés à la fois : la grille, elle, montre tout.
const MAX: usize = 500;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum How {
    Grid,
    Tree,
    Json,
}

pub enum DocEvent {
    /// Document modifié : identifiant et nouveau texte.
    Save(Value, String),
}

struct Line {
    path: String,
    depth: usize,
    name: Str,
    value: Str,
    kind: &'static str,
    open: Option<bool>,
}

pub struct Docs {
    docs: Arc<Vec<Value>>,
    lines: std::rc::Rc<Vec<Line>>,
    open: HashSet<String>,
    pub how: How,
    editor: Entity<EditorState>,
    /// Document en cours d'édition.
    editing: Option<usize>,
    pub editable: bool,
    selected: usize,
    scroll: UniformListScrollHandle,
}
impl EventEmitter<DocEvent> for Docs {}

/// Valeur simple ou type étendu (`$oid`, `$date`…), qui tient sur une ligne.
fn leaf(v: &Value) -> Option<(String, &'static str)> {
    Some(match v {
        Value::Null => ("null".into(), "null"),
        Value::Bool(b) => (b.to_string(), "bool"),
        Value::Number(n) => (n.to_string(), if n.is_f64() { "double" } else { "int" }),
        Value::String(s) => (s.clone(), "string"),
        Value::Object(o) if o.len() <= 2 && o.keys().next().is_some_and(|k| k.starts_with('$')) => {
            let k = o.keys().next().unwrap().as_str();
            let t = match k {
                "$oid" => "ObjectId",
                "$date" => "Date",
                "$numberDecimal" => "Decimal128",
                "$numberLong" => "long",
                "$binary" => "Binary",
                _ => "BSON",
            };
            (rustquery_core::value::json_display(v), t)
        }
        _ => return None,
    })
}

impl Docs {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| EditorState::new(window, cx).line_number(true).soft_wrap(true));
        Docs { docs: Default::default(), lines: Default::default(), open: HashSet::new(), how: How::Grid, editor, editing: None, editable: false, selected: 0, scroll: UniformListScrollHandle::new() }
    }

    pub fn load(&mut self, set: &Arc<ResultSet>, window: &mut Window, cx: &mut Context<Self>) {
        let set = set.clone();
        self.editing = None;
        bg(window, cx, async move { tokio::task::spawn_blocking(move || set.docs(0..MAX).unwrap_or_default()).await.unwrap_or_default() }, |t: &mut Self, d, window, cx| {
            t.docs = Arc::new(d);
            t.open = t.docs.iter().take(3).enumerate().map(|(i, _)| i.to_string()).collect();
            t.rebuild(cx);
            t.all_json(window, cx);
        });
    }

    fn all_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let s = self.docs.iter().map(|d| serde_json::to_string_pretty(d).unwrap_or_default()).collect::<Vec<_>>().join("\n");
        self.editing = None;
        self.editor.update(cx, |e, cx| e.set_value(s, window, cx));
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        fn walk(open: &HashSet<String>, out: &mut Vec<Line>, path: String, depth: usize, name: String, v: &Value) {
            if let Some((s, kind)) = leaf(v) {
                let s: String = s.chars().take(400).map(|c| if c.is_control() { ' ' } else { c }).collect();
                return out.push(Line { path, depth, name: name.into(), value: s.into(), kind, open: None });
            }
            let on = open.contains(&path);
            let (n, kind) = match v {
                Value::Array(a) => (format!("[{}]", a.len()), "array"),
                Value::Object(o) => (format!("{{{}}}", o.len()), "object"),
                _ => unreachable!(),
            };
            let label = if depth == 0 { v.get("_id").and_then(leaf).map(|l| l.0).unwrap_or_default() } else { n };
            out.push(Line { path: path.clone(), depth, name: name.into(), value: label.into(), kind, open: Some(on) });
            if on {
                match v {
                    Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| walk(open, out, format!("{path}/{i}"), depth + 1, i.to_string(), x)),
                    Value::Object(o) => o.iter().for_each(|(k, x)| walk(open, out, format!("{path}/{k}"), depth + 1, k.clone(), x)),
                    _ => {}
                }
            }
        }
        let mut out = vec![];
        for (i, d) in self.docs.iter().enumerate() {
            walk(&self.open, &mut out, i.to_string(), 0, format!("{}", i + 1), d);
        }
        self.lines = std::rc::Rc::new(out);
        cx.notify();
    }

    fn edit(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = self.docs.get(i) {
            let s = bson_text(d);
            self.editing = Some(i);
            self.how = How::Json;
            self.editor.update(cx, |e, cx| e.set_value(s, window, cx));
            cx.notify();
        }
    }

    /// Boutons Grille, Arbre, JSON.
    pub fn switch(this: &Entity<Self>, cx: &App) -> gpui::Div {
        let how = this.read(cx).how;
        h_flex().gap_0p5().children([(How::Grid, tr("Grille", "Grid"), I::Grid3x3), (How::Tree, tr("Arbre", "Tree"), I::ListTree), (How::Json, "JSON", I::Braces)].map(|(h, l, i)| {
            let t = this.clone();
            tool(l, i, l).selected(h == how).on_click(move |_, _, cx| {
                t.update(cx, |t, cx| {
                    t.how = h;
                    cx.notify();
                })
            })
        }))
    }
}

/// Document écrit comme dans mongosh, avec un champ par ligne.
fn bson_text(d: &Value) -> String {
    rustquery_core::mongo_lang::format(&rustquery_core::builder::js(d))
}

impl Render for Docs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.how == How::Json {
            let one = self.editing;
            return v_flex()
                .size_full()
                .child(
                    bar(cx)
                        .child(note(
                            match one {
                                Some(i) => format!("{} {}", tr("Document", "Document"), i + 1),
                                None => format!("{} {}", self.docs.len(), tr("documents", "documents")),
                            },
                            cx,
                        ))
                        .child(div().flex_1())
                        .when_some(one, |d, i| {
                            d.child(Button::new("back").small().label(tr("Tous les documents", "All documents")).on_click(cx.listener(|t, _, w, cx| t.all_json(w, cx)))).when(self.editable, |d| {
                                d.child(Button::new("save").small().primary().label(tr("Remplacer le document…", "Replace document…")).on_click(cx.listener(move |t, _, _, cx| {
                                    let id = t.docs[i]["_id"].clone();
                                    cx.emit(DocEvent::Save(id, t.editor.read(cx).value().to_string()));
                                })))
                            })
                        }),
                )
                .child(div().flex_1().min_h_0().font_family(cx.theme().mono_font_family.clone()).child(Editor::new(&self.editor).h_full().bordered(false)))
                .into_any_element();
        }
        let lines = self.lines.clone();
        let n = lines.len();
        v_flex()
            .size_full()
            .child(
                bar(cx)
                    .child(Button::new("all").small().ghost().label(tr("Tout déplier", "Expand all")).on_click(cx.listener(|t, _, _, cx| {
                        fn all(p: String, v: &Value, o: &mut HashSet<String>) {
                            if leaf(v).is_none() {
                                match v {
                                    Value::Array(a) => a.iter().enumerate().for_each(|(i, x)| all(format!("{p}/{i}"), x, o)),
                                    Value::Object(m) => m.iter().for_each(|(k, x)| all(format!("{p}/{k}"), x, o)),
                                    _ => {}
                                }
                                o.insert(p);
                            }
                        }
                        for (i, d) in t.docs.clone().iter().enumerate() {
                            all(i.to_string(), d, &mut t.open);
                        }
                        t.rebuild(cx);
                    })))
                    .child(Button::new("none").small().ghost().label(tr("Tout replier", "Collapse all")).on_click(cx.listener(|t, _, _, cx| {
                        t.open.clear();
                        t.rebuild(cx);
                    })))
                    .child(div().flex_1())
                    .when(self.docs.len() == MAX, |d| d.child(note(format!("{} {MAX} {}", tr("Les", "First"), tr("premiers documents", "documents")), cx)))
                    .child(Button::new("edit").small().label(tr("Voir ce document en JSON", "View this document as JSON")).on_click(cx.listener(|t, _, w, cx| t.edit(t.selected, w, cx)))),
            )
            .child(
                uniform_list(
                    "docs",
                    n,
                    cx.processor(move |t: &mut Self, r: std::ops::Range<usize>, _, cx| {
                        r.filter_map(|i| {
                            let l = lines.get(i)?;
                            let (path, doc) = (l.path.clone(), l.path.split('/').next()?.parse().unwrap_or(0));
                            let expandable = l.open.is_some();
                            Some(
                                h_flex()
                                    .id(i)
                                    .h(px(24.))
                                    .w_full()
                                    .pl(px(8. + l.depth as f32 * 16.))
                                    .gap_2()
                                    .text_sm()
                                    .when(t.selected == doc && l.depth == 0, |d| d.bg(cx.theme().list_active))
                                    .hover(|d| d.bg(cx.theme().list_hover))
                                    .child(div().w(px(14.)).when_some(l.open, |d, o| d.child(Icon::new(if o { I::ChevronDown } else { I::ChevronRight }).xsmall())))
                                    .child(div().font_semibold().child(l.name.clone()))
                                    .child(div().flex_1().min_w_0().truncate().child(l.value.clone()))
                                    .child(div().pr_3().text_xs().text_color(cx.theme().muted_foreground).child(l.kind))
                                    .on_click(cx.listener(move |t, _, _, cx| {
                                        t.selected = doc;
                                        if expandable && !t.open.remove(&path) {
                                            t.open.insert(path.clone());
                                        }
                                        t.rebuild(cx);
                                    }))
                                    .into_any_element(),
                            )
                        })
                        .collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            .into_any_element()
    }
}
